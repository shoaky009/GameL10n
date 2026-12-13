//! Converts messages between Chat Completions and Responses and validates completed turns.

use super::{
    ApiProtocol, Completion, ESTIMATED_BYTES_PER_TOKEN, MAX_COMPLETION_TEXT_BYTES, MAX_TOOL_CALLS,
    ProviderError, ToolCall, diagnostic_codes,
};
use crate::TokenUsage;
use serde_json::{Value, json};
use std::{borrow::Cow, collections::HashSet, fmt, sync::LazyLock};

const MAX_TOOL_ARGUMENTS_BYTES: usize = 512 * 1024;
const MAX_TOOL_ARGUMENT_JSON_DEPTH: usize = 32;

static REFUSAL_PREFIX: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?i)^(?:(?:抱歉|对不起)[，,。:：!！\s]*)?我(?:无法|不能|不可以)(?:(?:帮助|协助)(?:你|您)?)?(?:翻译|处理|提供|生成|协助|帮助|满足|完成)|^(?:(?:(?:I'm|I am)\s+sorry|Sorry)[,.:!\s]*)?(?:I\s+(?:cannot|can't|won't|am\s+unable\s+to)|I'm\s+unable\s+to)\s+(?:help|assist|translate|provide|fulfill|comply|process|complete)\b").expect("constant refusal regex")
});

pub(super) fn refusal_text(text: &str) -> bool {
    text.chars().count() <= 4096 && REFUSAL_PREFIX.is_match(text.trim())
}

fn valid_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn valid_tool_id(id: &str) -> bool {
    !id.is_empty()
        && id.encode_utf16().count() <= 512
        && !id
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
}

pub(super) fn agent_tool_names(
    tools: &[Value],
    known: &[String],
) -> Result<HashSet<String>, ProviderError> {
    let invalid = || {
        ProviderError::new(
            diagnostic_codes::CONFIGURATION,
            "智能适配工具需要唯一有效的名称、描述和 JSON 对象参数模式。",
        )
    };
    if tools.is_empty() || tools.len() > MAX_TOOL_CALLS {
        return Err(invalid());
    }
    let mut names = HashSet::new();
    for tool in tools {
        let function = tool.get("function").unwrap_or(tool);
        let name = function["name"].as_str().ok_or_else(invalid)?;
        if !valid_tool_name(name)
            || !names.insert(name.to_owned())
            || !function["description"].is_string()
            || !function["parameters"].is_object()
        {
            return Err(invalid());
        }
    }
    for name in known {
        if !valid_tool_name(name) {
            return Err(invalid());
        }
        names.insert(name.clone());
    }
    Ok(names)
}

pub(super) fn valid_tool_arguments(arguments: &str) -> bool {
    struct ArgumentSeed {
        depth: usize,
    }
    struct ArgumentVisitor {
        depth: usize,
    }
    impl<'de> serde::de::DeserializeSeed<'de> for ArgumentSeed {
        type Value = ();
        fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
            deserializer.deserialize_any(ArgumentVisitor { depth: self.depth })
        }
    }
    impl<'de> serde::de::Visitor<'de> for ArgumentVisitor {
        type Value = ();
        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(
                formatter,
                "JSON with unique object properties and depth at most {MAX_TOOL_ARGUMENT_JSON_DEPTH}"
            )
        }
        fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<(), E> {
            Ok(())
        }
        fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<(), E> {
            Ok(())
        }
        fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<(), E> {
            Ok(())
        }
        fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<(), E> {
            Ok(())
        }
        fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<(), E> {
            Ok(())
        }
        fn visit_unit<E: serde::de::Error>(self) -> Result<(), E> {
            Ok(())
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut sequence: A) -> Result<(), A::Error> {
            if self.depth > MAX_TOOL_ARGUMENT_JSON_DEPTH {
                return Err(serde::de::Error::custom(format!(
                    "JSON depth exceeds {MAX_TOOL_ARGUMENT_JSON_DEPTH}"
                )));
            }
            while sequence
                .next_element_seed(ArgumentSeed {
                    depth: self.depth + 1,
                })?
                .is_some()
            {}
            Ok(())
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            if self.depth > MAX_TOOL_ARGUMENT_JSON_DEPTH {
                return Err(serde::de::Error::custom(format!(
                    "JSON depth exceeds {MAX_TOOL_ARGUMENT_JSON_DEPTH}"
                )));
            }
            let mut properties = HashSet::new();
            while let Some(name) = map.next_key::<String>()? {
                if !properties.insert(name) {
                    return Err(serde::de::Error::custom("duplicate JSON property"));
                }
                map.next_value_seed(ArgumentSeed {
                    depth: self.depth + 1,
                })?;
            }
            Ok(())
        }
    }
    if arguments.trim().is_empty() || arguments.len() > MAX_TOOL_ARGUMENTS_BYTES {
        return false;
    }
    let mut deserializer = serde_json::Deserializer::from_str(arguments);
    serde::Deserializer::deserialize_map(&mut deserializer, ArgumentVisitor { depth: 1 }).is_ok()
        && deserializer.end().is_ok()
}

