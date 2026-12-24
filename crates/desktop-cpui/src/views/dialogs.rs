//! Modal dialog layer mirroring `crates/desktop/ui/dialogs.slint`.

use cpui::{CursorIcon, Key, Place, Sizing, Ui};

use crate::{
    app::Context,
    font_feedback_ui,
    state::{AppState, CRASH_STAGE_OPTIONS},
    ui_contract::modal,
    views::{
        ViewState, schedule_font_sample_debounce, settings,
        widgets::{
            ActionBtn, accent_tint, caption, danger_tint, help_button, icon_button, link_button,
            report_text, report_text_colored, running_progress_bar, select_index_strings,
            select_index_strs, selectable_row, token_caption,
        },
    },
};

const API_PROTOCOLS: [&str; 2] = ["Chat Completions", "Responses"];
const API_REASONING: [&str; 7] = [
    "接口默认",
    "low",
    "medium",
    "high",
    "xhigh",
    "max",
    "自定义",
];
const API_FORMATS: [&str; 2] = ["批量 JSON", "逐条纯文本（本地翻译模型）"];
const ADAPT_OBJECTIVES: [&str; 3] = ["识别游戏", "修复现有问题", "补全遗漏文字"];
const FEEDBACK_BUILDS: [&str; 2] = ["程序上次安装的补丁", "手动试用的最新补丁"];
const REPAIR_ISSUES: [&str; 4] = ["游戏崩溃", "字体显示异常", "补丁没效果", "其他"];
const PATCH_SCOPES: [&str; 3] = ["全部有效译文", "仅所选文本", "仅已校对译文"];

fn dismiss(app: &mut AppState) {
    match app.modal.as_str() {
        modal::ADAPT => app.invoke_action("adapt-cancel", ""),
        modal::API if app.api_testing => app.invoke_action("api-test-cancel", ""),
        modal::TERMINOLOGY_EXTRACT if !app.terminology_candidates.is_empty() => {
            app.invoke_action("terminology-draft-save", "");
        }
        _ => {}
    }
    app.modal.clear();
    app.api_key.clear();
}

pub fn render(ui: &mut Ui<'_>, app: &mut AppState, view: &mut ViewState, ctx: Option<&Context>) {
    let modal_kind = app.modal.clone();
    let just_opened = view.last_modal != modal_kind;
    if just_opened {
        view.last_modal = modal_kind.clone();
    }

    let destructive_confirm = matches!(
        modal_kind.as_str(),
        modal::REMOVE
            | modal::CLEANUP
            | modal::ENGINE_DELETE
            | modal::VERSION_DELETE
            | modal::API_DELETE
            | modal::RESTORE
            | modal::RESTORE_OVERWRITE
    );
    let readonly_modal = matches!(
        modal_kind.as_str(),
        modal::ENGINE_REVIEW | modal::FEEDBACK | modal::PATCH_TEXTS
    );

    if ui.key_pressed(Key::Escape) {
        dismiss(app);
        return;
    }

    let modal_heading = match modal_kind.as_str() {
        modal::LAUNCH => "游戏启动设置",
        modal::RENAME_PROJECT => "重命名项目",
        modal::API => {
            if app.api_copying {
                "复制模型配置"
            } else if app.api_id.is_empty() {
                "新增模型配置"
            } else {
                "编辑模型配置"
            }
        }
        modal::PATCH_TEXTS => "本次补丁文本",
        modal::INSTALL => "安装到游戏目录",
        modal::FEEDBACK => "任务需要处理",
        modal::ADD_TERM => "添加术语",
        modal::TERMINOLOGY_EXTRACT => {
            if app.terminology_extract_failed {
                "术语提取失败"
            } else {
                "候选术语"
            }
        }
        _ => app.modal_title.as_str(),
    }
    .to_owned();

    let modal_help = match modal_kind.as_str() {
        modal::PROJECT_ADAPTER => {
            "仅使用所选版本提取文本，全程在本地执行。成功后更新项目原文，匹配的译文和校对记录可继续使用。"
        }
        modal::ADAPT => {
            "优先复用已有适配器，必要时继续智能适配。也可选择修复现有问题或补全遗漏文字。"
        }
        modal::RENAME_PROJECT => "仅修改项目列表中的显示名称，不会更改游戏目录或项目数据。",
        modal::PATCH => "使用已保存的有效译文。未包含的文本保留原文，不调用翻译 API。",
        modal::DIRECTORY => {
            "可迁移现有数据，或只切换到另一份数据。运行中的任务会先暂停并保存进度，切换完成后立即生效。"
        }
        _ => "",
    };

    let t = ui.theme();
    let (win_w, win_h) = ui.window_size();
    let modal_w = (win_w - 100.0).clamp(360.0, 660.0);
    let modal_max_h = (win_h - 80.0).max(260.0);

    // Full-screen dim scrim
    let (_, scrim_resp) = ui
        .overlay(Place::Fill)
        .bg(t.scrim)
        .children_with_response(|_| {});
    if scrim_resp.clicked() && readonly_modal {
        dismiss(app);
        return;
    }

    // Centered modal panel
    ui.overlay(Place::Center)
        .w(modal_w)
        .max_h(modal_max_h)
        .p(20)
        .gap(12)
        .bg_surface()
        .bordered()
        .rounded_lg()
        .shadow(32, 12, t.shadow)
        .children(|ui| {
            // Standard header (except engine-review which renders its own header with link)
            if modal_kind != modal::ENGINE_REVIEW {
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text(&modal_heading)
                        .text_size(20)
                        .font_semibold()
                        .truncate();
                    if !modal_help.is_empty() {
                        help_button(ui, "modal-header-help", &modal_heading, modal_help);
                    }
                    ui.spacer();
                    if icon_button(ui, "close", "关闭 (Esc)", true, false, false, false) {
                        dismiss(app);
                    }
                });
            }

            // Modal-specific bodies
            match modal_kind.as_str() {
                modal::INSTALL => render_install_body(ui, app),
                modal::PROJECT_ADAPTER => render_project_adapter_body(ui, app, win_h, just_opened),
                modal::LAUNCH => render_launch_body(ui, app),
                modal::ENGINE_REVIEW => render_engine_review_body(ui, app, win_h),
                modal::API => render_api_body(ui, app, win_h),
                modal::PATCH_TEXTS => render_patch_texts_body(ui, app),
                modal::FEEDBACK => render_feedback_body(ui, app, win_h),
                _ => {}
            }

            // Shared message & error lines
            if !app.modal_message.is_empty()
                && !matches!(
                    modal_kind.as_str(),
                    modal::INSTALL
                        | modal::API
                        | modal::PATCH_TEXTS
                        | modal::ENGINE_REVIEW
                        | modal::FEEDBACK
                )
            {
                ui.text(&app.modal_message);
            }
            if !app.error.is_empty()
                && !matches!(modal_kind.as_str(), modal::ENGINE_REVIEW | modal::FEEDBACK)
            {
                report_text_colored(ui, &app.error, t.danger);
            }

            match modal_kind.as_str() {
                modal::ADAPT | modal::PATCH_REPAIR => {
                    render_adapt_or_repair_body(ui, app, view, ctx, &modal_kind, win_h);
                }
                modal::RENAME_PROJECT => {
                    let resp = ui
                        .text_input(&mut app.rename_draft)
                        .placeholder("输入游戏显示名称")
                        .autofocus()
                        .w_fill()
                        .response();
                    if resp.submitted() {
                        app.invoke_action("confirm", modal::RENAME_PROJECT);
                    }
                }
                modal::REMOVE => {
                    ui.checkbox(
                        &mut app.delete_files,
                        "同时删除对应项目数据文件夹（不删除游戏）",
                    );
                }
                modal::CLEANUP => render_cleanup_body(ui, app, win_h),
                modal::PATCH => {
                    ui.column().w_fill().gap(8).children(|ui| {
                        caption(ui, "补丁包含范围");
                        select_index_strs(
                            ui,
                            &mut app.patch_scope,
                            &PATCH_SCOPES,
                            Some(Sizing::FILL),
                        );
                    });
                }
                modal::VERIFY_VERSION => {
                    ui.column().w_fill().gap(8).children(|ui| {
                        caption(ui, "用于验证的游戏项目");
                        select_index_strings(
                            ui,
                            &mut app.verification_project_index,
                            &app.verification_project_names,
                            Some(Sizing::FILL),
                            false,
                        );
                    });
                }
                modal::ADD_TERM => render_add_term_body(ui, app),
                modal::TERMINOLOGY_EXTRACT => render_terminology_extract_body(ui, app, win_h),
                modal::DIRECTORY => render_directory_body(ui, app),
                _ => {}
            }

            // Footer button row
            render_footer(ui, app, &modal_kind, readonly_modal, destructive_confirm);
        });
}

