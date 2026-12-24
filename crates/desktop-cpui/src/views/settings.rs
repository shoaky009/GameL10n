//! Project settings, global API configuration, and application settings views
//! mirroring `crates/desktop/ui/settings.slint` and `main.slint`'s app settings page.

use cpui::{Sizing, Ui};

use crate::{
    state::AppState,
    ui_contract::modal,
    views::widgets::{
        ActionBtn, accent_tint, caption, help_button, icon_button, icon_for, report_text_colored,
        running_progress_bar, select_index_strings, selectable_row, token_caption,
    },
};

fn model_option_row(
    ui: &mut Ui<'_>,
    title: &str,
    detail: &str,
    selected: bool,
    enabled: bool,
) -> bool {
    let (_, resp) = selectable_row(ui, Some(58.0), selected, |ui| {
        ui.column()
            .fill()
            .pl(if selected { 9 } else { 12 })
            .pr(12)
            .gap(3)
            .justify_center()
            .disabled(!enabled)
            .children(|ui| {
                ui.text(title).font_semibold().truncate();
                ui.text(detail).text_sm().muted().truncate();
            });
    });
    enabled && resp.clicked()
}

pub fn render_api_test_controls(ui: &mut Ui<'_>, app: &mut AppState) {
    let t = ui.theme();
    let available = !app.api_testing
        && if app.modal == modal::API {
            !app.api_endpoint.is_empty() && !app.api_model.is_empty()
        } else {
            !app.api_id.is_empty()
        };

    ui.column().w_fill().gap(8).children(|ui| {
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            if ActionBtn::new("测试翻译")
                .icon("languages")
                .compact(true)
                .enabled(available)
                .show(ui)
            {
                app.invoke_action("api-test", "translation");
            }
            if ActionBtn::new("测试分析")
                .icon("sparkles")
                .compact(true)
                .enabled(available)
                .show(ui)
            {
                app.invoke_action("api-test", "analysis");
            }
            help_button(
                ui,
                "api-test-help",
                "接口测试",
                "测试会发送一条简短请求，按接口规则计费；分析测试还会检查工具调用。",
            );
            if app.api_testing
                && ActionBtn::new("取消测试")
                    .icon("stop")
                    .danger(true)
                    .compact(true)
                    .show(ui)
            {
                app.invoke_action("api-test-cancel", "");
            }
            ui.spacer();
        });

        if app.api_testing {
            ui.column().w_fill().gap(5).children(|ui| {
                caption(ui, "正在测试，最多等待 45 秒…");
                running_progress_bar(ui, 0.0);
            });
        }

        if !app.api_test_result.is_empty() {
            ui.scroll().w_fill().max_h(100).children(|ui| {
                report_text_colored(
                    ui,
                    &app.api_test_result,
                    if app.api_test_failed {
                        t.danger
                    } else {
                        t.foreground
                    },
                );
            });
        }
    });
}

