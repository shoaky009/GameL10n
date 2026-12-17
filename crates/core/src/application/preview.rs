//! Publishes live extraction previews and coordinates translation and automatic installation.

use super::{
    AppEvent, Application, CachedAnalysis, PreviewTranslation, PreviewTranslationStatus,
    PreviewTranslationTarget, TaskGuard, TaskKind, TaskState,
};
use crate::{CancellationToken, CoreError, task_op};
use gamel10n_engines::protocol::ExtractionResult;
use std::sync::Arc;
use tokio::sync::Notify;

impl PreviewTranslationTarget {
    fn from_unit_ids(unit_ids: Option<&[String]>) -> Self {
        match unit_ids {
            Some(ids) => Self::Selected(ids.iter().cloned().collect()),
            None => Self::All,
        }
    }

    fn record(&mut self, unit_ids: Option<&[String]>) {
        match (self, unit_ids) {
            (Self::All, _) => {}
            (target, None) => *target = Self::All,
            (Self::Selected(existing), Some(ids)) => existing.extend(ids.iter().cloned()),
        }
    }
}

impl Application {
    pub(crate) async fn publish_translation_preview(
        &self,
        id: &str,
        extraction: Arc<ExtractionResult>,
    ) {
        if extraction.units.is_empty() {
            return;
        }
        let previous = {
            let tasks = self.tasks.lock().await;
            let Some(task) = tasks.get(id) else {
                return;
            };
            if !task.state.running || task.cancellation.is_cancelled() {
                return;
            }
            task.preview.clone()
        };
        if let Some(old) = previous.as_ref()
            && (std::ptr::eq(old.extraction(), extraction.as_ref())
                || old.extraction().units == extraction.units)
        {
            return;
        }
        let mut tasks = self.tasks.lock().await;
        if let Some(task) = tasks.get_mut(id)
            && task.state.running
            && !task.cancellation.is_cancelled()
        {
            let same_previous = match (&previous, &task.preview) {
                (None, None) => true,
                (Some(prev), Some(current)) => Arc::ptr_eq(prev, current),
                _ => false,
            };
            if !same_previous
                && task.preview.as_ref().is_some_and(|current| {
                    std::ptr::eq(current.extraction(), extraction.as_ref())
                        || current.extraction().units == extraction.units
                })
            {
                return;
            }
            task.preview = Some(Arc::new(CachedAnalysis::Preview(extraction)));
            let _ = self.events.send(AppEvent::PreviewChanged {
                project_id: id.into(),
            });
        }
    }

    pub(crate) async fn begin_preview_translation(
        &self,
        id: &str,
        resuming: bool,
        unit_ids: Option<&[String]>,
    ) -> Result<Option<(TaskGuard<'_>, Option<Arc<CachedAnalysis>>)>, CoreError> {
        let _project = self.lock_project(id).await?;
        if resuming {
            self.ensure_writable().await?;
            if self.store.get(id).await?.is_removed {
                return Err(CoreError::ProjectMissing(id.into()));
            }
        }
        let mut tasks = self.tasks.lock().await;
        let Some(entry) = tasks.get_mut(id) else {
            return Ok(None);
        };
        if entry.translation.is_some() {
            return Err(CoreError::ProjectBusy);
        }
        if entry.state.running {
            if !matches!(
                entry.state.operation.as_str(),
                task_op::ADAPT | task_op::RECOGNIZE
            ) || (!resuming && entry.preview.is_none())
            {
                return Err(CoreError::ProjectBusy);
            }
        } else if !resuming {
            return Ok(None);
        }
        if entry.state.running {
            match &mut entry.preview_translation_target {
                Some(existing) => existing.record(unit_ids),
                slot @ None => *slot = Some(PreviewTranslationTarget::from_unit_ids(unit_ids)),
            }
        }
        let state = TaskState {
            project_id: id.into(),
            operation: task_op::TRANSLATE.into(),
            running: true,
            message: "翻译任务等待执行。".into(),
            succeeded: None,
            patch_failure_unit_ids: Vec::new(),
        };
        let cancellation = CancellationToken::new();
        let active = Arc::new(());
        let done = Arc::new(Notify::new());
        let guard = TaskGuard::new(self, id, TaskKind::Preview, &active, cancellation.clone());
        entry.translation = Some(PreviewTranslation {
            _active: active,
            cancellation: cancellation.clone(),
            done,
            status: PreviewTranslationStatus {
                task: state,
                completed: 0,
                total: 0,
                usage: Default::default(),
                units_per_second: None,
                provider_states: Vec::new(),
            },
        });
        let _ = self.events.send(AppEvent::PreviewChanged {
            project_id: id.into(),
        });
        Ok(Some((guard, entry.preview.clone())))
    }

    pub async fn set_auto_install_after_adaptation(
        &self,
        id: &str,
        enabled: bool,
    ) -> Result<bool, CoreError> {
        let updated = {
            let mut tasks = self.tasks.lock().await;
            let Some(entry) = tasks.get_mut(id) else {
                return Err(CoreError::InvalidData(
                    "当前没有正在进行的智能适配任务。".into(),
                ));
            };
            if !entry.state.running
                || !matches!(
                    entry.state.operation.as_str(),
                    task_op::ADAPT | task_op::RECOGNIZE
                )
            {
                return Err(CoreError::InvalidData(
                    "仅可在识别与适配运行期间设置自动生成并安装补丁。".into(),
                ));
            }
            if enabled && entry.preview_translation_target.is_none() && entry.translation.is_none()
            {
                return Err(CoreError::InvalidData(
                    "请先在「翻译与校对」选择并翻译部分文本，再开启自动生成并安装。".into(),
                ));
            }
            entry.auto_install_after_adaptation = enabled;
            enabled
        };
        let _ = self.events.send(AppEvent::PreviewChanged {
            project_id: id.into(),
        });
        self.log_task_message(
            id,
            if updated {
                "已预约：适配完成后将自动使用已译文本生成并安装补丁。"
            } else {
                "已取消适配完成后自动生成并安装补丁。"
            },
        )
        .await;
        Ok(updated)
    }