fn render_install_body(ui: &mut Ui<'_>, app: &AppState) {
    let t = ui.theme();
    ui.column().w_fill().gap(8).children(|ui| {
        ui.text(&app.patch_summary);
        report_text(ui, &app.project_path);
        if app.patch_adapter_rebuild_needed {
            ui.text("适配器已更新。试用修复效果前请重新生成补丁。")
                .text_sm()
                .text_color(t.warning);
        }
        caption(
            ui,
            "请先关闭游戏及补丁启动器。安装时会按需将原文件备份为 .bak。",
        );
        if !app.warnings.is_empty() {
            ui.scroll().w_fill().max_h(140).children(|ui| {
                report_text_colored(ui, &app.warnings, t.warning);
            });
        }
    });
}

fn render_project_adapter_body(ui: &mut Ui<'_>, app: &mut AppState, win_h: f32, just_opened: bool) {
    ui.column().w_fill().gap(8).children(|ui| {
        ui.text(&app.project_name).font_semibold();
        let mut query = app.adapter_search_query.clone();
        let search_resp = ui
            .text_input(&mut query)
            .placeholder("搜索适配器名称、标识或版本")
            .autofocus()
            .w_fill()
            .response();
        if just_opened {
            ui.focus(&search_resp);
        }
        if search_resp.changed() {
            app.search_adapters(&query);
        }

        let list_h = (win_h * 0.35).clamp(120.0, 260.0);
        ui.column()
            .w_fill()
            .h(list_h)
            .bg_surface()
            .bordered()
            .rounded_md()
            .overflow_hidden()
            .children(|ui| {
                if !app.adapter_items.is_empty() {
                    let mut chosen: Option<i32> = None;
                    let current = app.adapter_index;
                    ui.list(app.adapter_items.len())
                        .row_height(34.0)
                        .fill()
                        .show(|ui, idx| {
                            let is_sel = current == idx as i32;
                            let (_, resp) = selectable_row(ui, Some(34.0), is_sel, |ui| {
                                ui.row()
                                    .fill()
                                    .pl(if is_sel { 7 } else { 10 })
                                    .pr(10)
                                    .items_center()
                                    .children(|ui| {
                                        ui.text(&app.adapter_items[idx]).text_sm().truncate();
                                    });
                            });
                            if resp.clicked() {
                                chosen = Some(idx as i32);
                            }
                        });
                    if let Some(i) = chosen {
                        app.adapter_index = i;
                    }
                } else {
                    ui.column().fill().center().p(12).children(|ui| {
                        caption(
                            ui,
                            if app.adapter_search_query.is_empty() {
                                "没有可用版本，请检查全局引擎库的启用状态。"
                            } else {
                                "没有匹配的适配器，请更换搜索词。"
                            },
                        );
                    });
                }
            });

        let selected_key = usize::try_from(app.adapter_index)
            .ok()
            .and_then(|i| app.adapter_keys.get(i))
            .map(String::as_str)
            .unwrap_or("请选择一个版本");
        caption(ui, selected_key);
    });
}