fn render_api_selection(ui: &mut Ui<'_>, app: &mut AppState, project_context: bool) {
    ui.column().w_fill().gap(10).children(|ui| {
        if !app.apis.is_empty() {
            ui.text("智能识别与适配 API").font_semibold();
            if select_index_strings(
                ui,
                &mut app.analysis_index,
                &app.api_names,
                Some(Sizing::FILL),
                false,
            ) {
                app.invoke_action("analysis-api", "");
            }

            ui.row().gap(6).items_center().children(|ui| {
                ui.text("问题修复 API").font_semibold();
                help_button(
                    ui,
                    "repair-api-help",
                    "问题修复 API",
                    "用于游戏崩溃、字体显示异常等问题的智能修复。",
                );
            });
            if select_index_strings(
                ui,
                &mut app.repair_index,
                &app.repair_api_names,
                Some(Sizing::FILL),
                false,
            ) {
                app.invoke_action("repair-api", "");
            }

            ui.separator();
        }

        // Translation API chain header
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            ui.row().gap(6).items_center().w_fill().children(|ui| {
                ui.text("文本翻译 API").font_semibold();
                help_button(
                    ui,
                    "translation-api-help",
                    "文本翻译 API",
                    "主力接口并行领取翻译批次，失败的条目优先由其他主力接口接手，仍失败时依次尝试备用接口。各 API 并发上限由所有项目共享。",
                );
            });
            if project_context {
                caption(
                    ui,
                    if app.translation_api_inherited {
                        "使用全局配置"
                    } else {
                        "项目自定义"
                    },
                );
            }
            if project_context
                && !app.translation_api_inherited
                && ActionBtn::new("恢复全局配置").compact(true).show(ui)
            {
                app.invoke_action("chain-inherit", "");
            }
        });

        // Primary chain
        let primary_len = app.primary_chain.len() as i32;
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            ui.text("主力接口").font_semibold().w_fill();
            if primary_len > 0 {
                caption(ui, &format!("配置并发上限合计 {}", app.primary_concurrency));
                if ActionBtn::new("设为备用")
                    .compact(true)
                    .tooltip("移至备用列表末尾，在主力接口尝试失败后按备用顺序尝试")
                    .enabled(app.chain_index >= 0 && app.chain_index < primary_len && primary_len > 1)
                    .show(ui)
                {
                    app.invoke_action("chain-demote", "");
                }
                if icon_button(
                    ui,
                    "trash",
                    "移除所选主力接口",
                    app.chain_index >= 0 && app.chain_index < primary_len,
                    false,
                    true,
                    false,
                ) {
                    app.invoke_action("chain-remove", "");
                }
            }
        });

        if !app.primary_chain.is_empty() {
            let list_h = (2.0 + app.primary_chain.len() as f32 * 58.0).min(176.0);
            let mut chosen: Option<i32> = None;
            ui.column()
                .w_fill()
                .h(list_h)
                .bg_surface()
                .bordered()
                .rounded_md()
                .overflow_hidden()
                .children(|ui| {
                    ui.list(app.primary_chain.len())
                        .row_height(58.0)
                        .fill()
                        .show(|ui, idx| {
                            let item = &app.primary_chain[idx];
                            if model_option_row(
                                ui,
                                &item.name,
                                &item.detail,
                                app.chain_index == idx as i32,
                                true,
                            ) {
                                chosen = Some(idx as i32);
                            }
                        });
                });
            if let Some(i) = chosen {
                app.chain_index = i;
            }
        } else {
            caption(ui, "尚未配置翻译 API。");
        }

        // Fallback chain
        let fallback_len = app.fallback_chain.len() as i32;
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            ui.text("备用接口").font_semibold().w_fill();
            if fallback_len > 0 {
                if icon_button(
                    ui,
                    "arrow-up",
                    "上移所选备用接口",
                    app.chain_index > primary_len,
                    false,
                    false,
                    false,
                ) {
                    app.invoke_action("chain-up", "");
                }
                if icon_button(
                    ui,
                    "arrow-down",
                    "下移所选备用接口",
                    app.chain_index >= primary_len
                        && app.chain_index < primary_len + fallback_len - 1,
                    false,
                    false,
                    false,
                ) {
                    app.invoke_action("chain-down", "");
                }
                if ActionBtn::new("设为主力")
                    .compact(true)
                    .tooltip("与其他主力接口并行处理翻译批次，并接手主力接口失败的条目")
                    .enabled(
                        app.chain_index >= primary_len
                            && app.chain_index < primary_len + fallback_len,
                    )
                    .show(ui)
                {
                    app.invoke_action("chain-promote", "");
                }
                if icon_button(
                    ui,
                    "trash",
                    "移除所选备用接口",
                    app.chain_index >= primary_len
                        && app.chain_index < primary_len + fallback_len,
                    false,
                    true,
                    false,
                ) {
                    app.invoke_action("chain-remove", "");
                }
            }
        });

        if !app.fallback_chain.is_empty() {
            let list_h = (2.0 + app.fallback_chain.len() as f32 * 58.0).min(176.0);
            let mut chosen: Option<i32> = None;
            ui.column()
                .w_fill()
                .h(list_h)
                .bg_surface()
                .bordered()
                .rounded_md()
                .overflow_hidden()
                .children(|ui| {
                    ui.list(app.fallback_chain.len())
                        .row_height(58.0)
                        .fill()
                        .show(|ui, idx| {
                            let item = &app.fallback_chain[idx];
                            let global_idx = primary_len + idx as i32;
                            let title = format!("{}. {}", idx + 1, item.name);
                            if model_option_row(
                                ui,
                                &title,
                                &item.detail,
                                app.chain_index == global_idx,
                                true,
                            ) {
                                chosen = Some(global_idx);
                            }
                        });
                });
            if let Some(i) = chosen {
                app.chain_index = i;
            }
        } else {
            caption(ui, "暂无备用接口。");
        }

        // Candidate picker
        if !app.available_translation_api_names.is_empty() {
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                select_index_strings(
                    ui,
                    &mut app.candidate_api_index,
                    &app.available_translation_api_names,
                    Some(Sizing::FILL),
                    false,
                );
                if ActionBtn::new("加入主力")
                    .icon("plus")
                    .tooltip("并行分配翻译批次，尝试接手其他主力接口失败的条目")
                    .enabled(app.candidate_api_index >= 0)
                    .show(ui)
                {
                    app.invoke_action("chain-add-primary", "");
                }
                if ActionBtn::new("加入备用")
                    .icon("plus")
                    .tooltip("主力接口尝试失败后，按备用接口顺序回退")
                    .enabled(app.candidate_api_index >= 0 && !app.primary_chain.is_empty())
                    .show(ui)
                {
                    app.invoke_action("chain-add-fallback", "");
                }
            });
        }

        ui.separator();

        // Adaptation token budget
        ui.row().gap(6).items_center().children(|ui| {
            ui.text("智能适配预算").font_semibold();
            help_button(
                ui,
                "budget-help",
                "智能适配预算",
                "每次智能适配运行的 Token 预算上限（1,000–20,000,000）。预算用尽时暂停并保存进度。",
            );
        });
        ui.row().w_fill().gap(10).items_center().children(|ui| {
            ui.text_input(&mut app.budget).w_fill();
            let preview = app.budget_preview();
            token_caption(ui, &preview);
        });
    });
}

