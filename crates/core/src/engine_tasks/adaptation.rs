//! Starts and resumes model-assisted adaptation and collects evidence from reported patches.

use super::{
    ADAPTATION_PROGRESS_FILE, ADAPTATION_RESULT_FILE, AdaptationObjective, AdaptationResume,
    AdaptationStart, ExtractionCoverage, FontGlyphFeedback, MAX_DIAGNOSTIC_CHARS,
    PackageRegistration, RecognitionOutcome, RepairIssue, catalog_adapter, resumable_adaptation,
    sources::adaptation_inputs,
};
use crate::{
    Application, CancellationToken, CoreError,
    application::resolve_relative,
    catalog::EXTENSIONS_DIR,
    logs::LogSource,
    metrics::{
        MODE_CONTINUED, MODE_REUSED, STATUS_COMPLETED, STATUS_FAILED, STATUS_PAUSED,
        STATUS_UNSUPPORTED,
    },
    patching::{PAYLOAD_DIRECTORY, PatchInstaller, TEST_STATUS_FAILED},
    settings::{PROTOCOL_RESPONSES, project_settings_keys},
    task_op,
};
use gamel10n_engines::{
    AdaptationStatus, EngineProgress,
    adaptation::{
        ADAPTATION_SESSION_PATH, AdaptationLimits, AdaptationRequest, AdaptationResult,
        SMALL_EXTRACTION_THRESHOLD, mark_session_stopped, read_session_objective,
    },
    discovery::Inventory,
    protocol::BuildMode,
};
use gamel10n_translation::{
    files::{read_json, write_json},
    provider::{ApiProtocol, OpenAiProvider, ProviderSettings, TranslationFormat},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

const MAX_EVIDENCE_EXCERPT_CHARS: usize = 200;
const MAX_REPAIR_SAMPLES: usize = 3;
const MAX_REPAIR_WARNINGS: usize = 4;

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

pub(super) fn resolve_adaptation_objective(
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

impl Application {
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

    /// Stops a paused or waiting adaptation session without deleting workspace files or extractions.
    pub async fn stop_adaptation_session(&self, id: &str) -> Result<bool, CoreError> {
        let _ = self.open_project(id).await?;
        let _project = self.lock_project(id).await?;
        let _lifecycle = self.project_lifecycle.lock().await;
        let project = self.store.get(id).await?;
        if project.is_removed {
            return Err(CoreError::ProjectMissing(id.into()));
        }
        self.ensure_writable().await?;
        let (task, _, _) = self.project_task_snapshot(id).await;
        if task.as_ref().is_some_and(|entry| entry.running) {
            return Err(CoreError::ProjectBusy);
        }
        if self.review_running(id) {
            return Err(CoreError::InvalidData(
                "经验总结正在读取适配资料，请在总结结束或停止后重试。".into(),
            ));
        }
        let directory = self.project_directory(id)?;
        let has_ready_extraction = project
            .extra
            .get("analysis")
            .and_then(|analysis| analysis["unitCount"].as_u64())
            .unwrap_or(0)
            > 0
            && !crate::projects::extraction_coverage_pending(&project.extra);
        let stopped_waiting = tokio::task::spawn_blocking(move || -> Result<Option<bool>, CoreError> {
            let Some(saved) = resumable_adaptation(&directory, task.as_ref())? else {
                return Ok(None);
            };
            let was_waiting = saved.waiting_for_user();
            if !mark_session_stopped(&directory)? {
                return Ok(None);
            }
            let result_path = directory.join(ADAPTATION_RESULT_FILE);
            if result_path.is_file()
                && let Ok(mut result) = read_json::<Value>(&result_path)
                && let Some(report) = result.as_object_mut()
            {
                report.insert("status".into(), json!("Cancelled"));
                report.insert("stoppedByUser".into(), json!(true));
                if let Some(blocker) = report.get_mut("blocker").and_then(Value::as_object_mut) {
                    blocker.remove("question");
                    blocker.remove("nextAction");
                    blocker.insert("kind".into(), json!("stopped"));
                    let has_reason = blocker
                        .get("reason")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty());
                    let has_evidence = blocker
                        .get("evidence")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty());
                    if !has_reason && !has_evidence {
                        report.remove("blocker");
                    }
                }
                let next_action = if has_ready_extraction {
                    ""
                } else {
                    "已手动停止本次智能适配。如需再次尝试，可点击上方“识别与适配”。"
                };
                report.insert("nextAction".into(), json!(next_action));
                write_json(&result_path, &result)?;
            }
            Ok(Some(was_waiting))
        })
        .await??;
        let Some(was_waiting) = stopped_waiting else {
            return Ok(false);
        };
        let message = if was_waiting {
            "已手动停止本次智能适配，等待中的补充信息已取消。"
        } else {
            "已手动停止本次智能适配，可恢复会话已结束。"
        };
        self.commit_stopped_adaptation_state(id, message).await?;
        drop(_lifecycle);
        drop(_project);
        self.log_task_message(id, message).await;
        Ok(true)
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

    pub(super) async fn run_adaptation(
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
                failed
                    .diagnostic
                    .chars()
                    .take(MAX_DIAGNOSTIC_CHARS)
                    .collect::<String>()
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
                .probe_adapter(
                    adapter,
                    &project.game_directory,
                    &request.inputs,
                    cancellation,
                )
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

    pub(super) async fn repair_patch_evidence(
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
            patch
                .validation
                .get("runtimeStatus")
                .and_then(Value::as_str)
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

    pub(super) fn reported_patch_files(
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
}