fn render_launch_body(ui: &mut Ui<'_>, app: &mut AppState) {
    ui.column().w_fill().gap(10).children(|ui| {
        if !app.launch_summary.is_empty() {
            caption(ui, &app.launch_summary);
        }
        if !app.launch_reason.is_empty() {
            report_text(ui, &app.launch_reason);
        }
        if !app.launch_conflict_revision.is_empty() {
            ui.column().w_fill().gap(8).children(|ui| {
                report_text(
                    ui,
                    if app.launch_conflict_action == "launch-reset" {
                        "编辑期间启动配置已更新。是否仍要撤销手动设置，使用最新自动配置？"
                    } else {
                        "编辑期间启动配置已更新。是否用当前输入覆盖？"
                    },
                );
                ui.row().w_fill().gap(8).children(|ui| {
                    if ActionBtn::new("载入最新配置").icon("refresh").show(ui) {
                        app.invoke_action("launch-reload", "");
                    }
                    ui.spacer();
                });
            });
        }
        if !app.launch_candidates.is_empty() {
            caption(ui, "检测到的候选入口");
            if select_index_strings(
                ui,
                &mut app.launch_candidate_index,
                &app.launch_candidates,
                Some(Sizing::FILL),
                false,
            ) && let Some(val) = app
                .launch_candidates
                .get(app.launch_candidate_index.max(0) as usize)
            {
                app.launch_executable = val.clone();
            }
        }
        caption(ui, "启动程序");
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            ui.text_input(&mut app.launch_executable)
                .placeholder("游戏目录下的相对路径或启动程序的完整路径")
                .w_fill();
            if ActionBtn::new("浏览…").icon("folder").show(ui) {
                app.invoke_action("launch-browse", "");
            }
        });
        caption(ui, "启动参数（可留空）");
        ui.text_input(&mut app.launch_arguments)
            .placeholder("按启动器要求填写，含空格的参数使用引号")
            .w_fill();
        caption(ui, "工作目录（留空使用游戏目录）");
        ui.text_input(&mut app.launch_directory).w_fill();
        ui.row().w_fill().gap(8).children(|ui| {
            if ActionBtn::new("检测入口").icon("search").show(ui) {
                app.invoke_action("launch-detect", "");
            }
            if ActionBtn::new("使用自动配置").icon("rotate-ccw").show(ui) {
                app.invoke_action("launch-reset", "");
            }
            ui.spacer();
        });
    });
}

fn render_engine_review_body(ui: &mut Ui<'_>, app: &mut AppState, win_h: f32) {
    ui.column().w_fill().gap(6).children(|ui| {
        ui.row().w_fill().gap(12).items_center().children(|ui| {
            ui.text("经验总结").text_size(20).font_semibold().w_fill();
            if link_button(ui, "同类引擎经验", true, "") {
                app.modal.clear();
                app.invoke_action("open", "knowledge");
            }
            if icon_button(ui, "close", "关闭 (Esc)", true, false, false, false) {
                dismiss(app);
            }
        });
        if !app.review_summary_usage.text.is_empty() {
            let display = crate::state::TokenDisplay {
                text: format!("生成用量 · {}", app.review_summary_usage.text),
                exact: app.review_summary_usage.exact.clone(),
            };
            token_caption(ui, &display);
        }
        let max_h = (win_h - 220.0).clamp(160.0, 440.0);
        ui.scroll().w_fill().h(max_h).children(|ui| {
            ui.column().w_fill().pr(12).children(|ui| {
                report_text(ui, &app.review_summary);
            });
        });
    });
}

fn render_api_body(ui: &mut Ui<'_>, app: &mut AppState, win_h: f32) {
    let extra_h = (if app.api_test_result.is_empty() {
        0.0
    } else {
        80.0
    }) + (if app.api_testing { 32.0 } else { 0.0 });
    let scroll_h = (win_h - 300.0 - extra_h).clamp(180.0, 420.0);

    ui.scroll().w_fill().h(scroll_h).children(|ui| {
        ui.column().w_fill().gap(10).pr(8).children(|ui| {
            caption(ui, "配置名称");
            if ui
                .text_input(&mut app.api_name)
                .aria_label("配置名称")
                .w_fill()
                .changed()
            {
                app.api_test_result.clear();
            }

            caption(ui, "API 地址");
            if ui
                .text_input(&mut app.api_endpoint)
                .aria_label("API 地址")
                .placeholder("http://localhost:8080/v1")
                .w_fill()
                .changed()
            {
                app.api_test_result.clear();
            }

            ui.row().w_fill().gap(8).items_center().children(|ui| {
                if select_index_strs(ui, &mut app.api_protocol, &API_PROTOCOLS, None) {
                    app.api_test_result.clear();
                }
                if ui
                    .text_input(&mut app.api_model)
                    .aria_label("模型名称")
                    .placeholder("模型名称")
                    .w_fill()
                    .changed()
                {
                    app.api_test_result.clear();
                }
            });

            ui.row().gap(6).items_center().children(|ui| {
                caption(ui, "API Key");
                help_button(
                    ui,
                    "api-key-help",
                    "API Key",
                    "本地服务可留空。勾选“记住 API Key”会在本机加密保存；取消勾选则仅在本次运行有效。",
                );
            });
            if ui
                .text_input(&mut app.api_key)
                .password()
                .revealable()
                .placeholder("本地服务可留空")
                .w_fill()
                .changed()
            {
                app.api_key_edited = true;
                app.api_test_result.clear();
            }
            ui.checkbox(&mut app.api_remember_key, "记住 API Key");

            ui.row().gap(6).items_center().children(|ui| {
                caption(ui, "分析输出上限（Token）");
                help_button(
                    ui,
                    "api-output-help",
                    "分析输出上限",
                    "仅用于智能识别与适配。默认 64000，可设置 128–128000，需在接口支持范围内。",
                );
            });
            if ui
                .text_input(&mut app.api_output_tokens)
                .placeholder("默认 64000")
                .w_fill()
                .changed()
            {
                app.api_test_result.clear();
            }

            ui.row().gap(6).items_center().children(|ui| {
                caption(ui, "分析思考等级");
                help_button(
                    ui,
                    "api-reasoning-help",
                    "分析思考等级",
                    "仅用于智能识别与适配；选“自定义”时可填写服务商支持的等级值，留空使用接口默认。",
                );
            });
            if select_index_strs(
                ui,
                &mut app.api_reasoning,
                &API_REASONING,
                Some(Sizing::FILL),
            ) {
                app.api_test_result.clear();
            }
            if app.api_reasoning == 6
                && ui
                    .text_input(&mut app.api_reasoning_custom)
                    .placeholder("输入服务商支持的等级值")
                    .w_fill()
                    .changed()
            {
                app.api_test_result.clear();
            }

            caption(ui, "翻译输入格式");
            if select_index_strs(ui, &mut app.api_format, &API_FORMATS, Some(Sizing::FILL)) {
                app.api_test_result.clear();
            }

            ui.row().w_fill().gap(12).items_center().children(|ui| {
                ui.row().gap(6).items_center().w_fill().children(|ui| {
                    caption(ui, "最大并行请求数");
                    help_button(
                        ui,
                        "api-concurrency-help",
                        "最大并行请求数",
                        "按该 API 全局限制并跨所有项目共享上限；调高可并行发送多个翻译批次（1–32）。",
                    );
                });
                ui.number_input(&mut app.api_concurrency, 1..=32).w(100);
            });
        });
    });

    settings::render_api_test_controls(ui, app);
}