pub fn render_project_settings(ui: &mut Ui<'_>, app: &mut AppState) {
    let t = ui.theme();
    ui.column().w_fill().max_w(840).gap(16).children(|ui| {
        // Card 1: 模型与预算
        ui.card().w_fill().p(16).children(|ui| {
            ui.column().w_fill().gap(12).children(|ui| {
                ui.row().w_fill().gap(12).items_center().children(|ui| {
                    ui.row().gap(6).items_center().w_fill().children(|ui| {
                        ui.text("模型与预算").text_size(17).font_semibold();
                        help_button(
                            ui,
                            "project-model-help",
                            "模型与预算",
                            "未单独配置的项自动使用全局设置，修改后仅对当前项目生效。",
                        );
                    });
                    if ActionBtn::new("管理全局配置")
                        .icon("sliders")
                        .compact(true)
                        .show(ui)
                    {
                        app.invoke_action("navigate", "apis");
                    }
                });
                render_api_selection(ui, app, true);
            });
        });

        // Card 2: 翻译语言与术语
        ui.card().w_fill().p(16).children(|ui| {
            ui.column().w_fill().gap(10).children(|ui| {
                ui.text("翻译语言与术语").text_size(17).font_semibold();
                caption(ui, "目标语言");
                ui.text_input(&mut app.language).w_fill();
                caption(ui, "翻译风格");
                ui.textarea(&mut app.style).w_fill().h(70);

                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    let count_suffix = if app.terminology_count > 0 {
                        format!(" · 共 {} 条", app.terminology_count)
                    } else {
                        String::new()
                    };
                    let header = format!(
                        "术语表（{}{}）",
                        if app.terminology_is_object {
                            "JSON 对象"
                        } else {
                            "每行：原文=译文"
                        },
                        count_suffix
                    );
                    caption(ui, &header);
                    ui.spacer();
                    let ready = !app.terminology_extracting && app.terminology_ready_count > 0;
                    let btn_label = if app.terminology_extracting {
                        "正在提取术语…".to_owned()
                    } else if app.terminology_ready_count > 0 {
                        format!("查看候选术语 ({})", app.terminology_ready_count)
                    } else {
                        "自动提取术语".to_owned()
                    };
                    let btn_tip = if app.terminology_extracting {
                        "正在后台提取术语，可继续其他操作；可在底部任务栏停止".to_owned()
                    } else if app.terminology_ready_count > 0 {
                        format!("查看并合并已提取的 {} 条候选术语", app.terminology_ready_count)
                    } else if !app.has_json_batch_api {
                        "当前项目未配置批量 JSON 格式的翻译 API，可手动添加术语".to_owned()
                    } else if !app.has_workbench_text() {
                        "提取出游戏文本后即可自动提取术语".to_owned()
                    } else {
                        "在后台使用批量 JSON 翻译 API 提取角色名与专有名词".to_owned()
                    };
                    if ActionBtn::new(&btn_label)
                        .icon("sparkles")
                        .compact(true)
                        .checked(ready)
                        .enabled(ready || app.can_extract_terminology())
                        .tooltip(&btn_tip)
                        .show(ui)
                    {
                        if ready {
                            app.invoke_action("terminology-review", "");
                        } else {
                            app.invoke_action("terminology-extract", "");
                        }
                    }
                });

                if ui.textarea(&mut app.terminology).w_fill().h(120).changed() {
                    app.terminology_edited = true;
                }

                if app.terminology_affected_count > 0 {
                    ui.row()
                        .w_fill()
                        .px(10)
                        .py(6)
                        .gap(8)
                        .items_center()
                        .bg(accent_tint(&t))
                        .rounded_md()
                        .children(|ui| {
                            ui.text(format!(
                                "术语表已更新：有 {} 条已译文本包含变更的术语。",
                                app.terminology_affected_count
                            ))
                            .text_sm()
                            .w_fill();
                            if ActionBtn::new("去工作台选中")
                                .icon("check-square")
                                .compact(true)
                                .show(ui)
                            {
                                app.invoke_action("terminology-select-affected", "");
                            }
                            if icon_button(ui, "close", "关闭提示", true, false, false, false) {
                                app.invoke_action("terminology-dismiss-affected", "");
                            }
                        });
                }

                ui.row().w_fill().gap(16).items_center().children(|ui| {
                    ui.text("每批文本数");
                    ui.number_input(&mut app.batch_size, 1..=80).w(100);
                    ui.spacer();
                });

                ui.row().w_fill().pt(4).gap(8).children(|ui| {
                    if ActionBtn::new("保存项目设置")
                        .icon("save")
                        .primary(true)
                        .show(ui)
                    {
                        app.invoke_action("save-project-settings", "");
                    }
                    ui.spacer();
                });
            });
        });

        // Card 3: Cleanup
        ui.card().w_fill().p(16).children(|ui| {
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                if ActionBtn::new("清理项目文件…")
                    .icon("trash")
                    .danger(true)
                    .enabled(!app.busy)
                    .show(ui)
                {
                    app.invoke_action("cleanup-dialog", "");
                }
                help_button(
                    ui,
                    "cleanup-help",
                    "清理项目文件",
                    "按类别清理适配工作文件、原文资源副本、历史补丁和日志。项目记录、提取文本、译文、校对数据和当前补丁始终保留。",
                );
                if app.source_materials_cleared {
                    caption(ui, "原文工作资源已清理");
                }
                ui.spacer();
            });
        });
    });
}

