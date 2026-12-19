//! Request-only history previews. Persisted evidence and provider reasoning remain unchanged.
use super::*;

pub(super) struct Replay {
    pub messages: Vec<Value>,
    pub omitted: usize,
    pub process_bytes_saved: usize,
}

pub(super) fn calls(message: &Value) -> Vec<(&str, &str)> {
    fn collect<'a>(value: &'a Value, result: &mut Vec<(&'a str, &'a str)>) {
        if let Some(items) = value.as_array() {
            for item in items {
                collect(item, result);
            }
        } else if value["type"] == "function_call" {
            if let (Some(id), Some(name)) = (value["call_id"].as_str(), value["name"].as_str()) {
                result.push((id, name));
            }
        } else {
            for field in ["tool_calls", "toolCalls"] {
                if let Some(items) = value[field].as_array() {
                    for item in items {
                        let name = item["function"]["name"]
                            .as_str()
                            .or_else(|| item["name"].as_str());
                        if let (Some(id), Some(name)) = (item["id"].as_str(), name) {
                            result.push((id, name));
                        }
                    }
                }
            }
            if let Some(provider) = value.get("providerData") {
                collect(provider, result);
            }
        }
    }
    let mut result = Vec::new();
    collect(message, &mut result);
    result
}

pub(super) fn successful(value: &Value) -> bool {
    if value["success"] != true {
        return false;
    }
    for result in [value, &value["result"]] {
        if result["exitCode"].as_i64().is_some_and(|code| code != 0)
            || result["passed"] == false
            || result["compiled"] == false
            || result.get("error").is_some_and(|error| !error.is_null())
            || matches!(
                result["status"].as_str(),
                Some("failed" | "rejected" | "no-text" | "limit-exceeded")
            )
        {
            return false;
        }
    }
    true
}

fn process_preview<'a>(mut value: Value, original: &'a str, id: &str) -> Cow<'a, str> {
    if !value.is_object() {
        return Cow::Borrowed(original);
    }
    let mut streams = Vec::new();
    for nested in [false, true] {
        let target = if nested {
            &mut value["result"]
        } else {
            &mut value
        };
        if !target.is_object() {
            continue;
        }
        let reported = target["report"].is_object();
        for (name, limit, start) in if reported {
            [("stdout", 512, 256), ("stderr", 2048, 1024)]
        } else {
            [("stdout", 4000, 2000), ("stderr", 3000, 1000)]
        } {
            let Some(text) = target[name].as_str() else {
                continue;
            };
            let count = text.chars().count();
            if count <= limit {
                continue;
            }
            let shortened = format!(
                "{}\n[... {} characters omitted ...]\n{}",
                first_chars(text, start),
                count - limit,
                last_chars(text, limit - start)
            );
            streams.push(json!({
                "path": if nested { format!("result.{name}") } else { name.into() },
                "originalCharacters": count,
                "omittedCharacters": count - limit,
            }));
            target[name] = Value::String(shortened);
        }
    }
    if streams.is_empty() {
        return Cow::Borrowed(original);
    }
    value["processOutputPreview"] = json!({
        "truncated": true,
        "toolCallId": id,
        "originalCharacters": original.chars().count(),
        "streams": streams,
        "readBack": "read_tool_result(toolCallId, offset, length) reads the retained original JSON, including omitted output; query can locate a diagnostic without rerunning the process.",
    });
    Cow::Owned(value.to_string())
}

/// Copy the history only if a preview is needed. Preserve message fields in wire order
/// without copying the original, potentially large, content that the preview replaces.
pub(crate) fn preview_messages<'a>(
    messages: &'a [Value],
    end: usize,
    mut preview: impl FnMut(&'a Value) -> Option<String>,
) -> Cow<'a, [Value]> {
    let mut request = Vec::new();
    let mut start = 0;
    for (index, message) in messages[..end].iter().enumerate() {
        let Some(content) = preview(message) else {
            continue;
        };
        let Some(fields) = message.as_object() else {
            continue;
        };
        if start == 0 {
            request.reserve_exact(messages.len());
        }
        request.extend_from_slice(&messages[start..index]);
        let mut replacement = Value::String(content);
        let mut copy = serde_json::Map::with_capacity(fields.len());
        for (key, value) in fields {
            let field = if key == "content" {
                replacement.take()
            } else {
                value.clone()
            };
            copy.insert(key.clone(), field);
        }
        request.push(Value::Object(copy));
        start = index + 1;
    }
    if start == 0 {
        return Cow::Borrowed(messages);
    }
    request.extend_from_slice(&messages[start..]);
    Cow::Owned(request)
}

