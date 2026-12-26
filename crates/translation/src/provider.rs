//! OpenAI-compatible HTTP APIs for translation and host-owned tool conversations.

use crate::{
    DEFAULT_UNIT_KIND, TokenUsage, TranslationUnit, files::hash_text, storage::TranslationPolicy,
};
use reqwest::{
    StatusCode,
    header::{HeaderMap, HeaderValue},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    fmt,
    io::Write as _,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio_util::sync::CancellationToken;

mod protocol;
#[path = "provider_stream.rs"]
mod stream;
mod translation;

pub use protocol::read_usage;
use protocol::{
    agent_tool_names, chat_messages, read_agent_chat, read_agent_responses, read_chat,
    read_responses, responses_messages, validate_agent_messages,
};

pub mod diagnostic_codes {
    pub const AGENT_TOOL_FORMAT: &str = "agent-tool-format";
    pub const API_JSON_SYNTAX: &str = "api-json-syntax";
    pub const CANCELLED: &str = "cancelled";
    pub const CHAT_CHOICES: &str = "chat-choices";
    pub const CHAT_INCOMPLETE: &str = "chat-incomplete";
    pub const CONFIGURATION: &str = "configuration";
    pub const CONNECTION_TOOL_CALL: &str = "connection-tool-call";
    pub const EMPTY_CONTENT: &str = "empty-content";
    pub const HTTP_ERROR: &str = "http-error";
    pub const MODEL_REFUSAL: &str = "model-refusal";
    pub const NETWORK_ERROR: &str = "network-error";
    pub const NETWORK_INTERRUPTED: &str = "network-interrupted";
    pub const OUTPUT_TOKEN_LIMIT: &str = "output-token-limit";
    pub const REQUEST_SIZE_LIMIT: &str = "request-size-limit";
    pub const REQUEST_TIMEOUT: &str = "request-timeout";
    pub const RESPONSE_SIZE_LIMIT: &str = "response-size-limit";
    pub const RESPONSES_INCOMPLETE: &str = "responses-incomplete";
    pub const RESPONSES_OUTPUT: &str = "responses-output";
    pub const RESPONSES_STATUS: &str = "responses-status";
    pub const STREAM_ERROR: &str = "stream-error";
    pub const STREAM_FORMAT: &str = "stream-format";
    pub const STREAM_INCOMPLETE: &str = "stream-incomplete";
    pub const TOOL_CALL: &str = "tool-call";
    pub const TRANSLATION_JSON_SYNTAX: &str = "translation-json-syntax";
    pub const TRANSLATION_MISSING_IDS: &str = "translation-missing-ids";
    pub const TRANSLATION_UNKNOWN_ID: &str = "translation-unknown-id";
    pub const TRANSLATION_VALUE_TYPE: &str = "translation-value-type";
}

pub const ESTIMATED_BYTES_PER_TOKEN: u64 = 3;
pub const HTTP_REQUEST_TIMEOUT: u16 = StatusCode::REQUEST_TIMEOUT.as_u16();
pub const HTTP_TOO_MANY_REQUESTS: u16 = StatusCode::TOO_MANY_REQUESTS.as_u16();

const HTTP_BAD_REQUEST: u16 = StatusCode::BAD_REQUEST.as_u16();
const HTTP_UNAUTHORIZED: u16 = StatusCode::UNAUTHORIZED.as_u16();
const HTTP_FORBIDDEN: u16 = StatusCode::FORBIDDEN.as_u16();
const HTTP_CONFLICT: u16 = StatusCode::CONFLICT.as_u16();
const HTTP_UNSUPPORTED_MEDIA_TYPE: u16 = StatusCode::UNSUPPORTED_MEDIA_TYPE.as_u16();
const HTTP_UNPROCESSABLE_ENTITY: u16 = StatusCode::UNPROCESSABLE_ENTITY.as_u16();
const HTTP_TOO_EARLY: u16 = 425;
const HTTP_UNAVAILABLE_FOR_LEGAL_REASONS: u16 = StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS.as_u16();
const HTTP_INTERNAL_SERVER_ERROR: u16 = StatusCode::INTERNAL_SERVER_ERROR.as_u16();
const HTTP_NOT_IMPLEMENTED: u16 = StatusCode::NOT_IMPLEMENTED.as_u16();
const HTTP_GATEWAY_TIMEOUT: u16 = StatusCode::GATEWAY_TIMEOUT.as_u16();

const REQUEST_COMPRESSION_MIN_BYTES: usize = 8 * 1024;
const REQUEST_COMPRESSION_MIN_SAVINGS: usize = 1024;
const MAX_COMPRESSION_CACHE_ENTRIES: usize = 256;

const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(180);
const ANALYSIS_FIRST_RESPONSE_TIMEOUT: Duration = Duration::from_secs(180);
const ANALYSIS_STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
const HTTP_POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_RATE_LIMIT_DELAY: Duration = Duration::from_secs(30);
const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const MAX_COMPLETION_TEXT_BYTES: usize = 512 * 1024;
const MAX_TOOL_CALLS: usize = 128;
const MAX_RESPONSE_PREVIEW_CHARS: usize = 4096;
const MAX_REQUEST_ID_LEN: usize = 256;
const MAX_SETTING_IDENTIFIER_LEN: usize = 256;
const REDACTED_MARKER: &str = "[redacted]";
const CHAT_COMPLETIONS_ROUTE: &str = "/chat/completions";
const RESPONSES_ROUTE: &str = "/responses";

type RetryCallback<'a> = &'a (dyn Fn(&ProviderError, u64) + Send + Sync);

#[derive(Clone, Copy)]
enum CompletionMode<'a> {
    Standard,
    Analysis,
    Review(RetryCallback<'a>),
    ConnectionTest,
}

impl CompletionMode<'_> {
    fn streams(self) -> bool {
        matches!(self, Self::Analysis | Self::Review(_))
    }

    fn retries(self, error: &ProviderError) -> bool {
        match error.status_code {
            Some(HTTP_TOO_MANY_REQUESTS | 500..=599) => !matches!(self, Self::ConnectionTest),
            Some(HTTP_REQUEST_TIMEOUT) => matches!(self, Self::Review(_)),
            // A timed-out stream can already have reported billable usage.
            None if error.diagnostic.code == diagnostic_codes::REQUEST_TIMEOUT => {
                matches!(self, Self::Review(_))
                    && error.usage.input_tokens == 0
                    && error.usage.output_tokens == 0
            }
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub enum ApiProtocol {
    #[default]
    ChatCompletions,
    Responses,
}
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub enum TranslationFormat {
    #[default]
    JsonBatch,
    PlainText,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionTestKind {
    Translation,
    Analysis,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderSettings {
    pub endpoint: String,
    pub api_key: String,
    pub model: String,
    #[serde(default)]
    pub protocol: ApiProtocol,
    #[serde(default)]
    pub translation_format: TranslationFormat,
    #[serde(default)]
    pub analysis_reasoning_effort: Option<String>,
    #[serde(default)]
    pub max_concurrency: Option<usize>,
}
impl fmt::Debug for ProviderSettings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProviderSettings")
            .field("model", &self.model)
            .field("protocol", &self.protocol)
            .field("api_key", &REDACTED_MARKER)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderDiagnostic {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_preview: Option<String>,
    #[serde(default)]
    pub response_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}
#[derive(Debug, thiserror::Error)]
#[error("{}", self.describe(&self.message))]
pub struct ProviderError {
    pub message: String,
    pub outcome_unknown: bool,
    pub status_code: Option<u16>,
    pub usage: TokenUsage,
    pub diagnostic: Box<ProviderDiagnostic>,
    pub retry_after: Option<Duration>,
    pub stream_timing: Option<Box<AnalysisStreamTiming>>,
}
impl ProviderError {
    fn new(code: &str, message: &str) -> Self {
        Self {
            message: message.into(),
            outcome_unknown: false,
            status_code: None,
            usage: TokenUsage::default(),
            retry_after: None,
            stream_timing: None,
            diagnostic: Box::new(ProviderDiagnostic {
                code: code.into(),
                detail: None,
                response_preview: None,
                response_truncated: false,
                request_id: None,
            }),
        }
    }
    pub fn is_refusal(&self) -> bool {
        self.diagnostic.code == diagnostic_codes::MODEL_REFUSAL
    }
    pub fn is_cancelled(&self) -> bool {
        self.diagnostic.code == diagnostic_codes::CANCELLED
    }
    pub(crate) fn is_non_retryable_client_error(&self) -> bool {
        matches!(
            self.status_code,
            Some(400..=499)
                if !matches!(
                    self.status_code,
                    Some(
                        HTTP_REQUEST_TIMEOUT
                            | HTTP_CONFLICT
                            | HTTP_TOO_EARLY
                            | HTTP_TOO_MANY_REQUESTS
                    )
                )
        )
    }
    fn transport(cause: reqwest::Error, code: &str, stage: &str, key: &str) -> Self {
        let code = if cause.is_timeout() {
            diagnostic_codes::REQUEST_TIMEOUT
        } else {
            code
        };
        let cause = cause.without_url();
        let mut chain = Vec::new();
        let mut current: Option<&(dyn std::error::Error + 'static)> = Some(&cause);
        while let Some(error) = current {
            let mut reason = error.to_string();
            if let Some(io) = error.downcast_ref::<std::io::Error>() {
                reason = format!("{:?} ({reason})", io.kind());
            }
            if chain.last() != Some(&reason) {
                chain.push(reason);
            }
            current = error.source();
        }
        let mut detail = chain.join(" → ");
        if !key.is_empty() {
            detail = detail.replace(key, REDACTED_MARKER);
        }
        let detail: String = detail
            .chars()
            .filter(|c| !c.is_control())
            .take(1024)
            .collect();
        let mut error = Self::new(code, stage);
        error.diagnostic.detail = Some(detail);
        error.outcome_unknown = true;
        error
    }
    pub(crate) fn is_response_format_error(&self) -> bool {
        self.status_code.is_none()
            && matches!(
                self.diagnostic.code.as_str(),
                diagnostic_codes::API_JSON_SYNTAX
                    | diagnostic_codes::CHAT_CHOICES
                    | diagnostic_codes::RESPONSES_OUTPUT
                    | diagnostic_codes::TRANSLATION_JSON_SYNTAX
                    | diagnostic_codes::TRANSLATION_MISSING_IDS
                    | diagnostic_codes::TRANSLATION_UNKNOWN_ID
                    | diagnostic_codes::TRANSLATION_VALUE_TYPE
            )
    }
    pub fn failure_summary(&self) -> String {
        let summary: String = match self.status_code {
            Some(_) if self.is_refusal() => self.message.clone(),
            Some(HTTP_TOO_MANY_REQUESTS) => "限流或额度限制（HTTP 429）".into(),
            Some(HTTP_UNAUTHORIZED) => "身份验证失败，请检查 API Key（HTTP 401）".into(),
            Some(HTTP_FORBIDDEN) => "没有访问此接口或模型的权限（HTTP 403）".into(),
            Some(status @ (HTTP_REQUEST_TIMEOUT | HTTP_GATEWAY_TIMEOUT)) => {
                format!("服务商响应超时（HTTP {status}）")
            }
            Some(status @ 500..) => format!("服务商异常（HTTP {status}）"),
            Some(status) => format!("请求被拒绝（HTTP {status}）"),
            None => match self.diagnostic.code.as_str() {
                diagnostic_codes::NETWORK_ERROR | diagnostic_codes::NETWORK_INTERRUPTED => {
                    &self.message
                }
                diagnostic_codes::REQUEST_TIMEOUT if self.diagnostic.detail.is_some() => {
                    &self.message
                }
                diagnostic_codes::REQUEST_TIMEOUT => "请求超时",
                diagnostic_codes::STREAM_INCOMPLETE => "流式响应提前结束，缺少终止事件",
                diagnostic_codes::STREAM_FORMAT => "流式响应格式无效",
                diagnostic_codes::STREAM_ERROR => "服务商返回流式错误",
                diagnostic_codes::OUTPUT_TOKEN_LIMIT => {
                    "模型输出达到长度上限，结果被截断，可减少每批文本数"
                }
                diagnostic_codes::TRANSLATION_MISSING_IDS => "返回格式不正确：遗漏了部分文本",
                diagnostic_codes::TRANSLATION_UNKNOWN_ID => "返回格式不正确：文本 ID 与请求不符",
                diagnostic_codes::TRANSLATION_VALUE_TYPE => "返回格式不正确：译文不是文本",
                diagnostic_codes::EMPTY_CONTENT => "模型返回了空内容",
                diagnostic_codes::CHAT_CHOICES
                | diagnostic_codes::RESPONSES_STATUS
                | diagnostic_codes::RESPONSES_OUTPUT => &self.message,
                diagnostic_codes::TOOL_CALL | diagnostic_codes::AGENT_TOOL_FORMAT => {
                    "工具调用格式不正确，请检查模型及接口是否支持工具调用"
                }
                diagnostic_codes::MODEL_REFUSAL => "模型拒绝处理这批内容（服务商内容限制）",
                diagnostic_codes::CHAT_INCOMPLETE | diagnostic_codes::RESPONSES_INCOMPLETE => {
                    "模型未返回完整结果"
                }
                diagnostic_codes::REQUEST_SIZE_LIMIT => "请求内容过大，可减少每批文本数",
                diagnostic_codes::RESPONSE_SIZE_LIMIT => "返回内容超过大小限制",
                diagnostic_codes::CANCELLED => "任务已取消",
                diagnostic_codes::CONFIGURATION => "API 配置无效",
                _ => "返回格式不正确",
            }
            .into(),
        };
        self.describe(&summary)
    }
    fn describe(&self, summary: &str) -> String {
        match &self.diagnostic.detail {
            Some(detail) => format!("{}，{detail}", summary.trim_end_matches('。')),
            None => summary.to_owned(),
        }
    }
    fn with_usage(mut self, usage: &TokenUsage) -> Self {
        self.usage = usage.clone();
        self
    }
    fn preview(mut self, text: &str, key: &str) -> Self {
        let safe = if key.is_empty() {
            text.to_owned()
        } else {
            text.replace(key, REDACTED_MARKER)
        };
        self.diagnostic.response_truncated = safe.chars().count() > MAX_RESPONSE_PREVIEW_CHARS;
        self.diagnostic.response_preview =
            Some(safe.chars().take(MAX_RESPONSE_PREVIEW_CHARS).collect());
        self
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}
#[derive(Clone, Debug)]
pub struct Completion {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub usage: TokenUsage,
    pub request_id: Option<String>,
    pub output_items: Vec<Value>,
    pub provider_data: Option<Value>,
    pub stream_timing: Option<AnalysisStreamTiming>,
}

/// Observed network timing for the last HTTP attempt, independent of queue/retry waits.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalysisStreamTiming {
    pub first_response_ms: Option<u64>,
    pub maximum_idle_ms: Option<u64>,
    pub stream_duration_ms: Option<u64>,
    pub timeout_stage: Option<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ignored_events: Vec<String>,
}
impl AnalysisStreamTiming {
    pub const TIMEOUT_STAGE_FIRST_RESPONSE: &str = "first-response";
    pub const TIMEOUT_STAGE_STREAM_IDLE: &str = "stream-idle";
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SpeakerSample {
    pub name: String,
    pub count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub samples: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedTerm {
    pub source: String,
    pub target: String,
    #[serde(default)]
    pub category: String,
}

#[derive(Clone, Debug, Default)]
pub struct TerminologyExtractionResult {
    pub entries: Vec<ExtractedTerm>,
    pub usage: TokenUsage,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranslationResponse {
    pub translations: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub refused_ids: BTreeSet<String>,
    pub usage: TokenUsage,
    pub provider_request_id: Option<String>,
}

#[derive(Clone)]
pub struct OpenAiProvider {
    settings: ProviderSettings,
    client: reqwest::Client,
    request_timeout: Duration,
    endpoint: reqwest::Url,
    identity: String,
    account_limiter: Arc<AccountLimiter>,
    display_name: String,
    request_count: Arc<AtomicU64>,
    metrics: Arc<Mutex<RequestMetrics>>,
    analysis_first_response_timeout: Duration,
    analysis_stream_idle_timeout: Duration,
    compress_loopback: bool,
}

/// Observed usage belongs to HTTP attempts, including responses rejected by the caller.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RequestMetrics {
    pub requests: u64,
    pub failed_requests: u64,
    pub usage_requests: u64,
    pub cache_requests: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    pub cache_input_tokens: u64,
    pub api_ms: u64,
    pub waiting_ms: u64,
}

fn milliseconds(duration: Duration) -> u64 {
    duration.as_millis().min(u128::from(u64::MAX)) as u64
}
fn shared_http_client() -> Result<reqwest::Client, ProviderError> {
    static CLIENT: std::sync::OnceLock<Result<reqwest::Client, String>> =
        std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            let mut headers = HeaderMap::new();
            headers.insert("originator", HeaderValue::from_static("gamel10n"));
            reqwest::Client::builder()
                .default_headers(headers)
                .user_agent(concat!("GameL10n/", env!("CARGO_PKG_VERSION")))
                .pool_idle_timeout(HTTP_POOL_IDLE_TIMEOUT)
                .build()
                .map_err(|error| error.to_string())
        })
        .clone()
        .map_err(|_| ProviderError::new("http-client", "无法初始化 HTTP 客户端。"))
}

#[derive(Default)]
struct LimiterState {
    active: usize,
    cooldown_until: Option<std::time::Instant>,
}

#[derive(Default)]
struct AccountLimiter {
    state: Mutex<LimiterState>,
    changed: tokio::sync::Notify,
}

struct AccountPermit {
    limiter: Arc<AccountLimiter>,
}

impl Drop for AccountPermit {
    fn drop(&mut self) {
        {
            let mut state = self
                .limiter
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            state.active = state.active.saturating_sub(1);
        }
        self.limiter.changed.notify_waiters();
    }
}

impl AccountLimiter {
    fn remaining_cooldown(&self) -> Option<Duration> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let deadline = state.cooldown_until?;
        let now = std::time::Instant::now();
        if deadline > now {
            Some(deadline.duration_since(now))
        } else {
            state.cooldown_until = None;
            None
        }
    }

    fn record_rate_limit(&self, delay: Duration) {
        if delay.is_zero() {
            return;
        }
        let deadline = std::time::Instant::now() + delay.min(MAX_RATE_LIMIT_DELAY);
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state
            .cooldown_until
            .is_none_or(|existing| deadline > existing)
        {
            state.cooldown_until = Some(deadline);
        }
    }

    async fn acquire(
        self: &Arc<Self>,
        limit: usize,
        cancellation: &CancellationToken,
        metrics: &Mutex<RequestMetrics>,
    ) -> Result<AccountPermit, ProviderError> {
        loop {
            if cancellation.is_cancelled() {
                return Err(ProviderError::new(
                    diagnostic_codes::CANCELLED,
                    "任务已取消。",
                ));
            }
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let sleep_for = {
                let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
                let now = std::time::Instant::now();
                if let Some(deadline) = state.cooldown_until.filter(|deadline| *deadline > now) {
                    Some(deadline.duration_since(now))
                } else if state.active < limit {
                    state.active += 1;
                    return Ok(AccountPermit {
                        limiter: Arc::clone(self),
                    });
                } else {
                    None
                }
            };
            let waiting = std::time::Instant::now();
            let cancelled = if let Some(delay) = sleep_for {
                tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => true,
                    _ = tokio::time::sleep(delay) => false,
                }
            } else {
                tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => true,
                    _ = notified => false,
                }
            };
            metrics
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .waiting_ms += milliseconds(waiting.elapsed());
            if cancelled {
                return Err(ProviderError::new(
                    diagnostic_codes::CANCELLED,
                    "任务已取消。",
                ));
            }
        }
    }
}

static ACCOUNT_SLOTS: LazyLock<Mutex<HashMap<String, Arc<AccountLimiter>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RequestCompressionSupport {
    Unknown,
    Supported,
    Unsupported,
}

#[derive(Default)]
struct RequestCompressionCache {
    entries: HashMap<String, RequestCompressionSupport>,
    order: VecDeque<String>,
}

impl RequestCompressionCache {
    fn get(&self, endpoint: &str) -> RequestCompressionSupport {
        self.entries
            .get(endpoint)
            .copied()
            .unwrap_or(RequestCompressionSupport::Unknown)
    }

    fn record(&mut self, endpoint: &str, support: RequestCompressionSupport) {
        if support == RequestCompressionSupport::Unknown {
            return;
        }
        if let Some(existing) = self.entries.get_mut(endpoint) {
            *existing = support;
            return;
        }
        while self.entries.len() >= MAX_COMPRESSION_CACHE_ENTRIES {
            let Some(oldest) = self.order.pop_front() else {
                self.entries.clear();
                break;
            };
            self.entries.remove(&oldest);
        }
        let key = endpoint.to_owned();
        self.order.push_back(key.clone());
        self.entries.insert(key, support);
    }
}

static REQUEST_COMPRESSION_SUPPORT: LazyLock<Mutex<RequestCompressionCache>> =
    LazyLock::new(|| Mutex::new(RequestCompressionCache::default()));

fn is_loopback_endpoint(endpoint: &reqwest::Url) -> bool {
    let Some(host) = endpoint.host_str() else {
        return false;
    };
    if host.trim_end_matches('.').eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.trim_matches(['[', ']'])
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

#[derive(Clone, Copy)]
struct RequestContext<'a> {
    tools: Option<&'a [Value]>,
    known_tool_names: Option<&'a HashSet<String>>,
    cancellation: &'a CancellationToken,
    mode: CompletionMode<'a>,
}

fn compress_request_body(payload: &[u8]) -> Option<Vec<u8>> {
    if payload.len() < REQUEST_COMPRESSION_MIN_BYTES {
        return None;
    }
    let mut encoder = flate2::write::GzEncoder::new(
        Vec::with_capacity(payload.len() / 2),
        flate2::Compression::default(),
    );
    encoder.write_all(payload).ok()?;
    let compressed = encoder.finish().ok()?;
    let saved = payload.len().saturating_sub(compressed.len());
    (saved >= REQUEST_COMPRESSION_MIN_SAVINGS
        && compressed.len().saturating_mul(10) < payload.len().saturating_mul(9))
    .then_some(compressed)
}

fn is_request_compression_rejection(error: &ProviderError) -> bool {
    error.diagnostic.code == diagnostic_codes::HTTP_ERROR
        && matches!(
            error.status_code,
            Some(
                HTTP_BAD_REQUEST
                    | HTTP_UNSUPPORTED_MEDIA_TYPE
                    | HTTP_UNPROCESSABLE_ENTITY
                    | HTTP_NOT_IMPLEMENTED
            )
        )
}

fn is_explicit_compression_rejection(error: &ProviderError) -> bool {
    error.diagnostic.code == diagnostic_codes::HTTP_ERROR
        && matches!(
            error.status_code,
            Some(HTTP_UNSUPPORTED_MEDIA_TYPE | HTTP_NOT_IMPLEMENTED)
        )
}

impl OpenAiProvider {
    pub const DEFAULT_MAX_CONCURRENCY: usize = 1;
    pub const MAX_CONCURRENCY: usize = 32;

    pub fn new(settings: ProviderSettings) -> Result<Self, ProviderError> {
        let max_concurrency = settings
            .max_concurrency
            .unwrap_or(Self::DEFAULT_MAX_CONCURRENCY);
        if !(1..=Self::MAX_CONCURRENCY).contains(&max_concurrency) {
            return Err(ProviderError::new(
                diagnostic_codes::CONFIGURATION,
                &format!("API 最大并行请求数应为 1–{}。", Self::MAX_CONCURRENCY),
            ));
        }
        let mut endpoint = reqwest::Url::parse(&settings.endpoint).map_err(|_| {
            ProviderError::new(
                diagnostic_codes::CONFIGURATION,
                "API 地址必须是完整 HTTP(S) 地址。",
            )
        })?;
        if !matches!(endpoint.scheme(), "http" | "https")
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
        {
            return Err(ProviderError::new(
                diagnostic_codes::CONFIGURATION,
                "API 地址不能包含认证信息、查询参数或片段。",
            ));
        }
        if settings.model.trim().is_empty()
            || settings.model.len() > MAX_SETTING_IDENTIFIER_LEN
            || settings.model.chars().any(char::is_control)
            || settings
                .api_key
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(ProviderError::new(
                diagnostic_codes::CONFIGURATION,
                "模型标识或 API 密钥格式无效。",
            ));
        }
        if settings
            .analysis_reasoning_effort
            .as_deref()
            .is_some_and(|effort| {
                effort.trim().is_empty()
                    || effort.len() > MAX_SETTING_IDENTIFIER_LEN
                    || effort.chars().any(char::is_control)
            })
        {
            return Err(ProviderError::new(
                diagnostic_codes::CONFIGURATION,
                "分析思考等级无效。",
            ));
        }
        let (route, other) = match settings.protocol {
            ApiProtocol::ChatCompletions => (CHAT_COMPLETIONS_ROUTE, RESPONSES_ROUTE),
            ApiProtocol::Responses => (RESPONSES_ROUTE, CHAT_COMPLETIONS_ROUTE),
        };
        let base = endpoint.path().trim_end_matches('/');
        if base.to_ascii_lowercase().ends_with(other) {
            return Err(ProviderError::new(
                diagnostic_codes::CONFIGURATION,
                "API 地址与所选协议不一致。",
            ));
        }
        if !base.to_ascii_lowercase().ends_with(route) {
            endpoint.set_path(&format!("{base}{route}"));
        }
        let identity = format!(
            "openai-compatible:{}",
            hash_text(&format!(
                "{}\n{}\n{:?}{}",
                endpoint,
                settings.model,
                settings.protocol,
                if settings.translation_format == TranslationFormat::PlainText {
                    "\nplain-text-v1"
                } else {
                    ""
                }
            ))
        );
        let client = shared_http_client()?;
        let account_key = hash_text(&format!(
            "{}\n{}\n{}",
            endpoint.origin().ascii_serialization(),
            settings.model,
            settings.api_key
        ));
        let account_limiter = {
            let mut slots = ACCOUNT_SLOTS
                .lock()
                .map_err(|_| ProviderError::new("scheduler", "API 请求调度器不可用。"))?;
            slots.retain(|_, limiter| {
                Arc::strong_count(limiter) > 1 || limiter.remaining_cooldown().is_some()
            });
            Arc::clone(slots.entry(account_key).or_default())
        };
        let display_name = settings.model.clone();
        Ok(Self {
            settings,
            client,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            endpoint,
            identity,
            account_limiter,
            display_name,
            request_count: Arc::new(AtomicU64::new(0)),
            metrics: Arc::new(Mutex::new(RequestMetrics::default())),
            analysis_first_response_timeout: ANALYSIS_FIRST_RESPONSE_TIMEOUT,
            analysis_stream_idle_timeout: ANALYSIS_STREAM_IDLE_TIMEOUT,
            compress_loopback: false,
        })
    }
    pub fn max_concurrency(&self) -> usize {
        self.settings
            .max_concurrency
            .unwrap_or(Self::DEFAULT_MAX_CONCURRENCY)
    }
    pub fn identity(&self) -> &str {
        &self.identity
    }
    /// HTTP attempts by this provider and its clones, including retries.
    pub fn request_count(&self) -> u64 {
        self.request_count.load(Ordering::Relaxed)
    }
    pub fn request_metrics(&self) -> RequestMetrics {
        let mut metrics = self
            .metrics
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        metrics.requests = self.request_count();
        metrics
    }
    pub fn model(&self) -> &str {
        &self.settings.model
    }
    pub fn analysis_reasoning_effort(&self) -> Option<&str> {
        self.settings.analysis_reasoning_effort.as_deref()
    }
    /// Deadline until the first nonempty response body bytes, excluding queue/retry waits.
    pub fn analysis_first_response_timeout(&self) -> Duration {
        self.analysis_first_response_timeout
    }
    /// Maximum gap between response body bytes after the first bytes arrive.
    pub fn analysis_stream_idle_timeout(&self) -> Duration {
        self.analysis_stream_idle_timeout
    }
    pub fn display_name(&self) -> &str {
        &self.display_name
    }
    pub fn with_display_name(mut self, name: String) -> Self {
        if !name.trim().is_empty() {
            self.display_name = name;
        }
        self
    }
    pub fn maximum_batch_size(&self) -> usize {
        if self.settings.translation_format == TranslationFormat::PlainText {
            1
        } else {
            256
        }
    }
    pub fn translation_format(&self) -> TranslationFormat {
        self.settings.translation_format
    }

    pub(crate) fn unusable_batch_output(&self, error: &ProviderError) -> bool {
        self.settings.translation_format == TranslationFormat::JsonBatch
            && (error.is_response_format_error()
                || matches!(
                    error.diagnostic.code.as_str(),
                    diagnostic_codes::EMPTY_CONTENT
                        | diagnostic_codes::OUTPUT_TOKEN_LIMIT
                        | diagnostic_codes::CHAT_INCOMPLETE
                        | diagnostic_codes::RESPONSES_INCOMPLETE
                        | diagnostic_codes::TOOL_CALL
                        | diagnostic_codes::RESPONSE_SIZE_LIMIT
                ))
    }

    /// Messages use Chat Completions wire objects, including assistant tool calls and tool replies.
    /// Responses conversion retains function call IDs and reasoning items supplied by the host.
    pub async fn complete(
        &self,
        messages: &[Value],
        tools: Option<&[Value]>,
        maximum_output_tokens: u32,
        cancellation: &CancellationToken,
    ) -> Result<Completion, ProviderError> {
        let known = tools
            .map(|tools| agent_tool_names(tools, &[]))
            .transpose()?;
        self.complete_with_known_tools(
            messages,
            tools,
            known.as_ref(),
            Some(maximum_output_tokens),
            cancellation,
            CompletionMode::Standard,
        )
        .await
    }

    /// Streams a text-only analysis with the same model settings as an adaptation turn.
    pub async fn complete_analysis_text(
        &self,
        messages: &[Value],
        maximum_output_tokens: u32,
        cancellation: &CancellationToken,
    ) -> Result<Completion, ProviderError> {
        // Keep analysis response validation and reject any unsolicited tool calls.
        self.complete_with_known_tools(
            messages,
            None,
            Some(&HashSet::new()),
            Some(maximum_output_tokens),
            cancellation,
            CompletionMode::Analysis,
        )
        .await
    }

    /// Completes an adaptation turn, accepting historical calls from the full tool catalog.
    /// The leading system message supplies the agent instructions for either protocol.
    pub async fn complete_agent(
        &self,
        messages: &[Value],
        tools: &[Value],
        known_tool_names: &[String],
        maximum_output_tokens: u32,
        cancellation: &CancellationToken,
    ) -> Result<Completion, ProviderError> {
        self.complete_tool_turn(
            messages,
            tools,
            agent_tool_names(tools, known_tool_names)?,
            maximum_output_tokens,
            cancellation,
            CompletionMode::Analysis,
        )
        .await
    }

    /// Streams a review turn and reports retries before waiting to send it again.
    pub async fn complete_review(
        &self,
        messages: &[Value],
        tools: &[Value],
        maximum_output_tokens: u32,
        cancellation: &CancellationToken,
        on_retry: RetryCallback<'_>,
    ) -> Result<Completion, ProviderError> {
        self.complete_tool_turn(
            messages,
            tools,
            agent_tool_names(tools, &[])?,
            maximum_output_tokens,
            cancellation,
            CompletionMode::Review(on_retry),
        )
        .await
    }

    async fn complete_tool_turn(
        &self,
        messages: &[Value],
        tools: &[Value],
        known: HashSet<String>,
        maximum_output_tokens: u32,
        cancellation: &CancellationToken,
        mode: CompletionMode<'_>,
    ) -> Result<Completion, ProviderError> {
        self.complete_with_known_tools(
            messages,
            Some(tools),
            Some(&known),
            Some(maximum_output_tokens),
            cancellation,
            mode,
        )
        .await
    }

    async fn complete_with_known_tools(
        &self,
        messages: &[Value],
        tools: Option<&[Value]>,
        known_tool_names: Option<&HashSet<String>>,
        maximum_output_tokens: Option<u32>,
        cancellation: &CancellationToken,
        mode: CompletionMode<'_>,
    ) -> Result<Completion, ProviderError> {
        let chat;
        let messages = if self.settings.protocol == ApiProtocol::ChatCompletions {
            chat = chat_messages(messages);
            &chat[..]
        } else {
            messages
        };
        if mode.streams()
            && let Some(known) = known_tool_names
        {
            validate_agent_messages(
                messages,
                self.settings.protocol,
                known,
                maximum_output_tokens.unwrap_or(0),
            )?;
        }
        let context = RequestContext {
            tools,
            known_tool_names,
            cancellation,
            mode,
        };
        let mut retries = 0;
        let mut fallback_after_compressed_500 = false;
        loop {
            let account_permit = self
                .account_limiter
                .acquire(self.max_concurrency(), cancellation, &self.metrics)
                .await?;
            let (result, sent_compressed_while_unknown) = self
                .complete_once(
                    messages,
                    maximum_output_tokens,
                    context,
                    !fallback_after_compressed_500,
                )
                .await;
            let error = match result {
                Ok(completion) => {
                    if fallback_after_compressed_500 {
                        self.record_request_compression_support(
                            RequestCompressionSupport::Unsupported,
                        );
                    }
                    return Ok(completion);
                }
                Err(error) => error,
            };
            if sent_compressed_while_unknown
                && error.diagnostic.code == diagnostic_codes::HTTP_ERROR
                && error.status_code == Some(HTTP_INTERNAL_SERVER_ERROR)
            {
                fallback_after_compressed_500 = true;
            }
            let delay = error
                .retry_after
                .unwrap_or(Duration::from_secs(retries + 1));
            if error.status_code == Some(HTTP_TOO_MANY_REQUESTS) {
                self.account_limiter.record_rate_limit(delay);
            }
            drop(account_permit);
            // Translation batches have their own retries and journal in the executor.
            if tools.is_none() || retries >= 2 || !mode.retries(&error) {
                return Err(error);
            }
            retries += 1;
            if let CompletionMode::Review(on_retry) = mode {
                on_retry(&error, retries);
            }
            let waiting = std::time::Instant::now();
            let cancelled = tokio::select! {biased;_=cancellation.cancelled()=>true,_=tokio::time::sleep(delay)=>false};
            self.metrics
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .waiting_ms += milliseconds(waiting.elapsed());
            if cancelled {
                return Err(ProviderError::new(
                    diagnostic_codes::CANCELLED,
                    "任务已取消。",
                ));
            }
        }
    }

    fn encode_request(
        &self,
        messages: &[Value],
        tools: Option<&[Value]>,
        maximum_output_tokens: Option<u32>,
        mode: CompletionMode<'_>,
    ) -> Result<Vec<u8>, ProviderError> {
        #[derive(Serialize)]
        struct Request<'a> {
            model: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            messages: Option<&'a [Value]>,
            #[serde(flatten)]
            options: Value,
        }

        let stream = mode.streams();
        let analysis = !matches!(mode, CompletionMode::Standard) || tools.is_some();
        let (messages, mut options) = match self.settings.protocol {
            ApiProtocol::ChatCompletions => {
                let mut options = json!({"stream":stream});
                let plain_text =
                    !analysis && self.settings.translation_format == TranslationFormat::PlainText;
                if let Some(limit) = maximum_output_tokens {
                    let field = if plain_text {
                        "max_tokens"
                    } else {
                        "max_completion_tokens"
                    };
                    options[field] = json!(limit);
                }
                if plain_text {
                    options["temperature"] = json!(0.2);
                }
                (Some(messages), options)
            }
            ApiProtocol::Responses => {
                let mut options = json!({"store":false,"stream":stream});
                if let Some(limit) = maximum_output_tokens {
                    options["max_output_tokens"] = json!(limit);
                }
                let input = if analysis {
                    let (instructions, history): (Vec<_>, Vec<_>) = messages
                        .iter()
                        .partition(|message| message["role"] == "system");
                    if !instructions.is_empty() {
                        options["instructions"] = Value::String(
                            instructions
                                .iter()
                                .filter_map(|message| message["content"].as_str())
                                .collect::<Vec<_>>()
                                .join("\n\n"),
                        );
                    }
                    responses_messages(history)
                } else {
                    responses_messages(messages)
                };
                options["input"] = Value::Array(input);
                (None, options)
            }
        };
        if let Some(tools) = tools {
            options["tools"] = Value::Array(
                tools
                    .iter()
                    .map(|tool| {
                        let mut function = tool.get("function").unwrap_or(tool).clone();
                        function["strict"] = json!(false);
                        if self.settings.protocol == ApiProtocol::Responses {
                            function["type"] = json!("function");
                            function
                        } else {
                            let mut tool = json!({"type":"function"});
                            tool["function"] = function;
                            tool
                        }
                    })
                    .collect(),
            );
            options["tool_choice"] = json!("auto");
            options["parallel_tool_calls"] = json!(true);
            if self.settings.protocol == ApiProtocol::Responses {
                options["include"] = json!(["reasoning.encrypted_content"]);
            }
        }
        if analysis && let Some(effort) = &self.settings.analysis_reasoning_effort {
            if self.settings.protocol == ApiProtocol::Responses {
                options["reasoning"] = json!({"effort":effort});
            } else {
                options["reasoning_effort"] = json!(effort);
            }
        }
        if stream && self.settings.protocol == ApiProtocol::ChatCompletions {
            options["stream_options"] = json!({"include_usage":true});
        }
        let payload = serde_json::to_vec(&Request {
            model: &self.settings.model,
            messages,
            options,
        })
        .map_err(|_| ProviderError::new("request-json", "无法编码 API 请求。"))?;
        let limit = if tools.is_some() {
            4 * 1024 * 1024
        } else {
            256 * 1024
        };
        if payload.len() > limit {
            return Err(ProviderError::new(
                diagnostic_codes::REQUEST_SIZE_LIMIT,
                "API 请求超过大小限制。",
            ));
        }
        Ok(payload)
    }

    fn request_compression_support(&self) -> RequestCompressionSupport {
        REQUEST_COMPRESSION_SUPPORT
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(self.endpoint.as_str())
    }

    fn record_request_compression_support(&self, support: RequestCompressionSupport) {
        REQUEST_COMPRESSION_SUPPORT
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .record(self.endpoint.as_str(), support);
    }

    fn can_compress_request(&self, allow_compression: bool) -> bool {
        allow_compression && (self.compress_loopback || !is_loopback_endpoint(&self.endpoint))
    }

    async fn complete_once(
        &self,
        messages: &[Value],
        maximum_output_tokens: Option<u32>,
        context: RequestContext<'_>,
        allow_compression: bool,
    ) -> (Result<Completion, ProviderError>, bool) {
        let payload =
            match self.encode_request(messages, context.tools, maximum_output_tokens, context.mode)
            {
                Ok(payload) => payload,
                Err(error) => return (Err(error), false),
            };
        let payload_len = payload.len();
        let support = if self.can_compress_request(allow_compression) {
            self.request_compression_support()
        } else {
            RequestCompressionSupport::Unsupported
        };
        let compressed = if support != RequestCompressionSupport::Unsupported {
            compress_request_body(&payload)
        } else {
            None
        };
        let Some(compressed) = compressed else {
            return (
                self.send_once(payload, false, payload_len, context).await,
                false,
            );
        };
        if support == RequestCompressionSupport::Supported {
            drop(payload);
            return (
                self.send_once(compressed, true, payload_len, context).await,
                false,
            );
        }
        // Keep the uncompressed payload while endpoint gzip support is unconfirmed.
        let first_result = self
            .send_once(compressed, true, payload_len, context)
            .await;
        let first_error = match first_result {
            Ok(completion) => {
                self.record_request_compression_support(RequestCompressionSupport::Supported);
                return (Ok(completion), false);
            }
            Err(error) if error.diagnostic.code == diagnostic_codes::MODEL_REFUSAL => {
                self.record_request_compression_support(RequestCompressionSupport::Supported);
                return (Err(error), false);
            }
            Err(error) => error,
        };
        if !is_request_compression_rejection(&first_error) {
            return (Err(first_error), true);
        }
        if context.cancellation.is_cancelled() {
            return (
                Err(ProviderError::new(
                    diagnostic_codes::CANCELLED,
                    "任务已取消。",
                )),
                false,
            );
        }
        let fallback_result = self
            .send_once(payload, false, payload_len, context)
            .await;
        let proved_unsupported = is_explicit_compression_rejection(&first_error)
            || match &fallback_result {
                Ok(_) => true,
                Err(error) => {
                    error.diagnostic.code == diagnostic_codes::MODEL_REFUSAL
                        || (error.diagnostic.code == diagnostic_codes::HTTP_ERROR
                            && error.status_code != first_error.status_code)
                }
            };
        if proved_unsupported {
            self.record_request_compression_support(RequestCompressionSupport::Unsupported);
        }
        (fallback_result, false)
    }

    async fn send_once(
        &self,
        body: Vec<u8>,
        compressed: bool,
        payload_len: usize,
        context: RequestContext<'_>,
    ) -> Result<Completion, ProviderError> {
        let mut request = self
            .client
            .post(self.endpoint.clone())
            .header(reqwest::header::CONTENT_TYPE, "application/json");
        if compressed {
            request = request.header(reqwest::header::CONTENT_ENCODING, "gzip");
        }
        request = request.body(body);
        if !context.mode.streams() {
            request = request.timeout(self.request_timeout);
        }
        if !self.settings.api_key.is_empty() {
            request = request.bearer_auth(&self.settings.api_key);
        }
        let started = std::time::Instant::now();
        let mut attempted = false;
        let mut result = if context.mode.streams() {
            self.receive_agent_stream(
                request,
                payload_len,
                context.known_tool_names,
                context.cancellation,
                &mut attempted,
            )
            .await
        } else {
            self.receive_completion(
                request,
                payload_len,
                context.known_tool_names,
                context.cancellation,
                &mut attempted,
            )
            .await
        };
        if attempted {
            // Once send() has started, cancelling a batch cannot rule out provider charges.
            if context.tools.is_none()
                && let Err(error) = &mut result
                && error.is_cancelled()
            {
                error.outcome_unknown = true;
            }
            let mut metrics = self
                .metrics
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            metrics.api_ms = metrics
                .api_ms
                .saturating_add(milliseconds(started.elapsed()));
            metrics.failed_requests += u64::from(result.is_err());
        }
        result
    }
    async fn receive_completion(
        &self,
        request: reqwest::RequestBuilder,
        payload_len: usize,
        known_tool_names: Option<&HashSet<String>>,
        cancellation: &CancellationToken,
        attempted: &mut bool,
    ) -> Result<Completion, ProviderError> {
        let response = tokio::select! {
            biased;
            _=cancellation.cancelled()=>return Err(ProviderError::new(diagnostic_codes::CANCELLED,"任务已取消。")),
            result=async {
                self.request_count.fetch_add(1, Ordering::Relaxed);
                *attempted = true;
                request.send().await
            }=>result.map_err(|error| ProviderError::transport(error,diagnostic_codes::NETWORK_ERROR,"发送 API 请求或等待响应头失败",&self.settings.api_key))?,
        };
        let status = response.status();
        if !status.is_success() {
            let mut error = ProviderError::new(
                diagnostic_codes::HTTP_ERROR,
                &format!("API 请求失败（HTTP {}）。", status.as_u16()),
            );
            error.status_code = Some(status.as_u16());
            error.outcome_unknown = status.is_server_error();
            error.retry_after = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(retry_after);
            if known_tool_names.is_none()
                && self.settings.translation_format == TranslationFormat::JsonBatch
                && matches!(
                    status.as_u16(),
                    HTTP_BAD_REQUEST
                        | HTTP_FORBIDDEN
                        | HTTP_UNPROCESSABLE_ENTITY
                        | HTTP_UNAVAILABLE_FOR_LEGAL_REASONS
                )
                && tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => return Err(ProviderError::new(diagnostic_codes::CANCELLED, "任务已取消。")),
                    blocked = content_filter_error_body(response) => blocked,
                }
            {
                error.diagnostic.code = diagnostic_codes::MODEL_REFUSAL.into();
                error.message = format!("服务商内容过滤拒绝了这批文本（HTTP {}）", status.as_u16());
            }
            return Err(error);
        }
        if response
            .content_length()
            .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
        {
            return Err(ProviderError::new(
                diagnostic_codes::RESPONSE_SIZE_LIMIT,
                "API 响应超过大小限制。",
            ));
        }
        let mut response = response;
        let mut bytes = Vec::new();
        loop {
            let chunk = tokio::select! {
                biased;
                _=cancellation.cancelled()=>return Err(ProviderError::new(diagnostic_codes::CANCELLED,"任务已取消。")),
                result=response.chunk()=>result.map_err(|error| ProviderError::transport(error,diagnostic_codes::NETWORK_INTERRUPTED,"读取 HTTP 响应体失败",&self.settings.api_key))?,
            };
            let Some(chunk) = chunk else {
                break;
            };
            if bytes.len() + chunk.len() > MAX_RESPONSE_BYTES {
                return Err(ProviderError::new(
                    diagnostic_codes::RESPONSE_SIZE_LIMIT,
                    "API 响应超过大小限制。",
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        let root: Value = serde_json::from_slice(&bytes).map_err(|_| {
            ProviderError::new(diagnostic_codes::API_JSON_SYNTAX, "API 响应不是有效 JSON。")
        })?;
        self.completion_from_root(&root, payload_len, bytes.len(), known_tool_names)
    }

    fn record_usage(&self, usage: &TokenUsage) {
        if !usage.estimated {
            let mut metrics = self
                .metrics
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            metrics.usage_requests += 1;
            metrics.input_tokens = metrics.input_tokens.saturating_add(usage.input_tokens);
            metrics.output_tokens = metrics.output_tokens.saturating_add(usage.output_tokens);
            if let Some(cached) = usage.cached_tokens {
                metrics.cache_requests += 1;
                metrics.cached_tokens = metrics.cached_tokens.saturating_add(cached);
                metrics.cache_input_tokens = metrics
                    .cache_input_tokens
                    .saturating_add(usage.input_tokens);
            }
        }
    }

    fn completion_from_root(
        &self,
        root: &Value,
        payload_len: usize,
        output_len: usize,
        known_tool_names: Option<&HashSet<String>>,
    ) -> Result<Completion, ProviderError> {
        let usage = read_usage(root, self.settings.protocol, payload_len, output_len);
        self.record_usage(&usage);
        let request_id = root
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| {
                id.len() <= MAX_REQUEST_ID_LEN
                    && !id.chars().any(char::is_control)
                    && (self.settings.api_key.is_empty() || !id.contains(&self.settings.api_key))
            })
            .map(str::to_owned);
        let mut completion = match (self.settings.protocol, known_tool_names) {
            (ApiProtocol::ChatCompletions, Some(names)) => read_agent_chat(root, &usage, names),
            (ApiProtocol::Responses, Some(names)) => read_agent_responses(root, &usage, names),
            (ApiProtocol::ChatCompletions, None) => read_chat(root, &usage),
            (ApiProtocol::Responses, None) => read_responses(root, &usage),
        }
        .map_err(|mut error| {
            error.diagnostic.request_id = request_id.clone();
            if let Some(preview) = error.diagnostic.response_preview.take() {
                error = error.preview(&preview, &self.settings.api_key);
            }
            error
        })?;
        if completion.text.len() > MAX_COMPLETION_TEXT_BYTES {
            return Err(ProviderError::new(
                diagnostic_codes::RESPONSE_SIZE_LIMIT,
                "模型文本超过大小限制。",
            )
            .with_usage(&completion.usage));
        }
        completion.request_id = request_id;
        Ok(completion)
    }

    /// Sends one fixed test request without game content, tools execution or retries.
    pub async fn test_connection(
        &self,
        kind: ConnectionTestKind,
        cancellation: &CancellationToken,
    ) -> Result<(), ProviderError> {
        if kind == ConnectionTestKind::Translation {
            let unit = TranslationUnit {
                id: "connection-test".into(),
                resource_path: "connection-test".into(),
                locator: "0".into(),
                source_text: "Hello.".into(),
                context: String::new(),
                speaker: None,
                kind: DEFAULT_UNIT_KIND.into(),
                protected_tokens: None,
                shared_text_group: None,
            };
            let response = self
                .translate_with_limit(
                    &[unit],
                    &TranslationPolicy::default().prepare(1),
                    &BTreeMap::new(),
                    cancellation,
                    Some(512),
                )
                .await?;
            if !response.refused_ids.is_empty() {
                return Err(ProviderError::new(
                    diagnostic_codes::MODEL_REFUSAL,
                    "模型拒绝翻译测试文本。",
                )
                .with_usage(&response.usage));
            }
            return Ok(());
        }
        let tools = [json!({"type":"function","function":{
            "name":"connection_check", "description":"Checks the model connection without executing actions.",
            "parameters":{"type":"object","properties":{"value":{"type":"string","enum":["ok"]}},"required":["value"],"additionalProperties":false}
        }})];
        let known = agent_tool_names(&tools, &[])?;
        let completion = self.complete_with_known_tools(
            &[json!({"role":"user","content":"Call connection_check exactly once with value set to ok. Do not answer with text."})],
            Some(&tools), Some(&known), Some(1024), cancellation, CompletionMode::ConnectionTest,
        ).await?;
        if completion.tool_calls.len() != 1
            || completion.tool_calls[0].name != "connection_check"
            || serde_json::from_str::<Value>(&completion.tool_calls[0].arguments).ok()
                != Some(json!({"value":"ok"}))
        {
            return Err(ProviderError::new(
                diagnostic_codes::CONNECTION_TOOL_CALL,
                "接口已响应，但未返回预期的工具调用。请检查模型和协议的工具调用支持。",
            )
            .with_usage(&completion.usage));
        }
        Ok(())
    }
}

async fn content_filter_error_body(mut response: reqwest::Response) -> bool {
    const LIMIT: usize = 16 * 1024;
    let mut body = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) if chunk.len() <= LIMIT - body.len() => body.extend_from_slice(&chunk),
            Ok(None) => break,
            _ => return false,
        }
    }
    let Ok(root) = serde_json::from_slice::<Value>(&body) else {
        return false;
    };
    ["/error/code", "/error/type", "/error/innererror/code"]
        .iter()
        .any(|path| {
            matches!(
                root.pointer(path).and_then(Value::as_str),
                Some(
                    "content_filter" | "content_policy_violation" | "ResponsibleAIPolicyViolation"
                )
            )
        })
}

fn retry_after(value: &str) -> Option<Duration> {
    if let Ok(seconds) = value.trim().parse::<u64>() {
        return Some(Duration::from_secs(seconds).min(MAX_RATE_LIMIT_DELAY));
    }
    chrono::DateTime::parse_from_rfc2822(value)
        .ok()
        .map(|time| {
            (time.with_timezone(&chrono::Utc) - chrono::Utc::now())
                .to_std()
                .unwrap_or_default()
                .min(MAX_RATE_LIMIT_DELAY)
        })
}

#[cfg(test)]
mod tests;
