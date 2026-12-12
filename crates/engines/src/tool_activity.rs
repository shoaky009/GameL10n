use serde_json::Value;
use std::fmt::Write as _;

const SECTION_SEPARATOR: &str = " · ";

/// User-visible tool activity includes targets, never source bodies or complete arguments.
pub(crate) fn message(name: &str, args: &Value) -> String {
    let mut message = format!("正在执行 {name}");
    if !args.is_object() {
        return message;
    }
    let mut details = String::new();
    append_preview(&mut details, &subject(name, args), 152);
    append_options(&mut details, name, args);
    if !details.is_empty() {
        message.push_str(SECTION_SEPARATOR);
        append_preview(&mut message, &details, 256);
    }
    message
}

fn subject(name: &str, args: &Value) -> String {
    match name {
        "list_files"
        | "read_file"
        | "search_text"
        | "inspect_pe_imports"
        | "inspect_pe_code"
        | "inspect_unity_schema" => {
            let root = match text(args, "root") {
                Some("game") => "游戏目录",
                Some("installed") => "已安装文件",
                _ => "工作区",
            };
            match text(args, "path") {
                Some(".") => root.into(),
                Some(path) => format!("{root} / {path}"),
                None if name == "list_files" => root.into(),
                None => String::new(),
            }
        }
        "write_file" | "replace_text" | "remove_file" => text(args, "path")
            .map(|path| format!("工作区 / {path}"))
            .unwrap_or_default(),
        "find_game_file" => text(args, "path")
            .map(|path| format!("游戏目录 / {path}"))
            .unwrap_or_default(),
        "download_tool" => fields(args, &["path", "url"]),
        "fetch_url" => fields(args, &["url"]),
        "inspect_existing_text" => fields(args, &["resourcePath"]),
        "read_evidence" => fields(args, &["path"]),
        "read_tool_result" => fields(args, &["toolCallId"]),
        "read_session_history" => args["messageIndex"]
            .as_u64()
            .map(|index| format!("会话消息 {index}"))
            .unwrap_or_else(|| "适配会话".into()),
        "inspect_engine_knowledge" | "read_knowledge" => text(args, "id")
            .or_else(|| text(args, "query"))
            .unwrap_or("")
            .into(),
        "list_adapters" | "search_engine_references" | "search_repositories" => {
            fields(args, &["query"])
        }
        "inspect_builtin_adapter" => fields(args, &["format", "path"]),
        "inspect_adapter_source" => fields(args, &["id", "version", "path"]),
        "inspect_adapter_component" => fields(args, &["id", "path"]),
        "inspect_engine_reference" => fields(args, &["engine", "path"]),
        "copy_adapter" => with_items(fields(args, &["id", "version"]), args, "files"),
        "copy_engine_knowledge_tools" => fields(args, &["id", "tool"]),
        "inspect_engine_component" | "compose_adapter_template" => fields(args, &["id"]),
        "inspect_siglus_game" => fields(args, &["source"]),
        "run_engine_python" => text(args, "script")
            .or_else(|| text(args, "module"))
            .unwrap_or("")
            .into(),
        "run_tool" => fields(args, &["executable"]),
        "run_engine_component" => {
            let mut subject = fields(args, &["id", "operation", "archive"]);
            if let Some(output) = text(args, "output") {
                subject.push_str(" → ");
                subject.push_str(output);
            }
            subject
        }
        "try_builtin_adapter" => with_items(fields(args, &["format", "directory"]), args, "files"),
        "stage_resources" => items(args, "files"),
        "copy_adapter_components" => items(args, "ids"),
        "load_tool_groups" => items(args, "groups"),
        "update_release_files" => {
            let mut files = items(args, "files");
            let removed = items(args, "remove");
            if !removed.is_empty() {
                start_section(&mut files);
                let _ = write!(files, "移除 {removed}");
            }
            files
        }
        "test_adapter" => with_items(
            text(args, "name")
                .or_else(|| text(args, "key"))
                .unwrap_or("当前适配器")
                .into(),
            args,
            "trialFiles",
        ),
        _ => String::new(),
    }
}

fn append_options(details: &mut String, name: &str, args: &Value) {
    let keys: &[&str] = match name {
        "list_files" | "inspect_existing_text" => &["offset", "limit"],
        "read_file" => &["offset", "length", "encoding"],
        "search_text" => &["offset", "fileByteOffset", "encoding", "query"],
        "fetch_url" => &["mode", "offset", "length", "query"],
        "inspect_adapter_component" | "inspect_builtin_adapter" => &["offset", "length"],
        "inspect_adapter_source"
        | "inspect_engine_reference"
        | "read_evidence"
        | "read_tool_result"
        | "read_session_history" => &["offset", "length", "query"],
        "write_file" => &["copyFrom"],
        "run_engine_python" | "run_tool" => {
            append_parameters(details, args, &["workingDirectory"]);
            append_command_arguments(details, args);
            return;
        }
        "test_adapter" => &["discoveryOnly", "fullBuildOnly"],
        _ => return,
    };
    append_parameters(details, args, keys);
}

fn text<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)?
        .as_str()
        .filter(|value| !value.trim().is_empty())
}

