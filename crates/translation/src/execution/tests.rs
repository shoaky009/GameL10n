use super::*;
use crate::provider::{ApiProtocol, ProviderSettings, TranslationFormat};
use crate::storage::{TranslationEdits, memory_key};
fn unit(id: &str, source: &str) -> TranslationUnit {
    TranslationUnit {
        id: id.into(),
        resource_path: "story".into(),
        locator: id.into(),
        source_text: source.into(),
        context: "scene".into(),
        speaker: None,
        kind: "dialogue".into(),
        protected_tokens: None,
        shared_text_group: None,
    }
}
fn provider() -> OpenAiProvider {
    OpenAiProvider::new(ProviderSettings {
        endpoint: "http://127.0.0.1:1/v1".into(),
        api_key: String::new(),
        model: "test".into(),
        protocol: ApiProtocol::ChatCompletions,
        translation_format: TranslationFormat::JsonBatch,
        analysis_reasoning_effort: None,
        max_concurrency: None,
    })
    .unwrap()
}
type MockServer = (
    String,
    std::sync::mpsc::Receiver<Value>,
    std::thread::JoinHandle<()>,
);

fn mock_once(status: u16, body: Value) -> MockServer {
    mock_sequence(vec![(status, body)])
}

fn mock_sequence(responses: Vec<(u16, Value)>) -> MockServer {
    mock_sequence_with_gate(responses, None)
}

fn mock_sequence_with_gate(
    responses: Vec<(u16, Value)>,
    after_first: Option<std::sync::mpsc::Receiver<()>>,
) -> MockServer {
    use std::io::Read;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        for (index, (status, body)) in responses.into_iter().enumerate() {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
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
                    sender
                        .send(serde_json::from_slice(&request[start..start + size]).unwrap())
                        .unwrap();
                    break;
                }
            }
            if index == 1
                && let Some(gate) = &after_first
            {
                gate.recv_timeout(Duration::from_secs(5)).unwrap();
            }
            let body = body.to_string();
            write!(stream,"HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nRetry-After: 0\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        }
    });
    (format!("http://{address}/v1"), receiver, handle)
}

fn local_provider(endpoint: String) -> OpenAiProvider {
    local_provider_with_format(endpoint, TranslationFormat::JsonBatch)
}

fn local_provider_with_format(
    endpoint: String,
    translation_format: TranslationFormat,
) -> OpenAiProvider {
    local_provider_with_concurrency(endpoint, translation_format, None)
}

fn local_provider_with_concurrency(
    endpoint: String,
    translation_format: TranslationFormat,
    max_concurrency: Option<usize>,
) -> OpenAiProvider {
    OpenAiProvider::new(ProviderSettings {
        endpoint,
        api_key: String::new(),
        model: "test".into(),
        protocol: ApiProtocol::ChatCompletions,
        translation_format,
        analysis_reasoning_effort: Some("high".into()),
        max_concurrency,
    })
    .unwrap()
}

fn save_draft(store: &EditStore, policy: &TranslationPolicy, unit: &TranslationUnit, text: &str) {
    let draft = TranslationEdit::new(unit, &policy.target_language, text.into(), false);
    store
        .update::<_, StorageError>(|_| {
            Ok((
                (),
                EditChanges {
                    entries: BTreeMap::from([(unit.id.clone(), Some(draft))]),
                    ..Default::default()
                },
            ))
        })
        .unwrap();
}

