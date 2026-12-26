use super::*;
use super::{
    protocol::{refusal_text, valid_tool_arguments},
    translation::{build_json_batch_request, parse_extracted_terms},
};
use crate::text::ProtectedText;
use std::borrow::Cow;

pub(super) fn agent_tools() -> Vec<Value> {
    vec![
        json!({"type":"function","function":{"name":"read","description":"read resources","parameters":{"type":"object","properties":{}}}}),
    ]
}

pub(super) fn agent_messages() -> Vec<Value> {
    vec![
        json!({"role":"system","content":"Agent instructions"}),
        json!({"role":"user","content":"Inspect resources"}),
    ]
}

pub(super) fn local_agent(endpoint: String, protocol: ApiProtocol) -> OpenAiProvider {
    OpenAiProvider::new(ProviderSettings {
        endpoint,
        api_key: String::new(),
        model: "local-agent".into(),
        protocol,
        translation_format: TranslationFormat::JsonBatch,
        analysis_reasoning_effort: Some("high".into()),
        max_concurrency: None,
    })
    .unwrap()
}

fn mock_agent(
    responses: Vec<Value>,
) -> (
    String,
    std::sync::mpsc::Receiver<Value>,
    std::thread::JoinHandle<()>,
) {
    mock_agent_status(responses.into_iter().map(|body| (200, body)).collect(), 0)
}

pub(super) fn read_mock_request(stream: &mut std::net::TcpStream) -> Value {
    use std::io::Read;
    let mut request = Vec::new();
    let mut buffer = [0_u8; 4096];
    let mut expected = None;
    loop {
        let size = stream.read(&mut buffer).unwrap();
        assert!(size > 0);
        request.extend_from_slice(&buffer[..size]);
        if expected.is_none()
            && let Some(start) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n")
        {
            let headers = String::from_utf8_lossy(&request[..start]);
            let size = headers
                .lines()
                .find_map(|line| {
                    line.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|value| value.trim().parse::<usize>().unwrap())
                })
                .unwrap();
            expected = Some((start + 4, size));
        }
        if let Some((start, size)) = expected
            && request.len() >= start + size
        {
            return serde_json::from_slice(&request[start..start + size]).unwrap();
        }
    }
}

fn mock_agent_status(
    responses: Vec<(u16, Value)>,
    retry_after_seconds: u64,
) -> (
    String,
    std::sync::mpsc::Receiver<Value>,
    std::thread::JoinHandle<()>,
) {
    use std::io::Write;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        for (status, body) in responses {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let request = read_mock_request(&mut stream);
            let streaming = request["stream"] == true && status == 200;
            let protocol = if request.get("input").is_some() {
                ApiProtocol::Responses
            } else {
                ApiProtocol::ChatCompletions
            };
            sender.send(request).unwrap();
            let body = if streaming {
                stream_fixture(body, protocol)
            } else {
                body.to_string()
            };
            let content_type = if streaming {
                "text/event-stream"
            } else {
                "application/json"
            };
            write!(stream, "HTTP/1.1 {status} Test\r\nContent-Type: {content_type}\r\nRetry-After: {retry_after_seconds}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    (format!("http://{address}/v1"), receiver, handle)
}

pub(super) fn stream_fixture(mut response: Value, protocol: ApiProtocol) -> String {
    if protocol == ApiProtocol::Responses {
        return format!(
            "event: response.{}\ndata: {}\n\n",
            response["status"].as_str().unwrap_or("completed"),
            json!({"type":format!("response.{}",response["status"].as_str().unwrap_or("completed")),"response":response})
        );
    }
    if let Some(choices) = response["choices"].as_array_mut() {
        for (index, choice) in choices.iter_mut().enumerate() {
            choice["index"] = json!(index);
            if let Some(message) = choice
                .as_object_mut()
                .and_then(|choice| choice.remove("message"))
            {
                choice["delta"] = message;
            }
            if let Some(calls) = choice["delta"]["tool_calls"].as_array_mut() {
                for (index, call) in calls.iter_mut().enumerate() {
                    call["index"] = json!(index);
                }
            }
        }
    }
    format!("data: {response}\n\ndata: [DONE]\n\n")
}

fn slow_agent(
    protocol: ApiProtocol,
    delay: Duration,
    delay_body: bool,
) -> (
    String,
    tokio::sync::oneshot::Receiver<()>,
    std::thread::JoinHandle<()>,
) {
    use std::io::Write;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (ready, received) = tokio::sync::oneshot::channel();
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let request = read_mock_request(&mut stream);
        let body = match protocol {
            ApiProtocol::ChatCompletions => {
                json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"ok"}}]})
            }
            ApiProtocol::Responses => {
                json!({"status":"completed","output":[{"type":"message","status":"completed","role":"assistant","content":[{"type":"output_text","text":"ok"}]}]})
            }
        };
        let streaming = request["stream"] == true;
        let body = if streaming {
            stream_fixture(body, protocol)
        } else {
            body.to_string()
        };
        let content_type = if streaming {
            "text/event-stream"
        } else {
            "application/json"
        };
        let headers = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        if delay_body {
            let _ = stream.write_all(headers.as_bytes());
        }
        let _ = ready.send(());
        std::thread::sleep(delay);
        if !delay_body {
            let _ = stream.write_all(headers.as_bytes());
        }
        let _ = stream.write_all(body.as_bytes());
    });
    (format!("http://{address}/v1"), received, handle)
}

#[tokio::test]
async fn adaptation_deadline_overrides_only_the_actual_analysis_request() {
    let ignore_retry = |_: &ProviderError, _: u64| {};
    for protocol in [ApiProtocol::ChatCompletions, ApiProtocol::Responses] {
        for mode in [
            CompletionMode::Analysis,
            CompletionMode::Review(&ignore_retry),
            CompletionMode::Standard,
            CompletionMode::ConnectionTest,
        ] {
            let (endpoint, _ready, server) =
                slow_agent(protocol, Duration::from_millis(400), false);
            let mut provider = local_agent(endpoint, protocol);
            provider.request_timeout = Duration::from_millis(100);
            provider.analysis_first_response_timeout = Duration::from_secs(5);
            let cancellation = CancellationToken::new();
            let mut messages = agent_messages();
            messages[1]["content"] = json!("Inspect resources ".repeat(1024));
            let result = match mode {
                CompletionMode::Analysis => provider
                    .complete_agent(&messages, &agent_tools(), &[], 128, &cancellation)
                    .await
                    .map(|_| ()),
                CompletionMode::Review(on_retry) => provider
                    .complete_review(&messages, &agent_tools(), 128, &cancellation, on_retry)
                    .await
                    .map(|_| ()),
                CompletionMode::Standard => provider
                    .complete(&messages, None, 128, &cancellation)
                    .await
                    .map(|_| ()),
                CompletionMode::ConnectionTest => {
                    provider
                        .test_connection(ConnectionTestKind::Analysis, &cancellation)
                        .await
                }
            };
            if mode.streams() {
                result.unwrap();
            } else {
                let error = result.unwrap_err();
                assert_eq!(error.diagnostic.code, "request-timeout");
                assert!(error.outcome_unknown);
            }
            assert_eq!(provider.request_count(), 1);
            server.join().unwrap();
        }
    }
}

#[tokio::test]
async fn analysis_deadline_covers_headers_and_body_without_replaying_unknown_results() {
    for delay_body in [false, true] {
        let (endpoint, _ready, server) = slow_agent(
            ApiProtocol::ChatCompletions,
            Duration::from_millis(400),
            delay_body,
        );
        let mut provider = local_agent(endpoint, ApiProtocol::ChatCompletions);
        provider.analysis_first_response_timeout = Duration::from_millis(100);
        let error = provider
            .complete_agent(
                &agent_messages(),
                &agent_tools(),
                &[],
                128,
                &CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(error.diagnostic.code, "request-timeout");
        assert!(error.outcome_unknown);
        assert_eq!(provider.request_count(), 1);
        assert_eq!(provider.request_metrics().failed_requests, 1);
        server.join().unwrap();
    }
}

#[tokio::test]
async fn analysis_queue_wait_is_outside_the_request_deadline_and_api_metrics() {
    let (endpoint, _ready, server) = slow_agent(
        ApiProtocol::ChatCompletions,
        Duration::from_millis(30),
        false,
    );
    let mut provider = local_agent(endpoint, ApiProtocol::ChatCompletions);
    provider.analysis_first_response_timeout = Duration::from_millis(500);
    let permit = provider
        .account_limiter
        .acquire(
            provider.max_concurrency(),
            &CancellationToken::new(),
            &Mutex::new(RequestMetrics::default()),
        )
        .await
        .unwrap();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(800)).await;
        drop(permit);
    });
    provider
        .complete_agent(
            &agent_messages(),
            &agent_tools(),
            &[],
            128,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let metrics = provider.request_metrics();
    assert!(metrics.waiting_ms >= 700);
    assert!(metrics.api_ms < 500);
    server.join().unwrap();
}

