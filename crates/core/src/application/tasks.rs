//! Starts and finishes project tasks, tracks progress and persists task summaries.

use super::{
    AppEvent, Application, LiveTranslationProgress, PreviewTranslationStatus, StoredTaskState,
    TASK_STATE_FILENAME, TaskEntry, TaskGuard, TaskKind, TaskState,
};
use crate::{
    CancellationToken, CoreError, GameProject, engine_tasks::ADAPTATION_RESULT_FILE,
    logs::LogSource, settings::project_settings_keys::RECOGNITION_GOAL, task_op,
};
use gamel10n_translation::files::{read_json, write_json};
use std::{
    collections::HashMap,
    sync::{Arc, atomic::Ordering},
};

impl Application {
    pub async fn task_states(&self) -> HashMap<String, TaskState> {
        self.tasks
            .lock()
            .await
            .iter()
            .map(|(id, entry)| (id.clone(), entry.visible_state().clone()))
            .collect()
    }

    pub(crate) async fn has_running_tasks(&self) -> bool {
        self.tasks
            .lock()
            .await
            .values()
            .any(|task| task.visible_state().running)
    }

    pub async fn cancel(&self, id: &str) {
        if let Some(entry) = self.tasks.lock().await.get(id) {
            if entry.state.running {
                entry.cancellation.cancel();
            } else if let Some(run) = &entry.translation {
                run.cancellation.cancel();
            }
        }
    }

    pub async fn cancel_preview_translation(&self, id: &str) {
        if let Some(run) = self
            .tasks
            .lock()
            .await
            .get(id)
            .and_then(|task| task.translation.as_ref())
        {
            run.cancellation.cancel();
        }
    }

    pub async fn task_state(&self, id: &str) -> Option<TaskState> {
        self.tasks
            .lock()
            .await
            .get(id)
            .map(|entry| entry.visible_state().clone())
    }

    pub(crate) async fn writing_review_evidence(&self, id: &str) -> bool {
        self.tasks
            .lock()
            .await
            .get(id)
            .is_some_and(|entry| entry.state.running && entry.writes_review_evidence)
    }

    /// Requests cancellation of all active project tasks and reviews before closing the host.
    pub async fn cancel_all_tasks(&self) -> bool {
        let mut active = false;
        for task in self.tasks.lock().await.values() {
            if task.state.running {
                task.cancellation.cancel();
                active = true;
            }
            if let Some(run) = &task.translation {
                run.cancellation.cancel();
                active = true;
            }
        }
        for review in self
            .review_tasks()
            .values()
            .filter(|review| review.state.running)
        {
            review.cancellation.cancel();
            active = true;
        }
        for extraction in self
            .terminology_tasks()
            .values()
            .filter(|extraction| extraction.state.running)
        {
            extraction.cancellation.cancel();
            active = true;
        }
        active
    }

    pub(crate) async fn project_task_snapshot(
        &self,
        id: &str,
    ) -> (Option<TaskState>, bool, Option<PreviewTranslationStatus>) {
        let tasks = self.tasks.lock().await;
        let task = tasks.get(id);
        (
            task.map(|entry| entry.state.clone()),
            task.is_some_and(|entry| entry.preview.is_some()),
            task.and_then(|entry| entry.translation.as_ref().map(|run| run.status.clone())),
        )
    }

    pub(crate) async fn set_task_engine_progress(&self, id: &str, snapshot: serde_json::Value) {
        let mut tasks = self.tasks.lock().await;
        if let Some(entry) = tasks.get_mut(id)
            && entry.state.running
        {
            entry.engine_progress = Some(snapshot);
        }
    }

    pub(crate) async fn running_engine_progress(&self, id: &str) -> Option<serde_json::Value> {
        let tasks = self.tasks.lock().await;
        tasks
            .get(id)
            .filter(|entry| entry.state.running)
            .and_then(|entry| entry.engine_progress.clone())
    }

    pub(crate) async fn set_task_translation_progress(
        &self,
        id: &str,
        progress: &gamel10n_translation::execution::TranslationProgress,
    ) {
        let mut tasks = self.tasks.lock().await;
        if let Some(entry) = tasks.get_mut(id)
            && entry.state.running
        {
            entry.translation_progress = Some(LiveTranslationProgress {
                completed: progress.completed,
                total: progress.total,
                cache_hits: progress.cache_hits,
                failed: progress.failed,
                usage: progress.usage.clone(),
                units_per_second: progress.units_per_second,
                provider_states: progress.provider_states.clone(),
            });
        }
    }

    pub(crate) async fn running_translation_progress(
        &self,
        id: &str,
    ) -> Option<LiveTranslationProgress> {
        let tasks = self.tasks.lock().await;
        tasks
            .get(id)
            .filter(|entry| entry.state.running)
            .and_then(|entry| entry.translation_progress.clone())
    }

