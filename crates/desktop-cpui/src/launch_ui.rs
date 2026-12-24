use crate::{
    app::{Context, UiInput},
    state::AppState,
    ui_contract::{NO_SELECTION, modal},
};
use gamel10n_core::{
    CoreError,
    launch::{LaunchMethod, LaunchView},
    settings::project_settings_keys,
};
use gamel10n_engines::protocol::{GAME_ROOT_DIR, LaunchConfiguration};

#[cfg(windows)]
pub const METHODS: &[LaunchMethod] = &[LaunchMethod::Direct, LaunchMethod::LocaleEmulator];
#[cfg(not(windows))]
pub const METHODS: &[LaunchMethod] = &[LaunchMethod::Direct];

pub fn method_index(method: LaunchMethod) -> i32 {
    METHODS.iter().position(|item| *item == method).unwrap_or(0) as i32
}

pub fn method_at(index: i32) -> Result<LaunchMethod, CoreError> {
    METHODS
        .get(index as usize)
        .copied()
        .ok_or_else(|| CoreError::InvalidData("请选择启动方式。".into()))
}

pub async fn load(host: &gamel10n_core::Application, id: &str) -> LaunchView {
    host.launch_view(id).await.unwrap_or_else(|error| {
        let mut view = LaunchView::default();
        view.reason = error.to_string();
        view
    })
}

pub fn apply(app: &mut AppState, view: LaunchView, edit: bool) {
    let summary = view
        .configuration
        .as_ref()
        .map(|configuration| {
            format!(
                "{} · {} · {}",
                view.source,
                configuration.executable,
                view.method.label()
            )
        })
        .unwrap_or_else(|| "尚未设置启动程序".into());
    app.launch_summary = summary;
    app.has_launch_path = view
        .configuration
        .as_ref()
        .is_some_and(|configuration| !configuration.executable.trim().is_empty());
    app.launch_can_run = view.can_launch;
    app.project_launch_method = view.project_method.map_or(0, |m| 1 + method_index(m));
    if edit || app.modal != modal::LAUNCH {
        app.launch_revision = view.revision;
        app.launch_conflict_revision.clear();
        app.launch_conflict_action.clear();
        let configuration = view.configuration.unwrap_or_default();
        app.launch_executable = configuration.executable;
        app.launch_arguments = configuration.arguments;
        app.launch_directory = if configuration.working_directory == GAME_ROOT_DIR {
            String::new()
        } else {
            configuration.working_directory
        };
        app.launch_reason = view.reason;
        app.launch_candidates = view.candidates;
        app.launch_candidate_index = NO_SELECTION;
    }
}

pub async fn refresh(ctx: &Context, id: &str, edit: bool) -> Result<(), CoreError> {
    let host = ctx.app().await;
    let view = load(&host, id).await;
    let id = id.to_owned();
    ctx.update(move |app| {
        if app.project_id != id {
            return;
        }
        apply(app, view, edit);
    });
    Ok(())
}