pub fn render_global_apis(ui: &mut Ui<'_>, app: &mut AppState) {
    ui.column().fill().gap(14).children(|ui| {
        ui.text("模型配置").text_size(24).font_semibold();
        ui.scroll().fill().children(|ui| {
            ui.column().w_fill().max_w(840).gap(16).pr(8).children(|ui| {
                // Card 1: API profile list + CRUD + test controls
                ui.card().w_fill().p(16).children(|ui| {
                    ui.column().w_fill().gap(12).children(|ui| {
                        ui.row().w_fill().gap(8).items_center().children(|ui| {
                            if ActionBtn::new("新增配置")
                                .icon("plus")
                                .primary(true)
                                .enabled(!app.api_testing)
                                .show(ui)
                            {
                                app.invoke_action("api-add", "");
                            }
                            if !app.apis.is_empty() {
                                let can_mod = !app.api_id.is_empty() && !app.api_testing;
                                if ActionBtn::new("编辑")
                                    .icon("edit")
                                    .tooltip("编辑所选模型配置")
                                    .enabled(can_mod)
                                    .show(ui)
                                {
                                    let id = app.api_id.clone();
                                    app.invoke_action("api-edit", id);
                                }
                                if ActionBtn::new("复制")
                                    .icon("copy")
                                    .tooltip("复制所选模型配置")
                                    .enabled(can_mod)
                                    .show(ui)
                                {
                                    let id = app.api_id.clone();
                                    app.invoke_action("api-copy", id);
                                }
                                if ActionBtn::new("删除")
                                    .icon("trash")
                                    .danger(true)
                                    .tooltip("删除所选模型配置")
                                    .enabled(can_mod)
                                    .show(ui)
                                {
                                    let id = app.api_id.clone();
                                    app.invoke_action("api-delete-dialog", id);
                                }
                            }
                            ui.spacer();
                        });

                        if !app.apis.is_empty() {
                            let list_h = (2.0 + app.apis.len() as f32 * 58.0).min(210.0);
                            let mut picked: Option<String> = None;
                            let current = app.api_id.clone();
                            let enabled = !app.api_testing;
                            ui.column()
                                .w_fill()
                                .h(list_h)
                                .bg_surface()
                                .bordered()
                                .rounded_md()
                                .overflow_hidden()
                                .children(|ui| {
                                    ui.list(app.apis.len())
                                        .row_height(58.0)
                                        .fill()
                                        .show(|ui, idx| {
                                            let api = &app.apis[idx];
                                            if model_option_row(
                                                ui,
                                                &api.name,
                                                &api.detail,
                                                current == api.id,
                                                enabled,
                                            ) {
                                                picked = Some(api.id.clone());
                                            }
                                        });
                                });
                            if let Some(id) = picked {
                                app.api_id = id;
                                app.api_test_result.clear();
                            }
                            render_api_test_controls(ui, app);
                        } else {
                            caption(ui, "尚未添加模型配置。第一份配置同时用作分析和翻译的全局默认。");
                        }
                    });
                });

                // Card 2: Global default assignment & budget
                ui.card().w_fill().p(16).children(|ui| {
                    ui.column().w_fill().gap(12).children(|ui| {
                        ui.row().gap(6).items_center().children(|ui| {
                            ui.text("全局默认分配与预算").text_size(17).font_semibold();
                            help_button(
                                ui,
                                "global-defaults-help",
                                "全局默认分配与预算",
                                "项目未单独配置的项自动使用这里的全局设置。修改后用于后续任务，无需重启。",
                            );
                        });
                        render_api_selection(ui, app, false);
                        ui.row().w_fill().pt(4).gap(8).children(|ui| {
                            if ActionBtn::new("保存默认预算")
                                .icon("save")
                                .primary(true)
                                .show(ui)
                            {
                                app.invoke_action("save-defaults", "");
                            }
                            ui.spacer();
                        });
                    });
                });
            });
        });
    });
}