#[tokio::test]
async fn analysis_cancellation_interrupts_queue_headers_and_body() {
    for delay_body in [false, true] {
        let (endpoint, ready, server) = slow_agent(
            ApiProtocol::ChatCompletions,
            Duration::from_secs(1),
            delay_body,
        );
        let provider = local_agent(endpoint, ApiProtocol::ChatCompletions);
        let cancellation = CancellationToken::new();
        let stop = cancellation.clone();
        tokio::spawn(async move {
            ready.await.unwrap();
            stop.cancel();
        });
        let error = tokio::time::timeout(
            Duration::from_secs(3),
            provider.complete_agent(&agent_messages(), &agent_tools(), &[], 128, &cancellation),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert!(error.is_cancelled());
        assert_eq!(provider.request_count(), 1);
        server.join().unwrap();
    }
    let provider = local_agent("http://127.0.0.1:1/v1".into(), ApiProtocol::ChatCompletions);
    let _permit = provider
        .account_limiter
        .acquire(
            provider.max_concurrency(),
            &CancellationToken::new(),
            &Mutex::new(RequestMetrics::default()),
        )
        .await
        .unwrap();
    let cancellation = CancellationToken::new();
    cancellation.cancel();
    assert!(
        provider
            .complete_agent(&agent_messages(), &agent_tools(), &[], 128, &cancellation)
            .await
            .unwrap_err()
            .is_cancelled()
    );
    assert_eq!(provider.request_count(), 0);
}

#[tokio::test]
async fn connection_tests_use_the_configured_protocol_and_translation_format_once() {
    for protocol in [ApiProtocol::ChatCompletions, ApiProtocol::Responses] {
        for format in [TranslationFormat::JsonBatch, TranslationFormat::PlainText] {
            let text = if format == TranslationFormat::PlainText {
                "你好。"
            } else {
                r#"{"0":"你好。"}"#
            };
            let response = match protocol {
                ApiProtocol::ChatCompletions => {
                    json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":text}}],"usage":{"prompt_tokens":12,"completion_tokens":4}})
                }
                ApiProtocol::Responses => {
                    json!({"status":"completed","output":[{"type":"message","status":"completed","role":"assistant","content":[{"type":"output_text","text":text}]}],"usage":{"input_tokens":12,"output_tokens":4}})
                }
            };
            let (endpoint, requests, server) = mock_agent(vec![response]);
            let provider = OpenAiProvider::new(ProviderSettings {
                endpoint,
                api_key: String::new(),
                model: "test-model".into(),
                protocol,
                translation_format: format,
                analysis_reasoning_effort: Some("max".into()),
                max_concurrency: None,
            })
            .unwrap();
            provider
                .test_connection(ConnectionTestKind::Translation, &CancellationToken::new())
                .await
                .unwrap();
            let request = requests.recv().unwrap();
            server.join().unwrap();
            assert!(request.get("tools").is_none());
            assert!(
                request.get("reasoning").is_none() && request.get("reasoning_effort").is_none()
            );
            let limit = if protocol == ApiProtocol::Responses {
                "max_output_tokens"
            } else if format == TranslationFormat::PlainText {
                "max_tokens"
            } else {
                "max_completion_tokens"
            };
            assert_eq!(request[limit], 512);
            assert_eq!(provider.request_metrics().requests, 1);
            assert_eq!(
                (
                    provider.request_metrics().input_tokens,
                    provider.request_metrics().output_tokens
                ),
                (12, 4)
            );
        }
    }
}

#[tokio::test]
async fn analysis_connection_tests_require_a_real_tool_call_for_both_protocols() {
    for protocol in [ApiProtocol::ChatCompletions, ApiProtocol::Responses] {
        let response = match protocol {
            ApiProtocol::ChatCompletions => {
                json!({"choices":[{"finish_reason":"tool_calls","message":{"role":"assistant","tool_calls":[{"id":"test-call","type":"function","function":{"name":"connection_check","arguments":"{\"value\":\"ok\"}"}}]}}]})
            }
            ApiProtocol::Responses => {
                json!({"status":"completed","output":[{"type":"function_call","id":"output-call","call_id":"test-call","name":"connection_check","arguments":"{\"value\":\"ok\"}"}]})
            }
        };
        let (endpoint, requests, server) = mock_agent(vec![response]);
        let provider = local_agent(endpoint, protocol);
        provider
            .test_connection(ConnectionTestKind::Analysis, &CancellationToken::new())
            .await
            .unwrap();
        let request = requests.recv().unwrap();
        server.join().unwrap();
        assert_eq!(request["tools"].as_array().unwrap().len(), 1);
        assert_eq!(provider.request_metrics().requests, 1);
        if protocol == ApiProtocol::Responses {
            assert_eq!(request["reasoning"]["effort"], "high");
        } else {
            assert_eq!(request["reasoning_effort"], "high");
        }

        let (endpoint, _requests, server) = mock_agent(vec![match protocol {
            ApiProtocol::ChatCompletions => {
                json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"ok"}}]})
            }
            ApiProtocol::Responses => {
                json!({"status":"completed","output":[{"type":"message","status":"completed","role":"assistant","content":[{"type":"output_text","text":"ok"}]}]})
            }
        }]);
        let error = local_agent(endpoint, protocol)
            .test_connection(ConnectionTestKind::Analysis, &CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(error.diagnostic.code, "connection-tool-call");
        server.join().unwrap();
    }
}

#[tokio::test]
async fn connection_test_cancellation_stops_an_in_flight_request() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let provider = local_agent(
        format!("http://{}/v1", listener.local_addr().unwrap()),
        ApiProtocol::ChatCompletions,
    );
    let cancellation = CancellationToken::new();
    let stop = cancellation.clone();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut buffer = [0; 4096];
        assert!(stream.read(&mut buffer).unwrap() > 0);
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 1000\r\n\r\n").unwrap();
        stop.cancel();
    });
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        provider.test_connection(ConnectionTestKind::Analysis, &cancellation),
    )
    .await
    .unwrap();
    server.join().unwrap();
    assert!(result.unwrap_err().is_cancelled());
    assert_eq!(provider.request_metrics().requests, 1);
}

#[tokio::test]
async fn connection_tests_return_the_first_http_error() {
    for status in [401, 429, 503] {
        let (endpoint, requests, server) = mock_agent_status(
            vec![(status, json!({"error":{"message":"fixture failure"}}))],
            0,
        );
        let provider = local_agent(endpoint, ApiProtocol::ChatCompletions);
        let error = provider
            .test_connection(ConnectionTestKind::Analysis, &CancellationToken::new())
            .await
            .unwrap_err();
        server.join().unwrap();
        assert_eq!(error.status_code, Some(status));
        assert_eq!(requests.try_iter().count(), 1);
        assert_eq!(provider.request_metrics().requests, 1);
    }
    let provider = local_agent("http://127.0.0.1:1/v1".into(), ApiProtocol::ChatCompletions);
    let cancellation = CancellationToken::new();
    cancellation.cancel();
    assert!(
        provider
            .test_connection(ConnectionTestKind::Translation, &cancellation)
            .await
            .unwrap_err()
            .is_cancelled()
    );
    assert_eq!(provider.request_metrics().requests, 0);
}