fn render_patch_texts_body(ui: &mut Ui<'_>, app: &mut AppState) {
    ui.scroll().w_fill().h(360).children(|ui| {
        ui.column().w_fill().gap(12).pr(8).children(|ui| {
            if app.patch_text_loading {
                caption(ui, "正在读取补丁文本…");
            } else {
                report_text(ui, &app.modal_message);
            }
        });
    });
    ui.row().w_fill().gap(8).items_center().children(|ui| {
        if icon_button(
            ui,
            "chevron-left",
            "上一页",
            !app.patch_text_loading && app.patch_text_offset > 0,
            false,
            false,
            false,
        ) {
            let next = (app.patch_text_offset - 100).max(0);
            app.invoke_action("patch-texts-page", next.to_string());
        }
        let label = if app.patch_text_total == 0 {
            "共 0 条".to_owned()
        } else {
            format!(
                "第 {}–{} 条，共 {} 条",
                app.patch_text_offset + 1,
                (app.patch_text_offset + 100).min(app.patch_text_total),
                app.patch_text_total
            )
        };
        ui.text(label)
            .text_sm()
            .muted()
            .text_align(cpui::Align::Center)
            .w_fill();
        if icon_button(
            ui,
            "chevron-right",
            "下一页",
            !app.patch_text_loading && app.patch_text_offset + 100 < app.patch_text_total,
            false,
            false,
            false,
        ) {
            let next = app.patch_text_offset + 100;
            app.invoke_action("patch-texts-page", next.to_string());
        }
    });
}

fn render_feedback_body(ui: &mut Ui<'_>, app: &mut AppState, win_h: f32) {
    let max_h = (win_h - 240.0).clamp(160.0, 400.0);
    ui.scroll().w_fill().h(max_h).children(|ui| {
        ui.column().w_fill().pr(12).children(|ui| {
            report_text(ui, &app.error);
        });
    });
    if app.can_locate_patch_failure() && ActionBtn::new("定位译文").show(ui) {
        app.locate_patch_failure();
    }
}

