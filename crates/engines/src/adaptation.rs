//! Persisted, budgeted tool conversations. Published adapters run without a model.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    future::Future,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

use gamel10n_translation::{
    TokenUsage, TranslationUnit,
    files::{compact_json_len, hash_file, hash_text, read_json, write_json},
    provider::{Completion, ESTIMATED_BYTES_PER_TOKEN, OpenAiProvider, ToolCall},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    AdapterHandle, CancellationToken, EngineError, EngineProgress, EngineService, PackageManifest,
    ProgressCallback, VerificationResult, VerifiedExtraction,
    discovery::{Inventory, resolve_relative, validate_pattern},
    protocol::AdapterRequest,
    service::{ADAPTERS_DIR, ReferenceKind},
};

mod builtins;
mod catalog;
mod copy;
mod dispatch;
mod publication;
mod readback;
mod workspace;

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
pub use resources::{AdaptationInputs, FontGlyphFeedback, GlyphSymptom};
pub use session_store::{
    AdaptationSessionSummary, mark_session_stopped, read_session_objective, read_session_summary,
};

pub(crate) use dispatch::definition;
pub(crate) use history::preview_messages;
pub(crate) use readback::{page_text, read_tool_result, readback_page};
pub(crate) use workspace::workspace_file;

use publication::coverage_list;
use workspace::{
    select_release, validate_family, workspace_fingerprint, write_path, written_selection,
};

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
                    "dialogueFontRepair replays the reported translation, with a statically identified font binding when the host has one. With inspect_existing_text and patchTextQuery, pass the intended characters as missingGlyphs for blanks or placeholders, or selectedGlyphs for visible characters with mismatched size, weight or placement. ",
                    "For garbled runs check decoding, for a different legible character compare its stored code and glyph mapping. If only some glyphs differ, check whether they share a fallback face or newly drawn slots and repair that path. ",
                    "For overall weight differences check the selected weight, for blur check rasterization and scaling. For overlap or spacing compare advances and line height, for clipping check glyph and text bounds. ",
                    "Compare the reported build with the rebuilt sample at the binding, slot or rendered glyph that explains the symptom. ",
                    "For repeated size or weight feedback, first compare the actual installed and rebuilt selection path and the reported character's ink and stroke width against normal neighbors at the same size, weight and raster mode. Follow the actual render path to establish the changed glyph source. ",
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

pub const ADAPTATION_DIR: &str = "adaptation";
pub const ADAPTATION_SESSION_PATH: &str = "adaptation/current/session.json";
pub(crate) const ADAPTATION_WORKSPACE_DIR: &str = "adaptation/current";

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
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub auto_notes: Vec<String>,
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
    // A source edit invalidates verification, but a live workbench may still hold its preview.
    last_preview: std::sync::Weak<crate::protocol::ExtractionResult>,
    sample_checks: automatic::SampleCheckMetrics,
    preparation_skips: Vec<Value>,
    reported_knowledge: BTreeSet<(String, String)>,
    run_failure: Option<AdaptationFailure>,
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
            self.extra.remove("compactedBreakthrough");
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
            "autoNotes",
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
        // Older sessions kept the last automatic summary in the checkpoint slot.
        if record.auto_notes.is_empty()
            && record
                .notes
                .starts_with("[宿主自动摘要 · 仅供续接，以当前源码和宿主验收为准]\n")
        {
            record.auto_notes.push(std::mem::take(&mut record.notes));
        }
        Ok(Self {
            record,
            messages,
            ..Self::default()
        })
    }
}

fn stored_call_id(message: &Value) -> Option<&str> {
    message["tool_call_id"]
        .as_str()
        .or_else(|| message["toolCallId"].as_str())
        .or_else(|| message["call_id"].as_str())
}

