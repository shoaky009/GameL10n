//! Persisted, budgeted tool conversations. Published adapters run without a model.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    future::Future,
    io::Write,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::Instant,
};

use gamel10n_translation::{
    TokenUsage, TranslationUnit,
    files::{compact_json_len, hash_file, hash_text, read_json, write_json},
    provider::{Completion, OpenAiProvider, ToolCall},
};
use serde::{Deserialize, Serialize, Serializer, ser::SerializeMap};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[path = "adaptation_automatic.rs"]
mod automatic;
#[path = "adaptation_capability.rs"]
mod capability;
#[path = "adaptation_components.rs"]
pub(crate) mod components;
#[path = "adaptation_decision.rs"]
mod decision;
#[path = "adaptation_editor.rs"]
mod editor;
#[path = "adaptation_failure.rs"]
mod failure;
#[path = "adaptation_flow.rs"]
mod flow;
#[path = "adaptation_font.rs"]
mod font;
#[path = "adaptation_history.rs"]
mod history;
#[path = "adaptation_reuse.rs"]
mod published_reuse;
#[path = "adaptation_repair.rs"]
mod repair;
#[path = "adaptation_resources.rs"]
mod resources;
#[path = "adaptation_session.rs"]
mod session_store;
#[path = "adaptation_tools.rs"]
mod tools;
#[path = "adaptation_verification.rs"]
mod verification;
#[path = "adaptation_workflow.rs"]
mod workflow;

pub use decision::visit_repair_reports;
pub use failure::{AdaptationFailure, AdaptationFailureCategory};
pub(crate) use history::preview_messages;
pub use resources::{AdaptationInputs, FontGlyphFeedback, GlyphSymptom};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum RepairIssue {
    Crash,
    Font,
    PatchNotApplied,
    Other,
}

impl RepairIssue {
    fn guidance(self) -> &'static str {
        match self {
            Self::Crash => {
                concat!(
                    "\nRepair focus: game crash. For a crash reported after patch installation, treat successful launch of the original game using the same route as the default baseline unless the user explicitly reports otherwise. ",
                    "Begin investigating the patch regression immediately, without asking the user to confirm or repeat the original launch. Use prior successful display or runtime feedback as evidence of startup. ",
                    "Start with the reported launch route, failure stage and any actual error. Compare the affected original and patched inputs, loader dependencies, archive structure and script encoding. Narrow the change that explains the failure. Record runtime confirmation separately."
                )
            }
            Self::Font => {
                concat!(
                    "\nFor font feedback, locate a reported character in the tested patch or use a repairPatch sample. Use the pictured or reported display area when available. ",
                    "Follow it and a normal neighbor in the same style through decoding, substitutions and the effective glyph source under the reported launch route. ",
                    "For invisible characters, locate where the character is dropped or its glyph draws no ink. For boxes or replacement symbols, check whether decoding produced the symbol or the renderer drew it for the intended character. ",
                    "dialogueFontRepair replays the reported translation, with a statically identified font binding when the host has one. With inspect_existing_text and patchTextQuery, pass the intended characters as missingGlyphs for blanks or placeholders, or selectedGlyphs for visible small/thin characters. ",
                    "For garbled runs check decoding, for a different legible character compare its stored code and glyph mapping. For partial thinness compare primary and fallback coverage on the line and repair the shared path. ",
                    "For overall thinness check weight, for blur check rasterization and scaling. For overlap or spacing compare advances and line height, for clipping check glyph and text bounds. ",
                    "Compare the reported build with the rebuilt sample at the binding, slot or rendered glyph that explains the symptom. ",
                    "For repeated visible-thin feedback, first compare the actual installed and rebuilt selection path and the reported character's ink and stroke width against normal neighbors at the same size, weight and raster mode. A candidate face's coverage establishes its capacity; follow the actual render path to establish the changed glyph source. ",
                    "A change visible only in game belongs in runtimeChecks with the line and expected difference."
                )
            }
            Self::PatchNotApplied => {
                "\nRepair focus: patch has no visible effect. Follow a translated sample from repairPatch into the installed files and the resource the selected executable actually loads. Check installation, archive precedence, duplicate script members and the alternate or locale-emulated launch route. Verify the effective member contains the intended translation."
            }
            Self::Other => "",
        }
    }
}

/// Extraction size below which the main text sources need an explicit coverage review.
pub const SMALL_EXTRACTION_THRESHOLD: usize = 1_000;

/// Supplies the model with the existing extraction evidence when coverage needs review.
pub fn small_extraction_instruction(count: usize, instruction: &str) -> String {
    format!(
        "常规适配仅提取 {count} 条文本（少于 {SMALL_EXTRACTION_THRESHOLD} 条），尚不能确认文字覆盖。\
         请核对已匹配解析器、提取来源和实际游戏资源；不要把说明文件、辅助文本或少量可解析文本误认为主要脚本已提取完成。\
         数量只是检查线索；若确为小体量游戏，可根据资源证据确认，无需凑足文本数量。\
         已有结果可用 inspect_existing_text 查看。\n\n{instruction}"
    )
}

use crate::{
    AdapterHandle, CancellationToken, EngineError, EngineProgress, EngineService, PackageManifest,
    ProgressCallback, VerificationResult, VerifiedExtraction,
    discovery::{
        ADAPTER_SRC_DIR, Inventory, PYTHON_MANIFEST_VERSION, resolve_relative, validate_pattern,
    },
    native_tools,
    protocol::{AdapterRequest, OP_BUILD, OP_EXTRACT},
    service::{
        ADAPTERS_DIR, ENGINE_REFERENCE_PIN, ReferenceKind, hashes,
        read_engine_reference_pin,
    },
};
use gamel10n_translation::provider::ESTIMATED_BYTES_PER_TOKEN;

pub const ADAPTATION_DIR: &str = "adaptation";
pub const ADAPTATION_SESSION_PATH: &str = "adaptation/current/session.json";
pub(crate) const ADAPTATION_WORKSPACE_DIR: &str = "adaptation/current";
pub use session_store::{AdaptationSessionSummary, read_session_objective, read_session_summary};

pub const REGULAR_EXTRACTION_MARKER: &str = "superseded-by-regular-extraction";
pub(super) const MAX_TRIAL_FILES: usize = 12;
pub(super) const MAX_TRIAL_SAMPLE_BYTES: u64 = 64 * 1024 * 1024;
pub(super) const COMPONENT_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);
pub(super) const ARCHIVE_SAMPLE_HELPER_TIMEOUT_SECS: u64 = 10;
pub(super) const DEFAULT_READBACK_CHARS: i64 = 12_000;
pub(super) const MAX_READBACK_CHARS: i64 = 24_000;
pub(super) const VERIFICATION_CACHE_KEY: &str = "verificationCache";
pub(super) const TRIAL_VERIFICATION_CACHE_KEY: &str = "trialVerificationCache";
pub(super) const DISCOVERY_VERIFICATION_CACHE_KEY: &str = "discoveryVerificationCache";
pub(super) const FULL_BUILD_VERIFICATION_CACHE_KEY: &str = "fullBuildVerificationCache";
pub(super) const VERIFICATION_CACHE_KEYS: [&str; 4] = [
    VERIFICATION_CACHE_KEY,
    TRIAL_VERIFICATION_CACHE_KEY,
    DISCOVERY_VERIFICATION_CACHE_KEY,
    FULL_BUILD_VERIFICATION_CACHE_KEY,
];

const MAX_COVERAGE_CHECK_ITEMS: usize = 24;
const MAX_COVERAGE_SAMPLES: usize = 64;
const MAX_COVERAGE_CORRECTION_HISTORY: usize = 8;
const MAX_SHORT_TEXT_FIELD_LEN: usize = 600;
const MAX_COVERAGE_LIST_TOTAL_UTF16: usize = 6_000;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdaptationLimits {
    pub maximum_tokens: u64,
    pub maximum_output_tokens: u32,
}
impl Default for AdaptationLimits {
    fn default() -> Self {
        Self {
            maximum_tokens: Self::DEFAULT_TOKEN_BUDGET,
            maximum_output_tokens: Self::DEFAULT_OUTPUT_TOKENS,
        }
    }
}
impl AdaptationLimits {
    /// Default total token budget for intelligent adaptation.
    pub const DEFAULT_TOKEN_BUDGET: u64 = 1_000_000;
    /// Smallest configurable total token budget.
    pub const MIN_TOKEN_BUDGET: u64 = 1_000;
    /// Largest configurable total token budget.
    pub const MAX_TOKEN_BUDGET: u64 = 20_000_000;
    /// Smallest configurable single-turn response budget.
    pub const MIN_OUTPUT_TOKENS: u32 = 128;
    /// Default response budget for intelligent adaptation.
    pub const DEFAULT_OUTPUT_TOKENS: u32 = 64_000;
    /// Largest configurable response budget.
    pub const MAX_OUTPUT_TOKENS: u32 = 128_000;

    pub(crate) fn validate(&self) -> Result<(), EngineError> {
        if !(Self::MIN_TOKEN_BUDGET..=Self::MAX_TOKEN_BUDGET).contains(&self.maximum_tokens)
            || !(Self::MIN_OUTPUT_TOKENS..=Self::MAX_OUTPUT_TOKENS)
                .contains(&self.maximum_output_tokens)
        {
            return Err(EngineError::Protocol("智能适配预算无效。".into()));
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct IndexedPackage {
    pub family: String,
    pub version: String,
    pub search_text: String,
    pub matches_game: bool,
}

#[derive(Clone, Debug)]
pub struct AdaptationRequest<'a> {
    pub game_id: String,
    pub game_directory: PathBuf,
    pub inputs: AdaptationInputs,
    pub project_directory: PathBuf,
    /// Shared extension root; packages are written into its packages/ directory.
    pub package_directory: PathBuf,
    /// Packages eligible for discovery under the caller's matching policy.
    pub package_directories: Vec<PathBuf>,
    /// Additional published sources that can be copied and verified on the current inputs.
    pub reference_package_directories: Vec<PathBuf>,
    /// Catalog metadata for filtering automatic probes and searching published sources.
    pub indexed_packages: BTreeMap<PathBuf, IndexedPackage>,
    pub user_instruction: String,
    pub objective: String,
    pub improve_existing: bool,
    /// Requires the model to assess the game; local parser success cannot finish the task early.
    pub require_model_analysis: bool,
    /// Resume the saved model task without repeating completed automatic preparation.
    pub resume_session: bool,
    pub reuse_failures: Vec<crate::GeneratedAdapterReuseFailure>,
    pub builtin_probes: Vec<crate::BuiltinAdapterProbeObservation>,
    /// Inventory from a completed regular discovery pass in this task. Avoids probing twice.
    pub discovery_inventory: Option<Inventory>,
    pub limits: AdaptationLimits,
    pub baseline_units: &'a [TranslationUnit],
}

impl AdaptationRequest<'_> {
    fn source_packages(&self) -> impl Iterator<Item = &PathBuf> {
        self.package_directories
            .iter()
            .chain(&self.reference_package_directories)
    }

    fn package_matches(&self, directory: &Path) -> bool {
        self.indexed_packages
            .get(directory)
            .is_none_or(|package| package.matches_game)
    }

    fn version_sources<'b>(&'b self, id: &str, version: &str) -> impl Iterator<Item = &'b PathBuf> {
        self.source_packages().filter(move |path| {
            self.indexed_packages
                .get(*path)
                .is_none_or(|item| item.family == id && item.version == version)
        })
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub enum AdaptationStatus {
    Activated,
    Reused,
    #[default]
    Failed,
    Unavailable,
    BudgetExhausted,
    Cancelled,
    Incomplete,
    WaitingForUser,
    Unsupported,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub enum AdaptationObjective {
    Develop,
    Repair,
    ExpandCoverage,
}

impl AdaptationObjective {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Develop => "Develop",
            Self::Repair => "Repair",
            Self::ExpandCoverage => "ExpandCoverage",
        }
    }

    pub fn from_saved(value: &Value) -> Result<Option<Self>, EngineError> {
        if value.is_null() || value.as_str() == Some("") {
            return Ok(None);
        }
        match (value.as_u64(), value.as_str()) {
            (Some(0), _) | (_, Some("Develop")) => Ok(Some(Self::Develop)),
            (Some(1), _) | (_, Some("Repair")) => Ok(Some(Self::Repair)),
            (Some(2), _) | (_, Some("ExpandCoverage")) => Ok(Some(Self::ExpandCoverage)),
            _ => Err(EngineError::Protocol("适配会话目标无效。".into())),
        }
    }
}

/// Reads the status field used by both Rust and earlier C# session snapshots.
pub(crate) fn deserialize_session_status<'de, D>(
    deserializer: D,
) -> Result<Option<AdaptationStatus>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Status {
        Name(AdaptationStatus),
        Number(u64),
    }
    use AdaptationStatus::*;
    Option::<Status>::deserialize(deserializer)?
        .map(|value| match value {
            Status::Name(status) => Ok(status),
            Status::Number(index) => match index {
                0 => Ok(Activated),
                1 => Ok(Reused),
                2 => Ok(Failed),
                3 => Ok(Unavailable),
                4 => Ok(BudgetExhausted),
                5 => Ok(Cancelled),
                6 => Ok(Incomplete),
                7 => Ok(WaitingForUser),
                8 => Ok(Unsupported),
                _ => Err(serde::de::Error::custom("适配会话状态无效。")),
            },
        })
        .transpose()
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdaptationResult {
    pub status: AdaptationStatus,
    pub adapter: Option<AdapterHandle>,
    pub usage: TokenUsage,
    #[serde(default)]
    pub api_requests: Option<u64>,
    #[serde(default)]
    pub api_requests_estimated: bool,
    pub summary: String,
    pub next_action: String,
    /// The continuation text came from the model's blocker report.
    #[serde(skip)]
    pub next_action_from_model: bool,
    pub diagnostics: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<AdaptationFailure>,
    pub pending_coverage: Vec<String>,
    pub pending_runtime_checks: Vec<String>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub progress_note: Value,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub last_breakthrough: Value,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub blocker: Value,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub verification: Value,
    #[serde(skip)]
    pub verified_extraction: Option<Arc<VerifiedExtraction>>,
}