pub(super) fn validate_agent_messages(
    messages: &[Value],
    protocol: ApiProtocol,
    names: &HashSet<String>,
    output_tokens: u32,
) -> Result<(), ProviderError> {
    let invalid = || {
        ProviderError::new(
            diagnostic_codes::CONFIGURATION,
            "智能适配指令、消息、工具引用或输出预算无效。",
        )
    };
    if output_tokens == 0
        || !messages.first().is_some_and(|message| {
            message["role"] == "system"
                && message["content"]
                    .as_str()
                    .is_some_and(|text| !text.trim().is_empty())
        })
    {
        return Err(invalid());
    }
    for message in &messages[1..] {
        // Responses output items are the provider's opaque replay data.
        if protocol == ApiProtocol::Responses && message.get("type").is_some() {
            continue;
        }
        let role = message["role"].as_str().ok_or_else(invalid)?;
        if !matches!(role, "user" | "assistant" | "tool")
            || (!message["content"].is_string()
                && !(role == "assistant" && message["content"].is_null()))
            || (role == "tool" && !message["tool_call_id"].as_str().is_some_and(valid_tool_id))
            || (role != "tool"
                && message
                    .get("tool_call_id")
                    .is_some_and(|value| !value.is_null()))
            || (role != "assistant"
                && message
                    .get("tool_calls")
                    .is_some_and(|value| !value.is_null()))
        {
            return Err(invalid());
        }
        if let Some(calls) = message.get("tool_calls").filter(|value| !value.is_null()) {
            let calls = calls.as_array().ok_or_else(invalid)?;
            let mut ids = HashSet::new();
            for call in calls {
                let call = read_agent_call(
                    &call["id"],
                    &call["function"],
                    names,
                    &TokenUsage::default(),
                )
                .map_err(|_| invalid())?;
                if !ids.insert(call.id) {
                    return Err(invalid());
                }
            }
        }
    }
    Ok(())
}

fn agent_failure(detail: &str, usage: &TokenUsage) -> ProviderError {
    let mut error = ProviderError::new(
        diagnostic_codes::AGENT_TOOL_FORMAT,
        "服务商返回的工具调用响应无效，请检查模型和接口是否支持函数工具。",
    )
    .with_usage(usage);
    error.diagnostic.detail = Some(detail.to_owned());
    error
}

fn read_agent_call(
    id: &Value,
    function: &Value,
    names: &HashSet<String>,
    usage: &TokenUsage,
) -> Result<ToolCall, ProviderError> {
    let failure = || {
        agent_failure(
            "The provider returned a function call with an invalid ID, name, or JSON object argument string.",
            usage,
        )
    };
    let id = id
        .as_str()
        .filter(|id| valid_tool_id(id))
        .ok_or_else(failure)?;
    let name = function["name"]
        .as_str()
        .filter(|name| names.contains(*name))
        .ok_or_else(failure)?;
    let arguments = function["arguments"]
        .as_str()
        .filter(|arguments| valid_tool_arguments(arguments))
        .ok_or_else(failure)?;
    Ok(ToolCall {
        id: id.into(),
        name: name.into(),
        arguments: arguments.into(),
    })
}

