//! Applies project snapshots and patch status to the selected project view.

use crate::{
    Context, UiInput, settings_ui,
    ui_contract::{modal, page, page_arg, patch_install, project_tab},
    view::App,
    workbench_ui::WorkbenchView,
};
use gamel10n_core::{
    Application, CoreError, PatchInstallState, PatchTranslationDiff, ProjectLibraryState,
    ProjectSnapshot,
    engine_tasks::PatchResult,
    patching::{TEST_STATUS_FAILED, TEST_STATUS_PASSED},
    task_op::{self, locks_editor},
};
use serde_json::Value;
use slint::{ComponentHandle, ModelRc, SharedString};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

pub(super) const LOADING_PROJECT_ACTIVITY: &str = "正在读取保存的项目状态…";
const PATCH_INLINE_WAIT: Duration = Duration::from_millis(60);

struct ProjectViewData {
    snapshot: ProjectSnapshot,
    project_files_path: String,
    api_summary: String,
    recognition: crate::recognition_ui::RecognitionView,
    recognition_failed: bool,
}

pub(crate) struct PatchSnapshot {
    project_completed: bool,
    install_state: i32,
    install_summary: String,
    latest_not_installed: bool,
    adapter_rebuild_needed: bool,
    installed_adapter_outdated: bool,
    diff_against_installed: bool,
    pending_changes: usize,
    diff_invalid: usize,
    diff_summary: String,
    latest: Option<PatchResult>,
    runtime: Option<gamel10n_core::patching::RuntimeTestRecord>,
}