/// The question shown to the user. Older blocker reports only have a next action.
pub fn blocker_prompt(blocker: &Value) -> Option<&str> {
    if blocker["kind"] != "needs_input" {
        return None;
    }
    blocker["question"]["prompt"]
        .as_str()
        .filter(|prompt| !prompt.trim().is_empty())
        .or_else(|| {
            blocker["nextAction"]
                .as_str()
                .filter(|text| !text.trim().is_empty())
        })
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReleaseFile {
    pub path: String,
    pub role: String,
    pub purpose: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct SessionRecord {
    pub game_id: String,
    pub game_directory: PathBuf,
    pub objective: String,
    pub user_instruction: String,
    pub repair_issue: Option<RepairIssue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_storage: Option<session_store::HistoryStorage>,
    pub usage: TokenUsage,
    pub total_turns: u32,
    pub summary: String,
    pub next_action: String,
    #[serde(deserialize_with = "deserialize_last_status")]
    pub last_status: AdaptationStatus,
    pub notes: String,
    pub checkpoint: String,
    pub history_start: usize,
    pub pending_calls: Vec<ToolCall>,
    pub running_tool_id: Option<String>,
    pub release_files: Vec<ReleaseFile>,
    pub resource_patterns: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    resources_referenced: bool,
    pub recognition: Option<crate::discovery::Recognition>,
    pub family: Value,
    pub text_coverage: Value,
    pub progress_note: Value,
    pub decision: decision::DecisionState,
    pub repairs: Vec<repair::Ticket>,
    pub workflow: workflow::Workflow,
    pub verified_package: Option<Value>,
    pub verified_fingerprint: Option<String>,
    pub verification: Option<VerificationResult>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Session {
    record: SessionRecord,
    pub messages: Vec<Value>,
    history_offsets: Vec<u64>,
    history_file: PathBuf,
    bindings: resources::ResourceBindings,
    coverage_retry: Option<verification::PreviousVerification>,
    sample_checks: automatic::SampleCheckMetrics,
    preparation_skips: Vec<Value>,
    reported_knowledge: BTreeSet<(String, String)>,
}

impl From<SessionRecord> for Session {
    fn from(record: SessionRecord) -> Self {
        Self {
            record,
            ..Self::default()
        }
    }
}

impl std::ops::Deref for Session {
    type Target = SessionRecord;

    fn deref(&self) -> &Self::Target {
        &self.record
    }
}

impl std::ops::DerefMut for Session {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.record
    }
}

impl Session {
    // Keep the formatted text without retaining spare buffer capacity across turns.
    fn push_user_message(&mut self, content: impl Into<String>) {
        let mut content = content.into();
        content.shrink_to_fit();
        self.messages.push(Value::from_iter([
            ("role", "user".to_owned()),
            ("content", content),
        ]));
    }

    fn push_tool_result(&mut self, call_id: &str, mut content: String) {
        content.shrink_to_fit();
        self.messages.push(Value::from_iter([
            ("role", "tool".to_owned()),
            ("tool_call_id", call_id.to_owned()),
            ("content", content),
        ]));
    }

    fn api_requests(&self) -> u64 {
        self.extra
            .get("apiRequests")
            .and_then(Value::as_u64)
            .unwrap_or(u64::from(self.total_turns))
    }

    fn api_requests_estimated(&self) -> bool {
        self.extra
            .get("apiRequestsEstimated")
            .and_then(Value::as_bool)
            .unwrap_or(!self.extra.contains_key("apiRequests") && self.total_turns > 0)
    }

    fn record_api_requests(&mut self, count: u64) {
        let total = self.api_requests().saturating_add(count);
        let estimated = self.api_requests_estimated();
        self.extra.insert("apiRequests".into(), json!(total));
        self.extra
            .insert("apiRequestsEstimated".into(), json!(estimated));
    }

    fn progress(&self, mut event: EngineProgress) -> EngineProgress {
        event.usage = self.usage.clone();
        event.turn = self.total_turns;
        event.api_requests = Some(self.api_requests());
        event.api_requests_estimated = self.api_requests_estimated();
        event.progress_note = self.progress_note.clone();
        event.last_breakthrough = self
            .extra
            .get("lastBreakthrough")
            .cloned()
            .unwrap_or_default();
        event
    }

    fn update_progress(
        &mut self,
        kind: &str,
        message: &str,
        tool: Option<&str>,
        message_from_model: bool,
        callback: ProgressCallback<'_>,
    ) -> bool {
        if self.progress_note["kind"] == kind && self.progress_note["message"] == message {
            return false;
        }
        self.progress_note =
            json!({"kind":kind,"message":message,"updatedAt":chrono::Utc::now().to_rfc3339()});
        if matches!(kind, "breakthrough" | "verified") {
            self.record
                .extra
                .insert("lastBreakthrough".into(), self.record.progress_note.clone());
        } else if kind == "correction" {
            self.extra.remove("lastBreakthrough");
        }
        if let Some(callback) = callback {
            callback(
                self.progress(EngineProgress {
                    stage: match kind {
                        "exploring" => "仍在探索",
                        "breakthrough" => "关键突破",
                        "implementing" => "方案已确定",
                        "correction" => "进展更正",
                        "verified" => "资源验证进展",
                        _ => "模型说明",
                    }
                    .into(),
                    message: message.into(),
                    message_from_model,
                    tool_name: tool.map(str::to_owned),
                    ..EngineProgress::default()
                }),
            );
        }
        true
    }
}

fn deserialize_last_status<'de, D>(deserializer: D) -> Result<AdaptationStatus, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(deserialize_session_status(deserializer)?.unwrap_or_default())
}

/// Reads numeric C# enums, nullable optional fields and complete provider output without rewriting history.
pub(crate) fn load_session(path: &Path) -> Result<Session, EngineError> {
    let value = serde_json::from_reader(std::io::BufReader::new(fs::File::open(path)?))?;
    let mut session = Session::from_snapshot(value)?;
    session_store::restore(path, &mut session)?;
    session.history_start = session.history_start.min(session.messages.len());
    restore_protocol_read(&mut session);
    Ok(session)
}

impl Session {
    pub(crate) fn from_snapshot(mut value: Value) -> Result<Self, EngineError> {
        let object = value
            .as_object_mut()
            .ok_or_else(|| EngineError::Protocol("适配会话必须是 JSON 对象。".into()))?;
        if let Some(value) = object.get("objective").filter(|value| value.is_u64())
            && let Some(objective) = AdaptationObjective::from_saved(value)?
        {
            object.insert("objective".into(), json!(objective.as_str()));
        }
        for field in [
            "objective",
            "lastStatus",
            "checkpoint",
            "releaseFiles",
            "resourcePatterns",
            "notes",
            "userInstruction",
            "summary",
            "nextAction",
            "pendingCalls",
            "messages",
            "historyStart",
            "totalTurns",
        ] {
            if object.get(field).is_some_and(Value::is_null) {
                object.remove(field);
            }
        }
        let messages = object
            .remove("messages")
            .map(serde_json::from_value)
            .transpose()?
            .unwrap_or_default();
        // Earlier reference-mode snapshots included absolute host paths. Only the mode survives a restart.
        let referenced = object.remove("resourcePaths").is_some();
        object.remove("resourceRoot");
        object.remove("resourceExclusions");
        let mut record: SessionRecord = serde_json::from_value(value)?;
        record.resources_referenced |= referenced;
        Ok(Self {
            record,
            messages,
            ..Self::default()
        })
    }
}

fn stored_call_id(message: &Value) -> Option<&str> {
    message
        .get("tool_call_id")
        .or_else(|| message.get("toolCallId"))
        .or_else(|| message.get("call_id"))
        .and_then(Value::as_str)
}

fn message_content(message: &Value) -> Option<&str> {
    message
        .get("content")
        .or_else(|| message.get("output"))
        .and_then(Value::as_str)
}

fn restore_protocol_read(session: &mut Session) {
    if !session.extra.contains_key("protocolRead") {
        let calls: BTreeSet<_> = session
            .messages
            .iter()
            .flat_map(history::calls)
            .filter(|&(_, name)| name == "adapter_protocol")
            .map(|(id, _)| id)
            .collect();
        let read = session.messages.iter().any(|message| {
            stored_call_id(message).is_some_and(|id| calls.contains(id))
                && message_content(message)
                    .and_then(|content| serde_json::from_str::<Value>(content).ok())
                    .is_some_and(|result| {
                        result["success"] != false && result["protocol"].as_str().is_some()
                    })
        });
        if read {
            session.extra.insert("protocolRead".into(), json!(true));
        }
    }
}

pub(crate) fn visible_json(value: &Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .filter(|(key, _)| key.as_str() != "encrypted_content")
                .map(|(key, value)| (key.clone(), visible_json(value)))
                .collect(),
        ),
        Value::Array(values) => Value::Array(values.iter().map(visible_json).collect()),
        _ => value.clone(),
    }
}

fn first_chars(value: &str, length: usize) -> &str {
    value
        .char_indices()
        .nth(length)
        .map_or(value, |(end, _)| &value[..end])
}

fn last_chars(value: &str, length: usize) -> &str {
    value
        .char_indices()
        .nth_back(length)
        .map_or(value, |(offset, c)| &value[offset + c.len_utf8()..])
}

fn visible_json_bytes(value: &Value) -> usize {
    match value {
        Value::Object(object) => object
            .iter()
            .filter(|(key, _)| key.as_str() != "encrypted_content")
            .map(|(key, value)| key.len() + visible_json_bytes(value) + 4)
            .sum(),
        Value::Array(values) => values.iter().map(visible_json_bytes).sum(),
        Value::String(value) => value.len() + 2,
        _ => 16,
    }
}

pub(crate) fn completion_usage(
    response: &Completion,
    estimated_input: u64,
) -> Result<TokenUsage, EngineError> {
    let mut usage = response.usage.clone();
    if usage.input_tokens == 0 {
        usage.input_tokens = estimated_input;
        usage.estimated = true;
    }
    if usage.output_tokens == 0 {
        usage.output_tokens = (compact_json_len(&response.output_items)?
            + response.text.len()
            + response
                .tool_calls
                .iter()
                .map(|call| call.arguments.len())
                .sum::<usize>()) as u64
            / ESTIMATED_BYTES_PER_TOKEN
            + 1;
        usage.estimated = true;
    }
    Ok(usage)
}

fn adaptation_inventory<'a>(
    request: &'a AdaptationRequest<'_>,
) -> Result<Cow<'a, Inventory>, EngineError> {
    let mut inventory = match &request.discovery_inventory {
        Some(inventory) => Cow::Borrowed(inventory),
        None => Cow::Owned(Inventory::scan(&request.game_directory)?),
    };
    if !request.inputs.files.is_empty() || !request.inputs.excluded.is_empty() {
        inventory = Cow::Owned(request.inputs.inventory(inventory.into_owned())?);
    }
    Ok(inventory)
}

fn validate_tool_arguments(args: &Value) -> Result<(), EngineError> {
    if !args.is_object() || compact_json_len(args)? > 512 * 1024 {
        return Err(EngineError::Protocol(
            "工具参数必须为不超过 512 KiB 的对象。".into(),
        ));
    }
    Ok(())
}

fn same_reference(previous: &Value, current: &Value) -> bool {
    previous["revision"] == current["revision"]
        && previous["librarySha256"] == current["librarySha256"]
}

impl EngineService {
    async fn refresh_workspace_reference(
        &self,
        workspace: &Path,
        session_path: &Path,
        state: &mut Session,
    ) -> Result<bool, EngineError> {
        let path = resolve_relative(workspace, &workspace_file(ENGINE_REFERENCE_PIN))?;
        let mut pin = read_engine_reference_pin(&path)?;
        let updated_runtime = if let Some(pin) = &pin {
            let previous = &pin["reference"];
            let current = self.current_reference_for_kind(ReferenceKind::of(previous)?)?;
            if !same_reference(previous, &current) {
                self.reference_library_checked(&current, true).await?;
                Some(current)
            } else {
                None
            }
        } else {
            None
        };
        let updated_catalog = if let Some(previous) = state.extra.get("engineReference")
            && ReferenceKind::of(previous)?.is_catalog()
        {
            let current = self.current_reference()?;
            if !same_reference(previous, &current) {
                self.reference_library_checked(&current, true).await?;
                Some(current)
            } else {
                None
            }
        } else {
            None
        };
        if updated_runtime.is_none() && updated_catalog.is_none() {
            return Ok(false);
        }
        flow::reference_library_changed(state);
        if let Some(current) = updated_catalog {
            state.extra.insert("engineReference".into(), current);
        }
        // Save invalidated verification before replacing the dependency receipt.
        save_session(session_path, state).await?;
        if let (Some(pin), Some(current)) = (&mut pin, updated_runtime) {
            pin["reference"] = current;
            write_json(&path, pin).map_err(file_error)?;
        }
        Ok(true)
    }

    async fn refresh_workspace_native_pin(
        &self,
        workspace: &Path,
        session_path: &Path,
        state: &mut Session,
    ) -> Result<bool, EngineError> {
        let pin_path = resolve_relative(workspace, &workspace_file(native_tools::PIN_PATH))?;
        if !pin_path.try_exists()? {
            return Ok(false);
        }
        let old = read_json(&pin_path).map_err(file_error)?;
        let Some(current) = self.updated_native_pin(&old)? else {
            return Ok(false);
        };
        flow::native_runtime_changed(state);
        // Persist the revalidation before replacing the pin so an interrupted write can be retried.
        save_session(session_path, state).await?;
        write_json(&pin_path, &current).map_err(file_error)?;
        Ok(true)
    }

    pub fn adapt(
        &self,
        request: &AdaptationRequest<'_>,
        provider: &OpenAiProvider,
        cancellation: &CancellationToken,
        progress: ProgressCallback<'_>,
    ) -> impl Future<Output = Result<AdaptationResult, EngineError>> {
        self.adapt_with_reply(request, None, provider, cancellation, progress)
    }

