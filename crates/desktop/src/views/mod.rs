//! Desktop window layout and page routing.

pub mod about;
pub mod catalog;
pub mod dialogs;
pub mod log_panel;
pub mod metrics;
pub mod project;
pub mod settings;
pub mod token_chart;
pub mod widgets;
pub mod workbench;

use std::time::Duration;

use cpui::{CursorIcon, Key, Shortcut, Sizing, Ui};

use crate::{
    app::Context,
    font_feedback_ui,
    log_ui::LogSearch,
    recognition_ui,
    state::{AppState, LogMatch, PROJECT_ROW_HEIGHT},
    ui_contract::{page, project_tab},
};
use widgets::{
    ActionBtn, TRANSPARENT, accent_tint, badge, caption, copy_button, icon_button, icon_for,
    link_button, nav_button, selectable_row, status_dot, tab_item,
};

const FONT_SAMPLE_DEBOUNCE: Duration = Duration::from_millis(180);
const METRICS_AUTO_REFRESH: Duration = Duration::from_secs(30);

/// View-local interaction state retained between frames.
pub struct ViewState {
    pub logs_expanded: bool,
    pub log_search: LogSearch,
    pub log_search_open: bool,
    pub log_search_query: String,
    pub log_match: LogMatch,
    pub log_search_focus_request: bool,
    pub log_search_scroll_request: bool,
    pub log_follow_tail: bool,
    pub log_last_project_id: String,
    pub log_last_text: String,
    pub editor_details_open: bool,
    pub last_editor_id: String,
    pub last_candidate: String,
    pub workbench_focus_search: bool,
    pub font_dialog_was_open: bool,
    pub font_sample_debounce_deadline: Option<Duration>,
    pub last_metrics_auto_refresh: Option<Duration>,
    pub last_project_scroll_key: (String, i32),
    pub last_modal: String,
    pub token_chart_selected: i32,
    pub token_chart_hovered: i32,
    pub last_token_points_len: usize,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            logs_expanded: true,
            log_search: LogSearch::default(),
            log_search_open: false,
            log_search_query: String::new(),
            log_match: LogMatch::default(),
            log_search_focus_request: false,
            log_search_scroll_request: false,
            log_follow_tail: true,
            log_last_project_id: String::new(),
            log_last_text: String::new(),
            editor_details_open: false,
            last_editor_id: String::new(),
            last_candidate: String::new(),
            workbench_focus_search: false,
            font_dialog_was_open: false,
            font_sample_debounce_deadline: None,
            last_metrics_auto_refresh: None,
            last_project_scroll_key: (String::new(), 0),
            last_modal: String::new(),
            token_chart_selected: -1,
            token_chart_hovered: -1,
            last_token_points_len: 0,
        }
    }
}