#[tokio::test]
async fn invalid_drafts_block_cache_hits_and_requests_until_corrected() {
    let directory = tempfile::tempdir().unwrap();
    let units = [
        unit("first", "Hello {name}"),
        unit("second", "Goodbye {name}"),
    ];
    let policy = TranslationPolicy::default();
    let store = EditStore::open(directory.path()).unwrap();
    let save = |unit: &TranslationUnit, text: &str| save_draft(&store, &policy, unit, text);
    save(&units[0], "您好");
    let provider = provider();
    let engine = TranslationEngine::new(directory.path().into(), None);
    let result = engine
        .run(
            &units,
            std::slice::from_ref(&provider),
            &policy,
            &Default::default(),
            &CancellationToken::new(),
            |progress| {
                if progress.stage == STAGE_CACHE_LOOKUP && progress.message.starts_with("已加载")
                {
                    save(&units[1], "再见");
                }
            },
        )
        .await
        .unwrap();
    assert_eq!(
        (result.completed, result.failed, result.cache_hits),
        (0, 2, 0)
    );
    assert_eq!(provider.request_count(), 0);
    let issues = load_issues(directory.path());
    assert_eq!(issues.len(), 2);
    assert!(
        issues
            .iter()
            .all(|issue| issue.code == "placeholder-mismatch")
    );
    assert_eq!(
        TranslationEdits::load(directory.path()).unwrap().entries["first"].text,
        "您好"
    );

    save(&units[0], "您好 {name}");
    let next = engine
        .run(
            &units,
            std::slice::from_ref(&provider),
            &policy,
            &Default::default(),
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!((next.completed, next.failed, next.cache_hits), (1, 1, 1));
    assert_eq!(provider.request_count(), 0);
    assert_eq!(
        load_issues(directory.path())[0].unit_id.as_deref(),
        Some("second")
    );
}

#[tokio::test]
async fn draft_saved_before_dispatch_only_removes_its_own_id_from_a_shared_group() {
    let directory = tempfile::tempdir().unwrap();
    let units = [
        unit("first", "Hello"),
        unit("second", "Hello"),
        unit("third", "Hello"),
    ];
    let policy = TranslationPolicy::default();
    let store = EditStore::open(directory.path()).unwrap();
    let server = mock_once(
        200,
        json!({"choices":[{"finish_reason":"stop","message":{"content":"{\"0\":\"你好\"}"}}]}),
    );
    let result = TranslationEngine::new(directory.path().into(), None)
        .run(
            &units,
            &[local_provider(server.0)],
            &policy,
            &Default::default(),
            &CancellationToken::new(),
            |progress| {
                if progress.stage == STAGE_CACHE_LOOKUP && progress.message.starts_with("已加载")
                {
                    save_draft(&store, &policy, &units[0], "您好");
                }
            },
        )
        .await
        .unwrap();
    server.2.join().unwrap();
    assert_eq!(
        (result.completed, result.failed, result.cache_hits),
        (3, 0, 2)
    );
    assert_eq!(result.translations["first"], "您好");
    assert_eq!(result.translations["second"], "你好");
    assert_eq!(result.translations["third"], "你好");
}

#[tokio::test]
async fn draft_saved_during_a_request_keeps_the_paid_model_result_in_memory() {
    let directory = tempfile::tempdir().unwrap();
    let units = [unit("line", "Hello")];
    let policy = TranslationPolicy::default();
    let store = EditStore::open(directory.path()).unwrap();
    let server = mock_once(
        200,
        json!({"choices":[{"finish_reason":"stop","message":{"content":"{\"0\":\"你好\"}"}}]}),
    );
    let result = TranslationEngine::new(directory.path().into(), None)
        .run(
            &units,
            &[local_provider(server.0)],
            &policy,
            &Default::default(),
            &CancellationToken::new(),
            |progress| {
                if progress.stage == STAGE_TRANSLATING && progress.message.starts_with("正在使用")
                {
                    save_draft(&store, &policy, &units[0], "");
                }
            },
        )
        .await
        .unwrap();
    server.2.join().unwrap();
    assert_eq!((result.completed, result.failed), (0, 1));
    assert_eq!(load_issues(directory.path())[0].code, "empty-translation");
    let mut memory = TranslationMemory::load(directory.path().join(MEMORY_DIR), None).unwrap();
    assert_eq!(memory.find(&units[0], &policy).unwrap(), Some("你好"));
    assert_eq!(
        TranslationEdits::load(directory.path()).unwrap().entries["line"].text,
        ""
    );
}

#[tokio::test]
async fn final_results_keep_completed_snapshots_when_edits_change_between_batches() {
    let directory = tempfile::tempdir().unwrap();
    let units = [
        unit("history", "hello"),
        unit("edit", "goodbye"),
        unit("new", "thanks"),
    ];
    let policy = TranslationPolicy::default();
    let history = |text: &str| {
        (
            memory_key(&units[0], &policy),
            MemoryEntry {
                key: None,
                source_text: units[0].source_text.clone(),
                context: units[0].context.clone(),
                translation: text.into(),
                provider: "fixture".into(),
                created_at: now(),
            },
        )
    };
    let mut memory = TranslationMemory::load(directory.path().join("memory"), None).unwrap();
    memory.store_batch(vec![history("历史译文")]).unwrap();
    let store = EditStore::open(directory.path()).unwrap();
    store
        .update::<_, StorageError>(|_| {
            Ok((
                (),
                EditChanges {
                    entries: BTreeMap::from([(
                        "edit".into(),
                        Some(TranslationEdit::new(
                            &units[1],
                            &policy.target_language,
                            "手工译文".into(),
                            true,
                        )),
                    )]),
                    ..Default::default()
                },
            ))
        })
        .unwrap();
    let server = mock_once(
        200,
        json!({"choices":[{"finish_reason":"stop","message":{"content":"{\"0\":\"谢谢\"}"}}]}),
    );
    let mut changed = false;
    let result = TranslationEngine::new(directory.path().into(), None)
        .run(
            &units,
            &[local_provider(server.0)],
            &policy,
            &TranslationOptions::default(),
            &CancellationToken::new(),
            |progress| {
                if progress.stage == "查询缓存" && progress.completed == 2 && !changed {
                    changed = true;
                    store
                        .update::<_, StorageError>(|_| {
                            Ok((
                                (),
                                EditChanges {
                                    entries: BTreeMap::from([("edit".into(), None)]),
                                    ..Default::default()
                                },
                            ))
                        })
                        .unwrap();
                    memory.store_batch(vec![history("运行中更新")]).unwrap();
                }
            },
        )
        .await
        .unwrap();
    server.2.join().unwrap();
    assert!(changed);
    assert_eq!(
        (result.completed, result.cache_hits, result.failed),
        (3, 2, 0)
    );
    assert_eq!(
        result.translations,
        BTreeMap::from([
            ("history".into(), "历史译文".into()),
            ("edit".into(), "手工译文".into()),
            ("new".into(), "谢谢".into()),
        ])
    );
}

#[tokio::test]
async fn refused_json_batch_splits_only_at_plain_text_fallback() {
    let first = mock_sequence(vec![
        (
            200,
            json!({"choices":[{"finish_reason":"stop","message":{"refusal":"Content is restricted"}}]}),
        ),
        (
            200,
            json!({"choices":[{"finish_reason":"stop","message":{"content":"{\"0\":\"谢谢\"}"}}]}),
        ),
    ]);
    let second = mock_sequence(vec![
        (
            200,
            json!({"choices":[{"finish_reason":"stop","message":{"content":"你好"}}]}),
        ),
        (
            200,
            json!({"choices":[{"finish_reason":"stop","message":{"refusal":"Content is restricted"}}]}),
        ),
    ]);
    let third = mock_once(
        200,
        json!({"choices":[{"finish_reason":"stop","message":{"content":"{\"0\":\"再见\"}"}}]}),
    );
    let providers = [
        local_provider(first.0),
        local_provider_with_format(second.0, TranslationFormat::PlainText),
        local_provider(third.0),
    ];
    let directory = tempfile::tempdir().unwrap();
    let units = [
        unit("hello", "Hello"),
        unit("bye", "Goodbye"),
        unit("thanks", "Thank you"),
        unit("duplicate", "Hello"),
    ];
    let cancellation = CancellationToken::new();
    let result = TranslationEngine::new(directory.path().into(), None)
        .run(
            &units,
            &providers,
            &TranslationPolicy::default(),
            &TranslationOptions {
                batch_size: 2,
                ..Default::default()
            },
            &cancellation,
            |update| {
                if update.stage == "等待重试" {
                    cancellation.cancel();
                }
            },
        )
        .await
        .unwrap();
    assert_eq!(
        (result.completed, result.failed, result.cache_hits),
        (4, 0, 1)
    );
    assert_eq!(result.translations["hello"], "你好");
    assert_eq!(result.translations["bye"], "再见");
    assert_eq!(result.translations["thanks"], "谢谢");
    assert_eq!(result.translations["duplicate"], "你好");
    let first_requests: Vec<_> = first.1.try_iter().collect();
    let batch_sizes: Vec<_> = first_requests
        .iter()
        .map(|request| {
            let batch: Value =
                serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
            batch["items"].as_object().unwrap().len()
        })
        .collect();
    assert_eq!(batch_sizes, [2, 1]);
    let plain_sources: Vec<_> = second
        .1
        .try_iter()
        .map(|request| {
            request["messages"][1]["content"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(plain_sources, ["Hello", "Goodbye"]);
    assert_eq!(third.1.try_iter().count(), 1);
    first.2.join().unwrap();
    second.2.join().unwrap();
    third.2.join().unwrap();
}

#[tokio::test]
async fn split_fallback_saves_completed_texts_before_cancellation() {
    let first = mock_once(
        200,
        json!({"choices":[{"finish_reason":"stop","message":{"refusal":"Content is restricted"}}]}),
    );
    let second = mock_once(
        200,
        json!({"choices":[{"finish_reason":"stop","message":{"content":"你好"}}]}),
    );
    let providers = [
        local_provider(first.0),
        local_provider_with_format(second.0, TranslationFormat::PlainText),
    ];
    let directory = tempfile::tempdir().unwrap();
    let engine = TranslationEngine::new(directory.path().into(), None);
    let units = [
        unit("hello", "Hello"),
        unit("bye", "Goodbye"),
        unit("duplicate", "Hello"),
    ];
    let cancellation = CancellationToken::new();
    let result = engine
        .run(
            &units,
            &providers,
            &TranslationPolicy::default(),
            &TranslationOptions::default(),
            &cancellation,
            |update| {
                if update.completed == 2 || update.stage == "等待重试" {
                    cancellation.cancel();
                }
            },
        )
        .await;
    assert!(matches!(result, Err(ExecutionError::Cancelled)));
    first.2.join().unwrap();
    second.2.join().unwrap();
    assert_eq!(providers[0].request_count(), 1);
    assert_eq!(providers[1].request_count(), 1);

    // A later run, including a changed API chain, sends only the uncommitted text.
    let retry = mock_once(
        200,
        json!({"choices":[{"finish_reason":"stop","message":{"content":"{\"0\":\"再见\"}"}}]}),
    );
    let result = engine
        .run(
            &units,
            &[local_provider(retry.0)],
            &TranslationPolicy::default(),
            &TranslationOptions::default(),
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(
        (result.completed, result.failed, result.cache_hits),
        (3, 0, 2)
    );
    assert_eq!(result.translations["hello"], "你好");
    assert_eq!(result.translations["duplicate"], "你好");
    let request = retry.1.recv().unwrap();
    let data: Value =
        serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(data["items"].as_object().unwrap().len(), 1);
    assert_eq!(data["items"]["0"], "Goodbye");
    retry.2.join().unwrap();
}

#[tokio::test]
async fn indexed_glossary_matches_the_request_and_reuses_saved_translations() {
    let root = tempfile::tempdir().unwrap();
    let units: Vec<_> = (0..128)
        .map(|i| unit(&i.to_string(), "Alice in Wonderland"))
        .collect();
    let mut policy = TranslationPolicy::default();
    for i in 0..100 {
        policy
            .terminology
            .insert(format!("Unused{i}"), "未匹配".into());
    }
    policy.terminology.insert("Alice".into(), "爱丽丝".into());
    policy
        .terminology
        .insert("Wonderland".into(), "仙境".into());
    let server = mock_once(200, chat_reply(r#"{"0":"爱丽丝在仙境"}"#));
    let providers = [local_provider(server.0)];
    let engine = TranslationEngine::new(root.path().into(), None);
    let cancel = CancellationToken::new();
    let options = TranslationOptions::default();
    let first = engine
        .run(&units, &providers, &policy, &options, &cancel, |_| {})
        .await
        .unwrap();
    assert_eq!(first.completed, units.len());
    server.2.join().unwrap();
    let request = server.1.recv().unwrap().to_string();
    assert!(request.contains("爱丽丝") && request.contains("仙境"));
    assert!(!request.contains("未匹配"));

    let mut memory = TranslationMemory::load(root.path().join(MEMORY_DIR), None).unwrap();
    assert_eq!(
        memory.find(&units[0], &policy).unwrap(),
        Some("爱丽丝在仙境")
    );
    policy.terminology.insert("Unused1".into(), "新值".into());
    let next = engine
        .run(&units, &providers, &policy, &options, &cancel, |_| {})
        .await
        .unwrap();
    assert_eq!(next.cache_hits, units.len());
    assert_eq!(providers[0].request_count(), 1);
}

#[tokio::test]
async fn failed_memory_write_recovers_paid_response_without_another_request() {
    let directory = tempfile::tempdir().unwrap();
    let units = [unit("1", "Hello")];
    let policy = TranslationPolicy::default();
    let options = TranslationOptions::default();
    let cancel = CancellationToken::new();
    let shard = directory
        .path()
        .join("memory")
        .join(format!("{}.json", &memory_key(&units[0], &policy)[..2]));
    let server = mock_once(200, chat_reply(r#"{"0":"你好"}"#));
    let providers = [local_provider(server.0)];
    let engine = TranslationEngine::new(directory.path().into(), None);
    // A directory at the shard path prevents the paid result from being committed.
    let first = engine
        .run(&units, &providers, &policy, &options, &cancel, |progress| {
            if progress.message.contains("已返回") {
                fs::create_dir_all(&shard).unwrap();
            }
        })
        .await;
    assert!(matches!(first, Err(ExecutionError::Storage(_))));
    server.2.join().unwrap();
    fs::remove_dir(shard).unwrap();
    let result = engine
        .run(&units, &providers, &policy, &options, &cancel, |_| {})
        .await
        .unwrap();
    assert_eq!(result.translations["1"], "你好");
    assert_eq!(providers[0].request_count(), 1);
}

// Keep the scheduler parked while the local HTTP tasks complete on the test
// runtime. The gate ensures that the first reply finishes before the second.
async fn run_ready_batches(
    engine: &TranslationEngine,
    units: &[TranslationUnit],
    providers: &[OpenAiProvider],
    batch_size: usize,
    after_first: Option<std::sync::mpsc::Sender<()>>,
    cancel: &CancellationToken,
    mut report: impl FnMut(TranslationProgress),
) -> Result<TranslationRunResult, ExecutionError> {
    use std::{cell::Cell, future::poll_fn, task::Poll};
    let policy = TranslationPolicy::default();
    let options = TranslationOptions {
        primary_provider_count: providers.len(),
        batch_size,
        ..Default::default()
    };
    let dispatched = Cell::new(false);
    let run = engine.run(units, providers, &policy, &options, cancel, |progress| {
        if progress
            .provider_states
            .iter()
            .all(|state| state.in_flight == state.max_concurrency)
        {
            dispatched.set(true);
        }
        report(progress);
    });
    tokio::pin!(run);
    poll_fn(|cx| {
        assert!(run.as_mut().poll(cx).is_pending());
        if dispatched.get() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
    tokio::time::timeout(Duration::from_secs(5), async {
        let finished = |provider: &OpenAiProvider| {
            let metrics = provider.request_metrics();
            metrics.usage_requests + metrics.failed_requests
        };
        if let Some(gate) = after_first {
            while finished(&providers[0]) == 0 {
                tokio::task::yield_now().await;
            }
            gate.send(()).unwrap();
        }
        while providers
            .iter()
            .any(|provider| finished(provider) < provider.max_concurrency() as u64)
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    run.await
}

#[tokio::test]
async fn queued_auth_failure_disables_the_provider_before_dispatching_more_work() {
    let (release, gate) = std::sync::mpsc::channel();
    let (endpoint, requests, server) = mock_sequence_with_gate(
        vec![
            (200, chat_reply(r#"{"0":"甲"}"#)),
            (401, json!({"error":{"message":"unauthorized"}})),
        ],
        Some(gate),
    );
    let provider = local_provider_with_concurrency(endpoint, TranslationFormat::JsonBatch, Some(2));
    let directory = tempfile::tempdir().unwrap();
    let engine = TranslationEngine::new(directory.path().into(), None);
    let units = [unit("a", "one"), unit("b", "two"), unit("c", "three")];
    let mut dispatched = 0;
    let result = run_ready_batches(
        &engine,
        &units,
        std::slice::from_ref(&provider),
        1,
        Some(release),
        &CancellationToken::new(),
        |progress| {
            if progress.message.starts_with("正在使用") {
                dispatched += 1;
            }
        },
    )
    .await
    .unwrap();
    server.join().unwrap();
    assert_eq!(dispatched, 2);
    assert_eq!(requests.try_iter().count(), 2);
    assert_eq!(provider.request_count(), 2);
    assert_eq!((result.completed, result.failed), (1, 2));
}

#[tokio::test]
async fn ready_responses_share_a_memory_write_and_keep_provider_and_duplicate_counts() {
    let first = mock_once(200, chat_reply(r#"{"0":"甲"}"#));
    let second = mock_once(200, chat_reply(r#"{"0":"乙"}"#));
    let providers = [local_provider(first.0), local_provider(second.0)];
    let directory = tempfile::tempdir().unwrap();
    let engine = TranslationEngine::new(directory.path().into(), None);
    let policy = TranslationPolicy::default();
    let left = unit("left", "hello");
    let key = memory_key(&left, &policy);
    let right = (0..4096)
        .map(|i| unit("right", &format!("another {i}")))
        .find(|unit| memory_key(unit, &policy)[..2] == key[..2])
        .unwrap();
    let units = [left, unit("duplicate", "hello"), right];
    let shard = directory
        .path()
        .join(MEMORY_DIR)
        .join(format!("{}.json", &key[..2]));
    let journal_path = directory.path().join("translation-execution.json");
    let mut returned = 0;
    let mut writes = 0;
    let result = run_ready_batches(
        &engine,
        &units,
        &providers,
        1,
        None,
        &CancellationToken::new(),
        |progress| {
            if progress.message.contains("已返回") {
                returned += 1;
                let journal: ExecutionJournal = read_json(&journal_path).unwrap();
                assert_eq!(
                    journal
                        .pending
                        .values()
                        .filter(|r| r.response.is_some())
                        .count(),
                    returned
                );
                assert!(!shard.exists());
            }
            if !progress.updates.is_empty() {
                writes += 1;
                assert_eq!(progress.updates.len(), 3);
                assert_eq!(progress.provider_states[0].completed, 2);
                assert_eq!(progress.provider_states[1].completed, 1);
                assert!(
                    read_json::<ExecutionJournal>(&journal_path)
                        .unwrap()
                        .pending
                        .is_empty()
                );
                assert!(shard.is_file());
            }
        },
    )
    .await
    .unwrap();
    first.2.join().unwrap();
    second.2.join().unwrap();
    assert_eq!(
        (returned, writes, result.completed, result.cache_hits),
        (2, 1, 3, 1)
    );
    assert_eq!(
        (result.usage.input_tokens, result.usage.output_tokens),
        (20, 4)
    );
    assert_eq!(result.translations["left"], "甲");
    assert_eq!(result.translations["duplicate"], "甲");
    assert_eq!(result.translations["right"], "乙");
    let stored: Value = read_json(&shard).unwrap();
    let entries = &stored["entries"];
    assert_eq!(entries.as_object().unwrap().len(), 2);
    assert_eq!(entries[&key]["provider"], providers[0].identity());
    assert_eq!(
        entries[memory_key(&units[2], &policy)]["provider"],
        providers[1].identity()
    );
}

fn block_paid_shard(directory: &Path) -> PathBuf {
    let journal: ExecutionJournal =
        read_json(&directory.join("translation-execution.json")).unwrap();
    let paid = journal
        .pending
        .values()
        .find(|r| r.response.is_some())
        .unwrap();
    let key = &paid.request.units[0].memory_key;
    let shard = directory
        .join(MEMORY_DIR)
        .join(format!("{}.json", &key[..2]));
    fs::create_dir_all(&shard).unwrap();
    shard
}

#[tokio::test]
async fn interrupted_batches_reuse_paid_reply_and_retry_only_rate_limited_text() {
    // A 429 can be waiting in the completion queue or already scheduled for retry.
    for (paid_first, fail_write) in [(true, true), (false, true), (true, false), (false, false)] {
        let directory = tempfile::tempdir().unwrap();
        let engine = TranslationEngine::new(directory.path().into(), None);
        let units = [unit("one", "one"), unit("two", "two")];
        let (release, gate) = std::sync::mpsc::channel();
        let mut responses = vec![
            (200, chat_reply(r#"{"0":"已付费"}"#)),
            (429, json!({"error":"busy"})),
        ];
        if !paid_first {
            responses.reverse();
        }
        let (endpoint, requests, server) = mock_sequence_with_gate(responses, Some(gate));
        let providers = [local_provider_with_concurrency(
            endpoint,
            TranslationFormat::JsonBatch,
            Some(2),
        )];
        let cancel = CancellationToken::new();
        let mut blocked = None;
        let mut retry_scheduled = false;
        let result = run_ready_batches(
            &engine,
            &units,
            &providers,
            1,
            Some(release),
            &cancel,
            |progress| {
                retry_scheduled |= progress.stage == "等待重试";
                if progress.message.contains("已返回") {
                    if fail_write {
                        blocked = Some(block_paid_shard(directory.path()));
                    } else {
                        cancel.cancel();
                    }
                }
            },
        )
        .await;
        server.join().unwrap();
        assert_eq!(requests.try_iter().count(), 2);
        assert_eq!(retry_scheduled, !paid_first);
        let journal: ExecutionJournal =
            read_json(&directory.path().join("translation-execution.json")).unwrap();
        assert_eq!(journal.usage.input_tokens, 10);
        if fail_write {
            assert!(matches!(result, Err(ExecutionError::Storage(_))));
            assert_eq!(journal.pending.len(), 1);
            assert!(journal.pending.values().next().unwrap().response.is_some());
            fs::remove_dir(blocked.unwrap()).unwrap();
        } else {
            assert!(matches!(result, Err(ExecutionError::Cancelled)));
            assert!(journal.pending.is_empty());
        }

        let retry = mock_once(200, chat_reply(r#"{"0":"续接"}"#));
        let providers = [local_provider(retry.0)];
        let options = TranslationOptions {
            batch_size: 1,
            retry_uncertain_requests: false,
            ..Default::default()
        };
        let result = TranslationEngine::new(directory.path().into(), None)
            .run(
                &units,
                &providers,
                &TranslationPolicy::default(),
                &options,
                &CancellationToken::new(),
                |_| {},
            )
            .await
            .unwrap();
        assert_eq!(
            (result.completed, result.failed, result.cache_hits),
            (2, 0, 1)
        );
        assert_eq!(providers[0].request_count(), 1);
        assert!(result.translations.values().any(|text| text == "已付费"));
        assert!(result.translations.values().any(|text| text == "续接"));
        retry.2.join().unwrap();
    }
}

#[tokio::test]
async fn failed_shared_write_recovers_both_paid_responses_after_restart() {
    let first = mock_once(200, chat_reply(r#"{"0":"甲"}"#));
    let second = mock_once(200, chat_reply(r#"{"0":"乙"}"#));
    let providers = [local_provider(first.0), local_provider(second.0)];
    let directory = tempfile::tempdir().unwrap();
    let engine = TranslationEngine::new(directory.path().into(), None);
    let policy = TranslationPolicy::default();
    let units = [unit("left", "hello"), unit("right", "goodbye")];
    let mut keys = units.each_ref().map(|u| memory_key(u, &policy));
    keys.sort();
    assert_ne!(keys[0][..2], keys[1][..2]);
    let shard = |key: &str| {
        directory
            .path()
            .join(MEMORY_DIR)
            .join(format!("{}.json", &key[..2]))
    };
    let cancel = CancellationToken::new();
    let failed = run_ready_batches(&engine, &units, &providers, 1, None, &cancel, |progress| {
        assert!(progress.updates.is_empty());
        if progress.message.contains("已返回") {
            fs::create_dir_all(shard(&keys[1])).unwrap();
        }
    })
    .await;
    assert!(matches!(failed, Err(ExecutionError::Storage(_))));
    first.2.join().unwrap();
    second.2.join().unwrap();
    assert!(shard(&keys[0]).is_file());
    let path = directory.path().join("translation-execution.json");
    let journal: ExecutionJournal = read_json(&path).unwrap();
    assert_eq!(journal.pending.len(), 2);
    assert!(journal.pending.values().all(|r| r.response.is_some()));
    fs::remove_dir(shard(&keys[1])).unwrap();
    let reopened = TranslationEngine::new(directory.path().into(), None);
    let result = reopened
        .run(
            &units,
            &providers,
            &policy,
            &Default::default(),
            &cancel,
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(result.translations["left"], "甲");
    assert_eq!(result.translations["right"], "乙");
    assert_eq!(result.cache_hits, 2);
    assert!(
        providers
            .iter()
            .all(|provider| provider.request_count() == 1)
    );
    assert!(
        read_json::<ExecutionJournal>(&path)
            .unwrap()
            .pending
            .is_empty()
    );
}

#[tokio::test]
async fn failed_write_keeps_partial_replies_and_other_completed_batches_for_resume() {
    let (release, gate) = std::sync::mpsc::channel();
    let (endpoint, requests, server) = mock_sequence_with_gate(
        vec![
            (200, chat_reply(r#"{"0":"甲","1":"乙"}"#)),
            (200, chat_reply(r#"{"0":"丙","1":null}"#)),
            (200, chat_reply(r#"{"0":"丁","1":null}"#)),
        ],
        Some(gate),
    );
    let providers = [local_provider_with_concurrency(
        endpoint,
        TranslationFormat::JsonBatch,
        Some(3),
    )];
    let units: Vec<_> = (0..6)
        .map(|index| unit(&index.to_string(), &format!("source {index}")))
        .collect();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("translation-execution.json");
    let engine = TranslationEngine::new(directory.path().into(), None);
    let cancel = CancellationToken::new();
    let mut blocked = None;
    let failed = run_ready_batches(
        &engine,
        &units,
        &providers,
        2,
        Some(release),
        &cancel,
        |progress| {
            if blocked.is_none() && progress.message.contains("已返回") {
                blocked = Some(block_paid_shard(directory.path()));
            }
        },
    )
    .await;
    server.join().unwrap();
    assert!(matches!(failed, Err(ExecutionError::Storage(_))));
    assert_eq!(requests.try_iter().count(), 3);
    let journal: ExecutionJournal = read_json(&path).unwrap();
    assert_eq!(journal.pending.len(), 3);
    assert!(journal.pending.values().all(|r| r.response.is_some()));
    assert_eq!(
        (journal.usage.input_tokens, journal.usage.output_tokens),
        (30, 6)
    );

    fs::remove_dir(blocked.unwrap()).unwrap();
    let reopened = TranslationEngine::new(directory.path().into(), None);
    let options = TranslationOptions {
        retry_uncertain_requests: false,
        ..Default::default()
    };
    let result = reopened
        .run_task(
            &units,
            &providers,
            &TranslationPolicy::default(),
            TranslationTask {
                id: journal.refusal_task_id,
                options: &options,
            },
            &cancel,
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!((result.completed, result.failed), (4, 2));
    assert_eq!(providers[0].request_count(), 3);
    let issues = load_issues(directory.path());
    assert_eq!(issues.len(), 2);
    assert!(
        issues
            .iter()
            .all(|issue| issue.code == ISSUE_PROVIDER_REFUSAL)
    );
    let journal: ExecutionJournal = read_json(&path).unwrap();
    assert!(journal.pending.is_empty());
    assert_eq!(
        (journal.usage.input_tokens, journal.usage.output_tokens),
        (30, 6)
    );
}

#[tokio::test]
async fn explicit_api_refusal_uses_next_provider_and_accounts_cached_tokens() {
    let first = mock_once(
        200,
        json!({"id":"refused","choices":[{"finish_reason":"stop","message":{"refusal":"Content is restricted"}}],"usage":{"prompt_tokens":20,"completion_tokens":1,"prompt_tokens_details":{"cached_tokens":15}}}),
    );
    let second = mock_once(
        200,
        json!({"id":"translated","choices":[{"finish_reason":"stop","message":{"content":"{\"0\":\"你好\"}"}}],"usage":{"prompt_tokens":10,"completion_tokens":4,"prompt_tokens_details":{"cached_tokens":8}}}),
    );
    let directory = tempfile::tempdir().unwrap();
    let units = [unit("original-id", "hello")];
    let providers = [local_provider(first.0), local_provider(second.0)];
    let result = TranslationEngine::new(directory.path().into(), None)
        .run(
            &units,
            &providers,
            &TranslationPolicy::default(),
            &TranslationOptions::default(),
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(result.translations["original-id"], "你好");
    assert_eq!(
        (
            result.usage.input_tokens,
            result.usage.output_tokens,
            result.usage.cached_tokens
        ),
        (30, 5, Some(23))
    );
    let request = first.1.recv().unwrap();
    assert!(request.get("reasoning_effort").is_none());
    let _ = second.1.recv().unwrap();
    first.2.join().unwrap();
    second.2.join().unwrap();
}

#[tokio::test]
async fn full_and_selected_runs_keep_failed_texts_and_continue_later_batches() {
    let reply = |text: &str| json!({"choices":[{"finish_reason":"stop","message":{"content":json!({"0":text}).to_string()}}]});
    for mode in ["all", "selected", "retranslate", "trial"] {
        let directory = tempfile::tempdir().unwrap();
        let policy = TranslationPolicy::default();
        let mut units = vec![
            unit("refused", "Hello"),
            unit("invalid", "Hello [name]"),
            unit("success", "Goodbye"),
        ];
        let options = TranslationOptions {
            batch_size: 1,
            unit_ids: (mode != "all").then(|| units.iter().map(|unit| unit.id.clone()).collect()),
            retranslation_id: (mode == "retranslate").then(|| "e".repeat(32)),
            build_patch_after: mode == "trial",
            ..Default::default()
        };
        if options.retranslation_id.is_some() {
            let mut edits = TranslationEdits::default();
            for unit in &units {
                edits.entries.insert(
                    unit.id.clone(),
                    TranslationEdit::new(
                        unit,
                        &policy.target_language,
                        unit.source_text.clone(),
                        true,
                    ),
                );
            }
            edits.save(directory.path()).unwrap();
        }
        if options.unit_ids.is_some() {
            units.push(unit("outside-selection", "Unselected text"));
        }
        let server = mock_sequence(vec![
            (
                200,
                json!({"choices":[{"finish_reason":"stop","message":{"refusal":"Content is restricted"}}]}),
            ),
            (200, reply("你好")),
            (200, reply("再见")),
            // Automatic second single-item attempt for the format-invalid unit still fails, then stops.
            (200, reply("你好依然缺占位符")),
        ]);
        let engine = TranslationEngine::new(directory.path().into(), None);
        let mut progress = Vec::new();
        let result = engine
            .run(
                &units,
                &[local_provider(server.0)],
                &policy,
                &options,
                &CancellationToken::new(),
                |update| progress.push(update),
            )
            .await
            .unwrap();
        assert_eq!(
            (result.total, result.completed, result.failed),
            (3, 1, 2),
            "{mode}"
        );
        assert_eq!(
            result.translations,
            BTreeMap::from([("success".into(), "再见".into())]),
            "{mode}"
        );
        let failures = load_issues(directory.path());
        assert_eq!(
            failures
                .iter()
                .filter_map(|issue| issue.unit_id.as_deref())
                .collect::<BTreeSet<_>>(),
            BTreeSet::from(["refused", "invalid"]),
            "{mode}"
        );
        assert!(
            failures
                .iter()
                .all(|issue| !issue.message.contains("任务已暂停")),
            "{mode}"
        );
        for id in ["refused", "invalid"] {
            assert!(
                progress
                    .iter()
                    .any(|update| update.failure_updates.get(id).is_some_and(Option::is_some)),
                "{mode}: {id}"
            );
        }
        let requests: Vec<_> = server.1.try_iter().collect();
        assert_eq!(requests.len(), 4, "{mode}");
        let feedback_payload: Value =
            serde_json::from_str(requests[3]["messages"][1]["content"].as_str().unwrap()).unwrap();
        assert!(
            feedback_payload["meta"]["0"]["feedback"]
                .as_array()
                .is_some_and(|entries| !entries.is_empty()),
            "{mode}: automatic second single-item attempt should include validation feedback"
        );
        server.2.join().unwrap();
        if options.retranslation_id.is_some() {
            let edits = TranslationEdits::load(directory.path()).unwrap();
            for unit in &units[..2] {
                let saved = edits.find(unit, &policy.target_language).unwrap();
                assert_eq!(saved.text, unit.source_text);
                assert!(saved.reviewed);
            }
        }

        // A later retry sends only the failed texts; committed successes remain reusable.
        let retry = mock_sequence(vec![(200, reply("你好")), (200, reply("你好{v0_0}"))]);
        let result = engine
            .run(
                &units,
                &[local_provider(retry.0)],
                &policy,
                &options,
                &CancellationToken::new(),
                |_| {},
            )
            .await
            .unwrap();
        assert_eq!(
            (
                result.total,
                result.completed,
                result.failed,
                result.cache_hits
            ),
            (3, 3, 0, 1),
            "{mode}"
        );
        assert!(load_issues(directory.path()).is_empty(), "{mode}");
        assert!(!result.translations.contains_key("outside-selection"));
        assert_eq!(retry.1.try_iter().count(), 2, "{mode}");
        retry.2.join().unwrap();
    }
}

fn chat_reply(content: &str) -> Value {
    json!({"choices":[{"finish_reason":"stop","message":{"content":content}}],
        "usage":{"prompt_tokens":10,"completion_tokens":2}})
}

#[tokio::test]
async fn unusable_json_batches_advance_without_retrying() {
    let replies = [
        (400, json!({"error":{"code":"content_filter"}})),
        (200, json!({"choices":[]})),
        (200, chat_reply("このリクエストには対応できません。")),
        (200, chat_reply("{}")),
        (200, chat_reply(r#"{"unknown":null}"#)),
        (200, chat_reply(r#"{"0":42}"#)),
        (200, chat_reply(r#"{"0":null,"0":"你好"}"#)),
        (200, chat_reply(r#"{"0":null}"#)),
        (200, chat_reply(r#"{"0":"你好"}"#)),
    ];
    let servers: Vec<_> = replies
        .into_iter()
        .map(|(status, reply)| mock_once(status, reply))
        .collect();
    let providers: Vec<_> = servers
        .iter()
        .map(|server| local_provider(server.0.clone()))
        .collect();
    let directory = tempfile::tempdir().unwrap();
    let result = TranslationEngine::new(directory.path().into(), None)
        .run(
            &[unit("1", "hello")],
            &providers,
            &TranslationPolicy::default(),
            &TranslationOptions::default(),
            &CancellationToken::new(),
            |progress| assert!(!matches!(progress.stage.as_str(), "重试翻译" | "等待重试")),
        )
        .await
        .unwrap();
    assert_eq!(result.translations["1"], "你好");
    for provider in providers {
        assert_eq!(provider.request_count(), 1);
    }
    for (_, _, server) in servers {
        server.join().unwrap();
    }
}

#[tokio::test]
async fn mixed_json_batch_forwards_only_nulls_and_marks_exhausted_rows() {
    let first = mock_once(200, chat_reply(r#"{"0":"null","1":null,"2":null}"#));
    let second = mock_once(200, chat_reply(r#"{"0":"再见","1":null}"#));
    let providers = [local_provider(first.0), local_provider(second.0)];
    let directory = tempfile::tempdir().unwrap();
    let units = [
        unit("word", "null"),
        unit("bye", "Goodbye"),
        unit("bad", "Blocked"),
        unit("copy", "Blocked"),
    ];
    let mut reported = BTreeMap::new();
    let result = TranslationEngine::new(directory.path().into(), None)
        .run(
            &units,
            &providers,
            &TranslationPolicy::default(),
            &TranslationOptions::default(),
            &CancellationToken::new(),
            |progress| {
                assert!(!matches!(progress.stage.as_str(), "重试翻译" | "等待重试"));
                for (id, text) in progress.updates {
                    assert_eq!(progress.failure_updates.get(&id), Some(&None));
                    assert!(reported.insert(id, text).is_none());
                }
            },
        )
        .await
        .unwrap();

    assert_eq!(reported, result.translations);
    assert_eq!(
        result.translations,
        BTreeMap::from([
            ("word".into(), "null".into()),
            ("bye".into(), "再见".into())
        ])
    );
    assert_eq!((result.completed, result.failed), (2, 2));
    assert_eq!(
        (result.usage.input_tokens, result.usage.output_tokens),
        (20, 4)
    );
    let issues = load_issues(directory.path());
    assert!(issues.iter().all(|issue| issue.code == "provider-refusal"));
    assert_eq!(
        issues
            .iter()
            .filter_map(|issue| issue.unit_id.as_deref())
            .collect::<Vec<_>>(),
        ["bad", "copy"]
    );
    let request = second.1.recv().unwrap();
    let data: Value =
        serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
    let items = data["items"].as_object().unwrap();
    let sources: Vec<_> = (0..items.len())
        .map(|i| items[&i.to_string()].as_str().unwrap())
        .collect();
    assert_eq!(sources, ["Goodbye", "Blocked"]);
    assert_eq!(
        (providers[0].request_count(), providers[1].request_count()),
        (1, 1)
    );
    first.2.join().unwrap();
    second.2.join().unwrap();
}

#[tokio::test]
async fn a_new_task_retries_the_same_provider_after_a_refusal() {
    let row_refusal = chat_reply(r#"{"0":null}"#);
    let batch_refusal =
        json!({"choices":[{"finish_reason":"stop","message":{"refusal":"unavailable"}}]});
    for refusal in [row_refusal, batch_refusal] {
        let server = mock_sequence(vec![
            (200, refusal),
            (200, chat_reply(r#"{"0":"候选译文"}"#)),
            (200, chat_reply(r#"{"0":"你好"}"#)),
        ]);
        let providers = [local_provider(server.0)];
        let directory = tempfile::tempdir().unwrap();
        let units = [unit("hello", "Hello")];
        let policy = TranslationPolicy::default();
        let options = TranslationOptions::default();
        let token = CancellationToken::new();

        let engine = TranslationEngine::new(directory.path().into(), None);
        let result = engine
            .run(&units, &providers, &policy, &options, &token, |_| {})
            .await
            .unwrap();
        assert_eq!(result.failed, 1);
        let saved: ExecutionJournal =
            read_json(&directory.path().join("translation-execution.json")).unwrap();
        let task = TranslationTask {
            id: Some(saved.refusal_task_id.unwrap()),
            options: &options,
        };
        let candidate = TranslationOptions {
            candidate_only: true,
            ..Default::default()
        };
        let candidate_result = engine
            .run(&units, &providers, &policy, &candidate, &token, |_| {})
            .await
            .unwrap();
        assert_eq!(candidate_result.translations["hello"], "候选译文");

        let result = engine
            .run_task(&units, &providers, &policy, task, &token, |_| {})
            .await
            .unwrap();
        assert_eq!(result.failed, 1);
        assert_eq!(providers[0].request_count(), 2);

        let result = engine
            .run(&units, &providers, &policy, &options, &token, |_| {})
            .await
            .unwrap();
        assert_eq!(result.translations["hello"], "你好");
        assert_eq!(providers[0].request_count(), 3);
        server.2.join().unwrap();
    }
}

#[tokio::test]
async fn batch_feedback_only_includes_validation_issues_for_the_current_text() {
    let directory = tempfile::tempdir().unwrap();
    let units = [unit("one", "Hello"), unit("two", "Goodbye")];
    let policy = TranslationPolicy::default();
    let key = memory_key(&units[0], &policy);
    let issue = |id: &str, code: &str, message: &str, key: Option<&str>| RecordedIssue {
        unit_id: Some(id.into()),
        code: code.into(),
        message: message.into(),
        memory_key: key.map(str::to_owned),
    };
    write_json(
        &directory.path().join(TRANSLATION_ERRORS_FILE),
        &[
            issue("one", "marker", "缺少占位符", Some(&key)),
            issue("one", "line", "过期的反馈", Some("old-key")),
            issue("one", ISSUE_PROVIDER_REFUSAL, "拒译", None),
            issue("one", "line", "保留换行", None),
            issue("two", ISSUE_PROVIDER_REQUEST_FAILED, "请求失败", None),
            issue("two", ISSUE_REQUEST_OUTCOME_UNKNOWN, "结果未知", None),
        ],
    )
    .unwrap();
    let server = mock_once(200, chat_reply(r#"{"0":"你好","1":"再见"}"#));
    let result = TranslationEngine::new(directory.path().into(), None)
        .run(
            &units,
            &[local_provider(server.0)],
            &policy,
            &TranslationOptions::default(),
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(result.completed, 2);
    let request = server.1.recv().unwrap();
    let payload: Value =
        serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(
        payload["meta"],
        json!({"0":{"feedback":["缺少占位符","保留换行"]}})
    );
    server.2.join().unwrap();
}

#[tokio::test]
async fn legacy_refusal_files_only_apply_when_resuming_the_legacy_task() {
    let directory = tempfile::tempdir().unwrap();
    let server = mock_once(200, chat_reply(r#"{"0":"你好"}"#));
    let providers = [local_provider(server.0)];
    let units = [unit("hello", "Hello")];
    let policy = TranslationPolicy::default();
    let options = TranslationOptions::default();
    let token = CancellationToken::new();
    let key = hash_text(&legacy_json(&json!({
        "Provider": providers[0].identity(),
        "Units": [{"Id":"hello", "Key":memory_key(&units[0], &policy)}]
    })));
    let refusal = directory
        .path()
        .join("responses")
        .join(format!("{key}.refusal.json"));
    write_json(&refusal, &json!({})).unwrap();

    let engine = TranslationEngine::new(directory.path().into(), None);
    let task = TranslationTask {
        id: None,
        options: &options,
    };
    let result = engine
        .run_task(&units, &providers, &policy, task, &token, |_| {})
        .await
        .unwrap();
    assert_eq!(result.failed, 1);
    assert_eq!(providers[0].request_count(), 0);
    let result = engine
        .run(&units, &providers, &policy, &options, &token, |_| {})
        .await
        .unwrap();
    assert_eq!(result.translations["hello"], "你好");
    assert!(refusal.is_file());
    server.2.join().unwrap();
}

#[tokio::test]
async fn resumed_json_refusals_skip_the_same_provider_after_regrouping() {
    let first = mock_sequence(vec![
        (200, chat_reply(r#"{"0":"你好","1":null}"#)),
        (200, chat_reply(r#"{"0":"再见"}"#)),
    ]);
    let second = mock_once(200, chat_reply("null"));
    let providers = [
        local_provider(first.0),
        local_provider_with_format(second.0, TranslationFormat::PlainText),
    ];
    let directory = tempfile::tempdir().unwrap();
    let engine = TranslationEngine::new(directory.path().into(), None);
    let units = [
        unit("hello", "Hello"),
        unit("word", "null"),
        unit("bye", "Goodbye"),
    ];
    let policy = TranslationPolicy::default();
    let options = TranslationOptions {
        batch_size: 2,
        ..Default::default()
    };
    let task = TranslationTask {
        id: Some(uuid::Uuid::new_v4()),
        options: &options,
    };
    let cancel = CancellationToken::new();
    let stopped = engine
        .run_task(&units, &providers, &policy, task, &cancel, |progress| {
            if progress.completed == 1 {
                cancel.cancel();
            }
        })
        .await;
    assert!(matches!(stopped, Err(ExecutionError::Cancelled)));
    assert_eq!(providers[1].request_count(), 0);
    let reopened = TranslationEngine::new(directory.path().into(), None);
    let result = reopened
        .run_task(
            &units,
            &providers,
            &policy,
            task,
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(
        (result.completed, result.failed, result.cache_hits),
        (3, 0, 1)
    );
    assert_eq!(result.translations["word"], "null");
    assert_eq!(providers[0].request_count(), 2);
    assert_eq!(second.1.recv().unwrap()["messages"][1]["content"], "null");
    first.2.join().unwrap();
    second.2.join().unwrap();
}

async fn cancel_before_send(
    engine: &TranslationEngine,
    units: &[TranslationUnit],
    providers: &[OpenAiProvider],
) {
    let cancel = CancellationToken::new();
    let result = engine
        .run(
            units,
            providers,
            &TranslationPolicy::default(),
            &Default::default(),
            &cancel,
            |progress| {
                if progress.message.starts_with("正在使用") {
                    cancel.cancel();
                }
            },
        )
        .await;
    assert!(matches!(result, Err(ExecutionError::Cancelled)));
}

#[tokio::test]
async fn cancelling_before_dispatch_leaves_no_uncertain_request() {
    let directory = tempfile::tempdir().unwrap();
    let engine = TranslationEngine::new(directory.path().into(), None);
    let providers = [provider()];
    cancel_before_send(&engine, &[unit("one", "hello")], &providers).await;
    assert_eq!(providers[0].request_count(), 0);
    let journal: ExecutionJournal =
        read_json(&directory.path().join("translation-execution.json")).unwrap();
    assert!(journal.pending.is_empty());
}

#[tokio::test]
async fn cancelling_in_flight_then_before_resend_keeps_the_original_uncertainty() {
    let directory = tempfile::tempdir().unwrap();
    let engine = TranslationEngine::new(directory.path().into(), None);
    let units = [unit("one", "hello")];
    let policy = TranslationPolicy::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let providers = [local_provider(format!(
        "http://{}/v1",
        listener.local_addr().unwrap()
    ))];
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    let server = tokio::spawn(async move {
        use tokio::io::AsyncReadExt;
        let (mut socket, _) = listener.accept().await.unwrap();
        socket.read_exact(&mut [0; 4]).await.unwrap();
        stop.cancel();
    });
    let result = engine
        .run(
            &units,
            &providers,
            &policy,
            &Default::default(),
            &cancel,
            |_| {},
        )
        .await;
    server.await.unwrap();
    assert!(matches!(result, Err(ExecutionError::Cancelled)));
    assert_eq!(providers[0].request_count(), 1);

    cancel_before_send(&engine, &units, &providers).await;
    let journal: ExecutionJournal =
        read_json(&directory.path().join("translation-execution.json")).unwrap();
    assert_eq!(journal.pending.len(), 1);
    assert_eq!(providers[0].request_count(), 1);
}

#[tokio::test]
async fn cancelling_a_rate_limited_retry_keeps_the_batch_resumable() {
    let server = mock_sequence(vec![
        (429, json!({"error":"busy"})),
        (200, chat_reply(r#"{"0":"你好"}"#)),
    ]);
    let providers = [local_provider(server.0)];
    let directory = tempfile::tempdir().unwrap();
    let engine = TranslationEngine::new(directory.path().into(), None);
    let units = [unit("one", "hello")];
    let policy = TranslationPolicy::default();
    let options = TranslationOptions {
        retry_uncertain_requests: false,
        ..Default::default()
    };
    let task = TranslationTask {
        id: Some(uuid::Uuid::new_v4()),
        options: &options,
    };
    let cancel = CancellationToken::new();
    let result = engine
        .run_task(&units, &providers, &policy, task, &cancel, |progress| {
            if progress.stage == "等待重试" {
                cancel.cancel();
            }
        })
        .await;
    assert!(matches!(result, Err(ExecutionError::Cancelled)));
    assert_eq!(providers[0].request_count(), 1);
    let resumed = engine
        .run_task(
            &units,
            &providers,
            &policy,
            task,
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!((resumed.completed, resumed.failed), (1, 0));
    assert_eq!(resumed.translations["one"], "你好");
    assert_eq!(providers[0].request_count(), 2);
    server.2.join().unwrap();
}

#[tokio::test]
async fn operational_failure_cancels_retry_delay_without_falling_back() {
    let server = mock_once(503, json!({"error":"unavailable"}));
    let providers = [
        local_provider(server.0).with_display_name("主要翻译".into()),
        provider().with_display_name("备用翻译".into()),
    ];
    let directory = tempfile::tempdir().unwrap();
    let cancellation = CancellationToken::new();
    let cancel = cancellation.clone();
    let result = TranslationEngine::new(directory.path().into(), None)
        .run(
            &[unit("1", "hello")],
            &providers,
            &TranslationPolicy::default(),
            &TranslationOptions::default(),
            &cancellation,
            move |progress| {
                if progress.stage == "等待重试" {
                    assert_eq!(
                        progress.message,
                        "翻译 API「主要翻译」（test）请求失败：服务商异常（HTTP 503）。10 秒后进行第 1 / 5 次重试。"
                    );
                    cancel.cancel()
                }
            },
        )
        .await;
    assert!(matches!(result, Err(ExecutionError::Cancelled)));
    let _ = server.1.recv().unwrap();
    server.2.join().unwrap();
    let journal: ExecutionJournal =
        read_json(&directory.path().join("translation-execution.json")).unwrap();
    assert_eq!(journal.pending.len(), 1);
    assert!(journal.refusals.is_empty());
}
#[tokio::test]
async fn plain_text_mode_sends_only_source_and_keeps_refusal_like_dialogue() {
    let server = mock_once(
        200,
        json!({"choices":[{"finish_reason":"stop","message":{"content":"抱歉，我无法帮助你。"}}],"usage":{"prompt_tokens":5,"completion_tokens":5}}),
    );
    let provider = OpenAiProvider::new(ProviderSettings {
        endpoint: server.0,
        api_key: String::new(),
        model: "local-translator".into(),
        protocol: ApiProtocol::ChatCompletions,
        translation_format: TranslationFormat::PlainText,
        analysis_reasoning_effort: Some("high".into()),
        max_concurrency: None,
    })
    .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let units = [unit("dialogue-id", "I cannot help you.")];
    let result = TranslationEngine::new(directory.path().into(), None)
        .run(
            &units,
            &[provider],
            &TranslationPolicy::default(),
            &TranslationOptions::default(),
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(result.translations["dialogue-id"], "抱歉，我无法帮助你。");
    let request = server.1.recv().unwrap();
    assert_eq!(request["messages"][1]["content"], "I cannot help you.");
    assert!(request.get("max_tokens").is_none());
    assert!(request.get("max_completion_tokens").is_none());
    assert!(request.get("reasoning_effort").is_none());
    server.2.join().unwrap();
}
#[tokio::test]
async fn responses_mode_restores_markers_and_reads_native_usage_fields() {
    let server = mock_once(
        200,
        json!({"id":"response-id","status":"completed","output":[{"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"{\"0\":\"你好{v0_0}\"}"}]}],"usage":{"input_tokens":7,"output_tokens":2,"input_tokens_details":{"cached_tokens":5}}}),
    );
    let provider = OpenAiProvider::new(ProviderSettings {
        endpoint: server.0,
        api_key: String::new(),
        model: "responses-model".into(),
        protocol: ApiProtocol::Responses,
        translation_format: TranslationFormat::JsonBatch,
        analysis_reasoning_effort: None,
        max_concurrency: None,
    })
    .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let result = TranslationEngine::new(directory.path().into(), None)
        .run(
            &[unit("original-id", "Hello [name]")],
            &[provider],
            &TranslationPolicy::default(),
            &TranslationOptions::default(),
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(result.translations["original-id"], "你好[name]");
    assert_eq!(
        (
            result.usage.input_tokens,
            result.usage.output_tokens,
            result.usage.cached_tokens
        ),
        (7, 2, Some(5))
    );
    let request = server.1.recv().unwrap();
    assert_eq!(request["store"], false);
    assert!(request.get("max_output_tokens").is_none());
    assert!(request.get("messages").is_none());
    server.2.join().unwrap();
}
#[tokio::test]
async fn tool_requests_retry_rate_limits_three_times_and_stop() {
    let server = mock_sequence(vec![(429, json!({})), (429, json!({})), (429, json!({}))]);
    let provider = local_provider(server.0);
    let error=provider.complete(&[json!({"role":"user","content":"inspect"})],Some(&[json!({"name":"read","description":"read","parameters":{"type":"object","properties":{}}})]),32,&CancellationToken::new()).await.unwrap_err();
    assert_eq!(error.status_code, Some(429));
    for _ in 0..3 {
        let request = server.1.recv().unwrap();
        assert_eq!(request["tools"][0]["function"]["strict"], false);
        assert_eq!(request["reasoning_effort"], "high");
    }
    server.2.join().unwrap();
}
#[tokio::test]
async fn stateless_responses_tools_keep_encrypted_reasoning_for_resume() {
    let server = mock_once(
        200,
        json!({"status":"completed","output":[{"type":"reasoning","id":"r","encrypted_content":"opaque"},{"type":"function_call","call_id":"call-a","name":"read","arguments":"{}"}],"usage":{"input_tokens":3,"output_tokens":2}}),
    );
    let provider = OpenAiProvider::new(ProviderSettings {
        endpoint: server.0,
        api_key: String::new(),
        model: "responses-model".into(),
        protocol: ApiProtocol::Responses,
        translation_format: TranslationFormat::JsonBatch,
        analysis_reasoning_effort: Some("high".into()),
        max_concurrency: None,
    })
    .unwrap();
    let completion=provider.complete(&[json!({"role":"user","content":"inspect"})],Some(&[json!({"type":"function","function":{"name":"read","description":"read","parameters":{"type":"object","properties":{}}}})]),32,&CancellationToken::new()).await.unwrap();
    assert_eq!(completion.tool_calls[0].id, "call-a");
    assert_eq!(completion.output_items[0]["encrypted_content"], "opaque");
    let request = server.1.recv().unwrap();
    assert_eq!(request["include"][0], "reasoning.encrypted_content");
    assert_eq!(request["tools"][0]["strict"], false);
    assert_eq!(request["store"], false);
    server.2.join().unwrap();
}
#[tokio::test]
async fn recovers_paid_legacy_response_before_replanning_batches() {
    let directory = tempfile::tempdir().unwrap();
    let units = vec![unit("old-id", "hello"), unit("duplicate-id", "hello")];
    let policy = TranslationPolicy::default();
    let provider = provider();
    let intent = TranslationIntent {
        request_key: "a".repeat(64),
        provider: provider.identity().into(),
        sent_at: now(),
        units: vec![PendingTranslation {
            id: "old-id".into(),
            memory_key: memory_key(&units[0], &policy),
        }],
        candidate_only: false,
        retranslation_id: None,
    };
    let response = TranslationResponse {
        translations: BTreeMap::from([("old-id".into(), "你好".into())]),
        refused_ids: BTreeSet::new(),
        usage: TokenUsage {
            input_tokens: 12,
            output_tokens: 3,
            estimated: false,
            cached_tokens: Some(8),
        },
        provider_request_id: Some("paid-request".into()),
    };
    write_json(
        &directory
            .path()
            .join("responses")
            .join(format!("{}.request.json", intent.request_key)),
        &intent,
    )
    .unwrap();
    write_json(
        &directory
            .path()
            .join("responses")
            .join(format!("{}.json", intent.request_key)),
        &response,
    )
    .unwrap();
    let result = TranslationEngine::new(directory.path().into(), None)
        .run(
            &units,
            &[provider],
            &policy,
            &TranslationOptions {
                batch_size: 1,
                ..Default::default()
            },
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(
        (
            result.completed,
            result.cache_hits,
            result.usage.input_tokens
        ),
        (2, 2, 0)
    );
    assert_eq!(result.translations["duplicate-id"], "你好");
}
#[tokio::test]
async fn parallel_primary_providers_share_initial_batches_and_report_committed_rows() {
    let first = mock_once(200, chat_reply(r#"{"0":"甲","1":"乙"}"#));
    let second = mock_once(200, chat_reply("丙"));
    let providers = [
        local_provider(first.0),
        local_provider_with_format(second.0, TranslationFormat::PlainText),
        provider(),
    ];
    let directory = tempfile::tempdir().unwrap();
    let units = [
        unit("first", "hello"),
        unit("duplicate", "hello"),
        unit("second", "bye"),
        unit("third", "thanks"),
    ];
    let options = TranslationOptions {
        batch_size: 2,
        primary_provider_count: 2,
        ..Default::default()
    };
    let engine = TranslationEngine::new(directory.path().into(), None);
    let mut progress = Vec::new();
    let result = engine
        .run(
            &units,
            &providers,
            &TranslationPolicy::default(),
            &options,
            &CancellationToken::new(),
            |update| progress.push(update),
        )
        .await
        .unwrap();
    assert_eq!(
        (result.completed, result.failed, result.cache_hits),
        (4, 0, 1)
    );
    assert_eq!(result.translations["first"], "甲");
    assert_eq!(result.translations["duplicate"], "甲");
    assert_eq!(result.translations["second"], "乙");
    assert_eq!(result.translations["third"], "丙");
    assert!(
        progress
            .iter()
            .any(|update| update.provider_states[0].in_flight == 1
                && update.provider_states[1].in_flight == 1)
    );
    let states = &progress.last().unwrap().provider_states;
    assert_eq!(
        states
            .iter()
            .map(|state| state.completed)
            .collect::<Vec<_>>(),
        [3, 1, 0]
    );
    assert!(states.iter().all(|state| state.in_flight == 0));
    assert_eq!(providers[2].request_count(), 0);
    first.2.join().unwrap();
    second.2.join().unwrap();
    let cached = engine
        .run(
            &units,
            &providers,
            &TranslationPolicy::default(),
            &options,
            &CancellationToken::new(),
            |update| {
                assert!(
                    update
                        .provider_states
                        .iter()
                        .all(|state| state.completed == 0)
                )
            },
        )
        .await
        .unwrap();
    assert_eq!(cached.cache_hits, 4);
}

#[tokio::test]
async fn rejected_batch_tries_remaining_primary_providers_before_ordered_backups() {
    let refusal =
        json!({"choices":[{"finish_reason":"stop","message":{"refusal":"Content is restricted"}}]});
    let first = mock_once(200, refusal.clone());
    let second = mock_once(200, refusal.clone());
    let backup = mock_once(200, refusal);
    let last = mock_once(200, chat_reply(r#"{"0":"译文"}"#));
    let providers = [
        local_provider(first.0),
        local_provider(second.0),
        local_provider(backup.0),
        local_provider(last.0),
    ];
    let directory = tempfile::tempdir().unwrap();
    let result = TranslationEngine::new(directory.path().into(), None)
        .run(
            &[unit("one", "hello")],
            &providers,
            &TranslationPolicy::default(),
            &TranslationOptions {
                primary_provider_count: 2,
                ..Default::default()
            },
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!((result.completed, result.failed), (1, 0));
    assert!(
        providers
            .iter()
            .all(|provider| provider.request_count() == 1)
    );
    first.2.join().unwrap();
    second.2.join().unwrap();
    backup.2.join().unwrap();
    last.2.join().unwrap();
}

#[tokio::test]
async fn unavailable_primary_is_disabled_and_backup_continues_pending_work() {
    let unavailable = mock_once(401, json!({"error":{"message":"unauthorized"}}));
    let reply = chat_reply(r#"{"0":"译文"}"#);
    let backup = mock_sequence(vec![
        (200, reply.clone()),
        (200, reply.clone()),
        (200, reply),
    ]);
    let providers = [local_provider(unavailable.0), local_provider(backup.0)];
    let directory = tempfile::tempdir().unwrap();
    let mut progress = Vec::new();
    let result = TranslationEngine::new(directory.path().into(), None)
        .run(
            &[
                unit("one", "hello"),
                unit("two", "bye"),
                unit("three", "thanks"),
            ],
            &providers,
            &TranslationPolicy::default(),
            &TranslationOptions {
                batch_size: 1,
                ..Default::default()
            },
            &CancellationToken::new(),
            |update| progress.push(update),
        )
        .await
        .unwrap();
    assert_eq!((result.completed, result.failed), (3, 0));
    assert_eq!(providers[0].request_count(), 1);
    assert_eq!(providers[1].request_count(), 3);
    let states = &progress.last().unwrap().provider_states;
    assert!(states[0].disabled);
    assert_eq!(states[1].completed, 3);
    unavailable.2.join().unwrap();
    backup.2.join().unwrap();
}

#[tokio::test]
async fn disabled_pool_marks_unassigned_rows_failed() {
    let unavailable = mock_once(401, json!({"error":{"message":"unauthorized"}}));
    let directory = tempfile::tempdir().unwrap();
    let mut failures = BTreeMap::new();
    let result = TranslationEngine::new(directory.path().into(), None)
        .run(
            &[unit("a", "one"), unit("b", "two"), unit("c", "three")],
            &[local_provider(unavailable.0)],
            &TranslationPolicy::default(),
            &TranslationOptions {
                batch_size: 1,
                ..Default::default()
            },
            &CancellationToken::new(),
            |progress| {
                for (id, reason) in progress.failure_updates {
                    assert!(failures.insert(id, reason.unwrap()).is_none());
                }
            },
        )
        .await
        .unwrap();
    assert_eq!((result.completed, result.failed), (0, 3));
    assert_eq!(failures.len(), 3);
    let issues = load_issues(directory.path());
    assert_eq!(issues.len(), failures.len());
    for issue in issues {
        assert_eq!(issue.code, ISSUE_PROVIDER_REQUEST_FAILED);
        assert_eq!(failures[&issue.unit_id.unwrap()], issue.message);
    }
    assert_eq!(unavailable.1.try_iter().count(), 1);
    unavailable.2.join().unwrap();
}

#[tokio::test]
async fn prior_unknown_result_retains_unresolved_rows_after_retry() {
    let refusal =
        json!({"choices":[{"finish_reason":"stop","message":{"refusal":"Content is restricted"}}]});
    let partial = chat_reply(r#"{"0":"译文","1":null}"#);
    for (response, expected_completed) in [(refusal, 0), (partial, 1)] {
        let first = mock_sequence(vec![(503, json!({"error":"unavailable"})), (200, response)]);
        let backup = provider();
        let providers = [local_provider(first.0), backup];
        let directory = tempfile::tempdir().unwrap();
        let units = [unit("one", "hello"), unit("two", "bye")];
        let engine = TranslationEngine::new(directory.path().into(), None);
        let policy = TranslationPolicy::default();
        let options = TranslationOptions {
            retry_uncertain_requests: false,
            ..Default::default()
        };
        let result = engine
            .run(
                &units,
                &providers,
                &policy,
                &options,
                &CancellationToken::new(),
                |_| {},
            )
            .await
            .unwrap();
        assert_eq!(
            (result.completed, result.failed),
            (expected_completed, 2 - expected_completed)
        );
        assert_eq!(providers[0].request_count(), 2);
        assert_eq!(providers[1].request_count(), 0);
        let journal: ExecutionJournal =
            read_json(&directory.path().join("translation-execution.json")).unwrap();
        assert_eq!(journal.pending.len(), 1);
        let pending = journal.pending.values().next().unwrap();
        assert!(pending.response.is_none());
        assert_eq!(pending.request.units.len(), 2 - expected_completed);
        assert!(
            load_issues(directory.path())
                .iter()
                .all(|issue| issue.code == ISSUE_REQUEST_OUTCOME_UNKNOWN)
        );
        let resumed = engine
            .run(
                &units,
                &providers,
                &policy,
                &options,
                &CancellationToken::new(),
                |_| {},
            )
            .await
            .unwrap();
        assert_eq!(
            (resumed.completed, resumed.failed),
            (expected_completed, 2 - expected_completed)
        );
        assert_eq!(providers[0].request_count(), 2);
        assert_eq!(providers[1].request_count(), 0);
        first.2.join().unwrap();
    }
}

#[tokio::test]
async fn uncertain_request_is_not_resent_when_batch_size_changes() {
    let directory = tempfile::tempdir().unwrap();
    let units = vec![unit("1", "hello"), unit("2", "bye")];
    let policy = TranslationPolicy::default();
    let provider = provider();
    let intent = TranslationIntent {
        request_key: "b".repeat(64),
        provider: provider.identity().into(),
        sent_at: now(),
        units: units
            .iter()
            .map(|unit| PendingTranslation {
                id: unit.id.clone(),
                memory_key: memory_key(unit, &policy),
            })
            .collect(),
        candidate_only: false,
        retranslation_id: None,
    };
    let journal = ExecutionJournal {
        pending: BTreeMap::from([(
            intent.request_key.clone(),
            Receipt {
                request: intent,
                response: None,
                prior_outcome_unknown: false,
            },
        )]),
        ..Default::default()
    };
    write_json(
        &directory.path().join("translation-execution.json"),
        &journal,
    )
    .unwrap();
    let result = TranslationEngine::new(directory.path().into(), None)
        .run(
            &units,
            &[provider.clone(), provider],
            &policy,
            &TranslationOptions {
                batch_size: 1,
                primary_provider_count: 2,
                retry_uncertain_requests: false,
                ..Default::default()
            },
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!((result.completed, result.failed), (0, 2));
}
#[tokio::test]
async fn paid_retranslation_recovers_duplicate_selected_ids_without_resending() {
    let directory = tempfile::tempdir().unwrap();
    let units = [unit("1", "hello"), unit("2", "hello"), unit("3", "hello")];
    let policy = TranslationPolicy::default();
    let options = TranslationOptions {
        unit_ids: Some(vec!["1".into(), "2".into()]),
        retranslation_id: Some("a".repeat(32)),
        ..Default::default()
    };
    let intent = TranslationIntent {
        request_key: "b".repeat(64),
        provider: "test".into(),
        sent_at: now(),
        units: vec![PendingTranslation {
            id: "1".into(),
            memory_key: memory_key(&units[0], &policy),
        }],
        candidate_only: false,
        retranslation_id: options.retranslation_id.clone(),
    };
    let journal = ExecutionJournal {
        pending: BTreeMap::from([(
            intent.request_key.clone(),
            Receipt {
                request: intent,
                prior_outcome_unknown: false,
                response: Some(TranslationResponse {
                    translations: BTreeMap::from([("1".into(), "你好".into())]),
                    refused_ids: BTreeSet::new(),
                    usage: TokenUsage::default(),
                    provider_request_id: Some("paid-request".into()),
                }),
            },
        )]),
        ..Default::default()
    };
    write_json(
        &directory.path().join("translation-execution.json"),
        &journal,
    )
    .unwrap();
    let cancellation = CancellationToken::new();
    let stop_new_request = cancellation.clone();
    let result = TranslationEngine::new(directory.path().into(), None)
        .run(
            &units,
            &[provider()],
            &policy,
            &options,
            &cancellation,
            move |progress| {
                if progress.stage == "翻译" {
                    stop_new_request.cancel();
                }
            },
        )
        .await
        .expect("the saved paid result must complete the selection without another API call");
    assert_eq!((result.completed, result.cache_hits), (2, 2));
    let edits = TranslationEdits::load(directory.path()).unwrap();
    assert_eq!(
        edits.find(&units[1], &policy.target_language).unwrap().text,
        "你好"
    );
    assert!(edits.find(&units[2], &policy.target_language).is_none());
}
#[tokio::test]
async fn retranslation_updates_selected_ids_without_changing_shared_draft() {
    let directory = tempfile::tempdir().unwrap();
    let units = [unit("1", "hello"), unit("2", "hello")];
    let policy = TranslationPolicy::default();
    let mut memory = TranslationMemory::load(directory.path().join("memory"), None).unwrap();
    let key = memory_key(&units[0], &policy);
    memory
        .store_batch(vec![(
            key.clone(),
            MemoryEntry {
                key: None,
                source_text: "hello".into(),
                context: "scene".into(),
                translation: "旧译文".into(),
                provider: "old".into(),
                created_at: now(),
            },
        )])
        .unwrap();
    let options = TranslationOptions {
        unit_ids: Some(vec!["1".into()]),
        retranslation_id: Some("c".repeat(32)),
        ..Default::default()
    };
    let intent = TranslationIntent {
        request_key: "d".repeat(64),
        provider: "new".into(),
        sent_at: now(),
        units: vec![PendingTranslation {
            id: "1".into(),
            memory_key: key,
        }],
        candidate_only: false,
        retranslation_id: options.retranslation_id.clone(),
    };
    let response = TranslationResponse {
        translations: BTreeMap::from([("1".into(), "新译文".into())]),
        refused_ids: BTreeSet::new(),
        usage: TokenUsage::default(),
        provider_request_id: None,
    };
    let (mut committed, _) = TranslationEngine::new(directory.path().into(), None)
        .commit_responses(
            &[&units[0]],
            &Arc::new(policy.clone().prepare(units.len())),
            &options,
            vec![(intent, response)],
            CommitState {
                memory,
                issues: Vec::new(),
            },
        )
        .await
        .unwrap();
    let edits = TranslationEdits::load(directory.path()).unwrap();
    assert_eq!(
        edits.find(&units[0], &policy.target_language).unwrap().text,
        "新译文"
    );
    assert!(edits.find(&units[1], &policy.target_language).is_none());
    assert_eq!(
        committed.memory.find(&units[1], &policy).unwrap(),
        Some("旧译文")
    );
}

#[tokio::test]
async fn translation_engine_dispatches_batches_concurrently_up_to_api_limit() {
    use std::io::Read;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let active = Arc::new(AtomicUsize::new(0));
    let max_seen = Arc::new(AtomicUsize::new(0));
    let active_server = Arc::clone(&active);
    let max_seen_server = Arc::clone(&max_seen);
    let server = std::thread::spawn(move || {
        let mut handles = Vec::new();
        for _ in 0..4 {
            let (mut stream, _) = listener.accept().unwrap();
            let active = Arc::clone(&active_server);
            let max_seen = Arc::clone(&max_seen_server);
            handles.push(std::thread::spawn(move || {
                let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                max_seen.fetch_max(current, Ordering::SeqCst);
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut request = Vec::new();
                let mut buffer = [0_u8; 4096];
                let mut expected = None;
                loop {
                    let size = stream.read(&mut buffer).unwrap();
                    assert!(size > 0);
                    request.extend_from_slice(&buffer[..size]);
                    if expected.is_none()
                        && let Some(start) =
                            request.windows(4).position(|bytes| bytes == b"\r\n\r\n")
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
                        break;
                    }
                }
                let (start, size) = expected.unwrap();
                let req: Value =
                    serde_json::from_slice(&request[start..start + size]).unwrap();
                let payload: Value =
                    serde_json::from_str(req["messages"][1]["content"].as_str().unwrap())
                        .unwrap();
                let text = payload["items"]["0"].as_str().unwrap();
                std::thread::sleep(Duration::from_millis(120));
                active.fetch_sub(1, Ordering::SeqCst);
                let reply = json!({"0": format!("zh:{text}")}).to_string();
                let body = json!({
                    "choices": [{
                        "finish_reason": "stop",
                        "message": {"content": reply}
                    }],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 5}
                })
                .to_string();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
    });

    let provider = OpenAiProvider::new(ProviderSettings {
        endpoint: format!("http://{address}/v1"),
        api_key: String::new(),
        model: "concurrent-batch".into(),
        protocol: ApiProtocol::ChatCompletions,
        translation_format: TranslationFormat::JsonBatch,
        analysis_reasoning_effort: None,
        max_concurrency: Some(2),
    })
    .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let units = [
        unit("u0", "one"),
        unit("u1", "two"),
        unit("u2", "three"),
        unit("u3", "four"),
    ];
    let result = TranslationEngine::new(directory.path().into(), None)
        .run(
            &units,
            &[provider],
            &TranslationPolicy::default(),
            &TranslationOptions {
                batch_size: 1,
                ..Default::default()
            },
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
    server.join().unwrap();
    assert_eq!(result.completed, 4);
    assert_eq!(result.failed, 0);
    assert_eq!(result.translations["u0"], "zh:one");
    assert_eq!(result.translations["u1"], "zh:two");
    assert_eq!(result.translations["u2"], "zh:three");
    assert_eq!(result.translations["u3"], "zh:four");
    assert_eq!(max_seen.load(Ordering::SeqCst), 2);
}

#[test]
fn rate_tracker_tracks_recent_window_and_ignores_short_spikes() {
    let start = Instant::now();
    let mut tracker = RateTracker::start(start);
    assert_eq!(tracker.units_per_second(start), None);

    // Sub-100ms completions do not report unstable spike rates.
    tracker.record(start + Duration::from_millis(20), 50);
    assert_eq!(
        tracker.units_per_second(start + Duration::from_millis(20)),
        None
    );

    let mut tracker = RateTracker::start(start);
    tracker.record(start + Duration::from_secs(10), 50);
    assert_eq!(
        tracker.units_per_second(start + Duration::from_secs(10)),
        Some(5.0)
    );
    // Zero-delta batches do not alter the window.
    tracker.record(start + Duration::from_secs(15), 0);
    tracker.record(start + Duration::from_secs(20), 50);
    assert_eq!(
        tracker.units_per_second(start + Duration::from_secs(20)),
        Some(5.0)
    );

    // Stalling beyond the window decays using the last completion anchor.
    let stalled = tracker
        .units_per_second(start + Duration::from_secs(100))
        .unwrap();
    assert!((stalled - (50.0 / 90.0)).abs() < 1e-6);

    // After a slower batch completes beyond the 60s window, older fast samples are dropped.
    tracker.record(start + Duration::from_secs(110), 50);
    let slowed = tracker
        .units_per_second(start + Duration::from_secs(110))
        .unwrap();
    assert!((slowed - (50.0 / 90.0)).abs() < 1e-6);
}

fn mock_dynamic<F>(handler: F) -> (String, std::sync::mpsc::Receiver<Value>, std::thread::JoinHandle<()>)
where
    F: FnMut(usize, &Value) -> Option<(u16, Value)> + Send + 'static,
{
    use std::io::Read;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    let mut handler = handler;
    let handle = std::thread::spawn(move || {
        let mut index = 0usize;
        while let Ok((mut stream, _)) = listener.accept() {
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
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
                    let parsed: Value =
                        serde_json::from_slice(&request[start..start + size]).unwrap();
                    let Some((status, body)) = handler(index, &parsed) else {
                        return;
                    };
                    sender.send(parsed).unwrap();
                    let body = body.to_string();
                    write!(
                        stream,
                        "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nRetry-After: 0\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap();
                    index += 1;
                    break;
                }
            }
        }
    });
    (format!("http://{address}/v1"), receiver, handle)
}

fn batch_items(request: &Value) -> Value {
    let mut payload: Value =
        serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
    payload["items"].take()
}

fn batch_units(count: usize) -> Vec<TranslationUnit> {
    (0..count)
        .map(|i| unit(&format!("u{i}"), &format!("line-{i}")))
        .collect()
}

fn batch_sizes(requests: &std::sync::mpsc::Receiver<Value>) -> Vec<usize> {
    requests
        .try_iter()
        .map(|req| batch_items(&req).as_object().unwrap().len())
        .collect()
}

#[tokio::test]
async fn persistent_batch_errors_stop_after_one_smaller_request() {
    for response in [
        (400, json!({"error":{"message":"Unsupported parameter"}})),
        (422, json!({"error":"Invalid model"})),
        (200, chat_reply("not JSON")),
    ] {
        let (endpoint, requests, _) = mock_dynamic(move |_, _| Some(response.clone()));
        let provider =
            local_provider_with_concurrency(endpoint, TranslationFormat::JsonBatch, Some(1));
        let directory = tempfile::tempdir().unwrap();
        let mut disabled = false;
        let result = TranslationEngine::new(directory.path().into(), None)
            .run(
                &batch_units(100),
                &[provider],
                &TranslationPolicy::default(),
                &TranslationOptions::default(),
                &CancellationToken::new(),
                |progress| disabled = progress.provider_states[0].disabled,
            )
            .await
            .unwrap();
        assert_eq!(batch_sizes(&requests), [50, 50, 12]);
        assert!(disabled);
        assert_eq!((result.completed, result.failed), (0, 100));
    }
}

#[tokio::test]
async fn successful_smaller_batches_limit_new_work_and_recover_the_failed_rows() {
    let (endpoint, requests, _) = mock_dynamic(|index, req| {
        let items = batch_items(req);
        // The successful second batch breaks the streak. Only batches 3 and 4
        // should trigger the reduction for subsequent work.
        if index != 1 && items.as_object().unwrap().len() > 12 {
            Some((200, chat_reply("not JSON")))
        } else {
            Some((200, chat_reply(&items.to_string())))
        }
    });
    let provider = local_provider_with_concurrency(endpoint, TranslationFormat::JsonBatch, Some(1));
    let directory = tempfile::tempdir().unwrap();
    let result = TranslationEngine::new(directory.path().into(), None)
        .run(
            &batch_units(250),
            &[provider],
            &TranslationPolicy::default(),
            &TranslationOptions::default(),
            &CancellationToken::new(),
            |progress| assert!(!progress.provider_states[0].disabled),
        )
        .await
        .unwrap();
    assert_eq!((result.completed, result.failed), (250, 0));
    let sizes = batch_sizes(&requests);
    assert_eq!(&sizes[..5], [50, 50, 50, 50, 12]);
    assert!(sizes[4..].iter().all(|size| *size <= 12));
}

#[tokio::test]
async fn concurrent_failures_wait_for_a_small_batch_before_switching_to_backup() {
    let (primary, requests, _) = mock_dynamic(|_, _| Some((200, chat_reply("not JSON"))));
    let (backup, _backup_requests, _) =
        mock_dynamic(|_, req| Some((200, chat_reply(&batch_items(req).to_string()))));
    let providers = [
        local_provider_with_concurrency(primary, TranslationFormat::JsonBatch, Some(3)),
        local_provider(backup),
    ];
    let directory = tempfile::tempdir().unwrap();
    let mut disabled = Vec::new();
    let result = TranslationEngine::new(directory.path().into(), None)
        .run(
            &batch_units(64),
            &providers,
            &TranslationPolicy::default(),
            &TranslationOptions {
                batch_size: 8,
                ..Default::default()
            },
            &CancellationToken::new(),
            |progress| {
                if progress.stage == "停用翻译 API" {
                    disabled.push(progress.provider_states);
                }
            },
        )
        .await
        .unwrap();
    let mut sizes = batch_sizes(&requests);
    assert_eq!(sizes.pop(), Some(2));
    assert!((3..=4).contains(&sizes.len()));
    assert!(sizes.iter().all(|&size| size == 8));
    assert_eq!(disabled.len(), 1);
    assert!(disabled[0][0].disabled && !disabled[0][1].disabled);
    assert_eq!((result.completed, result.failed), (64, 0));
}

#[tokio::test]
async fn content_filters_and_output_limits_still_recover_without_disabling_the_provider() {
    for response in [
        (400, json!({"error":{"code":"content_filter"}})),
        (
            200,
            json!({"choices":[{"finish_reason":"length","message":{"content":"{"}}]}),
        ),
    ] {
        let (endpoint, _requests, _) = mock_dynamic(move |_, req| {
            let items = batch_items(req);
            if items.as_object().unwrap().len() > 1 {
                Some(response.clone())
            } else {
                Some((200, chat_reply(&items.to_string())))
            }
        });
        let directory = tempfile::tempdir().unwrap();
        let result = TranslationEngine::new(directory.path().into(), None)
            .run(
                &batch_units(16),
                &[local_provider(endpoint)],
                &TranslationPolicy::default(),
                &TranslationOptions {
                    batch_size: 4,
                    ..Default::default()
                },
                &CancellationToken::new(),
                |progress| assert!(!progress.provider_states[0].disabled),
            )
            .await
            .unwrap();
        assert_eq!((result.completed, result.failed), (16, 0));
    }
}

#[tokio::test]
async fn persistent_rate_limits_stop_after_two_exhausted_batches_and_reset_on_resume() {
    let (endpoint, _requests, _) = mock_dynamic(|index, req| {
        if index < 12 {
            Some((429, json!({"error":"rate limited"})))
        } else {
            Some((200, chat_reply(&batch_items(req).to_string())))
        }
    });
    let provider = local_provider_with_concurrency(endpoint, TranslationFormat::JsonBatch, Some(1));
    let directory = tempfile::tempdir().unwrap();
    let engine = TranslationEngine::new(directory.path().into(), None)
        .with_test_delays(Duration::from_millis(1), Duration::from_millis(1));
    let task = TranslationTask {
        id: Some(uuid::Uuid::new_v4()),
        options: &TranslationOptions::default(),
    };
    for (completed, failed, count) in [(0, 150, 12), (150, 0, 15)] {
        let result = engine
            .run_task(
                &batch_units(150),
                std::slice::from_ref(&provider),
                &TranslationPolicy::default(),
                task,
                &CancellationToken::new(),
                |_| {},
            )
            .await
            .unwrap();
        assert_eq!(provider.request_count(), count);
        assert_eq!((result.completed, result.failed), (completed, failed));
    }
}

#[tokio::test]
async fn auto_recovery_shrinks_whole_batch_refusal_to_rescue_clean_rows_and_stops_at_single_refusal() {
    let refusal =
        json!({"choices":[{"finish_reason":"stop","message":{"refusal":"Content is restricted"}}]});
    let (endpoint, rx, _server) = mock_dynamic(move |_index, req| {
        let payload: Value =
            serde_json::from_str(req["messages"][1]["content"].as_str().unwrap()).unwrap();
        let items = payload["items"].as_object().unwrap();
        if items.values().any(|value| value.as_str() == Some("FORBIDDEN")) {
            return Some((200, refusal.clone()));
        }
        let mut out = serde_json::Map::new();
        for (k, v) in items {
            out.insert(k.clone(), Value::String(format!("zh:{}", v.as_str().unwrap())));
        }
        Some((200, chat_reply(&Value::Object(out).to_string())))
    });
    let units: Vec<_> = (0..8)
        .map(|i| {
            let source = if i == 5 { "FORBIDDEN" } else { &format!("line-{i}") };
            unit(&format!("u{i}"), source)
        })
        .collect();
    let directory = tempfile::tempdir().unwrap();
    let provider = local_provider(endpoint);
    let result = TranslationEngine::new(directory.path().into(), None)
        .run(
            &units,
            std::slice::from_ref(&provider),
            &TranslationPolicy::default(),
            &TranslationOptions {
                batch_size: 8,
                ..Default::default()
            },
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();

    assert_eq!((result.completed, result.failed), (7, 1));
    assert!(!result.translations.contains_key("u5"));
    for i in (0..8).filter(|&i| i != 5) {
        assert_eq!(result.translations[&format!("u{i}")], format!("zh:line-{i}"));
    }
    let requests: Vec<_> = rx.try_iter().collect();
    let sizes: Vec<usize> = requests
        .iter()
        .map(|req| {
            let payload: Value =
                serde_json::from_str(req["messages"][1]["content"].as_str().unwrap()).unwrap();
            payload["items"].as_object().unwrap().len()
        })
        .collect();
    // 8 -> 2 (4 batches: 3 pass, 1 fails) -> 1 (2 single-item requests: 1 passes, 1 refuses and stops immediately).
    assert_eq!(sizes, [8, 2, 2, 2, 2, 1, 1]);
    let single_refusal_requests = requests
        .iter()
        .filter(|req| {
            let payload: Value =
                serde_json::from_str(req["messages"][1]["content"].as_str().unwrap()).unwrap();
            let items = payload["items"].as_object().unwrap();
            items.len() == 1 && items.get("0").and_then(Value::as_str) == Some("FORBIDDEN")
        })
        .count();
    assert_eq!(
        single_refusal_requests, 1,
        "explicit single-item refusal across all active providers must not be retried"
    );
}

#[tokio::test]
async fn auto_recovery_gives_last_single_item_second_attempt_with_feedback_despite_zero_progress() {
    // Subcase A: Last remaining unit fails validation on attempt 1 (0 progress), succeeds on attempt 2 with feedback.
    let server = mock_sequence(vec![
        (200, chat_reply(r#"{"0":"你好"}"#)),
        (200, chat_reply(r#"{"0":"你好{v0_0}"}"#)),
    ]);
    let directory = tempfile::tempdir().unwrap();
    let provider = local_provider(server.0);
    let result = TranslationEngine::new(directory.path().into(), None)
        .run(
            &[unit("only", "Hello [name]")],
            std::slice::from_ref(&provider),
            &TranslationPolicy::default(),
            &TranslationOptions {
                batch_size: 1,
                ..Default::default()
            },
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!((result.completed, result.failed), (1, 0));
    assert_eq!(result.translations["only"], "你好[name]");
    assert_eq!(provider.request_count(), 2);
    let requests: Vec<_> = server.1.try_iter().collect();
    let second_payload: Value =
        serde_json::from_str(requests[1]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert!(
        second_payload["meta"]["0"]["feedback"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
    );
    server.2.join().unwrap();

    // Subcase B: Single unit fails with unusable JSON twice, stops cleanly after exactly 2 attempts.
    let broken = mock_sequence(vec![
        (200, chat_reply("{not-json")),
        (200, chat_reply("{still-not-json")),
    ]);
    let directory = tempfile::tempdir().unwrap();
    let provider = local_provider(broken.0);
    let result = TranslationEngine::new(directory.path().into(), None)
        .run(
            &[unit("only", "Hello")],
            std::slice::from_ref(&provider),
            &TranslationPolicy::default(),
            &TranslationOptions {
                batch_size: 1,
                ..Default::default()
            },
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!((result.completed, result.failed), (0, 1));
    assert_eq!(provider.request_count(), 2);
    broken.2.join().unwrap();
}

#[tokio::test]
async fn auto_recovery_keeps_original_batch_size_on_rate_limit_and_stops_on_zero_progress() {
    let units: Vec<_> = (0..4)
        .map(|i| unit(&format!("u{i}"), &format!("source-{i}")))
        .collect();

    // Subcase A: 429 exhausts Pass 1 (6 attempts), then delayed Network recovery Pass 2 succeeds at full batch size 4.
    let mut replies: Vec<(u16, Value)> = (0..6)
        .map(|_| (429, json!({"error":"rate limited"})))
        .collect();
    replies.push((
        200,
        chat_reply(r#"{"0":"译0","1":"译1","2":"译2","3":"译3"}"#),
    ));
    let server = mock_sequence(replies);
    let directory = tempfile::tempdir().unwrap();
    let provider = local_provider(server.0);
    let result = TranslationEngine::new(directory.path().into(), None)
        .with_test_delays(Duration::from_millis(1), Duration::from_millis(10))
        .run(
            &units,
            std::slice::from_ref(&provider),
            &TranslationPolicy::default(),
            &TranslationOptions {
                batch_size: 4,
                retry_uncertain_requests: false,
                ..Default::default()
            },
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!((result.completed, result.failed), (4, 0));
    assert_eq!(provider.request_count(), 7);
    for req in server.1.try_iter() {
        let payload: Value =
            serde_json::from_str(req["messages"][1]["content"].as_str().unwrap()).unwrap();
        assert_eq!(
            payload["items"].as_object().unwrap().len(),
            4,
            "rate-limit recovery must preserve the original batch size"
        );
    }
    server.2.join().unwrap();

    // Subcase B: Persistent 429 stops after 1 zero-progress network recovery pass (6 + 6 = 12 requests) without shrinking.
    let persistent: Vec<(u16, Value)> = (0..12)
        .map(|_| (429, json!({"error":"rate limited"})))
        .collect();
    let server = mock_sequence(persistent);
    let directory = tempfile::tempdir().unwrap();
    let provider = local_provider(server.0);
    let result = TranslationEngine::new(directory.path().into(), None)
        .with_test_delays(Duration::from_millis(1), Duration::from_millis(10))
        .run(
            &units,
            std::slice::from_ref(&provider),
            &TranslationPolicy::default(),
            &TranslationOptions {
                batch_size: 4,
                retry_uncertain_requests: false,
                ..Default::default()
            },
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!((result.completed, result.failed), (0, 4));
    assert_eq!(provider.request_count(), 12);
    for req in server.1.try_iter() {
        let payload: Value =
            serde_json::from_str(req["messages"][1]["content"].as_str().unwrap()).unwrap();
        assert_eq!(payload["items"].as_object().unwrap().len(), 4);
    }
    server.2.join().unwrap();
}

#[tokio::test]
async fn auto_recovery_respects_retry_uncertain_requests_policy_for_server_errors() {
    let units: Vec<_> = (0..4)
        .map(|i| unit(&format!("u{i}"), &format!("source-{i}")))
        .collect();

    // retry_uncertain_requests = false: 503 marks outcome_unknown, so Pass 1 (6 attempts) stops with no recovery pass.
    let server = mock_sequence((0..6).map(|_| (503, json!({"error":"unavailable"}))).collect());
    let directory = tempfile::tempdir().unwrap();
    let provider = local_provider(server.0);
    let result = TranslationEngine::new(directory.path().into(), None)
        .with_test_delays(Duration::from_millis(1), Duration::from_millis(10))
        .run(
            &units,
            std::slice::from_ref(&provider),
            &TranslationPolicy::default(),
            &TranslationOptions {
                batch_size: 4,
                retry_uncertain_requests: false,
                ..Default::default()
            },
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!((result.completed, result.failed), (0, 4));
    assert_eq!(provider.request_count(), 6);
    server.2.join().unwrap();

    // retry_uncertain_requests = true: retries at full batch size 4 after cooldown and succeeds.
    let mut replies: Vec<(u16, Value)> = (0..6)
        .map(|_| (503, json!({"error":"unavailable"})))
        .collect();
    replies.push((
        200,
        chat_reply(r#"{"0":"译0","1":"译1","2":"译2","3":"译3"}"#),
    ));
    let server = mock_sequence(replies);
    let directory = tempfile::tempdir().unwrap();
    let provider = local_provider(server.0);
    let result = TranslationEngine::new(directory.path().into(), None)
        .with_test_delays(Duration::from_millis(1), Duration::from_millis(10))
        .run(
            &units,
            std::slice::from_ref(&provider),
            &TranslationPolicy::default(),
            &TranslationOptions {
                batch_size: 4,
                retry_uncertain_requests: true,
                ..Default::default()
            },
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!((result.completed, result.failed), (4, 0));
    assert_eq!(provider.request_count(), 7);
    for req in server.1.try_iter() {
        let payload: Value =
            serde_json::from_str(req["messages"][1]["content"].as_str().unwrap()).unwrap();
        assert_eq!(payload["items"].as_object().unwrap().len(), 4);
    }
    server.2.join().unwrap();
}

#[tokio::test]
async fn auto_recovery_cancels_cleanly_during_network_cooldown_and_skips_candidate_only() {
    // Cancelling during the network recovery cooldown returns Cancelled without sending a 7th request.
    let server = mock_sequence((0..6).map(|_| (429, json!({"error":"busy"}))).collect());
    let directory = tempfile::tempdir().unwrap();
    let provider = local_provider(server.0);
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    let result = TranslationEngine::new(directory.path().into(), None)
        .with_test_delays(Duration::from_millis(1), Duration::from_secs(10))
        .run(
            &[unit("u0", "hello"), unit("u1", "world")],
            std::slice::from_ref(&provider),
            &TranslationPolicy::default(),
            &TranslationOptions {
                batch_size: 2,
                ..Default::default()
            },
            &cancel,
            move |progress| {
                if progress.stage == "等待补跑" {
                    trigger.cancel();
                }
            },
        )
        .await;
    assert!(matches!(result, Err(ExecutionError::Cancelled)));
    assert_eq!(provider.request_count(), 6);
    server.2.join().unwrap();

    // candidate_only must NOT auto-retry validation failures.
    let server = mock_once(200, chat_reply(r#"{"0":"缺少占位符"}"#));
    let directory = tempfile::tempdir().unwrap();
    let provider = local_provider(server.0);
    let result = TranslationEngine::new(directory.path().into(), None)
        .run(
            &[unit("u0", "Hello [name]")],
            std::slice::from_ref(&provider),
            &TranslationPolicy::default(),
            &TranslationOptions {
                candidate_only: true,
                ..Default::default()
            },
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert!(result.is_err());
    assert_eq!(provider.request_count(), 1);
    server.2.join().unwrap();
}