    /// A reply answers the current blocker without changing the task's instructions.
    pub async fn adapt_with_reply(
        &self,
        request: &AdaptationRequest<'_>,
        blocker_reply: Option<&str>,
        provider: &OpenAiProvider,
        cancellation: &CancellationToken,
        progress: ProgressCallback<'_>,
    ) -> Result<AdaptationResult, EngineError> {
        request.limits.validate()?;
        if request.game_id.is_empty() {
            return Err(EngineError::Protocol("缺少游戏项目 ID。".into()));
        }
        if !request.game_directory.is_dir() {
            return Err(EngineError::Rejected(format!(
                "无法访问游戏目录：{}",
                request.game_directory.display()
            )));
        }
        let workspace = request.project_directory.join(ADAPTATION_WORKSPACE_DIR);
        let mut diagnostics = Vec::new();
        fs::create_dir_all(&workspace)?;
        for name in ["resources", "work"] {
            fs::create_dir_all(workspace.join(name))?;
        }
        let path = workspace.join("session.json");
        let continuing = path.is_file();
        if request.resume_session && !continuing {
            return Err(EngineError::Rejected("找不到要继续的智能识别会话。".into()));
        }
        let mut state: Session = if continuing {
            // Read errors must not be mistaken for corrupt JSON and overwrite a valid session.
            match load_session(&path) {
                Ok(state) => state,
                Err(error @ EngineError::Io(_)) => return Err(error),
                Err(EngineError::Json(error)) if error.is_io() => {
                    return Err(EngineError::Json(error));
                }
                Err(error) => {
                    let external_history =
                        path.with_file_name("session-history.jsonl").try_exists()?
                            || read_json::<Value>(&path).ok().is_some_and(|value| {
                                value
                                    .get("historyStorage")
                                    .is_some_and(|storage| !storage.is_null())
                            });
                    if request.resume_session || external_history {
                        return Err(EngineError::Protocol(format!(
                            "适配会话无法安全恢复，已有源码与历史记录已保留：{error}"
                        )));
                    }
                    diagnostics.push(format!(
                        "之前的会话状态无法读取，继续使用现有源码和工作文件：{error}"
                    ));
                    Session::from(SessionRecord {
                        game_id: request.game_id.clone(),
                        game_directory: request.game_directory.clone(),
                        objective: request.objective.clone(),
                        summary:
                            "之前的会话状态无法读取，现有源码和工作文件仍可使用，请先检查这些文件。"
                                .into(),
                        ..Default::default()
                    })
                }
            }
        } else {
            Session::from(SessionRecord {
                game_id: request.game_id.clone(),
                game_directory: request.game_directory.clone(),
                objective: request.objective.clone(),
                ..Default::default()
            })
        };
        if state.game_id != request.game_id
            || !same_directory(&state.game_directory, &request.game_directory)
        {
            return Err(EngineError::Rejected(
                "适配记录属于另一个游戏，已有记录已保留。".into(),
            ));
        }
        normalize_messages(&mut state.messages);
        flow::recover(&mut state, request, provider.identity(), blocker_reply)?;
        // Older sessions first saved model messages after automatic preparation completed.
        let prepared_for_model = request.resume_session
            && session_store::has_history(&state)
            && state
                .extra
                .get("modelPreparationComplete")
                .and_then(Value::as_bool)
                .unwrap_or(true);
        state
            .extra
            .insert("modelPreparationComplete".into(), json!(false));
        state.extra.remove("repairPatch");
        state.extra.remove("failedBuildReplay");
        state.extra.remove("gdiStartupAdvice");
        if request.objective.eq_ignore_ascii_case("repair")
            && let Some(translations) = &request.inputs.failed_build_translations
            && !translations.is_empty()
        {
            state.extra.insert("failedBuildReplay".into(), json!({
                "translationCount":translations.len(),
                "diagnostic":request.inputs.failed_build_diagnostic.as_ref().map(|diagnostic| first_chars(diagnostic, 1400)),
                "verification":"完整 test_adapter 会复测实际失败的构建译文，并核对回读结果。"
            }));
        }
        let prior_glyphs = state.extra.remove("dialogueFontRepair");
        if let Some(patch) = &request.inputs.repair_patch {
            state.extra.insert("repairPatch".into(), patch.clone());
            let feedback = FontGlyphFeedback::from_report(patch)?;
            let prior = prior_glyphs
                .filter(|_| request.resume_session)
                .and_then(|v| serde_json::from_value(v).ok());
            if let Some(check) = font::prepare_repair(
                self,
                request,
                &feedback.characters,
                feedback.symptom == GlyphSymptom::Visible,
                prior.as_ref(),
                cancellation,
            )
            .await?
            {
                state
                    .extra
                    .insert("dialogueFontRepair".into(), json!(check));
            }
        }
        // An interrupted first save must leave this new attempt eligible for recovery.
        if let Err(error) = fs::remove_file(workspace.join(REGULAR_EXTRACTION_MARKER))
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(error.into());
        }
        save_session(&path, &mut state).await?;
        let reference_changed = !cancellation.is_cancelled()
            && self
                .refresh_workspace_reference(&workspace, &path, &mut state)
                .await?;
        if reference_changed {
            let message = "共享引擎参考库已更新，保留现有适配源码和会话，使用当前依赖重新验收";
            Self::report(progress, "更新适配工具依赖", message);
            diagnostics.push(message.into());
        }
        let runtime_changed = !cancellation.is_cancelled()
            && self
                .refresh_workspace_native_pin(&workspace, &path, &mut state)
                .await?;
        if runtime_changed {
            let message = "原生工具已更新，保留现有适配源码和会话，使用当前工具重新验收";
            Self::report(progress, "更新适配工具依赖", message);
            diagnostics.push(message.into());
        }
        state.extra.remove("resourceChanges");
        if !request.reuse_failures.is_empty() {
            state.extra.insert(
                "reuseFailures".into(),
                serde_json::to_value(&request.reuse_failures)?,
            );
        }
        if !request.builtin_probes.is_empty() {
            state.extra.insert(
                "builtinProbes".into(),
                serde_json::to_value(
                    request
                        .builtin_probes
                        .iter()
                        .rev()
                        .take(6)
                        .collect::<Vec<_>>(),
                )?,
            );
        }
        let mut preparation_inventory = None;
        let run_id = hash_text(&format!(
            "{}:{}:{}",
            request.game_id,
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default(),
            std::process::id()
        ))[..32]
            .to_string();
        let trace_error = std::sync::Mutex::new(None);
        let trace_run = |mut entry: Value| {
            entry["runId"] = json!(run_id);
            if let Err(error) = trace(request, entry)
                && let Ok(mut saved) = trace_error.lock()
                && saved.is_none()
            {
                *saved = Some(format!("适配耗时日志未能写入：{error}"));
            }
            Ok(())
        };
        trace_run(
            json!({"operation":"run-start","continuing":continuing,"model":provider.model(),"modelIdentity":provider.identity(),"maximumTokens":request.limits.maximum_tokens,
                "softwareVersion":self.build_identity.as_ref().map(|identity| &identity.0),"buildGitHash":self.build_identity.as_ref().map(|identity| &identity.1),
                "maximumOutputTokens":request.limits.maximum_output_tokens,"analysisFirstResponseTimeoutMs":provider.analysis_first_response_timeout().as_millis(),"analysisStreamIdleTimeoutMs":provider.analysis_stream_idle_timeout().as_millis(),"analysisStreaming":true}),
        )?;
        if !continuing
            && !request.require_model_analysis
            && request.discovery_inventory.is_none()
            && state.objective.eq_ignore_ascii_case("develop")
            && !request.improve_existing
            && request.user_instruction.trim().is_empty()
            && request.inputs.files.is_empty()
            && request.inputs.excluded.is_empty()
        {
            let packages: Vec<_> = request
                .package_directories
                .iter()
                .filter(|directory| request.package_matches(directory))
                .cloned()
                .collect();
            let discovery = self
                .discover_with_failures(
                    &request.game_directory,
                    &packages,
                    &request.reuse_failures,
                    cancellation,
                    progress,
                )
                .await;
            match discovery {
                Ok(discovered) => {
                    state.extra.insert(
                        "reuseFailures".into(),
                        serde_json::to_value(&discovered.reuse_failures)?,
                    );
                    state.extra.insert(
                        "builtinProbes".into(),
                        serde_json::to_value(&discovered.builtin_probes)?,
                    );
                    diagnostics.extend(discovered.diagnostics);
                    if let Some(adapter) = discovered.adapter {
                        let target = request
                            .inputs
                            .fixed_output_encoding_target(&adapter, discovered.probe.as_ref());
                        match target {
                            Ok(_) => {
                                let mut completed = result(
                                    &mut state,
                                    AdaptationStatus::Reused,
                                    "已找到可用适配器，可以选择文本试译。",
                                    diagnostics,
                                );
                                completed.adapter = Some(adapter);
                                save_session(&path, &mut state).await?;
                                trace_run(
                                    json!({"operation":"run-end","status":completed.status,"usage":state.usage,"totalTurns":state.total_turns}),
                                )?;
                                return Ok(completed);
                            }
                            Err(error) => {
                                Self::report(progress, "检查内置编码", error.to_string());
                                diagnostics.push(error.to_string());
                            }
                        }
                    }
                }
                Err(EngineError::Cancelled) => {
                    let completed = result(
                        &mut state,
                        AdaptationStatus::Cancelled,
                        "任务已取消，现有进度已保留。",
                        diagnostics,
                    );
                    save_session(&path, &mut state).await?;
                    trace_run(
                        json!({"operation":"run-end","status":completed.status,"usage":state.usage,"totalTurns":state.total_turns}),
                    )?;
                    return Ok(completed);
                }
                Err(error @ EngineError::Isolation(_)) => {
                    let completed = failed_result(
                        &mut state,
                        &error,
                        "执行隔离未能启动，现有进度已保留。",
                        diagnostics,
                    );
                    save_session(&path, &mut state).await?;
                    return Ok(completed);
                }
                Err(error) => diagnostics.push(error.to_string()),
            }
        }
        let preparation_started = Instant::now();
        let sample_checks_before = state.sample_checks.clone();
        let prepared = async {
            let changes = resources::reconcile(request, &workspace, &mut state, cancellation, progress)?;
            if !changes.is_empty() {
                Self::report(progress, "更新验证资源", format!("已同步制作输入，更新 {} 个资源副本，移除 {} 个过期记录；已有适配源码保留。", changes.rebound.len(), changes.removed.len()));
                trace_run(json!({"operation":"resources-refreshed","changes":changes}))?;
                state.extra.insert("resourceChanges".into(), json!(changes));
            }
            state.extra.insert("inputBinding".into(), json!({"boundFileCount":request.inputs.files.len(),"boundFiles":request.inputs.files.keys().take(40).collect::<Vec<_>>(),"excludedFileCount":request.inputs.excluded.len(),"excludedFiles":request.inputs.excluded.iter().take(20).collect::<Vec<_>>(),"baselineUnits":request.baseline_units.len()}));
            let discovery_changed = crate::adaptation_context::ensure_builtin_discovery(
                &request.game_directory,
                &mut state,
                cancellation,
            )?;
            if let Some(progress) = progress {
                progress(state.progress(EngineProgress {
                    stage: "检查游戏启动环境".into(),
                    message: "正在读取转区配置、启动脚本和已有错误日志。".into(),
                    ..EngineProgress::default()
                }));
            }
            let launch = self
                .helper(
                    &json!({"operation":"inspect_game_launch","root":request.game_directory}),
                    cancellation,
                )
                .await?;
            let launch_changed = state.extra.get("launchInspection") != Some(&launch);
            if launch_changed {
                state.verified_package = None;
                state.verified_fingerprint = None;
            }
            state.extra.insert("launchInspection".into(), launch);
            if prepared_for_model && changes.is_empty()
                && !runtime_changed && !reference_changed && !discovery_changed && !launch_changed {
                Self::report(progress, "继续智能识别", "正在沿用已保存的模型会话和工作文件。");
                return Ok(None);
            }
            let inventory = preparation_inventory.insert(adaptation_inventory(request)?);
            Self::report(progress, "检查已有工作样本", "正在复用解析器检查已暂存或解密的脚本样本。");
            automatic::inspect_workspace(self, &workspace, &mut state, cancellation).await?;
            automatic::inspect_archives(self, request, inventory, &workspace, &mut state, cancellation)
                .await?;
            let recipes = published_reuse::sampled_recipes(request, &state);
            state.extra.remove("publishedReuse");
            if !recipes.is_empty() {
                state.extra.insert("publishedReuse".into(), json!(recipes));
            }
            if continuing && !automatic::can_prepare_for_model(&state) {
                state.preparation_skips.push(automatic::preparation_skip(
                    "template-selection",
                    "no-preparable-template-on-resume",
                    json!({"publishedRecipes": state.extra.get("publishedReuse")}),
                ));
                automatic::run_trials(
                    self,
                    request,
                    &workspace,
                    &mut state,
                    &path,
                    cancellation,
                    progress,
                )
                .await?;
                Ok::<_, EngineError>(None)
            } else {
                automatic::run(
                    self,
                    request,
                    &workspace,
                    &mut state,
                    &path,
                    cancellation,
                    progress,
                )
                .await
            }
        }
        .await;
        if matches!(&prepared, Ok(None))
            && state.objective.eq_ignore_ascii_case(AdaptationObjective::Develop.as_str())
            && let Some(inventory) = preparation_inventory.as_deref()
            && let Some(advice) = font::gdi_startup_advice(self, request, inventory, cancellation).await
        {
            state.extra.insert("gdiStartupAdvice".into(), advice);
        }
        let discovery_candidates: Vec<_> = state.extra.get("builtinDiscovery")
            .and_then(|report| report["candidates"].as_array())
            .into_iter()
            .flatten()
            .map(|candidate| json!({"format":candidate["format"],"evidenceKind":candidate["evidenceKind"],"evidence":candidate["evidence"]}))
            .collect();
        let preparation_skips = std::mem::take(&mut state.preparation_skips);
        trace_run(
            json!({"operation":"local-preparation","elapsedMs":preparation_started.elapsed().as_millis(),
                "discoveryCandidates":discovery_candidates,"preparationSkips":preparation_skips,
                "automaticTrials":state.extra.get("automaticTrials"),"automaticArchiveTrials":state.extra.get("automaticArchiveTrials"),
                "automaticTemplate":state.extra.get("automaticTemplate"),"workspaceSamples":state.extra.get("workspaceSamples"),
                "sampleChecks":state.sample_checks.since(&sample_checks_before)}),
        )?;
        match prepared {
            Ok(Some(adapter)) => {
                let summary = state.summary.clone();
                let mut completed = result(
                    &mut state,
                    AdaptationStatus::Activated,
                    &summary,
                    diagnostics,
                );
                completed.adapter = Some(adapter);
                save_session(&path, &mut state).await?;
                trace_run(
                    json!({"operation":"run-end","status":completed.status,"usage":state.usage,"totalTurns":state.total_turns}),
                )?;
                return Ok(completed);
            }
            Ok(None) => {}
            Err(error) => {
                let completed = failed_result(
                    &mut state,
                    &error,
                    "智能适配准备未完成，现有源码和进度已保留。",
                    diagnostics,
                );
                save_session(&path, &mut state).await?;
                trace_run(
                    json!({"operation":"run-end","status":completed.status,"usage":state.usage,"totalTurns":state.total_turns}),
                )?;
                return Ok(completed);
            }
        };
        if state.messages.is_empty() && preparation_inventory.is_none() {
            preparation_inventory = Some(adaptation_inventory(request)?);
        }
        let mut continuation = flow::continuation(
            &state,
            preparation_inventory.as_deref(),
            request.baseline_units.len(),
        )?;
        if let Some(advice) =
            font::staged_advice(self, request, &workspace, &mut state, cancellation).await
        {
            use std::fmt::Write as _;
            let _ = write!(continuation, "\n暂存资源的字体检查：{advice}");
        }
        state
            .extra
            .insert("modelPreparationComplete".into(), json!(true));
        save_session(&path, &mut state).await?;
        let run = flow::run(
            self,
            request,
            provider,
            &workspace,
            &path,
            &mut state,
            continuation,
            cancellation,
            progress,
            &trace_run,
        )
        .await;
        let mut completed = match run {
            Ok((status, summary, adapter)) => {
                let mut completed = result(&mut state, status, &summary, diagnostics);
                completed.adapter = adapter;
                completed
            }
            Err(error) => failed_result(
                &mut state,
                &error,
                "智能适配尚未完成，当前源码、调查记录和最近失败已保存。",
                diagnostics,
            ),
        };
        if let Ok(mut error) = trace_error.lock()
            && let Some(error) = error.take()
        {
            completed.diagnostics.push(error);
        }
        save_session(&path, &mut state).await?;
        trace_run(
            json!({"operation":"run-end","status":completed.status,"usage":state.usage,"totalTurns":state.total_turns,"failure":completed.failure}),
        )?;
        Ok(completed)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Tool execution keeps request, persisted state and execution controls explicit at the host boundary."
    )]
    fn adaptation_tool<'a>(
        &'a self,
        request: &'a AdaptationRequest<'_>,
        workspace: &'a Path,
        state: &'a mut Session,
        name: &'a str,
        args: &'a Value,
        cancellation: &'a CancellationToken,
        progress: ProgressCallback<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<Value, EngineError>> + Send + 'a>> {
        // Keep verification out of the general tool handler's debug stack frame.
        if name == "test_adapter" {
            Box::pin(async move {
                validate_tool_arguments(args)?;
                self.test_adapter(request, workspace, state, args, cancellation, progress)
                    .await
            })
        } else {
            Box::pin(self.run_adaptation_tool(
                request,
                workspace,
                state,
                name,
                args,
                cancellation,
                progress,
            ))
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Tool execution borrows the request, session, and operation controls."
    )]
    async fn run_adaptation_tool(
        &self,
        request: &AdaptationRequest<'_>,
        workspace: &Path,
        state: &mut Session,
        name: &str,
        args: &Value,
        cancellation: &CancellationToken,
        progress: ProgressCallback<'_>,
    ) -> Result<Value, EngineError> {
        validate_tool_arguments(args)?;
        match name {
            "load_tool_groups" => tools::load_tool_groups(state, args),
            "report_progress" => tools::report_progress(state, args, progress),
            "list_files" | "read_file" | "search_text" => {
                tools::inspect_workspace_files(
                    self,
                    request,
                    workspace,
                    state,
                    name,
                    args,
                    cancellation,
                )
                .await
            }
            "find_game_file" => tools::find_game_file(request, args),
            "inspect_existing_text" => {
                let mut result = tools::inspect_existing_text(request, args)?;
                let missing = args["missingGlyphs"].as_str();
                if let (Some(chars), Some(rows)) = (
                    missing.or_else(|| args["selectedGlyphs"].as_str()),
                    result["patchSamples"].as_array(),
                ) && !chars.is_empty()
                    && chars.chars().count() <= 24
                    && !rows.is_empty()
                {
                    let prior: Option<crate::service::glyph_repair::GlyphRepair> = state
                        .extra
                        .get("dialogueFontRepair")
                        .map(|v| serde_json::from_value(v.clone()))
                        .transpose()?;
                    if let Some(check) = &prior
                        && rows.iter().all(|row| {
                            row["baseline"]["resourcePath"].as_str()
                                != Some(check.resource.as_str())
                        })
                    {
                        return Ok(result);
                    }
                    if let Some(check) = &prior
                        && rows.iter().any(|row| {
                            row["id"]
                                .as_str()
                                .is_some_and(|id| check.translations.contains_key(id))
                        })
                        && chars.chars().all(|c| {
                            check.characters.contains(c)
                                && (missing.is_none() || !check.fallback_characters.contains(c))
                        })
                    {
                        if check.binding.is_object() {
                            result["selectedDialogueFont"] = check.binding.clone();
                        }
                        result["feedbackReplay"] = json!({"characters":check.characters,"fontBindingKnown":check.binding.is_object()});
                        return Ok(result);
                    }
                    let reported = rows
                        .iter()
                        .filter_map(|row| Some((row["id"].as_str()?.to_owned(), chars.to_owned())))
                        .collect();
                    if let Some(check) = font::prepare_repair(
                        self,
                        request,
                        &reported,
                        missing.is_none(),
                        prior.as_ref(),
                        cancellation,
                    )
                    .await?
                    {
                        if check.binding.is_object() {
                            result["selectedDialogueFont"] = check.binding.clone();
                        }
                        result["feedbackReplay"] = json!({"characters":check.characters,"fontBindingKnown":check.binding.is_object()});
                        state
                            .extra
                            .insert("dialogueFontRepair".into(), json!(check));
                    }
                }
                Ok(result)
            }
            "inspect_game_launch" => {
                self.helper(
                    &json!({"operation":"inspect_game_launch","root":request.game_directory}),
                    cancellation,
                )
                .await
            }
            "inspect_pe_imports" | "inspect_pe_code" | "inspect_unity_schema" => {
                tools::inspect_native_resource(self, request, workspace, name, args, cancellation)
                    .await
            }
            "adapter_protocol" => {
                state.extra.insert("protocolRead".into(), json!(true));
                Ok(json!({"protocol":crate::protocol::ADAPTER_PROTOCOL}))
            }
            "list_adapters" => self.adapter_list(request, state, args, cancellation),
            "inspect_builtin_adapter" => {
                crate::adaptation_assets::inspect_builtin(self, request, state, args, cancellation)
                    .await
            }
            "try_builtin_adapter" => {
                self.try_builtin_sample(workspace, state, args, cancellation)
                    .await
            }
            "inspect_siglus_game" => {
                crate::service::builtins::inspect_siglus_game(self, request, args, cancellation)
                    .await
            }
            "stage_resources" => {
                let files = strings(args, "files")?;
                let mut result = resources::stage(
                    request,
                    workspace,
                    state,
                    &files,
                    boolean(args, "replace", false)?,
                    cancellation,
                    progress,
                )?;
                if let Some(advice) =
                    font::staged_advice(self, request, workspace, state, cancellation).await
                {
                    result["fontAdvice"] = advice;
                }
                Ok(result)
            }
            "write_file" => editor::write_file(workspace, state, args),
            "replace_text" => editor::replace_text(workspace, state, args),
            "remove_file" => editor::remove_file(workspace, state, args),
            "update_release_files" => tools::update_release_files(workspace, state, args),
            "inspect_adapter_source" => published_reuse::inspect(request, args),
            "copy_adapter" => {
                self.copy_adapter(request, workspace, state, args, cancellation)
                    .await
            }
            "inspect_adapter_component" => self.inspect_component(args, cancellation).await,
            "copy_adapter_components" => {
                components::copy_selected(self, workspace, state, args, cancellation).await
            }
            "search_engine_references" | "inspect_engine_reference" => {
                let result =
                    tools::query_engine_reference(self, workspace, state, name, args, cancellation)
                        .await?;
                tools::remember_reference_sources(state, &result);
                Ok(result)
            }
            "use_engine_reference" => {
                let native = match args.get("nativeTools") {
                    None => false,
                    Some(value) => value
                        .as_bool()
                        .ok_or_else(|| EngineError::Protocol("nativeTools 必须为布尔值".into()))?,
                };
                self.bind_reference(workspace, state, None, native, cancellation)
            }
            "run_engine_python" => {
                tools::run_engine_python(self, request, workspace, state, args, cancellation).await
            }
            "run_tool" => {
                let mut params = args.clone();
                params["operation"] = json!("run_tool");
                params["workspace"] = json!(workspace);
                let inputs = resources::inputs(workspace, state)?;
                let _input_handles = crate::source::lock_inputs(&inputs.files, cancellation)?;
                params["resourcePaths"] = json!(inputs.files);
                self.helper(&params, cancellation).await
            }
            "inspect_engine_component" => describe_engine_components(args),
            "inspect_font_coverage" => font::run(
                workspace,
                state,
                &request.inputs,
                request.baseline_units,
                args,
                cancellation,
            ),
            "run_engine_component" => {
                let mut result = self
                    .run_component(workspace, state, args, cancellation)
                    .await?;
                if result["success"] == true && args["operation"] == "extract" {
                    result["builtinSamples"] = automatic::sample_result(
                        automatic::inspect_directory(
                            self,
                            workspace,
                            state,
                            text(&result, "extractedDirectory")?,
                            cancellation,
                        )
                        .await,
                    );
                }
                Ok(result)
            }
            "compose_adapter_template" => {
                self.compose_template(workspace, state, args, cancellation)
                    .await
            }
            "inspect_engine_knowledge" => {
                tools::inspect_engine_knowledge(self, request, state, args, progress)
            }
            "copy_engine_knowledge_tools" => {
                tools::copy_engine_knowledge_tools(request, workspace, state, args, progress)
            }
            "search_repositories" => {
                tools::search_repositories(self, workspace, state, args, cancellation).await
            }
            "fetch_url" => {
                tools::fetch_research_url(self, workspace, state, args, cancellation).await
            }
            "download_tool" => {
                tools::download_tool(self, workspace, state, args, cancellation, progress).await
            }
            "read_tool_result" => read_tool_result(workspace, state, args),
            "read_session_history" => read_session_history(state, args),
            "finish" => {
                self.finish_adapter(request, workspace, state, args, cancellation)
                    .await
            }
            "checkpoint" => {
                let summary = text(args, "summary")?;
                if !(1..=8000).contains(&summary.encode_utf16().count()) {
                    return Err(EngineError::Protocol(
                        "进度摘要必须在 1 到 8000 字符之间。".into(),
                    ));
                }
                apply_coverage(state, args)?;
                state.checkpoint = summary.into();
                state.notes = summary.into();
                state
                    .record
                    .extra
                    .insert("notesTurn".into(), json!(state.record.total_turns));
                Ok(
                    json!({"saved":true,"summary":state.checkpoint,"nextAction":"继续处理下一项具体实现或验收；完整验收通过后直接 finish。"}),
                )
            }
            "report_blocker" => tools::report_blocker(state, args),
            _ => Err(EngineError::Rejected(format!(
                "此宿主不提供工具 {name}；请使用当前工具清单和 Python 入口。"
            ))),
        }
    }

    async fn try_builtin_sample(
        &self,
        workspace: &Path,
        state: &mut Session,
        args: &Value,
        cancellation: &CancellationToken,
    ) -> Result<Value, EngineError> {
        let requested = text(args, "format")?;
        if components::sample_source(requested)?.is_some() {
            return automatic::component_trials(self, workspace, state, args, cancellation).await;
        }
        let format = crate::vntextpatch::FORMATS
            .iter()
            .copied()
            .find(|format| format.eq_ignore_ascii_case(requested))
            .ok_or_else(|| EngineError::Protocol("未找到该格式的内置解析器。".into()))?;
        let directory = text(args, "directory")?.replace('\\', "/");
        if !matches!(directory.split('/').next(), Some("resources" | "work")) {
            return Err(EngineError::Protocol(
                "试提取目录只能是 resources、work 或它们的子目录。".into(),
            ));
        }

        let files: Vec<_> = strings(args, "files")?
            .into_iter()
            .map(|file| file.replace('\\', "/"))
            .collect();
        let mut source_input = None;
        let check_roundtrip = boolean(args, "checkRoundtrip", true)?;
        let check_translation = boolean(args, "checkTranslation", true)?;
        let mut result = json!({
            "format": format,
            "status": "rejected",
            "stage": "inputs",
            "parseStatus": "not-run",
            "roundtripStatus": if check_roundtrip { "not-run" } else { "skipped" },
            "translationStatus": if check_translation { "not-run" } else { "skipped" },
            "unitCount": 0, "samples": [], "warnings": [], "sourceHashes": {},
            "error": null, "diagnostic": null, "runtimeStatus": "not-tested",
        });
        let mut source_hashes = BTreeMap::new();
        let sample_started = Instant::now();
        let mut sample_bytes = 0_u64;
        let outcome = async {
            if files.is_empty() {
                return Err(EngineError::Rejected(
                    "请明确选择要试提取的样本文件。".into(),
                ));
            }
            if files.len() > MAX_TRIAL_FILES {
                result["status"] = json!("limit-exceeded");
                return Err(EngineError::Rejected(format!(
                    "单次试提取最多 {MAX_TRIAL_FILES} 个完整资源；这不是引擎不受支持的结论。"
                )));
            }
            let selected: BTreeSet<_> = files.iter().map(|file| file.to_lowercase()).collect();
            if selected.len() != files.len() {
                return Err(EngineError::Rejected("样本文件列表包含重复路径。".into()));
            }
            for file in &files {
                if cancellation.is_cancelled() {
                    return Err(EngineError::Cancelled);
                }
                let path = resources::file(workspace, state, &format!("{directory}/{file}"))?;
                sample_bytes = sample_bytes.saturating_add(path.metadata()?.len());
                if sample_bytes > MAX_TRIAL_SAMPLE_BYTES {
                    result["status"] = json!("limit-exceeded");
                    return Err(EngineError::Rejected(format!(
                        "所选样本合计超过单次 {} MiB；这不是引擎不受支持的结论。",
                        MAX_TRIAL_SAMPLE_BYTES / (1024 * 1024)
                    )));
                }
            }
            let source = source_input
                .insert(resources::source(
                    workspace,
                    state,
                    &directory,
                    &files,
                    cancellation,
                )?)
                .directory();
            require_builtin_companions(format, source, &files)?;
            source_hashes = hashes(source, &files)?;
            result["sourceHashes"] = json!(source_hashes);
            result["status"] = json!("failed");
            result["stage"] = json!("parse");
            result["parseStatus"] = json!("failed");
            let mut extract = AdapterRequest::new(OP_EXTRACT, source);
            extract.resource_files = Some(files.clone());
            let extraction =
                automatic::trial_response(self, extract, format, &mut result, cancellation)
                    .await?
                    .extraction
                    .ok_or_else(|| EngineError::Protocol("内置解析器未返回提取结果。".into()))?;
            let units = automatic::record_trial_extraction(extraction, &selected, &mut result)?;

            if check_roundtrip {
                result["stage"] = json!("original-roundtrip");
                result["roundtripStatus"] = json!("failed");
                let temporary = tempfile::tempdir()?;
                let mut build = AdapterRequest::new(OP_BUILD, source);
                build.resource_files = Some(files.clone());
                build.output_directory = Some(temporary.path().into());
                build.translations = Some(BTreeMap::new().into());
                let build =
                    automatic::trial_response(self, build, format, &mut result, cancellation)
                        .await?
                        .build
                        .ok_or_else(|| {
                            EngineError::Protocol("内置解析器未返回原文回填结果。".into())
                        })?;
                automatic::verify_original_sample(
                    temporary.path(),
                    &build,
                    &selected,
                    &files,
                    &source_hashes,
                )?;
                result["roundtripStatus"] = json!("passed");
            }
            if check_translation && !units.is_empty() {
                automatic::check_translation(
                    self,
                    source,
                    format,
                    &files,
                    &units,
                    &mut result,
                    cancellation,
                )
                .await?;
            }
            result["status"] = json!(if units.is_empty() {
                "no-text"
            } else {
                "passed"
            });
            result["stage"] = json!("complete");
            Ok::<_, EngineError>(())
        }
        .await;
        if matches!(outcome, Err(EngineError::Cancelled)) {
            state
                .sample_checks
                .record(sample_started, files.len(), sample_bytes, false);
            return Err(EngineError::Cancelled);
        }
        if let Err(error) = outcome {
            result["error"] = json!(error.to_string());
        }
        if let Some(source) = &source_input
            && !source_hashes.is_empty()
            && hashes(source.directory(), &files).ok().as_ref() != Some(&source_hashes)
        {
            result["status"] = json!("failed");
            result["stage"] = json!("input-integrity");
            result["parseStatus"] = json!("inconclusive");
            result["roundtripStatus"] = json!("inconclusive");
            result["translationStatus"] = json!("inconclusive");
            result["error"] = json!("试提取期间源样本发生变化，结果不能作为验证依据。");
        }
        automatic::remember_trial(state, &directory, &files, &result);
        state
            .sample_checks
            .record(sample_started, files.len(), sample_bytes, false);
        Ok(result)
    }

    fn knowledge_reuse_options(
        &self,
        request: &AdaptationRequest<'_>,
        entry: &Value,
    ) -> Result<Value, EngineError> {
        let family = &entry["family"];
        let family_id = format!("{}.{}", text(family, "kind")?, text(family, "key")?);
        let root = crate::adaptation_context::engine_root(text(family, "key")?);
        let mut published = Vec::new();
        let mut seen = BTreeSet::new();
        for directory in request.source_packages() {
            if let Some(item) = request.indexed_packages.get(directory)
                && item.family != family_id
                && (root.is_none()
                    || crate::adaptation_context::engine_root(
                        item.family
                            .split_once('.')
                            .map_or(&item.family, |(_, key)| key),
                    ) != root)
            {
                continue;
            }
            let Ok(manifest) = PackageManifest::load(directory) else {
                continue;
            };
            let related = root.is_some()
                && root
                    == crate::adaptation_context::engine_root(
                        manifest.family["key"].as_str().unwrap_or(&manifest.id),
                    );
            if (manifest.id == family_id || related)
                && seen.insert((manifest.id.clone(), manifest.version.clone()))
            {
                published.push((
                    manifest.id == family_id,
                    manifest
                        .metadata
                        .get("publishedAt")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                    manifest.id,
                    manifest.version,
                ));
            }
        }
        published.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.3.cmp(&b.3))
        });
        let components = components::related(root.as_deref())?;
        let builtins:Vec<_>=crate::adaptation_context::builtin_catalog().into_iter().filter(|format|root.is_some()&&root==crate::adaptation_context::engine_root(format["format"].as_str().unwrap_or(""))).take(4).map(|format|json!({"format":format["format"],"inspectCall":{"tool":"inspect_builtin_adapter","arguments":{"format":format["format"]}}})).collect();
        Ok(
            json!({"components":components,"publishedAdapters":published.into_iter().take(4).map(|(_,_,id,version)|json!({"sameFamilyOnly":id!=family_id,"id":id,"version":version,"metadataOnly":true,"inspectCall":{"tool":"inspect_adapter_source","arguments":{"id":id,"version":version}},"copyCall":{"tool":"copy_adapter","arguments":{"id":id,"version":version}}})).collect::<Vec<_>>(),"builtInParsers":builtins,"usage":"先查看相关组件的检测入口或已发布实现的文件索引，按层核对当前样本。inspect_adapter_source 可按 path/query 读取片段；copy_adapter(files=[发布路径]) 只复制选定参考到 work/，已有 src 也可使用；不指定 files 的整包复用才要求空 src。仅所选文件读取或复制时核验，不自动加载完整源码。某层不匹配不排除其他模块；接入时核对导入、当前依赖及许可，仍须当前游戏验收。新实现使用 Python。"}),
        )
    }

    fn adaptation_reference(
        &self,
        workspace: &Path,
        _state: &Session,
    ) -> Result<Value, EngineError> {
        let path = resolve_relative(workspace, &workspace_file(ENGINE_REFERENCE_PIN))?;
        read_engine_reference_pin(&path)?;
        self.current_reference()
    }

    fn adapter_list(
        &self,
        request: &AdaptationRequest<'_>,
        state: &mut Session,
        args: &Value,
        cancellation: &CancellationToken,
    ) -> Result<Value, EngineError> {
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_lowercase();
        if boolean(args, "refreshCandidates", false)? {
            state.extra.insert(
                "builtinDiscovery".into(),
                crate::adaptation_context::inspect_builtin_discovery(
                    &request.game_directory,
                    cancellation,
                )?,
            );
            state.extra.insert(
                "builtinDiscoveryObservedAt".into(),
                json!(chrono::Utc::now().to_rfc3339()),
            );
        } else {
            crate::adaptation_context::ensure_builtin_discovery(
                &request.game_directory,
                state,
                cancellation,
            )?;
        }
        let pinned = read_json::<Value>(
            &request
                .package_directory
                .join("games")
                .join(hash_text(&request.game_id))
                .join("active.json"),
        )
        .ok();
        let mut seen = BTreeSet::new();
        let mut packages = Vec::new();
        for directory in request.source_packages() {
            if let Some(item) = request.indexed_packages.get(directory)
                && (if query.is_empty() {
                    !item.matches_game
                } else {
                    !item.search_text.contains(&query)
                })
            {
                continue;
            }
            if let Ok(manifest) = PackageManifest::load(directory)
                && (query.is_empty()
                    || format!("{} {}", manifest.id, manifest.family)
                        .to_lowercase()
                        .contains(&query))
                && seen.insert((manifest.id.clone(), manifest.version.clone()))
            {
                packages.push(json!({"id":manifest.id,"version":manifest.version,"family":manifest.family,"pinned":pinned.as_ref().is_some_and(|pin|pin["id"]==manifest.id&&pin["version"]==manifest.version),"enabledForNewGames":!self.disabled_families.contains(&manifest.id),"awaitingRuntimeConfirmation":request.reference_package_directories.contains(directory),"manifestVersion":manifest.manifest_version,"resourcePatterns":manifest.resource_patterns,"runnable":manifest.manifest_version==4,"inspectCall":{"tool":"inspect_adapter_source","arguments":{"id":manifest.id,"version":manifest.version}}}));
            }
        }
        let builtins: Vec<_> = crate::adaptation_context::builtin_catalog()
            .into_iter()
            .filter(|item| {
                !self
                    .disabled_families
                    .contains(item["id"].as_str().unwrap_or(""))
                    && (query.is_empty()
                        || format!("{} {} {}", item["id"], item["format"], item["name"])
                            .to_lowercase()
                            .contains(&query))
            })
            .collect();
        let components = components::list(&query)?;
        let templates: Vec<_> = crate::adaptation_assets::template_catalog()
            .into_iter()
            .filter(|item| {
                query.is_empty()
                    || format!(
                        "{} {} {}",
                        item["id"], item["format"], item["family"]["name"]
                    )
                    .to_lowercase()
                    .contains(&query)
            })
            .collect();
        let engine_components: Vec<_> = crate::adaptation_assets::engine_components()
            .into_iter()
            .filter(|item| {
                query.is_empty()
                    || format!("{} {}", item["id"], item["format"])
                        .to_lowercase()
                        .contains(&query)
            })
            .collect();
        let mut candidates = state
            .extra
            .get("builtinDiscovery")
            .cloned()
            .unwrap_or(Value::Null);
        if let Some(items) = candidates
            .get_mut("candidates")
            .and_then(Value::as_array_mut)
        {
            items.retain(|item| {
                !self
                    .disabled_families
                    .contains(item["adapterId"].as_str().unwrap_or(""))
            });
        }
        let mut result = json!({"candidates":candidates,"observedAt":state.extra.get("builtinDiscoveryObservedAt"),"regularProbes":state.extra.get("builtinProbes").cloned().unwrap_or(json!([])),"published":packages,"builtIns":builtins,"components":components,"engineComponents":engine_components,"templates":templates,"usage":"候选是本地线索，不代表兼容验证。已发布实现可用 inspect_adapter_source 定向读源码，copy_adapter(files=[发布路径]) 将选定模块参考复制到 work/，不覆盖已有 src。按容器、过滤、脚本、编码、字体和加载分别复用，仅调查不兼容部分。内置解析器用 inspect_builtin_adapter、try_builtin_adapter 小样验证后 copy_adapter。封包用 inspect_engine_component / run_engine_component；文本及运行组件用 inspect_adapter_component、copy_adapter_components。复用仍须当前游戏验收。"});
        for (adapter, support) in crate::service::builtins::adaptation_support() {
            let visible = !self.disabled_families.contains(adapter.id)
                && (query.is_empty() || support.list_search.contains(&query));
            result[support.list_key] = if visible {
                (support.description)()
            } else {
                Value::Null
            };
        }
        Ok(result)
    }

    async fn fetch_url(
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

    fn bind_reference(
        &self,
        workspace: &Path,
        state: &mut Session,
        reference: Option<Value>,
        require_native: bool,
        cancellation: &CancellationToken,
    ) -> Result<Value, EngineError> {
        let reference_path = resolve_relative(workspace, &workspace_file(ENGINE_REFERENCE_PIN))?;
        let existing = read_engine_reference_pin(&reference_path)?;
        let kind = reference
            .as_ref()
            .or_else(|| existing.as_ref().map(|pin| &pin["reference"]))
            .map(ReferenceKind::of)
            .transpose()?
            .unwrap_or(ReferenceKind::Catalog);
        let reference = self.current_reference_for_kind(kind)?;
        self.reference_library(&reference)?;
        let runtime: Value =
            read_json(&self.tools.root.join("python/runtime.json")).map_err(file_error)?;
        let mut pin = json!({"reference":reference,"pythonVersion":"3.14.10","pythonSha256":runtime["archiveSha256"]});
        if existing
            .as_ref()
            .is_none_or(|value| value["nativePinRequired"] == true)
        {
            pin["nativePinRequired"] = json!(true);
        }
        let native_pin_path = resolve_relative(workspace, &workspace_file(native_tools::PIN_PATH))?;
        let has_native_pin = native_pin_path.try_exists()?;
        let uses_native = has_native_pin || require_native;
        let new_native_pin = if has_native_pin {
            let pin: Value = read_json(&native_pin_path).map_err(file_error)?;
            self.updated_native_pin(&pin)?
        } else if require_native {
            Some(self.create_native_pin()?)
        } else {
            None
        };
        let helper_source = self
            .asset_root
            .join("adapters/components/gamel10n_host.py");
        let helper_content = fs::read(&helper_source)?;
        let helper_path = workspace.join("src/tools/gamel10n_host.py");
        if let Some(existing) = &existing
            && (ReferenceKind::of(&existing["reference"])? != kind
                || existing["pythonVersion"] != pin["pythonVersion"]
                || existing["pythonSha256"] != pin["pythonSha256"]
                || existing["nativePinRequired"] != pin["nativePinRequired"])
        {
            return Err(EngineError::Rejected(
                "当前源码使用另一类引擎库或 Python 依赖，请先核实原有依赖".into(),
            ));
        }
        preflight_unmodified(&helper_path, &helper_content)?;
        let mut selection = state.release_files.clone();
        for (path, purpose) in [
            (
                ENGINE_REFERENCE_PIN,
                "记录共享 Python 依赖与引擎工具验收版本。",
            ),
            (
                "tools/gamel10n_host.py",
                "调用宿主原生解析器的 Python 协议桥。",
            ),
        ]
        .into_iter()
        .chain(uses_native.then_some((native_tools::PIN_PATH, native_tools::PIN_PURPOSE)))
        {
            select_release(
                &mut selection,
                ReleaseFile {
                    path: path.into(),
                    role: "runtime".into(),
                    purpose: purpose.into(),
                },
            )?;
        }
        if cancellation.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        if existing.as_ref() != Some(&pin) {
            if existing.is_some() {
                resources::invalidate(state);
            }
            write_json(&reference_path, &pin).map_err(file_error)?;
        }
        if let Some(native_pin) = &new_native_pin {
            write_json(&native_pin_path, native_pin).map_err(file_error)?;
        }
        copy_unmodified(&helper_source, &helper_path)?;
        state.release_files = selection;
        Ok(
            json!({"success":true,"dependency":pin,"nativeTools":uses_native,"helper":"tools/gamel10n_host.py","usage":"Import shared Python modules from python.engines or python.archives. For the NativeAOT parser or components, declare nativeTools=true and call parser(request, format) or component from tools.gamel10n_host."}),
        )
    }

    async fn copy_adapter(
        &self,
        request: &AdaptationRequest<'_>,
        workspace: &Path,
        state: &mut Session,
        args: &Value,
        cancellation: &CancellationToken,
    ) -> Result<Value, EngineError> {
        let id = text(args, "id")?;
        let version = text(args, "version")?;
        if args.get("files").is_some() {
            if args.get("resourceFiles").is_some() {
                return Err(EngineError::Protocol(
                    "复制参考文件时无需指定验收资源".into(),
                ));
            }
            return published_reuse::copy_selected(request, workspace, args, cancellation);
        }
        let scoped = args.get("resourceFiles").is_some();
        if !scoped
            && let Some((adapter, support)) = crate::service::builtins::adaptation_support()
                .find(|(adapter, _)| adapter.id == id && adapter.version == version)
        {
            for file in support.files {
                preflight_unmodified(
                    &workspace.join(workspace_file(file.path)),
                    file.content.as_bytes(),
                )?;
            }
            let reference = support.prepare_reference(self, cancellation).await?;
            self.bind_reference(workspace, state, Some(reference), false, cancellation)?;
            for file in support.files {
                write_unmodified(&workspace.join(workspace_file(file.path)), file.content)?;
                register_release(
                    state,
                    ReleaseFile {
                        path: file.path.into(),
                        role: file.role.into(),
                        purpose: file.purpose.into(),
                    },
                )?;
            }
            return Ok(
                json!({"success": true, "id": adapter.id, "nextAction": support.next_action}),
            );
        }
        if !scoped
            && version == crate::vntextpatch::ADAPTER_VERSION
            && let Some(format) = crate::vntextpatch::catalog_format(id)
        {
            let entry = format!(
                "import json\nimport sys\nfrom tools.gamel10n_host import parser, write_response\nrequest=json.load(sys.stdin)\nwrite_response(request,parser(request,{format:?}))\n"
            );
            preflight_unmodified(&workspace.join("src/adapter.py"), entry.as_bytes())?;
            self.bind_reference(workspace, state, None, true, cancellation)?;
            write_unmodified(&workspace.join("src/adapter.py"), &entry)?;
            register_python(state, "src/adapter.py")?;
            return Ok(
                json!({"success":true,"format":format,"nextAction":"补齐资源发现或容器胶水后执行 test_adapter。"}),
            );
        }
        for directory in request.version_sources(id, version) {
            let Ok(manifest) = PackageManifest::load(directory) else {
                continue;
            };
            if manifest.id == id && manifest.version == version {
                let resource_patterns =
                    published_reuse::resource_scope(&manifest, &request.game_directory, args)?;
                let mut test_arguments = capability::arguments(directory, &manifest);
                if let Some(arguments) = &mut test_arguments {
                    arguments["resourcePatterns"] = json!(resource_patterns);
                }
                let source = workspace.join(ADAPTER_SRC_DIR);
                if source.exists() && (!source.is_dir() || fs::read_dir(&source)?.next().is_some())
                {
                    return Err(EngineError::Rejected(
                        "src 已包含代码。请先检查现有文件，避免覆盖已有开发成果。".into(),
                    ));
                }
                if manifest.manifest_version == PYTHON_MANIFEST_VERSION {
                    manifest.handle(directory)?;
                    let native_pin = directory.join(native_tools::PIN_PATH);
                    if native_pin.is_file() {
                        let pin: Value = read_json(&native_pin).map_err(file_error)?;
                        self.resolve_native_tools(&pin)?;
                    }
                }
                let mut files = Vec::new();
                for relative in manifest.package_files.keys() {
                    if relative.starts_with("src/") || relative.starts_with("tools/") {
                        let target = if manifest.manifest_version == PYTHON_MANIFEST_VERSION {
                            resolve_relative(workspace, &workspace_file(relative))?
                        } else {
                            resolve_relative(&workspace.join("work/legacy"), relative)?
                        };
                        let original = resolve_relative(directory, relative)?;
                        let content = if relative == ENGINE_REFERENCE_PIN
                            && manifest.manifest_version == PYTHON_MANIFEST_VERSION
                        {
                            let mut pin =
                                read_engine_reference_pin(&original)?.ok_or_else(|| {
                                    EngineError::Protocol("缺少适配器依赖记录。".into())
                                })?;
                            let reference = self
                                .current_reference_for_kind(ReferenceKind::of(&pin["reference"])?)?;
                            self.reference_library(&reference)?;
                            pin["reference"] = reference;
                            serde_json::to_vec_pretty(&pin)?
                        } else {
                            fs::read(original)?
                        };
                        preflight_unmodified(&target, &content)?;
                        files.push((target, content));
                    }
                }
                for (target, content) in files {
                    if !target.exists() {
                        if let Some(parent) = target.parent() {
                            fs::create_dir_all(parent)?;
                        }
                        OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(target)?
                            .write_all(&content)?;
                    }
                }
                if manifest.manifest_version == PYTHON_MANIFEST_VERSION {
                    if let Some(selection) = manifest.metadata.get("releaseFiles") {
                        state.release_files = serde_json::from_value(selection.clone())?;
                    } else {
                        for relative in manifest.package_files.keys() {
                            if relative.ends_with(".py") && relative.starts_with("src/") {
                                register_python(state, relative)?;
                            }
                        }
                    }
                    state.resource_patterns = resource_patterns;
                    state.recognition = manifest.recognition;
                    state.family = manifest.family;
                }
                return Ok(
                    json!({"success":true,"legacyReferenceOnly":manifest.manifest_version!=PYTHON_MANIFEST_VERSION,"testArguments":test_arguments,"currentGameAccepted":false,"nextAction":if test_arguments.is_some(){"已复用代码、运行依赖和验收配方；宿主将对已暂存的当前资源验收，失败后只处理能力缺口。来源游戏的验证不授予当前游戏资格。"}else if manifest.manifest_version==PYTHON_MANIFEST_VERSION{"保留既有文本身份与回填方案，修改后重新验收。"}else{"旧 C# 源码保存在 work/legacy，仅供移植参考；实现 src/adapter.py 后完整验收。"}}),
                );
            }
        }
        Err(EngineError::Rejected("没有找到所选适配器版本。".into()))
    }

    async fn inspect_component(
        &self,
        args: &Value,
        cancellation: &CancellationToken,
    ) -> Result<Value, EngineError> {
        components::inspect(self, args, cancellation)
    }

    async fn run_component(
        &self,
        workspace: &Path,
        state: &Session,
        args: &Value,
        cancellation: &CancellationToken,
    ) -> Result<Value, EngineError> {
        let component = text(args, "id")?;
        let spec = crate::adaptation_assets::archive_component_spec(component)
            .ok_or_else(|| EngineError::Protocol("未知封包组件。".into()))?;
        let operation = text(args, "operation")?;
        if !spec.operations.contains(&operation) {
            return Err(EngineError::Protocol("不支持的封包组件操作。".into()));
        }
        if let Some((required, message)) = spec.required_filter
            && args["filter"].as_str() != Some(required)
        {
            return Err(EngineError::Rejected(message.into()));
        }
        let archive = text(args, "archive")?.replace('\\', "/");
        if !archive.starts_with("resources/") && !archive.starts_with("work/") {
            return Err(EngineError::Protocol("组件输入必须是已暂存资源。".into()));
        }
        let archive_path = resources::file(workspace, state, &archive)?;
        let mut component_inputs = BTreeMap::from([(archive, archive_path.clone())]);
        if let Some(maximum) = spec.max_input_bytes
            && archive_path.metadata()?.len() > maximum
        {
            return Err(EngineError::Rejected("封包超过组件输入大小限制。".into()));
        }
        let output_relative = text(args, "output")?.replace('\\', "/");
        if !output_relative.starts_with("work/") {
            return Err(EngineError::Protocol(
                "组件输出必须是 work/ 下的新目录。".into(),
            ));
        }
        let output = resolve_relative(workspace, &output_relative)?;
        if output.exists() {
            return Err(EngineError::Rejected(
                "组件输出目录已存在，请读取已有 manifest.json 或选择新的目录。".into(),
            ));
        }
        if archive_path.starts_with(&output) {
            return Err(EngineError::Protocol("组件输入和输出目录不能重叠。".into()));
        }
        let mut payload = args.clone();
        payload["protocolVersion"] = json!(1);
        payload["component"] = json!(component);
        payload["archive"] = json!(archive_path);
        payload["responseFile"] = json!(output.join("manifest.json"));
        payload["outputDirectory"] = json!(output.join("files"));
        payload["outputFile"] = json!(
            output.join("rebuilt").join(
                archive_path
                    .file_name()
                    .ok_or_else(|| EngineError::Protocol("封包文件名无效。".into()))?
            )
        );
        payload["verifyContents"] = json!(boolean(args, "verifyContents", false)?);
        let mut seen_extra_args = std::collections::BTreeSet::new();
        for declared in crate::adaptation_assets::declared_component_extra_args() {
            if !seen_extra_args.insert(declared.arg) || args.get(declared.arg).is_none() {
                continue;
            }
            let Some(allowed) = spec
                .extra_inputs
                .iter()
                .find(|entry| entry.arg == declared.arg)
            else {
                return Err(EngineError::Protocol(declared.wrong_component_error.into()));
            };
            let relative = text(args, allowed.arg)?.replace('\\', "/");
            let scope_ok = (allowed.allow_resources && relative.starts_with("resources/"))
                || (allowed.allow_work && relative.starts_with("work/"));
            let extension_ok = allowed.extension.is_none_or(|expected| {
                Path::new(&relative)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case(expected))
            });
            if !scope_ok || !extension_ok {
                return Err(EngineError::Protocol(allowed.scope_error.into()));
            }
            let path = resources::file(workspace, state, &relative)?;
            if let Some(message) = allowed.non_overlap_error
                && path.starts_with(&output)
            {
                return Err(EngineError::Protocol(message.into()));
            }
            payload[allowed.arg] = json!(path);
            component_inputs.insert(relative, path);
        }
        if let Some(replacements) = payload
            .get_mut("replacements")
            .and_then(Value::as_object_mut)
        {
            if operation != "rebuild" || replacements.len() > 128 {
                return Err(EngineError::Protocol(
                    "replacements 仅用于 rebuild，最多 128 项。".into(),
                ));
            }
            for (_, value) in replacements.iter_mut() {
                let relative = value
                    .as_str()
                    .ok_or_else(|| EngineError::Protocol("替换文件路径无效。".into()))?;
                if !relative.starts_with("work/") {
                    return Err(EngineError::Protocol("替换文件必须位于 work/。".into()));
                }
                let path = resolve_relative(workspace, relative)?;
                if !path.is_file() || path.starts_with(&output) {
                    return Err(EngineError::Rejected(
                        "替换文件不存在或与输出目录重叠。".into(),
                    ));
                }
                *value = json!(path);
            }
        }
        let _input_handles = crate::source::lock_inputs(&component_inputs, cancellation)?;
        let reference = self.adaptation_reference(workspace, state)?;
        let library = self.reference_library(&reference)?;
        let mut response=self.helper(&json!({"operation":"archive_component","request":payload,"adapters":self.asset_root.join(ADAPTERS_DIR),"library":library}),cancellation).await?;
        response["status"] = json!(if response["success"] == true {
            "passed"
        } else {
            "failed"
        });
        response["version"] = json!(spec.version);
        response["revision"] = reference["revision"].clone();
        response["manifest"] = json!(format!("{output_relative}/manifest.json"));
        response["runtimeStatus"] = json!("not-tested");
        if response["success"] == true && operation == "extract" {
            response["extractedDirectory"] = json!(format!("{output_relative}/files"));
            for &(field, file_name) in spec.output_path_fields {
                if response[field] == file_name {
                    response[field] = json!(format!("{output_relative}/{file_name}"));
                }
            }
        }
        if response["success"] == true && operation == "rebuild" {
            response["rebuiltArchive"] = json!(format!(
                "{output_relative}/rebuilt/{}",
                archive_path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
            ));
        }
        Ok(response)
    }

    async fn compose_template(
        &self,
        workspace: &Path,
        state: &mut Session,
        args: &Value,
        cancellation: &CancellationToken,
    ) -> Result<Value, EngineError> {
        let id = text(args, "id")?;
        let template = crate::adaptation_assets::template_catalog()
            .into_iter()
            .find(|template| template["id"] == id)
            .ok_or_else(|| EngineError::Protocol("未知组合模板。".into()))?;
        let composition = crate::adaptation_assets::template_composition(id)
            .ok_or_else(|| EngineError::Protocol("未知组合模板。".into()))?;
        if let Some((required, message)) = composition.required_filter
            && args.get("filter").and_then(Value::as_str) != Some(required)
        {
            return Err(EngineError::Rejected(message.into()));
        }
        let module = composition.module;
        let main_args = if composition.pass_template_id_to_main {
            format!("{id:?}")
        } else {
            String::new()
        };
        let entry =
            format!("import sys\nfrom tools.{module} import main\nsys.exit(main({main_args}))\n");
        let refresh = args["refreshRuntime"] == true;
        if refresh
            && (!state.objective.eq_ignore_ascii_case("repair")
                || state
                    .extra
                    .get("automaticTemplate")
                    .and_then(|v| v["templateId"].as_str())
                    != Some(id)
                || fs::read(workspace.join("src/adapter.py"))? != entry.as_bytes())
        {
            return Err(EngineError::Rejected(
                "更新共享组件需要同一组合模板的修复任务和原有模板入口。".into(),
            ));
        }
        self.bind_reference(
            workspace,
            state,
            None,
            composition.bind_vntextpatch_reference,
            cancellation,
        )?;
        let patterns = args
            .get("resourcePatterns")
            .cloned()
            .unwrap_or_else(|| template["resourcePatterns"].clone());
        if composition.writes_template_config {
            let config = json!({"schemaVersion":1,"templateId":id,"templateVersion":1,"format":template["format"],"archiveComponent":template["archiveComponent"],"filter":args.get("filter"),"scriptExtensions":template["scriptExtensions"],"resourcePatterns":patterns});
            write_json(&workspace.join("src/tools/adapter-template.json"), &config)
                .map_err(file_error)?;
            register_release(
                state,
                ReleaseFile {
                    path: "tools/adapter-template.json".into(),
                    role: "runtime".into(),
                    purpose: "固定资源、容器与脚本组合模板。".into(),
                },
            )?;
        }
        for relative in composition.component_files {
            let source = self.asset_root.join(ADAPTERS_DIR).join(relative);
            // Published templates import their components as siblings under tools/.
            let file = relative.rsplit_once('/').map_or(relative, |(_, name)| name);
            let target = workspace.join("src/tools").join(file);
            if refresh && target.is_file() && fs::read(&source)? != fs::read(&target)? {
                let hash = gamel10n_translation::files::hash_file(&target).map_err(file_error)?;
                let previous = workspace
                    .join("work/previous-template-runtime")
                    .join(hash)
                    .join(file);
                copy_unmodified(&target, &previous)?;
                fs::copy(&source, &target)?;
            } else {
                copy_unmodified(&source, &target)?;
            }
            register_release(
                state,
                ReleaseFile {
                    path: format!("tools/{file}"),
                    role: "runtime".into(),
                    purpose: "固定组合模板实现与封包处理。".into(),
                },
            )?;
        }
        if !composition.optional_components.is_empty() {
            components::copy_available(self, workspace, state, composition.optional_components)?;
        }
        if composition.embedded_script_template {
            write_unmodified(
                &workspace.join("src/tools/script_template.py"),
                include_str!("../python/script_template.py"),
            )?;
            register_release(
                state,
                ReleaseFile {
                    path: "tools/script_template.py".into(),
                    role: "runtime".into(),
                    purpose: "复用原生解析器的完整资源组合模板。".into(),
                },
            )?;
        }
        write_unmodified(&workspace.join("src/adapter.py"), &entry)?;
        register_python(state, "src/adapter.py")?;
        state.resource_patterns = serde_json::from_value(patterns)?;
        if !refresh || state.recognition.is_none() {
            state.recognition = serde_json::from_value(template["recognition"].clone())?;
        }
        let limitations = composition.limitations;
        let files = components::visible_release_files(&state.release_files);
        Ok(json!({
            "success":true,"template":template,
            "files":files.clone().map(|file|format!("src/{}",file.path)).collect::<Vec<_>>(),
            "releaseFiles":files.collect::<Vec<_>>(),
            "testArguments":{"kind":"template","key":id,"name":template["family"]["name"],"resourcePatterns":state.resource_patterns},
            "limitations":limitations,"nextAction":"暂存与规则匹配的真实资源，用返回的 testArguments 调用完整 test_adapter"
        }))
    }

    async fn test_adapter(
        &self,
        request: &AdaptationRequest<'_>,
        workspace: &Path,
        state: &mut Session,
        args: &Value,
        cancellation: &CancellationToken,
        progress: ProgressCallback<'_>,
    ) -> Result<Value, EngineError> {
        let scope = repair::Scope::from_args(args);
        repair::begin(state, &scope);
        // Full verification also runs inside the desktop's small worker stack.
        let result = Box::pin(verification::test_adapter(
            self,
            request,
            workspace,
            state,
            args,
            cancellation,
            progress,
        ))
        .await;
        let implementation = workspace_fingerprint(workspace, state).unwrap_or_default();
        match result {
            Ok(mut result) => {
                repair::observe(state, scope, &implementation, &result);
                result["repairTickets"] = repair::packet(state);
                Ok(result)
            }
            Err(error @ (EngineError::Cancelled | EngineError::Isolation(_))) => Err(error),
            Err(error) => {
                let stage = if VERIFICATION_CACHE_KEYS.iter().any(|key| {
                    state
                        .extra
                        .get(*key)
                        .is_some_and(|cache| cache["compilationError"].is_string())
                }) {
                    "compilation"
                } else {
                    "preparation"
                };
                let issue = crate::VerificationIssue::from_error(stage, &error);
                repair::observe(
                    state,
                    scope,
                    &implementation,
                    &json!({"passed":false,"issues":[issue],"diagnostics":[error.to_string()]}),
                );
                Err(error)
            }
        }
    }

    async fn finish_adapter(
        &self,
        request: &AdaptationRequest<'_>,
        workspace: &Path,
        state: &mut Session,
        args: &Value,
        cancellation: &CancellationToken,
    ) -> Result<Value, EngineError> {
        let summary = text(args, "summary")?;
        if summary.trim().is_empty() {
            return Err(EngineError::Rejected("发布说明不能为空。".into()));
        }
        if request.improve_existing
            && !(request.objective.eq_ignore_ascii_case("repair")
                && !request.baseline_units.is_empty())
            && state.text_coverage["samples"]
                .as_array()
                .is_none_or(|samples| samples.is_empty())
        {
            return Err(EngineError::Rejected("继续完善已有适配器时，请在 test_adapter 提供独立定位的 coverageSamples，确认反馈涉及的原文和字段已正确提取。".into()));
        }
        let package = state
            .verified_package
            .as_ref()
            .ok_or_else(|| EngineError::Rejected("没有通过完整验收的适配器，不能发布。".into()))?;
        if state
            .extra
            .get("rustVerifiedContextFingerprint")
            .and_then(Value::as_str)
            != Some(
                verification_context(
                    request,
                    state,
                    package["fixedEncodingTarget"]
                        .as_str()
                        .and(request.inputs.target_language.as_deref()),
                )?
                .as_str(),
            )
        {
            return Err(EngineError::Rejected(
                "验收版本、适配目标或已有文本基线发生变化，请重新完整验收。".into(),
            ));
        }
        let implementation = workspace_fingerprint(workspace, state)?;
        if state.verified_fingerprint.as_deref() != Some(&implementation) {
            return Err(EngineError::Rejected(
                "适配器、依赖或已知覆盖发生变化，请重新完整验收。".into(),
            ));
        }
        if state
            .extra
            .get("rustVerifiedCoverageFingerprint")
            .and_then(Value::as_str)
            != Some(&hash_text(&state.text_coverage["samples"].to_string()))
        {
            return Err(EngineError::Rejected(
                "覆盖锚点或遗漏记录发生变化，请重新验收。".into(),
            ));
        }
        let resources: Vec<String> = serde_json::from_value(package["resourceFiles"].clone())?;
        let expected: BTreeMap<String, String> =
            serde_json::from_value(package["resourceHashes"].clone())?;
        if verification::input_hashes(
            &request.game_directory,
            &resources.iter().cloned().collect(),
            &request.inputs,
            &mut verification::FingerprintStats::default(),
        )? != expected
        {
            return Err(EngineError::Rejected(
                "制作输入发生变化，请重新验收。".into(),
            ));
        }
        let pending = coverage_list(state, "pending");
        if small_extraction_needs_review(request, state)
            && (!pending.is_empty()
                || state.text_coverage["samples"]
                    .as_array()
                    .is_none_or(Vec::is_empty)
                || args["smallGameEvidence"]
                    .as_str()
                    .is_none_or(|evidence| evidence.trim().is_empty()))
        {
            return Err(EngineError::Rejected(format!(
                "仅提取 {} 条文本，主要文本覆盖尚未确认，不能发布；allowPartial 不能跳过此检查。继续调查主要脚本和封包；若确为小体量游戏，先提供通过完整验收的 coverageSamples，再用 smallGameEvidence 说明主要文本资源、规模及排除遗漏的依据，且不能仍有已知文字遗漏。",
                state.verification.as_ref().map_or(0, |result| result.units)
            )));
        }
        if !pending.is_empty()
            && !args
                .get("allowPartial")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        {
            return Err(EngineError::Rejected(
                "仍有已知覆盖遗漏；完成当前目标或明确 allowPartial 并在 summary 披露。".into(),
            ));
        }
        let source = verification::build_directory(workspace, &implementation).join("package");
        let (manifest, handle) = verification::checked_package(&source, package)?;
        let game = request
            .inputs
            .inventory(Inventory::scan(&request.game_directory)?)?;
        if manifest.recognition.is_some()
            && game
                .recognize_with(manifest.recognition.as_ref(), &|relative| {
                    request.inputs.file(&request.game_directory, relative).ok()
                })
                .0
                == crate::discovery::RecognitionStatus::NoMatch
        {
            return Err(EngineError::Rejected(
                "声明的必要识别条件不再符合实际游戏，请重新验收。".into(),
            ));
        }
        let probe = self
            .probe_bounded_with_inputs(
                &handle,
                &request.game_directory,
                &manifest.resources(&game),
                &request.inputs,
                cancellation,
            )
            .await?
            .ok_or_else(|| {
                EngineError::Rejected("适配器不再识别制作输入，请重新完整验收。".into())
            })?;
        request
            .inputs
            .fixed_output_encoding_target(&handle, Some(&probe))?;
        if probe.required_files != resources
            || package["probeContext"] != json!(probe.request_context())
        {
            return Err(EngineError::Rejected(
                "游戏必需资源或探测上下文发生变化，请重新暂存并完整验收。".into(),
            ));
        }
        let display_dependencies = self.display_verification_fingerprint(
            &handle,
            &request.game_directory,
            &resources,
            &request.inputs,
        )?;
        if package["displayDependencyFingerprint"].as_str() != display_dependencies.as_deref() {
            return Err(EngineError::Rejected(
                "独立显示检查依赖发生变化，请重新完整验收。".into(),
            ));
        }
        if let Some(profile) =
            crate::launch_companions::missing_locale_profile(&resources, |path| {
                Ok(!request.inputs.excludes(path)
                    && request
                        .inputs
                        .file(&request.game_directory, path)?
                        .is_file())
            })?
        {
            return Err(EngineError::Rejected(format!(
                "所选程序有转区配置尚未纳入验证，请 stage_resources 并声明资源发现规则：{profile}"
            )));
        }
        let destination = resolve_relative(
            &request.package_directory.join("packages"),
            &format!("{}/{}", manifest.id, manifest.version),
        )?;
        fs::create_dir_all(&destination)?;
        for relative in manifest.package_files.keys() {
            copy_unmodified(
                &resolve_relative(&source, relative)?,
                &resolve_relative(&destination, relative)?,
            )?;
        }
        copy_unmodified(
            &source.join("package.json"),
            &destination.join("package.json"),
        )?;
        if let Some(verification) = &state.verification {
            let mut report = serde_json::to_value(verification)?;
            if small_extraction_needs_review(request, state) {
                report["smallGameEvidence"] = args["smallGameEvidence"].clone();
                report["coverageSamples"] = state.text_coverage["samples"].clone();
            }
            write_json(&destination.join("verification.json"), &report).map_err(file_error)?;
            capability::publish(&destination, &manifest, verification)?;
        }
        verification::checked_package(&destination, package)?;
        let runtime_checks = coverage_list(state, "runtimeChecks");
        state.summary = format!(
            "{}{}{}{}",
            if pending.is_empty() {
                ""
            } else {
                "已发布部分文字支持；仍有未覆盖内容。\n"
            },
            first_chars(summary.trim(), 2000),
            if pending.is_empty() {
                String::new()
            } else {
                format!("\n已知未覆盖内容：{}", pending.join("；"))
            },
            if runtime_checks.is_empty() {
                String::new()
            } else {
                format!("\n运行效果待验证：{}", runtime_checks.join("；"))
            }
        );
        state.next_action = "可以提取文本、选择试译并检查游戏显示；静态验收未运行游戏。".into();
        Ok(
            json!({"success":true,"packageDirectory":destination,"id":manifest.id,"version":manifest.version,"summary":state.summary,"runtimeTested":false,"coverageStatus":if !pending.is_empty(){"partial"}else if state.text_coverage["samples"].as_array().is_some_and(|samples|!samples.is_empty()){"samples-verified"}else{"not-assessed"},"pendingCoverage":pending,"runtimeChecks":runtime_checks}),
        )
    }
}