fn start_section(result: &mut String) {
    if !result.is_empty() {
        result.push_str(SECTION_SEPARATOR);
    }
}

fn fields(args: &Value, keys: &[&str]) -> String {
    let mut result = String::new();
    for value in keys.iter().filter_map(|key| text(args, key)) {
        start_section(&mut result);
        result.push_str(value);
    }
    result
}

fn append_preview(result: &mut String, value: &str, limit: usize) {
    let mut chars = value.chars();
    for ch in chars.by_ref().take(limit) {
        result.push(if ch.is_control() { ' ' } else { ch });
    }
    if chars.next().is_some() {
        result.push('…');
    }
}

fn append_parameters(result: &mut String, args: &Value, keys: &[&str]) {
    let mut separator = if result.is_empty() {
        ""
    } else {
        SECTION_SEPARATOR
    };
    for &key in keys {
        match &args[key] {
            Value::String(value) if !value.trim().is_empty() => {
                let _ = write!(result, "{separator}{key}=");
                append_preview(result, value, 56);
            }
            value @ (Value::Number(_) | Value::Bool(_)) => {
                let _ = write!(result, "{separator}{key}={value}");
            }
            _ => continue,
        }
        separator = " ";
    }
}

fn append_command_arguments(result: &mut String, args: &Value) {
    let Some(values) = args["arguments"].as_array() else {
        return;
    };
    let flags = values
        .iter()
        .filter_map(Value::as_str)
        .filter_map(|value| value.strip_prefix("--"))
        .map(|value| value.split_once('=').map_or(value, |(name, _)| name))
        .filter(|flag| {
            !flag.is_empty()
                && flag
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
        .take(3);
    let mut remaining = values.len();
    for (index, flag) in flags.enumerate() {
        if index == 0 {
            start_section(result);
        } else {
            result.push(' ');
        }
        result.push_str("--");
        append_preview(result, flag, 24);
        remaining -= 1;
    }
    if remaining > 0 {
        start_section(result);
        let _ = write!(result, "参数 {remaining} 项");
    }
}

fn with_items(mut subject: String, args: &Value, key: &str) -> String {
    let names = items(args, key);
    if !names.is_empty() {
        start_section(&mut subject);
        subject.push_str(&names);
    }
    subject
}

fn items(args: &Value, key: &str) -> String {
    let Some(values) = args[key].as_array() else {
        return String::new();
    };
    let mut result = String::new();
    let names = values
        .iter()
        .take(3)
        .filter_map(|value| value.as_str().or_else(|| text(value, "path")));
    for (index, name) in names.enumerate() {
        if index > 0 {
            result.push('、');
        }
        result.push_str(name);
    }
    if values.len() > 3 {
        let _ = write!(result, " 等 {} 项", values.len());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn activity_lists_targets_in_order_without_empty_sections() {
        for (name, args, expected) in [
            (
                "run_engine_component",
                json!({"id":"pack","operation":"extract","archive":"data.pak","output":"work"}),
                "正在执行 run_engine_component · pack · extract · data.pak → work",
            ),
            (
                "stage_resources",
                json!({"files":["一",{"path":"二"},"三","四"]}),
                "正在执行 stage_resources · 一、二、三 等 4 项",
            ),
            (
                "test_adapter",
                json!({"trialFiles":["story"],"fullBuildOnly":false}),
                "正在执行 test_adapter · 当前适配器 · story · fullBuildOnly=false",
            ),
            (
                "read_file",
                json!({"offset":0,"length":null,"encoding":"utf-8"}),
                "正在执行 read_file · offset=0 encoding=utf-8",
            ),
            ("read_file", Value::Null, "正在执行 read_file"),
            ("stage_resources", json!({}), "正在执行 stage_resources"),
        ] {
            assert_eq!(message(name, &args), expected);
        }
    }

    #[test]
    fn activity_omits_script_bodies_and_argument_values() {
        let args = json!({
            "script":"work/probe.py", "content":"print('private')", "workingDirectory":"work",
            "arguments":["input", "--limit=123", "--bad_flag", "--verbose", "--x", "--other"]
        });
        assert_eq!(
            message("run_engine_python", &args),
            "正在执行 run_engine_python · work/probe.py · workingDirectory=work · --limit --verbose --x · 参数 3 项"
        );
        assert_eq!(
            message("run_tool", &json!({"arguments":["secret","--"]})),
            "正在执行 run_tool · 参数 2 项"
        );
    }

    #[test]
    fn previews_bound_unicode_characters_and_flatten_control_characters() {
        let args = json!({"url":"資".repeat(153),"mode":"a\nb\tc","query":"字".repeat(57)});
        assert_eq!(
            message("fetch_url", &args),
            format!(
                "正在执行 fetch_url · {}… · mode=a b c query={}…",
                "資".repeat(152),
                "字".repeat(56)
            )
        );
        let args = json!({"url":"資".repeat(152),"mode":"x".repeat(56),"query":"字".repeat(56)});
        let full = format!(
            "{} · mode={} query={}",
            "資".repeat(152),
            "x".repeat(56),
            "字".repeat(56)
        );
        assert_eq!(
            message("fetch_url", &args),
            format!(
                "正在执行 fetch_url · {}…",
                full.chars().take(256).collect::<String>()
            )
        );
    }
}
