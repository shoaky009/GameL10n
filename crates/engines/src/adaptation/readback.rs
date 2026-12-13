//! Searches and pages saved tool output, session messages and retrieved reference material.

use super::{
    Session, boolean, file_error, first_chars, message_content, number, optional_text,
    session_store, stored_call_id, text, visible_json,
};
use crate::{CancellationToken, EngineError, EngineService, discovery::resolve_relative};
use gamel10n_translation::files::{hash_text, read_json};
use serde_json::{Value, json};
use std::{borrow::Cow, fs, path::Path};

pub(super) fn safe_call_id(id: &str) -> String {
    hash_text(id)[..32].into()
}

pub(crate) fn read_tool_result(
    workspace: &Path,
    state: &Session,
    args: &Value,
) -> Result<Value, EngineError> {
    let id = text(args, "toolCallId")?;
    let stored = resolve_relative(
        &workspace.join("results"),
        &format!("{}.json", safe_call_id(id)),
    )?;
    if stored.is_file() {
        let value: Value = read_json(&stored).map_err(file_error)?;
        let mut page = readback_page(&value.to_string(), args, 0, true)?;
        page["toolCallId"] = json!(id);
        return Ok(page);
    }
    let content = state
        .messages
        .iter()
        .rev()
        .filter(|message| stored_call_id(message) == Some(id))
        .find_map(message_content);
    let mut archived = None;
    if content.is_none() {
        session_store::visit(state, |_, message| {
            if stored_call_id(message) == Some(id) {
                archived = message_content(message).map(str::to_owned);
            }
            Ok(true)
        })?;
    }
    let content = content.or(archived.as_deref()).ok_or_else(|| {
        EngineError::Rejected(
            "找不到所选工具结果；请从 read_session_history 核对原调用 ID。".into(),
        )
    })?;
    let mut page = readback_page(content, args, 0, true)?;
    page["toolCallId"] = json!(id);
    Ok(page)
}

pub(super) fn read_session_history(state: &Session, args: &Value) -> Result<Value, EngineError> {
    match optional_text(args, "source", "messages")? {
        "userInstruction" => return readback_page(&state.user_instruction, args, 0, true),
        "blockerReply" => {
            let reply = state
                .extra
                .get("blockerReplyText")
                .and_then(Value::as_str)
                .ok_or_else(|| EngineError::Protocol("当前回答没有额外的长文本。".into()))?;
            return readback_page(reply, args, 0, true);
        }
        "messages" => {}
        _ => return Err(EngineError::Protocol("不支持的会话内容来源。".into())),
    }
    let total = session_store::base(state) + state.messages.len();
    let start = number(args, "messageIndex", 0, 0, total as u64)? as usize;
    let query = optional_text(args, "query", "")?;
    if query.encode_utf16().count() > 256 {
        return Err(EngineError::Protocol("查询内容过长。".into()));
    }
    let mut result = None;
    session_store::visit(state, |index, message| {
        if index < start {
            return Ok(true);
        }
        let content = readable_message(message);
        let Some(found) = find_ordinal_ignore_case(&content, query, 0) else {
            return Ok(true);
        };
        let mut page = readback_page(&content, args, found.saturating_sub(160), false)?;
        page["found"] = json!(true);
        page["messageIndex"] = json!(index);
        page["nextMessageIndex"] = json!(index + 1);
        page["role"] = message.get("role").cloned().unwrap_or_else(|| {
            json!(if message["type"] == "function_call_output" {
                "tool"
            } else {
                "assistant"
            })
        });
        page["toolCallId"] = message
            .get("toolCallId")
            .or_else(|| message.get("tool_call_id"))
            .or_else(|| message.get("call_id"))
            .cloned()
            .unwrap_or(Value::Null);
        result = Some(page);
        Ok(false)
    })?;
    if let Some(page) = result {
        return Ok(page);
    }
    Ok(json!({"found":false,"nextMessageIndex":total,"totalMessages":total}))
}

pub(super) fn readable_message(message: &Value) -> Cow<'_, str> {
    use std::fmt::Write as _;

    fn append(output: &mut String, value: &Value) {
        match value {
            Value::Object(object) => {
                for (key, value) in object {
                    if key != "encrypted_content" {
                        output.push('\n');
                        output.push_str(key);
                        output.push(':');
                        append(output, value);
                    }
                }
            }
            Value::Array(values) => {
                for value in values {
                    append(output, value);
                }
            }
            Value::String(value) => {
                output.push('\n');
                output.push_str(value);
            }
            _ => {
                let _ = write!(output, "{value}");
            }
        }
    }
    let mut output = Cow::Borrowed(message_content(message).unwrap_or_default());
    if let Some(parts) = message.get("content").and_then(Value::as_array) {
        for part in parts {
            if let Some(text) = part.get("text").and_then(Value::as_str) {
                output.to_mut().push_str(text);
            }
        }
    }
    if let Some(calls) = message
        .get("toolCalls")
        .or_else(|| message.get("tool_calls"))
        .filter(|calls| calls.as_array().is_some_and(|calls| !calls.is_empty()))
    {
        let _ = write!(output.to_mut(), "\n{}", visible_json(calls));
    }
    if let Some(data) = message.get("providerData") {
        append(output.to_mut(), data);
    }
    if message
        .get("type")
        .is_some_and(|kind| kind != "message" && kind != "function_call_output")
    {
        append(output.to_mut(), message);
    }
    output
}

