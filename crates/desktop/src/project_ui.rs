use crate::{
    Context, OPEN_COMMAND, REPOSITORY_URL, TASK_STOP_POLL_INTERVAL, TASK_STOP_TIMEOUT, UiInput,
    refresh_projects, settings_ui, show_dialog,
    ui_contract::{modal, page, page_arg, patch_install, project_filter, project_tab},
    view::App,
};
use gamel10n_core::{
    CoreError, PatchInstallState, PatchTranslationDiff, ProjectLibraryState,
    engine_tasks::{AdaptationObjective, RecognitionMode, RepairIssue},
    logs::LOGS_DIR,
    patching::{PAYLOAD_DIRECTORY, TEST_STATUS_FAILED, TEST_STATUS_PASSED},
    settings::project_settings_keys,
    task_op::{self, locks_editor},
};
use serde_json::Value;
use slint::{ComponentHandle, Model, ModelRc, SharedString};
use std::{future::Future, path::PathBuf, pin::Pin, sync::atomic::Ordering};

const BYTES_PER_KIB: f64 = 1024.0;
const OBJECTIVE_RECOGNIZE: i32 = 0;
const OBJECTIVE_REPAIR: i32 = 1;
const OBJECTIVE_EXPAND: i32 = 2;
const REPAIR_ISSUE_CRASH: i32 = 0;
const REPAIR_ISSUE_FONT: i32 = 1;
const REPAIR_ISSUE_PATCH_NOT_APPLIED: i32 = 2;
const REPAIR_ISSUE_OTHER: i32 = 3;
const REPAIR_LAUNCH_UNSPECIFIED: i32 = 0;
const REPAIR_LAUNCH_APP: i32 = 1;
const REPAIR_LAUNCH_MANUAL_DIRECT: i32 = 2;
const REPAIR_LAUNCH_MANUAL_LE: i32 = 3;
const REPAIR_LAUNCH_MANUAL_OTHER: i32 = 4;

fn repair_launch_choice_code(choice: gamel10n_core::launch::RepairLaunchChoice) -> i32 {
    use gamel10n_core::launch::RepairLaunchChoice;
    match choice {
        RepairLaunchChoice::Unspecified => REPAIR_LAUNCH_UNSPECIFIED,
        RepairLaunchChoice::AppLaunch => REPAIR_LAUNCH_APP,
        RepairLaunchChoice::ManualDirect => REPAIR_LAUNCH_MANUAL_DIRECT,
        RepairLaunchChoice::ManualLocaleEmulator => REPAIR_LAUNCH_MANUAL_LE,
        RepairLaunchChoice::ManualOther => REPAIR_LAUNCH_MANUAL_OTHER,
    }
}
const PATCH_SCOPE_SELECTED: i32 = 1;
const PATCH_SCOPE_REVIEWED: i32 = 2;
const GOAL_RECOGNIZE: &str = task_op::RECOGNIZE;
const GOAL_REPAIR: &str = task_op::REPAIR;
const GOAL_EXPAND_COVERAGE: &str = "expandCoverage";