fn render_adapt_or_repair_body(
    ui: &mut Ui<'_>,
    app: &mut AppState,
    view: &mut ViewState,
    ctx: Option<&Context>,
    modal_kind: &str,
    win_h: f32,
) {
    let t = ui.theme();
    let max_h = (win_h
        - 210.0
        - if app.modal_message.is_empty() {
            0.0
        } else {
            44.0
        }
        - if app.error.is_empty() { 0.0 } else { 32.0 })
    .clamp(200.0, 520.0);

    ui.scroll().w_fill().max_h(max_h).children(|ui| {
        ui.column().w_fill().gap(8).pr(10).children(|ui| {
            if modal_kind == modal::ADAPT {
                ui.row().w_fill().gap(10).items_center().children(|ui| {
                    ui.row().gap(4).items_center().children(|ui| {
                        caption(ui, "本次目标");
                        let desc = match app.adaptation_objective {
                            2 => "使用智能适配调查并补齐对白、菜单、界面等遗漏文字。请在下方说明尚未翻译的文本或其出现位置。",
                            1 => "根据反馈的问题现象定位并修复适配器或字体配置，已有译文与校对记录会保留。",
                            _ => "先进行常规适配；未找到可用适配器或提取不足 1,000 条文本时，自动继续智能检查。已有结果保留，缺少分析 API 配置时会提示错误。",
                        };
                        help_button(ui, "adapt-objective-help", "本次目标", desc);
                    });
                    let mut goal = app.adaptation_objective;
                    if select_index_strs(ui, &mut goal, &ADAPT_OBJECTIVES, Some(Sizing::FILL)) {
                        app.select_adaptation_objective(goal);
                        if goal == 1 && app.repair_issue == 1 {
                            app.invoke_action("font-sample-refresh", "");
                        }
                    }
                });
            }

            if modal_kind == modal::PATCH_REPAIR
                && !app.feedback_installed_path.is_empty()
                && app.feedback_installed_path != app.feedback_built_path
            {
                ui.row().w_fill().gap(10).items_center().children(|ui| {
                    caption(ui, "反馈对应的补丁");
                    if select_index_strs(
                        ui,
                        &mut app.feedback_build_choice,
                        &FEEDBACK_BUILDS,
                        Some(Sizing::FILL),
                    ) && app.adaptation_objective == 1
                        && app.repair_issue == 1
                    {
                        app.invoke_action("font-sample-patch-changed", "");
                    }
                });
            }

            if app.adaptation_objective == 1 {
                ui.row().w_fill().gap(10).items_center().children(|ui| {
                    caption(ui, "问题类型");
                    if select_index_strs(
                        ui,
                        &mut app.repair_issue,
                        &REPAIR_ISSUES,
                        Some(Sizing::FILL),
                    ) && app.repair_issue == 1
                    {
                        app.invoke_action("font-sample-refresh", "");
                    }
                });

                // Launch method chips
                ui.row().w_fill().gap(10).items_start().children(|ui| {
                    caption(ui, "启动方式");
                    ui.flow().w_fill().gap(6).children(|ui| {
                        let show_app = !app.repair_launch_app_label.is_empty()
                            && !(modal_kind == modal::PATCH_REPAIR
                                && app.feedback_build_choice == 1);
                        if show_app {
                            let label = app.repair_launch_app_label.clone();
                            if ActionBtn::new(&label)
                                .tooltip("已检测到通过本程序启动过当前补丁")
                                .compact(true)
                                .checked(app.repair_launch_choice == 1)
                                .show(ui)
                            {
                                app.repair_launch_choice =
                                    if app.repair_launch_choice == 1 { 0 } else { 1 };
                            }
                        }
                        if ActionBtn::new("手动直接启动")
                            .tooltip("未通过本程序，自己直接运行游戏程序，未使用转区工具")
                            .compact(true)
                            .checked(app.repair_launch_choice == 2)
                            .show(ui)
                        {
                            app.repair_launch_choice =
                                if app.repair_launch_choice == 2 { 0 } else { 2 };
                        }
                        if ActionBtn::new("手动转区启动")
                            .tooltip("未通过本程序，自己通过 Locale Emulator 等转区工具启动")
                            .compact(true)
                            .checked(app.repair_launch_choice == 3)
                            .show(ui)
                        {
                            app.repair_launch_choice =
                                if app.repair_launch_choice == 3 { 0 } else { 3 };
                        }
                        if ActionBtn::new("其他/不确定")
                            .tooltip("其他手动启动方式或不确定（不向模型假定项目默认启动方式）")
                            .compact(true)
                            .checked(
                                app.repair_launch_choice == 0 || app.repair_launch_choice == 4,
                            )
                            .show(ui)
                        {
                            app.repair_launch_choice = 4;
                        }
                    });
                });

                // Crash stage chips
                if app.repair_issue == 0 {
                    ui.row().w_fill().gap(10).items_center().children(|ui| {
                        caption(ui, "崩溃时机");
                        ui.flow().w_fill().gap(6).children(|ui| {
                            for stage in CRASH_STAGE_OPTIONS {
                                if ActionBtn::new(stage.label)
                                    .tooltip(stage.tooltip)
                                    .compact(true)
                                    .checked(app.crash_stage == stage.id)
                                    .show(ui)
                                {
                                    app.crash_stage = if app.crash_stage == stage.id {
                                        0
                                    } else {
                                        stage.id
                                    };
                                }
                            }
                        });
                    });
                }

                // Font symptoms + character sample picker
                if app.repair_issue == 1 {
                    render_font_feedback_section(ui, app, view, ctx);
                }
            }

            if app.adaptation_objective == 0 {
                ui.row().gap(6).items_center().children(|ui| {
                    ui.checkbox(&mut app.force_intelligent, "强制智能识别");
                    help_button(
                        ui,
                        "force-intelligent-help",
                        "强制智能识别",
                        "跳过常规适配器匹配，直接调用分析 API 检查游戏资源，复用已有源码和引擎经验；不会因常规解析器匹配成功而提前结束。",
                    );
                });
            }

            let inst_label = if modal_kind == modal::PATCH_REPAIR && app.repair_issue == 3 {
                "请描述遇到的问题（必填）"
            } else if app.adaptation_objective == 1 && app.repair_issue == 1 {
                "补充位置或现象（可留空，如仅出现在菜单/选项栏）"
            } else if app.adaptation_objective == 1 {
                "补充现象或出错位置（可留空）"
            } else {
                "补充目标或遗漏文字的位置（可留空）"
            };
            caption(ui, inst_label);
            let inst_h = if app.adaptation_objective == 1 && app.repair_issue == 1 {
                52.0
            } else {
                140.0
            };
            ui.textarea(&mut app.instruction).w_fill().h(inst_h);

            ui.row().gap(6).items_center().children(|ui| {
                caption(ui, "本次智能适配 Token 预算");
                help_button(
                    ui,
                    "adapt-budget-help",
                    "智能适配 Token 预算",
                    "范围 1,000–20,000,000。预算不足时自动暂停并保存进度；未单独配置时使用全局预算，修改后保存为当前项目预算。",
                );
            });
            ui.row().w_fill().gap(10).items_center().children(|ui| {
                ui.text_input(&mut app.budget).w_fill();
                let preview = app.budget_preview();
                token_caption(ui, &preview);
            });
        });
    });
    let _ = t;
}

