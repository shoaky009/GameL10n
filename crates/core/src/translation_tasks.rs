//! Translation task coordination and provider selection, without desktop dependencies.

use crate::{
    Application, CancellationToken, CoreError,
    application::{CachedAnalysis, EXTRACTION_DIR},
    metrics::{MODE_CONTINUED, MODE_NEW},
    settings::{MAX_CONCURRENT_TRANSLATIONS, project_settings_keys},
    task_op,
};
use gamel10n_engines::protocol::ExtractionResult;
use gamel10n_translation::files::{read_json, write_json, write_json_compact};
use gamel10n_translation::{
    execution::{
        MEMORY_DIR, TranslationEngine, TranslationOptions, TranslationRunResult, TranslationTask,
    },
    provider::OpenAiProvider,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

const TRANSLATION_SCOPE_FILE: &str = "translation-scope.json";
const MAX_PREVIEW_SLOT: u8 = 1;
const PERMIT_POLL_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Default)]
pub(crate) struct TranslationScheduler {
    active: Mutex<usize>,
    changed: Notify,
}

struct Permit(Arc<TranslationScheduler>);

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TranslationScope {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<uuid::Uuid>,
    pub unit_ids: Option<Vec<String>>,
    pub build_patch_after: bool,
    pub install_patch_after: bool,
    pub completed: bool,
    pub retranslation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<TranslationOptions>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview_slot: Option<u8>,
}
impl TranslationScope {
    pub fn options(&self) -> TranslationOptions {
        self.clone().into_options()
    }

    fn into_options(self) -> TranslationOptions {
        let mut options = self.options.unwrap_or_default();
        options.unit_ids = self.unit_ids;
        options.retranslation_id = self.retranslation_id;
        options.build_patch_after = self.build_patch_after || self.install_patch_after;
        options.install_patch_after = self.install_patch_after;
        options
    }
    fn from_options(
        options: TranslationOptions,
        task_id: Option<uuid::Uuid>,
        completed: bool,
    ) -> Self {
        Self {
            task_id,
            unit_ids: options.unit_ids.clone(),
            build_patch_after: options.build_patch_after || options.install_patch_after,
            install_patch_after: options.install_patch_after,
            completed,
            retranslation_id: options.retranslation_id.clone(),
            options: Some(options),
            preview_slot: None,
        }
    }
}
enum TranslationInput {
    Committed,
    ResumeCommitted,
    Preview(Arc<CachedAnalysis>),
    ResumePreview(u8),
}

impl Drop for Permit {
    fn drop(&mut self) {
        if let Ok(mut count) = self.0.active.lock() {
            *count = count.saturating_sub(1);
        }
        self.0.changed.notify_waiters();
    }
}

impl Application {
    pub async fn translation_providers(&self, id: &str) -> Result<Vec<OpenAiProvider>, CoreError> {
        let project = self.store.get(id).await?;
        let (providers, _) = self
            .load_translation_providers(id, &project.settings)
            .await?;
        Ok(providers)
    }

    async fn load_translation_providers(
        &self,
        id: &str,
        project_settings: &Value,
    ) -> Result<(Vec<OpenAiProvider>, usize), CoreError> {
        let settings = self.settings().await?;
        let (configured, primary_count) = settings
            .api_configuration
            .project_translation_profiles(project_settings);
        if configured.is_empty() {
            return Err(CoreError::InvalidData("请先选择可用的翻译 API。".into()));
        }
        let mut providers = Vec::with_capacity(configured.len());
        let mut active_primaries = 0;
        let mut unavailable = Vec::new();
        for (index, profile) in configured.into_iter().enumerate() {
            match self
                .decrypt_key(profile)
                .await
                .and_then(|key| profile.translation_provider(key))
            {
                Ok(provider) => {
                    providers.push(provider);
                    active_primaries += usize::from(index < primary_count);
                }
                Err(error) => {
                    unavailable.push(format!("翻译 API「{}」不可用：{error}", profile.name))
                }
            }
        }
        if providers.is_empty() {
            return Err(CoreError::InvalidData(unavailable.join("\n")));
        }
        for message in unavailable {
            self.log_task_message(id, &message).await;
        }
        Ok((providers, active_primaries.max(1)))
    }