const DEFAULT_OMIT_BYTES: usize = 8192;
const READ_INSPECT_OMIT_BYTES: usize = 24 * 1024;

fn omit_limit(tool_name: Option<&str>) -> usize {
    match tool_name {
        Some(
            "read_file"
            | "inspect_pe_code"
            | "inspect_engine_reference"
            | "inspect_adapter_source"
            | "inspect_engine_knowledge"
            | "inspect_builtin_adapter",
        ) => READ_INSPECT_OMIT_BYTES,
        _ => DEFAULT_OMIT_BYTES,
    }
}

pub(super) fn for_request(history: &[Value]) -> Replay {
    let mut call_names = BTreeMap::new();
    let mut seen = BTreeMap::new();
    let mut seen_retrieved = BTreeMap::new();
    let mut omitted = 0;
    let mut process_bytes_saved = 0;
    let messages = preview_messages(history, history.len(), |message| {
        for (id, name) in calls(message) {
            call_names.insert(id, name);
        }
        if message["role"] != "tool" {
            return None;
        }
        let id = message["tool_call_id"]
            .as_str()
            .or_else(|| message["toolCallId"].as_str())?;
        let original = message["content"].as_str()?;
        let tool_name = call_names.get(id).copied();
        if tool_name == Some("read_tool_result") {
            let fingerprint = (original.len() > 2048).then(|| hash_text(original));
            let previous = fingerprint
                .as_ref()
                .and_then(|key| seen_retrieved.get(key))
                .copied();
            if let Some(key) = fingerprint {
                seen_retrieved.entry(key).or_insert(id);
            }
            if let Some(previous) = previous {
                let parsed = serde_json::from_str(original).unwrap_or(Value::Null);
                let success = successful(&parsed);
                let summary = json!({
                    "success": success,
                    "previousResultOmitted": true,
                    "toolCallId": id,
                    "originalCharacters": original.chars().count(),
                    "identicalTo": previous,
                    "preview": first_chars(original, 1536),
                    "tail": last_chars(original, 512),
                    "readBack": "Exact repeat of the earlier identicalTo result; use that result or read_tool_result to retrieve the retained original without rerunning the operation.",
                });
                omitted += 1;
                return Some(summary.to_string());
            }
            return None;
        }
        let parsed = serde_json::from_str(original).unwrap_or(Value::Null);
        let success = successful(&parsed);
        let reported = parsed["report"].is_object() || parsed["result"]["report"].is_object();
        let preview = process_preview(parsed, original, id);
        process_bytes_saved += original.len().saturating_sub(preview.len());
        let fingerprint = (original.len() > 2048).then(|| hash_text(original));
        let previous = fingerprint.as_ref().and_then(|key| seen.get(key));
        let limit = omit_limit(tool_name);
        let preview = if (success && preview.len() > limit && !reported) || previous.is_some() {
            let read_back = if previous.is_some() {
                "Exact repeat of the earlier identicalTo result; use that result or read_tool_result to retrieve the retained original without rerunning the operation."
            } else {
                "read_tool_result(toolCallId, offset, length, query) reads the retained original result. Omitted is not missing or failed."
            };
            let summary = json!({
                "success": success,
                "previousResultOmitted": true,
                "toolCallId": id,
                "originalCharacters": original.chars().count(),
                "identicalTo": previous,
                "preview": first_chars(&preview, 1536),
                "tail": last_chars(&preview, 512),
                "readBack": read_back,
            });
            Cow::Owned(summary.to_string())
        } else {
            preview
        };
        if let Some(key) = fingerprint {
            seen.entry(key).or_insert(id);
        }
        match preview {
            Cow::Borrowed(_) => None,
            Cow::Owned(content) => {
                omitted += 1;
                Some(content)
            }
        }
    });
    Replay {
        messages: messages.into_owned(),
        omitted,
        process_bytes_saved,
    }
}

/// A stored assistant turn can contain one Chat message or several Responses items.
pub(super) fn append_to_request(request: &mut Vec<Value>, messages: Vec<Value>) {
    for mut message in messages {
        match message.get_mut("providerData") {
            None | Some(Value::Null) => request.push(message),
            Some(Value::Array(items)) => request.append(items),
            Some(provider) => request.push(provider.take()),
        }
    }
}