fn render_font_feedback_section(
    ui: &mut Ui<'_>,
    app: &mut AppState,
    view: &mut ViewState,
    ctx: Option<&Context>,
) {
    let t = ui.theme();
    ui.column().w_fill().gap(8).children(|ui| {
        // Symptom chips
        let mut toggled_symptom: Option<String> = None;
        ui.row().w_fill().gap(10).items_start().children(|ui| {
            caption(ui, "常见现象");
            ui.flow().w_fill().gap(6).children(|ui| {
                for symptom in &app.font_symptoms {
                    if ActionBtn::new(&symptom.label)
                        .tooltip(&symptom.tooltip)
                        .compact(true)
                        .checked(symptom.selected)
                        .show(ui)
                    {
                        toggled_symptom = Some(symptom.id.clone());
                    }
                }
            });
        });
        if let Some(id) = toggled_symptom {
            if let Some(ctx) = ctx {
                font_feedback_ui::toggle_font_symptom(ctx, app, &id);
            } else if let Some(row) = app.font_symptoms.iter_mut().find(|r| r.id == id) {
                row.selected = !row.selected;
            }
        }

        // Character sample picker container
        ui.column()
            .w_fill()
            .px(10)
            .py(8)
            .gap(6)
            .bg_muted()
            .bordered()
            .rounded_md()
            .children(|ui| {
                // Header + pagination
                ui.row().w_fill().gap(6).items_center().children(|ui| {
                    ui.text(if app.font_sample_from_patch {
                        "从当前补丁译文点选异常字（可多选，无需输入）"
                    } else {
                        "从已译文本点选异常字（可多选，无需输入）"
                    })
                    .text_sm()
                    .muted()
                    .w_fill();
                    if app.font_sample_total > 4 {
                        if icon_button(
                            ui,
                            "chevron-left",
                            "上一页",
                            !app.font_sample_loading && app.font_sample_offset > 0,
                            false,
                            false,
                            false,
                        ) {
                            app.invoke_action("font-sample-page", "prev");
                        }
                        caption(ui, &app.font_sample_page_label);
                        if icon_button(
                            ui,
                            "chevron-right",
                            "下一页",
                            !app.font_sample_loading
                                && app.font_sample_offset + 4 < app.font_sample_total,
                            false,
                            false,
                            false,
                        ) {
                            app.invoke_action("font-sample-page", "next");
                        }
                    }
                });

                // Debounced sample query filter
                if (app.font_sample_unfiltered_total > 4 || !app.font_sample_query.is_empty())
                    && ui
                        .text_input(&mut app.font_sample_query)
                        .placeholder("可选：输入同句里的常见词或文件名筛选")
                        .w_fill()
                        .changed()
                {
                    schedule_font_sample_debounce(ui, view);
                }

                if app.font_sample_loading && app.font_sample_lines.is_empty() {
                    caption(ui, "正在读取可选译文…");
                } else if !app.font_sample_loading && app.font_sample_lines.is_empty() {
                    caption(
                        ui,
                        if !app.font_sample_query.is_empty() {
                            "没有匹配的译文，可更换筛选词或清空筛选。"
                        } else {
                            "当前还没有可用的已译文本，可在下方直接填写问题字或说明。"
                        },
                    );
                }

                // Sample lines
                if !app.font_sample_lines.is_empty() {
                    let mut picked_line: Option<usize> = None;
                    ui.column().w_fill().gap(3).children(|ui| {
                        for (index, line) in app.font_sample_lines.iter().enumerate() {
                            let (_, resp) = ui
                                .row()
                                .w_fill()
                                .h(26)
                                .px(8)
                                .gap(8)
                                .items_center()
                                .rounded_sm()
                                .bg(if line.selected {
                                    accent_tint(&t)
                                } else {
                                    t.surface
                                })
                                .border(1, if line.selected { t.accent } else { t.border })
                                .hover(|s| {
                                    s.bg(if line.selected {
                                        accent_tint(&t)
                                    } else {
                                        t.muted
                                    })
                                })
                                .children_with_response(|ui| {
                                    let mut txt = ui.text(&line.text).text_sm().truncate().w_fill();
                                    if line.selected {
                                        txt = txt.font_semibold();
                                    }
                                    drop(txt);
                                    if !line.detail.is_empty() {
                                        ui.text(&line.detail)
                                            .text_sm()
                                            .muted()
                                            .truncate()
                                            .w(Sizing::Fit);
                                    }
                                });
                            if resp.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            if resp.clicked() {
                                picked_line = Some(index);
                            }
                        }
                    });
                    if let Some(idx) = picked_line
                        && let Some(ctx) = ctx
                    {
                        font_feedback_ui::select_font_line(ctx, app, idx);
                    }
                }

                // Character tile grid
                if !app.font_char_rows.is_empty() {
                    caption(
                        ui,
                        if app.font_char_truncated {
                            "点击下方文字中的异常字（仅展示前 84 个字符）"
                        } else {
                            "点击下方文字中的异常字"
                        },
                    );
                    let mut toggled_char: Option<String> = None;
                    ui.scroll().w_fill().max_h(108).children(|ui| {
                        ui.column().w_fill().gap(4).children(|ui| {
                            for row in &app.font_char_rows {
                                ui.row().gap(4).children(|ui| {
                                    for tile in &row.tiles {
                                        let (_, resp) = ui
                                            .row()
                                            .size(36, 30)
                                            .center()
                                            .rounded_sm()
                                            .bg(if tile.selected {
                                                accent_tint(&t)
                                            } else {
                                                t.surface
                                            })
                                            .border(
                                                1,
                                                if tile.selected { t.accent } else { t.border },
                                            )
                                            .hover(|s| {
                                                s.bg(if tile.selected {
                                                    accent_tint(&t)
                                                } else {
                                                    t.muted
                                                })
                                            })
                                            .children_with_response(|ui| {
                                                let txt = ui
                                                    .text(&tile.ch)
                                                    .text_size(15)
                                                    .text_color(if tile.selected {
                                                        t.accent
                                                    } else {
                                                        t.foreground
                                                    });
                                                if tile.selected {
                                                    txt.font_semibold();
                                                }
                                            });
                                        if resp.hovered() {
                                            ui.set_cursor(CursorIcon::Pointer);
                                        }
                                        if resp.clicked() {
                                            toggled_char = Some(tile.ch.clone());
                                        }
                                    }
                                });
                            }
                        });
                    });
                    if let Some(ch) = toggled_char
                        && let Some(ctx) = ctx
                    {
                        font_feedback_ui::toggle_font_char(ctx, app, &ch);
                    }
                }

                // Selected character chips
                if app.font_selected_count > 0 {
                    let mut clear_all = false;
                    let mut remove_ch: Option<String> = None;
                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                        ui.text(format!(
                            "已选 {} 个异常字（来自 {} 条译文，点击可移除）",
                            app.font_selected_count, app.font_selected_lines
                        ))
                        .text_sm()
                        .w_fill();
                        if link_button(ui, "清空", true, "") {
                            clear_all = true;
                        }
                    });
                    for srow in &app.font_selected_rows {
                        ui.row().gap(4).children(|ui| {
                            for item in &srow.tiles {
                                let (_, resp) = ui
                                    .row()
                                    .h(24)
                                    .px(8)
                                    .center()
                                    .rounded_sm()
                                    .bg(accent_tint(&t))
                                    .border(1, t.accent)
                                    .hover(|s| {
                                        s.bg(danger_tint(&t)).border(1, t.danger.alpha(0.55))
                                    })
                                    .children_with_response(|ui| {
                                        ui.text(format!("{} ×", item.ch))
                                            .text_sm()
                                            .font_semibold()
                                            .text_color(t.accent);
                                    });
                                if resp.hovered() {
                                    ui.set_cursor(CursorIcon::Pointer);
                                }
                                if resp.clicked() {
                                    remove_ch = Some(item.ch.clone());
                                }
                            }
                        });
                    }
                    if let Some(ctx) = ctx {
                        if clear_all {
                            font_feedback_ui::clear_font_chars(ctx, app);
                        } else if let Some(ch) = remove_ch {
                            font_feedback_ui::remove_font_char(ctx, app, &ch);
                        }
                    }
                }
            });
    });
}