#[tokio::test]
async fn agent_requests_forward_max_and_custom_reasoning_effort_for_both_protocols() {
    for protocol in [ApiProtocol::ChatCompletions, ApiProtocol::Responses] {
        for effort in [Some("max"), Some("provider_Custom-7"), None] {
            let response = match protocol {
                ApiProtocol::ChatCompletions => {
                    json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"Complete"}}]})
                }
                ApiProtocol::Responses => {
                    json!({"status":"completed","output":[{"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"Complete"}]}]})
                }
            };
            let server = mock_agent(vec![response.clone(), response]);
            let provider = OpenAiProvider::new(ProviderSettings {
                endpoint: server.0,
                api_key: String::new(),
                model: "local-agent".into(),
                protocol,
                translation_format: TranslationFormat::PlainText,
                analysis_reasoning_effort: effort.map(str::to_owned),
                max_concurrency: None,
            })
            .unwrap();
            provider
                .complete_agent(
                    &agent_messages(),
                    &agent_tools(),
                    &[],
                    128,
                    &CancellationToken::new(),
                )
                .await
                .unwrap();
            let request = server.1.recv().unwrap();
            let sent = match protocol {
                ApiProtocol::ChatCompletions => request["reasoning_effort"].as_str(),
                ApiProtocol::Responses => request["reasoning"]["effort"].as_str(),
            };
            assert_eq!(sent, effort);
            let summary = provider
                .complete_analysis_text(&agent_messages(), 128, &CancellationToken::new())
                .await
                .unwrap();
            assert_eq!(summary.text, "Complete");
            let request = server.1.recv().unwrap();
            assert_eq!(request["stream"], true);
            assert!(request.get("tools").is_none());
            assert!(request.get("tool_choice").is_none());
            match protocol {
                ApiProtocol::ChatCompletions => {
                    assert_eq!(request["reasoning_effort"].as_str(), effort);
                    assert_eq!(request["max_completion_tokens"], 128);
                    assert!(request.get("max_tokens").is_none());
                    assert!(request.get("temperature").is_none());
                }
                ApiProtocol::Responses => {
                    assert_eq!(request["reasoning"]["effort"].as_str(), effort);
                    assert_eq!(request["instructions"], agent_messages()[0]["content"]);
                    assert_eq!(request["input"], json!([agent_messages()[1]]));
                    assert_eq!(request["max_output_tokens"], 128);
                }
            }
            server.2.join().unwrap();
        }
    }
}

#[tokio::test]
async fn request_count_includes_rate_limit_retries_but_not_cancelled_queue_entries() {
    let server = mock_agent_status(
        vec![
            (429, json!({})),
            (429, json!({})),
            (
                200,
                json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"公开说明"}}]}),
            ),
        ],
        0,
    );
    let provider = local_agent(server.0, ApiProtocol::ChatCompletions);
    provider
        .complete_agent(
            &agent_messages(),
            &agent_tools(),
            &[],
            128,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(provider.request_count(), 3);
    let metrics = provider.request_metrics();
    assert_eq!(
        (
            metrics.requests,
            metrics.failed_requests,
            metrics.usage_requests
        ),
        (3, 2, 0)
    );
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(
        provider
            .complete_agent(&agent_messages(), &agent_tools(), &[], 128, &cancelled)
            .await
            .is_err()
    );
    assert_eq!(provider.request_count(), 3);
    server.2.join().unwrap();
}

#[tokio::test]
async fn tool_requests_retry_http_server_errors_with_the_original_payload() {
    for protocol in [ApiProtocol::ChatCompletions, ApiProtocol::Responses] {
        let reply = match protocol {
            ApiProtocol::ChatCompletions => {
                json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"Ready"}}]})
            }
            ApiProtocol::Responses => {
                json!({"status":"completed","output":[{"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"Ready"}]}]})
            }
        };
        for streaming in [true, false] {
            let (endpoint, requests, server) = mock_agent_status(
                vec![(502, json!({})), (503, json!({})), (200, reply.clone())],
                0,
            );
            let provider = local_agent(endpoint, protocol);
            let messages = agent_messages();
            let tools = agent_tools();
            let cancellation = CancellationToken::new();
            let completion = if streaming {
                provider
                    .complete_agent(&messages, &tools, &[], 128, &cancellation)
                    .await
            } else {
                provider
                    .complete(&messages, Some(&tools), 128, &cancellation)
                    .await
            }
            .unwrap();
            assert_eq!(completion.text, "Ready");
            server.join().unwrap();
            let requests: Vec<_> = requests.try_iter().collect();
            assert_eq!(requests.len(), 3);
            assert_eq!(requests[0]["stream"], streaming);
            assert_eq!(requests[0], requests[1]);
            assert_eq!(requests[1], requests[2]);
            let metrics = provider.request_metrics();
            assert_eq!((metrics.requests, metrics.failed_requests), (3, 2));
        }
    }
}

#[tokio::test]
async fn tool_requests_return_the_last_http_error_when_retries_are_exhausted() {
    let (endpoint, _requests, server) = mock_agent_status(
        vec![(500, json!({})), (429, json!({})), (504, json!({}))],
        0,
    );
    let provider = local_agent(endpoint, ApiProtocol::ChatCompletions);
    let error = provider
        .complete_agent(
            &agent_messages(),
            &agent_tools(),
            &[],
            128,
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.status_code, Some(504));
    assert!(error.outcome_unknown);
    let metrics = provider.request_metrics();
    assert_eq!((metrics.requests, metrics.failed_requests), (3, 3));
    server.join().unwrap();
}

#[tokio::test]
async fn analysis_cancellation_interrupts_http_server_error_backoff() {
    let (endpoint, _requests, server) = mock_agent_status(vec![(503, json!({}))], 30);
    let provider = local_agent(endpoint, ApiProtocol::ChatCompletions);
    let cancellation = CancellationToken::new();
    let cancel_during_backoff = async {
        while provider.request_metrics().failed_requests == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        cancellation.cancel();
    };
    let messages = agent_messages();
    let tools = agent_tools();
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            provider.complete_agent(&messages, &tools, &[], 128, &cancellation),
            cancel_during_backoff
        )
    })
    .await
    .unwrap();
    assert!(result.unwrap_err().is_cancelled());
    assert_eq!(provider.request_count(), 1);
    server.join().unwrap();
}