    async fn translation_permit(
        &self,
        cancellation: &CancellationToken,
    ) -> Result<Permit, CoreError> {
        loop {
            if cancellation.is_cancelled() {
                return Err(gamel10n_engines::EngineError::Cancelled.into());
            }
            let notified = self.translation_scheduler.changed.notified();
            let maximum = self
                .settings()
                .await?
                .maximum_translations
                .clamp(1, MAX_CONCURRENT_TRANSLATIONS);
            {
                let mut active = self
                    .translation_scheduler
                    .active
                    .lock()
                    .map_err(|_| CoreError::InvalidData("翻译任务调度器不可用。".into()))?;
                if *active < maximum {
                    *active += 1;
                    return Ok(Permit(Arc::clone(&self.translation_scheduler)));
                }
            }
            tokio::select! {
                biased;
                _ = cancellation.cancelled() => return Err(gamel10n_engines::EngineError::Cancelled.into()),
                _ = notified => {}
                _ = tokio::time::sleep(PERMIT_POLL_INTERVAL) => {}
            }
        }
    }

    /// Translates inside an existing project task and releases its scheduler permit before returning.
    async fn translate_in_task(
        &self,
        id: &str,
        options: &mut TranslationOptions,
        task_id: Option<uuid::Uuid>,
        operation: &str,
        input: TranslationInput,
        cancellation: &CancellationToken,
    ) -> Result<TranslationRunResult, CoreError> {
        let project = self.store.get(id).await?;
        if options.batch_size == TranslationOptions::DEFAULT_BATCH_SIZE {
            options.batch_size = project
                .settings
                .get(project_settings_keys::BATCH_SIZE)
                .and_then(Value::as_u64)
                .unwrap_or(TranslationOptions::DEFAULT_BATCH_SIZE as u64)
                as usize;
        }
        let (providers, primary_count) = self
            .load_translation_providers(id, &project.settings)
            .await?;
        options.primary_provider_count = primary_count;
        let policy = crate::workbench::validated_policy(&project.settings)?;
        let directory = self.store.directory(id)?;
        self.report_translation_progress(
            id,
            operation,
            &format!(
                "文本翻译 API：{}",
                format_translation_groups(&providers, primary_count, |provider| format!(
                    "{}（{}）",
                    provider.display_name(),
                    provider.model()
                ))
            ),
            None,
        )
        .await;
        match &input {
            TranslationInput::Preview(analysis) => {
                let scope = TranslationScope::from_options(options.clone(), task_id, false);
                self.save_preview_input(id, scope, Arc::clone(analysis))
                    .await?
            }
            TranslationInput::Committed if !options.candidate_only => {
                let scope = TranslationScope::from_options(options.clone(), task_id, false);
                self.save_translation_scope(id, scope).await?
            }
            _ => {}
        }
        // Release translation concurrency capacity before building, but keep the project task.
        let result = {
            let _permit = self.translation_permit(cancellation).await?;
            let mode = match input {
                TranslationInput::ResumeCommitted | TranslationInput::ResumePreview(_) => {
                    MODE_CONTINUED
                }
                TranslationInput::Committed | TranslationInput::Preview(_) => MODE_NEW,
            };
            let analysis = match input {
                TranslationInput::Preview(analysis) => analysis,
                TranslationInput::ResumePreview(slot) => {
                    let path = preview_input_path(&directory, slot)?;
                    let extraction: ExtractionResult =
                        tokio::task::spawn_blocking(move || read_json(&path)).await??;
                    gamel10n_translation::validate_units(&extraction.units)?;
                    Arc::new(CachedAnalysis::Preview(Arc::new(extraction)))
                }
                TranslationInput::Committed | TranslationInput::ResumeCommitted => self
                    .cached_analysis(id)
                    .await?
                    .ok_or_else(|| CoreError::InvalidData("请先识别并提取游戏文本。".into()))?,
            };
            if let Some(warning) = analysis
                .native()
                .ok()
                .and_then(|stored| stored.output_encoding_warning(&policy.target_language))
            {
                self.log_task_message(id, &warning).await;
            }
            self.start_translation_metrics(id, operation, mode, &providers)
                .await;
            let engine = TranslationEngine::new(
                directory,
                Some(self.data_directory().join(MEMORY_DIR).join(id)),
            );
            let (progress_tx, mut progress_rx) = tokio::sync::mpsc::unbounded_channel();
            let report = move |progress| {
                let _ = progress_tx.send(progress);
            };
            let source = crate::workbench::TranslationSource::new(&analysis, &policy);
            let run = engine.run_task(
                &analysis.extraction().units,
                &providers,
                &policy,
                TranslationTask {
                    id: task_id,
                    options,
                },
                cancellation,
                report,
            );
            tokio::pin!(run);
            let result = loop {
                tokio::select! {
                    result = &mut run => break result,
                    Some(progress) = progress_rx.recv() => {
                        self.translation_progress(id, operation, &source, options, progress).await;
                    },
                }
            };
            while let Ok(progress) = progress_rx.try_recv() {
                self.translation_progress(id, operation, &source, options, progress)
                    .await;
            }
            let metrics_succeeded = match &result {
                Ok(run_result) => Some(run_result.failed == 0),
                Err(gamel10n_translation::execution::ExecutionError::Cancelled) => None,
                Err(_) => Some(false),
            };
            self.finish_translation_metrics(id, metrics_succeeded).await;
            let mut cache = self.workbenches.lock().await;
            self.workbench_revision
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            cache.remove(id);
            drop(cache);
            self.invalidate_paged_workbench(id);
            result.map_err(|error| match error {
                gamel10n_translation::execution::ExecutionError::Cancelled => {
                    CoreError::Engine(gamel10n_engines::EngineError::Cancelled)
                }
                error => CoreError::InvalidData(error.to_string()),
            })?
        };
        Ok(result)
    }

