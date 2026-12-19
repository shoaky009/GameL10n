//! Routes project actions and coordinates dialogs for patching and cleanup.

mod adaptation;
mod navigation;
mod refresh;

use adaptation::{
    adapt, record_runtime_feedback, review_engine, show_adaptation_dialog, show_patch_repair_dialog,
};
use navigation::{
    browse_game, follow_project_reference, navigate, open_project_link, open_project_target,
    remove_projects, select_project, select_projects, switch_directory, switch_project_tab,
};
#[cfg(test)]
pub(crate) use navigation::DelayedProjectLoading;
pub use refresh::{refresh_patch, refresh_project};

use crate::{
    Context, UiInput, refresh_projects, settings_ui, show_dialog,
    ui_contract::{modal, project_filter, project_tab},
    view::App,
};
use gamel10n_core::{CoreError, ProjectLibraryState, logs::FileSize};
use slint::{ComponentHandle, ModelRc};
use std::{future::Future, path::PathBuf, pin::Pin, sync::atomic::Ordering};

const PATCH_SCOPE_SELECTED: i32 = 1;
const PATCH_SCOPE_REVIEWED: i32 = 2;

async fn confirm_game_directory(directory: PathBuf) -> Result<bool, CoreError> {
    tokio::task::spawn_blocking(move || {
        let games = gamel10n_core::game_directory::suspected_games(&directory)?;
        if games.is_empty() {
            return Ok(true);
        }
        let examples = games
            .iter()
            .map(|path| format!("• {}", path.display()))
            .collect::<Vec<_>>()
            .join("\n");
        let message = format!(
            "所选目录可能包含多个游戏，以下子目录分别具有可执行入口和游戏资源特征：\n\n{examples}\n\n这只是初步判断，单个游戏也可能采用这种结构。\n仍要将整个目录作为一个游戏项目继续吗？\n\n{}",
            directory.display()
        );
        Ok(rfd::MessageDialog::new()
            .set_title("请确认游戏目录")
            .set_description(message)
            .set_level(rfd::MessageLevel::Warning)
            .set_buttons(rfd::MessageButtons::OkCancel)
            .show()
            == rfd::MessageDialogResult::Ok)
    })
    .await?
}

// Choose the future before polling so adaptation skips the other project action frames.
pub fn handle<'a>(
    ctx: &'a Context,
    action: &'a str,
    input: &'a UiInput,
) -> Pin<Box<dyn Future<Output = Result<bool, CoreError>> + Send + 'a>> {
    if matches!(action, "resume-adaptation" | "adaptation-answer") {
        Box::pin(async move {
            let answer = input
                .adaptation_answer
                .as_ref()
                .map(|answer| answer.instruction())
                .transpose()?;
            ctx.app()
                .await
                .resume_adaptation_with_instruction(&input.project_id, answer)
                .await?;
            Ok(true)
        })
    } else if action == "stop-adaptation" {
        Box::pin(async move {
            if ctx
                .app()
                .await
                .stop_adaptation_session(&input.project_id)
                .await?
            {
                refresh_project(ctx, &input.project_id, false).await?;
                crate::log_ui::refresh(ctx, &input.project_id).await?;
                refresh_projects(ctx, &input.project_query).await?;
            }
            Ok(true)
        })
    } else if action == "run-project-adapter" {
        Box::pin(async move {
            let (adapter_id, version) = input
                .argument
                .split_once('/')
                .ok_or_else(|| CoreError::InvalidData("请选择适配器版本。".into()))?;
            let app = ctx.app().await;
            let project = app.open_project(&input.project_id).await?;
            if confirm_game_directory(project.game_directory).await? {
                let selected = gamel10n_core::catalog::AdapterVersion {
                    adapter_id: adapter_id.into(),
                    version: version.into(),
                };
                app.run_project_adapter(&input.project_id, &selected)
                    .await?;
            }
            Ok(true)
        })
    } else if action == "adapt" {
        Box::pin(adapt(ctx, input))
    } else {
        Box::pin(handle_project_action(ctx, action, input))
    }
}