pub fn render(ui: &mut Ui<'_>, app: &mut AppState, view: &mut ViewState, ctx: Option<&Context>) {
    // Release font sample caches whenever the adapt/patch-repair dialog closes.
    let font_open = app.font_dialog_open();
    if view.font_dialog_was_open && !font_open {
        view.font_sample_debounce_deadline = None;
        if let Some(ctx) = ctx {
            font_feedback_ui::release_font_samples(ctx);
        }
    }
    view.font_dialog_was_open = font_open;

    // Fire debounced font-sample query after 180ms.
    if let Some(deadline) = view.font_sample_debounce_deadline {
        let now = ui.elapsed();
        if now >= deadline {
            view.font_sample_debounce_deadline = None;
            let q = app.font_sample_query.clone();
            app.invoke_action("font-sample-query", q);
        } else {
            ui.request_repaint_after(deadline.saturating_sub(now));
        }
    }

    // Periodic 30s auto-refresh while on ConsumptionMetrics page with no modal open.
    if app.page == page::METRICS && app.modal.is_empty() {
        let now = ui.elapsed();
        match view.last_metrics_auto_refresh {
            None => {
                view.last_metrics_auto_refresh = Some(now);
                ui.request_repaint_after(METRICS_AUTO_REFRESH);
            }
            Some(last) => {
                let elapsed = now.saturating_sub(last);
                if elapsed >= METRICS_AUTO_REFRESH {
                    view.last_metrics_auto_refresh = Some(now);
                    app.invoke_action("metrics", "auto");
                    ui.request_repaint_after(METRICS_AUTO_REFRESH);
                } else {
                    ui.request_repaint_after(METRICS_AUTO_REFRESH.saturating_sub(elapsed));
                }
            }
        }
    } else {
        view.last_metrics_auto_refresh = None;
    }

    let log_panel_visible = app.page == page::PROJECT && !app.project_id.is_empty();
    if !log_panel_visible {
        view.log_search_open = false;
    }

    // Global log search shortcuts (Ctrl+F / Esc) when log panel is visible and no modal is open.
    if log_panel_visible && app.modal.is_empty() {
        let shortcuts = &ui.input().shortcuts;
        if shortcuts.contains(&Shortcut::new('f').ctrl())
            || shortcuts.contains(&Shortcut::command('f'))
        {
            view.log_search_open = true;
            view.log_search_focus_request = true;
            if !view.logs_expanded {
                view.logs_expanded = true;
            }
        } else if view.log_search_open && ui.key_pressed(Key::Escape) {
            view.log_search_open = false;
            view.log_search_focus_request = false;
        }
    }

    let show_task_feedback = app.busy
        || app.review_running
        || app.terminology_extracting
        || (!app.project_id.is_empty()
            && (app.terminology_ready_count > 0 || !app.terminology_extract_message.is_empty()))
        || !app.activity.is_empty()
        || !app.error.is_empty()
        || !app.recognition_failure_message.is_empty();

    let (_, viewport_h) = ui.window_size();
    let log_body_height = (viewport_h
        - if show_task_feedback { 640.0 } else { 580.0 }
        - if view.log_search_open { 36.0 } else { 0.0 })
    .clamp(84.0, 136.0);

    let t = ui.theme();
    ui.row()
        .fill()
        .p(16)
        .gap(20)
        .bg(t.background)
        .children(|ui| {
            render_sidebar(ui, app);

            ui.column().fill().gap(8).children(|ui| {
                match app.page {
                    page::PROJECT => render_project_area(ui, app, view),
                    page::APIS if app.settings_ready() => settings::render_global_apis(ui, app),
                    page::CATALOG => catalog::render(ui, app),
                    page::METRICS => metrics::render(ui, app, view),
                    page::SETTINGS if app.settings_ready() => {
                        settings::render_app_settings(ui, app)
                    }
                    page::ABOUT => about::render(ui, app),
                    _ => {
                        ui.column().fill().children(|_| {});
                    }
                }

                if show_task_feedback {
                    project::render_task_feedback(ui, app, view);
                }
                if log_panel_visible {
                    // The workbench and task feedback change the number of containers above the log.
                    ui.key("project-log", |ui| {
                        log_panel::render(ui, app, view, log_body_height);
                    });
                }
            });
        });

    if !app.modal.is_empty() {
        dialogs::render(ui, app, view, ctx);
    } else {
        view.last_modal.clear();
    }
}

pub(crate) fn schedule_font_sample_debounce(ui: &mut Ui<'_>, view: &mut ViewState) {
    view.font_sample_debounce_deadline = Some(ui.elapsed() + FONT_SAMPLE_DEBOUNCE);
    ui.request_repaint_after(FONT_SAMPLE_DEBOUNCE);
}

fn add_game_label(app: &AppState) -> &'static str {
    if app.can_add_app_bundle {
        "添加游戏（文件夹或 .app）"
    } else {
        "添加游戏目录"
    }
}