fn same_directory(a: &Path, b: &Path) -> bool {
    a.canonicalize()
        .unwrap_or_else(|_| a.into())
        .to_string_lossy()
        .eq_ignore_ascii_case(
            &b.canonicalize()
                .unwrap_or_else(|_| b.into())
                .to_string_lossy(),
        )
}
fn copy_knowledge_sources(
    workspace: &Path,
    id: &str,
    revision: &str,
    files: &serde_json::Map<String, Value>,
) -> Result<Vec<String>, EngineError> {
    let prefix = format!(
        "work/engine-knowledge/{id}/{}/",
        revision
            .get(..12)
            .ok_or_else(|| EngineError::Protocol("经验版本无效。".into()))?
    );
    let mut copied = Vec::new();
    for (relative, content) in files {
        let relative = format!("{prefix}{relative}");
        let path = resolve_relative(workspace, &relative)?;
        let content = content
            .as_str()
            .ok_or_else(|| EngineError::Protocol("经验源码必须是文本。".into()))?;
        if path.is_file() && fs::read(&path)? != content.as_bytes() {
            return Err(EngineError::Rejected(format!(
                "目标辅助源码已修改，未覆盖：{relative}"
            )));
        }
        copied.push(relative);
    }
    for (relative, content) in files {
        write_unmodified(
            &resolve_relative(workspace, &format!("{prefix}{relative}"))?,
            content
                .as_str()
                .ok_or_else(|| EngineError::Protocol("经验源码必须是文本。".into()))?,
        )?;
    }
    Ok(copied)
}
fn knowledge_candidates(
    _request: &AdaptationRequest<'_>,
    state: &Session,
) -> Result<Vec<String>, EngineError> {
    Ok(crate::adaptation_context::knowledge_candidates(state))
}

