//! Handles project selection, navigation and changes to the application data directory.

use super::{
    confirm_game_directory,
    refresh::{LOADING_PROJECT_ACTIVITY, open_project},
    refresh_patch,
};
use crate::{
    Context, OPEN_COMMAND, REPOSITORY_URL, TASK_STOP_POLL_INTERVAL, TASK_STOP_TIMEOUT, UiInput,
    refresh_projects, settings_ui,
    ui_contract::{page, page_arg, project_filter, project_tab},
    view::App,
};
use gamel10n_core::{CoreError, ProjectLibraryState, logs::LOGS_DIR, patching::PAYLOAD_DIRECTORY};
use serde_json::Value;
use slint::{ComponentHandle, Model, ModelRc};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

const PROJECT_LOADING_NOTICE_DELAY: Duration = Duration::from_millis(150);

pub(crate) struct DelayedProjectLoading {
    ctx: Context,
    shown: Arc<AtomicBool>,
    timer: tokio::task::JoinHandle<()>,
}

impl DelayedProjectLoading {
    fn start(ctx: &Context, requested_project: &str, view_revision: u64, editor_revision: u64) -> Self {
        Self::start_after(
            ctx,
            requested_project,
            view_revision,
            editor_revision,
            PROJECT_LOADING_NOTICE_DELAY,
        )
    }

    pub(crate) fn start_after(
        ctx: &Context,
        requested_project: &str,
        view_revision: u64,
        editor_revision: u64,
        delay: Duration,
    ) -> Self {
        let shown = Arc::new(AtomicBool::new(false));
        let timer_ctx = ctx.clone();
        let timer_shown = shown.clone();
        let requested = requested_project.to_owned();
        let timer = ctx.runtime.spawn(async move {
            tokio::time::sleep(delay).await;
            if !timer_ctx.is_requested_project(&requested)
                || timer_ctx.generation.load(Ordering::SeqCst) != view_revision
                || timer_ctx.edit_generation.load(Ordering::SeqCst) != editor_revision
            {
                return;
            }
            timer_shown.store(true, Ordering::Release);
            let check_ctx = timer_ctx.clone();
            let check_shown = timer_shown.clone();
            timer_ctx.update(move |ui| {
                if !check_shown.load(Ordering::Acquire)
                    || !check_ctx.is_requested_project(&requested)
                    || check_ctx.generation.load(Ordering::SeqCst) != view_revision
                    || check_ctx.edit_generation.load(Ordering::SeqCst) != editor_revision
                {
                    return;
                }
                let a = ui.global::<App>();
                if a.get_activity().is_empty() {
                    a.set_activity(LOADING_PROJECT_ACTIVITY.into());
                }
            });
        });
        Self {
            ctx: ctx.clone(),
            shown,
            timer,
        }
    }

    /// Cancels the pending timer right before the atomic project commit clears `activity`.
    pub(crate) fn disarm(&self) {
        self.timer.abort();
        self.shown.store(false, Ordering::Release);
    }
}

impl Drop for DelayedProjectLoading {
    fn drop(&mut self) {
        self.timer.abort();
        if self.shown.swap(false, Ordering::AcqRel) {
            self.ctx.update(|ui| {
                let a = ui.global::<App>();
                if a.get_activity().as_str() == LOADING_PROJECT_ACTIVITY {
                    a.set_activity("".into());
                }
            });
        }
    }
}

fn restore_requested_project(ctx: &Context, requested: &str) {
    let requested = requested.to_owned();
    let session = ctx.session.clone();
    ctx.update(move |ui| {
        let mut session = session.lock().unwrap_or_else(|e| e.into_inner());
        if session.requested_project == requested {
            session.requested_project = ui.global::<App>().get_project_id().into();
        }
    });
}

pub(super) fn open_project_link(input: &UiInput) -> Result<(), CoreError> {
    let path = match input.argument.as_str() {
        "repository" => "",
        "releases" => "/releases",
        "issues" => "/issues",
        "documentation" => "/blob/main/docs/README.md",
        "changelog" => "/blob/main/CHANGELOG.md",
        "license" => "/blob/main/LICENSE",
        "third-party" => "/blob/main/THIRD-PARTY-NOTICES.md",
        _ => return Err(CoreError::InvalidData("未知的项目链接。".into())),
    };
    let url = format!("{REPOSITORY_URL}{path}");
    std::process::Command::new(OPEN_COMMAND).arg(url).spawn()?;

    Ok(())
}