async fn handle_project_action(
    ctx: &Context,
    action: &str,
    input: &UiInput,
) -> Result<bool, CoreError> {
    match action {
        "project-link" => open_project_link(input)?,
        "projects" => refresh_projects(ctx, &input.project_query).await?,
        "project-filter" => {
            let filter = input
                .argument
                .parse::<i32>()
                .unwrap_or(project_filter::ALL)
                .clamp(project_filter::ALL, project_filter::ARCHIVED);
            {
                let mut session = ctx.session.lock().unwrap_or_else(|e| e.into_inner());
                session.project_list_filter = filter;
                session.project_list_query.clear();
            }
            ctx.update(move |ui| {
                let a = ui.global::<App>();
                a.set_project_filter(filter);
                a.set_project_scroll_y(0.0);
            });
            refresh_projects(ctx, &input.project_query).await?;
        }
        "project-pin" => {
            if !input.project_id.is_empty() {
                let host = ctx.app().await;
                let project = host.open_project(&input.project_id).await?;
                let current = ProjectLibraryState::from_extra(&project.extra).pinned;
                let updated = host.set_project_pinned(&input.project_id, !current).await?;
                let id = updated.id.clone();
                let pinned = ProjectLibraryState::from_extra(&updated.extra).pinned;
                ctx.update(move |ui| {
                    let a = ui.global::<App>();
                    if a.get_project_id().as_str() == id {
                        a.set_project_pinned(pinned);
                    }
                });
                refresh_projects(ctx, &input.project_query).await?;
            }
        }
        "project-archive" => {
            if !input.project_id.is_empty() {
                let host = ctx.app().await;
                let project = host.open_project(&input.project_id).await?;
                let current = ProjectLibraryState::from_extra(&project.extra).archived;
                let updated = host
                    .set_project_archived(&input.project_id, !current)
                    .await?;
                let id = updated.id.clone();
                let archived = ProjectLibraryState::from_extra(&updated.extra).archived;
                ctx.update(move |ui| {
                    let a = ui.global::<App>();
                    if a.get_project_id().as_str() == id {
                        a.set_project_archived(archived);
                    }
                });
                refresh_projects(ctx, &input.project_query).await?;
            }
        }
        "rename-project-dialog" => {
            if !input.project_id.is_empty() {
                let project = ctx.app().await.open_project(&input.project_id).await?;
                let id = project.id.clone();
                let name = project.name;
                ctx.update(move |ui| {
                    let a = ui.global::<App>();
                    if a.get_project_id().as_str() == id {
                        a.set_error("".into());
                        a.set_rename_draft(name.into());
                        a.set_modal_title("重命名项目".into());
                        a.set_modal_message("".into());
                        a.set_modal(modal::RENAME_PROJECT.into());
                    }
                });
            }
        }
        "rename-project" => {
            if !input.project_id.is_empty() {
                let updated = ctx
                    .app()
                    .await
                    .rename_project(&input.project_id, &input.rename_draft)
                    .await?;
                let id = updated.id.clone();
                let name = updated.name;
                ctx.update(move |ui| {
                    let a = ui.global::<App>();
                    a.set_modal("".into());
                    a.set_error("".into());
                    if a.get_project_id().as_str() == id {
                        a.set_project_name(name.into());
                    }
                });
                refresh_projects(ctx, &input.project_query).await?;
            }
        }
        "project-reference" => follow_project_reference(ctx, input).await?,
        "browse" => browse_game(ctx).await?,
        "project" => select_project(ctx, input).await?,
        "refresh-project" => refresh_project(ctx, &input.project_id, false).await?,
        "logs" => crate::log_ui::refresh(ctx, &input.project_id).await?,
        "tab" => switch_project_tab(ctx, input).await?,
        "navigate" => navigate(ctx, input).await?,
        "project-selection" => select_projects(ctx, input),
        "toggle-project" => {
            {
                let mut state = ctx.session.lock().unwrap_or_else(|e| e.into_inner());
                if !state.project_selection.remove(&input.argument) {
                    state.project_selection.insert(input.argument.clone());
                }
            }
            refresh_projects(ctx, &input.project_query).await?;
        }
        "remove-dialog" => {
            ctx.update(|ui| ui.global::<App>().set_delete_files(false));
            show_dialog(
                ctx,
                modal::REMOVE,
                "移除游戏项目",
                "默认只从列表移除。保留的数据可在重新添加相同游戏目录后继续使用。".into(),
            );
        }
        "remove" => remove_projects(ctx, input).await?,
        "adapt-dialog" => show_adaptation_dialog(ctx, input).await?,
        "patch-repair-dialog" => show_patch_repair_dialog(ctx, input).await?,
        "adapt-cancel" => {
            if let Ok(updates) = settings_ui::adaptation_budget_updates(input) {
                ctx.app()
                    .await
                    .save_project_settings(&input.project_id, updates)
                    .await?;
            }
        }
        "toggle-auto-install" => {
            let enabled = ctx
                .app()
                .await
                .set_auto_install_after_adaptation(
                    &input.project_id,
                    !input.auto_install_after_adapt,
                )
                .await?;
            let id = input.project_id.clone();
            ctx.update(move |ui| {
                let app = ui.global::<App>();
                if app.get_project_id().as_str() == id {
                    app.set_auto_install_after_adapt(enabled);
                }
            });
        }
        "review" => review_engine(ctx, input).await?,
        "cancel-preview-translation" => {
            ctx.app()
                .await
                .cancel_preview_translation(&input.project_id)
                .await
        }
        "cancel-review" => ctx.app().await.cancel_review(&input.project_id),
        "cancel" => {
            ctx.app().await.cancel(&input.project_id).await;
        }
        "patch-dialog" => show_dialog(ctx, modal::PATCH, "生成翻译补丁", String::new()),
        "generate-patch" => {
            if !crate::workbench_ui::flush_editor(ctx, input).await? {
                return Ok(true);
            }
            let ids = if input.patch_scope == PATCH_SCOPE_SELECTED {
                Some(
                    crate::workbench_ui::ensure_selection(ctx, &input.project_id)
                        .await?
                        .to_vec(),
                )
            } else {
                None
            };
            ctx.app()
                .await
                .generate_patch(
                    &input.project_id,
                    ids,
                    input.patch_scope == PATCH_SCOPE_REVIEWED,
                )
                .await?;
            refresh_patch(ctx, &input.project_id).await?;
            ctx.update(|ui| ui.global::<App>().set_tab(project_tab::PATCH));
        }
        "rebuild-install-patch" => {
            if !crate::workbench_ui::flush_editor(ctx, input).await? {
                return Ok(true);
            }
            let result = ctx
                .app()
                .await
                .rebuild_and_install_patch(&input.project_id)
                .await;
            refresh_patch(ctx, &input.project_id).await?;
            crate::launch_ui::refresh(ctx, &input.project_id, false).await?;
            match result {
                Ok(_) => {}
                Err(CoreError::ModifiedInstalledFiles(paths)) => {
                    show_dialog(
                        ctx,
                        modal::INSTALL_OVERWRITE,
                        "已安装文件有改动",
                        format!(
                            "新补丁已生成，但以下已安装文件在运行游戏后发生改动（如游戏保存配置）：\n{}\n\n原版备份（.bak）仍完好。是否覆盖这些改动并安装新补丁？（原版备份不会被覆盖）",
                            paths.join("\n")
                        ),
                    );
                }
                Err(error) => return Err(error),
            }
        }
        "restore-dialog" => show_dialog(
            ctx,
            modal::RESTORE,
            "恢复原版",
            "请关闭游戏及补丁启动器。程序会核对原文件哈希，恢复原文件并移除工具添加的补丁文件。"
                .into(),
        ),
        "install" => match ctx
            .app()
            .await
            .install_latest_patch(&input.project_id, Some(input.patch_path.as_ref()))
            .await
        {
            Ok(()) => {
                refresh_patch(ctx, &input.project_id).await?;
                crate::launch_ui::refresh(ctx, &input.project_id, false).await?;
            }
            Err(CoreError::ModifiedInstalledFiles(paths)) => {
                show_dialog(
                    ctx,
                    modal::INSTALL_OVERWRITE,
                    "已安装文件有改动",
                    format!(
                        "以下已安装文件在运行游戏后发生改动（如游戏保存配置）：\n{}\n\n原版备份（.bak）仍完好。是否覆盖这些改动并安装新补丁？（原版备份不会被覆盖）",
                        paths.join("\n")
                    ),
                );
            }
            Err(error) => return Err(error),
        },
        "install-overwrite" => {
            ctx.app()
                .await
                .install_latest_patch_overwriting_modified(
                    &input.project_id,
                    Some(input.patch_path.as_ref()),
                )
                .await?;
            refresh_patch(ctx, &input.project_id).await?;
            crate::launch_ui::refresh(ctx, &input.project_id, false).await?;
        }
        "restore" => match ctx.app().await.restore_game(&input.project_id).await {
            Ok(()) => {
                refresh_patch(ctx, &input.project_id).await?;
                crate::launch_ui::refresh(ctx, &input.project_id, false).await?;
            }
            Err(CoreError::RestoreConflicts { conflicts, .. }) => {
                refresh_patch(ctx, &input.project_id).await?;
                crate::launch_ui::refresh(ctx, &input.project_id, false).await?;
                show_dialog(
                    ctx,
                    modal::RESTORE_OVERWRITE,
                    "部分文件安装后有改动",
                    format!(
                        "以下文件在安装补丁后被游戏（如保存配置）或其他程序修改，未自动覆盖：\n{}\n\n确认后程序会先核对原版备份（.bak）哈希，校验通过后再用原版备份覆盖恢复（补丁新增文件将被移除）。是否放弃这些改动并恢复原版？",
                        conflicts.join("\n")
                    ),
                );
            }
            Err(error) => return Err(error),
        },
        "restore-overwrite" => {
            ctx.app()
                .await
                .restore_game_overwriting_modified(&input.project_id)
                .await?;
            refresh_patch(ctx, &input.project_id).await?;
            crate::launch_ui::refresh(ctx, &input.project_id, false).await?;
        }
        "cleanup-dialog" => preview_cleanup(ctx, input).await?,
        "cleanup" => clean_project(ctx, input).await?,
        "runtime" => record_runtime_feedback(ctx, input).await?,
        "patch-texts" | "patch-texts-page" => {
            show_patch_texts(ctx, input, action == "patch-texts").await?
        }
        "directory-dialog" => show_dialog(ctx, modal::DIRECTORY, "更换数据保存位置", String::new()),
        "browse-data" => {
            if let Some(path) = tokio::task::spawn_blocking(|| {
                rfd::FileDialog::new()
                    .set_title("选择数据保存目录")
                    .pick_folder()
            })
            .await?
            {
                ctx.update(move |ui| {
                    ui.global::<App>()
                        .set_new_directory(path.display().to_string().into())
                });
            }
        }
        "switch-directory" => switch_directory(ctx, input).await?,
        "open" => open_project_target(ctx, input).await?,
        _ => return Ok(false),
    }
    Ok(true)
}