fn apply_project_snapshot(
    a: &App<'_>,
    host: &Application,
    selected_id: &str,
    data: ProjectViewData,
    opening: bool,
) {
    let snapshot = data.snapshot;
    let project = snapshot.project;
    let state = snapshot.task;
    let progress = snapshot.progress;
    let adaptation = snapshot.adaptation;
    let review = snapshot.review;
    let preview = snapshot.translation_preview;
    let preview_run = snapshot.preview_translation;
    let preview_resumable = snapshot.preview_translation_resumable;
    let has_preview_translated = snapshot.has_preview_translated;
    let auto_install_after_adapt = snapshot.auto_install_after_adapt;
    let live_translation = snapshot.translation_progress;

    let library = ProjectLibraryState::from_extra(&project.extra);
    let project_completed = library.is_completed(&project.extra);
    a.set_project_name(project.name.into());
    a.set_project_files_path(data.project_files_path.into());
    a.set_project_pinned(library.pinned);
    a.set_project_archived(library.archived);
    a.set_project_completed(project_completed);
    a.set_source_materials_cleared(
        project
            .extra
            .get("materialsCleanup")
            .is_some_and(|value| value["sourceResourcesCleared"] == true),
    );
    a.set_project_path(project.game_directory.display().to_string().into());
    a.set_translation_preview(preview);
    a.set_preview_translation_running(preview_run.is_some());
    a.set_preview_translation_resumable(preview_resumable);
    a.set_has_preview_translated(has_preview_translated);
    a.set_auto_install_after_adapt(auto_install_after_adapt);
    a.set_preview_translation_rate("".into());
    a.set_preview_provider_progress("".into());
    a.set_task_rate("".into());
    a.set_task_provider_progress("".into());
    if opening {
        a.set_progress(0.0);
        a.set_task_usage(Default::default());
        a.set_preview_translation_message("".into());
        a.set_preview_translation_progress(0.0);
        a.set_preview_translation_usage(Default::default());
    }
    if let Some(run) = &preview_run {
        let fraction = if run.total == 0 {
            0.0
        } else {
            run.completed as f32 / run.total as f32
        };
        let usage = crate::token_ui::usage(
            run.usage.input_tokens,
            run.usage.output_tokens,
            run.usage.cached_tokens.unwrap_or(0),
        );
        let rate = crate::events::translation_rate(run.units_per_second);
        let providers =
            SharedString::from(crate::events::provider_progress(&run.provider_states));
        a.set_preview_translation_message(run.task.message.as_str().into());
        a.set_preview_translation_progress(fraction);
        a.set_preview_translation_rate(rate.as_str().into());
        a.set_preview_provider_progress(providers.clone());
        a.set_preview_translation_usage(usage.clone());
        if state
            .as_ref()
            .is_some_and(|task| task.operation == task_op::TRANSLATE)
        {
            a.set_task_message(run.task.message.as_str().into());
            a.set_progress(fraction);
            a.set_task_rate(rate.into());
            a.set_task_provider_progress(providers);
            a.set_task_usage(usage);
        }
    }
    a.set_busy(state.as_ref().is_some_and(|s| s.running));
    a.set_task_operation(
        state
            .as_ref()
            .map(|s| s.operation.as_str())
            .unwrap_or("")
            .into(),
    );
    crate::events::set_patch_failure_units(
        a,
        state
            .as_ref()
            .map_or(&[], |state| state.patch_failure_unit_ids.as_slice()),
    );
    a.set_task_api_summary(data.api_summary.into());
    if opening
        || state.as_ref().is_some_and(|state| !state.running)
        || a.get_task_message().is_empty()
    {
        a.set_task_message(
            state
                .as_ref()
                .map(|state| state.message.as_str())
                .unwrap_or("")
                .into(),
        );
    }
    if let Some(state) = state.as_ref().filter(|state| {
        state.succeeded == Some(false)
            && !crate::recognition_ui::recognition_task(&state.operation)
    }) {
        a.set_error(state.message.clone().into());
    } else if opening
        || data.recognition_failed
        || state.as_ref().is_some_and(|state| state.running)
    {
        a.set_error(snapshot.warnings.join("\n").into());
    }
    a.set_editor_editable(
        state
            .as_ref()
            .is_none_or(|s| !s.running || !locks_editor(&s.operation)),
    );
    if opening || a.get_page() != page::PROJECT || a.get_tab() != project_tab::WORKBENCH {
        a.set_loading(false);
    }
    a.set_activity("".into());
    if state.as_ref().is_some_and(|task| task.running)
        && let Some(live) = &live_translation
    {
        let fraction = if live.total == 0 {
            0.0
        } else {
            live.completed as f32 / live.total as f32
        };
        a.set_progress(fraction);
        if state
            .as_ref()
            .is_some_and(|task| crate::events::is_translation_operation(&task.operation))
        {
            a.set_task_rate(crate::events::translation_rate(live.units_per_second).into());
            a.set_task_provider_progress(
                crate::events::provider_progress(&live.provider_states).into(),
            );
        }
        a.set_task_usage(crate::token_ui::usage(
            live.usage.input_tokens,
            live.usage.output_tokens,
            live.usage.cached_tokens.unwrap_or(0),
        ));
    }
    data.recognition.apply(a, snapshot.can_resume_adaptation);
    a.set_has_review_evidence(snapshot.can_review_engine);
    let matches_operation = |operation: &str| {
        progress["operation"]
            .as_str()
            .map_or(operation == task_op::ADAPT, |saved| saved == operation)
    };
    let running_adapt = state
        .as_ref()
        .is_some_and(|state| state.running && state.operation == task_op::ADAPT);
    let adaptation_usage = crate::token_ui::saved_analysis(if running_adapt {
        if matches_operation(task_op::ADAPT) {
            &progress
        } else {
            &Value::Null
        }
    } else {
        &adaptation
    });
    a.set_adaptation_usage(adaptation_usage.clone());
    if state
        .as_ref()
        .is_some_and(|state| state.operation == task_op::ADAPT)
    {
        a.set_task_usage(adaptation_usage);
    }
    a.set_review_summary(
        review
            .get("summary")
            .and_then(Value::as_str)
            .unwrap_or("")
            .into(),
    );
    a.set_review_summary_usage(crate::token_ui::saved_analysis(&review));
    if let Some(state) = host.review_state(selected_id) {
        crate::events::update_review(a, &state);
    } else {
        a.set_review_running(false);
        a.set_review_message("".into());
        a.set_review_usage(Default::default());
    }
    crate::terminology_ui::apply_state(a, host.terminology_state(selected_id).as_ref());
}

