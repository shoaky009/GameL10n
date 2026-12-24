use std::sync::atomic::Ordering;

use gamel10n_core::{
    AppEvent, TaskState,
    task_op::{self, locks_editor},
};
use gamel10n_engines::EngineProgress;
use gamel10n_translation::execution::{TranslationProgress, TranslationProviderProgress};
use tokio::sync::broadcast::error::RecvError;

use crate::{
    app::Context,
    recognition_ui::{self, PREVIOUS_ADAPTATION_RESULT_TITLE},
    state::AppState,
    token_ui,
    ui_contract::{page, page_arg, project_tab},
};

pub(crate) async fn connect(ctx: Context) {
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
                    ctx.update(|app| app.invoke_action("refresh-project", ""));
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
            ctx.update(move |app| notify_task_end(app, operation));
        }
        AppEvent::EngineLibraryChanged => {
            *ctx.catalog
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = None;
            ctx.update(|app| {
                if app.page == page::CATALOG {
                    app.invoke_action("catalog-refresh", "");
                }
            });
        }
        AppEvent::ProjectsChanged => ctx.update(|app| {
            app.invoke_action("projects", "");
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
            ctx.update(move |app| {
                if !state.running {
                    notify_task_end(app, &state.operation);
                }
                update_task(app, state, catalog_changed);
            });
        }
        AppEvent::ReviewChanged { project_id, state } => ctx.update(move |app| {
            if let Some(row) = app.projects.iter_mut().find(|row| row.id == project_id)
                && row.review_running != state.running
            {
                row.review_running = state.running;
                app.invoke_action("projects", "");
            }
            if app.project_id == project_id {
                update_review(app, &state);
            }
        }),
        AppEvent::TerminologyChanged { project_id, state } => ctx.update(move |app| {
            let running = state.as_ref().is_some_and(|s| s.running);
            let ready = state
                .as_ref()
                .is_some_and(|s| s.pending_candidate_count() > 0);
            if let Some(row) = app.projects.iter_mut().find(|row| row.id == project_id)
                && (row.terminology_running != running || row.terminology_ready != ready)
            {
                row.terminology_running = running;
                row.terminology_ready = ready;
                app.invoke_action("projects", "");
            }
            if app.project_id == project_id {
                crate::terminology_ui::apply_state(app, state.as_ref());
            }
        }),
        AppEvent::PreviewChanged { project_id } => {
            let session = ctx.session.clone();
            ctx.update(move |app| {
                session
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .text_selection
                    .remove(&project_id);
                app.invoke_action("projects", "");
                if app.project_id == project_id {
                    app.invoke_action("refresh-project", "");
                }
            });
        }
        AppEvent::TranslationChanged {
            project_id,
            progress,
            parallel,
        } => ctx.update(move |app| {
            if app.project_id == project_id {
                update_translation(app, progress, parallel);
            }
        }),
        AppEvent::EngineProgress {
            project_id,
            progress,
        } => ctx.update(move |app| {
            if app.project_id == project_id && app.busy {
                update_engine_progress(app, &progress);
            }
        }),
        AppEvent::AdaptationApiSelected { project_id, api } => ctx.update(move |app| {
            if app.project_id == project_id && app.busy {
                recognition_ui::set_adaptation_api(app, &api);
            }
        }),
        AppEvent::Log { project_id, line } => ctx.update(move |app| {
            if app.project_id != project_id {
                return;
            }
            if line.starts_with('[') {
                app.invoke_action("logs", "");
            } else {
                app.error = line;
            }
        }),
    }
}

fn notify_task_end(app: &mut AppState, operation: &str) {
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
    {
        let _ = app;
        if let Some(foreground) = winsafe::HWND::GetForegroundWindow() {
            // A native file dialog also belongs to this desktop process.
            let (_, process_id) = foreground.GetWindowThreadProcessId();
            if process_id != 0 && process_id != std::process::id() {
                let _ = winsafe::MessageBeep(winsafe::co::MBP::OK);
            }
        }
    }
    #[cfg(unix)]
    {
        app.pending_attention = true;
    }
}