fn complete_agent_turn(
    text: String,
    calls: Vec<ToolCall>,
    original: &Value,
    usage: &TokenUsage,
) -> Result<Completion, ProviderError> {
    if text.len() > MAX_COMPLETION_TEXT_BYTES || calls.len() > MAX_TOOL_CALLS {
        return Err(ProviderError::new(
            diagnostic_codes::RESPONSE_SIZE_LIMIT,
            "模型响应超过大小限制。",
        )
        .with_usage(usage));
    }
    let mut ids = HashSet::new();
    if calls.iter().any(|call| !ids.insert(&call.id)) {
        return Err(agent_failure(
            "The provider returned duplicate function-call IDs.",
            usage,
        ));
    }
    if calls.is_empty() && text.trim().is_empty() {
        return Err(ProviderError::new(
            diagnostic_codes::EMPTY_CONTENT,
            "模型未返回文本或工具调用。",
        )
        .with_usage(usage));
    }
    if refusal_text(&text) {
        return Err(
            ProviderError::new(diagnostic_codes::MODEL_REFUSAL, "模型拒绝处理请求。")
                .with_usage(usage)
                .preview(&text, ""),
        );
    }
    Ok(Completion {
        text,
        tool_calls: calls,
        usage: usage.clone(),
        request_id: None,
        output_items: original.as_array().cloned().unwrap_or_default(),
        provider_data: Some(original.clone()),
        stream_timing: None,
    })
}

pub(super) fn read_agent_chat(
    root: &Value,
    usage: &TokenUsage,
    names: &HashSet<String>,
) -> Result<Completion, ProviderError> {
    let fail = |code, message| ProviderError::new(code, message).with_usage(usage);
    let choices = root["choices"]
        .as_array()
        .filter(|choices| choices.len() == 1)
        .ok_or_else(|| fail(diagnostic_codes::CHAT_CHOICES, "API 必须返回一个完整响应。"))?;
    let choice = &choices[0];
    let message = &choice["message"];
    if !message.is_object() || message["role"] != "assistant" {
        return Err(agent_failure(
            "Chat Completions assistant message is missing or invalid.",
            usage,
        ));
    }
    if let Some(refusal) = message["refusal"]
        .as_str()
        .filter(|text| !text.trim().is_empty())
    {
        return Err(
            fail(diagnostic_codes::MODEL_REFUSAL, "模型拒绝处理请求。").preview(refusal, "")
        );
    }
    let text = if message["content"].is_null() {
        ""
    } else {
        message["content"]
            .as_str()
            .ok_or_else(|| agent_failure("Assistant content is not text.", usage))?
    };
    let finish = choice["finish_reason"].as_str();
    if matches!(finish, Some("length" | "content_filter")) {
        return Err(fail(
            if finish == Some("length") {
                diagnostic_codes::OUTPUT_TOKEN_LIMIT
            } else {
                diagnostic_codes::MODEL_REFUSAL
            },
            "模型未返回完整响应。",
        )
        .preview(text, ""));
    }
    let mut calls = Vec::new();
    if let Some(items) = message.get("tool_calls").filter(|value| !value.is_null()) {
        for item in items
            .as_array()
            .ok_or_else(|| agent_failure("Function calls must be an array.", usage))?
        {
            if item["type"] != "function" || !item["function"].is_object() {
                return Err(agent_failure(
                    "The provider returned an unsupported tool call.",
                    usage,
                ));
            }
            calls.push(read_agent_call(
                &item["id"],
                &item["function"],
                names,
                usage,
            )?);
        }
    }
    if (calls.is_empty() && finish != Some("stop"))
        || (!calls.is_empty() && finish != Some("tool_calls"))
    {
        return Err(fail(diagnostic_codes::CHAT_INCOMPLETE, "模型未完成响应。"));
    }
    complete_agent_turn(text.into(), calls, message, usage)
}