fn report_knowledge(
    state: &mut Session,
    entry: &Value,
    id: &str,
    tool: Option<&str>,
    progress: ProgressCallback<'_>,
) {
    if !state
        .reported_knowledge
        .insert((id.into(), tool.unwrap_or("").into()))
    {
        return;
    }
    let name = [
        entry["title"].as_str(),
        entry["name"].as_str(),
        entry["family"]["name"].as_str(),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .find(|name| !name.is_empty())
    .unwrap_or(id);
    let name: String = name
        .chars()
        .take(160)
        .collect::<String>()
        .replace(['\r', '\n'], " ");
    let label = if name == id {
        name
    } else {
        format!("{name}（{id}）")
    };
    if let Some(progress) = progress {
        progress(EngineProgress {
            translation_preview: None,
            stage: if tool.is_some() {
                "复用经验工具"
            } else {
                "参考引擎经验"
            }
            .into(),
            message: if let Some(tool) = tool {
                format!("已复制经验辅助工具：{label} / {tool}。")
            } else {
                format!("模型已读取引擎经验：{label}。")
            },
            message_from_model: false,
            usage: state.usage.clone(),
            status_only: false,
            tool_name: Some(
                if tool.is_some() {
                    "copy_engine_knowledge_tools"
                } else {
                    "inspect_engine_knowledge"
                }
                .into(),
            ),
            turn: state.total_turns,
            api_requests: Some(state.api_requests()),
            api_requests_estimated: state.api_requests_estimated(),
            progress_note: state.progress_note.clone(),
            last_breakthrough: state
                .extra
                .get("lastBreakthrough")
                .cloned()
                .unwrap_or_default(),
        });
    }
}

fn failed_result(
    state: &mut Session,
    error: &EngineError,
    summary: &str,
    diagnostics: Vec<String>,
) -> AdaptationResult {
    if matches!(error, EngineError::Cancelled) {
        return result(
            state,
            AdaptationStatus::Cancelled,
            "任务已取消，现有进度已保留。",
            diagnostics,
        );
    }
    let mut completed = result(state, AdaptationStatus::Failed, summary, diagnostics);
    let failure = AdaptationFailure::from_error(error);
    state.next_action.clone_from(&failure.next_action);
    completed.next_action.clone_from(&failure.next_action);
    completed.failure = Some(failure);
    completed
}

fn result(
    state: &mut Session,
    status: AdaptationStatus,
    summary: &str,
    diagnostics: Vec<String>,
) -> AdaptationResult {
    state.last_status = status;
    if !matches!(
        status,
        AdaptationStatus::WaitingForUser | AdaptationStatus::Unsupported
    ) {
        state.extra.remove("blocker");
    }
    state.summary = summary.into();
    let (next_action, next_action_from_model) = match status {
        AdaptationStatus::Activated | AdaptationStatus::Reused => (
            "选择少量文本试译，生成并安装补丁后进游戏确认显示效果。",
            false,
        ),
        AdaptationStatus::WaitingForUser | AdaptationStatus::Unsupported
            if !state.next_action.is_empty() =>
        {
            (state.next_action.as_str(), true)
        }
        AdaptationStatus::Unavailable => ("使用带工具链的完整发行包，再继续适配。", false),
        AdaptationStatus::Incomplete => ("点击“继续智能识别”沿用现有源码和调查结果。", false),
        AdaptationStatus::Failed => (
            "根据错误信息处理问题，再点击“继续智能识别”；已有代码和已提交步骤会继续使用。",
            false,
        ),
        _ => (
            "点击“继续智能识别”，按项目当前的分析预算继续处理已保存的进度。",
            false,
        ),
    };
    state.next_action = next_action.into();
    AdaptationResult {
        status,
        adapter: None,
        usage: state.usage.clone(),
        api_requests: Some(state.api_requests()),
        api_requests_estimated: state.api_requests_estimated(),
        summary: state.summary.clone(),
        next_action: state.next_action.clone(),
        next_action_from_model,
        diagnostics,
        failure: None,
        pending_coverage: coverage_list(state, "pending"),
        pending_runtime_checks: coverage_list(state, "runtimeChecks"),
        progress_note: state.progress_note.clone(),
        last_breakthrough: state
            .extra
            .get("lastBreakthrough")
            .cloned()
            .unwrap_or_default(),
        blocker: state.extra.get("blocker").cloned().unwrap_or_default(),
        verification: state
            .verification
            .as_ref()
            .map(|verification| {
                json!({
                    "passed": verification.passed,
                    "originalRoundtripPassed": verification.original_roundtrip_passed,
                    "runtimeTested": verification.runtime_tested,
                    "diagnostics": verification.diagnostics,
                    "units": verification.units,
                })
            })
            .unwrap_or_default(),
        verified_extraction: if matches!(status, AdaptationStatus::Activated) {
            state
                .verification
                .as_mut()
                .filter(|verification| {
                    verification.passed && verification.original_roundtrip_passed
                })
                .and_then(|verification| verification.verified_extraction.take())
        } else {
            None
        },
    }
}
async fn save_session(path: &Path, state: &mut Session) -> Result<(), EngineError> {
    session_store::save(path, state).await
}
pub(crate) fn file_error(error: impl std::fmt::Display) -> EngineError {
    EngineError::Protocol(error.to_string())
}
fn trace(request: &AdaptationRequest<'_>, mut entry: Value) -> Result<(), EngineError> {
    let directory = request.project_directory.join("logs");
    fs::create_dir_all(&directory)?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(directory.join(format!(
            "adaptation-{}.jsonl",
            chrono::Local::now().format("%Y%m%d")
        )))?;
    let run_id = entry
        .as_object_mut()
        .and_then(|entry| entry.remove("runId"));
    serde_json::to_writer(
        &mut file,
        &json!({"schemaVersion":2,"runId":run_id,"at":chrono::Utc::now().to_rfc3339(),"turn":entry.get("turn").cloned().unwrap_or(json!(0)),"entry":entry}),
    )?;
    file.write_all(b"\n")?;
    Ok(())
}
pub(crate) fn text<'a>(args: &'a Value, key: &str) -> Result<&'a str, EngineError> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| EngineError::Protocol(format!("缺少字符串参数：{key}")))
}
pub(crate) fn number(
    args: &Value,
    key: &str,
    default: u64,
    min: u64,
    max: u64,
) -> Result<u64, EngineError> {
    let value = args
        .get(key)
        .map(|value| {
            value
                .as_u64()
                .ok_or_else(|| EngineError::Protocol(format!("{key} 必须是整数。")))
        })
        .transpose()?
        .unwrap_or(default);
    if !(min..=max).contains(&value) {
        return Err(EngineError::Protocol(format!("{key} 超出允许范围。")));
    }
    Ok(value)
}
fn boolean(args: &Value, key: &str, default: bool) -> Result<bool, EngineError> {
    args.get(key)
        .map(|value| {
            value
                .as_bool()
                .ok_or_else(|| EngineError::Protocol(format!("{key} 必须为布尔值。")))
        })
        .transpose()
        .map(|value| value.unwrap_or(default))
}
fn strings(args: &Value, key: &str) -> Result<Vec<String>, EngineError> {
    let values: Vec<String> = serde_json::from_value(
        args.get(key)
            .cloned()
            .ok_or_else(|| EngineError::Protocol(format!("缺少数组参数：{key}")))?,
    )?;
    if values.len() > 1024 {
        return Err(EngineError::Protocol("数组参数过长。".into()));
    }
    Ok(values)
}
fn tool_root(
    request: &AdaptationRequest<'_>,
    workspace: &Path,
    args: &Value,
) -> Result<PathBuf, EngineError> {
    match args
        .get("root")
        .and_then(Value::as_str)
        .unwrap_or("workspace")
    {
        "game" | "installed" => Ok(request.game_directory.clone()),
        "workspace" => Ok(workspace.into()),
        _ => Err(EngineError::Protocol(
            "root 必须是 game、installed 或 workspace。".into(),
        )),
    }
}
fn tool_file(
    request: &AdaptationRequest<'_>,
    workspace: &Path,
    args: &Value,
    relative: &str,
) -> Result<PathBuf, EngineError> {
    let root = tool_root(request, workspace, args)?;
    if args["root"] == "game" {
        request.inputs.file(&root, relative)
    } else {
        let local = resolve_relative(&root, relative)?;
        if root == workspace
            && !local.is_file()
            && let Some(relative) = relative.strip_prefix("resources/")
        {
            request.inputs.file(&request.game_directory, relative)
        } else {
            Ok(local)
        }
    }
}
fn write_path(root: &Path, relative: &str) -> Result<PathBuf, EngineError> {
    let normalized = relative.replace('\\', "/");
    let relative = normalized.as_str();
    if !relative.starts_with("src/") && !relative.starts_with("work/") {
        return Err(EngineError::Protocol("只能修改 src/ 或 work/。".into()));
    }
    if components::is_release_source(relative) {
        return Err(EngineError::Rejected(
            "预编译组件的随附源码由宿主管理，请通过组件接口接入".into(),
        ));
    }
    if [".cs", ".csproj"]
        .iter()
        .any(|extension| relative.to_ascii_lowercase().ends_with(extension))
    {
        return Err(EngineError::Rejected(
            "新适配器使用 Python，C# 只保留作参考资料。".into(),
        ));
    }
    resolve_relative(root, relative)
}
pub(crate) fn workspace_file(relative: &str) -> String {
    if relative.starts_with("tools/") {
        format!("src/{relative}")
    } else {
        relative.into()
    }
}
fn written_selection(
    state: &Session,
    relative: &str,
    args: &Value,
) -> Result<Vec<ReleaseFile>, EngineError> {
    let mut next = state.release_files.clone();
    if args.get("releaseRole").is_some() {
        if !relative.starts_with("src/") {
            return Err(EngineError::Protocol(
                "只有 src/ 中的正式实现或依赖可以登记发布；分析材料保留在 work/。".into(),
            ));
        }
        select_release(
            &mut next,
            ReleaseFile {
                path: if relative.starts_with("src/tools/") {
                    relative.trim_start_matches("src/").into()
                } else {
                    relative.into()
                },
                role: text(args, "releaseRole")?.into(),
                purpose: text(args, "purpose")?.into(),
            },
        )?;
    } else if is_python_source(relative) {
        select_release(
            &mut next,
            ReleaseFile {
                path: relative.into(),
                role: "source".into(),
                purpose: "可复用 Python 适配器源码。".into(),
            },
        )?;
    }
    Ok(next)
}
fn register_python(state: &mut Session, relative: &str) -> Result<(), EngineError> {
    register_release(
        state,
        ReleaseFile {
            path: relative.into(),
            role: "source".into(),
            purpose: "可复用 Python 适配器源码。".into(),
        },
    )
}
fn register_release(state: &mut Session, file: ReleaseFile) -> Result<(), EngineError> {
    select_release(&mut state.release_files, file)
}