pub fn render_app_settings(ui: &mut Ui<'_>, app: &mut AppState) {
    let t = ui.theme();
    ui.scroll().fill().children(|ui| {
        ui.column().w_fill().max_w(820).gap(16).pr(8).children(|ui| {
            ui.text("程序设置").text_size(24).font_semibold();

            // Card 1: 数据保存位置
            ui.card().w_fill().p(16).children(|ui| {
                ui.column().w_fill().gap(10).children(|ui| {
                    ui.row().gap(6).items_center().children(|ui| {
                        ui.text("数据保存位置").font_semibold();
                        help_button(
                            ui,
                            "data-dir-help",
                            "数据保存位置",
                            "更换位置时可以迁移现有数据，也可以直接切换目录。运行中的任务会先暂停并保存进度，切换完成后立即生效。",
                        );
                    });
                    ui.text_input(&mut app.data_directory).read_only().w_fill();
                    ui.row().w_fill().gap(8).children(|ui| {
                        if ActionBtn::new("更换保存位置…").icon("folder").show(ui) {
                            app.invoke_action("directory-dialog", "");
                        }
                        if ActionBtn::new("打开数据目录").icon("folder-open").show(ui) {
                            app.invoke_action("open", "data");
                        }
                        ui.spacer();
                    });
                });
            });

            // Card 2: 游戏启动
            ui.card().w_fill().p(16).children(|ui| {
                ui.column().w_fill().gap(14).children(|ui| {
                    ui.text("游戏启动").font_semibold();
                    ui.row().w_fill().gap(10).items_center().children(|ui| {
                        caption(ui, "默认启动方式");
                        select_index_strings(
                            ui,
                            &mut app.default_launch_method,
                            &app.launch_methods,
                            Some(Sizing::FILL),
                            false,
                        );
                    });
                    if app.launch_methods.len() > 1 {
                        caption(ui, "Locale Emulator 程序");
                        ui.row().w_fill().gap(8).items_center().children(|ui| {
                            ui.text_input(&mut app.locale_emulator_path)
                                .placeholder("选择已安装的 LEProc.exe")
                                .w_fill();
                            if ActionBtn::new("浏览…").icon("folder").show(ui) {
                                app.invoke_action("browse-locale-emulator", "");
                            }
                        });
                    }
                });
            });

            // Card 3: 并发与执行隔离
            ui.card().w_fill().p(16).children(|ui| {
                ui.column().w_fill().gap(14).children(|ui| {
                    ui.row().w_fill().gap(16).items_center().children(|ui| {
                        ui.row().gap(6).items_center().w_fill().children(|ui| {
                            ui.text("同时翻译的游戏数量").font_semibold();
                            help_button(
                                ui,
                                "concurrency-help",
                                "同时翻译的游戏数量",
                                "允许并行执行翻译任务的最大项目数（1–8）。",
                            );
                        });
                        ui.number_input(&mut app.concurrency, 1..=8).w(100);
                    });
                    ui.separator();
                    ui.row().w_fill().gap(6).items_center().children(|ui| {
                        ui.icon(icon_for("shield"))
                            .size(16)
                            .text_color(if app.isolate_llm_execution {
                                t.success
                            } else {
                                t.warning
                            });
                        ui.checkbox(&mut app.isolate_llm_execution, "LLM 执行隔离")
                            .disabled(!app.isolation_supported);
                        help_button(
                            ui,
                            "isolation-help",
                            "LLM 执行隔离",
                            if app.isolation_supported {
                                "默认开启。隔离环境限制模型生成的脚本和适配器可以读写的文件。关闭后，它们将以当前用户权限运行，可能泄露、修改或删除文件。保存后对后续执行生效。"
                            } else {
                                "当前平台不支持执行隔离。模型生成的脚本和适配器会以当前用户权限运行。"
                            },
                        );
                        if !app.isolation_supported {
                            caption(ui, "当前平台不支持");
                        }
                        ui.spacer();
                    });
                });
            });

            ui.row().w_fill().gap(8).children(|ui| {
                if ActionBtn::new("保存程序设置")
                    .icon("save")
                    .primary(true)
                    .show(ui)
                {
                    app.invoke_action("save-application", "");
                }
                ui.spacer();
            });
        });
    });
}