    pub async fn translate_project(
        &self,
        id: &str,
        options: TranslationOptions,
    ) -> Result<TranslationRunResult, CoreError> {
        self.run_translation(
            id,
            options,
            Some(uuid::Uuid::new_v4()),
            TranslationInput::Committed,
        )
        .await
    }

    async fn run_translation(
        &self,
        id: &str,
        mut options: TranslationOptions,
        task_id: Option<uuid::Uuid>,
        mut input: TranslationInput,
    ) -> Result<TranslationRunResult, CoreError> {
        let operation = if options.retranslation_id.is_some() {
            task_op::RETRANSLATE
        } else if options.candidate_only {
            task_op::CANDIDATE
        } else {
            task_op::TRANSLATE
        };
        let side_task = if operation == task_op::TRANSLATE
            && !options.build_patch_after
            && !options.install_patch_after
            && !matches!(input, TranslationInput::ResumeCommitted)
        {
            self.begin_preview_translation(
                id,
                matches!(input, TranslationInput::ResumePreview(_)),
                options.unit_ids.as_deref(),
            )
            .await?
        } else {
            None
        };
        let parallel = side_task.is_some();
        let (cancellation, preview) = match side_task {
            Some(task) => task,
            None => (self.begin(id, operation, "翻译任务等待执行。").await?, None),
        };
        if let Some(analysis) = preview
            && matches!(input, TranslationInput::Committed)
        {
            input = TranslationInput::Preview(analysis);
        }
        let operation = if parallel {
            task_op::PREVIEW_TRANSLATE
        } else {
            operation
        };
        let mut final_operation = operation;
        let mut patch = None;
        let mut installed = false;
        let result = async {
            if matches!(
                input,
                TranslationInput::ResumeCommitted | TranslationInput::ResumePreview(_)
            ) {
                let current: ScopeHeader =
                    read_json(&self.project_directory(id)?.join(TRANSLATION_SCOPE_FILE))?;
                let slot = match input {
                    TranslationInput::ResumePreview(slot) => Some(slot),
                    _ => None,
                };
                if current.completed || current.task_id != task_id || current.preview_slot != slot {
                    return Err(CoreError::InvalidData(
                        "上次翻译的范围已更新，请重新选择。".into(),
                    ));
                }
            }
            let result = self
                .translate_in_task(id, &mut options, task_id, operation, input, &cancellation)
                .await?;
            if options.candidate_only || result.failed != 0 {
                return Ok(result);
            }
            // A failed build/install must remain resumable even when every translation is already saved.
            if options.build_patch_after || options.install_patch_after {
                let _ = self.events.send(crate::AppEvent::OperationEnded(operation));
                final_operation = task_op::BUILD;
                self.progress(
                    id,
                    task_op::BUILD,
                    "翻译已保存，正在检查原始资源并生成补丁。",
                )
                .await;
                let built = self
                    .generate_patch_in_task(id, options.unit_ids.as_deref(), false, &cancellation)
                    .await?;
                patch = Some(built.clone());
                if options.install_patch_after {
                    final_operation = task_op::INSTALL;
                    self.install_patch_in_task(id, Some(&built), &cancellation)
                        .await?;
                    installed = true;
                }
            }
            if cancellation.is_cancelled() {
                return Err(gamel10n_engines::EngineError::Cancelled.into());
            }
            self.save_translation_scope(id, TranslationScope::from_options(options, task_id, true))
                .await?;
            Ok::<_, CoreError>(result)
        }
        .await;
        let outcome = match &result {
            Ok(result) if result.failed > 0 => Err(format!(
                "翻译未全部完成。成功 {} 条，失败 {} 条。",
                result.completed, result.failed
            )),
            Ok(result) => Ok(if installed {
                "翻译完成，已自动生成并安装补丁。请启动游戏检查译文显示、字体和换行。".into()
            } else if let Some(path) = &patch {
                format!("补丁已生成：{}。尚未验证游戏内显示。", path.display())
            } else {
                format!(
                    "翻译完成：成功 {} 条，失败 {} 条。",
                    result.completed, result.failed
                )
            }),
            Err(error) => Err(error.to_string()),
        };
        if parallel {
            self.finish_preview_translation(id, outcome).await?;
        } else {
            self.finish(id, final_operation, outcome).await?;
        }
        result
    }