async fn preview_cleanup(ctx: &Context, input: &UiInput) -> Result<(), CoreError> {
    if !crate::workbench_ui::flush_editor(ctx, input).await? {
        return Ok(());
    }
    let id = input.project_id.clone();
    ctx.update(move |ui| {
        let a = ui.global::<App>();
        if a.get_project_id().as_str() != id {
            return;
        }
        a.set_error("".into());
        a.set_cleanup_project_id(id.into());
        a.set_cleanup_loading(true);
        a.set_cleanup_items(ModelRc::default());
        a.set_cleanup_patch("".into());
        a.set_modal_title("清理项目文件".into());
        a.set_modal_message(
            "按类别选择要清理的文件。项目记录、提取文本、译文、校对数据和安装记录始终保留。".into(),
        );
        a.set_modal(modal::CLEANUP.into());
    });
    let preview = ctx
        .app()
        .await
        .preview_material_cleanup(&input.project_id)
        .await;
    let id = input.project_id.clone();
    let preview = match preview {
        Ok(preview) => preview,
        Err(error) => {
            ctx.update(move |ui| {
                let a = ui.global::<App>();
                if a.get_cleanup_project_id().as_str() == id {
                    a.set_cleanup_loading(false);
                }
            });
            return Err(error);
        }
    };
    let rows = preview
        .items
        .into_iter()
        .map(|item| crate::view::CleanupRow {
            id: item.category.id().into(),
            title: item.category.title().into(),
            description: item.category.description().into(),
            size: FileSize(item.bytes).to_string().into(),
            selected: true,
        })
        .collect::<Vec<_>>();
    ctx.update(move |ui| {
        let a = ui.global::<App>();
        if a.get_project_id().as_str() != id || a.get_modal() != modal::CLEANUP {
            return;
        }
        let patch = preview
            .retained_patch
            .map(|path| path.display().to_string());
        a.set_modal_message(
            format!(
                "项目记录、提取文本、译文、校对数据和安装记录始终保留。\n{}",
                patch
                    .as_ref()
                    .map(|_| "保留“补丁与验证”中的当前补丁及其译文快照、运行验证记录。".to_owned())
                    .unwrap_or_else(|| "未找到当前补丁，补丁目录将全部保留。".into())
            )
            .into(),
        );
        a.set_cleanup_patch(patch.unwrap_or_default().into());
        a.set_cleanup_items(std::rc::Rc::new(slint::VecModel::from(rows)).into());
        a.set_cleanup_loading(false);
    });

    Ok(())
}