fn clear_patch(a: &App<'_>) {
    a.set_patch_path("".into());
    a.set_patch_summary("".into());
    a.set_patch_launch("".into());
    a.set_warnings("".into());
    a.set_runtime_check("".into());
    a.set_runtime_note("".into());
    a.set_patch_install_state(patch_install::NOT_INSTALLED);
    a.set_patch_install_summary("".into());
    a.set_patch_latest_not_installed(false);
    a.set_patch_adapter_rebuild_needed(false);
    a.set_patch_installed_adapter_outdated(false);
    a.set_patch_pending_changes(0);
    a.set_patch_diff_against_installed(false);
    a.set_patch_diff_summary("".into());
    a.set_patch_diff_invalid(0);
}

fn apply_patch(a: &App<'_>, snapshot: PatchSnapshot) {
    a.set_project_completed(snapshot.project_completed);
    a.set_patch_install_state(snapshot.install_state);
    a.set_patch_install_summary(snapshot.install_summary.into());
    a.set_patch_latest_not_installed(snapshot.latest_not_installed);
    a.set_patch_adapter_rebuild_needed(snapshot.adapter_rebuild_needed);
    a.set_patch_installed_adapter_outdated(snapshot.installed_adapter_outdated);
    a.set_patch_diff_against_installed(snapshot.diff_against_installed);
    a.set_patch_pending_changes(snapshot.pending_changes.min(i32::MAX as usize) as i32);
    a.set_patch_diff_invalid(snapshot.diff_invalid.min(i32::MAX as usize) as i32);
    a.set_patch_diff_summary(snapshot.diff_summary.into());
    if let Some(p) = snapshot.latest {
        a.set_patch_path(p.patch_directory.display().to_string().into());
        a.set_patch_summary(
            format!(
                "{} · 使用 {} / {} 条译文 · {}",
                if p.is_trial {
                    "试译补丁"
                } else {
                    "翻译补丁"
                },
                p.translated_units,
                p.total_units,
                if p.validation.get("passed").and_then(Value::as_bool) == Some(true) {
                    "结构验证通过"
                } else {
                    "结构验证未通过"
                }
            )
            .into(),
        );
        a.set_patch_launch(
            p.extra
                .get("launch")
                .and_then(|value| {
                    serde_json::from_value::<gamel10n_engines::protocol::LaunchTarget>(
                        value.clone(),
                    )
                    .ok()
                })
                .map(|launch| {
                    format!(
                        "补丁声明入口：{}{}",
                        launch.configuration.executable,
                        if launch.configuration.arguments.is_empty() {
                            String::new()
                        } else {
                            format!(" {}", launch.configuration.arguments)
                        }
                    )
                })
                .or_else(|| {
                    p.launch_executable
                        .map(|path| format!("补丁声明入口：{path}"))
                })
                .unwrap_or_else(|| "此补丁沿用项目原游戏的启动配置。".into())
                .into(),
        );
        a.set_warnings(p.warnings.join("\n").into());
    } else {
        a.set_patch_path("".into());
        a.set_patch_summary("".into());
        a.set_patch_launch("".into());
        a.set_warnings("".into());
    }
    a.set_runtime_check(
        snapshot
            .runtime
            .as_ref()
            .map(|r| {
                format!(
                    "{}\n{}",
                    match r.status.as_str() {
                        TEST_STATUS_PASSED => "已记录效果正常",
                        TEST_STATUS_FAILED => "已记录存在问题",
                        _ => "尚未验证",
                    },
                    r.notes
                )
            })
            .unwrap_or_default()
            .into(),
    );
    a.set_runtime_note(
        snapshot
            .runtime
            .map(|r| r.notes)
            .unwrap_or_default()
            .into(),
    );
}

async fn load_patch(host: &Application, id: &str) -> Result<PatchSnapshot, CoreError> {
    let status = host.project_patch_status(id).await?;
    let project = host.open_project(id).await.ok();
    let project_completed = project
        .as_ref()
        .is_some_and(|p| ProjectLibraryState::from_extra(&p.extra).is_completed(&p.extra));
    let (install_state, install_summary) = format_install_summary(&status);
    let latest_not_installed = status.latest_not_installed;
    let installed_adapter_outdated = status.installed_matches_current_adapter == Some(false);
    let adapter_rebuild_needed = status.latest_matches_current_adapter == Some(false)
        || (installed_adapter_outdated && status.latest_matches_current_adapter != Some(true));
    let diff_against_installed = status.diff_against_installed;
    let pending_changes = status
        .translation_diff
        .as_ref()
        .map_or(0, PatchTranslationDiff::changed);
    let diff_invalid = status
        .translation_diff
        .as_ref()
        .map_or(0, |diff| diff.invalid_units);
    let diff_summary = status
        .translation_diff
        .as_ref()
        .filter(|diff| diff.changed() > 0)
        .map(|diff| format_diff_summary(diff, diff_against_installed))
        .unwrap_or_default();
    Ok(PatchSnapshot {
        project_completed,
        install_state,
        install_summary,
        latest_not_installed,
        adapter_rebuild_needed,
        installed_adapter_outdated,
        diff_against_installed,
        pending_changes,
        diff_invalid,
        diff_summary,
        latest: status.latest,
        runtime: status.latest_runtime,
    })
}

