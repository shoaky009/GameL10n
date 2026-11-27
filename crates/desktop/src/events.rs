use std::sync::atomic::Ordering;

use gamel10n_core::{
    AppEvent, TaskState,
    task_op::{self, locks_editor},
};
use gamel10n_engines::EngineProgress;
use gamel10n_translation::execution::TranslationProgress;
use slint::{ComponentHandle, Model};
use tokio::sync::broadcast::error::RecvError;

use crate::{
    App, Context,
    recognition_ui::{self, PREVIOUS_ADAPTATION_RESULT_TITLE},
    token_ui,
    ui_contract::{page, page_arg, project_tab},
};

pub(super) async fn connect(ctx: Context) {
    let app = ctx.app().await;
    let mut events = app.subscribe();
    let epoch = ctx.root_generation.load(Ordering::Relaxed);
    ctx.runtime.clone().spawn(async move {
        if let Err(error) = app.clean_replaced_adapters().await {
            ctx.show_error("", format!("历史适配器暂未清理：{error}"));
        }
        drop(app);
        loop {
            let event = match events.recv().await {
                Ok(event) => event,
                Err(RecvError::Lagged(_)) => {
                    ctx.update(|ui| {
                        ui.global::<App>()
                            .invoke_action("refresh-project".into(), "".into())
                    });
                    continue;
                }
                Err(RecvError::Closed) => break,
            };
            if ctx.root_generation.load(Ordering::Relaxed) != epoch {
                break;
            }
            dispatch(&ctx, event);
        }
    });
}

fn dispatch(ctx: &Context, event: AppEvent) {
    match event {
        AppEvent::EngineLibraryChanged => {
            *ctx.catalog
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = None;
            ctx.update(|ui| {
                let app = ui.global::<App>();
                if app.get_page() == page::CATALOG {
                    app.invoke_action("catalog-refresh".into(), "".into());
                }
            });
        }
        AppEvent::ProjectsChanged => ctx.update(|ui| {
            ui.global::<App>()
                .invoke_action("projects".into(), "".into());
        }),
        AppEvent::TaskChanged(state) => {
            let catalog_changed = !state.running
                && matches!(
                    state.operation.as_str(),
                    task_op::ADAPT | task_op::RECOGNIZE | task_op::WORKFLOW
                );
            if catalog_changed {
                *ctx.catalog
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()) = None;
            }
            ctx.update(move |ui| update_task(&ui.global::<App>(), state, catalog_changed));
        }
        AppEvent::ReviewChanged { project_id, state } => ctx.update(move |ui| {
            let app = ui.global::<App>();
            let projects = app.get_projects();
            if let Some((index, mut row)) = projects
                .iter()
                .enumerate()
                .find(|(_, row)| row.id.as_str() == project_id)
                && row.review_running != state.running
            {
                row.review_running = state.running;
                projects.set_row_data(index, row);
                app.invoke_action("projects".into(), "".into());
            }
            if app.get_project_id().as_str() == project_id {
                update_review(&app, &state);
            }
        }),
        AppEvent::PreviewChanged { project_id } => {
            let session = ctx.session.clone();
            ctx.update(move |ui| {
                let app = ui.global::<App>();
                session
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .text_selection
                    .remove(&project_id);
                app.invoke_action("projects".into(), "".into());
                if app.get_project_id().as_str() == project_id {
                    app.invoke_action("refresh-project".into(), "".into());
                }
            });
        }
        AppEvent::TranslationChanged {
            project_id,
            progress,
            parallel,
        } => ctx.update(move |ui| {
            let app = ui.global::<App>();
            if app.get_project_id().as_str() == project_id {
                update_translation(&app, progress, parallel);
            }
        }),
        AppEvent::EngineProgress {
            project_id,
            progress,
        } => ctx.update(move |ui| {
            let app = ui.global::<App>();
            if app.get_project_id().as_str() == project_id && app.get_busy() {
                update_engine_progress(&app, &progress);
            }
        }),
        AppEvent::Log { project_id, line } => ctx.update(move |ui| {
            let app = ui.global::<App>();
            if app.get_project_id().as_str() != project_id {
                return;
            }
            if line.starts_with('[') {
                app.invoke_action("logs".into(), "".into());
            } else {
                app.set_error(line.into());
            }
        }),
    }
}