fn is_python_source(path: &str) -> bool {
    path.starts_with("src/") && !path.starts_with("src/tools/") && path.ends_with(".py")
}

fn select_release(files: &mut Vec<ReleaseFile>, file: ReleaseFile) -> Result<(), EngineError> {
    resolve_relative(Path::new("."), &file.path)?;
    let valid_path = match file.role.as_str() {
        "source" => is_python_source(&file.path),
        "runtime" | "asset" | "license" => file.path.starts_with("tools/"),
        _ => false,
    };
    if file.purpose.trim().is_empty() || file.purpose.encode_utf16().count() > 240 || !valid_path {
        return Err(EngineError::Protocol("发布路径、用途或角色无效。".into()));
    }
    if let Some(previous) = files
        .iter_mut()
        .find(|previous| previous.path.eq_ignore_ascii_case(&file.path))
    {
        *previous = file;
        return Ok(());
    }
    if files.len() >= 512 {
        return Err(EngineError::Protocol("最多选择 512 个发布输入。".into()));
    }
    files.push(file);
    Ok(())
}
fn copy_unmodified(source: &Path, destination: &Path) -> Result<(), EngineError> {
    let content = fs::read(source)?;
    if destination.is_file() {
        if fs::read(destination)? != content {
            return Err(EngineError::Rejected(format!(
                "目标已有不同内容，请先检查现有实现：{}",
                destination.display()
            )));
        }
        return Ok(());
    }
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(destination, content)?;
    Ok(())
}
fn preflight_unmodified(path: &Path, content: &[u8]) -> Result<(), EngineError> {
    if path.is_dir() || (path.is_file() && fs::read(path)? != content) {
        return Err(EngineError::Rejected(format!(
            "目标已有不同内容，请先检查现有实现：{}",
            path.display()
        )));
    }
    let mut parent = path.parent();
    while let Some(directory) = parent {
        if directory.is_file() {
            return Err(EngineError::Rejected(format!(
                "目标目录被文件占用：{}",
                directory.display()
            )));
        }
        parent = directory.parent();
    }
    Ok(())
}
fn write_unmodified(path: &Path, content: &str) -> Result<(), EngineError> {
    if path.is_file() && fs::read(path)? != content.as_bytes() {
        return Err(EngineError::Rejected(
            "已有不同源码，复制操作未覆盖修改。".into(),
        ));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, content)?;
    Ok(())
}
fn describe_engine_components(args: &Value) -> Result<Value, EngineError> {
    let mut components = crate::adaptation_assets::engine_components();
    if args.get("id").is_some() {
        let id = text(args, "id")?;
        components.retain(|component| component["id"] == id);
        if components.is_empty() {
            return Err(EngineError::Rejected(format!("未知引擎组件：{id}")));
        }
    }
    const BYTES_PER_MIB: u64 = 1024 * 1024;
    Ok(json!({
        "components":components,
        "dependencies":["Shared Python 3.14.10","Installed shared GalTransl library; standard library only, no pip or runtime downloads."],
        "limits":{
            "xp3ArchiveMiB":crate::adaptation_assets::MAX_XP3_ARCHIVE_BYTES / BYTES_PER_MIB,
            "indexedArchiveIndexMiB":crate::adaptation_assets::MAX_ARCHIVE_MANIFEST_BYTES / BYTES_PER_MIB,
            "selectedMemberMiB":MAX_TRIAL_SAMPLE_BYTES / BYTES_PER_MIB,
            "selectedTotalMiB":crate::adaptation_assets::MAX_TEMPLATE_TOTAL_BYTES / BYTES_PER_MIB,
            "entries":crate::adaptation_assets::MAX_ARCHIVE_ENTRIES,
            "memberNamesMiB":crate::adaptation_assets::MAX_MEMBER_NAMES_BYTES / BYTES_PER_MIB,
        },
        "input":"run_engine_component: id, operation, archive (resources/ or work/), output (new work/ directory). Optional members or lowercase extensions select extraction. Rebuild replacements map exact member names to work/ files. XP3 requires filter=none. Encrypted KIF uses a staged keyExecutable. Whale DAT v2 accepts gameTitle for scripts and filenameManifest under work/ for assets.",
        "output":"Bounded summary plus work/<output>/manifest.json with resolved member names and lengths. Inspection reads the index, plus a few member prefixes when verifying an encrypted KIF filename key. Unread member SHA256 is null. verifyContents=true hashes members within the component's limits. readBytes records actual source reads. Extract writes files/. Supported rebuilds write rebuilt/<original filename> and verify member contents.",
        "usage":"Stage a real archive, then call the component directly; no Python wrapper or model-generated parser is needed. Use try_builtin_adapter on extracted scripts. Component success is structural evidence, not runtime or adapter acceptance."
    }))
}
fn validate_family(kind: &str, key: &str, name: &str) -> Result<(), EngineError> {
    if !crate::discovery::valid_family_kind(kind)
        || key.is_empty()
        || key.len() > 80
        || !key
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b".-".contains(&byte))
        || name.trim().is_empty()
    {
        return Err(EngineError::Protocol(
            "引擎家族必须使用 engine/template 和稳定格式键，不能使用游戏名。".into(),
        ));
    }
    Ok(())
}
fn workspace_fingerprint(workspace: &Path, state: &Session) -> Result<String, EngineError> {
    let files: BTreeMap<_, _> = state
        .release_files
        .iter()
        .map(|file| {
            Ok((
                file.path.clone(),
                hash_file(&resolve_relative(workspace, &workspace_file(&file.path))?)
                    .map_err(file_error)?,
            ))
        })
        .collect::<Result<_, EngineError>>()?;
    Ok(hash_text(&serde_json::to_string(
        &json!({"hostRevision":2,"files":files,"selection":state.release_files,"patterns":state.resource_patterns,"recognition":state.recognition,"family":state.family}),
    )?))
}
fn verification_context(
    request: &AdaptationRequest<'_>,
    state: &Session,
    fixed_encoding_target: Option<&str>,
) -> Result<String, EngineError> {
    let mut hash = Sha256::new();
    let mut serializer = serde_json::Serializer::new(&mut hash);
    let mut context = serializer.serialize_map(None)?;
    context.serialize_entry("verifierRevision", &verification::VERIFIER_REVISION)?;
    context.serialize_entry("objective", &request.objective)?;
    if let Some(language) = fixed_encoding_target {
        context.serialize_entry("fixedEncodingTarget", language)?;
    }
    context.serialize_entry("baseline", request.baseline_units)?;
    if let Some(translations) = &request.inputs.failed_build_translations {
        context.serialize_entry("failedBuildTranslations", translations.as_ref())?;
        context.serialize_entry("failedBuildTargetLanguage", &request.inputs.target_language)?;
    }
    if let Some(check) = state.extra.get("dialogueFontRepair") {
        context.serialize_entry("dialogueFontRepair", check)?;
    }
    context.end()?;
    Ok(format!("{:x}", hash.finalize()))
}
fn safe_call_id(id: &str) -> String {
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

fn read_session_history(state: &Session, args: &Value) -> Result<Value, EngineError> {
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

pub(crate) fn optional_text<'a>(
    args: &'a Value,
    key: &str,
    default: &'a str,
) -> Result<&'a str, EngineError> {
    args.get(key)
        .map(|value| {
            value
                .as_str()
                .ok_or_else(|| EngineError::Protocol(format!("{key} 必须为文本。")))
        })
        .transpose()
        .map(|value| value.unwrap_or(default))
}