pub(super) fn read_agent_responses(
    root: &Value,
    usage: &TokenUsage,
    names: &HashSet<String>,
) -> Result<Completion, ProviderError> {
    let fail = |code, message| ProviderError::new(code, message).with_usage(usage);
    let status = root["status"]
        .as_str()
        .ok_or_else(|| fail(diagnostic_codes::RESPONSES_STATUS, "Responses 状态无效。"))?;
    if status != "completed" || root.get("error").is_some_and(|error| !error.is_null()) {
        let reason = root["incomplete_details"]["reason"].as_str();
        let mut error = fail(
            match reason {
                Some("content_filter") => diagnostic_codes::MODEL_REFUSAL,
                Some("max_output_tokens") => diagnostic_codes::OUTPUT_TOKEN_LIMIT,
                _ => diagnostic_codes::RESPONSES_INCOMPLETE,
            },
            "Responses API 未返回完整结果。",
        );
        error.outcome_unknown = matches!(status, "queued" | "in_progress");
        return Err(error);
    }
    let output = root["output"].as_array().ok_or_else(|| {
        fail(
            diagnostic_codes::RESPONSES_OUTPUT,
            "Responses API 缺少输出。",
        )
    })?;
    let mut text = String::new();
    let mut calls = Vec::new();
    for item in output {
        match item["type"].as_str() {
            Some("reasoning") => {}
            Some("function_call") => {
                if item
                    .get("status")
                    .is_some_and(|status| !status.is_null() && status != "completed")
                {
                    return Err(agent_failure(
                        "Responses contains an incomplete function call.",
                        usage,
                    ));
                }
                calls.push(read_agent_call(&item["call_id"], item, names, usage)?);
            }
            Some("message") => {
                if item["role"] != "assistant" || item["status"] != "completed" {
                    return Err(agent_failure(
                        "Responses contains an unsupported or incomplete output item.",
                        usage,
                    ));
                }
                for part in item["content"].as_array().ok_or_else(|| {
                    agent_failure("Responses contains invalid assistant content.", usage)
                })? {
                    if part["type"] == "refusal" {
                        return Err(fail(diagnostic_codes::MODEL_REFUSAL, "模型拒绝处理请求。")
                            .preview(part["refusal"].as_str().unwrap_or_default(), ""));
                    }
                    if part["type"] != "output_text" || !part["text"].is_string() {
                        return Err(agent_failure(
                            "Responses contains unsupported assistant content.",
                            usage,
                        ));
                    }
                    if let Some(value) = part["text"].as_str() {
                        text.push_str(value);
                    }
                }
            }
            _ => {
                return Err(agent_failure(
                    "Responses contains an invalid output item.",
                    usage,
                ));
            }
        }
    }
    complete_agent_turn(text, calls, &root["output"], usage)
}

pub(super) fn responses_messages<'a>(messages: impl IntoIterator<Item = &'a Value>) -> Vec<Value> {
    let mut result = Vec::new();
    for message in messages {
        if message
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|kind| {
                matches!(
                    kind,
                    "reasoning" | "function_call" | "function_call_output" | "message"
                )
            })
        {
            result.push(message.clone());
            continue;
        }
        if message.get("role").and_then(Value::as_str) == Some("tool") {
            result.push(json!({"type":"function_call_output","call_id":message["tool_call_id"],"output":message["content"]}));
            continue;
        }
        if let Some(content) = message.get("content").filter(|content| !content.is_null()) {
            result.push(json!({"role":message["role"],"content":content}));
        }
        for call in message
            .get("tool_calls")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            result.push(json!({"type":"function_call","call_id":call["id"],"name":call["function"]["name"],"arguments":call["function"]["arguments"]}));
        }
    }
    result
}