#[tokio::test]
async fn request_metrics_count_rejected_responses_once_and_keep_missing_usage_unknown() {
    for protocol in [ApiProtocol::ChatCompletions, ApiProtocol::Responses] {
        let usage = match protocol {
            ApiProtocol::ChatCompletions => {
                json!({"prompt_tokens":100,"completion_tokens":20,"prompt_cache_hit_tokens":80})
            }
            ApiProtocol::Responses => {
                json!({"input_tokens":100,"output_tokens":20,"input_tokens_details":{"cached_tokens":80}})
            }
        };
        let rejected = match protocol {
            ApiProtocol::ChatCompletions => {
                json!({"choices":[{"finish_reason":"length","message":{"role":"assistant","content":"partial"}}],"usage":usage})
            }
            ApiProtocol::Responses => {
                json!({"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"output":[],"usage":usage})
            }
        };
        let valid = match protocol {
            ApiProtocol::ChatCompletions => {
                json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"complete"}}]})
            }
            ApiProtocol::Responses => {
                json!({"status":"completed","output":[{"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"complete"}]}]})
            }
        };
        let server = mock_agent(vec![rejected, valid]);
        let provider = local_agent(server.0, protocol);
        assert!(
            provider
                .complete_agent(
                    &agent_messages(),
                    &agent_tools(),
                    &[],
                    128,
                    &CancellationToken::new()
                )
                .await
                .is_err()
        );
        provider
            .clone()
            .complete_agent(
                &agent_messages(),
                &agent_tools(),
                &[],
                128,
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        let metrics = provider.request_metrics();
        assert_eq!(
            (
                metrics.requests,
                metrics.failed_requests,
                metrics.usage_requests,
                metrics.cache_requests
            ),
            (2, 1, 1, 1)
        );
        assert_eq!(
            (
                metrics.input_tokens,
                metrics.output_tokens,
                metrics.cached_tokens,
                metrics.cache_input_tokens
            ),
            (100, 20, 80, 100)
        );
        server.2.join().unwrap();
    }
}

#[tokio::test]
async fn agent_chat_accepts_full_catalog_names_and_retains_provider_message() {
    let original = json!({"role":"assistant","content":null,"reasoning_content":"retained provider reasoning",
        "tool_calls":[{"id":"call-hidden","type":"function","function":{"name":"hidden_tool","arguments":"{}"}}]});
    let server = mock_agent(vec![
        json!({"id":"chat-id","choices":[{"finish_reason":"tool_calls","message":original}],"usage":{"prompt_tokens":9,"completion_tokens":4}}),
    ]);
    let provider = local_agent(server.0, ApiProtocol::ChatCompletions);
    let mut history = agent_messages();
    history.push(json!({"role":"assistant","content":null,"tool_calls":[{"id":"old-call","type":"function","function":{"name":"hidden_tool","arguments":"{}"}}]}));
    history.push(json!({"role":"tool","tool_call_id":"old-call","content":"done"}));
    let completion = provider
        .complete_agent(
            &history,
            &agent_tools(),
            &["hidden_tool".into()],
            128,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(completion.provider_data, Some(original));
    assert_eq!(completion.tool_calls[0].name, "hidden_tool");
    assert_eq!(completion.request_id.as_deref(), Some("chat-id"));
    let request = server.1.recv().unwrap();
    assert_eq!(request["messages"][0]["role"], "system");
    assert_eq!(request["tools"].as_array().unwrap().len(), 1);
    assert_eq!(request["tools"][0]["function"]["strict"], false);
    assert_eq!(request["reasoning_effort"], "high");
    server.2.join().unwrap();
}

#[tokio::test]
async fn agent_chat_rejects_invalid_calls_with_usage_and_request_id() {
    let call = json!({"id":"call-a","type":"function","function":{"name":"read","arguments":"{}"}});
    let valid = json!({"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[call]}});
    let mut invalid = Vec::new();
    for (path, value) in [
        ("name", json!("unknown_tool")),
        ("arguments", json!("[]")),
        ("arguments", json!(r#"{"nested":[{"x":1,"x":2}]}"#)),
    ] {
        let mut choice = valid.clone();
        choice["message"]["tool_calls"][0]["function"][path] = value;
        invalid.push((choice, "agent-tool-format"));
    }
    let mut duplicate = valid.clone();
    duplicate["message"]["tool_calls"] = json!([call, call]);
    invalid.push((duplicate, "agent-tool-format"));
    let mut id = valid.clone();
    id["message"]["tool_calls"][0]["id"] = json!("bad id");
    invalid.push((id, "agent-tool-format"));
    let mut unsupported = valid.clone();
    unsupported["message"]["tool_calls"][0]["type"] = json!("other");
    invalid.push((unsupported, "agent-tool-format"));
    let mut finish = valid.clone();
    finish["finish_reason"] = json!("stop");
    invalid.push((finish, "chat-incomplete"));
    invalid.push((
        json!({"finish_reason":"tool_calls","message":{"role":"assistant","content":"text"}}),
        "chat-incomplete",
    ));
    invalid.push((
        json!({"finish_reason":"stop","message":{"role":"assistant","content":[]}}),
        "agent-tool-format",
    ));
    invalid.push((
        json!({"finish_reason":"stop","message":{"role":"user","content":"text"}}),
        "agent-tool-format",
    ));
    invalid.push((json!({"finish_reason":"stop","message":{"role":"assistant","content":"I cannot help with this request."}}), "model-refusal"));
    let server = mock_agent(invalid.iter().map(|(choice, _)| json!({"id":"failed-call","choices":[choice],"usage":{"prompt_tokens":9,"completion_tokens":4}})).collect());
    let provider = local_agent(server.0, ApiProtocol::ChatCompletions);
    for (_, code) in invalid {
        let error = provider
            .complete_agent(
                &agent_messages(),
                &agent_tools(),
                &[],
                128,
                &CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(error.diagnostic.code, code);
        assert_eq!(
            (error.usage.input_tokens, error.usage.output_tokens),
            (9, 4)
        );
        assert_eq!(error.diagnostic.request_id.as_deref(), Some("failed-call"));
        server.1.recv().unwrap();
    }
    server.2.join().unwrap();
}

#[tokio::test]
async fn agent_responses_replays_raw_output_and_separates_instructions() {
    let output = json!([{"type":"reasoning","id":"reason-id","encrypted_content":"opaque"},
        {"type":"function_call","id":"item-id","call_id":"call-a","name":"read","arguments":"{}","status":"completed","provider_extension":"retained"}]);
    let server = mock_agent(vec![
        json!({"status":"completed","output":output}),
        json!({"status":"completed","output":[{"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"Complete"}]}]}),
    ]);
    let provider = local_agent(server.0, ApiProtocol::Responses);
    let completion = provider
        .complete_agent(
            &agent_messages(),
            &agent_tools(),
            &[],
            128,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(completion.provider_data, Some(output.clone()));
    let first = server.1.recv().unwrap();
    assert_eq!(first["instructions"], "Agent instructions");
    assert_eq!(first["input"].as_array().unwrap().len(), 1);
    assert_eq!(first["include"][0], "reasoning.encrypted_content");
    assert_eq!(first["tools"][0]["strict"], false);
    assert_eq!(first["reasoning"]["effort"], "high");
    assert_eq!(first["store"], false);
    let mut replay = agent_messages();
    replay.extend(completion.output_items);
    replay.push(json!({"role":"tool","tool_call_id":"call-a","content":"read result"}));
    assert_eq!(
        provider
            .complete_agent(&replay, &agent_tools(), &[], 128, &CancellationToken::new())
            .await
            .unwrap()
            .text,
        "Complete"
    );
    let second = server.1.recv().unwrap();
    assert_eq!(second["input"][1], output[0]);
    assert_eq!(second["input"][2], output[1]);
    assert_eq!(
        second["input"][3],
        json!({"type":"function_call_output","call_id":"call-a","output":"read result"})
    );
    server.2.join().unwrap();
}

#[tokio::test]
async fn agent_responses_rejects_incomplete_and_unsupported_output() {
    let invalid = vec![
        (json!({"output":[]}), "stream-format", true),
        (
            json!({"status":"in_progress","output":[]}),
            "stream-incomplete",
            true,
        ),
        (
            json!({"status":"completed","output":[{"type":"function_call","call_id":"a","name":"read","arguments":"{}","status":"in_progress"}]}),
            "agent-tool-format",
            false,
        ),
        (
            json!({"status":"completed","output":[{"type":"web_search_call"}]}),
            "agent-tool-format",
            false,
        ),
        (
            json!({"status":"completed","output":[{"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":4}]}]}),
            "agent-tool-format",
            false,
        ),
    ];
    let server = mock_agent(invalid.iter().map(|(body, _, _)| body.clone()).collect());
    let provider = local_agent(server.0, ApiProtocol::Responses);
    for (_, code, unknown) in invalid {
        let error = provider
            .complete_agent(
                &agent_messages(),
                &agent_tools(),
                &[],
                128,
                &CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(error.diagnostic.code, code);
        assert_eq!(error.outcome_unknown, unknown);
        server.1.recv().unwrap();
    }
    server.2.join().unwrap();
}

#[test]
fn agent_arguments_require_unique_object_properties_with_bounded_depth() {
    for invalid in [
        "[]",
        "null",
        "{} {}",
        r#"{"x":1,"x":2}"#,
        r#"{"x":[{"a":1,"a":2}]}"#,
    ] {
        assert!(!valid_tool_arguments(invalid), "{invalid}");
    }
    assert!(valid_tool_arguments(
        r#"{"x":[null,true,1,1.5,"text",{"a":2}]}"#
    ));
    let nested = |depth: usize| format!("{}0{}", "{\"x\":".repeat(depth), "}".repeat(depth));
    assert!(valid_tool_arguments(&nested(32)));
    assert!(!valid_tool_arguments(&nested(33)));
}

#[test]
fn agent_requests_reject_invalid_tools_and_historical_calls() {
    let mut tools = agent_tools();
    tools.push(tools[0].clone());
    assert!(agent_tool_names(&tools, &[]).is_err());
    assert!(agent_tool_names(&agent_tools(), &["invalid name".into()]).is_err());
    let names = agent_tool_names(&agent_tools(), &[]).unwrap();
    let mut messages = agent_messages();
    messages.push(json!({"role":"assistant","content":"","tool_calls":[{"id":"a","function":{"name":"unknown","arguments":"{}"}}]}));
    assert!(validate_agent_messages(&messages, ApiProtocol::ChatCompletions, &names, 128).is_err());
    assert!(
        validate_agent_messages(&agent_messages(), ApiProtocol::ChatCompletions, &names, 0)
            .is_err()
    );
}

#[test]
fn retry_after_seconds_and_http_dates_are_bounded() {
    assert_eq!(retry_after("120"), Some(Duration::from_secs(30)));
    assert_eq!(retry_after("0"), Some(Duration::ZERO));
    assert_eq!(retry_after("invalid"), None);
    let future = (chrono::Utc::now() + chrono::Duration::seconds(120)).to_rfc2822();
    assert_eq!(retry_after(&future), Some(Duration::from_secs(30)));
}
#[test]
fn cached_tokens_remain_a_subset_of_input_usage() {
    let usage = read_usage(
        &json!({"usage":{"prompt_tokens":20,"completion_tokens":3,"prompt_tokens_details":{"cached_tokens":15}}}),
        ApiProtocol::ChatCompletions,
        1,
        1,
    );
    assert_eq!(
        (usage.input_tokens, usage.output_tokens, usage.cached_tokens),
        (20, 3, Some(15))
    );
}
#[test]
fn json_refusal_detection_does_not_inspect_id_to_dialogue_values() {
    assert!(refusal_text("抱歉，我无法翻译此内容。"));
    assert!(refusal_text("I'm sorry, I cannot translate this."));
    assert!(!refusal_text(r#"{"0":"I cannot help you."}"#));
}
#[test]
fn native_requests_keep_wire_format_for_both_protocols() {
    let messages = agent_messages();
    for (protocol, expected) in [
        (
            ApiProtocol::ChatCompletions,
            json!({"model":"local-agent","messages":messages,"stream":false,"max_completion_tokens":128}),
        ),
        (
            ApiProtocol::Responses,
            json!({"model":"local-agent","store":false,"stream":false,"max_output_tokens":128,"input":messages}),
        ),
    ] {
        let provider = local_agent("http://localhost".into(), protocol);
        let payload = provider
            .encode_request(&messages, None, Some(128), CompletionMode::Standard)
            .unwrap();
        assert_eq!(payload, serde_json::to_vec(&expected).unwrap());
    }
}

#[test]
fn chat_history_borrows_native_messages_and_converts_responses_parts() {
    let messages = agent_messages();
    assert!(matches!(chat_messages(&messages), Cow::Borrowed(_)));

    let image = json!({"type":"image_url","image_url":{"url":"data:example"}});
    let mixed = [
        json!({"role":"user","content":[{"type":"input_text","text":"inspect"},image]}),
        json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"first"}]}),
        json!({"type":"message","role":"assistant","content":" second"}),
    ];
    let replay = chat_messages(&mixed);
    assert_eq!(
        replay[0]["content"],
        json!([{"type":"text","text":"inspect"},image])
    );
    assert_eq!(
        replay[1],
        json!({"role":"assistant","content":"first second"})
    );
    assert_eq!(mixed[0]["content"][0]["type"], "input_text");
}

#[test]
fn protocol_switch_keeps_parallel_tool_call_ids_and_drops_encrypted_reasoning() {
    let history = [
        json!({"role":"system","content":"system"}),
        json!({"type":"reasoning","encrypted_content":"opaque"}),
        json!({"type":"function_call","call_id":"a","name":"read","arguments":"{}"}),
        json!({"type":"function_call","call_id":"b","name":"scan","arguments":"{}"}),
        json!({"type":"function_call_output","call_id":"a","output":"one"}),
        json!({"type":"function_call_output","call_id":"b","output":"two"}),
    ];
    let replay = chat_messages(&history);
    assert_eq!(replay.len(), 4);
    assert_eq!(replay[1]["tool_calls"].as_array().unwrap().len(), 2);
    assert_eq!(replay[1]["tool_calls"][1]["id"], "b");
    assert_eq!(replay[2]["tool_call_id"], "a");
    assert!(!serde_json::to_string(&replay).unwrap().contains("opaque"));
}

#[test]
fn batch_terminology_filtering_matches_source_context_and_speaker_only() {
    let terminology = BTreeMap::from([
        ("Alice".into(), "爱丽丝".into()),
        ("Bob".into(), "鲍勃".into()),
        ("Guild".into(), "公会".into()),
        ("Unused".into(), "未使用".into()),
    ]);
    let units = [TranslationUnit {
        id: "0".into(),
        resource_path: "story.txt".into(),
        locator: "0".into(),
        source_text: "Welcome to the Guild.".into(),
        context: "Intro with Bob".into(),
        speaker: Some("Alice".into()),
        kind: "dialogue".into(),
        protected_tokens: None,
        shared_text_group: None,
    }];
    let prepared = TranslationPolicy {
        terminology,
        ..Default::default()
    }
    .prepare(units.len());
    let filtered = prepared.batch_terms(&units);
    assert_eq!(filtered.len(), 3);
    assert_eq!(filtered.get("Alice"), Some(&"爱丽丝"));
    assert_eq!(filtered.get("Bob"), Some(&"鲍勃"));
    assert_eq!(filtered.get("Guild"), Some(&"公会"));
    assert!(!filtered.contains_key("Unused"));
}

#[test]
fn extracted_terms_parser_normalizes_and_deduplicates_entries() {
    let parsed = parse_extracted_terms(
        r#"```json
            {"terms":[
                {"source":"  アリス ","target":"爱丽丝","category":"character"},
                {"source":"アリス","target":"重复","category":"character"},
                {"source":"bad=key","target":"忽略","category":"term"},
                {"source":"Same","target":"Same","category":"term"},
                {"source":"王都","target":"王都城","category":"place"}
            ]}
            ```"#,
    )
    .unwrap();
    assert_eq!(
        parsed,
        vec![
            ExtractedTerm {
                source: "アリス".into(),
                target: "爱丽丝".into(),
                category: "角色".into(),
            },
            ExtractedTerm {
                source: "王都".into(),
                target: "王都城".into(),
                category: "地名/组织".into(),
            },
        ]
    );
}

#[tokio::test]
async fn extract_terminology_omits_output_limit_and_retries_with_fewer_samples_on_truncation() {
    use std::io::Write;
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let responses = vec![
        json!({
            "status": "incomplete",
            "incomplete_details": {"reason": "max_output_tokens"},
            "output": [],
            "usage": {"input_tokens": 500, "output_tokens": 16384, "input_tokens_details": {"cached_tokens": 200}}
        }),
        json!({
            "status": "completed",
            "output": [{
                "type": "message",
                "role": "assistant",
                "status": "completed",
                "content": [{
                    "type": "output_text",
                    "text": r#"{"terms":[{"source":"マイヤ","target":"玛雅","category":"character"}]}"#
                }]
            }],
            "usage": {"input_tokens": 260, "output_tokens": 45, "input_tokens_details": {"cached_tokens": 150}}
        }),
    ];
    let handle = std::thread::spawn(move || {
        let mut captured = Vec::new();
        for body in responses {
            let (mut stream, _) = listener.accept().unwrap();
            captured.push(read_mock_request(&mut stream));
            let body = body.to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
        }
        captured
    });

    let mut provider = OpenAiProvider::new(ProviderSettings {
        endpoint: format!("http://{address}/v1"),
        api_key: String::new(),
        model: "thinking-model".into(),
        protocol: ApiProtocol::Responses,
        translation_format: TranslationFormat::JsonBatch,
        analysis_reasoning_effort: None,
        max_concurrency: None,
    })
    .unwrap();
    provider.client = reqwest::Client::builder().no_proxy().build().unwrap();
    let samples: Vec<String> = (0..41).map(|index| format!("sample-{index}")).collect();
    let existing = BTreeMap::from([("Alice".into(), "爱丽丝".into())]);
    let speakers = [SpeakerSample {
        name: "マイヤ".into(),
        count: 2,
        samples: vec!["日記\n一".into()],
    }];
    let result = provider
        .extract_terminology(
            "简体中文",
            "自然",
            &existing,
            &speakers,
            &samples,
            &CancellationToken::new(),
        )
        .await
        .unwrap();

    let requests = handle.join().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests[0].get("max_output_tokens").is_none());
    assert!(requests[1].get("max_output_tokens").is_none());
    for (request, step) in requests.iter().zip([1, 2]) {
        let expected = json!({
            "targetLanguage": "简体中文",
            "style": "自然",
            "existingTerminology": existing,
            "speakers": speakers,
            "samples": samples.iter().step_by(step).collect::<Vec<_>>(),
        });
        assert_eq!(request["input"][1]["content"], expected.to_string());
    }
    assert_eq!(result.entries.len(), 1);
    assert_eq!(result.entries[0].source, "マイヤ");
    assert_eq!(result.usage.input_tokens, 760);
    assert_eq!(result.usage.output_tokens, 16_429);
    assert_eq!(result.usage.cached_tokens, Some(350));
}

#[tokio::test]
async fn shared_account_rate_limit_cooldown_blocks_peers_while_server_error_releases_slot() {
    use std::io::Write;
    use std::net::TcpListener;

    fn spawn_timed_mock(
        responses: Vec<(u16, Option<&'static str>, Value)>,
    ) -> (String, std::thread::JoinHandle<Vec<std::time::Instant>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let mut arrivals = Vec::new();
            for (status, retry_after_header, body) in responses {
                let (mut stream, _) = listener.accept().unwrap();
                arrivals.push(std::time::Instant::now());
                let request = read_mock_request(&mut stream);
                let streaming = request["stream"] == true && status == 200;
                let (content_type, body) = if streaming {
                    (
                        "text/event-stream",
                        stream_fixture(body, ApiProtocol::ChatCompletions),
                    )
                } else {
                    ("application/json", body.to_string())
                };
                let extra = retry_after_header
                    .map(|value| format!("Retry-After: {value}\r\n"))
                    .unwrap_or_default();
                let response = format!(
                    "HTTP/1.1 {status} Test\r\nContent-Type: {content_type}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).unwrap();
            }
            arrivals
        });
        (format!("http://{address}/v1"), handle)
    }

    let ok_chat = json!({
        "choices": [{
            "finish_reason": "tool_calls",
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": {"name": "read", "arguments": "{}"}
                }]
            }
        }]
    });

    let messages = agent_messages();
    let tools = agent_tools();
    let cancellation = CancellationToken::new();

    // 1. Account-wide 429 Retry-After must hold back peer B on the same key.
    let (endpoint_429, server_429) = spawn_timed_mock(vec![
        (429, Some("1"), json!({})),
        (200, None, ok_chat.clone()),
        (200, None, ok_chat.clone()),
    ]);
    let provider_a = local_agent(endpoint_429.clone(), ApiProtocol::ChatCompletions);
    let provider_b = local_agent(endpoint_429, ApiProtocol::ChatCompletions);
    let (res_a, res_b) = tokio::join!(
        provider_a.complete_agent(&messages, &tools, &[], 128, &cancellation),
        async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            provider_b
                .complete_agent(&messages, &tools, &[], 128, &cancellation)
                .await
        }
    );
    res_a.unwrap();
    res_b.unwrap();
    let arrivals_429 = server_429.join().unwrap();
    assert_eq!(arrivals_429.len(), 3);
    let gap_after_429 = arrivals_429[1].duration_since(arrivals_429[0]);
    assert!(
        gap_after_429 >= Duration::from_millis(850),
        "peer request fired too early during 429 cooldown: {gap_after_429:?}"
    );

    // 2. Non-429 server error (503) retry sleep must still release the slot for peer B.
    let (endpoint_503, server_503) = spawn_timed_mock(vec![
        (503, None, json!({})),
        (200, None, ok_chat.clone()),
        (200, None, ok_chat),
    ]);
    let provider_c = local_agent(endpoint_503.clone(), ApiProtocol::ChatCompletions);
    let provider_d = local_agent(endpoint_503, ApiProtocol::ChatCompletions);
    let (res_c, res_d) = tokio::join!(
        provider_c.complete_agent(&messages, &tools, &[], 128, &cancellation),
        async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            provider_d
                .complete_agent(&messages, &tools, &[], 128, &cancellation)
                .await
        }
    );
    res_c.unwrap();
    res_d.unwrap();
    let arrivals_503 = server_503.join().unwrap();
    assert_eq!(arrivals_503.len(), 3);
    let gap_after_503 = arrivals_503[1].duration_since(arrivals_503[0]);
    assert!(
        gap_after_503 < Duration::from_millis(600),
        "peer request should not wait for 503 retry backoff: {gap_after_503:?}"
    );
}

#[test]
fn json_batch_request_omits_empty_default_and_redundant_fields() {
    let units = vec![
        TranslationUnit {
            id: "u0".into(),
            resource_path: "seen1300.sdt".into(),
            locator: "0".into(),
            source_text: "「……！？ {name} ……」".into(),
            context: "seen1300.sdt".into(),
            speaker: None,
            kind: "dialogue".into(),
            protected_tokens: Some(vec!["{name}".into()]),
            shared_text_group: None,
        },
        TranslationUnit {
            id: "u1".into(),
            resource_path: "seen1300.sdt".into(),
            locator: "1".into(),
            source_text: "{tag}A{tag}".into(),
            context: "seen1300.sdt".into(),
            speaker: Some("Alice".into()),
            kind: "choice".into(),
            protected_tokens: Some(vec!["{tag}".into()]),
            shared_text_group: None,
        },
    ];
    let protected: Vec<_> = units
        .iter()
        .enumerate()
        .map(|(index, unit)| ProtectedText::new(unit, "{v", index))
        .collect();
    let policy = TranslationPolicy {
        target_language: "zh-CN".into(),
        style: "自然流畅".into(),
        terminology: BTreeMap::new(),
        version: "1".into(),
    };
    let feedback = BTreeMap::from([("u0".into(), Vec::new())]);
    let (system, data) = build_json_batch_request(
        &units,
        &protected,
        "{v",
        &policy,
        &BTreeMap::new(),
        &feedback,
    );
    assert!(system.contains("zh-CN"));
    assert!(system.contains("Style: 自然流畅"));
    let parsed: Value = serde_json::from_str(&data).unwrap();
    assert!(parsed.get("context").is_none());
    assert!(parsed.get("targetLanguage").is_none());
    assert!(parsed.get("style").is_none());
    assert!(parsed.get("terms").is_none());
    assert_eq!(parsed["items"]["0"], "「……！？ {v0_0} ……」");
    assert_eq!(parsed["items"]["1"], "{v1_0}A{v1_0}");

    let meta = parsed["meta"].as_object().unwrap();
    assert!(meta.get("0").is_none());
    let second = meta["1"].as_object().unwrap();
    assert_eq!(second["speaker"], "Alice");
    assert_eq!(second["kind"], "choice");
    assert_eq!(second["markers"], json!({"{v1_0}": 2}));
    assert!(second.get("feedback").is_none());

    // Pure dialogue batch without metadata omits `meta` and preserves numeric ID order ("2" before "10").
    let plain_units: Vec<_> = (0..11)
        .map(|i| TranslationUnit {
            id: format!("p{i}"),
            resource_path: "seen1300.sdt".into(),
            locator: i.to_string(),
            source_text: format!("line-{i}"),
            context: "seen1300.sdt".into(),
            speaker: None,
            kind: "dialogue".into(),
            protected_tokens: None,
            shared_text_group: None,
        })
        .collect();
    let plain_protected: Vec<_> = plain_units
        .iter()
        .enumerate()
        .map(|(index, unit)| ProtectedText::new(unit, "{v", index))
        .collect();
    let (_, plain_data) = build_json_batch_request(
        &plain_units,
        &plain_protected,
        "{v",
        &policy,
        &BTreeMap::new(),
        &BTreeMap::new(),
    );
    let plain_parsed: Value = serde_json::from_str(&plain_data).unwrap();
    assert!(plain_parsed.get("meta").is_none());
    assert!(plain_parsed.get("terms").is_none());
    assert!(plain_data.find("\"2\":").unwrap() < plain_data.find("\"10\":").unwrap());
    let legacy_items: serde_json::Map<_, _> = plain_units
        .iter()
        .enumerate()
        .map(|(i, unit)| (i.to_string(), json!(unit.source_text)))
        .collect();
    assert_eq!(plain_data, json!({"items": legacy_items}).to_string());

    // Retry feedback includes markers and terms while still omitting context.
    let retry_feedback = BTreeMap::from([("u0".into(), vec!["缺少占位符".into()])]);
    let (_, retry_data) = build_json_batch_request(
        &units,
        &protected,
        "{v",
        &policy,
        &BTreeMap::from([("Alice", "爱丽丝")]),
        &retry_feedback,
    );
    let retry_parsed: Value = serde_json::from_str(&retry_data).unwrap();
    assert!(retry_parsed.get("context").is_none());
    assert_eq!(retry_parsed["terms"], json!({"Alice": "爱丽丝"}));
    assert_eq!(retry_parsed["meta"]["0"]["markers"], json!({"{v0_0}": 1}));
    assert_eq!(retry_parsed["meta"]["0"]["feedback"], json!(["缺少占位符"]));
}

#[tokio::test]
async fn api_max_concurrency_is_enforced_globally_across_providers() {
    use std::io::Write;
    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_seen = Arc::new(AtomicUsize::new(0));
    let in_flight_server = Arc::clone(&in_flight);
    let max_seen_server = Arc::clone(&max_seen);
    let server = std::thread::spawn(move || {
        let mut handles = Vec::new();
        for _ in 0..4 {
            let (mut stream, _) = listener.accept().unwrap();
            let in_flight = Arc::clone(&in_flight_server);
            let max_seen = Arc::clone(&max_seen_server);
            handles.push(std::thread::spawn(move || {
                let current = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                max_seen.fetch_max(current, Ordering::SeqCst);
                let _ = read_mock_request(&mut stream);
                std::thread::sleep(Duration::from_millis(120));
                in_flight.fetch_sub(1, Ordering::SeqCst);
                let body = json!({
                    "choices": [{
                        "finish_reason": "stop",
                        "message": {"content": "{\"0\":\"你好\"}"}
                    }]
                })
                .to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).unwrap();
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
    });

    let make = |limit| {
        let mut provider = OpenAiProvider::new(ProviderSettings {
            endpoint: format!("http://{address}/v1"),
            api_key: "shared-key".into(),
            model: "parallel-model".into(),
            protocol: ApiProtocol::ChatCompletions,
            translation_format: TranslationFormat::JsonBatch,
            analysis_reasoning_effort: None,
            max_concurrency: Some(limit),
        })
        .unwrap();
        provider.client = reqwest::Client::builder().no_proxy().build().unwrap();
        provider
    };
    let provider_a = make(2);
    let provider_b = make(2);
    // Opening a connection test with another limit must not change pending projects.
    drop(make(1));
    assert_eq!(provider_a.max_concurrency(), 2);

    let unit = TranslationUnit {
        id: "u0".into(),
        resource_path: "a.txt".into(),
        locator: "0".into(),
        source_text: "Hello".into(),
        context: "a.txt".into(),
        speaker: None,
        kind: "dialogue".into(),
        protected_tokens: None,
        shared_text_group: None,
    };
    let policy = TranslationPolicy::default().prepare(1);
    let feedback = BTreeMap::new();
    let cancel = CancellationToken::new();

    let (r1, r2, r3, r4) = tokio::join!(
        provider_a.translate_batch(std::slice::from_ref(&unit), &policy, &feedback, &cancel),
        provider_a.translate_batch(std::slice::from_ref(&unit), &policy, &feedback, &cancel),
        provider_b.translate_batch(std::slice::from_ref(&unit), &policy, &feedback, &cancel),
        provider_b.translate_batch(std::slice::from_ref(&unit), &policy, &feedback, &cancel),
    );
    r1.unwrap();
    r2.unwrap();
    r3.unwrap();
    r4.unwrap();
    server.join().unwrap();
    assert_eq!(max_seen.load(Ordering::SeqCst), 2);
}

fn read_raw_mock_request(stream: &mut std::net::TcpStream) -> (Option<String>, Vec<u8>) {
    use std::io::Read;
    let mut request = Vec::new();
    let mut buffer = [0_u8; 4096];
    let mut expected = None;
    let mut encoding = None;
    loop {
        let size = stream.read(&mut buffer).unwrap();
        assert!(size > 0);
        request.extend_from_slice(&buffer[..size]);
        if expected.is_none()
            && let Some(start) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n")
        {
            let headers = String::from_utf8_lossy(&request[..start]);
            let length = headers
                .lines()
                .find_map(|line| {
                    line.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|value| value.trim().parse::<usize>().unwrap())
                })
                .unwrap();
            encoding = headers.lines().find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.trim()
                    .eq_ignore_ascii_case("content-encoding")
                    .then(|| value.trim().to_ascii_lowercase())
            });
            expected = Some((start + 4, length));
        }
        if let Some((start, size)) = expected
            && request.len() >= start + size
        {
            return (encoding, request[start..start + size].to_vec());
        }
    }
}

fn decode_mock_body(encoding: Option<&str>, raw_body: &[u8]) -> Value {
    use std::io::Read;
    if encoding == Some("gzip") {
        let mut decoder = flate2::read::GzDecoder::new(raw_body);
        let mut decoded = Vec::new();
        decoder.read_to_end(&mut decoded).unwrap();
        serde_json::from_slice(&decoded).unwrap()
    } else {
        serde_json::from_slice(raw_body).unwrap()
    }
}

fn large_agent_messages() -> Vec<Value> {
    vec![
        json!({"role": "system", "content": "Agent instructions"}),
        json!({"role": "user", "content": "Inspect repeated game script resources.\n".repeat(400)}),
    ]
}

fn responses_ok_body(text: &str) -> Value {
    json!({
        "status": "completed",
        "output": [{
            "type": "message",
            "status": "completed",
            "role": "assistant",
            "content": [{"type": "output_text", "text": text}]
        }],
        "usage": {"input_tokens": 100, "output_tokens": 5}
    })
}

fn chat_ok_body(text: &str) -> Value {
    json!({
        "choices": [{
            "finish_reason": "stop",
            "message": {"role": "assistant", "content": text}
        }],
        "usage": {"prompt_tokens": 100, "completion_tokens": 5}
    })
}

fn write_mock_http_response(
    stream: &mut std::net::TcpStream,
    status: u16,
    content_type: &str,
    body: &str,
) {
    use std::io::Write;
    let response = format!(
        "HTTP/1.1 {status} Test\r\nContent-Type: {content_type}\r\nRetry-After: 0\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).unwrap();
}

#[tokio::test]
async fn large_requests_compress_with_gzip_and_cache_endpoint_support() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        for (index, status) in [(0, 200_u16), (1, 200), (2, 400)] {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let (encoding, raw_body) = read_raw_mock_request(&mut stream);
            let parsed = decode_mock_body(encoding.as_deref(), &raw_body);
            tx.send((encoding, raw_body.len(), parsed["stream"] == true))
                .unwrap();
            if status == 200 {
                let body = stream_fixture(
                    responses_ok_body(&format!("ok-{index}")),
                    ApiProtocol::Responses,
                );
                write_mock_http_response(&mut stream, 200, "text/event-stream", &body);
            } else {
                write_mock_http_response(
                    &mut stream,
                    400,
                    "application/json",
                    r#"{"error":{"message":"bad request"}}"#,
                );
            }
        }
    });

    let mut provider = local_agent(format!("http://{address}/v1"), ApiProtocol::Responses);
    provider.client = reqwest::Client::builder().no_proxy().build().unwrap();
    provider.compress_loopback = true;
    let messages = large_agent_messages();
    let tools = agent_tools();
    let cancel = CancellationToken::new();

    let first = provider
        .complete_agent(&messages, &tools, &[], 128, &cancel)
        .await
        .unwrap();
    assert_eq!(first.text, "ok-0");
    assert_eq!(
        provider.request_compression_support(),
        RequestCompressionSupport::Supported
    );

    let second = provider
        .complete_agent(&messages, &tools, &[], 128, &cancel)
        .await
        .unwrap();
    assert_eq!(second.text, "ok-1");

    // Once gzip is confirmed supported, a later HTTP 400 must not retry uncompressed or downgrade.
    let err = provider
        .complete_agent(&messages, &tools, &[], 128, &cancel)
        .await
        .unwrap_err();
    assert_eq!(err.status_code, Some(400));
    assert_eq!(provider.request_count(), 3);
    assert_eq!(
        provider.request_compression_support(),
        RequestCompressionSupport::Supported
    );

    server.join().unwrap();
    let recorded: Vec<_> = rx.try_iter().collect();
    assert_eq!(recorded.len(), 3);
    for (encoding, wire_len, streaming) in recorded {
        assert_eq!(encoding.as_deref(), Some("gzip"));
        assert!(wire_len < REQUEST_COMPRESSION_MIN_BYTES / 2);
        assert!(streaming);
    }
}

#[tokio::test]
async fn unsupported_gzip_endpoint_falls_back_automatically_and_caches_uncompressed() {
    for (status, protocol) in [
        (415_u16, ApiProtocol::Responses),
        (400, ApiProtocol::Responses),
        (422, ApiProtocol::ChatCompletions),
        (501, ApiProtocol::ChatCompletions),
    ] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let (encoding, raw_body) = read_raw_mock_request(&mut stream);
                tx.send(encoding.clone()).unwrap();
                if encoding.is_some() {
                    write_mock_http_response(
                        &mut stream,
                        status,
                        "application/json",
                        r#"{"error":{"message":"gzip not supported"}}"#,
                    );
                    continue;
                }
                let parsed: Value = serde_json::from_slice(&raw_body).unwrap();
                if parsed["stream"] == true {
                    let body = stream_fixture(responses_ok_body("fallback-ok"), protocol);
                    write_mock_http_response(&mut stream, 200, "text/event-stream", &body);
                } else {
                    let body = chat_ok_body("fallback-ok").to_string();
                    write_mock_http_response(&mut stream, 200, "application/json", &body);
                }
            }
        });

        let make_provider = || {
            let mut provider = local_agent(format!("http://{address}/v1"), protocol);
            provider.client = reqwest::Client::builder().no_proxy().build().unwrap();
            provider.compress_loopback = true;
            provider
        };
        let provider = make_provider();
        let messages = large_agent_messages();
        let tools = agent_tools();
        let cancel = CancellationToken::new();

        let first = if protocol == ApiProtocol::Responses {
            provider
                .complete_agent(&messages, &tools, &[], 128, &cancel)
                .await
                .unwrap()
        } else {
            provider
                .complete(&messages, None, 128, &cancel)
                .await
                .unwrap()
        };
        assert_eq!(first.text, "fallback-ok");
        let metrics = provider.request_metrics();
        assert_eq!((metrics.requests, metrics.failed_requests, metrics.usage_requests), (2, 1, 1));
        assert_eq!(
            provider.request_compression_support(),
            RequestCompressionSupport::Unsupported
        );

        // A new provider pointing at the same endpoint must reuse the cached fallback state.
        let second_provider = make_provider();
        let second = if protocol == ApiProtocol::Responses {
            second_provider
                .complete_agent(&messages, &tools, &[], 128, &cancel)
                .await
                .unwrap()
        } else {
            second_provider
                .complete(&messages, None, 128, &cancel)
                .await
                .unwrap()
        };
        assert_eq!(second.text, "fallback-ok");
        assert_eq!(second_provider.request_count(), 1);

        server.join().unwrap();
        let encodings: Vec<_> = rx.try_iter().collect();
        assert_eq!(encodings, vec![Some("gzip".into()), None, None]);
    }
}

#[tokio::test]
async fn shared_bad_request_on_both_compressed_and_plain_does_not_poison_compression_cache() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        for attempt in 0..3 {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let (encoding, raw_body) = read_raw_mock_request(&mut stream);
            let _ = decode_mock_body(encoding.as_deref(), &raw_body);
            tx.send(encoding).unwrap();
            if attempt < 2 {
                write_mock_http_response(
                    &mut stream,
                    400,
                    "application/json",
                    r#"{"error":{"message":"invalid prompt"}}"#,
                );
            } else {
                let body = stream_fixture(responses_ok_body("recovered"), ApiProtocol::Responses);
                write_mock_http_response(&mut stream, 200, "text/event-stream", &body);
            }
        }
    });

    let mut provider = local_agent(format!("http://{address}/v1"), ApiProtocol::Responses);
    provider.client = reqwest::Client::builder().no_proxy().build().unwrap();
    provider.compress_loopback = true;
    let messages = large_agent_messages();
    let tools = agent_tools();
    let cancel = CancellationToken::new();

    let err = provider
        .complete_agent(&messages, &tools, &[], 128, &cancel)
        .await
        .unwrap_err();
    assert_eq!(err.status_code, Some(400));
    assert_eq!(
        provider.request_compression_support(),
        RequestCompressionSupport::Unknown
    );

    let ok = provider
        .complete_agent(&messages, &tools, &[], 128, &cancel)
        .await
        .unwrap();
    assert_eq!(ok.text, "recovered");
    assert_eq!(
        provider.request_compression_support(),
        RequestCompressionSupport::Supported
    );

    server.join().unwrap();
    let encodings: Vec<_> = rx.try_iter().collect();
    assert_eq!(encodings, vec![Some("gzip".into()), None, Some("gzip".into())]);
}

#[tokio::test]
async fn model_refusal_on_compressed_request_marks_compression_supported_without_fallback() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let (encoding, raw_body) = read_raw_mock_request(&mut stream);
        let _ = decode_mock_body(encoding.as_deref(), &raw_body);
        tx.send(encoding).unwrap();
        write_mock_http_response(
            &mut stream,
            400,
            "application/json",
            r#"{"error":{"code":"content_filter","message":"blocked"}}"#,
        );
    });

    let mut provider = local_agent(format!("http://{address}/v1"), ApiProtocol::ChatCompletions);
    provider.client = reqwest::Client::builder().no_proxy().build().unwrap();
    provider.compress_loopback = true;
    let err = provider
        .complete(&large_agent_messages(), None, 128, &CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(err.diagnostic.code, diagnostic_codes::MODEL_REFUSAL);
    assert_eq!(provider.request_count(), 1);
    assert_eq!(
        provider.request_compression_support(),
        RequestCompressionSupport::Supported
    );

    server.join().unwrap();
    assert_eq!(rx.recv().unwrap().as_deref(), Some("gzip"));
}

#[tokio::test]
async fn compressed_500_on_unknown_endpoint_retries_uncompressed_and_caches_unsupported() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        for _ in 0..3 {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let (encoding, raw_body) = read_raw_mock_request(&mut stream);
            tx.send(encoding.clone()).unwrap();
            if encoding.is_some() {
                write_mock_http_response(
                    &mut stream,
                    500,
                    "application/json",
                    r#"{"error":{"message":"decode failure"}}"#,
                );
                continue;
            }
            let _parsed: Value = serde_json::from_slice(&raw_body).unwrap();
            let body = stream_fixture(responses_ok_body("retry-ok"), ApiProtocol::Responses);
            write_mock_http_response(&mut stream, 200, "text/event-stream", &body);
        }
    });

    let mut provider = local_agent(format!("http://{address}/v1"), ApiProtocol::Responses);
    provider.client = reqwest::Client::builder().no_proxy().build().unwrap();
    provider.compress_loopback = true;
    let messages = large_agent_messages();
    let tools = agent_tools();
    let cancel = CancellationToken::new();

    let first = provider
        .complete_agent(&messages, &tools, &[], 128, &cancel)
        .await
        .unwrap();
    assert_eq!(first.text, "retry-ok");
    assert_eq!(
        provider.request_compression_support(),
        RequestCompressionSupport::Unsupported
    );

    let second = provider
        .complete_agent(&messages, &tools, &[], 128, &cancel)
        .await
        .unwrap();
    assert_eq!(second.text, "retry-ok");
    assert_eq!(provider.request_count(), 3);

    server.join().unwrap();
    let encodings: Vec<_> = rx.try_iter().collect();
    assert_eq!(encodings, vec![Some("gzip".into()), None, None]);
}

#[test]
fn small_incompressible_and_loopback_requests_skip_gzip() {
    assert!(compress_request_body(&vec![b'a'; REQUEST_COMPRESSION_MIN_BYTES - 1]).is_none());

    // Pseudo-random bytes do not shrink meaningfully and must skip compression.
    let mut state = 0x1234_5678_9abc_def0_u64;
    let mut random_like = Vec::with_capacity(REQUEST_COMPRESSION_MIN_BYTES * 2);
    for _ in 0..(REQUEST_COMPRESSION_MIN_BYTES * 2) {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        random_like.push((state >> 56) as u8);
    }
    assert!(compress_request_body(&random_like).is_none());

    let compressible = "Repeated dialogue line for gzip check.\n".repeat(400);
    let compressed = compress_request_body(compressible.as_bytes()).unwrap();
    assert!(compressed.len() < compressible.len() / 5);

    assert!(is_loopback_endpoint(&reqwest::Url::parse("http://127.0.0.1:8080/v1/responses").unwrap()));
    assert!(is_loopback_endpoint(&reqwest::Url::parse("http://localhost:8080/v1/responses").unwrap()));
    assert!(is_loopback_endpoint(&reqwest::Url::parse("http://[::1]:8080/v1/responses").unwrap()));
    assert!(!is_loopback_endpoint(&reqwest::Url::parse("https://m2.ilili.me/v1/responses").unwrap()));
    assert!(!is_loopback_endpoint(&reqwest::Url::parse("http://truenas.home:3430/v1/responses").unwrap()));

    let mut cache = RequestCompressionCache::default();
    for index in 0..(MAX_COMPRESSION_CACHE_ENTRIES + 4) {
        cache.record(
            &format!("https://host-{index}.example/v1/responses"),
            RequestCompressionSupport::Supported,
        );
    }
    assert_eq!(cache.entries.len(), MAX_COMPRESSION_CACHE_ENTRIES);
    assert_eq!(
        cache.get("https://host-0.example/v1/responses"),
        RequestCompressionSupport::Unknown
    );
    assert_eq!(
        cache.get(&format!(
            "https://host-{}.example/v1/responses",
            MAX_COMPRESSION_CACHE_ENTRIES + 3
        )),
        RequestCompressionSupport::Supported
    );
}