// Old Rust sessions stored Responses items separately. Treat contiguous reasoning/calls
// and their results as one exchange, just like the C# providerData envelope.
fn exchanges(history: &[Value]) -> Vec<std::ops::Range<usize>> {
    let mut groups = Vec::new();
    let mut start = None;
    let mut has_result = false;
    for (i, message) in history.iter().enumerate() {
        let user = message["role"] == "user" || message["role"] == "system";
        let tool = message["role"] == "tool" || message["type"] == "function_call_output";
        let assistant =
            message["role"] == "assistant" || (!user && !tool && message.get("type").is_some());
        if user || (assistant && has_result) {
            if let Some(begin) = start.take() {
                groups.push(begin..i);
            }
            has_result = false;
        }
        if assistant && start.is_none() {
            start = Some(i);
        }
        has_result |= tool;
    }
    if let Some(begin) = start {
        groups.push(begin..history.len());
    }
    groups
}

pub(super) fn recent(history: &[Value]) -> Vec<Value> {
    exchanges(history)
        .last()
        .map_or_else(Vec::new, |group| history[group.clone()].to_vec())
}

pub(super) fn failures(history: &[Value], start: usize, base: usize) -> Vec<Value> {
    let calls: BTreeMap<_, _> = history
        .iter()
        .enumerate()
        .flat_map(|(index, message)| {
            calls(message)
                .into_iter()
                .map(move |(id, name)| (id, (name, base + index)))
        })
        .collect();
    history
        .iter()
        .enumerate()
        .skip(start)
        .rev()
        .filter_map(|(index, message)| {
            let id = message["tool_call_id"]
                .as_str()
                .or_else(|| message["call_id"].as_str())?;
            let content = message["content"]
                .as_str()
                .or_else(|| message["output"].as_str())?;
            let mut result: Value = serde_json::from_str(content).ok()?;
            result
                .as_object_mut()?
                .entry("success")
                .or_insert(Value::Bool(true));
            if successful(&result) {
                return None;
            }
            if result["error"]
                .as_str()
                .is_some_and(|error| error.starts_with("本批未执行："))
            {
                return None;
            }
            let (tool, call_index) = calls.get(id)?;
            // Keep observed diagnostics and readback locations, without interpreting a
            // failed command as proof that the entire implementation route is invalid.
            let diagnostics = failure_diagnostics(&result);
            let preview = process_preview(result, content, id);
            Some(json!({
                "toolCallId": id,
                "tool": tool,
                "callMessageIndex": call_index,
                "messageIndex": base + index,
                "diagnostics": diagnostics,
                "preview": first_chars(&preview, 1024),
                "tail": last_chars(&preview, 512),
            }))
        })
        .take(8)
        .collect()
}

/// Limits formatted JSON by Unicode characters without serializing the omitted suffix.
struct Preview {
    text: String,
    remaining: usize,
}

impl Preview {
    fn new(limit: usize) -> Self {
        Self {
            text: String::new(),
            remaining: limit,
        }
    }
}

impl std::fmt::Write for Preview {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        let kept = first_chars(text, self.remaining);
        self.text.push_str(kept);
        self.remaining -= kept.chars().count();
        if self.remaining == 0 {
            // Stop the formatter even if the limit lands exactly on a field boundary.
            return Err(std::fmt::Error);
        }
        Ok(())
    }
}

fn failure_diagnostics(result: &Value) -> String {
    use std::fmt::Write;

    const FIELDS: &[&str] = &[
        "error",
        "diagnostics",
        "issues",
        "stage",
        "phase",
        "exitCode",
        "executionSucceeded",
        "reportError",
        "reportContract",
        "timedOut",
        "nextAction",
    ];
    let mut output = Preview::new(2048);
    for source in [result, &result["result"]] {
        for &name in FIELDS {
            let Some(field) = source.get(name) else {
                continue;
            };
            let separator = if output.text.is_empty() { "" } else { "\n" };
            if write!(output, "{separator}{name}: {field}").is_err() {
                return output.text;
            }
        }
    }
    output.text
}