    pub(crate) async fn preview_auto_install_state(&self, id: &str) -> (bool, bool) {
        self.tasks
            .lock()
            .await
            .get(id)
            .map_or((false, false), |entry| {
                let active_adapt = entry.state.running
                    && matches!(
                        entry.state.operation.as_str(),
                        task_op::ADAPT | task_op::RECOGNIZE
                    );
                if !active_adapt {
                    return (false, false);
                }
                (
                    entry.preview_translation_target.is_some() || entry.translation.is_some(),
                    entry.auto_install_after_adaptation,
                )
            })
    }

    pub(crate) async fn is_auto_install_armed(&self, id: &str) -> bool {
        self.tasks
            .lock()
            .await
            .get(id)
            .is_some_and(|entry| entry.auto_install_after_adaptation)
    }

    pub(crate) async fn take_auto_install_plan(
        &self,
        id: &str,
    ) -> Option<PreviewTranslationTarget> {
        let mut tasks = self.tasks.lock().await;
        let entry = tasks.get_mut(id)?;
        let armed = entry.auto_install_after_adaptation;
        entry.auto_install_after_adaptation = false;
        let target = entry.preview_translation_target.take();
        armed.then(|| target.unwrap_or(PreviewTranslationTarget::All))
    }

    pub(crate) async fn clear_auto_install_state(&self, id: &str) {
        if let Some(entry) = self.tasks.lock().await.get_mut(id) {
            entry.auto_install_after_adaptation = false;
            entry.preview_translation_target = None;
        }
    }

    pub(crate) async fn await_preview_translation(
        &self,
        id: &str,
        cancellation: &CancellationToken,
        wait_message: &str,
    ) -> Result<(), CoreError> {
        let mut notified_user = false;
        loop {
            if cancellation.is_cancelled() {
                return Err(gamel10n_engines::EngineError::Cancelled.into());
            }
            let wait = {
                let tasks = self.tasks.lock().await;
                let Some(done) = tasks
                    .get(id)
                    .and_then(|entry| entry.translation.as_ref().map(|run| Arc::clone(&run.done)))
                else {
                    return Ok(());
                };
                let operation = tasks
                    .get(id)
                    .map(|entry| entry.state.operation.clone())
                    .unwrap_or_else(|| task_op::ADAPT.into());
                (done, operation)
            };
            let notified = wait.0.notified();
            // Re-check after registering the notification so a concurrent finish cannot be missed.
            let still_running = self
                .tasks
                .lock()
                .await
                .get(id)
                .is_some_and(|entry| entry.translation.is_some());
            if !still_running {
                return Ok(());
            }
            if !notified_user {
                self.progress(id, &wait.1, wait_message).await;
                notified_user = true;
            }
            tokio::select! {
                biased;
                _ = cancellation.cancelled() => {
                    return Err(gamel10n_engines::EngineError::Cancelled.into());
                }
                _ = notified => {}
            }
        }
    }

    pub(crate) async fn preview_translation_progress(
        &self,
        id: &str,
        message: &str,
        progress: Option<&gamel10n_translation::execution::TranslationProgress>,
    ) {
        if let Some(run) = self
            .tasks
            .lock()
            .await
            .get_mut(id)
            .and_then(|entry| entry.translation.as_mut())
        {
            run.status.task.message = message.into();
            if let Some(progress) = progress {
                run.status.completed = progress.completed;
                run.status.total = progress.total;
                run.status.usage = progress.usage.clone();
                run.status.units_per_second = progress.units_per_second;
                run.status
                    .provider_states
                    .clone_from(&progress.provider_states);
            }
        }
        self.log_task_message(id, message).await;
    }

    pub(crate) async fn finish_preview_translation(
        &self,
        id: &str,
        result: Result<String, String>,
    ) -> Result<(), CoreError> {
        let project = self.lock_project(id).await?;
        let message = {
            let mut tasks = self.tasks.lock().await;
            let Some(run) = tasks.get_mut(id).and_then(|entry| entry.translation.take()) else {
                return Ok(());
            };
            let _ = self
                .events
                .send(AppEvent::OperationEnded(task_op::PREVIEW_TRANSLATE));
            let _ = self.events.send(AppEvent::PreviewChanged {
                project_id: id.into(),
            });
            if run.cancellation.is_cancelled() {
                "翻译已暂停。".into()
            } else {
                result.unwrap_or_else(|error| {
                    self.report_task_warning(id, &error);
                    error
                })
            }
        };
        self.release_idle_workbench(id).await;
        self.log_task_message(id, &message).await;
        drop(project);
        if let Err(error) = self.clean_replaced_adapters().await {
            self.report_task_warning(id, &format!("旧适配器版本暂未清理：{error}"));
        }
        Ok(())
    }
}