fn render_sidebar(ui: &mut Ui<'_>, app: &mut AppState) {
    let t = ui.theme();
    let add_label = add_game_label(app);
    ui.column().w(244).h_fill().gap(8).children(|ui| {
        // Header row
        ui.row().w_fill().gap(4).items_center().children(|ui| {
            ui.text("游戏项目").text_size(18).font_semibold().w_fill();
            if icon_button(
                ui,
                "plus",
                add_label,
                app.ready && !app.adding_game,
                false,
                false,
                true,
            ) {
                app.invoke_action("browse", "");
            }
            if icon_button(
                ui,
                "list-checks",
                if app.multi_projects {
                    "取消多选"
                } else {
                    "批量选择项目"
                },
                true,
                app.multi_projects,
                false,
                false,
            ) {
                app.invoke_action(
                    "project-selection",
                    if app.multi_projects {
                        "cancel"
                    } else {
                        "start"
                    },
                );
            }
            if icon_button(
                ui,
                "trash",
                if app.multi_projects {
                    "移除所选项目"
                } else {
                    "移除当前项目"
                },
                if app.multi_projects {
                    app.selected_projects > 0
                } else {
                    !app.project_id.is_empty()
                },
                false,
                true,
                false,
            ) {
                app.invoke_action("remove-dialog", "");
            }
        });

        // Project ListPanel
        ui.column()
            .w_fill()
            .h_fill()
            .bg_surface()
            .bordered()
            .rounded_md()
            .overflow_hidden()
            .children(|ui| {
                // Search & filter header
                ui.column().w_fill().p(8).gap(6).children(|ui| {
                    ui.row().w_fill().gap(4).items_center().children(|ui| {
                        let resp = ui
                            .text_input(&mut app.project_query)
                            .placeholder("搜索名称或路径")
                            .w_fill()
                            .response();
                        if resp.changed() {
                            app.invoke_action("projects", "");
                        }
                        if !app.project_query.is_empty()
                            && icon_button(ui, "close", "清空搜索", true, false, false, false)
                        {
                            app.project_query.clear();
                            app.invoke_action("projects", "");
                        }
                    });

                    if app.multi_projects {
                        ui.row()
                            .w_fill()
                            .h(30)
                            .px(8)
                            .gap(6)
                            .items_center()
                            .rounded_sm()
                            .bg(accent_tint(&t))
                            .children(|ui| {
                                ui.text(format!("已选 {} 项", app.selected_projects))
                                    .text_sm()
                                    .font_semibold()
                                    .text_color(t.accent)
                                    .w_fill();
                                if link_button(ui, "取消", true, "") {
                                    app.invoke_action("project-selection", "cancel");
                                }
                            });
                    }

                    // 4-tab filter strip
                    ui.row().w_fill().gap(4).children(|ui| {
                        for (idx, label) in ["全部", "进行中", "已完成", "归档"].iter().enumerate()
                        {
                            let idx_i32 = idx as i32;
                            let active = app.project_filter == idx_i32;
                            let (_, resp) = ui
                                .row()
                                .w_fill()
                                .h(26)
                                .center()
                                .rounded_sm()
                                .bg(if active { accent_tint(&t) } else { TRANSPARENT })
                                .hover(|s| s.bg(if active { accent_tint(&t) } else { t.muted }))
                                .children_with_response(|ui| {
                                    let txt = ui.text(*label).text_sm().truncate().text_color(
                                        if active { t.accent } else { t.muted_foreground },
                                    );
                                    if active {
                                        txt.font_semibold();
                                    }
                                });
                            if resp.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            if resp.clicked() {
                                app.invoke_action("project-filter", idx_i32.to_string());
                            }
                        }
                    });
                });

                ui.separator();

                if app.projects.is_empty() {
                    ui.column().w_fill().h_fill().p(14).gap(8).children(|ui| {
                        let empty = if app.project_list_empty.is_empty() {
                            "暂无游戏项目"
                        } else {
                            &app.project_list_empty
                        };
                        caption(ui, empty);
                        if app.project_hidden_matches > 0 {
                            let msg = format!(
                                "在“{}”中有 {} 项匹配，点击切换",
                                app.project_hidden_target_label, app.project_hidden_matches
                            );
                            if link_button(ui, &msg, true, "") {
                                app.invoke_action(
                                    "project-filter",
                                    app.project_hidden_target_filter.to_string(),
                                );
                            }
                        }
                    });
                } else {
                    let mut clicked_project: Option<String> = None;
                    let mut toggled_project: Option<String> = None;
                    let multi = app.multi_projects;
                    let active_id = app.project_id.clone();
                    let active_page = app.page;
                    let count = app.projects.len();
                    let list_resp =
                        ui.list(count)
                            .row_height(PROJECT_ROW_HEIGHT)
                            .fill()
                            .show(|ui, idx| {
                                let project = &app.projects[idx];
                                let selected = if multi {
                                    project.selected
                                } else {
                                    active_page == page::PROJECT && project.id == active_id
                                };
                                let mut check_toggled = false;
                                let (_, row_resp) =
                                    selectable_row(ui, Some(PROJECT_ROW_HEIGHT), selected, |ui| {
                                        ui.row()
                                            .w_fill()
                                            .h_fill()
                                            .pl(if selected { 9 } else { 12 })
                                            .pr(10)
                                            .gap(8)
                                            .items_center()
                                            .children(|ui| {
                                                if multi {
                                                    let mut checked = project.selected;
                                                    if ui.checkbox(&mut checked, "").changed() {
                                                        check_toggled = true;
                                                    }
                                                }
                                                ui.column()
                                                    .w_fill()
                                                    .gap(4)
                                                    .justify_center()
                                                    .children(|ui| {
                                                        ui.row()
                                                            .w_fill()
                                                            .gap(4)
                                                            .items_center()
                                                            .children(|ui| {
                                                                if project.pinned {
                                                                    ui.icon(icon_for("pin"))
                                                                        .size(12)
                                                                        .text_color(t.accent);
                                                                }
                                                                ui.text(
                                                                    recognition_ui::concise_text(
                                                                        &project.name,
                                                                    ),
                                                                )
                                                                .font_semibold()
                                                                .truncate()
                                                                .w_fill();
                                                            });
                                                        ui.row()
                                                        .w_fill()
                                                        .gap(6)
                                                        .items_center()
                                                        .children(|ui| {
                                                            let dot_color = if project.running
                                                                || project.review_running
                                                                || project.terminology_running
                                                            {
                                                                t.accent
                                                            } else if project.failed {
                                                                t.danger
                                                            } else if project.terminology_ready {
                                                                t.accent
                                                            } else if project.outdated {
                                                                t.warning
                                                            } else if project.completed {
                                                                t.success
                                                            } else {
                                                                t.muted_foreground
                                                            };
                                                            status_dot(ui, 7.0, dot_color);
                                                            let status_text = if project
                                                                .review_running
                                                                && project.terminology_running
                                                            {
                                                                if project.running {
                                                                    format!(
                                                                        "{} · 总结经验 · 提取术语",
                                                                        project.status
                                                                    )
                                                                } else {
                                                                    "正在总结经验 · 提取术语".into()
                                                                }
                                                            } else if project.review_running {
                                                                if project.running {
                                                                    format!(
                                                                        "{} · 总结经验",
                                                                        project.status
                                                                    )
                                                                } else {
                                                                    "正在总结经验".into()
                                                                }
                                                            } else if project.terminology_running {
                                                                if project.running {
                                                                    format!(
                                                                        "{} · 提取术语",
                                                                        project.status
                                                                    )
                                                                } else {
                                                                    "正在提取术语".into()
                                                                }
                                                            } else if project.terminology_ready
                                                                && !project.running
                                                                && !project.failed
                                                            {
                                                                "候选术语待合并".into()
                                                            } else {
                                                                recognition_ui::concise_text(
                                                                    &project.status,
                                                                )
                                                            };
                                                            let status_color = if project.running
                                                                || project.review_running
                                                                || project.terminology_running
                                                                || (project.terminology_ready
                                                                    && !project.failed)
                                                            {
                                                                t.accent
                                                            } else if project.outdated {
                                                                t.warning
                                                            } else if project.completed {
                                                                t.success
                                                            } else {
                                                                t.muted_foreground
                                                            };
                                                            ui.text(&status_text)
                                                                .text_sm()
                                                                .text_color(status_color)
                                                                .truncate()
                                                                .w_fill();
                                                        });
                                                    });
                                            });
                                    });
                                let tip = format!("{}\n{}", project.name, project.path);
                                ui.tooltip(&row_resp, tip);
                                if check_toggled {
                                    toggled_project = Some(project.id.clone());
                                } else if row_resp.clicked() {
                                    clicked_project = Some(project.id.clone());
                                }
                            });
                    if let Some(target_scroll) = app.pending_project_scroll_y.take() {
                        ui.set_scroll_offset(&list_resp, target_scroll);
                    }
                    app.project_scroll_y = ui.scroll_offset(&list_resp);
                    if let Some(id) = toggled_project {
                        app.invoke_action("toggle-project", id);
                    } else if let Some(id) = clicked_project {
                        app.invoke_action("project", id);
                    }

                    if app.project_hidden_matches > 0 {
                        ui.separator();
                        ui.row()
                            .w_fill()
                            .h(30)
                            .px(10)
                            .items_center()
                            .bg_muted()
                            .children(|ui| {
                                let msg = format!(
                                    "“{}”中另有 {} 项匹配",
                                    app.project_hidden_target_label, app.project_hidden_matches
                                );
                                if link_button(ui, &msg, true, "") {
                                    app.invoke_action(
                                        "project-filter",
                                        app.project_hidden_target_filter.to_string(),
                                    );
                                }
                            });
                    }
                }
            });

        ui.separator();

        // Bottom global navigation buttons
        ui.column().w_fill().gap(2).children(|ui| {
            if nav_button(ui, "模型配置", "sliders", app.page == page::APIS) {
                app.invoke_action("navigate", "apis");
            }
            if nav_button(ui, "全局引擎库", "library", app.page == page::CATALOG) {
                app.invoke_action("navigate", "catalog");
            }
            if nav_button(ui, "消耗指标", "chart", app.page == page::METRICS) {
                app.invoke_action("navigate", "metrics");
            }
            if nav_button(ui, "程序设置", "settings", app.page == page::SETTINGS) {
                app.invoke_action("navigate", "settings");
            }
            if nav_button(ui, "关于", "info", app.page == page::ABOUT) {
                app.invoke_action("navigate", "about");
            }
        });
    });
}