fn update_task(app: &mut AppState, state: TaskState, catalog_changed: bool) {
    let running_changed = update_project_row(app, &state);
    if catalog_changed && app.page == page::CATALOG {
        app.invoke_action("catalog-refresh", "");
    }
    if app.project_id == state.project_id {
        update_current_task(app, state);
    }
    if running_changed {
        app.invoke_action("projects", "");
    }
}

fn update_project_row(app: &mut AppState, state: &TaskState) -> bool {
    let Some(row) = app
        .projects
        .iter_mut()
        .find(|row| row.id == state.project_id)
    else {
        return false;
    };
    let running_changed = row.running != state.running;
    row.running = state.running;
    row.failed = !state.running && state.succeeded == Some(false);
    row.status = recognition_ui::task_state_status(state, None, false);
    running_changed
}

fn update_current_task(app: &mut AppState, state: TaskState) {
    let recognition = recognition_ui::recognition_task(&state.operation);
    let was_busy = app.busy;
    let was_recognition = app.recognition_running;
    let is_translation = is_translation_operation(&state.operation);
    set_patch_failure_units(app, &state.patch_failure_unit_ids);
    if state.running && (!was_busy || (recognition && !was_recognition)) {
        if !was_busy {
            app.error.clear();
            app.activity.clear();
        }
        app.progress = 0.0;
        app.task_rate.clear();
        app.task_provider_progress.clear();
        app.task_usage = Default::default();
        if recognition && !was_recognition {
            recognition_ui::clear_failure(app);
            app.adaptation_progress.clear();
            app.adaptation_notes.clear();
            crate::adaptation_question::Question::apply(None, app);
            app.can_resume_adaptation = false;
            app.adaptation_stopped = false;
        }
    }
    if !state.running || !is_translation {
        app.task_rate.clear();
        app.task_provider_progress.clear();
    }
    app.busy = state.running;
    app.task_operation.clone_from(&state.operation);
    app.editor_editable = !state.running || !locks_editor(&state.operation);
    app.status = recognition_ui::task_state_status(&state, None, false);
    app.task_message.clone_from(&state.message);
    app.adaptation_running = state.running && state.operation == task_op::ADAPT;
    app.recognition_running = state.running && recognition;
    if app.recognition_running {
        app.adaptation_progress.clone_from(&state.message);
    }
    if state.running && state.operation == task_op::ADAPT && !app.adaptation_summary.is_empty() {
        app.adaptation_result_title = PREVIOUS_ADAPTATION_RESULT_TITLE.into();
    }
    if state.running {
        if was_recognition && !recognition {
            app.invoke_action("refresh-project", "");
        }
        return;
    }
    app.activity.clear();
    app.adaptation_progress.clear();
    app.has_preview_translated = false;
    app.auto_install_after_adapt = false;
    if state.succeeded == Some(false) {
        if recognition_ui::recognition_task(&state.operation) {
            recognition_ui::show_task_failure(app, &state);
        } else {
            app.error = state.message;
        }
    }
    app.invoke_action("refresh-project", "");
}

pub(crate) fn set_patch_failure_units(app: &mut AppState, ids: &[String]) {
    if ids.is_empty() && app.patch_failure_unit_ids.is_empty() {
        return;
    }
    app.patch_failure_unit_ids = ids.to_vec();
    if ids.is_empty() && app.only_patch_failure {
        app.only_patch_failure = false;
        if app.page == page::PROJECT && app.tab == project_tab::WORKBENCH {
            app.invoke_action("texts", page_arg::REFRESH);
        }
    }
}