/// Replays a saved Responses turn after the host switches to Chat Completions.
/// A turn's function calls share one assistant message and retain their original call IDs.
pub(super) fn chat_messages(messages: &[Value]) -> Cow<'_, [Value]> {
    if messages
        .iter()
        .all(|message| message.get("type").is_none() && !message["content"].is_array())
    {
        return Cow::Borrowed(messages);
    }

    fn flush(pending: &mut Option<Value>, output: &mut Vec<Value>) {
        if let Some(message) = pending.take() {
            output.push(message);
        }
    }
    fn content_text(value: &Value) -> String {
        value.as_str().map(str::to_owned).unwrap_or_else(|| {
            value
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|part| part.get("text").and_then(Value::as_str))
                .collect()
        })
    }
    let mut output = Vec::new();
    let mut pending: Option<Value> = None;
    for message in messages {
        match message.get("type").and_then(Value::as_str) {
            Some("reasoning") => {}
            Some("function_call") => {
                let assistant = pending.get_or_insert_with(
                    || json!({"role":"assistant","content":null,"tool_calls":[]}),
                );
                if assistant.get("tool_calls").is_none() {
                    assistant["tool_calls"] = json!([]);
                }
                if let Some(calls) = assistant["tool_calls"].as_array_mut() {
                    calls.push(json!({"id":message["call_id"],"type":"function","function":{"name":message["name"],"arguments":message["arguments"]}}));
                }
            }
            Some("message") if message["role"] == "assistant" => {
                let assistant =
                    pending.get_or_insert_with(|| json!({"role":"assistant","content":null}));
                let text = content_text(&message["content"]);
                if !text.is_empty() {
                    match &mut assistant["content"] {
                        Value::String(content) => content.push_str(&text),
                        content => *content = Value::String(text),
                    }
                }
            }
            Some("function_call_output") => {
                flush(&mut pending, &mut output);
                let value = &message["output"];
                output.push(json!({"role":"tool","tool_call_id":message["call_id"],"content":value.as_str().map(str::to_owned).unwrap_or_else(||value.to_string())}));
            }
            _ => {
                flush(&mut pending, &mut output);
                let mut message = message.clone();
                if let Some(parts) = message.get_mut("content").and_then(Value::as_array_mut) {
                    for part in parts {
                        if matches!(part["type"].as_str(), Some("input_text" | "output_text")) {
                            let mut text = json!({"type":"text"});
                            text["text"] = part["text"].take();
                            *part = text;
                        }
                    }
                }
                output.push(message);
            }
        }
    }
    flush(&mut pending, &mut output);
    Cow::Owned(output)
}

pub fn read_usage(
    root: &Value,
    protocol: ApiProtocol,
    input_bytes: usize,
    output_bytes: usize,
) -> TokenUsage {
    let (input_field, output_field, details) = if protocol == ApiProtocol::Responses {
        ("input_tokens", "output_tokens", "input_tokens_details")
    } else {
        (
            "prompt_tokens",
            "completion_tokens",
            "prompt_tokens_details",
        )
    };
    let usage = &root["usage"];
    let input = usage[input_field].as_u64();
    let output = usage[output_field].as_u64();
    let cached = usage[details]["cached_tokens"]
        .as_u64()
        .or_else(|| usage["prompt_cache_hit_tokens"].as_u64())
        .filter(|cached| input.is_none_or(|input| *cached <= input));
    TokenUsage {
        input_tokens: input.unwrap_or(
            (input_bytes as u64)
                .div_ceil(ESTIMATED_BYTES_PER_TOKEN)
                .max(1),
        ),
        output_tokens: output.unwrap_or(
            (output_bytes as u64)
                .div_ceil(ESTIMATED_BYTES_PER_TOKEN)
                .max(1),
        ),
        estimated: input.is_none() || output.is_none(),
        cached_tokens: cached,
    }
}

pub(super) fn read_chat(root: &Value, usage: &TokenUsage) -> Result<Completion, ProviderError> {
    let fail = |code, message| ProviderError::new(code, message).with_usage(usage);
    let choices = root["choices"]
        .as_array()
        .filter(|choices| choices.len() == 1)
        .ok_or_else(|| fail(diagnostic_codes::CHAT_CHOICES, "API 必须返回一个完整响应。"))?;
    let choice = &choices[0];
    let message = &choice["message"];
    if message["refusal"]
        .as_str()
        .is_some_and(|value| !value.trim().is_empty())
        || choice["finish_reason"] == "content_filter"
    {
        return Err(
            fail(diagnostic_codes::MODEL_REFUSAL, "服务商拒绝处理这批内容。").preview(
                message["refusal"]
                    .as_str()
                    .or_else(|| message["content"].as_str())
                    .unwrap_or_default(),
                "",
            ),
        );
    }
    let finish = choice["finish_reason"].as_str().unwrap_or("");
    if finish == "length" {
        return Err(fail(
            diagnostic_codes::OUTPUT_TOKEN_LIMIT,
            "模型达到输出长度限制，请减小翻译批次。",
        ));
    }
    if !matches!(finish, "stop" | "tool_calls") {
        return Err(fail(diagnostic_codes::CHAT_INCOMPLETE, "模型未完成响应。"));
    }
    let text = message["content"].as_str().unwrap_or_default().to_owned();
    let mut calls = Vec::new();
    for call in message
        .get("tool_calls")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        calls.push(ToolCall {
            id: call["id"]
                .as_str()
                .ok_or_else(|| fail(diagnostic_codes::TOOL_CALL, "工具调用缺少 ID。"))?
                .into(),
            name: call["function"]["name"]
                .as_str()
                .ok_or_else(|| fail(diagnostic_codes::TOOL_CALL, "工具调用缺少名称。"))?
                .into(),
            arguments: call["function"]["arguments"]
                .as_str()
                .ok_or_else(|| fail(diagnostic_codes::TOOL_CALL, "工具调用参数不是字符串。"))?
                .into(),
        });
    }
    if text.trim().is_empty() && calls.is_empty() {
        return Err(fail(
            diagnostic_codes::EMPTY_CONTENT,
            "模型未返回文本或工具调用。",
        ));
    }
    Ok(Completion {
        text,
        tool_calls: calls,
        usage: usage.clone(),
        request_id: None,
        output_items: Vec::new(),
        provider_data: None,
        stream_timing: None,
    })
}

