//! Collects recognition goals and repair feedback and starts adaptation or review.

use super::{confirm_game_directory, refresh_patch};
use crate::{
    Context, UiInput, settings_ui, show_dialog,
    ui_contract::{modal, page},
    view::App,
};
use gamel10n_core::{
    CoreError,
    engine_tasks::{AdaptationObjective, RecognitionMode, RepairIssue},
    patching::{TEST_STATUS_FAILED, TEST_STATUS_PASSED},
    settings::project_settings_keys,
    task_op,
};
use slint::ComponentHandle;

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

const GOAL_RECOGNIZE: &str = task_op::RECOGNIZE;
const GOAL_REPAIR: &str = task_op::REPAIR;
const GOAL_EXPAND_COVERAGE: &str = "expandCoverage";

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

pub(super) async fn adapt(ctx: &Context, input: &UiInput) -> Result<bool, CoreError> {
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

pub(super) async fn show_adaptation_dialog(
    ctx: &Context,
    input: &UiInput,
) -> Result<(), CoreError> {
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

pub(super) async fn review_engine(ctx: &Context, input: &UiInput) -> Result<(), CoreError> {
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

pub(super) async fn record_runtime_feedback(
    ctx: &Context,
    input: &UiInput,
) -> Result<(), CoreError> {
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

pub(super) async fn show_patch_repair_dialog(
    ctx: &Context,
    input: &UiInput,
) -> Result<(), CoreError> {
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
            installed
                .as_ref()
                .map(|patch| patch.patch_directory.as_path()),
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