fn file_size(bytes: u64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= BYTES_PER_KIB && unit < units.len() - 1 {
        value /= BYTES_PER_KIB;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.2} {}", units[unit])
    }
}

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
    if action == "resume-adaptation" {
        Box::pin(async move {
            ctx.app().await.resume_adaptation(&input.project_id).await?;
            Ok(true)
        })
    } else if action == "adaptation-answer" {
        Box::pin(async move {
            let note = input.adaptation_answer.trim();
            let mut answer = note.to_owned();
            if input.adaptation_question_type == "single"
                || input.adaptation_question_type == "multiple"
            {
                if input.adaptation_question_required
                    && input.adaptation_question_options.is_empty()
                {
                    return Err(CoreError::InvalidData(
                        if input.adaptation_question_type == "single" {
                            "请选择一个选项后再继续。"
                        } else {
                            "至少选择一个选项后再继续。"
                        }
                        .into(),
                    ));
                }
                let mut lines = vec![format!(
                    "针对“{}”的回答：",
                    input.adaptation_question_prompt.trim()
                )];
                if input.adaptation_question_options.is_empty() {
                    lines.push("- 未选择任何选项".into());
                } else {
                    lines.extend(
                        input
                            .adaptation_question_options
                            .iter()
                            .map(|(_, label)| format!("- {label}")),
                    );
                }
                if !note.is_empty() {
                    lines.push(format!("补充说明：{note}"));
                }
                answer = lines.join("\n");
            } else if answer.is_empty() && input.adaptation_question_required {
                return Err(CoreError::InvalidData("请先填写补充信息。".into()));
            } else if answer.is_empty() {
                answer = "用户未补充其他信息。".into();
            }
            ctx.update(|ui| ui.global::<App>().set_adaptation_answer("".into()));
            ctx.app()
                .await
                .resume_adaptation_with_instruction(&input.project_id, Some(answer))
                .await?;
            Ok(true)
        })
    } else if action == "adaptation-option" {
        Box::pin(async move {
            let id = input.argument.trim().to_owned();
            if id.is_empty() {
                return Ok(true);
            }
            ctx.update(move |ui| {
                let app = ui.global::<App>();
                let mut options: Vec<_> = app.get_adaptation_question_options().iter().collect();
                if app.get_adaptation_question_type() == "single" {
                    for option in &mut options {
                        option.selected = option.id == id;
                    }
                }
                app.set_adaptation_question_options(ModelRc::new(slint::VecModel::from(options)));
            });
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

async fn adapt(ctx: &Context, input: &UiInput) -> Result<bool, CoreError> {
    let app = ctx.app().await;
    let project = app.open_project(&input.project_id).await?;
    let reopen = || {
        let modal = if input.argument == modal::PATCH_REPAIR {
            modal::PATCH_REPAIR
        } else {
            modal::ADAPT
        };
        let id = input.project_id.clone();
        let context = ctx.clone();
        ctx.update(move |ui| {
            let app = ui.global::<App>();
            if app.get_project_id().as_str() == id && context.is_requested_project(&id) {
                app.set_modal(modal.into());
            }
        });
    };
    if !confirm_game_directory(project.game_directory).await? {
        reopen();
        return Ok(true);
    }
    let (goal, objective) = match input.adaptation_objective {
        OBJECTIVE_RECOGNIZE => (GOAL_RECOGNIZE, AdaptationObjective::Develop),
        OBJECTIVE_REPAIR => (GOAL_REPAIR, AdaptationObjective::Repair),
        OBJECTIVE_EXPAND => (GOAL_EXPAND_COVERAGE, AdaptationObjective::ExpandCoverage),
        _ => return Err(CoreError::InvalidData("请选择本次适配目标。".into())),
    };
    let saved = async {
        let mut updates = settings_ui::adaptation_budget_updates(input)?;
        updates[project_settings_keys::RECOGNITION_GOAL] = goal.into();
        app.save_project_settings(&input.project_id, updates).await
    }
    .await;
    if let Err(error) = saved {
        reopen();
        return Err(error);
    }
    if objective == AdaptationObjective::Develop {
        let mode = if input.force_intelligent {
            RecognitionMode::Intelligent
        } else {
            RecognitionMode::Automatic
        };
        app.recognize_with_mode(&input.project_id, input.instruction.clone(), mode)
            .await?;
    } else {
        let repair_issue =
            (objective == AdaptationObjective::Repair).then_some(match input.repair_issue {
                REPAIR_ISSUE_CRASH => RepairIssue::Crash,
                REPAIR_ISSUE_FONT => RepairIssue::Font,
                REPAIR_ISSUE_PATCH_NOT_APPLIED => RepairIssue::PatchNotApplied,
                _ => RepairIssue::Other,
            });
        let from_patch = input.argument == modal::PATCH_REPAIR;
        let mut glyph_feedback = gamel10n_core::engine_tasks::FontGlyphFeedback::default();
        let mut instruction = input.instruction.trim().to_owned();
        if let Some(issue) = repair_issue
            && (issue != RepairIssue::Other || !instruction.is_empty())
        {
            if issue == RepairIssue::Font {
                let font = crate::font_feedback_ui::capture_submission(ctx, &input.project_id);
                let missing = font
                    .symptoms
                    .iter()
                    .any(|s| matches!(s.as_str(), "missing" | "placeholder"));
                if missing
                    || font.symptoms.is_empty()
                    || font
                        .symptoms
                        .iter()
                        .any(|s| matches!(s.as_str(), "thin-some" | "small-some"))
                {
                    use gamel10n_core::engine_tasks::GlyphSymptom;
                    glyph_feedback.symptom = if missing {
                        GlyphSymptom::Missing
                    } else if font.symptoms.is_empty() {
                        GlyphSymptom::Unspecified
                    } else {
                        GlyphSymptom::Visible
                    };
                    for item in &font.selected_chars {
                        glyph_feedback
                            .characters
                            .entry(item.unit_id.clone())
                            .or_default()
                            .push(item.ch);
                    }
                }
                instruction = crate::font_feedback_ui::format_font_instruction(
                    from_patch,
                    input.feedback_manual_latest,
                    &font.symptoms,
                    &font.selected_chars,
                    &instruction,
                );
            } else {
                let stage = input
                    .crash_stage
                    .as_deref()
                    .filter(|_| issue == RepairIssue::Crash);
                if from_patch || stage.is_some() {
                    let category = match issue {
                        RepairIssue::Crash => "游戏崩溃",
                        RepairIssue::Font => "字体显示异常",
                        RepairIssue::PatchNotApplied => "补丁没效果",
                        RepairIssue::Other => "其他",
                    };
                    let summary = stage.map_or_else(
                        || category.to_owned(),
                        |when| format!("{category}（{when}）"),
                    );
                    if instruction.is_empty() {
                        instruction = summary;
                    } else {
                        instruction = format!("{summary}\n{instruction}");
                    }
                    if from_patch && input.feedback_manual_latest {
                        instruction.push_str("\n手动试用的是最新生成的补丁。");
                    }
                }
            }
        }
        if from_patch {
            let feedback = app
                .record_patch_feedback(
                    &input.project_id,
                    input.feedback_patch.as_ref(),
                    TEST_STATUS_FAILED,
                    &instruction,
                )
                .await;
            let feedback = match feedback {
                Ok(feedback) => feedback,
                Err(error) => {
                    reopen();
                    return Err(error);
                }
            };
            *ctx.catalog.lock().unwrap_or_else(|e| e.into_inner()) = None;
            refresh_patch(ctx, &input.project_id).await?;
            let id = input.project_id.clone();
            ctx.update(move |ui| {
                let app = ui.global::<App>();
                if app.get_project_id().as_str() == id {
                    app.set_error("".into());
                    app.set_status(feedback.message.into());
                }
            });
            if !feedback.can_repair_current {
                return Ok(true);
            }
        }
        let mut launch_choice = match input.repair_launch_choice {
            1 => gamel10n_core::launch::RepairLaunchChoice::AppLaunch,
            2 => gamel10n_core::launch::RepairLaunchChoice::ManualDirect,
            3 => gamel10n_core::launch::RepairLaunchChoice::ManualLocaleEmulator,
            4 => gamel10n_core::launch::RepairLaunchChoice::ManualOther,
            _ => gamel10n_core::launch::RepairLaunchChoice::Unspecified,
        };
        if from_patch
            && input.feedback_manual_latest
            && launch_choice == gamel10n_core::launch::RepairLaunchChoice::AppLaunch
        {
            launch_choice = gamel10n_core::launch::RepairLaunchChoice::Unspecified;
        }
        app.adapt_with_repair_feedback(
            &input.project_id,
            instruction,
            Some(objective),
            repair_issue,
            glyph_feedback,
            launch_choice,
        )
        .await?;
    }
    Ok(true)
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
        "browse" => browse_game(ctx, input.argument == "app").await?,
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

fn open_project_link(input: &UiInput) -> Result<(), CoreError> {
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

async fn follow_project_reference(ctx: &Context, input: &UiInput) -> Result<(), CoreError> {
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

async fn browse_game(ctx: &Context, app_bundle: bool) -> Result<(), CoreError> {
    let folder = tokio::task::spawn_blocking(move || {
        let dialog = rfd::FileDialog::new();
        if app_bundle {
            return dialog
                .set_title("选择游戏应用（.app）")
                .add_filter("macOS 应用", &["app"])
                .pick_file();
        }
        dialog.set_title("选择游戏安装目录").pick_folder()
    })
    .await?;
    if let Some(folder) = folder {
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

async fn select_project(ctx: &Context, input: &UiInput) -> Result<(), CoreError> {
    crate::workbench_ui::capture_view(ctx, input);
    let current = crate::workbench_ui::flush_editor(ctx, input).await?;
    let id = input.argument.clone();
    let workbench_view = crate::workbench_ui::saved_view(ctx, &id);
    let requested = id.clone();
    if ctx
        .session
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .requested_project
        != id
    {
        return Ok(());
    }
    let session = ctx.session.clone();
    let generation = ctx.edit_generation.clone();
    let revision = input.editor_revision;
    ctx.update(move |ui| {
        let a = ui.global::<App>();
        let mut session = session.lock().unwrap_or_else(|e| e.into_inner());
        if session.requested_project != requested {
            return;
        }
        if generation.load(Ordering::SeqCst) != revision || a.get_editor_dirty() {
            session.requested_project = a.get_project_id().into();
            return;
        }
        drop(session);
        a.set_project_path("".into());
        a.set_project_files_path("".into());
        a.set_project_pinned(false);
        a.set_project_archived(false);
        a.set_project_completed(false);
        a.set_patch_path("".into());
        a.set_only_patch_failure(false);
        a.set_patch_failure_unit_ids(Default::default());
        a.set_patch_install_state(patch_install::NOT_INSTALLED);
        a.set_patch_install_summary("".into());
        a.set_patch_latest_not_installed(false);
        a.set_patch_adapter_rebuild_needed(false);
        a.set_patch_installed_adapter_outdated(false);
        a.set_patch_pending_changes(0);
        a.set_patch_diff_against_installed(false);
        a.set_patch_diff_summary("".into());
        a.set_patch_diff_invalid(0);
        if a.get_project_id().as_str() != requested {
            a.set_instruction("".into());
            a.set_counts("".into());
        }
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
        a.set_project_id(requested.into());
        a.set_page(page::PROJECT);
        a.set_error("".into());
        a.set_log_text("".into());
        a.set_progress(0.0);
        a.set_task_message("".into());
        a.set_task_operation("".into());
        a.set_task_rate("".into());
        a.set_task_api_summary("".into());
        a.set_task_provider_progress("".into());
        a.set_task_usage(Default::default());
        a.set_source_materials_cleared(false);
        a.set_can_resume_adaptation(false);
        a.set_has_review_evidence(false);
        a.set_translation_preview(false);
        a.set_preview_translation_running(false);
        a.set_preview_translation_rate("".into());
        a.set_preview_provider_progress("".into());
        a.set_preview_translation_resumable(false);
        a.set_has_preview_translated(false);
        a.set_auto_install_after_adapt(false);
        crate::recognition_ui::clear(&a);
        crate::terminology_ui::apply_state(&a, None);
        crate::workbench_ui::restore_view(&a, &workbench_view);
        a.set_texts(ModelRc::default());
        a.set_selected_texts(0);
        a.set_activity("正在读取保存的项目状态…".into());
    });
    if !current {
        return Ok(());
    }
    refresh_project(ctx, &id, true).await?;
    if ctx
        .session
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .requested_project
        == id
    {
        ctx.app().await.remember_project(&id).await?;
    }

    Ok(())
}

async fn switch_project_tab(ctx: &Context, input: &UiInput) -> Result<(), CoreError> {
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

async fn navigate(ctx: &Context, input: &UiInput) -> Result<(), CoreError> {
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

fn select_projects(ctx: &Context, input: &UiInput) {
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

async fn remove_projects(ctx: &Context, input: &UiInput) -> Result<(), CoreError> {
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

async fn show_adaptation_dialog(ctx: &Context, input: &UiInput) -> Result<(), CoreError> {
    settings_ui::refresh(ctx, Some(&input.project_id)).await?;
    let host = ctx.app().await;
    let project = host.open_project(&input.project_id).await?;
    let goal = match project.next_recognition_goal() {
        Some(GOAL_RECOGNIZE) => OBJECTIVE_RECOGNIZE,
        Some(GOAL_REPAIR) => OBJECTIVE_REPAIR,
        Some(GOAL_EXPAND_COVERAGE) => OBJECTIVE_EXPAND,
        _ => match host.recognition_objective(&input.project_id).await? {
            AdaptationObjective::Develop => OBJECTIVE_RECOGNIZE,
            AdaptationObjective::Repair => OBJECTIVE_REPAIR,
            AdaptationObjective::ExpandCoverage => OBJECTIVE_EXPAND,
        },
    };
    let issue = project
        .extra
        .get("repairIssue")
        .and_then(|v| serde_json::from_value::<RepairIssue>(v.clone()).ok());
    let launch_defaults = host.repair_launch_defaults(&input.project_id, None).await;
    let id = input.project_id.clone();
    let context = ctx.clone();
    let font_reset = crate::font_feedback_ui::reset_session_state(ctx, &id, "");
    ctx.update(move |ui| {
        let app = ui.global::<App>();
        if app.get_page() != page::PROJECT
            || app.get_project_id().as_str() != id
            || !context.is_requested_project(&id)
        {
            return;
        }
        app.set_force_intelligent(false);
        app.set_crash_stage(0);
        app.set_repair_launch_app_label(launch_defaults.app_launch_label.into());
        app.set_repair_launch_choice(repair_launch_choice_code(launch_defaults.default_choice));
        app.set_repair_issue(match issue {
            Some(RepairIssue::Crash) => REPAIR_ISSUE_CRASH,
            Some(RepairIssue::Font) => REPAIR_ISSUE_FONT,
            Some(RepairIssue::PatchNotApplied) => REPAIR_ISSUE_PATCH_NOT_APPLIED,
            _ => REPAIR_ISSUE_OTHER,
        });
        crate::font_feedback_ui::apply_reset_view(&app, &font_reset);
        app.invoke_select_adaptation_objective(goal);
        app.set_modal_title("识别与适配".into());
        app.set_modal_message("".into());
        app.set_modal(modal::ADAPT.into());
    });
    if goal == OBJECTIVE_REPAIR && issue == Some(RepairIssue::Font) {
        crate::font_feedback_ui::load_samples(
            ctx,
            &input.project_id,
            None,
            (!input.editor_id.is_empty()).then_some(input.editor_id.as_str()),
            "",
            0,
            false,
        )
        .await?;
    }

    Ok(())
}

async fn review_engine(ctx: &Context, input: &UiInput) -> Result<(), CoreError> {
    let host = ctx.app().await;
    if let Err(error) = host.review_engine(&input.project_id).await {
        let message = error.to_string();
        let state = host.review_state(&input.project_id);
        if !state.is_some_and(|state| {
            state.message == message
                || (state.succeeded.is_none()
                    && matches!(
                        error,
                        CoreError::Engine(gamel10n_engines::EngineError::Cancelled)
                    ))
        }) {
            let _ = host.log_error(&input.project_id, &error).await;
            let id = input.project_id.clone();
            ctx.update(move |ui| {
                let app = ui.global::<App>();
                if app.get_project_id().as_str() == id && !app.get_review_running() {
                    app.set_review_message(message.into());
                }
            });
        }
    }

    Ok(())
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
            size: file_size(item.bytes).into(),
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
            &format!("已清理所选项目文件，共 {}。", file_size(bytes)),
        )
        .await;
    refresh_project(ctx, &input.project_id, false).await?;
    crate::log_ui::refresh(ctx, &input.project_id).await?;

    Ok(())
}

async fn record_runtime_feedback(ctx: &Context, input: &UiInput) -> Result<(), CoreError> {
    let host = ctx.app().await;
    let feedback = host
        .record_patch_feedback(
            &input.project_id,
            std::path::Path::new(&input.patch_path),
            &input.argument,
            &input.runtime_note,
        )
        .await?;
    *ctx.catalog
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = None;
    refresh_patch(ctx, &input.project_id).await?;
    let message = feedback.message;
    ctx.update(move |ui| ui.global::<App>().set_status(message.into()));
    if input.argument == TEST_STATUS_PASSED {
        let project = host.open_project(&input.project_id).await?;
        let cleared = project
            .extra
            .get("materialsCleanup")
            .is_some_and(|value| value["sourceResourcesCleared"] == true);
        if !cleared
            && let Ok(page) = host
                .workbench_page(
                    &input.project_id,
                    &gamel10n_core::workbench::WorkbenchFilter::default(),
                    0,
                    1,
                )
                .await
            && page.summary.total > 0
            && page.summary.translated < page.summary.total
        {
            let remaining = page.summary.total - page.summary.translated;
            show_dialog(
                ctx,
                modal::FULL_TRANSLATE_PROMPT,
                "补丁效果已确认正常",
                format!(
                    "当前还有 {remaining} 条文本尚未翻译（已译 {} / {} 条）。\n是否立即开始全量翻译，并在完成后自动生成和安装全量补丁？（安装前请关闭游戏）",
                    page.summary.translated, page.summary.total
                ),
            );
        }
    }

    Ok(())
}

async fn show_patch_repair_dialog(ctx: &Context, input: &UiInput) -> Result<(), CoreError> {
    settings_ui::refresh(ctx, Some(&input.project_id)).await?;
    let installed = ctx
        .app()
        .await
        .installed_feedback_patch(&input.project_id)
        .await?;
    let launch_defaults = ctx
        .app()
        .await
        .repair_launch_defaults(
            &input.project_id,
            installed.as_ref().map(|patch| patch.patch_directory.as_path()),
        )
        .await;
    let notes = input.runtime_note.clone();
    let built = input.patch_path.clone();
    let installed_path = installed
        .map(|patch| patch.patch_directory.display().to_string())
        .unwrap_or_default();
    let initial_patch = if !installed_path.is_empty() {
        installed_path.clone()
    } else {
        built.clone()
    };
    let id = input.project_id.clone();
    let context = ctx.clone();
    let font_reset = crate::font_feedback_ui::reset_session_state(ctx, &id, &initial_patch);
    ctx.update(move |ui| {
        let app = ui.global::<App>();
        if app.get_page() != page::PROJECT
            || app.get_project_id().as_str() != id
            || !context.is_requested_project(&id)
        {
            return;
        }
        app.invoke_select_adaptation_objective(OBJECTIVE_REPAIR);
        app.set_feedback_installed_path(installed_path.into());
        app.set_feedback_built_path(built.into());
        app.set_feedback_build_choice(0);
        app.set_repair_issue(REPAIR_ISSUE_OTHER);
        app.set_crash_stage(0);
        app.set_repair_launch_app_label(launch_defaults.app_launch_label.into());
        app.set_repair_launch_choice(repair_launch_choice_code(launch_defaults.default_choice));
        crate::font_feedback_ui::apply_reset_view(&app, &font_reset);
        app.set_instruction(notes.into());
        app.set_error("".into());
        app.set_modal_title("反馈补丁问题".into());
        app.set_modal_message("".into());
        app.set_modal(modal::PATCH_REPAIR.into());
    });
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

async fn switch_directory(ctx: &Context, input: &UiInput) -> Result<(), CoreError> {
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
        crate::terminology_ui::apply_state(&a, None);
        a.invoke_action("projects".into(), "".into());
    });
    settings_ui::refresh(ctx, None).await?;

    Ok(())
}

async fn open_project_target(ctx: &Context, input: &UiInput) -> Result<(), CoreError> {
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

pub async fn refresh_project(ctx: &Context, id: &str, opening: bool) -> Result<(), CoreError> {
    if id.is_empty() || !ctx.is_requested_project(id) {
        return Ok(());
    }
    let host = ctx.app().await;
    let snapshot = host.project_snapshot(id).await?;
    let project_files_path = host.project_directory(id)?.display().to_string();
    let preview = snapshot.translation_preview;
    let preview_run = snapshot.preview_translation;
    let preview_resumable = snapshot.preview_translation_resumable;
    let has_preview_translated = snapshot.has_preview_translated;
    let auto_install_after_adapt = snapshot.auto_install_after_adapt;
    let live_translation = snapshot.translation_progress;

    let project = snapshot.project;
    let state = snapshot.task;
    crate::log_ui::refresh(ctx, id).await?;
    if !ctx.is_requested_project(id) {
        return Ok(());
    }
    let api_summary = host.task_api_summary(id).await?;
    let progress = snapshot.progress;
    let adaptation = snapshot.adaptation;
    let review = snapshot.review;
    let recognition = crate::recognition_ui::RecognitionView::new(
        &project.extra,
        state.as_ref(),
        &progress,
        &adaptation,
    );
    let recognition_failed = recognition.has_failure();
    // Restore the persisted selection when the workbench or a selection action first needs it.
    let selected_count = {
        let mut session = ctx.session.lock().unwrap_or_else(|e| e.into_inner());
        if opening {
            session.text_selection.clear();
        }
        session.text_selection.get(id).map_or(0, |ids| ids.len())
    };
    let selected_id = id.to_owned();
    crate::launch_ui::refresh(ctx, id, false).await?;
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
        let library = ProjectLibraryState::from_extra(&project.extra);
        let project_completed = library.is_completed(&project.extra);
        a.set_project_name(project.name.into());
        a.set_project_files_path(project_files_path.into());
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
            &a,
            state
                .as_ref()
                .map_or(&[], |state| state.patch_failure_unit_ids.as_slice()),
        );
        a.set_task_api_summary(api_summary.into());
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
        } else if opening || recognition_failed || state.as_ref().is_some_and(|state| state.running)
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
        recognition.apply(&a);
        a.set_can_resume_adaptation(snapshot.can_resume_adaptation);
        a.set_has_review_evidence(snapshot.can_review_engine);
        a.set_selected_texts(selected_count as i32);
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
        if let Some(state) = host.review_state(&selected_id) {
            crate::events::update_review(&a, &state);
        } else {
            a.set_review_running(false);
            a.set_review_message("".into());
            a.set_review_usage(Default::default());
        }
        crate::terminology_ui::apply_state(&a, host.terminology_state(&selected_id).as_ref());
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
        return Ok(());
    }
    if opening {
        settings_ui::refresh(ctx, Some(id)).await?;
    }
    crate::terminology_ui::sync_affected_count(ctx, id);
    refresh_patch(ctx, id).await?;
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
    let result = status.latest;
    let runtime = status.latest_runtime;
    let id = id.to_owned();
    ctx.update(move |ui| {
        let a = ui.global::<App>();
        if a.get_project_id().as_str() != id {
            return;
        }
        a.set_project_completed(project_completed);
        a.set_patch_install_state(install_state);
        a.set_patch_install_summary(install_summary.into());
        a.set_patch_latest_not_installed(latest_not_installed);
        a.set_patch_adapter_rebuild_needed(adapter_rebuild_needed);
        a.set_patch_installed_adapter_outdated(installed_adapter_outdated);
        a.set_patch_diff_against_installed(diff_against_installed);
        a.set_patch_pending_changes(pending_changes.min(i32::MAX as usize) as i32);
        a.set_patch_diff_invalid(diff_invalid.min(i32::MAX as usize) as i32);
        a.set_patch_diff_summary(diff_summary.into());
        if let Some(p) = result {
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
            runtime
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
        a.set_runtime_note(runtime.map(|r| r.notes).unwrap_or_default().into());
    });
    Ok(())
}
