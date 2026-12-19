//! Project-owned recognition, adaptation and verified patch operations.

mod adaptation;
mod installation;
mod patch;
mod sources;

pub(crate) use sources::{prepare_source, source_inputs};

use crate::{
    Application, CancellationToken, CoreError, StoredAnalysis,
    application::{ANALYSIS_SCHEMA_REFERENCE, ANALYSIS_SCHEMA_SNAPSHOT, NATIVE_EXTRACTION_FILE},
    catalog::{
        AdapterVersion, DISCOVERY_INDEX_VERSION, ENGINE_TOOLS_DIR, EngineCatalog, GameCompatibility,
    },
    logs::LogSource,
    metrics::{MODE_CONTINUED, MODE_REUSED},
    patching::{TEST_STATUS_FAILED, TEST_STATUS_NOT_TESTED, TEST_STATUS_PASSED},
    settings::project_settings_keys,
    task_op,
};
pub use gamel10n_engines::adaptation::{
    AdaptationObjective, FontGlyphFeedback, GlyphSymptom, RepairIssue,
};
use gamel10n_engines::{
    AdaptationStatus, AdapterHandle, EngineProgress, EngineService, PackageManifest,
    VerificationResult, VerifiedExtraction,
    adaptation::{
        ADAPTATION_SESSION_PATH, AdaptationInputs, AdaptationResult, AdaptationSessionSummary,
        REGULAR_EXTRACTION_MARKER, SMALL_EXTRACTION_THRESHOLD, read_session_summary,
        small_extraction_instruction,
    },
    discovery::{ADAPTER_SRC_DIR, Inventory},
    protocol::{PatchTextPolicy, ProbeResult},
    service::GeneratedAdapterReuseFailure,
};
use gamel10n_translation::files::read_json;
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
                AdaptationStatus::Activated | AdaptationStatus::Reused => {
                    AutoInstallAction::RunIfArmed
                }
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
    format!(
        "已确认回填限制：{warning}\n请复用已验证的解析器和现有文本身份，补齐目标语言的编码与字体支持，并完成译文回填验收。若文字覆盖尚未确认，同时核对主要文本来源。\n\n{instruction}"
    )
}

fn catalog_adapter(project: &crate::GameProject) -> Option<AdapterVersion> {
    crate::adapter_feedback::current_adapter(&project.extra).filter(|adapter| {
        adapter.adapter_id.starts_with("engine.") || adapter.adapter_id.starts_with("template.")
    })
}

/// Older versions recorded successful recognition only in the last task slot.
pub(crate) fn preserve_legacy_recognition(
    directory: &Path,
    previous_task_path: &Path,
) -> Result<(), CoreError> {
    let session = directory.join(ADAPTATION_SESSION_PATH);
    if session.is_file()
        && directory.join(NATIVE_EXTRACTION_FILE).is_file()
        && !session
            .with_file_name(REGULAR_EXTRACTION_MARKER)
            .try_exists()?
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
        && (recognized
            || session
                .with_file_name(REGULAR_EXTRACTION_MARKER)
                .try_exists()?)
    {
        return Ok(None);
    }
    let Some(saved) = read_session_summary(directory)? else {
        return Ok(None);
    };
    if saved.stopped() {
        return Ok(None);
    }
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
            let retry_encoding_repair =
                task.as_ref().is_some_and(|task| {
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
        Ok(self
            .cached_analysis(id)
            .await?
            .as_ref()
            .and_then(|analysis| analysis.native().ok()?.output_encoding_warning(&language)))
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
            diagnostics.extend(discovered.diagnostics.into_iter().map(|message| {
                message
                    .chars()
                    .take(MAX_DIAGNOSTIC_CHARS)
                    .collect::<String>()
            }));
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
                        let message = message
                            .chars()
                            .take(MAX_DIAGNOSTIC_CHARS)
                            .collect::<String>();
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
        let probe = self
            .engine_service()?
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
            .map(|verified| {
                verified.into_matching_shared_extraction(&service, &adapter, &hashes, &probe)
            })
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
                .into()
        };
        for warning in &probe.warnings {
            if !extraction.warnings.contains(warning) {
                Arc::make_mut(&mut extraction)
                    .warnings
                    .push(warning.clone());
            }
        }
        let count = extraction.units.len();
        let coverage_pending =
            coverage == ExtractionCoverage::CheckIfSmall && count < SMALL_EXTRACTION_THRESHOLD;
        let fixed_output_encoding = adapter.fixed_output_encoding(Some(&probe))?;
        let incompatible_encoding = fixed_output_encoding.is_some_and(|encoding| {
            encoding.incompatible_with_language(
                &crate::workbench::policy(&project.settings).target_language,
            )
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

#[cfg(test)]
mod tests;