fn render_cleanup_body(ui: &mut Ui<'_>, app: &mut AppState, win_h: f32) {
    ui.column().w_fill().gap(12).children(|ui| {
        if app.cleanup_loading {
            ui.column().w_fill().gap(8).children(|ui| {
                caption(ui, "正在统计各类文件的大小…");
                running_progress_bar(ui, 0.0);
            });
        } else {
            let max_h = (win_h - 440.0).clamp(160.0, 320.0);
            ui.scroll().w_fill().max_h(max_h).children(|ui| {
                ui.column().w_fill().gap(16).pr(10).children(|ui| {
                    for item in &mut app.cleanup_items {
                        ui.column().w_fill().gap(6).children(|ui| {
                            ui.row().w_fill().gap(12).items_center().children(|ui| {
                                ui.checkbox(&mut item.selected, &item.title);
                                ui.spacer();
                                ui.text(&item.size).font_semibold();
                            });
                            caption(ui, &item.description);
                        });
                    }
                });
            });
        }
        caption(
            ui,
            "删除后无法撤销；清理中断可重试。游戏目录内的文件与 .bak、全局引擎库和经验不在清理范围内。",
        );
    });
}

fn render_add_term_body(ui: &mut Ui<'_>, app: &mut AppState) {
    ui.column().w_fill().gap(10).children(|ui| {
        if !app.editor_speaker.is_empty() {
            let speaker = app.editor_speaker.clone();
            let label = format!("填入当前说话人：{speaker}");
            ui.row().w_fill().gap(8).children(|ui| {
                if ActionBtn::new(&label).icon("plus").compact(true).show(ui) {
                    app.term_draft_source = speaker;
                }
                ui.spacer();
            });
        }
        caption(ui, "原文（不能包含 = 或换行）");
        ui.text_input(&mut app.term_draft_source)
            .placeholder("例如角色名或专有名词原文")
            .autofocus()
            .w_fill();
        caption(ui, "译文");
        ui.text_input(&mut app.term_draft_target)
            .placeholder("对应的目标语言译文")
            .w_fill();
    });
}

fn render_terminology_extract_body(ui: &mut Ui<'_>, app: &mut AppState, win_h: f32) {
    let t = ui.theme();
    ui.column().w_fill().gap(10).children(|ui| {
        if app.terminology_extract_failed && !app.terminology_extract_message.is_empty() {
            ui.scroll().w_fill().max_h(260).children(|ui| {
                report_text_colored(ui, &app.terminology_extract_message, t.danger);
            });
        } else if !app.terminology_extract_message.is_empty() {
            caption(ui, &app.terminology_extract_message);
        }

        if !app.terminology_candidates.is_empty() {
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                if ActionBtn::new("全选新词").compact(true).show(ui) {
                    app.invoke_action("terminology-select-new", "");
                }
                if ActionBtn::new("全选全部").compact(true).show(ui) {
                    app.invoke_action("terminology-select-all", "");
                }
                if ActionBtn::new("全不选").compact(true).show(ui) {
                    app.invoke_action("terminology-select-none", "");
                }
                ui.spacer();
                caption(
                    ui,
                    &format!(
                        "已选 {} / {} 条",
                        app.terminology_selected_count,
                        app.terminology_candidates.len()
                    ),
                );
            });

            let max_h = (win_h - 340.0).clamp(160.0, 360.0);
            let list_h = (app.terminology_candidates.len() as f32 * 68.0).min(max_h);
            let mut selection_changed = false;
            ui.scroll().w_fill().h(list_h).children(|ui| {
                ui.column().w_fill().gap(8).pr(10).children(|ui| {
                    for item in &mut app.terminology_candidates {
                        ui.row()
                            .w_fill()
                            .px(10)
                            .py(6)
                            .gap(10)
                            .items_center()
                            .bg(if item.selected {
                                accent_tint(&t)
                            } else {
                                t.surface
                            })
                            .bordered()
                            .rounded_md()
                            .children(|ui| {
                                if ui.checkbox(&mut item.selected, "").changed() {
                                    selection_changed = true;
                                }
                                ui.column().w_fill().gap(2).children(|ui| {
                                    ui.text(&item.source).font_semibold().truncate();
                                    let meta = if !item.existing.is_empty() {
                                        format!(
                                            "{} · {} 次 · 已有：{}",
                                            item.category, item.count, item.existing
                                        )
                                    } else {
                                        format!("{} · {} 次", item.category, item.count)
                                    };
                                    ui.text(meta).text_sm().muted().truncate();
                                });
                                ui.text_input(&mut item.target).w(220);
                            });
                    }
                });
            });
            if selection_changed {
                app.invoke_action("terminology-selection-changed", "");
            }
        }
    });
}