async fn finish_pending_patch(
    ctx: &Context,
    id: &str,
    patch_task: tokio::task::JoinHandle<Result<PatchSnapshot, CoreError>>,
) {
    match patch_task.await {
        Ok(Ok(patch)) => {
            if !ctx.is_requested_project(id) {
                return;
            }
            let selected_id = id.to_owned();
            let session = ctx.session.clone();
            ctx.update(move |ui| {
                let a = ui.global::<App>();
                if a.get_project_id().as_str() != selected_id
                    || session
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .requested_project
                        != selected_id
                {
                    return;
                }
                apply_patch(&a, patch);
            });
        }
        Ok(Err(error)) => {
            if ctx.is_requested_project(id) {
                ctx.show_error(id, error.to_string());
            }
        }
        Err(_) => {}
    }
}

pub(super) async fn open_project(
    ctx: &Context,
    input: &UiInput,
    workbench_view: WorkbenchView,
    disarm_loading: impl FnOnce(),
) -> Result<bool, CoreError> {
    let id = input.argument.as_str();
    if id.is_empty() || !ctx.is_requested_project(id) {
        return Ok(false);
    }
    let host = ctx.app().await;
    let epoch = ctx.root_generation.load(Ordering::Relaxed);
    let patch_host = host.clone();
    let patch_id = id.to_owned();
    let mut patch_task = ctx
        .runtime
        .spawn(async move { load_patch(&patch_host, &patch_id).await });

    let preload_workbench = input.tab == project_tab::WORKBENCH;
    let (snapshot_res, api_summary_res, launch_view, log_res, settings_res, workbench_res) = tokio::join!(
        host.project_snapshot(id),
        host.task_api_summary(id),
        crate::launch_ui::load(&host, id),
        crate::log_ui::load_immediate(ctx, id),
        host.settings(),
        async {
            if preload_workbench {
                crate::workbench_ui::preload_for_project(
                    ctx,
                    id,
                    &workbench_view,
                    input.view_revision,
                    input.editor_revision,
                )
                .await
            } else {
                Ok(None)
            }
        }
    );

    if !ctx.is_requested_project(id)
        || ctx.edit_generation.load(Ordering::SeqCst) != input.editor_revision
        || ctx.generation.load(Ordering::SeqCst) != input.view_revision
    {
        patch_task.abort();
        return Ok(false);
    }

    let snapshot = match snapshot_res {
        Ok(value) => value,
        Err(error) => {
            patch_task.abort();
            return Err(error);
        }
    };
    let project_files_path = match host.project_directory(id) {
        Ok(dir) => dir.display().to_string(),
        Err(error) => {
            patch_task.abort();
            return Err(error);
        }
    };
    let api_summary = match api_summary_res {
        Ok(value) => value,
        Err(error) => {
            patch_task.abort();
            return Err(error);
        }
    };
    let log_snapshot = match log_res {
        Ok(value) => value,
        Err(error) => {
            patch_task.abort();
            return Err(error);
        }
    };
    let settings = match settings_res {
        Ok(value) => value,
        Err(error) => {
            patch_task.abort();
            return Err(error);
        }
    };
    let (preloaded_workbench, workbench_error) = match workbench_res {
        Ok(preloaded) => (preloaded, None),
        Err(error) => (None, Some(error.to_string())),
    };

    let (patch_snapshot, patch_error, pending_patch) = if input.tab == project_tab::PATCH {
        match patch_task.await {
            Ok(Ok(patch)) => (Some(patch), None, None),
            Ok(Err(error)) => (None, Some(error.to_string()), None),
            Err(_) => (None, None, None),
        }
    } else {
        match tokio::time::timeout(PATCH_INLINE_WAIT, &mut patch_task).await {
            Ok(Ok(Ok(patch))) => (Some(patch), None, None),
            Ok(Ok(Err(error))) => (None, Some(error.to_string()), None),
            Ok(Err(_)) => (None, None, None),
            Err(_) => (None, None, Some(patch_task)),
        }
    };

    if !ctx.is_requested_project(id)
        || ctx.edit_generation.load(Ordering::SeqCst) != input.editor_revision
        || ctx.generation.load(Ordering::SeqCst) != input.view_revision
    {
        if let Some(task) = pending_patch {
            task.abort();
        }
        return Ok(false);
    }

    let settings_snapshot = settings_ui::build_snapshot(
        epoch,
        &settings,
        Some(id),
        Some(&snapshot.project.settings),
        Some(api_summary.clone()),
    );
    let recognition = crate::recognition_ui::RecognitionView::new(
        &snapshot.project.extra,
        snapshot.task.as_ref(),
        &snapshot.progress,
        &snapshot.adaptation,
    );
    let recognition_failed = recognition.has_failure();
    let view_data = ProjectViewData {
        snapshot,
        project_files_path,
        api_summary,
        recognition,
        recognition_failed,
    };

    disarm_loading();
    let selected_id = id.to_owned();
    let session = ctx.session.clone();
    let edit_generation = ctx.edit_generation.clone();
    let view_generation = ctx.generation.clone();
    let editor_revision = input.editor_revision;
    let view_revision = input.view_revision;
    let ctx_apply = ctx.clone();
    let host_for_ui = host.clone();
    let had_workbench_error = workbench_error.is_some();
    let committed = Arc::new(AtomicBool::new(false));
    let committed_ui = committed.clone();
    ctx.update(move |ui| {
        let a = ui.global::<App>();
        let mut session = session.lock().unwrap_or_else(|e| e.into_inner());
        if session.requested_project != selected_id {
            return;
        }
        if edit_generation.load(Ordering::SeqCst) != editor_revision
            || view_generation.load(Ordering::SeqCst) != view_revision
            || a.get_editor_dirty()
        {
            session.requested_project = a.get_project_id().into();
            if a.get_activity().as_str() == LOADING_PROJECT_ACTIVITY {
                a.set_activity("".into());
            }
            return;
        }
        committed_ui.store(true, Ordering::Release);
        let project_changed = a.get_project_id().as_str() != selected_id;
        if matches!(
            a.get_modal().as_str(),
            modal::INSTALL
                | modal::LAUNCH_OLD_PATCH
                | modal::ADAPT
                | modal::PATCH_REPAIR
                | modal::PROJECT_ADAPTER
                | modal::TERMINOLOGY_EXTRACT
                | modal::ADD_TERM
        ) {
            a.set_modal("".into());
        }
        if project_changed {
            a.set_instruction("".into());
            a.set_counts("".into());
        }
        a.set_only_patch_failure(false);
        a.set_project_id(selected_id.clone().into());
        a.set_page(page::PROJECT);
        session.text_selection.clear();
        let affected_count = session
            .terminology_affected
            .get(&selected_id)
            .map_or(0, Vec::len);
        settings_ui::apply(&ctx_apply, &a, settings_snapshot);
        apply_project_snapshot(&a, &host_for_ui, &selected_id, view_data, true);
        a.set_terminology_affected_count(affected_count as i32);
        crate::launch_ui::apply(&a, launch_view, false);
        crate::log_ui::apply(&ctx_apply, &a, log_snapshot, project_changed);
        if let Some(patch) = patch_snapshot {
            apply_patch(&a, patch);
        } else {
            clear_patch(&a);
        }
        crate::workbench_ui::restore_view(&a, &workbench_view);
        if let Some(preloaded) = preloaded_workbench {
            crate::workbench_ui::apply_preloaded(&a, &mut session, &selected_id, preloaded);
        } else {
            a.set_texts(ModelRc::default());
            a.set_shown(0);
            a.set_text_total(0);
            a.set_selected_texts(0);
            if a.get_page() == page::PROJECT
                && a.get_tab() == project_tab::WORKBENCH
                && !had_workbench_error
            {
                a.invoke_action("texts".into(), page_arg::CURRENT.into());
            }
        }
        drop(session);
    });

    if let Some(error) = workbench_error
        && ctx.is_requested_project(id)
    {
        ctx.show_error(id, error);
    }
    if let Some(error) = patch_error
        && ctx.is_requested_project(id)
    {
        ctx.show_error(id, error);
    }
    if let Some(patch_task) = pending_patch {
        finish_pending_patch(ctx, id, patch_task).await;
    }

    Ok(committed.load(Ordering::Acquire) || ctx.is_requested_project(id))
}