fn update_task(app: &App, state: TaskState, catalog_changed: bool) {
    let running_changed = update_project_row(app, &state);
    if catalog_changed && app.get_page() == page::CATALOG {
        app.invoke_action("catalog-refresh".into(), "".into());
    }
    if app.get_project_id().as_str() == state.project_id {
        update_current_task(app, state);
    }
    if running_changed {
        app.invoke_action("projects".into(), "".into());
    }
}

fn update_project_row(app: &App, state: &TaskState) -> bool {
    let projects = app.get_projects();
    let Some((index, mut row)) = projects
        .iter()
        .enumerate()
        .find(|(_, row)| row.id.as_str() == state.project_id)
    else {
        return false;
    };
    let running_changed = row.running != state.running;
    row.running = state.running;
    row.failed = !state.running && state.succeeded == Some(false);
    row.status = recognition_ui::task_state_status(state, None, false).into();
    projects.set_row_data(index, row);
    running_changed
}

fn update_current_task(app: &App, state: TaskState) {
    let workflow_recognition = recognition_ui::workflow_recognition_state(&state);
    let recognition = recognition_ui::recognition_task(&state.operation) || workflow_recognition;
    let was_busy = app.get_busy();
    let was_recognition = app.get_recognition_running();
    let was_operation = app.get_task_operation();
    let was_api_operation = app.get_task_api_operation();
    let next_api_operation = recognition_ui::task_api_operation(Some(&state));
    let workflow_phase_changed = state.operation == task_op::WORKFLOW
        && was_operation == task_op::WORKFLOW
        && was_api_operation.as_str() != next_api_operation;
    if state.running && (!was_busy || (recognition && !was_recognition) || workflow_phase_changed) {
        if !was_busy {
            app.set_error("".into());
            app.set_activity("".into());
        }
        app.set_progress(0.0);
        app.set_task_usage(Default::default());
        if recognition && !was_recognition {
            recognition_ui::clear_failure(app);
            app.set_adaptation_progress("".into());
            app.set_adaptation_notes("".into());
        }
    }
    app.set_busy(state.running);
    app.set_task_operation(state.operation.clone().into());
    app.set_task_api_operation(next_api_operation.into());
    app.set_editor_editable(!state.running || !locks_editor(&state.operation));
    app.set_status(recognition_ui::task_state_status(&state, None, false).into());
    app.set_task_message(state.message.clone().into());
    app.set_adaptation_running(
        state.running
            && (state.operation == task_op::ADAPT
                || (workflow_recognition && app.get_adaptation_running())),
    );
    app.set_recognition_running(state.running && recognition);
    if app.get_recognition_running() {
        app.set_adaptation_progress(state.message.clone().into());
    }
    if state.running
        && (state.operation == task_op::ADAPT || workflow_recognition)
        && !app.get_adaptation_summary().is_empty()
    {
        app.set_adaptation_result_title(PREVIOUS_ADAPTATION_RESULT_TITLE.into());
    }
    if state.running {
        if was_recognition && !recognition {
            app.invoke_action("refresh-project".into(), "".into());
        }
        return;
    }
    app.set_activity("".into());
    app.set_adaptation_progress("".into());
    if state.succeeded == Some(false) {
        if recognition_ui::recognition_task(&state.operation) {
            recognition_ui::show_task_failure(app, &state);
        } else {
            app.set_error(state.message.into());
        }
    }
    app.invoke_action("refresh-project".into(), "".into());
}

