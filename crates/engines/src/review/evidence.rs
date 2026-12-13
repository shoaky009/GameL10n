use std::{borrow::Cow, path::Path};

use serde_json::{Value, json};

use crate::{
    EngineError,
    adaptation::{
        Session, preview_messages, read_tool_result, readback_page, text, workspace_file,
    },
    discovery::InventoryFile,
};

use super::{ADAPTATION_SESSION_PATH, ADAPTATION_WORKSPACE_DIR};

const INLINE_HISTORY_BYTES: usize = 2048;
const EXCERPT_BYTES: usize = 512;

fn excerpt(text: &str) -> &str {
    &text[..text.floor_char_boundary(text.len().min(EXCERPT_BYTES))]
}

pub(super) fn overview(state: &Session, files: &[InventoryFile]) -> Value {
    let verification = state.verification.as_ref().map(|result| {
        json!({
            "passed":result.passed,
            "originalRoundtripPassed":result.original_roundtrip_passed,
            "units":result.units,
            "runtimeTested":result.runtime_tested,
            "diagnostics":result.diagnostics.iter().take(6).map(|text| excerpt(text)).collect::<Vec<_>>(),
        })
    });
    let package = state.verified_package.as_ref().map(|package| {
        json!({"id":package["id"],"version":package["version"],"recognition":package["manifest"]["recognition"]})
    });
    let release_files = state
        .release_files
        .iter()
        .map(|file| {
            let path = format!("{ADAPTATION_WORKSPACE_DIR}/{}", workspace_file(&file.path));
            json!({"evidencePath":path,"role":file.role,"purpose":excerpt(&file.purpose)})
        })
        .collect::<Vec<_>>();
    let result_references = state
        .decision
        .evidence_refs
        .iter()
        .rev()
        .filter(|reference| {
            matches!(
                reference.tool.as_str(),
                "test_adapter"
                    | "inspect_engine_reference"
                    | "compose_adapter_template"
                    | "copy_adapter_components"
            )
        })
        .take(8)
        .map(|reference| json!({"tool":reference.tool,"toolCallId":reference.tool_call_id}))
        .collect::<Vec<_>>();
    json!({
        "objective":state.objective,"summary":state.summary,"checkpoint":state.checkpoint,
        "verification":verification,"coverage":state.text_coverage,"family":state.family,
        "implementation":{
            "package":package,"releaseFiles":release_files,"engineReference":state.extra.get("engineReference"),
        },
        "resultReferences":result_references,"evidenceFiles":files,
    })
}

pub(super) fn request_messages(messages: &[Value], latest_exchange: usize) -> Cow<'_, [Value]> {
    preview_messages(messages, latest_exchange, |message| {
        if message["role"] != "tool" {
            return None;
        }
        let content = message["content"]
            .as_str()
            .filter(|text| text.len() > INLINE_HISTORY_BYTES)?;
        let result: Value = serde_json::from_str(content).unwrap_or(Value::Null);
        let mut preview = json!({
            "truncated":true,"toolCallId":message["tool_call_id"],
            "preview":excerpt(result["content"].as_str().unwrap_or(content)),
        });
        for key in ["evidencePath", "offset", "nextOffset", "more"] {
            if let Some(value) = result.get(key) {
                preview[key] = value.clone();
            }
        }
        Some(preview.to_string())
    })
}

pub(super) fn tool_result(
    workspace: &Path,
    state: &Session,
    messages: &[Value],
    args: &Value,
) -> Result<Value, EngineError> {
    let id = text(args, "toolCallId")?;
    match args["source"].as_str().unwrap_or("auto") {
        "auto" => {
            if let Some(page) = read_review_result(messages, id, args)? {
                return Ok(page);
            }
        }
        "review" => {
            return read_review_result(messages, id, args)?
                .ok_or_else(|| EngineError::Rejected("找不到本次总结的工具结果".into()));
        }
        "adaptation" => {}
        _ => return Err(EngineError::Protocol("无效的工具结果来源".into())),
    }
    let mut page = read_tool_result(workspace, state, args)?;
    page["evidencePath"] = json!(ADAPTATION_SESSION_PATH);
    Ok(page)
}

fn read_review_result(
    messages: &[Value],
    id: &str,
    args: &Value,
) -> Result<Option<Value>, EngineError> {
    let Some(content) = messages.iter().rev().find_map(|message| {
        (message["role"] == "tool" && message["tool_call_id"] == id)
            .then(|| message["content"].as_str())
            .flatten()
    }) else {
        return Ok(None);
    };
    let original: Value = serde_json::from_str(content)?;
    let mut page = readback_page(content, args, 0, true)?;
    page["toolCallId"] = json!(id);
    if let Some(path) = original.get("evidencePath") {
        page["evidencePath"] = path.clone();
    }
    Ok(Some(page))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_previews_preserve_message_order_metadata_and_latest_exchange() {
        let original = "文".repeat(INLINE_HISTORY_BYTES);
        let content =
            json!({"content":original,"evidencePath":"work/test","more":true}).to_string();
        let messages = vec![
            json!({"role":"system","content":"review"}),
            json!({"content":content,"role":"tool","tool_call_id":"a","meta":{"extra":true}}),
            json!({"role":"tool","content":content,"tool_call_id":"b"}),
            json!({"role":"assistant","content":"latest"}),
            json!({"role":"tool","tool_call_id":"c","content":content}),
        ];
        assert!(matches!(request_messages(&messages, 1), Cow::Borrowed(_)));
        let request = request_messages(&messages, 3);
        let mut expected = messages.clone();
        for (index, id) in [(1, "a"), (2, "b")] {
            let preview = json!({
                "truncated":true,"toolCallId":id,"preview":excerpt(&original),
                "evidencePath":"work/test","more":true,
            });
            expected[index]["content"] = Value::String(preview.to_string());
            assert_eq!(messages[index]["content"], content);
        }
        assert_eq!(
            serde_json::to_vec(&request).unwrap(),
            serde_json::to_vec(&expected).unwrap()
        );
    }
}