impl EngineService {
    pub(super) async fn fetch_url(
        &self,
        args: &Value,
        cancellation: &CancellationToken,
    ) -> Result<Value, EngineError> {
        let url = text(args, "url")?;
        let parsed = reqwest::Url::parse(url).map_err(file_error)?;
        let mode = optional_text(args, "mode", "text")?;
        if !matches!(mode, "text" | "github_tree") {
            return Err(EngineError::Protocol(
                "mode 必须为 text 或 github_tree。".into(),
            ));
        }
        let repository = crate::research::github_git_repository(&parsed, "trees");
        if mode == "github_tree" && repository.is_none() {
            return Err(EngineError::Protocol(
                "github_tree 仅支持 https://api.github.com/repos/{owner}/{repo}/git/trees/{ref}。"
                    .into(),
            ));
        }
        let query = optional_text(args, "query", "")?;
        let query_length = query.encode_utf16().count();
        if query_length > 256 {
            return Err(EngineError::Protocol("检索条件不能超过 256 字符。".into()));
        }
        let document = self
            .fetch_reference(url, boolean(args, "refresh", false)?, cancellation)
            .await?;
        if mode == "github_tree" {
            return github_tree_page(&document, &parsed, args, query);
        }
        let content = if document.media_type.as_deref() == Some("text/html") {
            let directory = tempfile::tempdir()?;
            let source = directory.path().join("source.html");
            let output = directory.path().join("decoded.txt");
            fs::write(&source, &document.content)?;
            self.helper(&json!({"operation":"decode_reference_html","source":source,"output":output,"timeoutSeconds":1}), cancellation).await?;
            fs::read_to_string(output)?
        } else {
            String::from_utf8_lossy(&document.content).into_owned()
        };
        let upstream_truncated = if repository.is_some() {
            serde_json::from_str::<Value>(&content)?
                .get("truncated")
                .is_some_and(|flag| flag == true)
        } else {
            false
        };
        let units: Vec<_> = content.encode_utf16().collect();
        let offset = number(args, "offset", 0, 0, units.len() as u64)? as usize;
        let length = number(args, "length", 12000, 1, 24000)? as usize;
        if length < query_length {
            return Err(EngineError::Protocol("片段长度不能小于检索词长度。".into()));
        }
        let mut result = json!({"url":document.url,"contentSha256":hash_text(&content),"retrievedAt":document.retrieved_at,"upstreamTruncated":upstream_truncated,"reused":document.reused,"stale":document.stale,"totalCharacters":units.len()});
        if query.is_empty() {
            let next = units.len().min(offset + length);
            result["offset"] = json!(offset);
            result["nextOffset"] = json!(next);
            result["more"] = json!(next < units.len());
            result["content"] = json!(String::from_utf16_lossy(&units[offset..next]));
        } else {
            let mut matches = Vec::new();
            let mut position = offset;
            let mut remaining = length;
            while matches.len() < 8 && remaining >= query_length {
                let Some(found) = find_ordinal_ignore_case(&content, query, position) else {
                    position = units.len();
                    break;
                };
                let start = found.saturating_sub(240.min((remaining - query_length) / 4));
                let count = (units.len() - start).min(query_length + 720).min(remaining);
                matches.push(json!({"matchOffset":found,"offset":start,"content":String::from_utf16_lossy(&units[start..start+count])}));
                remaining -= count;
                position = found + query_length;
            }
            result["query"] = json!(query);
            result["matches"] = json!(matches);
            result["nextOffset"] = json!(position);
            result["more"] = json!(
                position < units.len()
                    && find_ordinal_ignore_case(&content, query, position).is_some()
            );
        }
        Ok(result)
    }
}