pub(super) fn archive_index(history: &[Value], start: usize, base: usize) -> Value {
    use std::fmt::Write;

    let entries = history
        .iter()
        .enumerate()
        .skip(start)
        .filter(|(_, message)| message["role"] != "user")
        .rev()
        .take(16)
        .map(|(index, message)| {
            let mut preview = Preview::new(512);
            let _ = write!(preview, "{}", visible_json(message));
            json!({
                "messageIndex": base + index,
                "role": message["role"],
                "toolCallId": message.get("tool_call_id").or_else(|| message.get("call_id")),
                "preview": preview.text,
            })
        })
        .collect();
    Value::Array(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_keeps_raw_turns_and_expands_provider_messages_in_order() {
        let system = json!({"role":"system","content":"规则"});
        let raw = json!({"role":"user","content":"继续","providerData":null});
        let chat = json!({"role":"assistant","content":"进度"});
        let reasoning = json!({"type":"reasoning","encrypted_content":"opaque"});
        let call = json!({"type":"function_call","call_id":"id","name":"read_file"});
        let result = json!({"role":"tool","tool_call_id":"id","content":"{}"});
        let mut request = vec![system.clone()];
        append_to_request(
            &mut request,
            vec![
                raw.clone(),
                json!({"role":"assistant","providerData":chat}),
                json!({"role":"assistant","providerData":[]}),
                json!({"role":"assistant","providerData":[reasoning,call]}),
                result.clone(),
            ],
        );
        assert_eq!(request, [system, raw, chat, reasoning, call, result]);
    }

    #[test]
    fn replay_preserves_non_object_tool_results() {
        for content in ["false", "42", r#""text""#, r#"["line"]"#, "null", "raw text"] {
            let messages = [json!({"role":"tool","tool_call_id":"t","content":content})];
            let replay = for_request(&messages);
            assert_eq!(replay.messages, messages);
            assert_eq!(replay.omitted, 0);
        }
    }

    #[test]
    fn replay_truncates_by_characters_and_keeps_the_first_matching_tool_id() {
        let output = json!({
            "success": true,
            "value": "前😀後".repeat(2000),
        })
        .to_string();
        let messages = ["first", "again", "last"]
            .map(|id| json!({"role":"tool", "tool_call_id":id, "content":output}));
        let replay = for_request(&messages);
        assert_eq!(replay.omitted, 3);
        assert_eq!(replay.process_bytes_saved, 0);
        for (index, message) in replay.messages.iter().enumerate() {
            let summary: Value =
                serde_json::from_str(message["content"].as_str().unwrap()).unwrap();
            assert_eq!(
                summary["identicalTo"],
                if index == 0 {
                    Value::Null
                } else {
                    json!("first")
                }
            );
            assert_eq!(summary["originalCharacters"], output.chars().count());
            assert_eq!(
                summary["preview"],
                output.chars().take(1536).collect::<String>()
            );
            assert_eq!(
                summary["tail"],
                output
                    .chars()
                    .skip(output.chars().count() - 512)
                    .collect::<String>()
            );
            assert_eq!(messages[index]["content"], output);
        }
    }

    #[test]
    fn failure_diagnostics_include_nested_fields_in_order_with_a_shared_character_limit() {
        let error = "失敗😀".repeat(1000);
        let content = json!({
            "success": false,
            "stage": "verify",
            "result": {"error":error, "nextAction":"retry", "stderr":"出力".repeat(3000)},
        })
        .to_string();
        let history = [
            json!({"type":"function_call","call_id":"one","name":"run"}),
            json!({"role":"tool","tool_call_id":"one","content":content}),
        ];
        let entries = failures(&history, 1, 40);
        let expected = format!("stage: \"verify\"\nerror: \"{error}\"\nnextAction: \"retry\"");
        assert_eq!(
            entries[0]["diagnostics"],
            expected.chars().take(2048).collect::<String>()
        );
        assert_eq!(entries[0]["callMessageIndex"], 40);
        assert_eq!(entries[0]["messageIndex"], 41);
        assert!(
            entries[0]["tail"]
                .as_str()
                .unwrap()
                .contains("result.stderr")
        );
    }

    #[test]
    fn archive_preserves_visible_json_prefix_and_reverse_order() {
        let history = [
            json!({"role":"user", "content":"private instruction"}),
            json!({"role":"tool", "tool_call_id":"one", "content":"done"}),
            json!({"type":"function_call", "call_id":"two", "details":[
                {"encrypted_content":"private", "text":"界😀\"\n".repeat(200)}
            ]}),
        ];
        let index = archive_index(&history, 0, 40);
        let expected = visible_json(&history[2]).to_string();
        assert_eq!(index.as_array().unwrap().len(), 2);
        assert_eq!(index[0]["messageIndex"], 42);
        assert_eq!(index[0]["toolCallId"], "two");
        assert_eq!(
            index[0]["preview"],
            expected.chars().take(512).collect::<String>()
        );
        assert_eq!(index[1]["preview"], history[1].to_string());
        assert!(!index.to_string().contains("private"));
    }

    #[test]
    fn previews_preserve_failure_metadata_readback_and_originals() {
        let failure=json!({"success":false,"phase":"build","timedOut":true,"stdout":"a".repeat(20000),"stderr":"b".repeat(5000)}).to_string();
        let original = vec![
            json!({"type":"function_call","call_id":"r","name":"read_tool_result","arguments":"{}"}),
            json!({"role":"tool","tool_call_id":"p","content":failure}),
            json!({"role":"tool","tool_call_id":"r","content":json!({"success":true,"content":"c".repeat(20000)}).to_string()}),
        ];
        let copy = original.clone();
        let replay = for_request(&original);
        assert!(replay.process_bytes_saved > 15000);
        let preview: Value =
            serde_json::from_str(replay.messages[1]["content"].as_str().unwrap()).unwrap();
        assert_eq!(preview["phase"], "build");
        assert_eq!(preview["timedOut"], true);
        assert_eq!(replay.messages[2], original[2]);
        assert_eq!(original, copy);
        let mut extended = original.clone();
        extended.extend([
            json!({"role":"assistant","tool_calls":[{"id":"next","function":{"name":"read_tool_result","arguments":"{}"}}]}),
            json!({"role":"tool","tool_call_id":"next","content":failure}),
            json!({"role":"tool","tool_call_id":"repeat","content":failure}),
        ]);
        let next = for_request(&extended);
        assert_eq!(next.messages[..replay.messages.len()], replay.messages);
        assert_eq!(next.messages[4], extended[4]);
        assert!(
            next.messages[5]["content"]
                .as_str()
                .unwrap()
                .contains("identicalTo")
        );
    }

    #[test]
    fn report_previews_keep_the_structured_findings_and_original_streams_retrievable() {
        let result = json!({"success":true,"stdout":"x".repeat(20000),"stderr":"y".repeat(8000),
            "report":{"status":"completed","tested":24,"matched":2,"summary":"说明".repeat(600),"failures":vec!["失败".repeat(160);4]}});
        let messages =
            [json!({"role":"tool","tool_call_id":"experiment","content":result.to_string()})];
        let preview = for_request(&messages);
        let value: Value =
            serde_json::from_str(preview.messages[0]["content"].as_str().unwrap()).unwrap();
        assert_eq!(value["report"], result["report"]);
        assert!(value["stdout"].as_str().unwrap().len() < 1024);
        assert!(
            value["processOutputPreview"]["readBack"]
                .as_str()
                .unwrap()
                .contains("read_tool_result")
        );
        assert_eq!(messages[0]["content"], result.to_string());
    }
    #[test]
    fn recent_exchanges_do_not_split_responses_batches_or_reasoning() {
        let history = vec![
            json!({"role":"user","content":"task"}),
            json!({"type":"reasoning","encrypted_content":"unchanged"}),
            json!({"type":"function_call","call_id":"a","name":"read_file"}),
            json!({"type":"function_call","call_id":"b","name":"read_file"}),
            json!({"role":"tool","tool_call_id":"a","content":"a"}),
            json!({"role":"tool","tool_call_id":"b","content":"b"}),
            json!({"role":"assistant","tool_calls":[{"id":"c","function":{"name":"checkpoint"}}]}),
            json!({"role":"tool","tool_call_id":"c","content":"ok"}),
        ];
        assert_eq!(recent(&history[..6]), history[1..6]);
        assert_eq!(recent(&history), history[6..]);
    }

    #[test]
    fn oversized_latest_exchange_keeps_every_call_result_and_provider_reasoning() {
        let batch = vec![
            json!({"role":"assistant","providerData":[{"type":"reasoning","encrypted_content":"retained"},{"type":"function_call","call_id":"a","name":"replace_text","arguments":"large active source change"},{"type":"function_call","call_id":"b","name":"run_engine_python","arguments":"{}"}]}),
            json!({"role":"tool","tool_call_id":"a","content":json!({"success":false,"error":"source mismatch","diagnostics":"x".repeat(70000)}).to_string()}),
            json!({"role":"tool","tool_call_id":"b","content":json!({"success":false,"error":"preceding edit failed"}).to_string()}),
        ];
        let mut history = vec![
            json!({"role":"assistant","tool_calls":[{"id":"old","function":{"name":"read_file"}}]}),
            json!({"role":"tool","tool_call_id":"old","content":"old"}),
        ];
        history.extend(batch.clone());
        assert_eq!(recent(&history), batch);
        let failures = failures(&history, 0, 10);
        assert_eq!(failures[0]["toolCallId"], "b");
        assert_eq!(failures[0]["callMessageIndex"], 12);
        assert_eq!(failures[0]["messageIndex"], 14);
        assert!(
            failures[1]["preview"]
                .as_str()
                .unwrap()
                .contains("source mismatch")
        );
    }

    #[test]
    fn explicit_read_and_disassembly_tools_stay_inline_up_to_24kib_and_dedup_readback() {
        let medium = json!({"success": true, "content": "x".repeat(16_000)}).to_string();
        let huge = json!({"success": true, "content": "y".repeat(26_000)}).to_string();
        let other = json!({"success": true, "content": "z".repeat(10_000)}).to_string();
        let page = json!({"success": true, "content": "p".repeat(12_000)}).to_string();
        let history = vec![
            json!({"role":"assistant","tool_calls":[
                {"id":"rf-med","function":{"name":"read_file","arguments":"{}"}},
                {"id":"pe-med","function":{"name":"inspect_pe_code","arguments":"{}"}},
                {"id":"rf-huge","function":{"name":"read_file","arguments":"{}"}},
                {"id":"list-big","function":{"name":"list_adapters","arguments":"{}"}},
            ]}),
            json!({"role":"tool","tool_call_id":"rf-med","content":medium}),
            json!({"role":"tool","tool_call_id":"pe-med","content":json!({"success":true,"ranges":"a".repeat(18_000)}).to_string()}),
            json!({"role":"tool","tool_call_id":"rf-huge","content":huge}),
            json!({"role":"tool","tool_call_id":"list-big","content":other}),
            json!({"role":"assistant","tool_calls":[
                {"id":"rtr-1","function":{"name":"read_tool_result","arguments":"{}"}},
                {"id":"rtr-2","function":{"name":"read_tool_result","arguments":"{}"}},
            ]}),
            json!({"role":"tool","tool_call_id":"rtr-1","content":page}),
            json!({"role":"tool","tool_call_id":"rtr-2","content":page}),
        ];

        let replay = for_request(&history);
        // rf-med (16KB) and pe-med (18KB) stay inline; rf-huge (26KB), list-big (10KB), and duplicate rtr-2 are omitted.
        assert_eq!(replay.messages[1], history[1]);
        assert_eq!(replay.messages[2], history[2]);
        assert!(replay.messages[3]["content"].as_str().unwrap().contains("previousResultOmitted"));
        assert!(replay.messages[4]["content"].as_str().unwrap().contains("previousResultOmitted"));
        assert_eq!(replay.messages[6], history[6]);
        let dup: Value = serde_json::from_str(replay.messages[7]["content"].as_str().unwrap()).unwrap();
        assert_eq!(dup["previousResultOmitted"], true);
        assert_eq!(dup["identicalTo"], "rtr-1");
        assert_eq!(replay.omitted, 3);
    }

    #[test]
    fn failures_skip_tool_batch_order_rejections_and_keep_real_errors() {
        let history = vec![
            json!({"role":"assistant","tool_calls":[
                {"id":"real","function":{"name":"run_engine_python","arguments":"{}"}},
                {"id":"batch","function":{"name":"read_file","arguments":"{}"}},
            ]}),
            json!({"role":"tool","tool_call_id":"real","content":json!({"success":false,"error":"Adler-32 mismatch"}).to_string()}),
            json!({"role":"tool","tool_call_id":"batch","content":json!({"success":false,"error":"本批未执行：工具顺序不符合批次规则。"}).to_string()}),
        ];
        let entries = failures(&history, 0, 0);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["toolCallId"], "real");
    }
}