pub(super) fn read_responses(
    root: &Value,
    usage: &TokenUsage,
) -> Result<Completion, ProviderError> {
    let fail = |code, message| ProviderError::new(code, message).with_usage(usage);
    if root["status"] != "completed" || root.get("error").is_some_and(|error| !error.is_null()) {
        let reason = root["incomplete_details"]["reason"].as_str().unwrap_or("");
        return Err(fail(
            if reason == "content_filter" {
                diagnostic_codes::MODEL_REFUSAL
            } else if reason == "max_output_tokens" {
                diagnostic_codes::OUTPUT_TOKEN_LIMIT
            } else {
                diagnostic_codes::RESPONSES_INCOMPLETE
            },
            "Responses API 未返回完整结果。",
        ));
    }
    let mut text = String::new();
    let mut calls = Vec::new();
    let output = root["output"].as_array().ok_or_else(|| {
        fail(
            diagnostic_codes::RESPONSES_OUTPUT,
            "Responses API 缺少输出。",
        )
    })?;
    for item in output {
        match item["type"].as_str() {
            Some("reasoning") => {}
            Some("function_call") => calls.push(ToolCall {
                id: item["call_id"]
                    .as_str()
                    .ok_or_else(|| fail(diagnostic_codes::TOOL_CALL, "工具调用缺少 ID。"))?
                    .into(),
                name: item["name"]
                    .as_str()
                    .ok_or_else(|| fail(diagnostic_codes::TOOL_CALL, "工具调用缺少名称。"))?
                    .into(),
                arguments: item["arguments"]
                    .as_str()
                    .ok_or_else(|| fail(diagnostic_codes::TOOL_CALL, "工具调用参数无效。"))?
                    .into(),
            }),
            Some("message") => {
                if item["role"] != "assistant" || item["status"] != "completed" {
                    return Err(fail(
                        diagnostic_codes::RESPONSES_OUTPUT,
                        "Responses 消息未完成。",
                    ));
                }
                for part in item["content"].as_array().ok_or_else(|| {
                    fail(diagnostic_codes::RESPONSES_OUTPUT, "Responses 内容无效。")
                })? {
                    if part["type"] == "refusal" {
                        return Err(fail(
                            diagnostic_codes::MODEL_REFUSAL,
                            "服务商拒绝处理这批内容。",
                        )
                        .preview(part["refusal"].as_str().unwrap_or_default(), ""));
                    }
                    if part["type"] != "output_text" {
                        return Err(fail(
                            diagnostic_codes::RESPONSES_OUTPUT,
                            "Responses 包含未知内容类型。",
                        ));
                    }
                    text.push_str(part["text"].as_str().ok_or_else(|| {
                        fail(diagnostic_codes::RESPONSES_OUTPUT, "Responses 文本无效。")
                    })?);
                }
            }
            _ => {
                return Err(fail(
                    diagnostic_codes::RESPONSES_OUTPUT,
                    "Responses 包含未知输出类型。",
                ));
            }
        }
    }
    if text.trim().is_empty() && calls.is_empty() {
        return Err(fail(
            diagnostic_codes::EMPTY_CONTENT,
            "模型未返回文本或工具调用。",
        ));
    }
    Ok(Completion {
        text,
        tool_calls: calls,
        usage: usage.clone(),
        request_id: None,
        output_items: output.clone(),
        provider_data: None,
        stream_timing: None,
    })
}