fn github_tree_page(
    document: &crate::research::ResearchDocument,
    url: &reqwest::Url,
    args: &Value,
    query: &str,
) -> Result<Value, EngineError> {
    let (owner, repository) = crate::research::github_git_repository(url, "trees")
        .ok_or_else(|| EngineError::Protocol("不是 GitHub Git tree 地址。".into()))?;
    let data: Value = serde_json::from_slice(&document.content)?;
    let tree = data["tree"]
        .as_array()
        .ok_or_else(|| EngineError::Protocol("GitHub 返回的资料不包含目录树。".into()))?;
    let upstream_truncated = data["truncated"]
        .as_bool()
        .ok_or_else(|| EngineError::Protocol("GitHub 目录树缺少完整性标记。".into()))?;
    let mut matches = Vec::new();
    for item in tree {
        let path = text(item, "path")?;
        if query.is_empty() || find_ordinal_ignore_case(path, query, 0).is_some() {
            matches.push(item);
        }
    }
    let offset = number(args, "offset", 0, 0, matches.len() as u64)? as usize;
    let length = number(args, "length", 50, 1, 100)? as usize;
    let next = matches.len().min(offset + length);
    let mut entries = Vec::new();
    for item in &matches[offset..next] {
        let kind = text(item, "type")?;
        let mut entry = json!({"path":item["path"],"type":kind,"size":item["size"]});
        if matches!(kind, "blob" | "tree") {
            let sha = text(item, "sha")?;
            if sha.len() != 40 || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(EngineError::Protocol("GitHub 目录条目的 SHA 无效。".into()));
            }
            if kind == "blob" {
                // Git object IDs avoid ambiguous branch names and paths in raw URLs.
                entry["rawUrl"] = json!(format!(
                    "https://api.github.com/repos/{owner}/{repository}/git/blobs/{sha}"
                ));
            } else {
                entry["treeUrl"] = json!(format!(
                    "https://api.github.com/repos/{owner}/{repository}/git/trees/{sha}"
                ));
            }
        }
        entries.push(entry);
    }
    let more = next < matches.len();
    let mut result = json!({"url":document.url,"mode":"github_tree","paginationUnit":"entries","contentSha256":document.sha256,"retrievedAt":document.retrieved_at,"reused":document.reused,"stale":document.stale,"treeSha":data["sha"],"upstreamTruncated":upstream_truncated,"totalEntries":tree.len(),"matchedEntries":matches.len(),"query":query,"offset":offset,"nextOffset":next,"more":more,"complete":!more&&!upstream_truncated,"entries":entries});
    if upstream_truncated {
        result["guidance"] = json!(
            "GitHub truncated this tree; absent paths are not evidence of absence. Read subtree treeUrl values (omit recursive=1 to enumerate immediate children) and filter those trees. rawUrl reads raw blob bytes through fetch_url/download_tool."
        );
    }
    Ok(result)
}

fn find_ordinal_ignore_case(content: &str, query: &str, start: usize) -> Option<usize> {
    fn fold(value: char) -> char {
        let mut upper = value.to_uppercase();
        let first = upper.next().unwrap_or(value);
        if upper.next().is_none() { first } else { value }
    }
    if query.is_empty() {
        return Some(start);
    }
    let query: Vec<_> = query.chars().map(fold).collect();
    let mut offset = 0;
    for (byte, character) in content.char_indices() {
        if offset >= start {
            let mut remaining = content[byte..].chars();
            if query.iter().all(|expected| {
                remaining
                    .next()
                    .is_some_and(|actual| fold(actual) == *expected)
            }) {
                return Some(offset);
            }
        }
        offset += character.len_utf16();
    }
    None
}

pub(crate) fn readback_page(
    content: &str,
    args: &Value,
    default_offset: usize,
    search: bool,
) -> Result<Value, EngineError> {
    let units: Vec<_> = content.encode_utf16().collect();
    let mut offset = number(args, "offset", default_offset as u64, 0, units.len() as u64)? as usize;
    let length = number(args, "length", 4096, 1, 16384)? as usize;
    let query = optional_text(args, "query", "")?;
    if query.encode_utf16().count() > 256 {
        return Err(EngineError::Protocol("查询内容过长。".into()));
    }
    if search && !query.is_empty() {
        let Some(found) = find_ordinal_ignore_case(content, query, offset) else {
            return Ok(json!({"found":false,"totalCharacters":units.len()}));
        };
        offset = offset.max(found.saturating_sub(160));
    }
    // Offsets are UTF-16 code units. Keep characters intact even at a page boundary.
    if units
        .get(offset)
        .is_some_and(|unit| (0xDC00..=0xDFFF).contains(unit))
    {
        offset -= 1;
    }
    let mut end = units.len().min(offset + length);
    if units
        .get(end)
        .is_some_and(|unit| (0xDC00..=0xDFFF).contains(unit))
    {
        end += 1;
    }
    Ok(
        json!({"offset":offset,"length":end-offset,"totalCharacters":units.len(),"more":end<units.len(),"content":String::from_utf16_lossy(&units[offset..end])}),
    )
}

pub(crate) fn page_text(content: &str, args: &Value) -> Value {
    let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
    let length = args
        .get("length")
        .and_then(Value::as_u64)
        .unwrap_or(6000)
        .clamp(1, 16000) as usize;
    let mut byte_offset = content
        .char_indices()
        .nth(offset)
        .map(|(index, _)| index)
        .unwrap_or(content.len());
    if let Some(query) = args.get("query").and_then(Value::as_str) {
        if let Some(index) = content[byte_offset..]
            .to_lowercase()
            .find(&query.to_lowercase())
        {
            byte_offset += index;
            while !content.is_char_boundary(byte_offset) {
                byte_offset = byte_offset.saturating_sub(1);
            }
        } else {
            return json!({"queryFound":false,"content":"","more":false});
        }
    }
    let offset = content[..byte_offset].chars().count();
    let text = first_chars(&content[byte_offset..], length);
    let next = offset + text.chars().count();
    json!({"content":text,"offset":offset,"nextOffset":next,"more":byte_offset+text.len()<content.len(),"queryFound":true})
}