pub(crate) fn update_review(app: &mut AppState, state: &gamel10n_core::ReviewState) {
    app.review_running = state.running;
    if state.succeeded == Some(true) {
        app.review_summary.clone_from(&state.message);
        app.review_message.clear();
    } else {
        app.review_message.clone_from(&state.message);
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
            app.review_summary_usage = usage.clone();
        }
        app.review_usage = usage;
    } else {
        app.review_usage = Default::default();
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
            let role = if provider.is_primary {
                "主力"
            } else {
                "备用"
            };
            let disabled = if provider.disabled {
                " · 已停用"
            } else {
                ""
            };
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

fn update_translation(app: &mut AppState, progress: TranslationProgress, parallel: bool) {
    if app.tab == project_tab::WORKBENCH
        && (!progress.updates.is_empty() || !progress.failure_updates.is_empty())
    {
        app.invoke_action("texts", page_arg::REFRESH);
    }
    let fraction = if progress.total == 0 {
        0.0
    } else {
        progress.completed as f32 / progress.total as f32
    };
    let rate = translation_rate(progress.units_per_second);
    let providers = provider_progress(&progress.provider_states);
    if parallel {
        app.preview_translation_message
            .clone_from(&progress.message);
        app.preview_translation_progress = fraction;
        app.preview_translation_rate.clone_from(&rate);
        app.preview_provider_progress.clone_from(&providers);
        app.preview_translation_usage = token_ui::usage(
            progress.usage.input_tokens,
            progress.usage.output_tokens,
            progress.usage.cached_tokens.unwrap_or(0),
        );
        if app.task_operation != task_op::TRANSLATE {
            return;
        }
    }
    app.progress = fraction;
    app.task_rate = rate;
    app.task_provider_progress = providers;
    app.task_message = progress.message;
    app.task_usage = token_ui::usage(
        progress.usage.input_tokens,
        progress.usage.output_tokens,
        progress.usage.cached_tokens.unwrap_or(0),
    );
}

fn update_engine_progress(app: &mut AppState, progress: &EngineProgress) {
    let detail = recognition_ui::progress_detail(progress);
    let usage = token_ui::analysis_usage(
        progress.usage.input_tokens,
        progress.usage.output_tokens,
        progress.usage.cached_tokens.unwrap_or(0),
        progress.api_requests,
        progress.api_requests_estimated,
    );
    if app.recognition_running {
        app.adaptation_running = true;
        if !progress.progress_note.is_null() || !progress.last_breakthrough.is_null() {
            app.adaptation_notes = recognition_ui::progress_notes(
                &progress.progress_note,
                &progress.last_breakthrough,
            );
        }
        app.adaptation_usage = usage.clone();
        app.adaptation_progress.clone_from(&detail);
    }
    app.task_usage = usage;
    app.task_message = detail;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_translation_keeps_the_recognition_status_and_blocks_during_build() {
        let mut app = AppState {
            busy: true,
            task_operation: "adapt".into(),
            task_message: "正在验证回填".into(),
            ..AppState::default()
        };
        assert!(!app.can_start_translation());
        app.translation_preview = true;
        assert!(app.can_start_translation());
        app.preview_translation_running = true;
        assert!(!app.can_start_translation());
        update_translation(
            &mut app,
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
        assert_eq!(app.preview_translation_progress, 0.5);
        assert_eq!(app.preview_translation_rate, "180 条/分");
        assert_eq!(
            app.preview_provider_progress,
            "主力 本地模型（local） · 并发 1/2 · 已完成 1 条"
        );
        assert_eq!(app.task_provider_progress, "");
        assert_eq!(app.task_rate, "");
        assert_eq!(app.task_message, "正在验证回填");
        app.preview_translation_running = false;
        app.task_operation = "build".into();
        assert!(app.has_workbench_text());
        assert!(!app.can_start_translation());
    }

    #[test]
    fn terminology_extraction_is_enabled_during_recognition_only_when_text_exists() {
        use serde_json::json;
        use std::collections::BTreeMap;

        let mut app = AppState {
            has_json_batch_api: true,
            ..AppState::default()
        };

        assert!(!app.has_workbench_text());
        assert!(!app.can_extract_terminology());

        let mut empty_analysis = BTreeMap::new();
        empty_analysis.insert(
            "analysis".into(),
            json!({"unitCount": 0, "resourceCount": 0}),
        );
        recognition_ui::RecognitionView::new(
            &empty_analysis,
            None,
            &serde_json::Value::Null,
            &serde_json::Value::Null,
        )
        .apply(&mut app, false);
        assert!(!app.has_saved_text);
        assert!(!app.has_workbench_text());
        assert!(!app.can_extract_terminology());

        app.busy = true;
        app.task_operation = "adapt".into();
        assert!(!app.can_extract_terminology());

        app.translation_preview = true;
        assert!(app.can_extract_terminology());
        app.task_operation = "recognize".into();
        assert!(app.can_extract_terminology());

        app.task_operation = "translate".into();
        assert!(!app.can_extract_terminology());
        app.task_operation = "adapt".into();
        app.terminology_extracting = true;
        assert!(!app.can_extract_terminology());
        app.terminology_extracting = false;
        app.has_json_batch_api = false;
        assert!(!app.can_extract_terminology());

        app.translation_preview = false;
        app.has_json_batch_api = true;
        let mut saved_analysis = BTreeMap::new();
        saved_analysis.insert(
            "analysis".into(),
            json!({"unitCount": 12, "resourceCount": 2}),
        );
        recognition_ui::RecognitionView::new(
            &saved_analysis,
            None,
            &serde_json::Value::Null,
            &serde_json::Value::Null,
        )
        .apply(&mut app, false);
        assert!(app.has_saved_text);
        assert!(app.can_extract_terminology());
        app.busy = false;
        assert!(app.can_extract_terminology());
    }

    #[test]
    fn review_button_is_disabled_until_adaptation_completes() {
        let mut app = AppState::default();
        assert!(!app.can_review_engine());
        app.recognition_ready = true;
        assert!(!app.can_review_engine());
        app.has_review_evidence = true;
        assert!(app.can_review_engine());
        app.can_resume_adaptation = true;
        assert!(!app.can_review_engine());
        app.can_resume_adaptation = false;
        assert!(app.can_review_engine());

        app.busy = true;
        for op in ["adapt", "recognize"] {
            app.task_operation = op.into();
            assert!(!app.can_review_engine(), "should disable for {op}");
        }
        app.task_operation = "translate".into();
        assert!(app.can_review_engine());

        app.review_running = true;
        assert!(!app.can_review_engine());
        app.review_running = false;
        app.busy = false;
        assert!(app.can_review_engine());

        app.recognition_ready = false;
        assert!(!app.can_review_engine());
    }

    #[test]
    fn auto_install_button_appears_only_after_translating_preview_text_during_adaptation() {
        let mut app = AppState {
            busy: true,
            task_operation: "adapt".into(),
            recognition_running: true,
            translation_preview: true,
            ..AppState::default()
        };
        assert!(app.can_start_translation());
        assert!(!app.can_auto_install_after_adapt());

        app.preview_translation_running = true;
        assert!(app.can_auto_install_after_adapt());
        app.preview_translation_running = false;
        app.has_preview_translated = true;
        assert!(app.can_auto_install_after_adapt());

        app.recognition_running = false;
        assert!(!app.can_auto_install_after_adapt());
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

        let mut app = AppState {
            busy: true,
            task_operation: "translate".into(),
            ..AppState::default()
        };
        update_translation(
            &mut app,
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
        assert_eq!(app.task_rate, "150 条/分");

        update_current_task(
            &mut app,
            TaskState {
                patch_failure_unit_ids: Vec::new(),
                project_id: "p1".into(),
                operation: task_op::BUILD.into(),
                running: true,
                message: "正在生成补丁".into(),
                succeeded: None,
            },
        );
        assert_eq!(app.task_rate, "");
    }
}