fn message_content(message: &Value) -> Option<&str> {
    message["content"]
        .as_str()
        .or_else(|| message["output"].as_str())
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

impl EngineService {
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
        let resume_budget = flow::recover(&mut state, request, provider.identity(), blocker_reply)?;
        state.last_preview = request.inputs.baseline_extraction.clone();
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
            let message = "共享适配依赖已更新，保留现有适配源码和会话，使用当前依赖重新验收";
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
        let mut preparation_inventory = None;
        let mut reused_preparation = false;
        let prepared = async {
            let changes = resources::reconcile(request, &workspace, &mut state, cancellation, progress)?;
            if !changes.is_empty() {
                Self::report(progress, "更新验证资源", format!("已同步制作输入，更新 {} 个资源副本，移除 {} 个过期记录；已有适配源码保留。", changes.rebound.len(), changes.removed.len()));
                trace_run(json!({"operation":"resources-refreshed","changes":changes}))?;
                state.extra.insert("resourceChanges".into(), json!(changes));
            }
            let binding = json!({
                "boundFileCount": request.inputs.files.len(),
                "boundFiles": request.inputs.files.keys().take(40).collect::<Vec<_>>(),
                "excludedFileCount": request.inputs.excluded.len(),
                "excludedFiles": request.inputs.excluded.iter().take(20).collect::<Vec<_>>(),
                "baselineUnits": request.baseline_units.len(),
            });
            let binding_changed = state
                .extra
                .get("inputBinding")
                .is_some_and(|saved| saved != &binding);
            state.extra.insert("inputBinding".into(), binding);
            let discovery_changed = crate::adaptation_context::ensure_builtin_discovery(
                &request.game_directory,
                &mut state,
                cancellation,
            )?;
            let can_reuse = prepared_for_model
                && changes.is_empty()
                && !binding_changed
                && !runtime_changed
                && !reference_changed
                && !discovery_changed;
            let check_silently = resume_budget && can_reuse;
            if !check_silently && let Some(progress) = progress {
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
            reused_preparation = can_reuse && !launch_changed;
            if reused_preparation && resume_budget {
                return Ok(None);
            }
            if changes.is_empty() {
                state.extra.remove("resourceChanges");
            }
            if reused_preparation {
                Self::report(progress, "继续智能识别", "正在沿用已保存的模型会话和工作文件。");
                return Ok(None);
            }
            state.extra.remove("gdiStartupAdvice");
            let inventory = preparation_inventory.insert(adaptation_inventory(request)?);
            if let Some(progress) = progress {
                let message = if check_silently && launch_changed {
                    "游戏启动环境已变化，正在重新检查已有工作样本。"
                } else {
                    "正在复用解析器检查已暂存或解密的脚本样本。"
                };
                progress(state.progress(EngineProgress {
                    stage: "检查已有工作样本".into(),
                    message: message.into(),
                    ..EngineProgress::default()
                }));
            }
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
            && state
                .objective
                .eq_ignore_ascii_case(AdaptationObjective::Develop.as_str())
            && let Some(inventory) = preparation_inventory.as_deref()
            && let Some(advice) =
                font::gdi_startup_advice(self, request, inventory, cancellation).await
        {
            state.extra.insert("gdiStartupAdvice".into(), advice);
        }
        let mut preparation_trace = json!({
            "operation": "local-preparation",
            "elapsedMs": preparation_started.elapsed().as_millis(),
            "reused": reused_preparation,
            "sampleChecks": state.sample_checks.since(&sample_checks_before),
        });
        if !reused_preparation {
            let candidates = state
                .extra
                .get("builtinDiscovery")
                .and_then(|report| report["candidates"].as_array())
                .into_iter()
                .flatten()
                .map(|candidate| {
                    json!({
                        "format": candidate["format"],
                        "evidenceKind": candidate["evidenceKind"],
                        "evidence": candidate["evidence"],
                    })
                })
                .collect();
            preparation_trace["discoveryCandidates"] = Value::Array(candidates);
            preparation_trace["preparationSkips"] =
                Value::Array(std::mem::take(&mut state.preparation_skips));
            for key in [
                "automaticTrials",
                "automaticArchiveTrials",
                "automaticTemplate",
                "workspaceSamples",
            ] {
                preparation_trace[key] = state.extra.get(key).cloned().unwrap_or_default();
            }
        }
        trace_run(preparation_trace)?;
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
        // Budget checks can stop after preparing the next request or before executing saved
        // calls. The turn loop already handles both, including any new host state deltas.
        let mut continuation = if resume_budget && reused_preparation {
            String::new()
        } else {
            flow::continuation(
                &state,
                preparation_inventory.as_deref(),
                request.baseline_units.len(),
            )?
        };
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
        state.run_failure = None;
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
                if let Some(failure) = state.run_failure.take() {
                    state.next_action.clone_from(&failure.next_action);
                    completed.next_action.clone_from(&failure.next_action);
                    completed.failure = Some(failure);
                }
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

#[cfg(test)]
mod tests;