fn render_project_area(ui: &mut Ui<'_>, app: &mut AppState, view: &mut ViewState) {
    let key = (app.project_id.clone(), app.tab);
    let reset_scroll = view.last_project_scroll_key != key;
    if reset_scroll {
        view.last_project_scroll_key = key;
    }

    if app.project_id.is_empty() {
        let t = ui.theme();
        let add_label = add_game_label(app);
        ui.column().fill().center().children(|ui| {
            ui.card().w(500).max_w(500).p(28).children(|ui| {
                ui.column().w_fill().gap(14).items_center().children(|ui| {
                    ui.row()
                        .size(52, 52)
                        .center()
                        .rounded_lg()
                        .bg(accent_tint(&t))
                        .children(|ui| {
                            ui.icon(icon_for("gamepad")).size(28).text_color(t.accent);
                        });
                    ui.text("选择或添加游戏")
                        .text_size(22)
                        .font_semibold()
                        .text_align(cpui::Align::Center);
                    ui.text("从左侧选择已有项目，或添加新游戏开始翻译。")
                        .muted()
                        .text_align(cpui::Align::Center);
                    ui.text("1. 识别引擎与文本  →  2. 翻译与校对  →  3. 生成并安装补丁")
                        .text_sm()
                        .muted()
                        .text_align(cpui::Align::Center);
                    ui.row().pt(6).children(|ui| {
                        if ActionBtn::new(add_label)
                            .icon("plus")
                            .primary(true)
                            .enabled(app.ready && !app.adding_game)
                            .show(ui)
                        {
                            app.invoke_action("browse", "");
                        }
                    });
                });
            });
        });
        return;
    }

    // Workbench owns its own virtualized list + editor scroll panes so it fills remaining space.
    if app.tab == project_tab::WORKBENCH {
        ui.column().fill().gap(8).children(|ui| {
            render_project_header_and_tabs(ui, app);
            workbench::render(ui, app, view);
        });
        return;
    }

    let (_, scroll_resp) = ui.scroll().fill().children_with_response(|ui| {
        ui.column().w_fill().gap(8).pr(4).children(|ui| {
            render_project_header_and_tabs(ui, app);
            match app.tab {
                project_tab::RECOGNITION => project::render_recognition(ui, app),
                project_tab::PATCH => project::render_patch(ui, app),
                project_tab::SETTINGS if app.settings_ready() => {
                    settings::render_project_settings(ui, app);
                }
                _ => {}
            }
        });
    });
    if reset_scroll {
        ui.set_scroll_offset(&scroll_resp, 0.0);
    }
}