    pub(crate) async fn begin(
        &self,
        id: &str,
        operation: &str,
        message: &str,
    ) -> Result<TaskGuard<'_>, CoreError> {
        self.begin_with_review_evidence(
            id,
            operation,
            message,
            matches!(operation, task_op::RECOGNIZE | task_op::ADAPT),
        )
        .await
    }

    pub(crate) async fn begin_with_review_evidence(
        &self,
        id: &str,
        operation: &str,
        message: &str,
        writes_review_evidence: bool,
    ) -> Result<TaskGuard<'_>, CoreError> {
        let _project = self.lock_project(id).await?;
        let _lifecycle = self.project_lifecycle.lock().await;
        if self.store.get(id).await?.is_removed {
            return Err(CoreError::ProjectMissing(id.into()));
        }
        self.ensure_writable().await?;
        if self.tasks.lock().await.get(id).is_some_and(|entry| {
            entry.state.running
                || (entry.translation.is_some()
                    && !matches!(operation, task_op::ADAPT | task_op::RECOGNIZE))
        }) {
            return Err(CoreError::ProjectBusy);
        }
        if writes_review_evidence && self.review_running(id) {
            return Err(CoreError::InvalidData(
                "经验总结正在读取适配资料，请在总结结束或停止后重试。".into(),
            ));
        }
        let cancellation = CancellationToken::new();
        let state = TaskState {
            project_id: id.into(),
            operation: operation.into(),
            running: true,
            message: message.into(),
            succeeded: None,
            patch_failure_unit_ids: Vec::new(),
        };
        let project_directory = self.project_directory(id)?;
        let path = project_directory.join(TASK_STATE_FILENAME);
        let saved = state.clone();
        tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
            crate::engine_tasks::preserve_legacy_recognition(&project_directory, &path)?;
            write_json(&path, &saved)?;
            Ok(())
        })
        .await??;
        let order = self.next_task_order.fetch_add(1, Ordering::Relaxed);
        let mut tasks = self.tasks.lock().await;
        let (translation, preview_translation_target, auto_install_after_adaptation) =
            if let Some(previous) = tasks.get_mut(id) {
                let translation = previous.translation.take();
                let preserve_preview_auto =
                    matches!(operation, task_op::ADAPT | task_op::RECOGNIZE)
                        && matches!(
                            previous.state.operation.as_str(),
                            task_op::ADAPT | task_op::RECOGNIZE
                        )
                        && (previous.preview_translation_target.is_some()
                            || previous.auto_install_after_adaptation);
                if preserve_preview_auto {
                    (
                        translation,
                        previous.preview_translation_target.take(),
                        previous.auto_install_after_adaptation,
                    )
                } else {
                    (translation, None, false)
                }
            } else {
                (None, None, false)
            };
        let active = Arc::new(());
        let mut guard = TaskGuard::new(
            self,
            id,
            TaskKind::Project(operation.into()),
            &active,
            cancellation.clone(),
        );
        if matches!(operation, task_op::ADAPT | task_op::RECOGNIZE) {
            guard.previous_build_failure = tasks.get(id).and_then(|previous| {
                let state = &previous.state;
                (state.operation == task_op::BUILD
                    && !state.running
                    && state.succeeded == Some(false))
                .then(|| state.message.clone())
            });
        }
        tasks.insert(
            id.into(),
            TaskEntry {
                active: Some(active),
                preview: None,
                translation,
                preview_translation_target,
                auto_install_after_adaptation,
                translation_progress: None,
                engine_progress: None,
                state: state.clone(),
                writes_review_evidence,
                reusable_terminal: false,
                summary: None,
                cancellation: cancellation.clone(),
                order,
            },
        );
        drop(tasks);
        self.start_metrics(id, operation).await;
        let _ = self.events.send(AppEvent::TaskChanged(state));
        drop(_lifecycle);
        self.log_task_message(id, message).await;
        Ok(guard)
    }

    pub(crate) async fn progress(&self, id: &str, operation: &str, message: &str) {
        if !self.update_task_progress(id, operation, message).await {
            return;
        }
        self.log_task_message(id, message).await;
    }

    pub(crate) async fn update_task_progress(
        &self,
        id: &str,
        operation: &str,
        message: &str,
    ) -> bool {
        let mut tasks = self.tasks.lock().await;
        let Some(entry) = tasks.get_mut(id) else {
            return false;
        };
        if !entry.state.running
            || (entry.state.operation == operation && entry.state.message == message)
        {
            return false;
        }
        let state = TaskState {
            project_id: id.into(),
            operation: operation.into(),
            running: true,
            message: message.into(),
            succeeded: None,
            patch_failure_unit_ids: Vec::new(),
        };
        entry.state = state.clone();
        let _ = self.events.send(AppEvent::TaskChanged(state));
        true
    }

    pub(crate) async fn set_patch_failure_units(&self, id: &str, unit_ids: Vec<String>) {
        if let Some(entry) = self.tasks.lock().await.get_mut(id) {
            entry.state.patch_failure_unit_ids = unit_ids;
        }
    }

    pub(crate) async fn finish(
        &self,
        id: &str,
        operation: &str,
        result: Result<String, String>,
    ) -> Result<(), CoreError> {
        self.finish_with_log_source(id, operation, result, LogSource::Application)
            .await
    }

    pub(crate) async fn finish_with_log_source(
        &self,
        id: &str,
        operation: &str,
        result: Result<String, String>,
        log_source: LogSource,
    ) -> Result<(), CoreError> {
        let project_guard = Arc::new(self.lock_project(id).await?);
        let _lifecycle = self.project_lifecycle.lock().await;
        let (cancelled, patch_failure_unit_ids) = self
            .tasks
            .lock()
            .await
            .get_mut(id)
            .map(|entry| {
                let cancelled = entry.cancellation.is_cancelled();
                let ids = if !cancelled && result.is_err() && operation == task_op::BUILD {
                    std::mem::take(&mut entry.state.patch_failure_unit_ids)
                } else {
                    Vec::new()
                };
                (cancelled, ids)
            })
            .unwrap_or_default();
        let succeeded = result.is_ok();
        let mut state = TaskState {
            project_id: id.into(),
            operation: operation.into(),
            running: false,
            message: if cancelled {
                "任务已暂停，已保存的结果可继续使用。".into()
            } else {
                result.unwrap_or_else(|error| error)
            },
            succeeded: if cancelled { None } else { Some(succeeded) },
            patch_failure_unit_ids,
        };
        let (summary, detail_error) = match self.completed_task_summary(&state) {
            Ok(summary) => (summary, None),
            Err(error) => (task_summary(&state), Some(error)),
        };
        self.finish_metrics(id, operation, state.succeeded).await;
        let path = self.store.directory(id)?.join(TASK_STATE_FILENAME);
        let saved = StoredTaskState {
            state: state.clone(),
            task_summary: Some(summary.clone()),
        };
        let persisted = tokio::task::spawn_blocking(move || write_json(&path, &saved))
            .await
            .map_err(CoreError::from)
            .and_then(|result| result.map_err(CoreError::from));
        if let Err(error) = &persisted {
            state.message = format!("任务终态保存失败：{error}；任务结果：{}", state.message);
            state.succeeded = Some(false);
        }
        if let Some(entry) = self.tasks.lock().await.get_mut(id) {
            entry.clear_preview(&self.events);
            entry.active = None;
            entry.engine_progress = None;
            entry.translation_progress = None;
            entry.state = state.clone();
            entry.reusable_terminal = persisted.is_ok();
            entry.summary = Some(summary.clone());
        }
        let _ = self.events.send(AppEvent::TaskChanged(state.clone()));
        if let Err(error) = persisted {
            drop(_lifecycle);
            self.release_idle_workbench(id).await;
            return Err(error);
        }
        let summary_result = async {
            let mut project = self.store.get(id).await?;
            self.save_task_summary(&mut project, summary).await
        }
        .await;
        drop(_lifecycle);
        let source = if cancelled {
            LogSource::Application
        } else {
            log_source
        };
        self.log_task_message_from(id, &state.message, source).await;
        if matches!(
            operation,
            task_op::RECOGNIZE | task_op::ADAPT | task_op::EXTRACT
        ) {
            self.release_unindexed_workbench(id).await;
        }
        if matches!(
            operation,
            task_op::RECOGNIZE
                | task_op::ADAPT
                | task_op::EXTRACT
                | task_op::TRANSLATE
                | task_op::RETRANSLATE
                | task_op::BUILD
                | task_op::INSTALL
                | task_op::RESTORE
                | task_op::CLEANUP
        ) {
            // A build may be the final stage of a run that also saved translations.
            let refresh = if operation == task_op::RESTORE {
                crate::library::LibraryRefresh::Metadata
            } else {
                crate::library::LibraryRefresh::Workbench
            };
            if let Err(error) = self
                .refresh_library(id, Arc::clone(&project_guard), None, refresh)
                .await
            {
                self.report_task_warning(id, &format!("任务已结束，项目库状态暂未刷新：{error}"));
            }
        }
        self.release_idle_workbench(id).await;
        drop(project_guard);
        if let Some(error) = detail_error {
            self.report_task_warning(
                id,
                &format!("任务结果已保存，适配详情暂未加入摘要：{error}"),
            );
        }
        if let Err(error) = summary_result {
            self.report_task_warning(
                id,
                &format!("任务结果已保存，项目列表摘要暂未更新：{error}"),
            );
        }
        if let Err(error) = self.clean_replaced_adapters().await {
            self.report_task_warning(
                id,
                &format!("任务结果已保存，旧适配器版本暂未清理：{error}"),
            );
        }
        Ok(())
    }

    pub(super) async fn save_task_summary(
        &self,
        project: &mut GameProject,
        summary: serde_json::Value,
    ) -> Result<(), CoreError> {
        if crate::projects::recognition_completed(&summary)
            && project.settings[RECOGNITION_GOAL] != task_op::REPAIR
        {
            if !project.settings.is_object() {
                project.settings = serde_json::json!({});
            }
            project.settings[RECOGNITION_GOAL] = task_op::REPAIR.into();
        } else if project.extra.get("taskSummary") == Some(&summary) {
            return Ok(());
        }
        project.extra.insert("taskSummary".into(), summary);
        self.store.save(project).await?;
        let _ = self.events.send(AppEvent::ProjectsChanged);
        Ok(())
    }

    pub(super) fn completed_task_summary(
        &self,
        state: &TaskState,
    ) -> Result<serde_json::Value, CoreError> {
        let mut summary = task_summary(state);
        if state.operation == task_op::ADAPT && state.succeeded == Some(true) {
            let path = self
                .store
                .directory(&state.project_id)?
                .join(ADAPTATION_RESULT_FILE);
            if path.is_file() {
                let result: serde_json::Value = read_json(&path)?;
                summary["adaptationStatus"] = result["status"].clone();
                if result["stoppedByUser"].as_bool() == Some(true) {
                    summary["stoppedByUser"] = serde_json::json!(true);
                }
                summary["pendingCoverageCount"] =
                    serde_json::json!(result["pendingCoverage"].as_array().map_or(0, Vec::len));
            }
        }
        Ok(summary)
    }

    /// Persists a manually stopped adaptation session state while the caller holds project and lifecycle locks.
    pub(crate) async fn commit_stopped_adaptation_state(
        &self,
        id: &str,
        message: &str,
    ) -> Result<(), CoreError> {
        let state = TaskState {
            project_id: id.into(),
            operation: task_op::ADAPT.into(),
            running: false,
            message: message.into(),
            succeeded: Some(true),
            patch_failure_unit_ids: Vec::new(),
        };
        let mut summary = self
            .completed_task_summary(&state)
            .unwrap_or_else(|_| task_summary(&state));
        summary["adaptationStatus"] = serde_json::json!("Cancelled");
        summary["stoppedByUser"] = serde_json::json!(true);
        let path = self.store.directory(id)?.join(TASK_STATE_FILENAME);
        let saved = StoredTaskState {
            state: state.clone(),
            task_summary: Some(summary.clone()),
        };
        tokio::task::spawn_blocking(move || write_json(&path, &saved)).await??;
        {
            let mut tasks = self.tasks.lock().await;
            if let Some(entry) = tasks.get_mut(id) {
                entry.auto_install_after_adaptation = false;
                entry.preview_translation_target = None;
                entry.engine_progress = None;
                entry.state = state.clone();
                entry.reusable_terminal = true;
                entry.summary = Some(summary.clone());
            } else {
                tasks.insert(
                    id.into(),
                    TaskEntry {
                        preview: None,
                        translation: None,
                        preview_translation_target: None,
                        auto_install_after_adaptation: false,
                        translation_progress: None,
                        engine_progress: None,
                        state: state.clone(),
                        writes_review_evidence: false,
                        active: None,
                        reusable_terminal: true,
                        summary: Some(summary.clone()),
                        cancellation: CancellationToken::new(),
                        order: 0,
                    },
                );
            }
        }
        let _ = self.events.send(AppEvent::TaskChanged(state));
        let mut project = self.store.get(id).await?;
        self.save_task_summary(&mut project, summary).await?;
        Ok(())
    }

    pub(crate) async fn log_task_message(&self, id: &str, message: &str) {
        self.log_task_message_from(id, message, LogSource::Application)
            .await;
    }

    pub(crate) async fn log_task_message_from(&self, id: &str, message: &str, source: LogSource) {
        if let Err(error) = self.log_from(id, message, source).await {
            self.report_task_warning(id, &format!("日志写入失败：{error}"));
        }
    }

    pub(crate) fn report_task_warning(&self, id: &str, message: &str) {
        let _ = self.events.send(AppEvent::Log {
            project_id: id.into(),
            line: message.into(),
        });
    }
}

pub(super) fn task_summary(state: &TaskState) -> serde_json::Value {
    serde_json::json!({
        "stage": match state.succeeded {
            Some(true) => "任务已完成",
            Some(false) => "任务失败",
            None => "任务已暂停",
        },
        "operation": state.operation,
        "succeeded": state.succeeded,
        "running": false,
    })
}
