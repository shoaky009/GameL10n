//! Project-owned recognition, adaptation and verified patch operations.
use crate::{
    Application, CancellationToken, CoreError, StoredAnalysis,
    application::{
        ANALYSIS_SCHEMA_REFERENCE, ANALYSIS_SCHEMA_SNAPSHOT, CachedAnalysis, NATIVE_EXTRACTION_FILE,
        resolve_relative,
    },
    catalog::{
        AdapterVersion, DISCOVERY_INDEX_VERSION, ENGINE_TOOLS_DIR, EXTENSIONS_DIR, EngineCatalog,
        GameCompatibility, PACKAGES_DIR,
    },
    logs::{FileProgress, LogSource},
    metrics::{
        MODE_CONTINUED, MODE_REUSED, STATUS_COMPLETED, STATUS_FAILED, STATUS_PAUSED,
        STATUS_UNSUPPORTED,
    },
    patching::{
        MANIFEST_FILENAME, PATCHES_DIR, PAYLOAD_DIRECTORY, PatchInstaller, TEST_STATUS_FAILED,
        TEST_STATUS_NOT_TESTED, TEST_STATUS_PASSED, build_manifest, relative_path_key, remove_unchanged_files,
    },
    settings::{PROTOCOL_RESPONSES, project_settings_keys},
    task_op,
};
pub use gamel10n_engines::adaptation::{
    AdaptationObjective, FontGlyphFeedback, GlyphSymptom, RepairIssue,
};
use gamel10n_engines::{
    AdaptationStatus, AdapterHandle, EngineProgress, EngineService, PackageManifest, ReadOnlySource,
    VerificationResult, VerifiedExtraction,
    adaptation::{
        ADAPTATION_SESSION_PATH, AdaptationInputs, AdaptationLimits, AdaptationRequest,
        AdaptationResult, AdaptationSessionSummary, REGULAR_EXTRACTION_MARKER,
        SMALL_EXTRACTION_THRESHOLD, read_session_objective, read_session_summary,
        small_extraction_instruction,
    },
    discovery::{ADAPTER_SRC_DIR, Inventory},
    protocol::{
        AdapterRequest, BuildMode, GAME_ROOT_DIR, OP_BUILD, OP_VALIDATE, PatchTextPolicy,
        ProbeResult,
    },
    service::GeneratedAdapterReuseFailure,
};
use gamel10n_translation::{
    SharedTextGroups, ValidationIssue,
    files::{hash_file, hash_json, read_json, write_json, write_json_compact},
    provider::{ApiProtocol, OpenAiProvider, ProviderSettings, TranslationFormat},
    storage::SHA256_HEX_LEN,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

pub const ADAPTATION_RESULT_FILE: &str = "adaptation-result.json";
pub const ADAPTATION_PROGRESS_FILE: &str = "adaptation-progress.json";
pub const LATEST_PATCH_RESULT_FILE: &str = "latest-result.json";
const FAILED_BUILD_FILE: &str = "failed-build.json";
pub(crate) const PATCH_RESULT_SUFFIX: &str = ".result.json";
pub(crate) const PATCH_TEXTS_SUFFIX: &str = ".texts.json";
pub(crate) const SOURCES_DIR: &str = "sources";
pub(crate) const VALIDATION_DIR: &str = "validation";

pub(crate) const PATCH_VALIDATION_SUFFIX: &str = ".validation.json";
const PATCH_FINGERPRINT_VERSION: u32 = 4;
const MAX_DIAGNOSTIC_CHARS: usize = 2_000;
const MAX_DIAGNOSTICS_RETAINED: usize = 12;
const MAX_REUSE_FAILURES: usize = 6;
const MAX_EVIDENCE_EXCERPT_CHARS: usize = 200;
const MAX_REPAIR_SAMPLES: usize = 3;
const MAX_REPAIR_WARNINGS: usize = 4;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchResult {
    pub patch_directory: PathBuf,
    #[serde(default)]
    pub launch_executable: Option<String>,
    #[serde(default)]
    pub total_units: usize,
    #[serde(default)]
    pub translated_units: usize,
    #[serde(default)]
    pub is_trial: bool,
    #[serde(default)]
    pub validation: Value,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub source_fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_policy: Option<PatchTextPolicy>,
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, Value>,
}

// Compact JSON field order and omission rules are part of the v4 patch directory name.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PatchFingerprint<'a> {
    adapter: Value,
    sources: &'a BTreeMap<String, String>,
    texts: &'a BTreeMap<String, String>,
    version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    builder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    additional_text_copies: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    shared_text_aliases: Option<&'a [String]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_language: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resource_order: Option<&'a [String]>,
    #[serde(flatten)]
    context: BTreeMap<String, Value>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct FailedPatchBuild {
    source_hashes: BTreeMap<String, String>,
    target_language: String,
    translations: Arc<BTreeMap<String, String>>,
    stage: String,
    diagnostic: String,
}

fn records_failed_build(error: &gamel10n_engines::EngineError) -> bool {
    matches!(
        error,
        gamel10n_engines::EngineError::Incompatible { .. }
            | gamel10n_engines::EngineError::Rejected(_)
            | gamel10n_engines::EngineError::Protocol(_)
            | gamel10n_engines::EngineError::Json(_)
            | gamel10n_engines::EngineError::Timeout
    )
}

#[derive(Debug)]
pub enum RecognitionResult {
    Extracted(usize),
    Adapted(Box<AdaptationResult>),
}

enum RecognitionOutcome<'a> {
    Extracted(usize),
    Adapted(&'a AdaptationResult),
    Error(&'a CoreError),
}

enum AutoInstallAction {
    RunIfArmed,
    Keep,
    Clear,
}

impl RecognitionOutcome<'_> {
    fn auto_install(&self, cancellation: &CancellationToken) -> AutoInstallAction {
        match self {
            Self::Extracted(_) => AutoInstallAction::RunIfArmed,
            Self::Adapted(result) => match result.status {
                AdaptationStatus::Activated | AdaptationStatus::Reused => AutoInstallAction::RunIfArmed,
                AdaptationStatus::Failed
                | AdaptationStatus::Unavailable
                | AdaptationStatus::Unsupported => AutoInstallAction::Clear,
                AdaptationStatus::Incomplete
                | AdaptationStatus::WaitingForUser
                | AdaptationStatus::BudgetExhausted
                | AdaptationStatus::Cancelled => AutoInstallAction::Keep,
            },
            Self::Error(_) if cancellation.is_cancelled() => AutoInstallAction::Keep,
            Self::Error(_) => AutoInstallAction::Clear,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RecognitionMode {
    #[default]
    Automatic,
    Intelligent,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExtractionCoverage {
    Confirmed,
    CheckIfSmall,
}

enum PackageRegistration<'a> {
    ProjectOnly,
    Existing,
    Trial(Option<&'a AdapterVersion>),
}

#[derive(Default)]
struct AdaptationResume {
    repair_patch: Option<Value>,
    blocker_reply: Option<String>,
}

struct AdaptationStart {
    glyph_feedback: FontGlyphFeedback,
    resume: Option<AdaptationResume>,
    repair_issue: Option<RepairIssue>,
    launch_choice: crate::launch::RepairLaunchChoice,
    objective: AdaptationObjective,
    inventory: Option<Inventory>,
    require_model_analysis: bool,
    previous_build_failure: Option<String>,
}

struct ExistingRecognition {
    extracted: Option<usize>,
    inventory: Inventory,
    known_game: bool,
    encoding_warning: Option<String>,
}

impl ExistingRecognition {
    fn accepted_extraction(&self) -> Option<usize> {
        self.extracted.filter(|&count| {
            self.encoding_warning.is_none()
                && count > 0
                && (self.known_game || count >= SMALL_EXTRACTION_THRESHOLD)
        })
    }

    fn adaptation(&self, instruction: String) -> (String, String, AdaptationObjective) {
        if let Some(warning) = &self.encoding_warning {
            let count = self.extracted.unwrap_or_default();
            let message = format!("已提取 {count} 条文本。{warning} 正在转入智能适配。");
            let instruction = encoding_repair_instruction(warning, &instruction);
            (message, instruction, AdaptationObjective::Repair)
        } else if let Some(count) = self.extracted {
            let message = format!(
                "常规适配仅提取 {count} 条文本，已保留结果；正在智能检查文字覆盖，确认是否遗漏主要脚本。"
            );
            let instruction = small_extraction_instruction(count, &instruction);
            (message, instruction, AdaptationObjective::ExpandCoverage)
        } else {
            (
                "常规适配未找到可用适配器，正在转入智能适配。".into(),
                instruction,
                AdaptationObjective::Develop,
            )
        }
    }
}

fn encoding_repair_instruction(warning: &str, instruction: &str) -> String {
    format!("已确认回填限制：{warning}\n请复用已验证的解析器和现有文本身份，补齐目标语言的编码与字体支持，并完成译文回填验收。若文字覆盖尚未确认，同时核对主要文本来源。\n\n{instruction}")
}

fn catalog_adapter(project: &crate::GameProject) -> Option<AdapterVersion> {
    crate::adapter_feedback::current_adapter(&project.extra).filter(|adapter| {
        adapter.adapter_id.starts_with("engine.") || adapter.adapter_id.starts_with("template.")
    })
}

fn improving_existing(project: &crate::GameProject) -> bool {
    [
        project.extra.get("adapterId"),
        project
            .extra
            .get("analysis")
            .and_then(|value| value.get("adapterId")),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .any(|id| !id.trim().is_empty())
}

fn saved_adaptation_objective(
    project: &crate::GameProject,
    directory: &Path,
) -> Result<Option<AdaptationObjective>, CoreError> {
    if let Some(value) = project.extra.get("adaptationObjective")
        && let Some(objective) = AdaptationObjective::from_saved(value)?
    {
        return Ok(Some(objective));
    }
    let saved = read_session_objective(directory)?;
    Ok(saved.or_else(|| {
        crate::projects::extraction_coverage_pending(&project.extra)
            .then_some(AdaptationObjective::ExpandCoverage)
    }))
}

/// Older versions recorded successful recognition only in the last task slot.
pub(crate) fn preserve_legacy_recognition(
    directory: &Path,
    previous_task_path: &Path,
) -> Result<(), CoreError> {
    let session = directory.join(ADAPTATION_SESSION_PATH);
    if session.is_file()
        && directory.join(NATIVE_EXTRACTION_FILE).is_file()
        && !session.with_file_name(REGULAR_EXTRACTION_MARKER).try_exists()?
        && let Ok(task) = read_json::<crate::TaskState>(previous_task_path)
        && task.operation == task_op::RECOGNIZE
        && task.succeeded == Some(true)
        && directory.file_name().and_then(|name| name.to_str()) == Some(&task.project_id)
    {
        record_recognized_session(directory)?;
    }
    Ok(())
}

fn record_recognized_session(directory: &Path) -> Result<(), CoreError> {
    let session = directory.join(ADAPTATION_SESSION_PATH);
    if session.try_exists()? {
        fs::File::create(session.with_file_name(REGULAR_EXTRACTION_MARKER))?;
    }
    Ok(())
}

pub(crate) fn resumable_adaptation(
    directory: &Path,
    previous_task: Option<&crate::TaskState>,
) -> Result<Option<AdaptationSessionSummary>, CoreError> {
    let session = directory.join(ADAPTATION_SESSION_PATH);
    let recognized = previous_task
        .is_some_and(|task| task.operation == task_op::RECOGNIZE && task.succeeded == Some(true));
    if directory.join(NATIVE_EXTRACTION_FILE).is_file()
        && (recognized || session.with_file_name(REGULAR_EXTRACTION_MARKER).try_exists()?)
    {
        return Ok(None);
    }
    let Some(saved) = read_session_summary(directory)? else {
        return Ok(None);
    };
    let unfinished = !saved.completed()
        || previous_task
            .is_some_and(|task| task.operation == task_op::ADAPT && task.succeeded != Some(true));
    Ok(unfinished.then_some(saved))
}

pub(crate) fn adaptation_session_completed(
    directory: &Path,
    previous_task: Option<&crate::TaskState>,
) -> Result<bool, CoreError> {
    if previous_task
        .is_some_and(|task| task.operation == task_op::ADAPT && task.succeeded != Some(true))
    {
        return Ok(false);
    }
    Ok(read_session_summary(directory)?.is_some_and(|saved| saved.completed()))
}

fn has_unfinished_adaptation(
    directory: &Path,
    task: Option<&crate::TaskState>,
) -> Result<bool, CoreError> {
    match resumable_adaptation(directory, task) {
        Ok(saved) => Ok(saved.is_some()),
        // Regular recognition can recover a damaged legacy session from its workspace.
        Err(CoreError::File(gamel10n_translation::files::FileError::Json { source, .. }))
            if !source.is_io() =>
        {
            Ok(true)
        }
        Err(error) => Err(error),
    }
}

fn resolve_adaptation_objective(
    explicit: Option<AdaptationObjective>,
    saved: Option<AdaptationObjective>,
    improving: bool,
    instruction: &str,
    has_error: bool,
) -> AdaptationObjective {
    explicit.or(saved).unwrap_or(if improving {
        if !instruction.trim().is_empty() || has_error {
            AdaptationObjective::Repair
        } else {
            AdaptationObjective::ExpandCoverage
        }
    } else {
        AdaptationObjective::Develop
    })
}

fn adaptation_task_outcome(result: &AdaptationResult) -> Result<String, String> {
    if !matches!(
        result.status,
        AdaptationStatus::Failed | AdaptationStatus::Unavailable
    ) {
        return Ok(format!("{}\n{}", result.summary, result.next_action));
    }
    let reason = match &result.failure {
        Some(failure) => &failure.message,
        None if result.diagnostics.is_empty() => &result.summary,
        None => &result.diagnostics.join("\n"),
    };
    Err(format!("{reason}\n{}", result.next_action))
}

impl Application {
    pub fn engine_service(&self) -> Result<EngineService, CoreError> {
        Ok(
            EngineService::new(self.tools.asset_root(), self.tools.clone())
                .with_shared_helper_dir(self.shared_helper_dir.clone())
                .with_execution_isolation(self.read_settings()?.isolate_llm_execution)
                .with_build_identity(
                    crate::metrics::SOFTWARE_VERSION,
                    crate::metrics::BUILD_GIT_HASH,
                )
                .with_shared_directory(self.data_directory().join(ENGINE_TOOLS_DIR)),
        )
    }
    pub async fn package_directories(&self) -> Result<Vec<PathBuf>, CoreError> {
        let root = self.data_directory().to_path_buf();
        tokio::task::spawn_blocking(move || -> Result<Vec<PathBuf>, CoreError> {
            EngineCatalog::open(&root)?.candidate_package_directories()
        })
        .await?
    }
    pub async fn analysis_provider(
        &self,
        id: &str,
    ) -> Result<(OpenAiProvider, AdaptationLimits), CoreError> {
        let (provider, limits, _) = self
            .adaptation_provider(id, AdaptationObjective::Develop)
            .await?;
        Ok((provider, limits))
    }

    pub(crate) async fn adaptation_provider(
        &self,
        id: &str,
        objective: AdaptationObjective,
    ) -> Result<(OpenAiProvider, AdaptationLimits, String), CoreError> {
        let settings = self.settings().await?;
        let project = self.store.get(id).await?;
        let configuration = &settings.api_configuration;
        let (profile_id, purpose) = if objective == AdaptationObjective::Repair {
            (
                configuration.project_repair_profile_id(&project.settings),
                "修复",
            )
        } else {
            (
                configuration.project_analysis_profile_id(&project.settings),
                "分析",
            )
        };
        let profile_id =
            profile_id.ok_or_else(|| CoreError::InvalidData(format!("请先选择{purpose} API。")))?;
        let p = settings
            .api_configuration
            .profiles
            .iter()
            .find(|p| p.id == profile_id)
            .ok_or_else(|| CoreError::InvalidData(format!("{purpose} API 配置不存在。")))?;
        let provider = OpenAiProvider::new(ProviderSettings {
            endpoint: p.endpoint.clone(),
            api_key: self.decrypt_key(p).await?,
            model: p.model.clone(),
            protocol: if p.protocol == PROTOCOL_RESPONSES {
                ApiProtocol::Responses
            } else {
                ApiProtocol::ChatCompletions
            },
            translation_format: TranslationFormat::JsonBatch,
            analysis_reasoning_effort: p.analysis_reasoning_effort.clone(),
            max_concurrency: Some(p.concurrency_limit()?),
        })
        .map_err(|e| CoreError::InvalidData(e.to_string()))?
        .with_display_name(p.name.clone());
        let limits = AdaptationLimits {
            maximum_output_tokens: p.analysis_output_limit()?,
            maximum_tokens: project
                .settings
                .get(project_settings_keys::ADAPTATION_TOKEN_BUDGET)
                .and_then(Value::as_u64)
                .unwrap_or(settings.adaptation_token_budget),
        };
        let label = format!("{}（{} · {}）", p.name, p.model, p.protocol);
        Ok((provider, limits, label))
    }
    pub async fn recognize(&self, id: &str) -> Result<RecognitionResult, CoreError> {
        self.recognize_with_instruction(id, String::new()).await
    }

    pub async fn run_project_adapter(
        &self,
        id: &str,
        selected: &AdapterVersion,
    ) -> Result<usize, CoreError> {
        let label = format!("{} {}", selected.adapter_id, selected.version);
        let token = self
            .begin_with_review_evidence(
                id,
                task_op::EXTRACT,
                &format!("正在使用 {label} 检查游戏资源。"),
                true,
            )
            .await?;
        let result = self.extract_selected(id, selected, &token).await;
        self.finish(
            id,
            task_op::EXTRACT,
            result
                .as_ref()
                .map(|count| format!("{label} 已提取 {count} 条文本。"))
                .map_err(ToString::to_string),
        )
        .await?;
        result
    }

    async fn extract_selected(
        &self,
        id: &str,
        selected: &AdapterVersion,
        token: &CancellationToken,
    ) -> Result<usize, CoreError> {
        let project = self.store.get(id).await?;
        let game = crate::game_directory::validate(&project.game_directory)?;
        let root = self.data_directory().to_owned();
        let directory = self.project_directory(id)?;
        let selected = selected.clone();
        let scan_token = token.clone();
        let (game, detail, coverage, inventory, inputs) =
            tokio::task::spawn_blocking(move || -> Result<_, CoreError> {
                let detail = EngineCatalog::open(&root)?
                    .version_detail(&selected.adapter_id, &selected.version)?;
                let current = crate::catalog::project_adapter(&project).as_ref() == Some(&selected);
                if !detail.exists || detail.source == crate::catalog::EngineLibrarySource::History {
                    return Err(CoreError::InvalidData(format!(
                        "{} {} 的适配器文件不可用。{}",
                        selected.adapter_id,
                        selected.version,
                        detail.diagnostics.join("\n")
                    )));
                }
                if !detail.enabled && !current {
                    return Err(CoreError::InvalidData(
                        "所选适配器已停用，请在全局引擎库启用后重试。".into(),
                    ));
                }
                let confirmed = detail.games.iter().any(|g| {
                    g.game_id == project.id
                        && g.coverage_confirmed
                        && g.structure_status == TEST_STATUS_PASSED
                        && g.runtime_status != TEST_STATUS_FAILED
                });
                let coverage = if confirmed
                    || (current
                        && project
                            .extra
                            .get("analysis")
                            .is_some_and(|a| a["unitCount"].as_u64().unwrap_or(0) > 0)
                        && !crate::projects::extraction_coverage_pending(&project.extra))
                {
                    ExtractionCoverage::Confirmed
                } else {
                    ExtractionCoverage::CheckIfSmall
                };
                let inputs = source_inputs(&directory, &game, None, &scan_token, None)?;
                let inventory = inputs.inventory(Inventory::scan(&game)?)?;
                Ok((game, detail, coverage, inventory, inputs))
            })
            .await??;
        let service = self.engine_service()?.with_discovery_inputs(inputs.clone());
        let (adapter, probe) = service
            .probe_selected(
                &game,
                &inventory,
                (&detail.adapter_id, &detail.version),
                detail.directory_path,
                token,
            )
            .await?;
        self.extract_adapter(
            id,
            adapter,
            probe,
            token,
            coverage,
            PackageRegistration::ProjectOnly,
            None,
            Some(&inputs),
        )
        .await
    }

    /// Resume unfinished adaptation; otherwise try existing adapters before intelligent adaptation.
    pub async fn recognize_with_instruction(
        &self,
        id: &str,
        instruction: String,
    ) -> Result<RecognitionResult, CoreError> {
        self.recognize_with_mode(id, instruction, RecognitionMode::Automatic)
            .await
    }

    pub async fn recognize_with_mode(
        &self,
        id: &str,
        instruction: String,
        mode: RecognitionMode,
    ) -> Result<RecognitionResult, CoreError> {
        let forced = mode == RecognitionMode::Intelligent;
        let continuing = if forced {
            false
        } else {
            let project = self.open_project(id).await?;
            let directory = self.project_directory(id)?;
            let (task, _, _) = self.project_task_snapshot(id).await;
            let retry_encoding_repair = task.as_ref().is_some_and(|task| {
                task.operation == task_op::ADAPT && task.succeeded != Some(true)
            }) && self.saved_output_encoding_warning(id).await?.is_some();
            crate::projects::extraction_coverage_pending(&project.extra)
                || retry_encoding_repair
                || tokio::task::spawn_blocking(move || {
                    has_unfinished_adaptation(&directory, task.as_ref())
                })
                .await??
        };
        let recover_missing = if continuing
            && !self
                .project_directory(id)?
                .join(NATIVE_EXTRACTION_FILE)
                .is_file()
        {
            let root = self.data_directory().to_owned();
            let game_id = id.to_owned();
            let known = tokio::task::spawn_blocking(move || -> Result<bool, CoreError> {
                Ok(EngineCatalog::open(&root)?
                    .discovery_candidates_for_game(&game_id, None)?
                    .iter()
                    .any(|candidate| candidate.is_known_game))
            })
            .await??;
            known && self.cached_analysis(id).await?.is_none()
        } else {
            false
        };
        let try_existing = recover_missing || (!forced && !continuing);
        let mut operation = if try_existing {
            task_op::RECOGNIZE
        } else {
            task_op::ADAPT
        };
        let mut cancellation = self
            .begin(
                id,
                operation,
                if recover_missing {
                    "正在常规适配：优先找回此游戏已有的适配器并重新提取文本。"
                } else if continuing {
                    "正在智能适配：恢复上次中断的会话和已有进度。"
                } else if forced {
                    "正在智能适配：跳过常规匹配，准备分析游戏资源。"
                } else {
                    "正在常规适配：扫描游戏目录并筛选已有适配器。"
                },
            )
            .await?;
        self.metrics_details(
            id,
            operation,
            Some(task_op::RECOGNIZE),
            continuing.then_some(MODE_CONTINUED),
            None,
        )
        .await;
        let result = async {
            // Each extra await site for recognition or adaptation reserves more stack
            // in debug builds. Keep one of each so nested adapter probes still fit.
            let mut start = AdaptationStart {
                glyph_feedback: FontGlyphFeedback::default(),
                repair_issue: None,
                launch_choice: crate::launch::RepairLaunchChoice::Unspecified,
                objective: AdaptationObjective::Develop,
                inventory: None,
                require_model_analysis: forced,
                resume: None,
                previous_build_failure: None,
            };
            let mut instruction = instruction;
            if try_existing {
                let recognized = self
                    .recognize_existing(id, &cancellation, recover_missing)
                    .await?;
                if !recover_missing && cancellation.is_cancelled() {
                    return Err(gamel10n_engines::EngineError::Cancelled.into());
                }
                if let Some(count) = recognized.accepted_extraction() {
                    if recover_missing || recognized.known_game {
                        self.metrics_details(id, operation, None, Some(MODE_REUSED), None)
                            .await;
                    }
                    return Ok(RecognitionResult::Extracted(count));
                }
                operation = task_op::ADAPT;
                if recover_missing {
                    let message = if recognized.encoding_warning.is_some() {
                        "已恢复原文，发现目标语言编码仍受限制，正在续接智能适配。"
                    } else {
                        "本地复用未恢复足够的文本，正在续接上次智能适配。"
                    };
                    self.progress(id, operation, message).await;
                } else {
                    let (message, next_instruction, objective) = recognized.adaptation(instruction);
                    self.progress(id, operation, &message).await;
                    start.inventory = Some(recognized.inventory);
                    start.require_model_analysis = recognized.extracted.is_some();
                    start.objective = objective;
                    instruction = next_instruction;
                }
            }
            if continuing {
                if let Some(warning) = self.saved_output_encoding_warning(id).await? {
                    self.progress(
                        id,
                        operation,
                        &format!("{warning} 正在智能适配，复用已有文本和解析器。"),
                    )
                    .await;
                    start.objective = AdaptationObjective::Repair;
                    start.require_model_analysis = true;
                    instruction = encoding_repair_instruction(&warning, &instruction);
                } else {
                    start.objective = self.recognition_objective(id).await?;
                }
            } else if forced {
                instruction = format!(
                    "本次选择强制智能识别。请核对实际游戏的引擎和主要文本来源；\
                     已有常规匹配、源码和经验仅作参考，不要仅因解析器能提取部分文本就认定已完成。\
                     复用仍有效的调查与实现，避免重复工作。\n\n{instruction}"
                );
            }
            if !forced {
                start.previous_build_failure = cancellation.previous_build_failure.take();
            }
            let result = self
                .run_adaptation(id, instruction, start, &cancellation)
                .await?;
            Ok(RecognitionResult::Adapted(Box::new(result)))
        }
        .await;
        let result = match result {
            Ok(result @ RecognitionResult::Extracted(_)) => {
                let directory = self.project_directory(id)?;
                tokio::task::spawn_blocking(move || record_recognized_session(&directory))
                    .await?
                    .map(|()| result)
            }
            other => other,
        };
        let outcome = match &result {
            Ok(RecognitionResult::Extracted(count)) => RecognitionOutcome::Extracted(*count),
            Ok(RecognitionResult::Adapted(adapted)) => RecognitionOutcome::Adapted(adapted),
            Err(error) => RecognitionOutcome::Error(error),
        };
        self.finish_recognition(id, operation, &cancellation, outcome)
            .await?;
        result
    }

    async fn saved_output_encoding_warning(&self, id: &str) -> Result<Option<String>, CoreError> {
        let project = self.store.get(id).await?;
        let language = crate::workbench::policy(&project.settings).target_language;
        Ok(self.cached_analysis(id).await?.as_ref().and_then(|analysis| {
            analysis.native().ok()?.output_encoding_warning(&language)
        }))
    }

    async fn recognize_existing(
        &self,
        id: &str,
        cancellation: &CancellationToken,
        known_only: bool,
    ) -> Result<ExistingRecognition, CoreError> {
        let project = self.store.get(id).await?;
        let root = self.data_directory().to_path_buf();
        let game = crate::game_directory::validate(&project.game_directory)?;
        let game_id = id.to_owned();
        let project_directory = self.project_directory(id)?;
        let token = cancellation.clone();
        let pin = catalog_adapter(&project).map(|adapter| (adapter.adapter_id, adapter.version));
        let catalog_cache = self.discovery_catalog.clone();
        let (
            known_packages,
            packages,
            inventory,
            disabled,
            preferred_adapter,
            known_versions,
            inputs,
        ) = tokio::task::spawn_blocking(move || -> Result<_, CoreError> {
            let catalog = catalog_cache
                .lock()
                .map_err(|_| CoreError::InvalidData("引擎索引锁已失效。".into()))?
                .open(&root)?;
            let inputs = source_inputs(&project_directory, &game, None, &token, None)?;
            let inventory =
                inputs.inventory(gamel10n_engines::discovery::Inventory::scan(&game)?)?;
            let mut matching =
                catalog.matching_packages(&inventory, |path| inputs.file(&game, path).ok())?;
            if let Some((id, version)) = &pin {
                matching
                    .entry(id.clone())
                    .or_default()
                    .insert(version.clone());
            }
            let mut candidates = catalog.matching_candidates_for_game(
                &game_id,
                pin.as_ref()
                    .map(|(id, version)| (id.as_str(), version.as_str())),
                Some(&matching),
            )?;
            if known_only {
                candidates.retain(|candidate| candidate.is_known_game);
            }
            let preferred_adapter = pin.as_ref().map(|(id, _)| id.clone()).or_else(|| {
                candidates
                    .iter()
                    .find(|candidate| candidate.is_known_game)
                    .map(|candidate| candidate.adapter_id.clone())
            });
            let known_versions = candidates
                .iter()
                .filter(|candidate| candidate.is_known_game && candidate.coverage_confirmed)
                .map(|candidate| (candidate.adapter_id.clone(), candidate.version.clone()))
                .collect::<BTreeSet<_>>();
            let mut known_packages = Vec::new();
            let mut packages = Vec::new();
            for candidate in candidates {
                if candidate
                    .descriptor
                    .as_ref()
                    .is_none_or(|d| d.discovery_index_version != DISCOVERY_INDEX_VERSION)
                    && !candidate.matches_inventory(&inventory)
                {
                    continue;
                }
                if candidate.is_known_game {
                    known_packages.push(candidate.directory);
                } else {
                    packages.push(candidate.directory);
                }
            }
            let mut disabled = catalog.disabled_family_ids()?;
            if let Some((id, _)) = pin {
                disabled.remove(&id);
            }
            Ok((
                known_packages,
                packages,
                inventory,
                disabled,
                preferred_adapter,
                known_versions,
                inputs,
            ))
        })
        .await??;
        self.progress(
            id,
            task_op::RECOGNIZE,
            &format!(
                "已扫描 {} 个文件，筛选出 {} 个扩展适配器候选；接下来检查候选与内置解析器。",
                inventory.files.len(),
                known_packages.len() + packages.len()
            ),
        )
        .await;
        let mut excluded = BTreeSet::new();
        let mut reuse_failures = Vec::new();
        let mut builtin_probes = BTreeMap::new();
        let mut diagnostics = Vec::new();
        let mut known_phase = known_only || !known_packages.is_empty();
        loop {
            if cancellation.is_cancelled() {
                return Err(gamel10n_engines::EngineError::Cancelled.into());
            }
            let mut service = self
                .engine_service()?
                .with_discovery_inputs(inputs.clone())
                .with_disabled_families(disabled.clone())
                .with_preferred_adapter(preferred_adapter.clone())
                .with_excluded_adapters(excluded.clone());
            if known_phase {
                service = service.with_ordered_packages_only();
            }
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<EngineProgress>();
            let report = move |progress| {
                let _ = tx.send(progress);
            };
            let discovered = {
                let discovery = service.discover_with_inventory(
                    &project.game_directory,
                    if known_phase {
                        &known_packages
                    } else {
                        &packages
                    },
                    &inventory,
                    cancellation,
                    Some(&report),
                );
                tokio::pin!(discovery);
                loop {
                    tokio::select! {
                        biased;
                        Some(progress) = rx.recv() => {
                            self.progress(id, task_op::RECOGNIZE, &progress.message).await;
                        }
                        result = &mut discovery => break result,
                    }
                }
            };
            while let Ok(progress) = rx.try_recv() {
                self.progress(id, task_op::RECOGNIZE, &progress.message)
                    .await;
            }
            let discovered = discovered?;
            diagnostics.extend(
                discovered
                    .diagnostics
                    .into_iter()
                    .map(|message| message.chars().take(MAX_DIAGNOSTIC_CHARS).collect::<String>()),
            );
            diagnostics.truncate(MAX_DIAGNOSTICS_RETAINED);
            reuse_failures.extend(discovered.reuse_failures);
            for observation in discovered.builtin_probes {
                builtin_probes.insert(observation.format.clone(), observation);
            }
            let mut retry = false;
            let mut extracted = None;
            let mut known_game = false;
            if let Some(adapter) = discovered.adapter {
                let probe = discovered
                    .probe
                    .ok_or_else(|| CoreError::InvalidData("适配器没有返回资源清单。".into()))?;
                let (adapter_id, version) = adapter
                    .version_identity(Some(&probe))
                    .ok_or_else(|| CoreError::InvalidData("适配器没有返回版本信息。".into()))?;
                let (adapter_id, version) = (adapter_id.to_owned(), version.to_owned());
                let source_directory = adapter
                    .package_directory()
                    .map(|path| path.join(ADAPTER_SRC_DIR));
                let candidate_known =
                    known_versions.contains(&(adapter_id.clone(), version.clone()));
                let coverage = if candidate_known {
                    ExtractionCoverage::Confirmed
                } else {
                    ExtractionCoverage::CheckIfSmall
                };
                match self
                    .extract_adapter(
                        id,
                        adapter,
                        probe,
                        cancellation,
                        coverage,
                        PackageRegistration::Existing,
                        None,
                        None,
                    )
                    .await
                {
                    Ok(count) => {
                        extracted = Some(count);
                        known_game = candidate_known;
                    }
                    Err(CoreError::Engine(gamel10n_engines::EngineError::Incompatible {
                        stage,
                        message,
                    })) => {
                        let message = message.chars().take(MAX_DIAGNOSTIC_CHARS).collect::<String>();
                        if !excluded.insert((adapter_id.clone(), version.clone())) {
                            return Err(CoreError::InvalidData(
                                "候选适配器未被正确排除，识别已停止。".into(),
                            ));
                        }
                        self.progress(
                            id,
                            task_op::RECOGNIZE,
                            &format!("适配器 {adapter_id} {version} 不兼容：{message}；继续检查其他候选。"),
                        )
                        .await;
                        reuse_failures.push(GeneratedAdapterReuseFailure {
                            id: adapter_id,
                            version,
                            failed_stage: stage.into(),
                            evidence: vec![message],
                            source_directory,
                            original_roundtrip_passed: false,
                            input_fingerprint: None,
                        });
                        retry = true;
                    }
                    // Infrastructure failures and errors after committing an extraction must not
                    // spend analysis tokens or replace an otherwise usable adapter.
                    Err(error) => return Err(error),
                }
            }
            reuse_failures.truncate(MAX_REUSE_FAILURES);
            {
                let _project = self.lock_project(id).await?;
                let mut current = self.store.get(id).await?;
                current.extra.insert(
                    "discovery".into(),
                    json!({
                        "reuseFailures": reuse_failures,
                        "builtinProbes": builtin_probes.values().collect::<Vec<_>>(),
                        "diagnostics": diagnostics,
                    }),
                );
                self.store.save(&current).await?;
            }
            if !retry {
                if known_phase && !known_only && extracted.is_none() {
                    known_phase = false;
                    continue;
                }
                return Ok(ExistingRecognition {
                    extracted,
                    inventory,
                    known_game,
                    encoding_warning: if extracted.is_some() {
                        self.saved_output_encoding_warning(id).await?
                    } else {
                        None
                    },
                });
            }
        }
    }

    /// Explicit native-parser command used by the CLI.
    pub(crate) async fn extract_native_adapter(
        &self,
        project: &crate::GameProject,
        format: &str,
        cancellation: &CancellationToken,
    ) -> Result<usize, CoreError> {
        let adapter = AdapterHandle::Native {
            format: format.into(),
        };
        let probe = self.engine_service()?
            .probe_adapter(
                &adapter,
                &project.game_directory,
                &AdaptationInputs::default(),
                cancellation,
            )
            .await?
            .ok_or_else(|| {
                CoreError::InvalidData(
                    "该目录没有匹配的已解包脚本；封包或其他格式需要对应的引擎适配。".into(),
                )
            })?;
        self.extract_adapter(
            &project.id,
            adapter,
            probe,
            cancellation,
            ExtractionCoverage::Confirmed,
            PackageRegistration::ProjectOnly,
            None,
            None,
        )
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Extraction binds an optional current verification to project inputs and catalog registration."
    )]
    async fn extract_adapter(
        &self,
        id: &str,
        adapter: AdapterHandle,
        probe: ProbeResult,
        cancellation: &CancellationToken,
        coverage: ExtractionCoverage,
        registration: PackageRegistration<'_>,
        verified_extraction: Option<Arc<VerifiedExtraction>>,
        inputs: Option<&AdaptationInputs>,
    ) -> Result<usize, CoreError> {
        let project = self.store.get(id).await?;
        let directory = self.project_directory(id)?;
        let files = probe.required_files.clone();
        if files.is_empty() {
            return Err(CoreError::InvalidData("适配器没有声明必需资源。".into()));
        }
        let operation = self
            .task_state(id)
            .await
            .map(|state| state.operation)
            .unwrap_or_else(|| task_op::EXTRACT.into());
        self.progress(id, &operation, "正在核对原始资源。").await;
        let target = directory.clone();
        let game = project.game_directory.clone();
        let resources = files.clone();
        let token = cancellation.clone();
        let legacy_source = if let Some(inputs) = inputs.filter(|inputs| !inputs.files.is_empty()) {
            self.cached_analysis(id)
                .await?
                .as_ref()
                .and_then(|cached| cached.native().ok())
                .filter(|stored| stored.schema_version == ANALYSIS_SCHEMA_SNAPSHOT)
                .filter(|stored| {
                    inputs
                        .files
                        .values()
                        .any(|path| path.starts_with(&stored.source_directory))
                })
                .map(|stored| stored.source_directory.clone())
        } else {
            None
        };
        let inputs = inputs.cloned();
        let (source, hashes) = self
            .run_file_task(id, &operation, move |progress| {
                prepare_source(
                    &target,
                    &game,
                    &resources,
                    inputs.as_ref(),
                    &token,
                    Some(progress),
                )
            })
            .await?;
        if cancellation.is_cancelled() {
            return Err(gamel10n_engines::EngineError::Cancelled.into());
        }
        let service = self.engine_service()?;
        let verified = verified_extraction
            .map(|verified| verified.into_matching_extraction(&service, &adapter, &hashes, &probe))
            .transpose()?
            .flatten();
        let mut extraction = if let Some(extraction) = verified {
            self.progress(id, &operation, "资源与本次验收一致，正在保存已验证的文本。")
                .await;
            extraction
        } else {
            self.progress(id, &operation, "正在提取并验证原文回填。")
                .await;
            service
                .extract_with_original_roundtrip(
                    &adapter,
                    source.directory(),
                    &probe,
                    &hashes,
                    cancellation,
                )
                .await?
        };
        for warning in &probe.warnings {
            if !extraction.warnings.contains(warning) {
                extraction.warnings.push(warning.clone());
            }
        }
        let count = extraction.units.len();
        let coverage_pending =
            coverage == ExtractionCoverage::CheckIfSmall && count < SMALL_EXTRACTION_THRESHOLD;
        let fixed_output_encoding = adapter.fixed_output_encoding(Some(&probe))?;
        let incompatible_encoding = fixed_output_encoding.is_some_and(|encoding| {
            encoding.incompatible_with_language(&crate::workbench::policy(&project.settings).target_language)
        });
        let stored = StoredAnalysis {
            schema_version: if legacy_source.is_some() {
                ANALYSIS_SCHEMA_SNAPSHOT
            } else {
                ANALYSIS_SCHEMA_REFERENCE
            },
            coverage_pending,
            fixed_output_encoding,
            format: adapter.id().into(),
            source_directory: legacy_source.unwrap_or_else(|| project.game_directory.clone()),
            resource_files: files,
            source_hashes: hashes,
            extraction,
            adapter: Some(crate::ExtractionAdapter::capture(&adapter)?),
            probe: Some(probe.clone()),
        };
        if cancellation.is_cancelled() {
            return Err(gamel10n_engines::EngineError::Cancelled.into());
        }
        self.commit_analysis(id, stored).await?;
        if let Some(package) = adapter.package_directory()
            && !coverage_pending
            && !incompatible_encoding
            && !matches!(registration, PackageRegistration::ProjectOnly)
        {
            let catalog = EngineCatalog::open(self.data_directory())?;
            let compatibility = GameCompatibility {
                game_id: id.into(),
                title: project.name,
                variant: probe.engine_id.clone(),
                adapter_version: probe.adapter_version.clone(),
                structure_status: TEST_STATUS_PASSED.into(),
                coverage_confirmed: true,
                runtime_status: TEST_STATUS_NOT_TESTED.into(),
                updated_at: Some(chrono::Utc::now().to_rfc3339()),
            };
            if let PackageRegistration::Trial(replaces) = registration {
                catalog.register_trial_package(package, compatibility, replaces)?;
            } else {
                catalog.register_package(package, Some(compatibility))?;
            }
        }
        for warning in &probe.warnings {
            self.log_task_message(id, warning).await;
        }
        Ok(count)
    }

    pub async fn adapt_project(
        &self,
        id: &str,
        instruction: String,
    ) -> Result<AdaptationResult, CoreError> {
        self.adapt_project_with_objective(id, instruction, None)
            .await
    }

    pub async fn adaptation_objective(
        &self,
        id: &str,
        instruction: &str,
    ) -> Result<AdaptationObjective, CoreError> {
        let project = self.store.get(id).await?;
        let saved = saved_adaptation_objective(&project, &self.project_directory(id)?)?;
        let has_error = self
            .task_state(id)
            .await
            .is_some_and(|task| task.succeeded == Some(false));
        Ok(resolve_adaptation_objective(
            None,
            saved,
            improving_existing(&project),
            instruction,
            has_error,
        ))
    }

    /// Keep the last explicit goal when continuing; new projects start with regular recognition.
    pub async fn recognition_objective(&self, id: &str) -> Result<AdaptationObjective, CoreError> {
        if self.saved_output_encoding_warning(id).await?.is_some() {
            return Ok(AdaptationObjective::Repair);
        }
        let project = self.store.get(id).await?;
        Ok(
            saved_adaptation_objective(&project, &self.project_directory(id)?)?
                .unwrap_or(AdaptationObjective::Develop),
        )
    }

    pub async fn adapt_project_with_objective(
        &self,
        id: &str,
        instruction: String,
        objective: Option<AdaptationObjective>,
    ) -> Result<AdaptationResult, CoreError> {
        self.adapt_with_issue(id, instruction, objective, None)
            .await
    }

    pub async fn adapt_with_issue(
        &self,
        id: &str,
        instruction: String,
        objective: Option<AdaptationObjective>,
        repair_issue: Option<RepairIssue>,
    ) -> Result<AdaptationResult, CoreError> {
        self.adapt_with_glyph_feedback(id, instruction, objective, repair_issue, BTreeMap::new())
            .await
    }

    pub async fn adapt_with_glyph_feedback(
        &self,
        id: &str,
        instruction: String,
        objective: Option<AdaptationObjective>,
        repair_issue: Option<RepairIssue>,
        glyph_feedback: impl Into<FontGlyphFeedback>,
    ) -> Result<AdaptationResult, CoreError> {
        self.adapt_with_repair_feedback(
            id,
            instruction,
            objective,
            repair_issue,
            glyph_feedback,
            crate::launch::RepairLaunchChoice::Unspecified,
        )
        .await
    }

    pub async fn adapt_with_repair_feedback(
        &self,
        id: &str,
        instruction: String,
        objective: Option<AdaptationObjective>,
        repair_issue: Option<RepairIssue>,
        glyph_feedback: impl Into<FontGlyphFeedback>,
        launch_choice: crate::launch::RepairLaunchChoice,
    ) -> Result<AdaptationResult, CoreError> {
        let objective = match objective {
            Some(objective) => objective,
            None => self.adaptation_objective(id, &instruction).await?,
        };
        self.start_adaptation(
            id,
            instruction,
            AdaptationStart {
                glyph_feedback: glyph_feedback.into(),
                objective,
                inventory: None,
                require_model_analysis: false,
                resume: None,
                repair_issue,
                launch_choice,
                previous_build_failure: None,
            },
        )
        .await
    }

    pub async fn resume_adaptation(&self, id: &str) -> Result<AdaptationResult, CoreError> {
        self.resume_adaptation_with_instruction(id, None).await
    }

    /// Resume the saved task. A nonblank answer applies only to its pending question.
    pub async fn resume_adaptation_with_instruction(
        &self,
        id: &str,
        blocker_reply: Option<String>,
    ) -> Result<AdaptationResult, CoreError> {
        let project = self.open_project(id).await?;
        let directory = self.project_directory(id)?;
        let (task, _, _) = self.project_task_snapshot(id).await;
        let saved =
            tokio::task::spawn_blocking(move || resumable_adaptation(&directory, task.as_ref()))
                .await??
                .ok_or_else(|| CoreError::InvalidData("此项目没有可继续的智能识别会话。".into()))?;
        let objective = match saved.objective()? {
            Some(objective) => objective,
            None => saved_adaptation_objective(&project, &self.project_directory(id)?)?
                .unwrap_or(AdaptationObjective::Develop),
        };
        let blocker_reply = blocker_reply.filter(|value| !value.trim().is_empty());
        if blocker_reply.is_some() && !saved.waiting_for_user() {
            return Err(CoreError::InvalidData("当前会话没有待回答的问题。".into()));
        }
        self.start_adaptation(
            id,
            saved.user_instruction,
            AdaptationStart {
                glyph_feedback: FontGlyphFeedback::default(),
                objective,
                inventory: None,
                require_model_analysis: true,
                resume: Some(AdaptationResume {
                    repair_patch: saved.repair_patch,
                    blocker_reply,
                }),
                repair_issue: saved.repair_issue,
                launch_choice: crate::launch::RepairLaunchChoice::Unspecified,
                previous_build_failure: None,
            },
        )
        .await
    }

    async fn finish_recognition(
        &self,
        id: &str,
        operation: &'static str,
        cancellation: &CancellationToken,
        outcome: RecognitionOutcome<'_>,
    ) -> Result<(), CoreError> {
        match outcome.auto_install(cancellation) {
            AutoInstallAction::RunIfArmed if self.is_auto_install_armed(id).await => {
                let (final_op, result) = self
                    .run_auto_install_after_adaptation(id, operation, cancellation)
                    .await;
                return match result {
                    Ok(message) => self.finish(id, final_op, Ok(message)).await,
                    Err(error) => {
                        self.finish(id, final_op, Err(error.to_string())).await?;
                        Err(error)
                    }
                };
            }
            AutoInstallAction::RunIfArmed | AutoInstallAction::Clear => {
                self.clear_auto_install_state(id).await;
            }
            AutoInstallAction::Keep => {}
        }
        let (message, source) = match outcome {
            RecognitionOutcome::Extracted(count) => (
                Ok(format!("识别完成，已提取 {count} 条文本。")),
                LogSource::Application,
            ),
            RecognitionOutcome::Adapted(result) => (
                adaptation_task_outcome(result),
                LogSource::from_model(result.next_action_from_model),
            ),
            RecognitionOutcome::Error(error) => (Err(error.to_string()), LogSource::Application),
        };
        self.finish_with_log_source(id, operation, message, source)
            .await
    }

    async fn run_auto_install_after_adaptation(
        &self,
        id: &str,
        adapt_op: &'static str,
        cancellation: &CancellationToken,
    ) -> (&'static str, Result<String, CoreError>) {
        let _ = self.events.send(crate::AppEvent::OperationEnded(adapt_op));
        self.finish_metrics(id, adapt_op, Some(true)).await;
        let _ = self.events.send(crate::AppEvent::EngineLibraryChanged);
        let _ = self
            .save_project_settings(
                id,
                json!({ project_settings_keys::RECOGNITION_GOAL: task_op::REPAIR }),
            )
            .await;
        if let Err(error) = self
            .await_preview_translation(
                id,
                cancellation,
                "适配已完成，正在等待提前翻译完成后自动生成并安装补丁。",
            )
            .await
        {
            self.clear_auto_install_state(id).await;
            return (task_op::BUILD, Err(error));
        }
        let Some(target) = self.take_auto_install_plan(id).await else {
            return (task_op::BUILD, Ok("适配完成。".into()));
        };
        self.progress(
            id,
            task_op::BUILD,
            "适配已完成，正在使用已译文本自动生成补丁。",
        )
        .await;
        let unit_ids = match target {
            crate::application::PreviewTranslationTarget::All => None,
            crate::application::PreviewTranslationTarget::Selected(ids) => {
                let analysis = match self.cached_analysis(id).await {
                    Ok(Some(analysis)) => analysis,
                    Ok(None) => {
                        return (
                            task_op::BUILD,
                            Err(CoreError::InvalidData(
                                "适配已完成，但找不到已提取的游戏文本。".into(),
                            )),
                        );
                    }
                    Err(error) => return (task_op::BUILD, Err(error)),
                };
                let available: std::collections::HashSet<&str> = analysis
                    .extraction()
                    .units
                    .iter()
                    .map(|unit| unit.id.as_str())
                    .collect();
                let valid: Vec<String> = ids
                    .into_iter()
                    .filter(|unit_id| available.contains(unit_id.as_str()))
                    .collect();
                if valid.is_empty() {
                    return (
                        task_op::BUILD,
                        Err(CoreError::InvalidData(
                            "适配已完成，但提前翻译的文本与最终提取结果不匹配，请手动选择后生成补丁。"
                                .into(),
                        )),
                    );
                }
                Some(valid)
            }
        };
        let patch = match self
            .generate_patch_in_task(id, unit_ids.as_deref(), false, cancellation)
            .await
        {
            Ok(patch) => patch,
            Err(error) => return (task_op::BUILD, Err(error)),
        };
        if let Err(error) = self
            .install_patch_in_task(id, Some(&patch), cancellation)
            .await
        {
            return (task_op::INSTALL, Err(error));
        }
        let translated = self
            .latest_patch(id)
            .await
            .ok()
            .flatten()
            .map(|patch| patch.translated_units);
        let message = match translated {
            Some(count) => format!(
                "适配完成，已使用 {count} 条译文自动生成并安装补丁。请启动游戏检查译文显示、字体和换行。"
            ),
            None => "适配完成，已自动生成并安装补丁。请启动游戏检查译文显示、字体和换行。".into(),
        };
        (task_op::INSTALL, Ok(message))
    }

    async fn start_adaptation(
        &self,
        id: &str,
        instruction: String,
        mut start: AdaptationStart,
    ) -> Result<AdaptationResult, CoreError> {
        let message = if start.resume.is_some() {
            "正在恢复智能识别会话。"
        } else {
            "正在智能适配：准备分析环境和已有进度。"
        };
        let mut cancellation = self.begin(id, task_op::ADAPT, message).await?;
        if start.objective == AdaptationObjective::Repair {
            start.previous_build_failure = cancellation.previous_build_failure.take();
        }
        let result = self
            .run_adaptation(id, instruction, start, &cancellation)
            .await;
        let outcome = match &result {
            Ok(adapted) => RecognitionOutcome::Adapted(adapted),
            Err(error) => RecognitionOutcome::Error(error),
        };
        self.finish_recognition(id, task_op::ADAPT, &cancellation, outcome)
            .await?;
        result
    }

    async fn run_adaptation(
        &self,
        id: &str,
        instruction: String,
        start: AdaptationStart,
        cancellation: &CancellationToken,
    ) -> Result<AdaptationResult, CoreError> {
        if cancellation.is_cancelled() {
            return Err(gamel10n_engines::EngineError::Cancelled.into());
        }
        let project = self.store.get(id).await?;
        let require_model_analysis = start.require_model_analysis
            || crate::projects::extraction_coverage_pending(&project.extra);
        crate::game_directory::validate(&project.game_directory)?;
        // Validate configuration before creating an adaptation workspace or changing its state.
        let objective = start.objective;
        let (provider, limits, api) = self.adaptation_provider(id, objective).await?;
        let _ = self.events.send(crate::AppEvent::AdaptationApiSelected {
            project_id: id.to_owned(),
            api: api.clone(),
        });
        self.metrics_provider(id, task_op::ADAPT, &provider).await;
        let task = match objective {
            AdaptationObjective::Repair => Some(task_op::REPAIR),
            AdaptationObjective::ExpandCoverage => Some(task_op::EXPAND),
            AdaptationObjective::Develop => Some(task_op::ADAPT),
        };
        let continuing = self
            .project_directory(id)?
            .join(ADAPTATION_SESSION_PATH)
            .is_file();
        self.metrics_details(
            id,
            task_op::ADAPT,
            task,
            continuing.then_some(MODE_CONTINUED),
            None,
        )
        .await;
        let improve_existing = improving_existing(&project);
        let resume_session = start.resume.is_some();
        let resume = start.resume.unwrap_or_default();
        let instruction = if !resume_session
            && objective == AdaptationObjective::Repair
            && instruction.trim().is_empty()
        {
            project
                .extra
                .get("adapterRepairNotes")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        } else {
            instruction
        };
        let baseline = if objective == AdaptationObjective::Repair
            || (require_model_analysis && objective == AdaptationObjective::ExpandCoverage)
        {
            self.cached_analysis(id).await?
        } else {
            None
        };
        let directory = self.project_directory(id)?;
        let target = directory.clone();
        let game = project.game_directory.clone();
        let sources = baseline.clone();
        let token = cancellation.clone();
        let mut inputs = self
            .run_file_task(id, task_op::ADAPT, move |progress| {
                let baseline = sources
                    .as_ref()
                    .map(|value| {
                        value.native().map_err(|_| {
                            CoreError::InvalidData(
                                "旧版提取结果没有可校验的资源快照，无法绑定本次适配输入。".into(),
                            )
                        })
                    })
                    .transpose()?;
                adaptation_inputs(&target, &game, baseline, &token, Some(progress))
            })
            .await?;
        let previous = if objective == AdaptationObjective::Repair {
            inputs.repair_issue = if resume_session {
                start.repair_issue
            } else {
                start.repair_issue.or_else(|| {
                    serde_json::from_value(project.extra.get("repairIssue")?.clone()).ok()
                })
            };
            if let Some(saved) = resume.repair_patch
                && let Some(patch_id) = saved["patchId"].as_str()
            {
                inputs.repair_translations = self
                    .patch_directory_by_id(id, patch_id)
                    .ok()
                    .and_then(|dir| Self::patch_text_source(&dir).ok());
                inputs.repair_patch = Some(saved);
            } else {
                inputs.repair_patch = self
                    .repair_patch_evidence(
                        &project,
                        baseline.as_deref(),
                        &mut inputs.repair_translations,
                    )
                    .await
                    .unwrap_or_else(|error| Some(json!({"readError":error.to_string()})));
            }
            if let Some(patch) = &mut inputs.repair_patch
                && patch["patchId"].is_string()
            {
                let directory = directory.clone();
                let game = project.game_directory.clone();
                let game_id = id.to_owned();
                let report = patch.clone();
                if let Ok(Some(comparison)) = tokio::task::spawn_blocking(move || {
                    crate::repair_history::comparison(&directory, &game, &game_id, &report)
                })
                .await
                {
                    patch["comparison"] = comparison;
                }
            }
            if !resume_session {
                self.save_repair_launch_choice(id, start.launch_choice)
                    .await;
            }
            let reported_patch_id = inputs
                .repair_patch
                .as_ref()
                .and_then(|patch| patch["patchId"].as_str())
                .map(str::to_owned);
            let installed_at = inputs
                .repair_patch
                .as_ref()
                .and_then(|patch| patch["installation"]["installedAt"].as_str())
                .map(str::to_owned);
            let needs_launch = inputs
                .repair_patch
                .as_ref()
                .is_none_or(|patch| patch.get("launch").is_none());
            if !resume_session || needs_launch {
                let launch = self
                    .repair_launch_evidence(
                        &project,
                        reported_patch_id.as_deref(),
                        installed_at.as_deref(),
                        start.launch_choice,
                    )
                    .await;
                if let Some(patch) = &mut inputs.repair_patch {
                    patch["launch"] = launch;
                } else {
                    inputs.repair_patch = Some(json!({ "launch": launch }));
                }
            }
            inputs.repair_files = inputs
                .repair_patch_for_resource_replay()
                .and_then(|patch| self.reported_patch_files(id, patch, &inputs.files));
            inputs.record_font_glyph_feedback(start.glyph_feedback);
            self.repair_predecessor(id).await?
        } else {
            None
        };
        if cancellation.is_cancelled() {
            return Err(gamel10n_engines::EngineError::Cancelled.into());
        }
        let project = {
            let _project = self.lock_project(id).await?;
            let mut project = self.store.get(id).await?;
            project
                .extra
                .insert("adaptationObjective".into(), json!(objective));
            if let Some(issue) = inputs.repair_issue {
                project.extra.insert("repairIssue".into(), json!(issue));
            }
            self.store.save(&project).await?;
            project
        };
        let purpose = if objective == AdaptationObjective::Repair {
            "修复"
        } else {
            "分析"
        };
        self.log_task_message(id, &format!("{purpose} API：{api}"))
            .await;
        let discovery = project.extra.get("discovery");
        let reuse_failures = discovery
            .and_then(|value| value.get("reuseFailures"))
            .filter(|value| value.is_array())
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|error| CoreError::InvalidData(format!("适配器复用记录无效：{error}")))?
            .unwrap_or_default();
        let builtin_probes = discovery
            .and_then(|value| value.get("builtinProbes"))
            .filter(|value| value.is_array())
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|error| CoreError::InvalidData(format!("内置解析器探测记录无效：{error}")))?
            .unwrap_or_default();
        let current = catalog_adapter(&project);
        let catalog = self
            .discovery_catalog
            .lock()
            .map_err(|_| CoreError::InvalidData("引擎索引锁已失效。".into()))?
            .open(self.data_directory())?;
        let matching_inventory = match &start.inventory {
            Some(inventory) => inventory.clone(),
            None => Inventory::scan(&project.game_directory)?,
        };
        let matching_inventory = inputs.inventory(matching_inventory)?;
        let mut matching = catalog.matching_packages(&matching_inventory, |path| {
            inputs.file(&project.game_directory, path).ok()
        })?;
        if let Some(pin) = &current {
            matching
                .entry(pin.adapter_id.clone())
                .or_default()
                .insert(pin.version.clone());
        }
        let indexed_packages = catalog.adaptation_package_index(&matching)?;
        let packages = catalog
            .discovery_candidates(
                current
                    .as_ref()
                    .map(|value| (value.adapter_id.as_str(), value.version.as_str())),
            )?
            .into_iter()
            .map(|candidate| candidate.directory)
            .collect();
        let references = catalog.adaptation_reference_directories()?;
        let target_language = crate::workbench::policy(&project.settings).target_language;
        if objective == AdaptationObjective::Develop {
            inputs.font_probe_language = Some(target_language.clone());
        }
        if objective == AdaptationObjective::Repair
            && let Some(baseline) = baseline.as_ref()
            && let Some(failed) = self
                .failed_patch_translations(
                    id,
                    &directory,
                    baseline,
                    &target_language,
                    start.previous_build_failure.as_deref(),
                )
                .await?
        {
            self.log_task_message(
                id,
                &format!(
                    "本次智能修复将复测上次构建失败时的 {} 条译文。",
                    failed.translations.len()
                ),
            )
            .await;
            inputs.failed_build_diagnostic = Some(format!(
                "{}: {}",
                failed.stage,
                failed.diagnostic.chars().take(MAX_DIAGNOSTIC_CHARS).collect::<String>()
            ));
            inputs.failed_build_translations = Some(failed.translations);
        }
        inputs.target_language = Some(target_language);
        let request = AdaptationRequest {
            game_id: id.into(),
            game_directory: project.game_directory.clone(),
            project_directory: directory,
            inputs,
            package_directory: self.data_directory().join(EXTENSIONS_DIR),
            package_directories: packages,
            reference_package_directories: references,
            indexed_packages,
            user_instruction: instruction,
            objective: objective.as_str().into(),
            improve_existing,
            require_model_analysis,
            resume_session,
            reuse_failures,
            builtin_probes,
            discovery_inventory: start.inventory,
            limits,
            baseline_units: baseline
                .as_ref()
                .map(|value| value.extraction().units.as_slice())
                .unwrap_or_default(),
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<EngineProgress>();
        let report = move |progress| {
            let _ = tx.send(progress);
        };
        let service = self
            .engine_service()?
            .with_disabled_families(catalog.disabled_family_ids()?);
        // Keep the engine future out of the recognition future's stack frame.
        let mut future = Box::pin(service.adapt_with_reply(
            &request,
            resume.blocker_reply.as_deref(),
            &provider,
            cancellation,
            Some(&report),
        ));
        let result = loop {
            tokio::select! {
                biased;
                Some(progress) = rx.recv() => self.engine_progress(id, task_op::ADAPT, progress).await?,
                result = &mut future => break result,
            }
        };
        while let Ok(progress) = rx.try_recv() {
            self.engine_progress(id, task_op::ADAPT, progress).await?;
        }
        let mut result = result?;
        if let Some(adapter) = &result.adapter {
            let probe = service
                .probe_adapter(adapter, &project.game_directory, &request.inputs, cancellation)
                .await?
                .ok_or_else(|| CoreError::InvalidData("已发布适配器未匹配当前游戏。".into()))?;
            let trial = result.status == AdaptationStatus::Activated;
            let coverage = if trial
                && !(request.objective.eq_ignore_ascii_case(task_op::REPAIR)
                    && crate::projects::extraction_coverage_pending(&project.extra))
            {
                ExtractionCoverage::Confirmed
            } else {
                ExtractionCoverage::CheckIfSmall
            };
            let count = self
                .extract_adapter(
                    id,
                    adapter.clone(),
                    probe,
                    cancellation,
                    coverage,
                    if trial {
                        PackageRegistration::Trial(previous.as_ref())
                    } else {
                        PackageRegistration::Existing
                    },
                    result.verified_extraction.take(),
                    Some(&request.inputs),
                )
                .await?;
            if trial && let Some(previous) = &previous {
                self.remember_adapter_replacement(id, previous).await?;
            }
            if !trial && count < SMALL_EXTRACTION_THRESHOLD {
                result.status = AdaptationStatus::Incomplete;
                result.summary = format!("已保留 {count} 条文本，主要文本覆盖待确认。");
                result.next_action = "继续适配，核对主要脚本和文本来源。".into();
                result.adapter = None;
            }
        }
        let status = match result.status {
            AdaptationStatus::Activated | AdaptationStatus::Reused => STATUS_COMPLETED,
            AdaptationStatus::Failed | AdaptationStatus::Unavailable => STATUS_FAILED,
            AdaptationStatus::Unsupported => STATUS_UNSUPPORTED,
            _ => STATUS_PAUSED,
        };
        self.metrics_details(
            id,
            task_op::ADAPT,
            None,
            (result.status == AdaptationStatus::Reused).then_some(MODE_REUSED),
            Some(status),
        )
        .await;
        write_json(
            &self.project_directory(id)?.join(ADAPTATION_RESULT_FILE),
            &result,
        )?;
        Ok(result)
    }

    async fn engine_progress(
        &self,
        id: &str,
        operation: &str,
        mut progress: EngineProgress,
    ) -> Result<(), CoreError> {
        let mut snapshot = json!(&progress);
        snapshot["operation"] = json!(operation);
        self.set_task_engine_progress(id, snapshot.clone()).await;
        if let Some(preview) = progress.translation_preview.take() {
            self.publish_translation_preview(id, preview).await;
        }
        self.checkpoint_metrics(id, operation).await;
        if self
            .update_task_progress(id, operation, &progress.message)
            .await
            && !progress.status_only
        {
            self.log_task_message_from(
                id,
                &progress.message,
                LogSource::from_model(progress.message_from_model),
            )
            .await;
        }
        let progress_path = self.project_directory(id)?.join(ADAPTATION_PROGRESS_FILE);
        // Ephemeral progress snapshots must not abort an active task if briefly locked on Windows.
        match tokio::task::spawn_blocking(move || write_json(&progress_path, &snapshot)).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                self.log_task_message(id, &format!("进度快照暂未写入（任务继续）：{error}"))
                    .await;
            }
            Err(error) => {
                self.log_task_message(id, &format!("进度快照暂未写入（任务继续）：{error}"))
                    .await;
            }
        }
        let _ = self.events.send(crate::AppEvent::EngineProgress {
            project_id: id.into(),
            progress,
        });
        Ok(())
    }

    async fn build_source(
        &self,
        id: &str,
        cached: &Arc<CachedAnalysis>,
        cancellation: &CancellationToken,
    ) -> Result<
        (
            AdapterHandle,
            ReadOnlySource,
            Vec<String>,
            BTreeMap<String, String>,
            Option<ProbeResult>,
        ),
        CoreError,
    > {
        if let Ok(stored) = cached.native() {
            let project = self.store.get(id).await?;
            let root = self.project_directory(id)?;
            let baseline = Arc::clone(cached);
            let token = cancellation.clone();
            let operation = self
                .task_state(id)
                .await
                .map(|task| task.operation)
                .unwrap_or_else(|| task_op::BUILD.into());
            let data = self.data_directory().to_owned();
            let (adapter, source) = self
                .run_file_task(id, &operation, move |progress| {
                    let stored = baseline.native()?;
                    let adapter = stored.resolve_adapter(&data)?;
                    let inputs = source_inputs(
                        &root,
                        &project.game_directory,
                        Some(stored),
                        &token,
                        Some(progress.clone()),
                    )?;
                    let (source, _) = prepare_source(
                        &root,
                        &project.game_directory,
                        &stored.resource_files,
                        Some(&inputs),
                        &token,
                        Some(progress),
                    )?;
                    Ok((adapter, source))
                })
                .await?;
            return Ok((
                adapter,
                source,
                stored.resource_files.clone(),
                stored.source_hashes.clone(),
                stored.probe.clone(),
            ));
        }
        let root = self.project_directory(id)?;
        let record: Value = read_json(&root.join("source.json"))?;
        let directory = resolve_relative(
            &root,
            record
                .get("directory")
                .and_then(Value::as_str)
                .ok_or_else(|| CoreError::InvalidData("原文快照记录缺少目录。".into()))?,
        )?;
        crate::cleanup::require_source_materials(&directory)?;
        let probe: ProbeResult = serde_json::from_value(
            record
                .get("probe")
                .cloned()
                .ok_or_else(|| CoreError::InvalidData("缺少保存的资源探测记录。".into()))?,
        )
        .map_err(|e| CoreError::InvalidData(e.to_string()))?;
        let package = resolve_relative(
            &self.data_directory().join(EXTENSIONS_DIR).join(PACKAGES_DIR),
            &format!("{}/{}", probe.adapter_id, probe.adapter_version),
        )?;
        let adapter = if package.is_dir() {
            let adapter_id = probe.adapter_id.clone();
            let version = probe.adapter_version.clone();
            tokio::task::spawn_blocking(move || {
                PackageManifest::pinned_handle(&package, &adapter_id, &version)
            })
            .await??
        } else {
            AdapterHandle::builtin_from_id(&probe.adapter_id).ok_or_else(|| {
                CoreError::InvalidData(format!(
                    "适配器 {} {} 不存在或无法执行；已保存译文可继续校对和翻译。",
                    probe.adapter_id, probe.adapter_version
                ))
            })?
        };
        let mut hashes = BTreeMap::new();
        for item in record
            .get("files")
            .and_then(Value::as_array)
            .ok_or_else(|| CoreError::InvalidData("原文快照记录缺少文件。".into()))?
        {
            let path = item
                .get("relativePath")
                .and_then(Value::as_str)
                .ok_or_else(|| CoreError::InvalidData("无效的资源记录。".into()))?;
            let hash = item
                .get("sha256")
                .and_then(Value::as_str)
                .ok_or_else(|| CoreError::InvalidData("资源缺少哈希。".into()))?;
            hashes.insert(path.to_owned(), hash.to_owned());
        }
        let inputs = AdaptationInputs {
            files: hashes
                .keys()
                .map(|relative| Ok((relative.clone(), resolve_relative(&directory, relative)?)))
                .collect::<Result<_, CoreError>>()?,
            hashes,
            ..Default::default()
        };
        let (source, hashes) = prepare_source(
            &root,
            &directory,
            &inputs.hashes.keys().cloned().collect::<Vec<_>>(),
            Some(&inputs),
            cancellation,
            None,
        )?;
        Ok((
            adapter,
            source,
            probe.required_files.clone(),
            hashes,
            Some(probe),
        ))
    }

    async fn failed_patch_translations(
        &self,
        id: &str,
        directory: &Path,
        baseline: &Arc<CachedAnalysis>,
        target_language: &str,
        previous_failure: Option<&str>,
    ) -> Result<Option<FailedPatchBuild>, CoreError> {
        let stored = baseline.native()?;
        let path = directory.join(FAILED_BUILD_FILE);
        if path.try_exists()? {
            match read_json::<FailedPatchBuild>(&path) {
                Ok(failed) if failed.source_hashes == stored.source_hashes
                    && failed.target_language == target_language => {
                    return Ok(Some(failed));
                }
                Ok(_) => return Ok(None),
                Err(error) => {
                    self.log_task_message(id, &format!("无法读取上次失败构建的复测译文：{error}")).await;
                }
            }
        }
        let Some(diagnostic) = previous_failure else {
            return Ok(None);
        };
        let (language, mut translations) = match self.saved_translations_with_language(id, None, false).await {
            Ok(saved) => saved,
            Err(error) => {
                self.log_task_message(id, &format!("未能从旧版构建记录恢复可复测译文：{error}")).await;
                return Ok(None);
            }
        };
        if language != target_language || translations.is_empty() {
            return Ok(None);
        }
        let units = &stored.extraction.units;
        SharedTextGroups::new(units)?.expand_translations(&mut translations)?;
        let data = self.data_directory().to_owned();
        let snapshot = Arc::clone(baseline);
        match tokio::task::spawn_blocking(move || snapshot.native()?.resolve_adapter(&data)).await? {
            Ok(adapter) => {
                gamel10n_engines::protocol::normalize_patch_translations(
                    &adapter, stored.probe.as_ref(), units, &mut translations,
                );
            }
            Err(error) => {
                self.log_task_message(id, &format!("无法用原适配器规范化旧版构建记录，保留已保存译文：{error}")).await;
            }
        }
        let failed = FailedPatchBuild {
            source_hashes: stored.source_hashes.clone(),
            target_language: language,
            translations: Arc::new(translations),
            stage: OP_BUILD.into(),
            diagnostic: diagnostic.into(),
        };
        self.record_failed_patch(id, &path, &failed).await;
        Ok(Some(failed))
    }

    async fn record_failed_patch(&self, id: &str, path: &Path, failed: &FailedPatchBuild) {
        if let Err(error) = write_json_compact(path, failed) {
            self.log_task_message(id, &format!("无法保存本次失败构建的复测译文：{error}")).await;
        }
    }

    async fn clear_failed_patch_if_covered(
        &self,
        id: &str,
        path: &Path,
        source_hashes: &BTreeMap<String, String>,
        target_language: &str,
        translations: &BTreeMap<String, String>,
    ) {
        if !path.is_file() {
            return;
        }
        let result = (|| -> Result<(), CoreError> {
            let failed: FailedPatchBuild = read_json(path)?;
            if failed.source_hashes != *source_hashes
                || failed.target_language != target_language
                || failed.translations.keys().all(|key| translations.contains_key(key))
            {
                fs::remove_file(path)?;
            }
            Ok(())
        })();
        if let Err(error) = result {
            self.log_task_message(id, &format!("无法清理已失效的构建失败记录：{error}")).await;
        }
    }

    pub async fn generate_patch(
        &self,
        id: &str,
        unit_ids: Option<Vec<String>>,
        reviewed_only: bool,
    ) -> Result<PathBuf, CoreError> {
        let cancellation = self
            .begin(id, task_op::BUILD, "正在检查原始资源和译文。")
            .await?;
        let result = self
            .generate_patch_in_task(id, unit_ids.as_deref(), reviewed_only, &cancellation)
            .await;
        self.finish(
            id,
            task_op::BUILD,
            result
                .as_ref()
                .map(|p| format!("补丁已生成：{}。尚未验证游戏内显示。", p.display()))
                .map_err(ToString::to_string),
        )
        .await?;
        result
    }

    /// Rebuilds a full patch from all currently saved valid translations and installs it in one task.
    pub async fn rebuild_and_install_patch(&self, id: &str) -> Result<PathBuf, CoreError> {
        let cancellation = self
            .begin(id, task_op::BUILD, "正在使用最新译文重新生成补丁。")
            .await?;
        let built = self
            .generate_patch_in_task(id, None, false, &cancellation)
            .await;
        let path = match built {
            Ok(path) => path,
            Err(error) => {
                self.finish(id, task_op::BUILD, Err(error.to_string()))
                    .await?;
                return Err(error);
            }
        };
        let installed = self
            .install_patch_in_task(id, Some(&path), &cancellation)
            .await;
        self.finish(
            id,
            task_op::INSTALL,
            installed
                .as_ref()
                .map(|r| {
                    format!(
                        "补丁已重新生成并安装：写入 {} 个文件，跳过 {} 个相同文件。",
                        r.installed_files, r.unchanged_files
                    )
                })
                .map_err(ToString::to_string),
        )
        .await?;
        installed.map(|_| path)
    }

    /// Builds under an already running project task, preserving its cancellation token.
    pub(crate) async fn generate_patch_in_task(
        &self,
        id: &str,
        unit_ids: Option<&[String]>,
        reviewed_only: bool,
        cancellation: &CancellationToken,
    ) -> Result<PathBuf, CoreError> {
        let result = self
            .build_patch(id, unit_ids, reviewed_only, cancellation)
            .await;
        if let Err(CoreError::PatchTextLocation { unit_ids, .. }) = &result {
            self.set_patch_failure_units(id, unit_ids.clone()).await;
        }
        result
    }

    async fn build_patch(
        &self,
        id: &str,
        unit_ids: Option<&[String]>,
        reviewed_only: bool,
        cancellation: &CancellationToken,
    ) -> Result<PathBuf, CoreError> {
        if cancellation.is_cancelled() {
            return Err(gamel10n_engines::EngineError::Cancelled.into());
        }
        let (language, mut translations) = self
            .saved_translations_with_language(id, unit_ids, reviewed_only)
            .await?;
        if translations.is_empty() {
            return Err(CoreError::InvalidData(
                "所选范围没有可用于补丁的有效译文。".into(),
            ));
        }
        let analysis = self
            .cached_analysis(id)
            .await?
            .ok_or_else(|| CoreError::InvalidData("请先提取游戏文本。".into()))?;
        let units = &analysis.extraction().units;
        let shared_groups = SharedTextGroups::new(units)?;
        let expand = |translations: &mut BTreeMap<String, String>| {
            shared_groups.expand_translations(translations).map_err(|error| {
                let mut located = crate::patch_failure::LocatedUnits::default();
                if let gamel10n_translation::TextError::ConflictingSharedText { indices, .. } = &error {
                    for &index in indices {
                        let unit = &units[index];
                        located.add(unit, &translations[&unit.id]);
                    }
                }
                located.attach(error.into())
            })
        };
        let mut shared_unit_ids = expand(&mut translations)?;
        let (adapter, source_input, files, hashes, probe) =
            self.build_source(id, &analysis, cancellation).await?;
        let source = source_input.directory();
        let service = self.engine_service()?;
        let copies = service
            .patch_translation_copies(&adapter, source, &files, units, &translations, cancellation)
            .await?;
        let copy_count = copies.translations.len();
        let mut copied_unit_ids: Vec<String> = copies.translations.keys().cloned().collect();
        if copy_count > 0 {
            self.check_patch_copies(id, &copies.translations).await?;
            translations.extend(copies.translations);
            shared_unit_ids.extend(expand(&mut translations)?);
        }
        copied_unit_ids.extend(shared_unit_ids.iter().cloned());
        let text_policy = PatchTextPolicy::for_adapter(&adapter, probe.as_ref());
        let normalized_count = text_policy.apply(units, &mut translations);
        let translations = Arc::new(translations);
        let adapter_version = adapter
            .version_identity(probe.as_ref())
            .map(|(id, version)| AdapterVersion {
                adapter_id: id.into(),
                version: version.into(),
            });
        let root = self.project_directory(id)?;
        fs::create_dir_all(root.join(PATCHES_DIR))?;
        let failed_build_path = root.join(FAILED_BUILD_FILE);
        let record_failure = async |stage: &str, error: CoreError, issues: &[ValidationIssue]| {
            if cancellation.is_cancelled() {
                return error;
            }
            let error = crate::patch_failure::locate(&error.to_string(), issues, &translations, units)
                .attach(error);
            let failed = FailedPatchBuild {
                source_hashes: hashes.clone(),
                target_language: language.clone(),
                translations: Arc::clone(&translations),
                stage: stage.into(),
                diagnostic: error.to_string(),
            };
            self.record_failed_patch(id, &failed_build_path, &failed).await;
            error
        };
        let target_language = probe
            .as_ref()
            .filter(|p| p.uses_target_language())
            .map(|_| language.clone());
        let fingerprint = hash_json(&PatchFingerprint {
            adapter: adapter.patch_identity()?,
            sources: &hashes,
            texts: &translations,
            version: PATCH_FINGERPRINT_VERSION,
            builder: service
                .patch_builder_fingerprint(&adapter, cancellation)
                .await?,
            additional_text_copies: (copy_count != 0).then_some(copy_count),
            shared_text_aliases: (!shared_unit_ids.is_empty()).then_some(&shared_unit_ids),
            target_language: target_language.as_deref(),
            resource_order: (files.len() > 1).then_some(&files),
            context: probe
                .iter()
                .flat_map(ProbeResult::request_context)
                .filter(|(_, value)| !value.is_null())
                .collect(),
        })
        .map_err(|e| CoreError::InvalidData(e.to_string()))?;
        let destination = root.join(PATCHES_DIR).join(&fingerprint);
        let result_record = root
            .join(PATCHES_DIR)
            .join(format!("{fingerprint}{PATCH_RESULT_SUFFIX}"));
        if destination.is_dir() && result_record.is_file() {
            let mut previous: PatchResult = read_json(&result_record)?;
            let manifest = crate::patching::read_manifest(&destination)?;
            let payload = resolve_relative(&destination, PAYLOAD_DIRECTORY)?;
            for file in &manifest.files {
                if cancellation.is_cancelled() {
                    return Err(gamel10n_engines::EngineError::Cancelled.into());
                }
                if hash_file(&resolve_relative(&payload, &file.relative_path)?)? != file.sha256 {
                    return Err(CoreError::InvalidData(
                        "已有补丁内容发生变化，请移出这份补丁后重新生成。".into(),
                    ));
                }
            }
            if cancellation.is_cancelled() {
                return Err(gamel10n_engines::EngineError::Cancelled.into());
            }
            previous.is_trial = unit_ids.is_some();
            // Keep the per-build record intact when a new selection produces identical bytes.
            previous.text_policy.get_or_insert(text_policy);
            previous
                .extra
                .entry("adapterVersionRef".into())
                .or_insert_with(|| json!(adapter_version));
            write_json(&root.join(LATEST_PATCH_RESULT_FILE), &previous)?;
            self.clear_failed_patch_if_covered(
                id, &failed_build_path, &hashes, &language, &translations,
            ).await;
            return Ok(destination);
        }
        let patch = tempfile::Builder::new()
            .prefix("patch-")
            .tempdir_in(root.join(PATCHES_DIR))?;
        let payload = patch.path().join(PAYLOAD_DIRECTORY);
        fs::create_dir(&payload)?;
        let mut request = AdapterRequest::new(OP_BUILD, source);
        request.resource_files = Some(files);
        request.translations = Some(translations.clone());
        request.output_directory = Some(payload);
        if let Some(language) = target_language {
            request
                .extra
                .insert("targetLanguage".into(), language.into());
        }
        if let Some(p) = &probe {
            request.set_probe_context(p);
            if p.accepts_patch_locations()
                && analysis.native().is_ok()
                && adapter_version.as_ref().is_some_and(|v| {
                    v.adapter_id == p.adapter_id && v.version == p.adapter_version
                })
            {
                request.set_patch_locations(units);
            }
        }
        self.progress(id, task_op::BUILD, "正在回填译文并验证补丁结构。")
            .await;
        let build_result = service
            .execute_with_hashes(&adapter, &request, Some(&hashes), None, cancellation)
            .await
            .and_then(|response| response.build.ok_or_else(|| {
                gamel10n_engines::EngineError::Protocol("适配器未返回补丁文件清单。".into())
            }));
        let mut built = match build_result {
            Ok(built) => built,
            Err(error) => {
                if records_failed_build(&error) {
                    return Err(record_failure(OP_BUILD, error.into(), &[]).await);
                }
                return Err(error.into());
            }
        };
        built.warnings.extend(copies.warning);
        built.warnings.extend(text_policy.warning(normalized_count));
        if !shared_unit_ids.is_empty() {
            built.warnings.push(format!(
                "已将译文同步到引用同一物理文本字段的 {} 个额外位置。",
                shared_unit_ids.len()
            ));
        }
        let validation = if built.files.is_empty() {
            // With no output structure, the selected texts must match the originals below.
            gamel10n_translation::ValidationResult {
                passed: true,
                issues: Vec::new(),
                runtime_status: TEST_STATUS_NOT_TESTED.into(),
            }
        } else {
            request.operation = OP_VALIDATE.into();
            built.set_output_context(&mut request);
            let result = service
                .execute_with_hashes(&adapter, &request, Some(&hashes), None, cancellation)
                .await
                .and_then(|response| response.validation.ok_or_else(|| {
                    gamel10n_engines::EngineError::Protocol("适配器未返回结构验证结果。".into())
                }));
            match result {
                Ok(validation) => validation,
                Err(error) => {
                    if records_failed_build(&error) {
                        return Err(record_failure(OP_VALIDATE, error.into(), &[]).await);
                    }
                    return Err(error.into());
                }
            }
        };
        if !validation.passed || !validation.issues.is_empty() {
            let report =
                PathBuf::from(PATCHES_DIR).join(format!("{fingerprint}{PATCH_VALIDATION_SUFFIX}"));
            let error = CoreError::InvalidData(format!(
                "补丁结构验证失败：{}。完整校验报告：{}",
                validation.issue_summary(),
                report.display()
            ));
            let error = record_failure(OP_VALIDATE, error, &validation.issues).await;
            write_json(&root.join(&report), &validation)?;
            return Err(error);
        }
        let mut manifest = build_manifest(patch.path(), &hashes)?;
        if let Some(warning) = service
            .patch_font_warning(&request, &built, units, cancellation)
            .await
        {
            built.warnings.push(warning);
        }
        manifest.launch = built.launch_target()?;
        if built.mode == BuildMode::Overlay {
            manifest.mode = built.mode;
            manifest.required_sources.clone_from(&hashes);
        }
        let declared = built
            .files
            .iter()
            .map(|f| f.replace('\\', "/").to_lowercase())
            .collect::<std::collections::HashSet<_>>();
        manifest
            .files
            .retain(|f| declared.contains(&f.relative_path.replace('\\', "/").to_lowercase()));
        if manifest.files.len() != declared.len() {
            return Err(CoreError::InvalidData(
                "补丁文件与适配器声明不一致。".into(),
            ));
        }
        remove_unchanged_files(patch.path(), &mut manifest)?;
        if manifest.files.is_empty() {
            let matching_originals = units
                .iter()
                .filter(|unit| translations.get(&unit.id) == Some(&unit.source_text))
                .count();
            if matching_originals != translations.len() {
                return Err(CoreError::InvalidData(
                    "所选译文与原文有差异，但适配器没有生成相应的补丁文件。".into(),
                ));
            }
            // An empty overlay installs the verified originals, including over a previous patch.
            manifest.mode = BuildMode::Overlay;
            manifest.required_sources.clone_from(&hashes);
        } else if manifest.mode == BuildMode::Replace {
            // Some adapters omit original files entirely, others emit byte-identical copies.
            let mut selected_sources = BTreeMap::new();
            for unit in units {
                if let Some(text) = translations.get(&unit.id) {
                    let original = selected_sources
                        .entry(unit.resource_path.as_str())
                        .or_insert(true);
                    *original &= text == &unit.source_text;
                }
            }
            let mut originals = BTreeMap::new();
            for (path, original) in selected_sources {
                *originals.entry(relative_path_key(path)).or_insert(true) &= original;
            }
            for file in &manifest.files {
                originals.remove(&relative_path_key(&file.relative_path));
            }
            manifest.required_sources = hashes
                .iter()
                .filter(|(path, _)| originals.get(&relative_path_key(path)) == Some(&true))
                .map(|(path, hash)| (path.clone(), hash.clone()))
                .collect();
        }
        if let Some(launch) = &manifest.launch
            && launch.location == gamel10n_engines::protocol::LaunchLocation::Game
        {
            let game = self.store.get(id).await?;
            crate::launch::validate_configuration(&game.game_directory, &launch.configuration)?;
        }
        write_json(&patch.path().join(MANIFEST_FILENAME), &manifest)?;
        if destination.exists() {
            return Err(CoreError::InvalidData(
                "同一补丁目录已存在但缺少提交记录，已有文件已保留。".into(),
            ));
        }
        if cancellation.is_cancelled() {
            return Err(gamel10n_engines::EngineError::Cancelled.into());
        }
        let path = destination;
        let result = PatchResult {
            patch_directory: path
                .strip_prefix(&root)
                .map(Path::to_path_buf)
                .unwrap_or_else(|_| path.clone()),
            launch_executable: built.launch_executable.filter(|_| {
                manifest.launch.as_ref().is_some_and(|launch| {
                    launch.location == gamel10n_engines::protocol::LaunchLocation::Patch
                })
            }),
            total_units: units.len(),
            translated_units: translations.len(),
            is_trial: unit_ids.is_some(),
            text_policy: Some(text_policy),
            validation: serde_json::to_value(validation)
                .map_err(|e| CoreError::InvalidData(e.to_string()))?,
            warnings: built.warnings,
            source_fingerprint: hash_json(&hashes)
                .map_err(|e| CoreError::InvalidData(e.to_string()))?,
            extra: {
                let mut extra = BTreeMap::from([
                    ("adapterVersionRef".into(), json!(adapter_version)),
                    ("launch".into(), json!(manifest.launch)),
                ]);
                if !copied_unit_ids.is_empty() {
                    extra.insert("copiedUnitIds".into(), json!(copied_unit_ids));
                }
                extra
            },
        };
        // The selection is tied to this immutable patch, so later edits do not change its preview.
        write_json_compact(
            &root.join(PATCHES_DIR).join(format!(
                "{}{PATCH_TEXTS_SUFFIX}",
                path.file_name().unwrap_or_default().to_string_lossy()
            )),
            &translations,
        )?;
        write_json(&result_record, &result)?;
        fs::rename(patch.path(), &path)?;
        write_json(&root.join(LATEST_PATCH_RESULT_FILE), &result)?;
        self.clear_failed_patch_if_covered(
            id, &failed_build_path, &hashes, &language, &translations,
        ).await;
        Ok::<_, CoreError>(path)
    }

    async fn repair_patch_evidence(
        &self,
        project: &crate::GameProject,
        baseline: Option<&crate::application::CachedAnalysis>,
        translations: &mut Option<(PathBuf, bool)>,
    ) -> Result<Option<Value>, CoreError> {
        let id = &project.id;
        let latest = self.latest_patch(id).await?;
        let feedback = project.extra.get("adapterRepairFeedback").filter(|_| {
            crate::adapter_feedback::current_adapter(&project.extra)
                .is_some_and(|current| project.extra.get("adapterRepair") == Some(&json!(current)))
        });
        let reported = feedback.and_then(|value| value["patchId"].as_str());
        let patch = match (latest, reported) {
            (Some(latest), Some(reported))
                if latest.patch_directory.file_name() != Some(reported.as_ref()) =>
            {
                self.patch_by_id(id, reported)?
            }
            (None, Some(reported)) => self.patch_by_id(id, reported)?,
            (latest, _) => latest,
        };
        let Some(patch) = patch else {
            return Ok(feedback.cloned().map(|mut value| {
                value["sampleReadError"] = json!("Reported build is unavailable");
                value
            }));
        };
        let patch_id = patch
            .patch_directory
            .file_name()
            .and_then(|s| s.to_str())
            .map(str::to_owned);
        let installation = if let Some(feedback) = feedback {
            feedback["installation"].clone()
        } else {
            PatchInstaller::new(self.project_directory(id)?)
                .read_journal(&project.game_directory)
                .map(|j| j.installation_evidence(&patch.patch_directory))
                .unwrap_or_else(|e| json!({"status":"unconfirmed","readError":e.to_string()}))
        };
        let is_trial = if installation["patchId"].as_str() == patch_id.as_deref() {
            installation["isTrial"].as_bool().unwrap_or(patch.is_trial)
        } else {
            patch.is_trial
        };
        let runtime_status = if feedback.is_some() {
            Some(TEST_STATUS_FAILED)
        } else {
            patch.validation.get("runtimeStatus").and_then(Value::as_str)
        };
        let mut samples = Vec::new();
        *translations = Self::patch_text_source(&patch.patch_directory).ok();
        let page = Self::patch_text_page(patch.patch_directory, 0).await;
        if let (Some(baseline), Ok(page)) = (baseline, &page) {
            for unit in &baseline.extraction().units {
                if let Some(expected) = page.texts.get(&unit.id).and_then(Value::as_str) {
                    let excerpt = |value: &str| {
                        value
                            .chars()
                            .take(MAX_EVIDENCE_EXCERPT_CHARS)
                            .collect::<String>()
                    };
                    samples.push(json!({"id":unit.id,"resource":unit.resource_path,
                        "locator":excerpt(&unit.locator),"source":excerpt(&unit.source_text),
                        "expected":excerpt(expected)}));
                    if samples.len() == MAX_REPAIR_SAMPLES {
                        break;
                    }
                }
            }
        }
        Ok(Some(
            json!({"patchId":patch_id,"installation":installation,"reportedAt":feedback.map(|v| &v["reportedAt"]),
            "adapter":patch.extra.get("adapterVersionRef"),"trial":is_trial,
            "translatedUnits":patch.translated_units,"launchExecutable":patch.launch_executable,
            "runtimeStatus":runtime_status,"warnings":patch.warnings.iter()
                .take(MAX_REPAIR_WARNINGS).map(|s|s.chars().take(MAX_EVIDENCE_EXCERPT_CHARS).collect::<String>()).collect::<Vec<_>>(),
            "samples":samples,"sampleReadError":page.err().map(|e|e.to_string())}),
        ))
    }

    fn patch_directory_by_id(&self, id: &str, patch_id: &str) -> Result<PathBuf, CoreError> {
        if Path::new(patch_id)
            .file_name()
            .and_then(|name| name.to_str())
            != Some(patch_id)
        {
            return Err(CoreError::InvalidData("补丁标识无效。".into()));
        }
        resolve_relative(&self.project_directory(id)?.join(PATCHES_DIR), patch_id)
    }

    fn reported_patch_files(
        &self,
        id: &str,
        patch: &Value,
        originals: &BTreeMap<String, PathBuf>,
    ) -> Option<BTreeMap<String, PathBuf>> {
        let directory = self
            .patch_directory_by_id(id, patch["patchId"].as_str()?)
            .ok()?;
        let manifest = crate::patching::read_manifest(&directory).ok()?;
        if manifest.mode != BuildMode::Replace
            || manifest.launch.is_some()
            || patch["launchExecutable"].is_string()
        {
            return None;
        }
        let payload = resolve_relative(&directory, PAYLOAD_DIRECTORY).ok()?;
        let mut changed = BTreeMap::new();
        for file in manifest.files {
            let path = resolve_relative(&payload, &file.relative_path).ok()?;
            changed.insert(
                file.relative_path.replace('\\', "/").to_lowercase(),
                (file.relative_path, path),
            );
        }
        // The installer removes byte-identical companions from a replacement payload.
        let mut files = originals.clone();
        for (name, path) in &mut files {
            if let Some((_, replacement)) = changed.remove(&name.replace('\\', "/").to_lowercase())
            {
                *path = replacement;
            }
        }
        files.extend(changed.into_values());
        Some(files)
    }

    pub(crate) fn patch_by_id(
        &self,
        id: &str,
        patch_id: &str,
    ) -> Result<Option<PatchResult>, CoreError> {
        let directory = self.patch_directory_by_id(id, patch_id)?;
        let result = directory.with_file_name(format!("{patch_id}{PATCH_RESULT_SUFFIX}"));
        if !directory.is_dir() || !result.is_file() {
            return Ok(None);
        }
        let mut patch: PatchResult = read_json(&result)?;
        patch.patch_directory = directory;
        Ok(Some(patch))
    }

    pub async fn latest_patch(&self, id: &str) -> Result<Option<PatchResult>, CoreError> {
        let root = self.project_directory(id)?;
        let path = root.join(LATEST_PATCH_RESULT_FILE);
        if !path.is_file() {
            return Ok(None);
        }
        let mut result: PatchResult = read_json(&path)?;
        if result.patch_directory.is_relative() {
            result.patch_directory =
                resolve_relative(&root, &result.patch_directory.to_string_lossy())?;
        }
        Ok(Some(result))
    }

    pub(crate) async fn install_patch_in_task(
        &self,
        id: &str,
        expected_directory: Option<&Path>,
        cancellation: &CancellationToken,
    ) -> Result<crate::patching::PatchInstallResult, CoreError> {
        {
            // Serialize the handoff with launch_game's check and process spawn.
            let _project = self.lock_project(id).await?;
            self.progress(id, task_op::INSTALL, "补丁已生成，正在自动安装到游戏目录。")
                .await;
        }
        self.install_patch_in_task_with_overwrite(id, expected_directory, cancellation, false)
            .await
    }

    async fn install_patch_in_task_with_overwrite(
        &self,
        id: &str,
        expected_directory: Option<&Path>,
        cancellation: &CancellationToken,
        overwrite_modified: bool,
    ) -> Result<crate::patching::PatchInstallResult, CoreError> {
        if cancellation.is_cancelled() {
            return Err(gamel10n_engines::EngineError::Cancelled.into());
        }
        let project = self.store.get(id).await?;
        let patch = self
            .latest_patch(id)
            .await?
            .ok_or_else(|| CoreError::InvalidData("尚未生成补丁。".into()))?;
        // Confirmation and automated install handoffs identify an immutable build by its directory.
        if expected_directory.is_some_and(|expected| expected != patch.patch_directory) {
            return Err(CoreError::InvalidData(
                "待安装的补丁已变化，请核对当前补丁后重试。".into(),
            ));
        }
        let root = self.project_directory(id)?;
        let cancellation = cancellation.clone();
        self.run_file_task(id, task_op::INSTALL, move |progress| {
            let fallback = patch.launch_executable.as_ref().map(|executable| {
                gamel10n_engines::protocol::LaunchTarget {
                    location: gamel10n_engines::protocol::LaunchLocation::Patch,
                    configuration: gamel10n_engines::protocol::LaunchConfiguration {
                        executable: executable.clone(),
                        arguments: String::new(),
                        working_directory: GAME_ROOT_DIR.into(),
                    },
                }
            });
            let installer = PatchInstaller::new(root)
                .with_launch_fallback(fallback)
                .with_cancellation(cancellation.clone())
                .with_progress(progress);
            installer.install_with_options(
                &project.game_directory,
                &patch.patch_directory,
                overwrite_modified,
                Some(patch.is_trial),
            )
        })
        .await
    }

    pub async fn install_patch(&self, id: &str) -> Result<(), CoreError> {
        self.install_latest_patch(id, None).await
    }

    pub async fn install_latest_patch(
        &self,
        id: &str,
        expected_directory: Option<&Path>,
    ) -> Result<(), CoreError> {
        self.install_latest_patch_with_overwrite(id, expected_directory, false)
            .await
    }

    pub async fn install_latest_patch_overwriting_modified(
        &self,
        id: &str,
        expected_directory: Option<&Path>,
    ) -> Result<(), CoreError> {
        self.install_latest_patch_with_overwrite(id, expected_directory, true)
            .await
    }

    async fn install_latest_patch_with_overwrite(
        &self,
        id: &str,
        expected_directory: Option<&Path>,
        overwrite_modified: bool,
    ) -> Result<(), CoreError> {
        let cancellation = self
            .begin(id, task_op::INSTALL, "正在核对文件并安装翻译补丁。")
            .await?;
        let result = self
            .install_patch_in_task_with_overwrite(
                id,
                expected_directory,
                &cancellation,
                overwrite_modified,
            )
            .await;
        self.finish(
            id,
            task_op::INSTALL,
            result
                .as_ref()
                .map(|r| {
                    format!(
                        "补丁已安装：写入 {} 个文件，跳过 {} 个相同文件。",
                        r.installed_files, r.unchanged_files
                    )
                })
                .map_err(ToString::to_string),
        )
        .await?;
        result.map(|_| ())
    }
    async fn restore_game_in_task_with_overwrite(
        &self,
        id: &str,
        cancellation: &CancellationToken,
        overwrite_modified: bool,
    ) -> Result<crate::patching::PatchRestoreResult, CoreError> {
        if cancellation.is_cancelled() {
            return Err(gamel10n_engines::EngineError::Cancelled.into());
        }
        let project = self.store.get(id).await?;
        let root = self.project_directory(id)?;
        let cancellation = cancellation.clone();
        self.run_file_task(id, task_op::RESTORE, move |progress| {
            let installer = PatchInstaller::new(root)
                .with_cancellation(cancellation.clone())
                .with_progress(progress);
            if overwrite_modified {
                installer.restore_overwriting_modified(&project.game_directory)
            } else {
                installer.restore(&project.game_directory)
            }
        })
        .await
    }

    pub async fn restore_game(&self, id: &str) -> Result<(), CoreError> {
        self.restore_game_with_overwrite(id, false).await
    }

    pub async fn restore_game_overwriting_modified(&self, id: &str) -> Result<(), CoreError> {
        self.restore_game_with_overwrite(id, true).await
    }

    async fn restore_game_with_overwrite(
        &self,
        id: &str,
        overwrite_modified: bool,
    ) -> Result<(), CoreError> {
        let cancellation = self
            .begin(id, task_op::RESTORE, "正在核对哈希并恢复原版。")
            .await?;
        let result = match self
            .restore_game_in_task_with_overwrite(id, &cancellation, overwrite_modified)
            .await
        {
            Ok(restored) if !restored.conflicts.is_empty() => Err(CoreError::RestoreConflicts {
                restored_files: restored.restored_files,
                removed_files: restored.removed_files,
                conflicts: restored.conflicts,
            }),
            other => other,
        };
        self.finish(
            id,
            task_op::RESTORE,
            result
                .as_ref()
                .map(|r| {
                    format!(
                        "已恢复 {} 个原文件，移除 {} 个补丁文件。",
                        r.restored_files, r.removed_files
                    )
                })
                .map_err(ToString::to_string),
        )
        .await?;
        result.map(|_| ())
    }
    pub async fn verify_engine_version(
        &self,
        id: &str,
        package: &Path,
    ) -> Result<VerificationResult, CoreError> {
        let cancellation = self
            .begin(id, task_op::VERIFY, "正在验证所选适配器发布包。")
            .await?;
        let result = async {
            let baseline = self
                .cached_analysis(id)
                .await?
                .ok_or_else(|| CoreError::InvalidData("请先提取项目文本。".into()))?;
            let (_, source_input, files, _, probe) =
                self.build_source(id, &baseline, &cancellation).await?;
            let source = source_input.directory();
            let manifest = PackageManifest::load(package)?;
            if probe
                .as_ref()
                .is_some_and(|probe| probe.adapter_id != manifest.id)
            {
                return Err(CoreError::InvalidData(
                    "所选项目的原始资源属于另一个引擎，不能用于验证此发布包。".into(),
                ));
            }
            let service = self.engine_service()?;
            let adapter = service
                .verify_package_handle(package, &manifest, &cancellation)
                .await?;
            let root = self.project_directory(id)?.join(VALIDATION_DIR);
            fs::create_dir_all(&root)?;
            let output = tempfile::Builder::new()
                .prefix("package-")
                .tempdir_in(root)?;
            if let Some(probe) = probe {
                let probe = probe.for_adapter_version(&manifest.version);
                service
                    .verify_probed(
                        &adapter,
                        source,
                        &probe,
                        output.path(),
                        &baseline.extraction().units,
                        &cancellation,
                        None,
                    )
                    .await
            } else {
                service
                    .verify(
                        &adapter,
                        source,
                        &files,
                        output.path(),
                        &baseline.extraction().units,
                        &cancellation,
                        None,
                    )
                    .await
            }
            .map_err(CoreError::from)
        }
        .await;
        self.finish(
            id,
            task_op::VERIFY,
            result
                .as_ref()
                .map(|r| r.diagnostics.join("\n"))
                .map_err(ToString::to_string),
        )
        .await?;
        result
    }
}

/// Binds baseline text identities to their recorded bytes without changing any source files.
fn adaptation_inputs(
    project: &Path,
    game: &Path,
    baseline: Option<&StoredAnalysis>,
    cancellation: &CancellationToken,
    progress: Option<FileProgress>,
) -> Result<AdaptationInputs, CoreError> {
    let inputs = source_inputs(project, game, baseline, cancellation, progress)?;
    for (relative, expected) in baseline
        .into_iter()
        .flat_map(|baseline| &baseline.source_hashes)
    {
        if cancellation.is_cancelled() {
            return Err(gamel10n_engines::EngineError::Cancelled.into());
        }
        if !hash_file(&inputs.file(game, relative)?)?.eq_ignore_ascii_case(expected) {
            return Err(CoreError::InvalidData(format!(
                "适配输入与已有提取资源的哈希不一致：{relative}"
            )));
        }
    }
    Ok(inputs)
}

/// Resolves baseline paths; callers validate their bytes before using them.
pub(crate) fn source_inputs(
    project: &Path,
    game: &Path,
    baseline: Option<&StoredAnalysis>,
    cancellation: &CancellationToken,
    progress: Option<FileProgress>,
) -> Result<AdaptationInputs, CoreError> {
    let mut installer = PatchInstaller::new(project);
    if let Some(progress) = &progress {
        installer = installer.with_progress(progress.clone());
    }
    let mut inputs = AdaptationInputs::default();
    let mut bound = BTreeSet::new();
    if let Some(baseline) = baseline {
        if baseline
            .source_directory
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
        {
            return Err(CoreError::InvalidData(
                "已有资源快照路径包含上级目录。".into(),
            ));
        }
        let sources = std::path::absolute(project.join(SOURCES_DIR))?;
        let source = std::path::absolute(&baseline.source_directory)?;
        crate::patching::check_path(&source)?;
        let reference = baseline.schema_version == ANALYSIS_SCHEMA_REFERENCE;
        if (reference && source != std::path::absolute(game)?)
            || (!reference && (source == sources || !source.starts_with(&sources)))
        {
            return Err(CoreError::InvalidData(
                "已有提取结果的资源快照不属于当前项目。".into(),
            ));
        }
        let mut resources = BTreeMap::new();
        for relative in &baseline.resource_files {
            let relative = crate::patching::normalize_relative(relative)?;
            if resources
                .insert(relative.to_lowercase(), relative)
                .is_some()
            {
                return Err(CoreError::InvalidData("已有资源清单包含重复路径。".into()));
            }
        }
        let mut hashes = BTreeMap::new();
        for (relative, hash) in &baseline.source_hashes {
            let relative = crate::patching::normalize_relative(relative)?;
            if hash.len() != SHA256_HEX_LEN || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(CoreError::InvalidData(format!(
                    "已有资源的 SHA-256 无效：{relative}"
                )));
            }
            if hashes.insert(relative.to_lowercase(), hash).is_some() {
                return Err(CoreError::InvalidData("已有资源哈希包含重复路径。".into()));
            }
        }
        if !resources.keys().eq(hashes.keys()) {
            return Err(CoreError::InvalidData(
                "已有资源清单与快照哈希不一致。".into(),
            ));
        }
        for (key, relative) in resources {
            if cancellation.is_cancelled() {
                return Err(gamel10n_engines::EngineError::Cancelled.into());
            }
            let path = if reference {
                installer.resolve_source_file(game, &relative, Some(hashes[&key]))?
            } else {
                crate::patching::safe_path(&source, &relative)?
            };
            if let Some(progress) = &progress {
                progress.file("正在查找已有提取资源", &path, &relative);
            }
            let path = match fs::metadata(&path) {
                Ok(metadata) if metadata.is_file() => path,
                Ok(_) => {
                    return Err(CoreError::InvalidData(format!(
                        "已有资源快照不是普通文件：{relative}"
                    )));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    installer.resolve_original_file(game, &relative)?
                }
                Err(error) => return Err(error.into()),
            };
            inputs
                .hashes
                .insert(relative.clone(), hashes[&key].to_ascii_lowercase());
            inputs.files.insert(relative, path);
            bound.insert(key);
        }
    }
    for entry in installer.read_journal(game)?.entries {
        if cancellation.is_cancelled() {
            return Err(gamel10n_engines::EngineError::Cancelled.into());
        }
        if let Some(backup) = entry.backup_relative_path {
            inputs
                .excluded
                .insert(crate::patching::normalize_relative(&backup)?);
        }
        let relative = crate::patching::normalize_relative(&entry.relative_path)?;
        if !entry.original_existed {
            inputs.excluded.insert(relative);
        } else if !bound.contains(&relative.to_lowercase()) {
            let source = installer.resolve_original_file(game, &relative)?;
            inputs.hashes.insert(relative.clone(), hash_file(&source)?);
            inputs.files.insert(relative, source);
        }
    }
    Ok(inputs)
}

/// Resolves original inputs and holds them for one operation without retaining copies.
pub(crate) fn prepare_source(
    project: &Path,
    game: &Path,
    files: &[String],
    inputs: Option<&AdaptationInputs>,
    cancellation: &CancellationToken,
    progress: Option<FileProgress>,
) -> Result<(ReadOnlySource, BTreeMap<String, String>), CoreError> {
    let bound_hashes: BTreeMap<_, _> = inputs
        .into_iter()
        .flat_map(|inputs| &inputs.hashes)
        .map(|(relative, hash)| (relative.replace('\\', "/").to_lowercase(), hash))
        .collect();
    let installer = PatchInstaller::new(project);
    let mut originals = BTreeMap::new();
    for relative in files {
        if cancellation.is_cancelled() {
            return Err(gamel10n_engines::EngineError::Cancelled.into());
        }
        let source = match inputs {
            Some(inputs) => inputs.file(game, relative)?,
            None => installer.resolve_original_file(game, relative)?,
        };
        originals.insert(relative.clone(), source);
    }
    let excluded = match inputs {
        Some(inputs) => inputs.excluded.clone(),
        None => installer
            .read_journal(game)?
            .entries
            .into_iter()
            .flat_map(|entry| {
                entry
                    .backup_relative_path
                    .into_iter()
                    .chain((!entry.original_existed).then_some(entry.relative_path))
            })
            .collect(),
    };
    let source = ReadOnlySource::open_excluding(game, &originals, &excluded, cancellation)?;
    let mut hashes = BTreeMap::new();
    for relative in files {
        if cancellation.is_cancelled() {
            return Err(gamel10n_engines::EngineError::Cancelled.into());
        }
        let path = resolve_relative(source.directory(), relative)?;
        if let Some(progress) = &progress {
            progress.file("正在校验原始资源", &path, relative);
        }
        let digest = hash_file(&path)?;
        if let Some(expected) = bound_hashes.get(&relative.replace('\\', "/").to_lowercase())
            && !digest.eq_ignore_ascii_case(expected)
        {
            return Err(CoreError::InvalidData(format!(
                "已绑定的原始资源发生变化：{relative}"
            )));
        }
        hashes.insert(relative.clone(), digest);
    }
    Ok((source, hashes))
}

#[cfg(test)]
mod tests;