pub(super) async fn follow_project_reference(
    ctx: &Context,
    input: &UiInput,
) -> Result<(), CoreError> {
    let host = ctx.app().await;
    let target = host.open_project(&input.argument).await;
    if ctx.generation.load(Ordering::SeqCst) != input.view_revision {
        return Ok(());
    }
    let project = match target {
        Ok(project) if !project.is_removed => project,
        Ok(_) | Err(CoreError::ProjectMissing(_)) => {
            ctx.show_error("", "对应游戏项目已移除或删除。".into());
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    let target_filter = if ProjectLibraryState::from_extra(&project.extra).archived {
        project_filter::ARCHIVED
    } else {
        project_filter::ALL
    };
    {
        let mut session = ctx.session.lock().unwrap_or_else(|e| e.into_inner());
        session.project_list_filter = target_filter;
    }
    ctx.update(move |ui| {
        let a = ui.global::<App>();
        a.set_project_query("".into());
        a.set_project_filter(target_filter);
    });
    refresh_projects(ctx, "").await?;
    let generation = ctx.generation.clone();
    let revision = input.view_revision;
    let id = input.argument.clone();
    ctx.update(move |ui| {
        if generation.load(Ordering::SeqCst) != revision {
            return;
        }
        let app = ui.global::<App>();
        if let Some(position) = app
            .get_projects()
            .iter()
            .position(|project| project.id.as_str() == id)
        {
            app.set_project_scroll_y(-(position as f32) * app.get_project_row_height());
        }
        app.set_tab(project_tab::RECOGNITION);
        app.invoke_action("project".into(), id.into());
    });

    Ok(())
}

fn pick_game_directory() -> Option<PathBuf> {
    let dialog = rfd::FileDialog::new();
    #[cfg(target_os = "macos")]
    {
        // Finder presents .app bundles as files, but the bundle itself is the game directory.
        dialog
            .set_title("选择游戏安装目录或 .app 应用")
            .add_filter("macOS 应用", &["app"])
            .pick_file_or_folder()
    }
    #[cfg(not(target_os = "macos"))]
    {
        dialog.set_title("选择游戏安装目录").pick_folder()
    }
}

pub(super) async fn browse_game(ctx: &Context) -> Result<(), CoreError> {
    if let Some(folder) = tokio::task::spawn_blocking(pick_game_directory).await? {
        if !confirm_game_directory(folder.clone()).await? {
            return Ok(());
        }
        let project = ctx.app().await.add_project(&folder).await?;
        ctx.update(move |ui| {
            ui.global::<App>()
                .invoke_action("project".into(), project.id.into())
        });
    }

    Ok(())
}

pub(super) async fn select_project(ctx: &Context, input: &UiInput) -> Result<(), CoreError> {
    crate::workbench_ui::capture_view(ctx, input);
    let id = input.argument.clone();
    if !ctx.is_requested_project(&id) {
        return Ok(());
    }
    let loading_notice =
        DelayedProjectLoading::start(ctx, &id, input.view_revision, input.editor_revision);
    let current = match crate::workbench_ui::flush_editor(ctx, input).await {
        Ok(current) => current,
        Err(error) => {
            restore_requested_project(ctx, &id);
            return Err(error);
        }
    };
    if !current {
        restore_requested_project(ctx, &id);
        return Ok(());
    }
    if !ctx.is_requested_project(&id) {
        return Ok(());
    }
    let workbench_view = crate::workbench_ui::saved_view(ctx, &id);
    let opened = match open_project(ctx, input, workbench_view, || loading_notice.disarm()).await {
        Ok(opened) => opened,
        Err(error) => {
            restore_requested_project(ctx, &id);
            return Err(error);
        }
    };
    if !opened {
        restore_requested_project(ctx, &id);
        return Ok(());
    }
    if ctx.is_requested_project(&id) {
        ctx.app().await.remember_project(&id).await?;
    }

    Ok(())
}

pub(super) async fn switch_project_tab(ctx: &Context, input: &UiInput) -> Result<(), CoreError> {
    if !crate::workbench_ui::flush_editor(ctx, input).await? {
        return Ok(());
    }
    let tab = input
        .argument
        .parse::<i32>()
        .unwrap_or(project_tab::RECOGNITION);
    let id = input.project_id.clone();
    let editor_generation = ctx.edit_generation.clone();
    let editor_revision = input.editor_revision;
    let view_generation = ctx.generation.clone();
    let view_revision = input.view_revision;
    ctx.update(move |ui| {
        if editor_generation.load(Ordering::SeqCst) != editor_revision
            || view_generation.load(Ordering::SeqCst) != view_revision
        {
            return;
        }
        let a = ui.global::<App>();
        if a.get_project_id().as_str() == id {
            a.set_page(page::PROJECT);
            a.set_tab(tab);
            if tab == project_tab::WORKBENCH {
                a.invoke_action("texts".into(), page_arg::CURRENT.into());
            }
        }
    });
    if tab == project_tab::SETTINGS {
        settings_ui::refresh(ctx, Some(&input.project_id)).await?;
    }
    if tab == project_tab::PATCH {
        refresh_patch(ctx, &input.project_id).await?;
    }

    Ok(())
}

pub(super) async fn navigate(ctx: &Context, input: &UiInput) -> Result<(), CoreError> {
    if !crate::workbench_ui::flush_editor(ctx, input).await? {
        return Ok(());
    }
    let target_page = match input.argument.as_str() {
        "apis" => page::APIS,
        "catalog" => page::CATALOG,
        "about" => page::ABOUT,
        "metrics" => page::METRICS,
        _ => page::SETTINGS,
    };
    let editor_generation = ctx.edit_generation.clone();
    let editor_revision = input.editor_revision;
    let view_generation = ctx.generation.clone();
    let view_revision = input.view_revision;
    ctx.update(move |ui| {
        if editor_generation.load(Ordering::SeqCst) != editor_revision
            || view_generation.load(Ordering::SeqCst) != view_revision
        {
            return;
        }
        let a = ui.global::<App>();
        a.set_page(target_page);
        a.set_activity("".into());
        a.set_error("".into());
        if target_page == page::CATALOG {
            a.invoke_action("catalog".into(), page_arg::FIRST.into());
        }
        if target_page == page::METRICS {
            a.invoke_action("metrics".into(), page_arg::REFRESH.into());
        }
    });
    if matches!(target_page, page::APIS | page::SETTINGS) {
        settings_ui::refresh(ctx, None).await?;
    }

    Ok(())
}

pub(super) fn select_projects(ctx: &Context, input: &UiInput) {
    let selecting = input.argument == "start";
    if !selecting {
        ctx.session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .project_selection
            .clear();
    }
    ctx.update(move |ui| {
        let app = ui.global::<App>();
        app.set_multi_projects(selecting);
        if !selecting {
            app.set_selected_projects(0);
            let projects = app.get_projects();
            for (index, mut row) in projects.iter().enumerate() {
                row.selected = false;
                projects.set_row_data(index, row);
            }
        }
    });
}

pub(super) async fn remove_projects(ctx: &Context, input: &UiInput) -> Result<(), CoreError> {
    let mut ids = ctx
        .session
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .project_selection
        .iter()
        .cloned()
        .collect::<Vec<_>>();
    if ids.is_empty() && !input.project_id.is_empty() {
        ids.push(input.project_id.clone());
    }
    if !input.delete_files
        && ids.contains(&input.project_id)
        && !crate::workbench_ui::flush_editor(ctx, input).await?
    {
        return Ok(());
    }
    ctx.app()
        .await
        .remove_projects(&ids, input.delete_files)
        .await?;
    {
        let mut session = ctx.session.lock().unwrap_or_else(|e| e.into_inner());
        session.project_selection.clear();
        if ids.contains(&session.requested_project) {
            session.requested_project.clear();
        }
    }
    crate::terminology_ui::clear_project_state(ctx, &ids);
    ctx.update(move |ui| {
        let a = ui.global::<App>();
        if !ids.iter().any(|id| id == a.get_project_id().as_str()) {
            return;
        }
        crate::workbench_ui::clear_editor(&a);
        crate::recognition_ui::clear(&a);
        crate::terminology_ui::apply_state(&a, None);
        a.set_project_id("".into());
        a.set_project_name("".into());
        a.set_project_files_path("".into());
        a.set_log_text("".into());
        a.set_page(page::PROJECT);
        a.set_texts(ModelRc::default());
    });
    refresh_projects(ctx, &input.project_query).await?;

    Ok(())
}

pub(super) async fn switch_directory(ctx: &Context, input: &UiInput) -> Result<(), CoreError> {
    if input.new_directory.trim().is_empty() {
        return Err(CoreError::InvalidData("请选择保存位置。".into()));
    }
    if ctx.switching.swap(true, Ordering::AcqRel) {
        return Ok(());
    }
    let switching = Switching(ctx.clone());
    ctx.update(|ui| {
        let a = ui.global::<App>();
        a.set_ready(false);
        a.set_activity("正在暂停任务并保存进度…".into());
    });
    let host = ctx.app().await;
    tokio::time::timeout(TASK_STOP_TIMEOUT, async {
        loop {
            if !host.cancel_all_tasks().await && ctx.active_actions.load(Ordering::Acquire) <= 1 {
                break;
            }
            tokio::time::sleep(TASK_STOP_POLL_INTERVAL).await;
        }
    })
    .await
    .map_err(|_| CoreError::InvalidData("任务仍在退出，保存位置尚未切换。请稍后重试。".into()))?;
    ctx.update(|ui| {
        ui.global::<App>()
            .set_activity("正在迁移并校验项目数据…".into())
    });
    let result = ctx
        .app()
        .await
        .relocate(
            &PathBuf::from(input.new_directory.trim()),
            input.migrate_data,
            &ctx.tools,
        )
        .await;
    ctx.update(|ui| ui.global::<App>().set_ready(true));
    let next = result?;
    let path = next.data_directory().display().to_string();
    ctx.root_generation.fetch_add(1, Ordering::Relaxed);
    *ctx.host.write().await = next;
    *ctx.catalog.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *ctx.session.lock().unwrap_or_else(|e| e.into_inner()) = Default::default();
    crate::events::connect(ctx.clone()).await;
    drop(switching);
    ctx.update(move |ui| {
        let a = ui.global::<App>();
        a.set_settings_loaded(false);
        a.set_data_directory(path.into());
        a.set_activity("保存位置已切换。".into());
        a.set_project_id("".into());
        a.set_project_name("".into());
        a.set_project_files_path("".into());
        a.set_log_text("".into());
        crate::recognition_ui::clear(&a);
        crate::terminology_ui::apply_state(&a, None);
        a.invoke_action("projects".into(), "".into());
    });
    settings_ui::refresh(ctx, None).await?;

    Ok(())
}

pub(super) async fn open_project_target(ctx: &Context, input: &UiInput) -> Result<(), CoreError> {
    let host = ctx.app().await;
    if matches!(input.argument.as_str(), "knowledge" | "adapter") && !input.project_id.is_empty() {
        crate::workbench_ui::capture_view(ctx, input);
        if !crate::workbench_ui::flush_editor(ctx, input).await? {
            return Ok(());
        }
        let snapshot = host.project_snapshot(&input.project_id).await?;
        let project = snapshot.project;
        if ctx.generation.load(Ordering::SeqCst) != input.view_revision {
            return Ok(());
        }
        if input.argument == "knowledge" {
            let review = snapshot.review;
            if let Some(id) = review["entryId"].as_str().filter(|id| !id.is_empty()) {
                crate::catalog_ui::open_knowledge(ctx, id).await?;
                return Ok(());
            }
        }
        if gamel10n_core::projects::extraction_coverage_pending(&project.extra) {
            return Ok(());
        }
        let analysis = project.extra.get("analysis").unwrap_or(&Value::Null);
        let adapter = analysis["adapterId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .or_else(|| project.extra.get("adapterId").and_then(Value::as_str))
            .unwrap_or("");
        let target = if input.argument == "adapter" {
            let version = analysis["adapterVersion"]
                .as_str()
                .filter(|version| !version.is_empty())
                .or_else(|| project.extra.get("adapterVersion").and_then(Value::as_str))
                .unwrap_or("");
            crate::catalog_ui::LibraryTarget::Version(version)
        } else {
            crate::catalog_ui::LibraryTarget::Knowledge(None)
        };
        crate::catalog_ui::open_family(ctx, adapter, target).await?;
        return Ok(());
    }
    let root = host.project_directory(&input.project_id).ok();
    let path = match input.argument.as_str() {
        "project" => root,
        "game" => Some(host.open_project(&input.project_id).await?.game_directory),
        "logs" => Some(
            root.unwrap_or_else(|| host.data_directory().into())
                .join(LOGS_DIR),
        ),
        "patch" => host
            .latest_patch(&input.project_id)
            .await?
            .map(|p| p.patch_directory.join(PAYLOAD_DIRECTORY)),
        "data" => Some(host.data_directory().into()),
        _ => None,
    }
    .ok_or_else(|| CoreError::InvalidData("对应目录尚不存在。".into()))?;
    if matches!(input.argument.as_str(), "project" | "logs" | "data") {
        std::fs::create_dir_all(&path)?;
    }
    crate::open_path(path)?;

    Ok(())
}

struct Switching(Context);
impl Drop for Switching {
    fn drop(&mut self) {
        self.0.switching.store(false, Ordering::Release);
        self.0.update(|ui| ui.global::<App>().set_ready(true));
    }
}
