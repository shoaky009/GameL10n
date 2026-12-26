//! Global engine library and engine details.

use cpui::Ui;

use crate::{
    state::{AppState, CATALOG_ROW_HEIGHT},
    ui_contract::page_arg,
    views::widgets::{
        ActionBtn, caption, icon_button, link_button, report_text, select_index_strs,
        selectable_row, status_dot, tab_item,
    },
};

const SOURCE_FILTERS: [&str; 4] = ["全部来源", "内置", "扩展", "仅历史记录"];
const ENABLED_FILTERS: [&str; 3] = ["全部状态", "已启用", "已停用"];
const SORT_OPTIONS: [&str; 3] = ["名称", "最近更新", "兼容游戏数"];

pub fn render(ui: &mut Ui<'_>, app: &mut AppState) {
    let t = ui.theme();
    ui.column().fill().gap(12).children(|ui| {
        // Header
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            ui.text("全局引擎库").text_size(24).font_semibold().w_fill();
            if icon_button(ui, "refresh", "刷新全局引擎库", true, false, false, false) {
                app.invoke_action("catalog-refresh", "");
            }
        });

        // Search & filter bar
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            let search = ui
                .text_input(&mut app.catalog_query)
                .placeholder("搜索引擎、模板或兼容游戏")
                .w_fill()
                .response();
            if search.changed() {
                app.invoke_action("catalog", page_arg::FIRST);
            }
            if !app.catalog_query.is_empty()
                && icon_button(ui, "close", "清空搜索", true, false, false, false)
            {
                app.catalog_query.clear();
                app.invoke_action("catalog", page_arg::FIRST);
            }
            if select_index_strs(ui, &mut app.catalog_filter, &SOURCE_FILTERS, None) {
                app.invoke_action("catalog", page_arg::FIRST);
            }
            if select_index_strs(ui, &mut app.catalog_enabled_filter, &ENABLED_FILTERS, None) {
                app.invoke_action("catalog", page_arg::FIRST);
            }
            if select_index_strs(ui, &mut app.catalog_sort, &SORT_OPTIONS, None) {
                app.invoke_action("catalog", page_arg::FIRST);
            }
        });

        // Split: Left engine list + Right detail tabs
        ui.row().fill().gap(16).children(|ui| {
            // Left 304px ListPanel
            ui.column()
                .w(304)
                .h_fill()
                .bg_surface()
                .bordered()
                .rounded_md()
                .overflow_hidden()
                .children(|ui| {
                    ui.row().w_fill().p(8).gap(6).items_center().children(|ui| {
                        if icon_button(
                            ui,
                            "list-checks",
                            if app.catalog_multi {
                                "退出多选模式"
                            } else {
                                "批量多选引擎（也支持 Ctrl / Shift 点击）"
                            },
                            true,
                            app.catalog_multi,
                            false,
                            false,
                        ) {
                            app.catalog_multi = !app.catalog_multi;
                        }
                        if ActionBtn::new("启用所选")
                            .icon("check")
                            .compact(true)
                            .enabled(!app.engine_id.is_empty())
                            .show(ui)
                        {
                            app.invoke_action("engine-enable", "true");
                        }
                        if ActionBtn::new("停用所选")
                            .icon("pause")
                            .compact(true)
                            .enabled(!app.engine_id.is_empty())
                            .show(ui)
                        {
                            app.invoke_action("engine-enable", "false");
                        }
                        ui.spacer();
                    });

                    ui.separator();

                    let mut clicked_engine: Option<(&'static str, String)> = None;
                    let shift = ui.input().shift;
                    let cmd_or_ctrl = ui.input().command;
                    let multi = app.catalog_multi;
                    let count = app.engines.len();
                    let list_resp =
                        ui.list(count)
                            .row_height(CATALOG_ROW_HEIGHT)
                            .fill()
                            .show(|ui, idx| {
                                let engine = &app.engines[idx];
                                let (_, resp) = selectable_row(
                                    ui,
                                    Some(CATALOG_ROW_HEIGHT),
                                    engine.selected,
                                    |ui| {
                                        ui.column()
                                            .fill()
                                            .pl(if engine.selected { 9 } else { 12 })
                                            .pr(12)
                                            .gap(4)
                                            .justify_center()
                                            .children(|ui| {
                                                ui.row().w_fill().gap(6).items_center().children(
                                                    |ui| {
                                                        status_dot(
                                                            ui,
                                                            7.0,
                                                            if engine.enabled {
                                                                t.success
                                                            } else {
                                                                t.muted_foreground
                                                            },
                                                        );
                                                        ui.text(&engine.name)
                                                            .font_semibold()
                                                            .truncate()
                                                            .w_fill();
                                                    },
                                                );
                                                ui.text(&engine.detail)
                                                    .text_sm()
                                                    .muted()
                                                    .truncate();
                                            });
                                    },
                                );
                                if resp.clicked() {
                                    let act = if shift {
                                        "engine-range"
                                    } else if cmd_or_ctrl || multi {
                                        "engine-toggle"
                                    } else {
                                        "engine"
                                    };
                                    clicked_engine = Some((act, engine.id.clone()));
                                }
                            });
                    if let Some(target) = app.pending_catalog_scroll_y.take() {
                        ui.set_scroll_offset(&list_resp, target);
                    }
                    app.catalog_scroll_y = ui.scroll_offset(&list_resp);
                    if let Some((act, id)) = clicked_engine {
                        app.invoke_action(act, id);
                    }

                    ui.separator();

                    // Footer pagination
                    ui.row()
                        .w_fill()
                        .pl(12)
                        .pr(8)
                        .py(6)
                        .gap(4)
                        .items_center()
                        .children(|ui| {
                            let count_text = if app.catalog_total <= 100 {
                                format!("共 {} 个", app.catalog_total)
                            } else {
                                format!(
                                    "{}–{} / {}",
                                    app.catalog_offset + 1,
                                    app.catalog_offset + app.engines.len() as i32,
                                    app.catalog_total
                                )
                            };
                            ui.text(count_text).text_sm().muted().w_fill();
                            if app.catalog_total > 100 {
                                if icon_button(
                                    ui,
                                    "chevron-left",
                                    "上一页",
                                    app.catalog_offset > 0,
                                    false,
                                    false,
                                    false,
                                ) {
                                    app.invoke_action("catalog", page_arg::PREVIOUS);
                                }
                                if icon_button(
                                    ui,
                                    "chevron-right",
                                    "下一页",
                                    app.catalog_offset + 100 < app.catalog_total,
                                    false,
                                    false,
                                    false,
                                ) {
                                    app.invoke_action("catalog", page_arg::NEXT);
                                }
                            }
                        });
                });

            // Right detail pane
            ui.column().fill().gap(10).children(|ui| {
                ui.text(if app.engine_name.is_empty() {
                    "选择引擎或资源模板"
                } else {
                    &app.engine_name
                })
                .text_size(20)
                .font_semibold();

                // 4 tabs
                ui.column().w_fill().gap(0).children(|ui| {
                    ui.row().w_fill().gap(4).children(|ui| {
                        if tab_item(
                            ui,
                            "概览",
                            Some("info"),
                            app.engine_tab == 0,
                            false,
                            t.accent,
                        ) {
                            app.engine_tab = 0;
                        }
                        if tab_item(
                            ui,
                            "版本",
                            Some("package"),
                            app.engine_tab == 1,
                            false,
                            t.accent,
                        ) {
                            app.engine_tab = 1;
                        }
                        if tab_item(
                            ui,
                            "兼容游戏",
                            Some("gamepad"),
                            app.engine_tab == 2,
                            false,
                            t.accent,
                        ) {
                            app.engine_tab = 2;
                        }
                        if tab_item(
                            ui,
                            "相关经验",
                            Some("book"),
                            app.engine_tab == 3,
                            false,
                            t.accent,
                        ) {
                            app.engine_tab = 3;
                        }
                        ui.spacer();
                    });
                    ui.separator();
                });

                match app.engine_tab {
                    0 => {
                        ui.scroll().fill().children(|ui| {
                            ui.column().w_fill().gap(12).pr(6).children(|ui| {
                                if !app.engine_summary.is_empty() {
                                    report_text(ui, &app.engine_summary);
                                }
                                if app.engine_deletable {
                                    ui.row().w_fill().gap(8).children(|ui| {
                                        if ActionBtn::new("删除引擎…")
                                            .icon("trash")
                                            .danger(true)
                                            .show(ui)
                                        {
                                            let id = app.engine_id.clone();
                                            app.invoke_action("engine-delete-dialog", id);
                                        }
                                        ui.spacer();
                                    });
                                }
                            });
                        });
                    }
                    1 => {
                        ui.column().fill().gap(10).children(|ui| {
                            let mut picked_version: Option<String> = None;
                            let selected_ver = app.version_id.clone();
                            ui.column()
                                .fill()
                                .bg_surface()
                                .bordered()
                                .rounded_md()
                                .overflow_hidden()
                                .children(|ui| {
                                    ui.list(app.versions.len()).row_height(64.0).fill().show(
                                        |ui, idx| {
                                            let version = &app.versions[idx];
                                            let is_sel = selected_ver == version.id;
                                            let (_, resp) =
                                                selectable_row(ui, Some(64.0), is_sel, |ui| {
                                                    ui.column()
                                                        .fill()
                                                        .pl(if is_sel { 9 } else { 12 })
                                                        .pr(12)
                                                        .gap(3)
                                                        .justify_center()
                                                        .children(|ui| {
                                                            ui.text(&version.name)
                                                                .font_semibold()
                                                                .truncate();
                                                            ui.text(&version.detail)
                                                                .text_sm()
                                                                .muted()
                                                                .truncate();
                                                        });
                                                });
                                            if resp.clicked() {
                                                picked_version = Some(version.id.clone());
                                            }
                                        },
                                    );
                                });
                            if let Some(ver) = picked_version {
                                app.invoke_action("version", ver);
                            }

                            if !app.version_detail.is_empty() {
                                caption(ui, &app.version_detail);
                            }

                            ui.row().w_fill().gap(8).items_center().children(|ui| {
                                let has_ver = !app.version_id.is_empty();
                                if ActionBtn::new("打开所在文件夹")
                                    .icon("folder-open")
                                    .enabled(has_ver)
                                    .show(ui)
                                {
                                    app.invoke_action("open", "version");
                                }
                                if ActionBtn::new("验证发布包…")
                                    .icon("check-square")
                                    .enabled(has_ver)
                                    .show(ui)
                                {
                                    app.invoke_action("verify-version", "");
                                }
                                if ActionBtn::new("删除版本…")
                                    .icon("trash")
                                    .danger(true)
                                    .enabled(has_ver)
                                    .show(ui)
                                {
                                    app.invoke_action("version-delete-dialog", "");
                                }
                                ui.spacer();
                            });
                        });
                    }
                    2 => {
                        ui.column().fill().gap(8).children(|ui| {
                            if ui
                                .text_input(&mut app.compatible_query)
                                .placeholder("筛选游戏名称或版本")
                                .w_fill()
                                .changed()
                            {
                                app.invoke_action("compatible-games", "");
                            }
                            let mut open_project: Option<String> = None;
                            ui.scroll().fill().children(|ui| {
                                ui.column().w_fill().gap(0).children(|ui| {
                                    for game in &app.games {
                                        ui.column().w_fill().min_h(74).p(8).gap(4).children(|ui| {
                                            if link_button(ui, &game.name, true, "") {
                                                open_project = Some(game.id.clone());
                                            }
                                            caption(ui, &game.detail);
                                            ui.separator();
                                        });
                                    }
                                });
                            });
                            if let Some(id) = open_project {
                                app.invoke_action("project-reference", id);
                            }
                        });
                    }
                    3 => {
                        ui.column().fill().gap(8).children(|ui| {
                            if !app.knowledge.is_empty() {
                                let mut picked_k: Option<String> = None;
                                let active_k = app.knowledge_id.clone();
                                ui.scroll().w_fill().max_h(170).children(|ui| {
                                    ui.column().w_fill().gap(4).pr(4).children(|ui| {
                                        for k in &app.knowledge {
                                            let is_sel = active_k == k.id;
                                            ui.column()
                                                .w_fill()
                                                .border(
                                                    1,
                                                    if is_sel {
                                                        t.accent.alpha(0.45)
                                                    } else {
                                                        t.border
                                                    },
                                                )
                                                .rounded_md()
                                                .overflow_hidden()
                                                .children(|ui| {
                                                    let (_, resp) =
                                                        selectable_row(ui, None, is_sel, |ui| {
                                                            ui.column()
                                                                .w_fill()
                                                                .p(12)
                                                                .gap(4)
                                                                .children(|ui| {
                                                                    ui.text(&k.name);
                                                                    caption(ui, &k.detail);
                                                                });
                                                        });
                                                    if resp.clicked() {
                                                        picked_k = Some(k.id.clone());
                                                    }
                                                });
                                        }
                                    });
                                });
                                if let Some(id) = picked_k {
                                    app.invoke_action("knowledge", id);
                                }
                            }

                            let label = if app.engine_enabled {
                                "用于后续智能识别与适配"
                            } else {
                                "启用所属引擎后用于智能识别与适配"
                            };
                            if ui
                                .checkbox(&mut app.knowledge_enabled, label)
                                .disabled(app.knowledge_id.is_empty())
                                .changed()
                            {
                                app.invoke_action("knowledge-enable", "");
                            }

                            let mut open_origin: Option<String> = None;
                            ui.scroll().fill().children(|ui| {
                                ui.column().w_fill().gap(12).pr(6).children(|ui| {
                                    if !app.knowledge_origins.is_empty() {
                                        ui.column().w_fill().gap(8).children(|ui| {
                                            ui.text("来源项目").font_semibold();
                                            for origin in &app.knowledge_origins {
                                                if link_button(
                                                    ui,
                                                    &origin.name,
                                                    !origin.id.is_empty(),
                                                    "",
                                                ) {
                                                    open_origin = Some(origin.id.clone());
                                                }
                                            }
                                        });
                                    }
                                    if !app.knowledge_content.is_empty() {
                                        report_text(ui, &app.knowledge_content);
                                    }
                                });
                            });
                            if let Some(id) = open_origin {
                                app.invoke_action("project-reference", id);
                            }
                        });
                    }
                    _ => {}
                }
            });
        });
    });
}