pub(super) fn update_review(app: &App, state: &gamel10n_core::ReviewState) {
    app.set_review_running(state.running);
    if state.succeeded == Some(true) {
        app.set_review_summary(state.message.as_str().into());
        app.set_review_message("".into());
    } else {
        app.set_review_message(state.message.as_str().into());
    }
    if let Some(progress) = &state.progress {
        let usage = token_ui::analysis_usage(
            progress.usage.input_tokens,
            progress.usage.output_tokens,
            progress.usage.cached_tokens.unwrap_or(0),
            progress.api_requests,
            progress.api_requests_estimated,
        );
        if state.succeeded == Some(true) {
            app.set_review_summary_usage(usage.clone());
        }
        app.set_review_usage(usage);
    } else {
        app.set_review_usage(Default::default());
    }
}

fn update_translation(app: &App, progress: TranslationProgress, parallel: bool) {
    if app.get_tab() == project_tab::WORKBENCH
        && (!progress.updates.is_empty() || !progress.failure_updates.is_empty())
    {
        app.invoke_action("texts".into(), page_arg::REFRESH.into());
    }
    let fraction = if progress.total == 0 {
        0.0
    } else {
        progress.completed as f32 / progress.total as f32
    };
    if parallel {
        app.set_preview_translation_message(progress.message.as_str().into());
        app.set_preview_translation_progress(fraction);
        app.set_preview_translation_usage(token_ui::usage(
            progress.usage.input_tokens,
            progress.usage.output_tokens,
            progress.usage.cached_tokens.unwrap_or(0),
        ));
        if app.get_task_operation() != task_op::TRANSLATE {
            return;
        }
    }
    app.set_progress(fraction);
    app.set_counts(
        format!(
            "完成 {} / {} · 复用 {} · 失败 {}",
            progress.completed, progress.total, progress.cache_hits, progress.failed
        )
        .into(),
    );
    app.set_task_message(progress.message.into());
    app.set_task_usage(token_ui::usage(
        progress.usage.input_tokens,
        progress.usage.output_tokens,
        progress.usage.cached_tokens.unwrap_or(0),
    ));
}

