use std::sync::atomic::Ordering;

use gamel10n_core::{
    AppEvent, TaskState,
    task_op::{self, locks_editor},
};
use gamel10n_engines::EngineProgress;
use gamel10n_translation::execution::{TranslationProgress, TranslationProviderProgress};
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
        let backfill_app = app.clone();
        ctx.runtime.spawn(async move {
            let _ = backfill_app.backfill_project_library_states().await;
        });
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
        AppEvent::OperationEnded(operation) => {
            ctx.update(move |ui| notify_task_end(ui.window(), operation));
        }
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
                    task_op::ADAPT | task_op::RECOGNIZE
                );
            if catalog_changed {
                *ctx.catalog
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()) = None;
            }
            ctx.update(move |ui| {
                if !state.running {
                    notify_task_end(ui.window(), &state.operation);
                }
                update_task(&ui.global::<App>(), state, catalog_changed);
            });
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
        AppEvent::TerminologyChanged { project_id, state } => ctx.update(move |ui| {
            let app = ui.global::<App>();
            let running = state.as_ref().is_some_and(|s| s.running);
            let ready = state
                .as_ref()
                .is_some_and(|s| s.pending_candidate_count() > 0);
            let projects = app.get_projects();
            if let Some((index, mut row)) = projects
                .iter()
                .enumerate()
                .find(|(_, row)| row.id.as_str() == project_id)
                && (row.terminology_running != running || row.terminology_ready != ready)
            {
                row.terminology_running = running;
                row.terminology_ready = ready;
                projects.set_row_data(index, row);
                app.invoke_action("projects".into(), "".into());
            }
            if app.get_project_id().as_str() == project_id {
                crate::terminology_ui::apply_state(&app, state.as_ref());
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
        AppEvent::AdaptationApiSelected { project_id, api } => ctx.update(move |ui| {
            let app = ui.global::<App>();
            if app.get_project_id().as_str() == project_id && app.get_busy() {
                recognition_ui::set_adaptation_api(&app, &api);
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

fn notify_task_end(_window: &slint::Window, operation: &str) {
    if !matches!(
        operation,
        task_op::RECOGNIZE
            | task_op::ADAPT
            | task_op::TRANSLATE
            | task_op::PREVIEW_TRANSLATE
            | task_op::RETRANSLATE
            | task_op::CANDIDATE
            | task_op::TERMINOLOGY
    ) {
        return;
    }
    #[cfg(windows)]
    if let Some(foreground) = winsafe::HWND::GetForegroundWindow() {
        // A native file dialog also belongs to this desktop process.
        let (_, process_id) = foreground.GetWindowThreadProcessId();
        if process_id != 0 && process_id != std::process::id() {
            let _ = winsafe::MessageBeep(winsafe::co::MBP::OK);
        }
    }
    #[cfg(unix)]
    {
        use slint::winit_030::{WinitWindowAccessor, winit::window::UserAttentionType};
        _window.with_winit_window(|native| {
            if !native.has_focus() {
                native.request_user_attention(Some(UserAttentionType::Informational));
            }
        });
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
    let recognition = recognition_ui::recognition_task(&state.operation);
    let was_busy = app.get_busy();
    let was_recognition = app.get_recognition_running();
    let is_translation = is_translation_operation(&state.operation);
    set_patch_failure_units(app, &state.patch_failure_unit_ids);
    if state.running && (!was_busy || (recognition && !was_recognition)) {
        if !was_busy {
            app.set_error("".into());
            app.set_activity("".into());
        }
        app.set_progress(0.0);
        app.set_task_rate("".into());
        app.set_task_provider_progress("".into());
        app.set_task_usage(Default::default());
        if recognition && !was_recognition {
            recognition_ui::clear_failure(app);
            app.set_adaptation_progress("".into());
            app.set_adaptation_notes("".into());
            crate::adaptation_question::Question::apply(None, app);
            app.set_can_resume_adaptation(false);
            app.set_adaptation_stopped(false);
        }
    }
    if !state.running || !is_translation {
        app.set_task_rate("".into());
        app.set_task_provider_progress("".into());
    }
    app.set_busy(state.running);
    app.set_task_operation(state.operation.clone().into());
    app.set_editor_editable(!state.running || !locks_editor(&state.operation));
    app.set_status(recognition_ui::task_state_status(&state, None, false).into());
    app.set_task_message(state.message.clone().into());
    app.set_adaptation_running(state.running && state.operation == task_op::ADAPT);
    app.set_recognition_running(state.running && recognition);
    if app.get_recognition_running() {
        app.set_adaptation_progress(state.message.clone().into());
    }
    if state.running
        && state.operation == task_op::ADAPT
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
    app.set_has_preview_translated(false);
    app.set_auto_install_after_adapt(false);
    if state.succeeded == Some(false) {
        if recognition_ui::recognition_task(&state.operation) {
            recognition_ui::show_task_failure(app, &state);
        } else {
            app.set_error(state.message.into());
        }
    }
    app.invoke_action("refresh-project".into(), "".into());
}

pub(crate) fn set_patch_failure_units(app: &App, ids: &[String]) {
    if ids.is_empty() && app.get_patch_failure_unit_ids().row_count() == 0 {
        return;
    }
    app.set_patch_failure_unit_ids(slint::ModelRc::new(slint::VecModel::from(
        ids.iter().map(|id| id.as_str().into()).collect::<Vec<_>>(),
    )));
    if ids.is_empty() && app.get_only_patch_failure() {
        app.set_only_patch_failure(false);
        if app.get_page() == page::PROJECT && app.get_tab() == project_tab::WORKBENCH {
            app.invoke_action("texts".into(), page_arg::REFRESH.into());
        }
    }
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

pub(crate) fn is_translation_operation(operation: &str) -> bool {
    matches!(
        operation,
        task_op::TRANSLATE | task_op::RETRANSLATE | task_op::CANDIDATE
    )
}

pub(crate) fn translation_rate(units_per_second: Option<f64>) -> String {
    let Some(rate) = units_per_second.filter(|rate| rate.is_finite() && *rate > 0.0) else {
        return String::new();
    };
    let per_minute = rate * 60.0;
    if per_minute < 1.0 {
        "< 1 条/分".into()
    } else {
        let rounded = per_minute.round().min(u64::MAX as f64) as u64;
        format!("{} 条/分", token_ui::exact(rounded))
    }
}

pub(crate) fn provider_progress(providers: &[TranslationProviderProgress]) -> String {
    providers
        .iter()
        .map(|provider| {
            let role = if provider.is_primary { "主力" } else { "备用" };
            let disabled = if provider.disabled { " · 已停用" } else { "" };
            let mut name = provider.display_name.clone();
            if name != provider.model {
                name.push_str(&format!("（{}）", provider.model));
            }
            format!(
                "{role} {name} · 并发 {}/{} · 已完成 {} 条{disabled}",
                provider.in_flight,
                provider.max_concurrency,
                token_ui::exact(provider.completed as u64)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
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
    let rate = translation_rate(progress.units_per_second);
    let providers = slint::SharedString::from(provider_progress(&progress.provider_states));
    if parallel {
        app.set_preview_translation_message(progress.message.as_str().into());
        app.set_preview_translation_progress(fraction);
        app.set_preview_translation_rate(rate.as_str().into());
        app.set_preview_provider_progress(providers.clone());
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
    app.set_task_rate(rate.into());
    app.set_task_provider_progress(providers);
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
    fn parallel_translation_keeps_the_recognition_status_and_blocks_during_build() {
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
                units_per_second: Some(3.0),
                provider_states: vec![TranslationProviderProgress {
                    provider_index: 0,
                    display_name: "本地模型".into(),
                    model: "local".into(),
                    is_primary: true,
                    in_flight: 1,
                    max_concurrency: 2,
                    completed: 1,
                    disabled: false,
                }],
                updates: Default::default(),
                failure_updates: Default::default(),
            },
            true,
        );
        assert_eq!(app.get_preview_translation_progress(), 0.5);
        assert_eq!(app.get_preview_translation_rate(), "180 条/分");
        assert_eq!(
            app.get_preview_provider_progress(),
            "主力 本地模型（local） · 并发 1/2 · 已完成 1 条"
        );
        assert_eq!(app.get_task_provider_progress(), "");
        assert_eq!(app.get_task_rate(), "");
        assert_eq!(app.get_task_message(), "正在验证回填");
        app.set_preview_translation_running(false);
        app.set_task_operation("build".into());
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
        .apply(&app, false);
        assert!(!app.get_has_saved_text());
        assert!(!app.get_has_workbench_text());
        assert!(!app.get_can_extract_terminology());

        // During adaptation without any preview/saved text: disabled.
        app.set_busy(true);
        app.set_task_operation("adapt".into());
        assert!(!app.get_can_extract_terminology());

        // Once preview text is extracted during adaptation/recognize: enabled.
        app.set_translation_preview(true);
        assert!(app.get_can_extract_terminology());
        app.set_task_operation("recognize".into());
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
        .apply(&app, false);
        assert!(app.get_has_saved_text());
        assert!(app.get_can_extract_terminology());
        app.set_busy(false);
        assert!(app.get_can_extract_terminology());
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

        // Disabled while adapting or recognizing; enabled during parallel translation.
        app.set_busy(true);
        for op in ["adapt", "recognize"] {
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

    #[test]
    fn auto_install_button_appears_only_after_translating_preview_text_during_adaptation() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = crate::view::MainWindow::new().unwrap();
        let app = ui.global::<App>();

        // During adaptation: before translating preview text, auto-install button stays hidden.
        app.set_busy(true);
        app.set_task_operation("adapt".into());
        app.set_recognition_running(true);
        app.set_translation_preview(true);
        assert!(app.get_can_start_translation());
        assert!(!app.get_can_auto_install_after_adapt());

        // Once preview translation runs or finishes during adaptation, auto-install button appears.
        app.set_preview_translation_running(true);
        assert!(app.get_can_auto_install_after_adapt());
        app.set_preview_translation_running(false);
        app.set_has_preview_translated(true);
        assert!(app.get_can_auto_install_after_adapt());

        // Once recognition finishes, auto-install button hides.
        app.set_recognition_running(false);
        assert!(!app.get_can_auto_install_after_adapt());
    }

    #[test]
    fn translation_rate_formats_and_clears_when_leaving_translation() {
        assert_eq!(translation_rate(None), "");
        assert_eq!(translation_rate(Some(0.0)), "");
        assert_eq!(translation_rate(Some(-1.0)), "");
        assert_eq!(translation_rate(Some(f64::NAN)), "");
        assert_eq!(translation_rate(Some(f64::INFINITY)), "");
        assert_eq!(translation_rate(Some(0.01)), "< 1 条/分");
        assert_eq!(translation_rate(Some(2.5)), "150 条/分");
        assert_eq!(translation_rate(Some(20.0)), "1,200 条/分");

        i_slint_backend_testing::init_no_event_loop();
        let ui = crate::view::MainWindow::new().unwrap();
        let app = ui.global::<App>();
        app.set_busy(true);
        app.set_task_operation("translate".into());
        update_translation(
            &app,
            TranslationProgress {
                stage: "翻译".into(),
                message: "已完成 50 / 100 条文本，失败 0 条。".into(),
                completed: 50,
                total: 100,
                cache_hits: 0,
                failed: 0,
                usage: Default::default(),
                units_per_second: Some(2.5),
                provider_states: Vec::new(),
                updates: Default::default(),
                failure_updates: Default::default(),
            },
            false,
        );
        assert_eq!(app.get_task_rate(), "150 条/分");

        // Switching to build clears the translation rate.
        update_current_task(
            &app,
            TaskState {
                patch_failure_unit_ids: Vec::new(),
                project_id: "p1".into(),
                operation: task_op::BUILD.into(),
                running: true,
                message: "正在生成补丁".into(),
                succeeded: None,
            },
        );
        assert_eq!(app.get_task_rate(), "");
    }
}