fn render_project_header_and_tabs(ui: &mut Ui<'_>, app: &mut AppState) {
    let t = ui.theme();
    ui.column().w_fill().gap(4).children(|ui| {
        // Title + rename + archived badge
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            ui.text(&app.project_name)
                .text_size(22)
                .font_semibold()
                .truncate()
                .w(Sizing::Fit);
            if icon_button(ui, "edit", "重命名项目显示名称", true, false, false, false) {
                app.invoke_action("rename-project-dialog", "");
            }
            if app.project_archived {
                badge(ui, "已归档", 0);
            }
            ui.spacer();
        });

        // Project action buttons + game path
        ui.row().w_fill().gap(6).items_center().children(|ui| {
            let launch_primary = app.has_launch_path
                && app.project_completed
                && !app.busy
                && !app.patch_installed_adapter_outdated;
            let launch_enabled = app.has_launch_path && !app.busy && app.launch_can_run;
            let launch_tip = if !app.has_launch_path {
                "尚未设置启动程序"
            } else if !app.launch_can_run {
                app.launch_reason.as_str()
            } else if app.patch_installed_adapter_outdated {
                "当前装的是旧补丁"
            } else {
                app.launch_summary.as_str()
            };
            if ActionBtn::new("启动游戏")
                .icon("play")
                .primary(launch_primary)
                .compact(true)
                .enabled(launch_enabled)
                .tooltip(launch_tip)
                .show(ui)
            {
                app.invoke_action("launch-game", "");
            }

            if ActionBtn::new("项目文件")
                .icon("folder")
                .subtle(true)
                .compact(true)
                .tooltip("打开项目数据目录")
                .show(ui)
            {
                app.invoke_action("open", "project");
            }

            let files_path = if app.ready {
                app.project_files_path.as_str()
            } else {
                ""
            };
            copy_button(ui, "project-files-path", "复制项目文件路径", files_path);

            if ActionBtn::new("游戏目录")
                .icon("folder-open")
                .subtle(true)
                .compact(true)
                .tooltip("打开游戏安装目录")
                .show(ui)
            {
                app.invoke_action("open", "game");
            }

            if icon_button(
                ui,
                "pin",
                if app.project_pinned {
                    "取消置顶"
                } else {
                    "置顶到列表上方"
                },
                true,
                app.project_pinned,
                false,
                false,
            ) {
                app.invoke_action("project-pin", "");
            }

            if icon_button(
                ui,
                "archive",
                if app.project_archived {
                    "取消归档"
                } else {
                    "归档此项目"
                },
                true,
                app.project_archived,
                false,
                false,
            ) {
                app.invoke_action("project-archive", "");
            }

            if !app.project_path.is_empty() {
                ui.vertical_separator();
                let path_resp = ui
                    .text(&app.project_path)
                    .text_sm()
                    .muted()
                    .truncate()
                    .selectable()
                    .w_fill()
                    .response();
                ui.tooltip(&path_resp, &app.project_path);
            } else {
                ui.spacer();
            }
        });
    });

    // Project 4-tab bar
    ui.column().w_fill().gap(0).children(|ui| {
        ui.row().w_fill().gap(4).children(|ui| {
            let awaiting = app.adaptation_awaiting_input();
            let rec_ind =
                app.recognition_running || awaiting || !app.recognition_failure_message.is_empty();
            let rec_color = if awaiting {
                t.warning
            } else if !app.recognition_failure_message.is_empty() {
                t.danger
            } else {
                t.accent
            };
            if tab_item(
                ui,
                "识别与适配",
                Some("search"),
                app.tab == project_tab::RECOGNITION,
                rec_ind,
                rec_color,
            ) {
                app.invoke_action("tab", "0");
            }

            let wb_ind = app.preview_translation_running || app.editor_dirty;
            let wb_color = if app.editor_dirty {
                t.warning
            } else {
                t.accent
            };
            if tab_item(
                ui,
                "翻译与校对",
                Some("languages"),
                app.tab == project_tab::WORKBENCH,
                wb_ind,
                wb_color,
            ) {
                app.invoke_action("tab", "1");
            }

            let patch_ind = !app.patch_path.is_empty()
                || app.patch_pending_changes > 0
                || app.patch_installed_adapter_outdated;
            let patch_color = if app.patch_pending_changes > 0
                || app.patch_latest_not_installed
                || app.patch_adapter_rebuild_needed
            {
                t.warning
            } else {
                t.success
            };
            if tab_item(
                ui,
                "补丁与验证",
                Some("package"),
                app.tab == project_tab::PATCH,
                patch_ind,
                patch_color,
            ) {
                app.invoke_action("tab", "2");
            }

            if tab_item(
                ui,
                "项目设置",
                Some("settings"),
                app.tab == project_tab::SETTINGS,
                false,
                t.accent,
            ) {
                app.invoke_action("tab", "3");
            }

            ui.spacer();
        });
        ui.separator();
    });
}