fn update_engine_progress(app: &App, progress: &EngineProgress) {
    let detail = recognition_ui::progress_detail(progress);
    let usage = token_ui::analysis_usage(
        progress.usage.input_tokens,
        progress.usage.output_tokens,
        progress.usage.cached_tokens.unwrap_or(0),
        progress.api_requests,
        progress.api_requests_estimated,
    );
    if app.get_recognition_running() {
        app.set_adaptation_running(true);
        if !progress.progress_note.is_null() || !progress.last_breakthrough.is_null() {
            app.set_adaptation_notes(
                recognition_ui::progress_notes(&progress.progress_note, &progress.last_breakthrough)
                    .into(),
            );
        }
        app.set_adaptation_usage(usage.clone());
        app.set_adaptation_progress(detail.clone().into());
    }
    app.set_task_usage(usage);
    app.set_task_message(detail.into());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_translation_keeps_the_recognition_status_and_respects_workflow_control() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = crate::view::MainWindow::new().unwrap();
        let app = ui.global::<App>();
        app.set_busy(true);
        app.set_task_operation("adapt".into());
        app.set_task_message("正在验证回填".into());
        assert!(!app.get_can_start_translation());
        app.set_translation_preview(true);
        assert!(app.get_can_start_translation());
        app.set_preview_translation_running(true);
        assert!(!app.get_can_start_translation());
        update_translation(
            &app,
            TranslationProgress {
                stage: "翻译".into(),
                message: "已翻译 1 / 2".into(),
                completed: 1,
                total: 2,
                cache_hits: 0,
                failed: 0,
                usage: Default::default(),
                updates: Default::default(),
                failure_updates: Default::default(),
            },
            true,
        );
        assert_eq!(app.get_preview_translation_progress(), 0.5);
        assert_eq!(app.get_task_message(), "正在验证回填");
        app.set_preview_translation_running(false);
        app.set_task_operation("workflow".into());
        assert!(app.get_has_workbench_text());
        assert!(!app.get_can_start_translation());
    }

    #[test]
    fn terminology_extraction_is_enabled_during_recognition_only_when_text_exists() {
        use serde_json::json;
        use std::collections::BTreeMap;

        i_slint_backend_testing::init_no_event_loop();
        let ui = crate::view::MainWindow::new().unwrap();
        let app = ui.global::<App>();
        app.set_has_json_batch_api(true);

        // Idle with no extracted text: disabled.
        assert!(!app.get_has_workbench_text());
        assert!(!app.get_can_extract_terminology());

        // Analysis record with 0 units still counts as no extracted text.
        let mut empty_analysis = BTreeMap::new();
        empty_analysis.insert("analysis".into(), json!({"unitCount": 0, "resourceCount": 0}));
        recognition_ui::RecognitionView::new(
            &empty_analysis,
            None,
            &serde_json::Value::Null,
            &serde_json::Value::Null,
        )
        .apply(&app);
        assert!(!app.get_has_saved_text());
        assert!(!app.get_has_workbench_text());
        assert!(!app.get_can_extract_terminology());

        // During adaptation without any preview/saved text: disabled.
        app.set_busy(true);
        app.set_task_operation("adapt".into());
        assert!(!app.get_can_extract_terminology());

        // Once preview text is extracted during adaptation/recognize/workflow: enabled.
        app.set_translation_preview(true);
        assert!(app.get_can_extract_terminology());
        app.set_task_operation("recognize".into());
        assert!(app.get_can_extract_terminology());
        app.set_task_operation("workflow".into());
        assert!(app.get_can_extract_terminology());

        // Disabled during translation or while terminology extraction is already running, or without JsonBatch API.
        app.set_task_operation("translate".into());
        assert!(!app.get_can_extract_terminology());
        app.set_task_operation("adapt".into());
        app.set_terminology_extracting(true);
        assert!(!app.get_can_extract_terminology());
        app.set_terminology_extracting(false);
        app.set_has_json_batch_api(false);
        assert!(!app.get_can_extract_terminology());

        // Saved text with unitCount > 0 enables extraction when idle or adapting.
        app.set_translation_preview(false);
        app.set_has_json_batch_api(true);
        let mut saved_analysis = BTreeMap::new();
        saved_analysis.insert("analysis".into(), json!({"unitCount": 12, "resourceCount": 2}));
        recognition_ui::RecognitionView::new(
            &saved_analysis,
            None,
            &serde_json::Value::Null,
            &serde_json::Value::Null,
        )
        .apply(&app);
        assert!(app.get_has_saved_text());
        assert!(app.get_can_extract_terminology());
        app.set_busy(false);
        assert!(app.get_can_extract_terminology());
    }

    #[test]
    fn workflow_recognition_shows_live_api_and_token_usage_like_smart_adaptation() {
        use gamel10n_core::workflow::{WorkflowAction, WorkflowProgress, WorkflowStatus};
        use gamel10n_translation::TokenUsage;
        use serde_json::json;

        i_slint_backend_testing::init_no_event_loop();
        let ui = crate::view::MainWindow::new().unwrap();
        let app = ui.global::<App>();
        app.on_task_api_for(|operation, summary| {
            recognition_ui::task_api(&operation, &summary).into()
        });
        app.set_task_api_summary("分析 API：主分析接口\n翻译 API 链：主翻译接口".into());

        // Workflow starts and enters Recognize step.
        update_current_task(
            &app,
            TaskState {
                project_id: "one".into(),
                operation: task_op::WORKFLOW.into(),
                running: true,
                succeeded: None,
                message: "全自动汉化 · 识别与适配（recognize）".into(),
                workflow: Some(WorkflowProgress {
                    step_id: "recognize".into(),
                    action: WorkflowAction::Recognize,
                    status: WorkflowStatus::Running,
                    target_unit_id: None,
                    pause_kind: None,
                }),
            },
        );
        assert!(app.get_recognition_running());
        assert_eq!(app.get_task_api(), "主分析接口");
        assert!(app.get_task_usage().text.is_empty());

        // Intelligent adaptation emits EngineProgress during workflow Recognize.
        update_engine_progress(
            &app,
            &EngineProgress {
                stage: "执行适配工具".into(),
                message: "正在试探封包结构".into(),
                tool_name: Some("inspect_file".into()),
                usage: TokenUsage {
                    input_tokens: 12_400,
                    output_tokens: 2_100,
                    cached_tokens: Some(8_200),
                    ..TokenUsage::default()
                },
                api_requests: Some(3),
                api_requests_estimated: false,
                progress_note: json!({"kind": "exploring", "message": "分析文件头"}),
                ..EngineProgress::default()
            },
        );
        assert!(app.get_adaptation_running());
        assert!(app.get_task_usage().text.contains("第 3 轮"));
        assert!(app.get_task_usage().text.contains("12.40K"));
        assert_eq!(app.get_adaptation_usage().text, app.get_task_usage().text);
        assert!(app.get_adaptation_progress().contains("inspect_file"));
        assert!(app.get_adaptation_notes().contains("分析文件头"));

        // Subsequent TaskChanged during the same Recognize step preserves adaptation_running and task_usage.
        update_current_task(
            &app,
            TaskState {
                project_id: "one".into(),
                operation: task_op::WORKFLOW.into(),
                running: true,
                succeeded: None,
                message: "正在验证回填".into(),
                workflow: Some(WorkflowProgress {
                    step_id: "recognize".into(),
                    action: WorkflowAction::Recognize,
                    status: WorkflowStatus::Running,
                    target_unit_id: None,
                    pause_kind: None,
                }),
            },
        );
        assert!(app.get_recognition_running());
        assert!(app.get_adaptation_running());
        assert!(app.get_task_usage().text.contains("第 3 轮"));

        // Moving to workflow Translate switches API display to translation chain and resets live task usage.
        update_current_task(
            &app,
            TaskState {
                project_id: "one".into(),
                operation: task_op::WORKFLOW.into(),
                running: true,
                succeeded: None,
                message: "全自动汉化 · 翻译文本（trialTranslate）".into(),
                workflow: Some(WorkflowProgress {
                    step_id: "trialTranslate".into(),
                    action: WorkflowAction::Translate,
                    status: WorkflowStatus::Running,
                    target_unit_id: None,
                    pause_kind: None,
                }),
            },
        );
        assert!(!app.get_recognition_running());
        assert!(!app.get_adaptation_running());
        assert_eq!(app.get_task_api(), "主翻译接口");
        assert!(app.get_task_usage().text.is_empty());
        assert!(app.get_adaptation_usage().text.contains("第 3 轮"));
    }

    #[test]
    fn review_button_is_disabled_until_adaptation_completes() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = crate::view::MainWindow::new().unwrap();
        let app = ui.global::<App>();

        // Fresh project: disabled.
        assert!(!app.get_can_review_engine());

        // Ready from regular adapter without adaptation session: disabled.
        app.set_recognition_ready(true);
        assert!(!app.get_can_review_engine());

        // Completed smart adaptation: enabled.
        app.set_has_review_evidence(true);
        assert!(app.get_can_review_engine());

        // Paused / unfinished resumable adaptation: disabled.
        app.set_can_resume_adaptation(true);
        assert!(!app.get_can_review_engine());
        app.set_can_resume_adaptation(false);
        assert!(app.get_can_review_engine());

        // Disabled while adapting, recognizing, or running workflow; enabled during parallel translation.
        app.set_busy(true);
        for op in ["adapt", "recognize", "workflow"] {
            app.set_task_operation(op.into());
            assert!(!app.get_can_review_engine(), "should disable for {op}");
        }
        app.set_task_operation("translate".into());
        assert!(app.get_can_review_engine());

        // Disabled while review itself is running.
        app.set_review_running(true);
        assert!(!app.get_can_review_engine());
        app.set_review_running(false);
        app.set_busy(false);
        assert!(app.get_can_review_engine());

        // Disabled if coverage is pending / recognition not ready.
        app.set_recognition_ready(false);
        assert!(!app.get_can_review_engine());
    }
}