pub async fn refresh_project(ctx: &Context, id: &str, opening: bool) -> Result<(), CoreError> {
    if id.is_empty() || !ctx.is_requested_project(id) {
        return Ok(());
    }
    let host = ctx.app().await;
    let patch_host = host.clone();
    let patch_id = id.to_owned();
    let mut patch_task = ctx
        .runtime
        .spawn(async move { load_patch(&patch_host, &patch_id).await });

    let (snapshot_res, api_summary_res, launch_view, log_res) = tokio::join!(
        host.project_snapshot(id),
        host.task_api_summary(id),
        crate::launch_ui::load(&host, id),
        crate::log_ui::load_immediate(ctx, id),
    );
    if !ctx.is_requested_project(id) {
        patch_task.abort();
        return Ok(());
    }
    let snapshot = match snapshot_res {
        Ok(value) => value,
        Err(error) => {
            patch_task.abort();
            return Err(error);
        }
    };
    let project_files_path = match host.project_directory(id) {
        Ok(dir) => dir.display().to_string(),
        Err(error) => {
            patch_task.abort();
            return Err(error);
        }
    };
    let api_summary = match api_summary_res {
        Ok(value) => value,
        Err(error) => {
            patch_task.abort();
            return Err(error);
        }
    };
    let log_snapshot = match log_res {
        Ok(value) => value,
        Err(error) => {
            patch_task.abort();
            return Err(error);
        }
    };

    let (patch_snapshot, patch_error, pending_patch) =
        match tokio::time::timeout(PATCH_INLINE_WAIT, &mut patch_task).await {
            Ok(Ok(Ok(patch))) => (Some(patch), None, None),
            Ok(Ok(Err(error))) => (None, Some(error.to_string()), None),
            Ok(Err(_)) => (None, None, None),
            Err(_) => (None, None, Some(patch_task)),
        };

    if !ctx.is_requested_project(id) {
        if let Some(task) = pending_patch {
            task.abort();
        }
        return Ok(());
    }

    let recognition = crate::recognition_ui::RecognitionView::new(
        &snapshot.project.extra,
        snapshot.task.as_ref(),
        &snapshot.progress,
        &snapshot.adaptation,
    );
    let recognition_failed = recognition.has_failure();
    let view_data = ProjectViewData {
        snapshot,
        project_files_path,
        api_summary,
        recognition,
        recognition_failed,
    };
    let selected_id = id.to_owned();
    let session = ctx.session.clone();
    let ctx_apply = ctx.clone();
    let host_for_ui = host.clone();
    ctx.update(move |ui| {
        let a = ui.global::<App>();
        let mut session = session.lock().unwrap_or_else(|e| e.into_inner());
        if a.get_project_id().as_str() != selected_id || session.requested_project != selected_id {
            return;
        }
        if opening {
            session.text_selection.clear();
        }
        let selected_count = session
            .text_selection
            .get(&selected_id)
            .map_or(0, |ids| ids.len());
        let affected_count = session
            .terminology_affected
            .get(&selected_id)
            .map_or(0, Vec::len);
        drop(session);
        apply_project_snapshot(&a, &host_for_ui, &selected_id, view_data, opening);
        a.set_selected_texts(selected_count as i32);
        a.set_terminology_affected_count(affected_count as i32);
        crate::launch_ui::apply(&a, launch_view, false);
        crate::log_ui::apply(&ctx_apply, &a, log_snapshot, false);
        if let Some(patch) = patch_snapshot {
            apply_patch(&a, patch);
        }
        if a.get_page() == page::PROJECT && a.get_tab() == project_tab::WORKBENCH {
            a.invoke_action(
                "texts".into(),
                if opening {
                    page_arg::CURRENT
                } else {
                    page_arg::REFRESH
                }
                .into(),
            );
        }
    });
    if !ctx.is_requested_project(id) {
        if let Some(task) = pending_patch {
            task.abort();
        }
        return Ok(());
    }
    if opening {
        settings_ui::refresh(ctx, Some(id)).await?;
    }
    if let Some(error) = patch_error {
        ctx.show_error(id, error);
    }
    if let Some(patch_task) = pending_patch {
        finish_pending_patch(ctx, id, patch_task).await;
    }
    Ok(())
}