fn render_directory_body(ui: &mut Ui<'_>, app: &mut AppState) {
    ui.column().w_fill().gap(10).children(|ui| {
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            ui.text_input(&mut app.new_directory).w_fill();
            if ActionBtn::new("浏览…").icon("folder").show(ui) {
                app.invoke_action("browse-data", "");
            }
        });
        ui.checkbox(&mut app.migrate_data, "迁移现有数据（保留原目录）");
    });
}

fn render_footer(
    ui: &mut Ui<'_>,
    app: &mut AppState,
    modal_kind: &str,
    readonly_modal: bool,
    destructive_confirm: bool,
) {
    ui.row().w_fill().gap(8).items_center().children(|ui| {
        if modal_kind == modal::TERMINOLOGY_EXTRACT
            && !app.terminology_candidates.is_empty()
            && ActionBtn::new("放弃结果").danger(true).show(ui)
        {
            app.modal.clear();
            app.invoke_action("terminology-dismiss", "");
        }
        if modal_kind == modal::TERMINOLOGY_EXTRACT
            && ActionBtn::new("重新提取")
                .icon("refresh")
                .enabled(app.can_extract_terminology())
                .show(ui)
        {
            app.modal.clear();
            app.invoke_action("terminology-extract", "");
        }

        ui.spacer();

        let cancel_label = if readonly_modal {
            "关闭"
        } else if modal_kind == modal::FULL_TRANSLATE_PROMPT {
            "暂不需要"
        } else if modal_kind == modal::TERMINOLOGY_EXTRACT {
            if !app.terminology_candidates.is_empty() {
                "稍后处理"
            } else {
                "关闭"
            }
        } else {
            "取消"
        };
        if ActionBtn::new(cancel_label).show(ui) {
            dismiss(app);
        }

        if modal_kind == modal::RESUME_TRANSLATION
            && ActionBtn::new("翻译当前全部文本")
                .enabled((!app.busy && !app.recognition.is_empty()) || app.translation_preview)
                .show(ui)
        {
            app.modal.clear();
            app.invoke_action("translate", "force-all");
        }

        if modal_kind == modal::LAUNCH_OLD_PATCH
            && ActionBtn::new("前往补丁页")
                .icon("package")
                .primary(true)
                .show(ui)
        {
            app.modal.clear();
            app.invoke_action("tab", "2");
        }

        if !readonly_modal
            && (modal_kind != modal::TERMINOLOGY_EXTRACT || !app.terminology_candidates.is_empty())
        {
            let confirm_label = match modal_kind {
                modal::LAUNCH if !app.launch_conflict_revision.is_empty() => "确认覆盖".to_owned(),
                modal::LAUNCH_OLD_PATCH => "仍用旧补丁启动".to_owned(),
                modal::RESUME_TRANSLATION => "继续上次翻译".to_owned(),
                modal::FULL_TRANSLATE_PROMPT => "开始全量翻译并安装补丁".to_owned(),
                modal::INSTALL => "安装补丁".to_owned(),
                modal::PATCH_REPAIR => "提交反馈并修复".to_owned(),
                modal::INSTALL_OVERWRITE => "覆盖并安装补丁".to_owned(),
                modal::PROJECT_ADAPTER => "执行并提取文本".to_owned(),
                modal::CLEANUP => "清理所选文件".to_owned(),
                modal::ENGINE_DELETE => "删除引擎".to_owned(),
                modal::VERSION_DELETE => "删除版本".to_owned(),
                modal::API_DELETE => "删除配置".to_owned(),
                modal::REMOVE => "确认移除".to_owned(),
                modal::RESTORE => "恢复原版".to_owned(),
                modal::RESTORE_OVERWRITE => "覆盖并恢复原版".to_owned(),
                modal::API => "保存配置".to_owned(),
                modal::RENAME_PROJECT => "保存名称".to_owned(),
                modal::ADD_TERM => "保存术语".to_owned(),
                modal::TERMINOLOGY_EXTRACT => {
                    format!("合并到术语表（{} 条）", app.terminology_selected_count)
                }
                _ => "确认".to_owned(),
            };

            let confirm_enabled = (modal_kind != modal::API || !app.api_testing)
                && (modal_kind != modal::RENAME_PROJECT || !app.rename_draft.is_empty())
                && (modal_kind != modal::ADD_TERM
                    || (!app.term_draft_source.is_empty() && !app.term_draft_target.is_empty()))
                && (modal_kind != modal::TERMINOLOGY_EXTRACT || app.terminology_selected_count > 0)
                && ((modal_kind != modal::INSTALL && modal_kind != modal::INSTALL_OVERWRITE)
                    || app.can_install_patch())
                && (modal_kind != modal::PROJECT_ADAPTER
                    || (app.adapter_index >= 0
                        && (app.adapter_index as usize) < app.adapter_keys.len()
                        && !app.busy
                        && !app.review_running))
                && (modal_kind != modal::CLEANUP
                    || (!app.cleanup_loading && app.cleanup_selected()));

            if ActionBtn::new(&confirm_label)
                .primary(!destructive_confirm && modal_kind != modal::LAUNCH_OLD_PATCH)
                .danger_solid(destructive_confirm)
                .enabled(confirm_enabled)
                .show(ui)
            {
                if modal_kind == modal::PROJECT_ADAPTER {
                    if let Some(key) = app.adapter_keys.get(app.adapter_index as usize).cloned() {
                        app.invoke_action("run-project-adapter", key);
                    }
                    app.modal.clear();
                } else if modal_kind == modal::ENGINE_DELETE {
                    let target = app.engine_delete_target.clone();
                    app.modal.clear();
                    app.invoke_action("engine-delete", target);
                } else {
                    app.invoke_action("confirm", modal_kind);
                }
            }
        }
    });
}
