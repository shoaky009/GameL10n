//! Deterministic local HTTP SSE mock server and semantic assertion harness for
//! Core intelligent-adaptation replay tests.
//!
//! Boundary: this harness replays fixed model responses to verify host tool contracts,
//! context/evidence retention, scheduling, recovery, and text-identity invariants without
//! calling real LLM APIs. It does not evaluate real model quality or real Token savings.
use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
};

use gamel10n_core::{
    Application, ToolPaths,
    settings::{ApiProfile, PROTOCOL_CHAT_COMPLETIONS, PROTOCOL_RESPONSES},
};
use gamel10n_translation::files::hash_file;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    sync::oneshot,
    task::JoinHandle,
};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub enum ReplayProtocol {
    ChatCompletions,
    Responses,
}

impl ReplayProtocol {
    pub fn as_profile_str(self) -> &'static str {
        match self {
            Self::ChatCompletions => PROTOCOL_CHAT_COMPLETIONS,
            Self::Responses => PROTOCOL_RESPONSES,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayScript {
    pub schema_version: u32,
    pub purpose: String,
    pub protocol: ReplayProtocol,
    pub turns: Vec<ReplayTurn>,
}

impl ReplayScript {
    pub fn from_str(raw: &str) -> Self {
        let script: Self = serde_json::from_str(raw).expect("valid replay script JSON");
        assert_eq!(script.schema_version, 1, "unsupported replay script schema");
        assert!(
            !script.purpose.trim().is_empty(),
            "replay script must document its regression purpose"
        );
        script
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReplayTurn {
    pub note: Option<String>,
    #[serde(default = "default_http_status")]
    pub http_status: u16,
    pub error_body: Option<Value>,
    pub usage: ReplayUsage,
    pub text: Option<String>,
    pub reasoning_id: Option<String>,
    pub calls: Vec<ReplayCall>,
}

fn default_http_status() -> u16 {
    200
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReplayUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
}

impl Default for ReplayUsage {
    fn default() -> Self {
        Self {
            input_tokens: 1_200,
            output_tokens: 120,
            cached_tokens: 0,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayCall {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub arguments: Option<Value>,
    #[serde(default)]
    pub raw_arguments: Option<String>,
}

impl ReplayCall {
    fn serialized_arguments(&self) -> String {
        if let Some(raw) = &self.raw_arguments {
            raw.clone()
        } else {
            self.arguments
                .as_ref()
                .map_or_else(|| "{}".into(), Value::to_string)
        }
    }
}

#[derive(Clone, Debug)]
pub struct RecordedRequest {
    pub path: String,
    pub body: Value,
}

pub struct ReplayTranscript {
    pub protocol: ReplayProtocol,
    pub expected_turns: usize,
    pub extra_requests: usize,
    pub requests: Vec<RecordedRequest>,
}

impl ReplayTranscript {
    pub fn debug_tail(&self) -> String {
        let mut out = String::new();
        for (idx, req) in self.requests.iter().enumerate() {
            let items = self.request_items(idx);
            let tail = items
                .last()
                .map(|v| {
                    let s = v.to_string();
                    s.chars().take(500).collect::<String>()
                })
                .unwrap_or_default();
            out.push_str(&format!(
                "\n  [req #{idx} {} ({} items)] {tail}",
                req.path,
                items.len()
            ));
        }
        out
    }

    pub fn assert_all_turns_consumed(&self) {
        assert_eq!(
            self.extra_requests,
            0,
            "host sent {} extra request(s) beyond {} scripted turns{}",
            self.extra_requests,
            self.expected_turns,
            self.debug_tail()
        );
        assert_eq!(
            self.requests.len(),
            self.expected_turns,
            "expected {} model turn(s), observed {}{}",
            self.expected_turns,
            self.requests.len(),
            self.debug_tail()
        );
    }

    pub fn request_items(&self, turn_index: usize) -> &[Value] {
        let body = &self.requests[turn_index].body;
        match self.protocol {
            ReplayProtocol::ChatCompletions => body["messages"]
                .as_array()
                .map(Vec::as_slice)
                .expect("ChatCompletions messages array"),
            ReplayProtocol::Responses => body["input"]
                .as_array()
                .map(Vec::as_slice)
                .expect("Responses input array"),
        }
    }

    /// Flatten all textual message/input payloads visible to the model on `turn_index`.
    pub fn turn_text(&self, turn_index: usize) -> String {
        let mut out = String::new();
        let body = &self.requests[turn_index].body;
        if let Some(instructions) = body["instructions"].as_str() {
            out.push_str(instructions);
            out.push('\n');
        }
        for item in self.request_items(turn_index) {
            for field in ["content", "output", "arguments"] {
                if let Some(text) = item[field].as_str() {
                    out.push_str(text);
                    out.push('\n');
                }
            }
            if let Some(parts) = item["content"].as_array() {
                for part in parts {
                    if let Some(text) = part["text"].as_str() {
                        out.push_str(text);
                        out.push('\n');
                    }
                }
            }
        }
        out
    }

    /// Parse the JSON tool result delivered back to the model for `call_id` on `turn_index`.
    pub fn tool_result(&self, turn_index: usize, call_id: &str) -> Option<Value> {
        self.request_items(turn_index).iter().find_map(|item| {
            let matches_chat =
                item["role"] == "tool" && item["tool_call_id"].as_str() == Some(call_id);
            let matches_responses =
                item["type"] == "function_call_output" && item["call_id"].as_str() == Some(call_id);
            if !matches_chat && !matches_responses {
                return None;
            }
            let raw = item["content"]
                .as_str()
                .or_else(|| item["output"].as_str())?;
            Some(serde_json::from_str(raw).unwrap_or_else(|_| json!(raw)))
        })
    }

    /// Verify wire-level prompt prefix preservation between consecutive turns in the same segment.
    pub fn assert_wire_prefix_preserved(&self, previous_turn: usize, next_turn: usize) {
        let prev = self.request_items(previous_turn);
        let next = self.request_items(next_turn);
        assert!(
            next.len() >= prev.len(),
            "turn {next_turn} shrank below turn {previous_turn} ({} < {})",
            next.len(),
            prev.len()
        );
        assert_eq!(
            &next[..prev.len()],
            prev,
            "wire request prefix diverged between turn {previous_turn} and turn {next_turn}"
        );
    }
}

pub type TurnHook = Arc<dyn Fn(usize, &RecordedRequest) + Send + Sync>;

struct ServerState {
    script: ReplayScript,
    turn_index: usize,
    requests: Vec<RecordedRequest>,
    extra_requests: usize,
}

impl ServerState {
    fn new(script: ReplayScript) -> Self {
        Self {
            script,
            turn_index: 0,
            requests: Vec::new(),
            extra_requests: 0,
        }
    }

    fn take_transcript(&mut self) -> ReplayTranscript {
        ReplayTranscript {
            protocol: self.script.protocol,
            expected_turns: self.script.turns.len(),
            extra_requests: std::mem::take(&mut self.extra_requests),
            requests: std::mem::take(&mut self.requests),
        }
    }
}

pub struct ReplayServer {
    pub endpoint: String,
    state: Arc<Mutex<ServerState>>,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

impl ReplayServer {
    pub async fn start(script: ReplayScript) -> Self {
        Self::start_with_hook(script, None).await
    }

    pub async fn start_with_hook(script: ReplayScript, on_request: Option<TurnHook>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind local replay mock server");
        let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(ServerState::new(script)));
        let task_state = Arc::clone(&state);
        let (stop, mut stopped) = oneshot::channel::<()>();

        let task = tokio::spawn(async move {
            loop {
                let accepted = tokio::select! {
                    biased;
                    _ = &mut stopped => break,
                    res = listener.accept() => res,
                };
                let Ok((stream, _)) = accepted else {
                    break;
                };
                let mut reader = BufReader::new(stream);
                let Some((path, body)) = read_http_json(&mut reader).await else {
                    continue;
                };
                let streaming = body["stream"] == true;
                let recorded = RecordedRequest { path, body };
                let (turn_index, protocol, expected_turns, next_turn, extra) = {
                    let mut guard = task_state.lock().expect("replay server state lock");
                    let idx = guard.turn_index;
                    let protocol = guard.script.protocol;
                    let expected = guard.script.turns.len();
                    let next = guard.script.turns.get(idx).cloned();
                    if next.is_some() {
                        guard.turn_index += 1;
                    } else {
                        guard.extra_requests += 1;
                    }
                    let extra = guard.extra_requests;
                    guard.requests.push(recorded.clone());
                    (idx, protocol, expected, next, extra)
                };
                if let Some(hook) = &on_request {
                    hook(turn_index, &recorded);
                }

                let (status, content_type, payload) = if let Some(turn) = next_turn {
                    encode_turn_response(protocol, turn_index + 1, &turn, streaming)
                } else {
                    let msg = format!(
                        "replay script exhausted after {expected_turns} turn(s) (extra #{extra})"
                    );
                    (
                        400,
                        "application/json",
                        json!({"error":{"message":msg,"type":"replay_exhausted"}}).to_string(),
                    )
                };

                let response = format!(
                    "HTTP/1.1 {status} Replay\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = reader.get_mut().write_all(response.as_bytes()).await;
                let _ = reader.get_mut().shutdown().await;
            }
        });

        Self {
            endpoint,
            state,
            stop: Some(stop),
            task,
        }
    }

    /// Replace the active script on the same listening endpoint (preserving `modelIdentity`
    /// across `adapt_project` -> `resume_adaptation` -> `adapt_with_issue` runs) and return
    /// the completed transcript from the previous script.
    pub fn swap_script(&mut self, next: ReplayScript) -> ReplayTranscript {
        let mut guard = self.state.lock().expect("replay server state lock");
        let transcript = guard.take_transcript();
        *guard = ServerState::new(next);
        transcript
    }

    pub async fn finish(mut self) -> ReplayTranscript {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        self.task.await.expect("replay server task");
        let mut guard = self.state.lock().expect("replay server state lock");
        guard.take_transcript()
    }
}

async fn read_http_json(reader: &mut BufReader<tokio::net::TcpStream>) -> Option<(String, Value)> {
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).await.ok()? == 0 {
        return None;
    }
    let path = request_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("/")
        .to_owned();
    let mut content_length = 0usize;
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).await.ok()? == 0 {
            return None;
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            content_length = value.trim().parse().ok()?;
        }
    }
    let mut bytes = vec![0u8; content_length];
    reader.read_exact(&mut bytes).await.ok()?;
    let body: Value = serde_json::from_slice(&bytes).ok()?;
    Some((path, body))
}

fn encode_turn_response(
    protocol: ReplayProtocol,
    turn_number: usize,
    turn: &ReplayTurn,
    streaming: bool,
) -> (u16, &'static str, String) {
    if turn.http_status != 200 {
        let body = turn
            .error_body
            .clone()
            .unwrap_or_else(|| json!({"error":{"message":"simulated replay HTTP error"}}));
        return (turn.http_status, "application/json", body.to_string());
    }
    match protocol {
        ReplayProtocol::ChatCompletions => {
            let finish_reason = if turn.calls.is_empty() {
                "stop"
            } else {
                "tool_calls"
            };
            let tool_calls: Vec<Value> = turn
                .calls
                .iter()
                .enumerate()
                .map(|(index, call)| {
                    json!({
                        "index": index,
                        "id": call.id,
                        "type": "function",
                        "function": {
                            "name": call.name,
                            "arguments": call.serialized_arguments(),
                        }
                    })
                })
                .collect();
            let mut msg = json!({"role": "assistant"});
            if let Some(text) = &turn.text {
                msg["content"] = json!(text);
            }
            if !tool_calls.is_empty() {
                msg["tool_calls"] = json!(tool_calls);
            }
            let usage = json!({
                "prompt_tokens": turn.usage.input_tokens,
                "completion_tokens": turn.usage.output_tokens,
                "prompt_tokens_details": {"cached_tokens": turn.usage.cached_tokens},
            });
            if streaming {
                let payload = json!({
                    "id": format!("chat-replay-{turn_number}"),
                    "choices": [{"index": 0, "finish_reason": finish_reason, "delta": msg}],
                    "usage": usage,
                });
                (
                    200,
                    "text/event-stream",
                    format!("data: {payload}\n\ndata: [DONE]\n\n"),
                )
            } else {
                let payload = json!({
                    "id": format!("chat-replay-{turn_number}"),
                    "choices": [{"index": 0, "finish_reason": finish_reason, "message": msg}],
                    "usage": usage,
                });
                (200, "application/json", payload.to_string())
            }
        }
        ReplayProtocol::Responses => {
            let mut output = Vec::new();
            if let Some(reasoning_id) = &turn.reasoning_id {
                output.push(json!({
                    "type": "reasoning",
                    "id": reasoning_id,
                    "summary": [],
                    "encrypted_content": format!("synthetic-reasoning-{turn_number}"),
                }));
            }
            if let Some(text) = &turn.text {
                output.push(json!({
                    "type": "message",
                    "status": "completed",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": text}],
                }));
            }
            for call in &turn.calls {
                output.push(json!({
                    "type": "function_call",
                    "call_id": call.id,
                    "name": call.name,
                    "arguments": call.serialized_arguments(),
                }));
            }
            let response = json!({
                "id": format!("resp-replay-{turn_number}"),
                "status": "completed",
                "output": output,
                "usage": {
                    "input_tokens": turn.usage.input_tokens,
                    "output_tokens": turn.usage.output_tokens,
                    "input_tokens_details": {"cached_tokens": turn.usage.cached_tokens},
                },
            });
            if streaming {
                let event = json!({"type": "response.completed", "response": response});
                (
                    200,
                    "text/event-stream",
                    format!("event: response.completed\ndata: {event}\n\n"),
                )
            } else {
                (200, "application/json", response.to_string())
            }
        }
    }
}

pub async fn open_replay_app(
    data_dir: &Path,
    tools: &ToolPaths,
    endpoint: String,
    protocol: ReplayProtocol,
) -> Application {
    let app = Application::open(data_dir.to_path_buf(), tools)
        .await
        .expect("open Application");
    configure_local_profile(&app, endpoint, protocol).await;
    app
}

pub async fn configure_local_profile(
    app: &Application,
    endpoint: String,
    protocol: ReplayProtocol,
) {
    app.save_api_profile(
        ApiProfile {
            id: "replay".into(),
            name: "Deterministic Replay Fixture".into(),
            endpoint,
            model: "replay-fixture-model".into(),
            protocol: protocol.as_profile_str().into(),
            ..Default::default()
        },
        Some(String::new()),
        false,
    )
    .await
    .expect("save local replay API profile");
}

pub fn read_trace_events(project_dir: &Path) -> Vec<Value> {
    let logs_dir = project_dir.join("logs");
    let Ok(entries) = fs::read_dir(&logs_dir) else {
        return Vec::new();
    };
    let mut files: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("adaptation-") && n.ends_with(".jsonl"))
        })
        .collect();
    files.sort();
    let mut events = Vec::new();
    for file in files {
        let content = fs::read_to_string(&file).expect("read adaptation jsonl");
        for line in content.lines() {
            if !line.trim().is_empty() {
                events.push(serde_json::from_str(line).expect("valid adaptation log line"));
            }
        }
    }
    events
}

pub fn assert_file_unchanged(path: &Path, expected_sha256: &str) {
    assert_eq!(
        hash_file(path).expect("hash original file"),
        expected_sha256,
        "original game resource {} was mutated during replay",
        path.display()
    );
}