    pub async fn resume_translation(
        &self,
        id: &str,
        collect_translations: bool,
    ) -> Result<TranslationRunResult, CoreError> {
        self.ensure_writable().await?;
        let scope = self
            .translation_scope(id)
            .await?
            .filter(|scope| !scope.completed)
            .ok_or_else(|| CoreError::InvalidData("找不到可继续的翻译任务。".into()))?;
        let input = if let Some(slot) = scope.preview_slot {
            self.open_project(id).await?;
            TranslationInput::ResumePreview(slot)
        } else {
            TranslationInput::ResumeCommitted
        };
        let task_id = scope.task_id;
        let mut options = scope.into_options();
        options.collect_translations = collect_translations;
        self.run_translation(id, options, task_id, input).await
    }

    async fn report_translation_progress(
        &self,
        id: &str,
        operation: &str,
        message: &str,
        progress: Option<&gamel10n_translation::execution::TranslationProgress>,
    ) {
        if operation == task_op::PREVIEW_TRANSLATE {
            self.preview_translation_progress(id, message, progress)
                .await;
        } else {
            if let Some(progress) = progress {
                self.set_task_translation_progress(id, progress).await;
            }
            self.progress(id, operation, message).await;
        }
    }

    async fn translation_progress(
        &self,
        id: &str,
        operation: &str,
        source: &crate::workbench::TranslationSource<'_>,
        options: &TranslationOptions,
        mut progress: gamel10n_translation::execution::TranslationProgress,
    ) {
        self.checkpoint_translation_metrics(id).await;
        if !progress.updates.is_empty() || !progress.failure_updates.is_empty() {
            let cached = self.workbenches.lock().await.get(id).cloned();
            if let Some(workbench) = cached {
                source.apply(&mut *workbench.lock().await, &mut progress, options);
            }
        }
        self.report_translation_progress(id, operation, &progress.message, Some(&progress))
            .await;
        let _ = self.events.send(crate::AppEvent::TranslationChanged {
            project_id: id.into(),
            parallel: operation == task_op::PREVIEW_TRANSLATE,
            progress,
        });
    }