pub async fn handle(ctx: &Context, action: &str, input: &UiInput) -> Result<bool, CoreError> {
    match action {
        "project-launch-method" => {
            let index = input
                .argument
                .parse::<usize>()
                .map_err(|_| CoreError::InvalidData("请选择启动方式。".into()))?;
            let method = index
                .checked_sub(1)
                .map(|i| method_at(i as i32))
                .transpose()?;
            let result = ctx
                .app()
                .await
                .save_project_settings(
                    &input.project_id,
                    serde_json::json!({(project_settings_keys::LAUNCH_METHOD): method}),
                )
                .await;
            refresh(ctx, &input.project_id, false).await?;
            result?;
        }
        "launch-settings" => {
            let detection = ctx
                .app()
                .await
                .ensure_launch_candidates(&input.project_id)
                .await;
            refresh(ctx, &input.project_id, true).await?;
            let id = input.project_id.clone();
            ctx.update(move |app| {
                if app.project_id == id {
                    app.modal = modal::LAUNCH.into();
                    app.error = detection.err().map_or_else(String::new, |e| e.to_string());
                }
            });
        }
        "launch-browse" => {
            let project = ctx.app().await.open_project(&input.project_id).await?;
            let dialog = rfd::AsyncFileDialog::new()
                .set_title("选择游戏或启动器")
                .set_directory(&project.game_directory);
            #[cfg(windows)]
            let dialog = dialog.add_filter("可执行程序", &["exe"]);
            if let Some(selected) = dialog.pick_file().await {
                let path = selected
                    .path()
                    .strip_prefix(&project.game_directory)
                    .ok()
                    .filter(|path| !path.as_os_str().is_empty())
                    .map(|path| {
                        path.to_string_lossy()
                            .replace(std::path::MAIN_SEPARATOR, "/")
                    })
                    .unwrap_or_else(|| selected.path().display().to_string());
                let id = input.project_id.clone();
                ctx.update(move |app| {
                    if app.project_id == id && app.modal == modal::LAUNCH {
                        app.launch_executable = path;
                        app.launch_candidate_index = NO_SELECTION;
                    }
                });
            }
        }
        "launch-save" | "launch-reset" => {
            let configuration = (action == "launch-save").then(|| LaunchConfiguration {
                executable: input.launch_executable.trim().into(),
                arguments: input.launch_arguments.clone(),
                working_directory: if input.launch_directory.trim().is_empty() {
                    GAME_ROOT_DIR.into()
                } else {
                    input.launch_directory.trim().into()
                },
            });
            if let Err(error) = ctx
                .app()
                .await
                .save_launch(&input.project_id, configuration, &input.launch_revision)
                .await
            {
                let id = input.project_id.clone();
                let message = error.to_string();
                let conflict_revision = match &error {
                    CoreError::LaunchConflict { revision } => Some(revision.clone()),
                    _ => None,
                };
                let conflict = conflict_revision.is_some();
                let action = action.to_owned();
                ctx.update(move |app| {
                    if app.project_id == id {
                        app.modal = modal::LAUNCH.into();
                        app.launch_reason = message;
                        app.launch_conflict_revision = conflict_revision.unwrap_or_default();
                        app.launch_conflict_action = if conflict { action } else { String::new() };
                        if conflict {
                            app.error.clear();
                        }
                    }
                });
                if conflict {
                    refresh(ctx, &input.project_id, false).await?;
                    return Ok(true);
                }
                return Err(error);
            }
            if action == "launch-save" {
                let id = input.project_id.clone();
                ctx.update(move |app| {
                    if app.project_id == id && app.modal == modal::LAUNCH {
                        app.modal.clear();
                    }
                });
            }
            refresh(ctx, &input.project_id, true).await?;
            clear_error(ctx, &input.project_id);
        }
        "launch-detect" | "launch-reload" => {
            if action == "launch-detect" {
                ctx.app().await.detect_launch(&input.project_id).await?;
            }
            refresh(ctx, &input.project_id, true).await?;
            clear_error(ctx, &input.project_id);
        }
        "launch-game" => {
            let app = ctx.app().await;
            if app
                .installed_patch_matches_current_adapter(&input.project_id)
                .await?
                == Some(false)
            {
                let id = input.project_id.clone();
                ctx.update(move |app| {
                    if app.project_id == id {
                        app.modal_title = "当前装的是旧补丁".into();
                        app.modal_message =
                            "当前已安装的补丁由旧适配器生成。请在「补丁与验证」更新补丁后再验证修复效果。".into();
                        app.modal = modal::LAUNCH_OLD_PATCH.into();
                    }
                });
                return Ok(true);
            }
            launch_game(ctx, &input.project_id).await?;
        }
        "launch-old-patch" => launch_game(ctx, &input.project_id).await?,
        _ => return Ok(false),
    }
    Ok(true)
}

async fn launch_game(ctx: &Context, id: &str) -> Result<(), CoreError> {
    let pid = ctx.app().await.launch_game(id).await?;
    let id = id.to_owned();
    ctx.update(move |app| {
        if app.project_id == id {
            app.error.clear();
            app.activity = format!("已发起游戏启动（PID {pid}）。");
        }
    });
    Ok(())
}

fn clear_error(ctx: &Context, id: &str) {
    let id = id.to_owned();
    ctx.update(move |app| {
        if app.project_id == id {
            app.error.clear();
        }
    });
}
