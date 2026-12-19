use super::*;
use gamel10n_translation::provider::{
    HTTP_REQUEST_TIMEOUT, HTTP_TOO_MANY_REQUESTS, diagnostic_codes,
};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum AdaptationFailureCategory {
    Api,
    Tool,
    Storage,
    Adapter,
    Data,
    Research,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdaptationFailure {
    pub category: AdaptationFailureCategory,
    pub code: String,
    pub message: String,
    pub next_action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
}

impl AdaptationFailure {
    pub(super) fn no_tool_calls(consecutive_turns: u8, last_reply: &str) -> Self {
        let preview = compact_reply_preview(last_reply, 240);
        let message = if preview.is_empty() {
            format!("模型连续 {consecutive_turns} 轮未调用任何工具，已自动停止。")
        } else {
            format!("模型连续 {consecutive_turns} 轮仅返回文本、未调用任何工具，已自动停止。最近回复：{preview}")
        };
        Self {
            category: AdaptationFailureCategory::Api,
            code: "model-no-tool-calls".into(),
            message,
            next_action: "请查看日志中的模型回复；若为模型拒答或不支持当前工具调用，请更换分析 API 或模型后点击“继续智能识别”或“重新识别”。".into(),
            http_status: None,
        }
    }

    pub(super) fn from_error(error: &EngineError) -> Self {
        use AdaptationFailureCategory as Category;
        let (category, code, message, action, http_status) = match error {
            EngineError::Api(error) => {
                let code = error.diagnostic.code.as_str();
                let reason = match code {
                    diagnostic_codes::OUTPUT_TOKEN_LIMIT => {
                        "模型单次输出达到长度上限，响应被截断".into()
                    }
                    diagnostic_codes::MODEL_REFUSAL => "模型拒绝处理本次分析请求".into(),
                    diagnostic_codes::REQUEST_SIZE_LIMIT => "分析请求超过接口大小限制".into(),
                    _ => error.failure_summary(),
                };
                let action = match (error.status_code, code) {
                    (Some(401 | 403), _)
                    | (
                        _,
                        diagnostic_codes::CONFIGURATION | "http-client" | "scheduler",
                    ) => {
                        "检查分析 API 的地址、密钥、模型及访问权限后，点击“继续智能识别”。"
                    }
                    (Some(HTTP_TOO_MANY_REQUESTS), _) => {
                        "稍后点击“继续智能识别”；若持续限流，请检查 API 配额或调整分析 API。"
                    }
                    (Some(HTTP_REQUEST_TIMEOUT | 500..=599), _)
                    | (
                        _,
                        diagnostic_codes::NETWORK_ERROR
                        | diagnostic_codes::NETWORK_INTERRUPTED
                        | diagnostic_codes::REQUEST_TIMEOUT
                        | diagnostic_codes::STREAM_INCOMPLETE
                        | diagnostic_codes::STREAM_ERROR,
                    ) => "连接或服务恢复后点击“继续智能识别”，也可以更换分析 API。",
                    (_, diagnostic_codes::MODEL_REFUSAL) => {
                        "更换能够处理当前分析任务的 API 或模型后，点击“继续智能识别”。"
                    }
                    (_, diagnostic_codes::OUTPUT_TOKEN_LIMIT) => {
                        "点击“继续智能识别”，让模型缩小每次输出；持续截断时可更换分析模型。"
                    }
                    _ => "检查分析 API 的接口配置及模型工具调用支持后，点击“继续智能识别”。",
                };
                (
                    Category::Api,
                    code,
                    format!("分析 API 请求失败：{reason}。"),
                    action,
                    error.status_code,
                )
            }
            EngineError::Isolation(_) => (
                Category::Tool,
                "isolation-failed",
                error.to_string(),
                "处理上述错误后点击“继续智能识别”；隔离选项位于程序设置。",
                None,
            ),
            EngineError::ToolMissing(_) => (
                Category::Tool,
                "tool-missing",
                error.to_string(),
                "检查工具文件或使用完整发行包后，点击“继续智能识别”。",
                None,
            ),
            EngineError::Timeout => (
                Category::Tool,
                "tool-timeout",
                error.to_string(),
                "检查本地工具的执行记录和资源占用后，点击“继续智能识别”。",
                None,
            ),
            EngineError::Io(_) => (
                Category::Storage,
                "io-error",
                error.to_string(),
                "检查相关文件的访问权限、占用和磁盘空间后，点击“继续智能识别”。",
                None,
            ),
            EngineError::Json(_) => (
                Category::Data,
                "invalid-json",
                error.to_string(),
                "根据错误检查相关数据或工具输出后，点击“继续智能识别”。",
                None,
            ),
            EngineError::Rejected(_)
            | EngineError::Protocol(_)
            | EngineError::Incompatible { .. } => (
                Category::Adapter,
                "adapter-error",
                error.to_string(),
                "根据诊断修正适配输入或实现后，点击“继续智能识别”。",
                None,
            ),
            EngineError::Research(_) => (
                Category::Research,
                "research-request",
                error.to_string(),
                "检查资料地址和网络连接后，点击“继续智能识别”。",
                None,
            ),
            EngineError::Cancelled => (
                Category::Tool,
                "cancelled",
                error.to_string(),
                "点击“继续智能识别”恢复任务。",
                None,
            ),
        };
        Self {
            category,
            code: code.into(),
            message,
            next_action: action.into(),
            http_status,
        }
    }
}

fn compact_reply_preview(text: &str, limit: usize) -> String {
    let mut compact = String::new();
    let mut count = 0usize;
    let mut truncated = false;
    for part in text.split_whitespace() {
        let separator = usize::from(!compact.is_empty());
        if count + separator >= limit {
            truncated = true;
            break;
        }
        if separator == 1 {
            compact.push(' ');
            count += 1;
        }
        for ch in part.chars() {
            if count >= limit {
                truncated = true;
                break;
            }
            compact.push(ch);
            count += 1;
        }
        if truncated {
            break;
        }
    }
    if truncated {
        compact.push('…');
    }
    compact
}

#[cfg(test)]
mod tests {
    use super::*;
    use gamel10n_translation::provider::{ProviderDiagnostic, ProviderError};

    #[test]
    fn no_tool_calls_failure_includes_compact_reply_preview() {
        let failure = AdaptationFailure::no_tool_calls(
            3,
            "第一行拒答说明\n\n第二行详情   补充",
        );
        assert_eq!(failure.category, AdaptationFailureCategory::Api);
        assert_eq!(failure.code, "model-no-tool-calls");
        assert!(failure.message.contains("连续 3 轮"));
        assert!(failure.message.contains("第一行拒答说明 第二行详情 补充"));
        assert!(failure.next_action.contains("更换分析 API 或模型"));

        let empty = AdaptationFailure::no_tool_calls(3, "   \n  ");
        assert!(!empty.message.contains("最近回复"));
    }

    #[test]
    fn isolation_failure_keeps_the_reason_and_concise_settings_guidance() {
        let failure =
            AdaptationFailure::from_error(&EngineError::Isolation("无法设置目录权限".into()));
        assert_eq!(failure.category, AdaptationFailureCategory::Tool);
        assert_eq!(failure.code, "isolation-failed");
        assert!(failure.message.contains("无法设置目录权限"));
        assert_eq!(
            failure.next_action,
            "处理上述错误后点击“继续智能识别”；隔离选项位于程序设置。"
        );
    }

    #[test]
    fn api_failures_keep_their_cause_and_preserve_adapter_evidence() {
        for (code, status, reason) in [
            ("http-error", Some(502), "服务商异常"),
            ("http-error", Some(429), "限流"),
            ("http-error", Some(401), "身份验证"),
            ("request-timeout", None, "请求超时"),
            ("stream-incomplete", None, "流式响应提前结束"),
            ("stream-format", None, "流式响应格式无效"),
            ("stream-error", None, "服务商返回流式错误"),
            ("api-json-syntax", None, "返回格式不正确"),
            ("output-token-limit", None, "单次输出"),
            ("model-refusal", None, "拒绝处理本次分析"),
        ] {
            let error = EngineError::Api(Box::new(ProviderError {
                message: "provider message".into(),
                outcome_unknown: false,
                status_code: status,
                usage: TokenUsage::default(),
                diagnostic: Box::new(ProviderDiagnostic {
                    code: code.into(),
                    detail: None,
                    response_preview: None,
                    response_truncated: false,
                    request_id: None,
                }),
                retry_after: None,
                stream_timing: None,
            }));
            let mut session = Session::from(SessionRecord {
                verification: Some(VerificationResult {
                    passed: false,
                    original_roundtrip_passed: true,
                    runtime_tested: false,
                    diagnostics: vec!["中文回填尚未通过".into()],
                    units: 12,
                    ..VerificationResult::default()
                }),
                ..Default::default()
            });
            let completed = failed_result(
                &mut session,
                &error,
                "适配未完成",
                vec!["非致命执行诊断".into()],
            );
            let failure = completed.failure.as_ref().unwrap();
            assert_eq!(completed.status, AdaptationStatus::Failed);
            assert_eq!(failure.category, AdaptationFailureCategory::Api);
            assert_eq!((failure.code.as_str(), failure.http_status), (code, status));
            assert!(failure.message.contains(reason), "{}", failure.message);
            assert_eq!(completed.diagnostics, ["非致命执行诊断"]);
            assert_eq!(completed.verification["diagnostics"][0], "中文回填尚未通过");
            assert!(!failure.next_action.is_empty());
            assert_eq!(completed.next_action, failure.next_action);
            assert_eq!(session.next_action, failure.next_action);
        }
    }
}