    async fn save_preview_input(
        &self,
        id: &str,
        mut scope: TranslationScope,
        analysis: Arc<CachedAnalysis>,
    ) -> Result<(), CoreError> {
        let directory = self.project_directory(id)?;
        tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
            let scope_path = directory.join(TRANSLATION_SCOPE_FILE);
            let previous = saved_preview_slot(&directory);
            // Keep the previous input readable until the new scope has committed.
            let slot = if previous == Some(0) {
                MAX_PREVIEW_SLOT
            } else {
                0
            };
            let input_path = preview_input_path(&directory, slot)?;
            let source = analysis.extraction();
            if let Some(ids) = &scope.unit_ids {
                let selected: std::collections::HashSet<_> = ids.iter().collect();
                let units: Vec<_> = source
                    .units
                    .iter()
                    .filter(|unit| selected.contains(&unit.id))
                    .collect();
                if units.is_empty() || units.len() != selected.len() {
                    return Err(CoreError::InvalidData(
                        "文本选区为空或已失效，请重新选择。".into(),
                    ));
                }
                #[derive(Serialize)]
                struct SelectedInput<'a> {
                    units: Vec<&'a crate::TranslationUnit>,
                }
                write_json_compact(&input_path, &SelectedInput { units })?;
            } else {
                write_json_compact(&input_path, source)?;
            }
            scope.preview_slot = Some(slot);
            write_json(&scope_path, &scope)?;
            if let Some(old) = previous
                && let Ok(path) = preview_input_path(&directory, old)
            {
                let _ = std::fs::remove_file(path);
            }
            Ok(())
        })
        .await?
    }

    async fn save_translation_scope(
        &self,
        id: &str,
        scope: TranslationScope,
    ) -> Result<(), CoreError> {
        let directory = self.store.directory(id)?;
        let path = directory.join(TRANSLATION_SCOPE_FILE);
        tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
            write_json(&path, &scope)?;
            for slot in 0..=MAX_PREVIEW_SLOT {
                let _ = std::fs::remove_file(preview_input_path(&directory, slot)?);
            }
            Ok(())
        })
        .await??;
        Ok(())
    }
    pub async fn translation_scope(&self, id: &str) -> Result<Option<TranslationScope>, CoreError> {
        let path = self.store.directory(id)?.join(TRANSLATION_SCOPE_FILE);
        if !path.is_file() {
            return Ok(None);
        }
        Ok(Some(gamel10n_translation::files::read_json(&path)?))
    }
    pub async fn task_api_summary(&self, id: &str) -> Result<String, CoreError> {
        let project = self.store.get(id).await?;
        let settings = self.settings().await?;
        let configuration = &settings.api_configuration;
        let analysis = configuration.project_analysis_profile_id(&project.settings);
        let repair = configuration.project_repair_profile_id(&project.settings);
        let label = |id: &str| {
            configuration
                .profiles
                .iter()
                .find(|profile| profile.id == id)
                .map(|profile| {
                    format!(
                        "{}（{} · {}）",
                        profile.name, profile.model, profile.protocol
                    )
                })
                .unwrap_or_else(|| "配置不可用".into())
        };
        let analysis = analysis.map(label).unwrap_or_else(|| "未选择".into());
        let repair = repair.map(label).unwrap_or_else(|| "未选择".into());
        let current = if project
            .extra
            .get("adaptationObjective")
            .and_then(Value::as_str)
            == Some("Repair")
        {
            &repair
        } else {
            &analysis
        };
        let (ids, primary_count) = configuration.project_translation_groups(&project.settings);
        let translation = format_translation_groups(&ids, primary_count, |id| label(id));
        Ok(format!(
            "分析 API：{analysis}\n用途：智能识别、适配和总结\n修复 API：{repair}\n用途：崩溃、字体及补丁问题修复\n翻译 API：{translation}\n用途：文本翻译、重译和候选译文\n当前适配 API：{current}"
        ))
    }
}

fn format_translation_groups<T>(
    profiles: &[T],
    primary_count: usize,
    label: impl Fn(&T) -> String,
) -> String {
    match profiles {
        [] => "未选择".into(),
        [one] => label(one),
        _ => {
            let (primary, backup) = profiles.split_at(primary_count);
            let mut text = format!(
                "主力 {}",
                primary.iter().map(&label).collect::<Vec<_>>().join(" + ")
            );
            if !backup.is_empty() {
                text.push_str("　备用 ");
                text.push_str(&backup.iter().map(label).collect::<Vec<_>>().join(" → "));
            }
            text
        }
    }
}

fn preview_input_path(
    directory: &std::path::Path,
    slot: u8,
) -> Result<std::path::PathBuf, CoreError> {
    if slot > MAX_PREVIEW_SLOT {
        return Err(CoreError::InvalidData("翻译输入快照无效。".into()));
    }
    Ok(directory
        .join(EXTRACTION_DIR)
        .join(format!("translation-input-{slot}.json")))
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct ScopeHeader {
    task_id: Option<uuid::Uuid>,
    completed: bool,
    preview_slot: Option<u8>,
}

pub(crate) fn saved_preview_slot(directory: &std::path::Path) -> Option<u8> {
    if !(0..=MAX_PREVIEW_SLOT)
        .any(|slot| preview_input_path(directory, slot).is_ok_and(|path| path.is_file()))
    {
        return None;
    }
    let slot = read_json::<ScopeHeader>(&directory.join(TRANSLATION_SCOPE_FILE))
        .ok()?
        .preview_slot?;
    preview_input_path(directory, slot)
        .ok()?
        .is_file()
        .then_some(slot)
}

#[cfg(test)]
mod tests;