async fn clean_project(ctx: &Context, input: &UiInput) -> Result<(), CoreError> {
    if input.cleanup_project_id != input.project_id {
        return Err(CoreError::InvalidData(
            "当前项目已变化，请重新打开清理窗口。".into(),
        ));
    }
    let bytes = ctx
        .app()
        .await
        .cleanup_materials(
            &input.project_id,
            &input.cleanup_categories,
            input.cleanup_patch.as_deref(),
        )
        .await?;
    let host = ctx.app().await;
    let _ = host
        .log(
            &input.project_id,
            &format!("已清理所选项目文件，共 {}。", FileSize(bytes)),
        )
        .await;
    refresh_project(ctx, &input.project_id, false).await?;
    crate::log_ui::refresh(ctx, &input.project_id).await?;

    Ok(())
}

async fn show_patch_texts(ctx: &Context, input: &UiInput, opening: bool) -> Result<(), CoreError> {
    let offset = if opening {
        0
    } else {
        input.argument.parse::<usize>().unwrap_or(0)
    };
    let id = input.project_id.clone();
    let opening_id = id.clone();
    let revision = input.view_revision;
    let opening_generation = ctx.generation.clone();
    ctx.update(move |ui| {
        let app = ui.global::<App>();
        if opening_generation.load(Ordering::SeqCst) != revision
            || app.get_project_id().as_str() != opening_id
        {
            return;
        }
        if opening {
            app.set_patch_text_total(0);
        }
        app.set_patch_text_offset(offset as i32);
        app.set_patch_text_loading(true);
        app.set_modal_message("".into());
        app.set_error("".into());
        app.set_modal(modal::PATCH_TEXTS.into());
    });
    let host = ctx.app().await;
    let result = host
        .latest_patch_texts(&input.project_id, offset)
        .await
        .and_then(|page| {
            let text = serde_json::to_string_pretty(&page.texts)
                .map_err(|e| CoreError::InvalidData(e.to_string()))?;
            Ok((text, page.total))
        });
    let generation = ctx.generation.clone();
    ctx.update(move |ui| {
        let a = ui.global::<App>();
        if generation.load(Ordering::SeqCst) != revision
            || a.get_project_id().as_str() != id
            || a.get_modal().as_str() != modal::PATCH_TEXTS
            || a.get_patch_text_offset() != offset as i32
        {
            return;
        }
        a.set_patch_text_loading(false);
        match result {
            Ok((text, total)) => {
                a.set_modal_message(text.into());
                a.set_patch_text_total(total.min(i32::MAX as usize) as i32);
            }
            Err(error) => a.set_error(error.to_string().into()),
        }
    });

    Ok(())
}