fn readable_message(message: &Value) -> Cow<'_, str> {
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

#[cfg(test)]
fn preview(content: &str, maximum: usize, success: bool) -> String {
    if content.chars().count() <= maximum {
        content.into()
    } else {
        let tail: String = content
            .chars()
            .rev()
            .take(512)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        json!({
            "success":success,
            "truncated":true,
            "originalCharacters":content.chars().count(),
            "preview":content.chars().take(maximum.saturating_sub(1536)).collect::<String>(),
            "tail":tail,
            "readBack":"read_tool_result(toolCallId,offset,length,query) retrieves the retained original without rerunning the operation."
        }).to_string()
    }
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
#[cfg(test)]
fn replay(state: &Session) -> Vec<Value> {
    let replay = history::for_request(&state.messages[state.history_start..]);
    let mut messages = Vec::new();
    history::append_to_request(&mut messages, replay.messages);
    messages
}
fn normalize_messages(messages: &mut Vec<Value>) {
    for message in messages {
        let Some(object) = message.as_object_mut() else {
            continue;
        };
        if let Some(calls) = object.remove("toolCalls")
            && let Some(calls) = calls.as_array()
        {
            object.insert("tool_calls".into(),json!(calls.iter().map(|call|json!({"id":call["id"],"type":"function","function":{"name":call["name"],"arguments":call["arguments"]}})).collect::<Vec<_>>()));
        }
        if let Some(id) = object.remove("toolCallId")
            && !id.is_null()
        {
            object.insert("tool_call_id".into(), id);
        }
    }
}
fn coverage_list(state: &Session, key: &str) -> Vec<String> {
    state
        .text_coverage
        .get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}
fn small_extraction_needs_review(request: &AdaptationRequest<'_>, state: &Session) -> bool {
    state.verification.as_ref().is_some_and(|verification| {
        verification.passed && verification.units < SMALL_EXTRACTION_THRESHOLD
    }) && !(request.objective.eq_ignore_ascii_case("repair") && !request.baseline_units.is_empty())
}
fn apply_coverage(state: &mut Session, args: &Value) -> Result<(), EngineError> {
    let mut coverage = if state.text_coverage.is_object() {
        state.text_coverage.clone()
    } else {
        json!({"samples":[],"pending":[],"runtimeChecks":[],"corrections":[]})
    };
    for key in ["samples", "pending", "runtimeChecks", "corrections"] {
        if coverage[key].is_null() {
            coverage[key] = json!([]);
        }
        if !coverage[key].is_array() {
            return Err(EngineError::Protocol("文字覆盖记录必须是数组。".into()));
        }
    }
    let original_samples = coverage["samples"].clone();
    if let Some(value) = args.get("coverageSampleCorrections") {
        let corrections = value
            .as_array()
            .ok_or_else(|| EngineError::Protocol("样本纠正必须是数组。".into()))?;
        if corrections.is_empty() || corrections.len() > 4 {
            return Err(EngineError::Protocol(
                "每次纠正 1 到 4 个明确误标的样本。".into(),
            ));
        }
        for correction in corrections {
            let reason = text(correction, "reason")?;
            let evidence = text(correction, "evidence")?;
            if reason.trim().is_empty()
                || reason.encode_utf16().count() > 600
                || evidence.trim().is_empty()
                || evidence.encode_utf16().count() > 2000
            {
                return Err(EngineError::Protocol(
                    "样本纠正需要明确的原样本、替代样本、原因和独立资源证据。".into(),
                ));
            }
            let original_key = coverage_sample_key(&correction["original"])?;
            let replacement_key = coverage_sample_key(&correction["replacement"])?;
            let samples = coverage["samples"]
                .as_array()
                .ok_or_else(|| EngineError::Protocol("覆盖锚点无效。".into()))?;
            if coverage["corrections"]
                .as_array()
                .is_some_and(|history| history.contains(correction))
                && samples.iter().any(|sample| {
                    coverage_sample_key(sample).ok().as_ref() == Some(&replacement_key)
                        && sample["sourceText"] == correction["replacement"]["sourceText"]
                })
            {
                continue;
            }
            let original_index = samples
                .iter()
                .position(|sample| {
                    coverage_sample_key(sample).ok().as_ref() == Some(&original_key)
                        && sample["sourceText"] == correction["original"]["sourceText"]
                })
                .ok_or_else(|| {
                    EngineError::Rejected("待纠正样本已变化或不存在，未修改验收记录。".into())
                })?;
            let target_index = samples.iter().position(|sample| {
                coverage_sample_key(sample).ok().as_ref() == Some(&replacement_key)
            });
            if let Some(index) = target_index.filter(|index| *index != original_index)
                && samples[index]["sourceText"] != correction["replacement"]["sourceText"]
            {
                return Err(EngineError::Rejected(
                    "替代位置已有不同的样本，未覆盖其他验收记录。".into(),
                ));
            }
            let samples = coverage["samples"]
                .as_array_mut()
                .ok_or_else(|| EngineError::Protocol("覆盖锚点无效。".into()))?;
            samples.remove(original_index);
            if target_index.is_none() || target_index == Some(original_index) {
                samples.push(correction["replacement"].clone());
            }
            let history = coverage["corrections"]
                .as_array_mut()
                .ok_or_else(|| EngineError::Protocol("样本纠正历史无效。".into()))?;
            if history.len() >= MAX_COVERAGE_CORRECTION_HISTORY {
                history.drain(..history.len() - (MAX_COVERAGE_CORRECTION_HISTORY - 1));
            }
            history.push(correction.clone());
        }
    }
    for (arg, key) in [
        ("pendingCoverage", "pending"),
        ("runtimeChecks", "runtimeChecks"),
    ] {
        if let Some(value) = args.get(arg) {
            let list: Vec<String> = serde_json::from_value(value.clone())?;
            if list.len() > MAX_COVERAGE_CHECK_ITEMS
                || list.iter().any(|item| {
                    item.trim().is_empty() || item.encode_utf16().count() > MAX_SHORT_TEXT_FIELD_LEN
                })
                || list
                    .iter()
                    .map(|item| item.encode_utf16().count())
                    .sum::<usize>()
                    > MAX_COVERAGE_LIST_TOTAL_UTF16
            {
                return Err(EngineError::Protocol(format!(
                    "覆盖或运行检查最多 {MAX_COVERAGE_CHECK_ITEMS} 项。"
                )));
            }
            coverage[key] = json!(list);
        }
    }
    if let Some(value) = args.get("coverageSamples") {
        let samples = value
            .as_array()
            .ok_or_else(|| EngineError::Protocol("coverageSamples 必须是数组。".into()))?;
        for sample in samples {
            let location = coverage_sample_key(sample)?;
            let stored = coverage["samples"]
                .as_array_mut()
                .ok_or_else(|| EngineError::Protocol("已保存覆盖锚点无效。".into()))?;
            if let Some(existing) = stored
                .iter_mut()
                .find(|item| coverage_sample_key(item).ok().as_ref() == Some(&location))
            {
                *existing = sample.clone();
            } else {
                if stored.len() >= MAX_COVERAGE_SAMPLES {
                    return Err(EngineError::Protocol(format!(
                        "覆盖锚点最多 {MAX_COVERAGE_SAMPLES} 项。"
                    )));
                }
                stored.push(sample.clone());
            }
        }
    }
    let samples = coverage["samples"]
        .as_array()
        .ok_or_else(|| EngineError::Protocol("覆盖锚点无效。".into()))?;
    let mut locations = BTreeSet::new();
    let mut total = 0;
    for sample in samples {
        if !locations.insert(coverage_sample_key(sample)?) {
            return Err(EngineError::Protocol("覆盖样本位置不能重复。".into()));
        }
        total += ["resourcePath", "locator", "sourceText"]
            .iter()
            .map(|key| {
                sample[*key]
                    .as_str()
                    .map(|value| value.encode_utf16().count())
                    .unwrap_or(0)
            })
            .sum::<usize>();
    }
    if samples.len() > MAX_COVERAGE_SAMPLES || total > 16000 {
        return Err(EngineError::Protocol(
            "覆盖锚点超过数量或总长度限制。".into(),
        ));
    }
    for key in ["pending", "runtimeChecks"] {
        let list: Vec<String> = serde_json::from_value(coverage[key].clone())?;
        if list.len() > MAX_COVERAGE_CHECK_ITEMS
            || list.iter().any(|item| {
                item.trim().is_empty() || item.encode_utf16().count() > MAX_SHORT_TEXT_FIELD_LEN
            })
            || list
                .iter()
                .map(|item| item.encode_utf16().count())
                .sum::<usize>()
                > MAX_COVERAGE_LIST_TOTAL_UTF16
        {
            return Err(EngineError::Protocol(
                "覆盖或运行检查超过数量或长度限制。".into(),
            ));
        }
    }
    let corrections = coverage["corrections"]
        .as_array()
        .ok_or_else(|| EngineError::Protocol("样本纠正历史无效。".into()))?;
    if corrections.len() > MAX_COVERAGE_CORRECTION_HISTORY {
        return Err(EngineError::Protocol("样本纠正历史超过数量限制。".into()));
    }
    for correction in corrections {
        coverage_sample_key(&correction["original"])?;
        coverage_sample_key(&correction["replacement"])?;
        for (key, maximum) in [("reason", MAX_SHORT_TEXT_FIELD_LEN), ("evidence", 2000)] {
            let value = text(correction, key)?;
            if value.trim().is_empty() || value.encode_utf16().count() > maximum {
                return Err(EngineError::Protocol("样本纠正原因或证据无效。".into()));
            }
        }
    }
    if coverage["samples"] != original_samples {
        state.verified_fingerprint = None;
        state.verified_package = None;
        state.extra.remove("rustVerifiedCoverageFingerprint");
    }
    state.text_coverage = coverage;
    Ok(())
}
fn coverage_sample_key(sample: &Value) -> Result<(String, String), EngineError> {
    for (key, maximum) in [
        ("resourcePath", 512),
        ("locator", 512),
        ("sourceText", 2000),
    ] {
        let value = text(sample, key)?;
        if value.trim().is_empty() || value.encode_utf16().count() > maximum {
            return Err(EngineError::Protocol(
                "覆盖锚点的路径、定位与原文不能为空或超长。".into(),
            ));
        }
    }
    Ok((
        text(sample, "resourcePath")?.replace('\\', "/"),
        text(sample, "locator")?.into(),
    ))
}
fn require_builtin_companions(
    format: &str,
    source: &Path,
    files: &[String],
) -> Result<(), EngineError> {
    let catalog = crate::adaptation_context::builtin_catalog();
    let Some(definition) = catalog
        .iter()
        .find(|definition| definition["format"] == format)
    else {
        return Ok(());
    };
    let extensions = definition["extensions"]
        .as_array()
        .ok_or_else(|| EngineError::Protocol("内置格式定义无效。".into()))?;
    let companions = definition["companions"]
        .as_array()
        .ok_or_else(|| EngineError::Protocol("内置伴随文件定义无效。".into()))?;
    for file in files {
        let extension = Path::new(file)
            .extension()
            .and_then(|extension| extension.to_str())
            .map(|extension| format!(".{extension}"))
            .unwrap_or_default();
        if !extensions.iter().any(|candidate| {
            candidate
                .as_str()
                .is_some_and(|candidate| candidate.eq_ignore_ascii_case(&extension))
        }) {
            continue;
        }
        let required = match crate::adaptation_assets::companion_requirement(
            format,
            &resolve_relative(source, file)?,
        )? {
            crate::adaptation_assets::CompanionRequirement::Skip => continue,
            crate::adaptation_assets::CompanionRequirement::Required => true,
            crate::adaptation_assets::CompanionRequirement::Optional => false,
        };
        for name in companions.iter().filter_map(Value::as_str) {
            let relative = Path::new(file)
                .parent()
                .unwrap_or_else(|| Path::new(""))
                .join(name)
                .to_string_lossy()
                .replace('\\', "/");
            let present = resolve_relative(source, &relative)?.is_file();
            if required && !present {
                return Err(EngineError::Rejected(format!(
                    "{file} 缺少同目录必需伴随文件 {relative}。"
                )));
            }
            if present
                && !files
                    .iter()
                    .any(|selected| selected.eq_ignore_ascii_case(&relative))
            {
                return Err(EngineError::Rejected(format!(
                    "解析 {file} 会读取伴随文件 {relative}；请将它一并加入 files，确保样本范围和大小可核验。"
                )));
            }
        }
    }
    Ok(())
}
fn validate_batch(calls: &[ToolCall]) -> Result<(), String> {
    let work: Vec<_> = calls
        .iter()
        .filter(|call| call.name != "report_progress")
        .collect();
    if work.len() <= 1 {
        return Ok(());
    }
    let reads = [
        "list_files",
        "read_file",
        "search_text",
        "find_game_file",
        "inspect_existing_text",
        "inspect_game_launch",
        "inspect_pe_imports",
        "inspect_pe_code",
        "inspect_unity_schema",
        "list_adapters",
        "inspect_builtin_adapter",
        "inspect_adapter_source",
        "inspect_adapter_component",
        "adapter_protocol",
        "inspect_engine_knowledge",
        "inspect_engine_component",
        "read_tool_result",
        "read_session_history",
        "search_engine_references",
        "inspect_engine_reference",
        "search_repositories",
        "fetch_url",
    ];
    if work.len() <= 6 && work.iter().all(|call| reads.contains(&call.name.as_str())) {
        return Ok(());
    }
    if work.len() <= 8
        && work[..work.len() - 1]
            .iter()
            .all(|call| ["write_file", "replace_text"].contains(&call.name.as_str()))
        && [
            "write_file",
            "replace_text",
            "run_engine_python",
            "run_tool",
            "test_adapter",
        ]
        .contains(&work[work.len() - 1].name.as_str())
    {
        return Ok(());
    }
    let names: Vec<_> = work.iter().map(|call| call.name.as_str()).collect();
    if matches!(
        names.as_slice(),
        ["stage_resources", "compose_adapter_template"]
            | ["compose_adapter_template", "test_adapter"]
            | [
                "stage_resources",
                "compose_adapter_template",
                "test_adapter"
            ]
    ) {
        return Ok(());
    }
    Err(format!(
        "本批未执行：工具顺序 [{}] 不符合批次规则。可批量最多 6 项独立读取（含 inspect_engine_reference）；或顺序提交最多 8 项编辑，末项可为一次 run_engine_python/run_tool/test_adapter；或按 stage_resources → compose_adapter_template → test_adapter 顺序组合（首末可省略）。读取与运行须拆成不同批次；所有参数须已明确，前置失败即跳过后续。发布、checkpoint 和停止请单独调用。",
        names.join(" → ")
    ))
}

pub(crate) fn definition(
    name: &str,
    description: &str,
    properties: Value,
    required: &[&str],
) -> Value {
    json!({"type":"function","function":{"name":name,"description":description,"parameters":{"type":"object","properties":properties,"required":required,"additionalProperties":false}}})
}
#[derive(Deserialize)]
struct ToolCatalog {
    groups: Vec<ToolGroup>,
    tools: Vec<Value>,
}

#[derive(Deserialize)]
struct ToolGroup {
    name: String,
    tools: Vec<String>,
}

fn tool_catalog() -> Result<ToolCatalog, EngineError> {
    Ok(serde_json::from_str(include_str!(
        "../prompts/adaptation-tools.json"
    ))?)
}

fn tool_definitions() -> Result<Vec<Value>, EngineError> {
    Ok(tool_catalog()?.tools)
}

fn filter_tools(tools: &[Value], groups: &[Value]) -> Result<Vec<Value>, EngineError> {
    if groups.iter().any(|group| group.as_str() == Some("all")) {
        return Ok(tools.to_vec());
    }
    let catalog = tool_catalog()?;
    let requested: Vec<_> = groups.iter().filter_map(Value::as_str).collect();
    Ok(tools
        .iter()
        .filter(|tool| {
            let name = tool["function"]["name"].as_str().unwrap_or("");
            catalog
                .groups
                .iter()
                .find(|group| group.tools.iter().any(|tool| tool == name))
                .is_none_or(|group| requested.contains(&group.name.as_str()))
        })
        .cloned()
        .collect())
}

fn tool_group_context() -> &'static str {
    include_str!("../prompts/adaptation-tool-groups.md")
}

#[cfg(test)]
mod tests;