fn format_diff_summary(diff: &PatchTranslationDiff, against_installed: bool) -> String {
    let target = if against_installed {
        "当前已安装补丁"
    } else {
        "最新生成的补丁"
    };
    let mut parts = Vec::new();
    if diff.modified > 0 {
        parts.push(format!("修改 {} 条", diff.modified));
    }
    if diff.added > 0 {
        parts.push(format!("新增 {} 条", diff.added));
    }
    if diff.removed > 0 {
        parts.push(format!("移除 {} 条", diff.removed));
    }
    if parts.is_empty() {
        format!("有 {} 条译文较{target}有更新", diff.changed())
    } else {
        format!(
            "有 {} 条译文较{target}有更新（{}）",
            diff.changed(),
            parts.join(" · ")
        )
    }
}

fn format_install_summary(status: &gamel10n_core::ProjectPatchStatus) -> (i32, String) {
    let installed = &status.installed;
    match &installed.state {
        PatchInstallState::Unavailable(error) => (
            patch_install::UNAVAILABLE,
            format!("无法确认补丁安装状态：{error}"),
        ),
        PatchInstallState::NotInstalled => (
            patch_install::NOT_INSTALLED,
            "当前状态：游戏目录尚未安装翻译补丁".into(),
        ),
        PatchInstallState::Interrupted => (
            patch_install::INTERRUPTED,
            "当前状态：上次安装或恢复被中断，请重新安装或恢复原版。".into(),
        ),
        PatchInstallState::Installed | PatchInstallState::LegacyInstalled => {
            let code = if installed.state == PatchInstallState::Installed {
                patch_install::INSTALLED
            } else {
                patch_install::LEGACY_INSTALLED
            };
            let kind = match installed.is_trial {
                Some(true) => "试译补丁",
                Some(false) => "全量补丁",
                None => "翻译补丁",
            };
            let mut parts = Vec::new();
            if let (Some(translated), Some(total)) =
                (installed.translated_units, installed.total_units)
            {
                parts.push(format!("{kind}（{translated} / {total} 条）"));
            } else {
                parts.push(kind.to_owned());
            }
            if installed.runtime_status.as_deref() == Some(TEST_STATUS_PASSED) {
                parts.push("已验证正常".into());
            } else if installed.runtime_status.as_deref() == Some(TEST_STATUS_FAILED) {
                parts.push("已记录问题".into());
            }
            if let Some(installed_at) = installed.installed_at {
                let local = installed_at
                    .with_timezone(&chrono::Local)
                    .format("%Y-%m-%d %H:%M");
                parts.push(format!("安装于 {local}"));
            }
            if status.installed_matches_current_adapter == Some(false) {
                parts.push("由旧适配器生成".into());
            } else if !status.latest_not_installed
                && status.diff_against_installed
                && status
                    .translation_diff
                    .as_ref()
                    .is_some_and(|diff| diff.changed() == 0)
            {
                parts.push("与最新译文一致".into());
            } else if status.diff_against_installed && status.translation_diff.is_none() {
                parts.push("暂时无法比对当前译文".into());
            }
            (code, format!("当前已安装：{}", parts.join(" · ")))
        }
    }
}

pub async fn refresh_patch(ctx: &Context, id: &str) -> Result<(), CoreError> {
    if id.is_empty() {
        return Ok(());
    }
    let host = ctx.app().await;
    let snapshot = load_patch(&host, id).await?;
    let id = id.to_owned();
    ctx.update(move |ui| {
        let a = ui.global::<App>();
        if a.get_project_id().as_str() != id {
            return;
        }
        apply_patch(&a, snapshot);
    });
    Ok(())
}
