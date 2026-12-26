//! Collapsible project log panel with Ctrl+F search and automatic scrolling.

use cpui::{Key, Shortcut, Ui};

use crate::{
    recognition_ui,
    state::{AppState, LogMatch},
    views::{
        ViewState,
        widgets::{ActionBtn, icon_button},
    },
};

fn update_match(app: &AppState, view: &mut ViewState, requested_index: i32, reveal: bool) {
    let previous = view.log_match;
    view.log_match = if view.log_search_query.is_empty() {
        LogMatch::default()
    } else {
        view.log_search
            .find(&app.log_text, &view.log_search_query, requested_index)
    };
    if view.log_match.count > 0
        && (reveal
            || previous.start != view.log_match.start
            || previous.end != view.log_match.end
            || previous.count == 0)
        && (reveal || !view.log_follow_tail)
    {
        view.log_follow_tail = false;
        view.log_search_scroll_request = true;
    }
}

fn close_search(view: &mut ViewState) {
    view.log_search_open = false;
    view.log_match = LogMatch::default();
    view.log_search_focus_request = false;
    view.log_search_scroll_request = false;
}

pub fn render(ui: &mut Ui<'_>, app: &mut AppState, view: &mut ViewState, body_height: f32) {
    // Reset search & tail-follow when switching projects.
    let mut jump_to_latest = view.log_last_project_id != app.project_id;
    if jump_to_latest {
        view.log_last_project_id.clone_from(&app.project_id);
        view.log_search_query.clear();
        close_search(view);
        view.log_follow_tail = true;
    }

    if view.log_search_open && view.log_last_text != app.log_text {
        view.log_last_text.clone_from(&app.log_text);
        if !view.log_search_query.is_empty() {
            update_match(app, view, view.log_match.index, false);
        }
    }

    let t = ui.theme();
    ui.column()
        .w_fill()
        .gap(if view.logs_expanded { 4 } else { 0 })
        .children(|ui| {
            ui.separator();
            // Header bar
            ui.row()
                .w_fill()
                .h(30)
                .pt(2)
                .gap(8)
                .items_center()
                .children(|ui| {
                    if ActionBtn::new(if view.logs_expanded {
                        "收起日志"
                    } else {
                        "项目日志"
                    })
                    .icon(if view.logs_expanded {
                        "chevron-down"
                    } else {
                        "chevron-up"
                    })
                    .subtle(true)
                    .compact(true)
                    .tooltip(if view.logs_expanded {
                        "收起项目日志面板"
                    } else {
                        "展开项目日志面板"
                    })
                    .show(ui)
                    {
                        if view.logs_expanded && view.log_search_open {
                            close_search(view);
                        }
                        view.logs_expanded = !view.logs_expanded;
                    }

                    if !view.logs_expanded
                        && let Some(latest) = app.log_text.trim_end().lines().next_back()
                    {
                        ui.text(recognition_ui::concise_text(latest))
                            .text_sm()
                            .muted()
                            .truncate()
                            .w_fill();
                    } else {
                        ui.spacer();
                    }

                    if view.logs_expanded
                        && ActionBtn::new("回到最新")
                            .icon("arrow-down-to-line")
                            .subtle(true)
                            .compact(true)
                            .enabled(!view.log_follow_tail)
                            .show(ui)
                    {
                        view.log_follow_tail = true;
                        jump_to_latest = true;
                    }

                    if icon_button(
                        ui,
                        "folder-open",
                        "打开日志目录",
                        !app.project_id.is_empty(),
                        false,
                        false,
                        false,
                    ) {
                        app.invoke_action("open", "logs");
                    }
                });

            if !view.logs_expanded {
                return;
            }

            let panel_h = if view.log_search_open {
                body_height + 36.0
            } else {
                body_height
            };
            ui.column()
                .w_fill()
                .h(panel_h)
                .bg_surface()
                .bordered()
                .rounded_md()
                .overflow_hidden()
                .children(|ui| {
                    if view.log_search_open {
                        // Intercept Shift+Enter before the single-line input handles Enter.
                        let shift_enter = ui
                            .input()
                            .shortcuts
                            .contains(&Shortcut::new(Key::Enter).shift());
                        ui.row()
                            .w_fill()
                            .h(36)
                            .px(12)
                            .py(4)
                            .gap(4)
                            .items_center()
                            .children(|ui| {
                                let search_resp = ui
                                    .text_input(&mut view.log_search_query)
                                    .placeholder("搜索日志")
                                    .aria_label("搜索日志")
                                    .small()
                                    .w_fill()
                                    .response();
                                if view.log_search_focus_request {
                                    view.log_search_focus_request = false;
                                    ui.focus(&search_resp);
                                    ui.select_text(&search_resp, 0..view.log_search_query.len());
                                    if !view.log_search_query.is_empty() {
                                        let idx = view.log_match.index;
                                        update_match(app, view, idx, true);
                                    }
                                }
                                if search_resp.changed() {
                                    update_match(app, view, 0, true);
                                }
                                if search_resp.submitted() && view.log_match.count > 0 {
                                    let delta = if shift_enter { -1 } else { 1 };
                                    let next = view.log_match.index + delta;
                                    update_match(app, view, next, true);
                                }

                                let count_label = if view.log_search_query.is_empty() {
                                    String::new()
                                } else if view.log_match.count == 0 {
                                    "0 / 0".into()
                                } else {
                                    format!(
                                        "{} / {}",
                                        view.log_match.index + 1,
                                        view.log_match.count
                                    )
                                };
                                let count_color = if !view.log_search_query.is_empty()
                                    && view.log_match.count == 0
                                {
                                    t.danger
                                } else {
                                    t.muted_foreground
                                };
                                ui.text(&count_label)
                                    .text_sm()
                                    .text_color(count_color)
                                    .text_align(cpui::Align::Center)
                                    .w(90);

                                if icon_button(
                                    ui,
                                    "chevron-up",
                                    "上一个匹配",
                                    view.log_match.count > 0,
                                    false,
                                    false,
                                    false,
                                ) {
                                    let prev = view.log_match.index - 1;
                                    update_match(app, view, prev, true);
                                }
                                if icon_button(
                                    ui,
                                    "chevron-down",
                                    "下一个匹配",
                                    view.log_match.count > 0,
                                    false,
                                    false,
                                    false,
                                ) {
                                    let next = view.log_match.index + 1;
                                    update_match(app, view, next, true);
                                }
                                if icon_button(
                                    ui,
                                    "close",
                                    "关闭日志搜索",
                                    true,
                                    false,
                                    false,
                                    false,
                                ) {
                                    close_search(view);
                                }
                            });
                        ui.separator();
                    }

                    // Read-only scrollable log area with active search highlight
                    let log_len = app.log_text.len();
                    let mut area = ui
                        .textarea(&mut app.log_text)
                        .read_only()
                        .unframed()
                        .mx(8)
                        .w_fill()
                        .h_fill()
                        .aria_label("项目日志");
                    if view.log_search_open && view.log_match.count > 0 {
                        let start = (view.log_match.start.max(0) as usize).min(log_len);
                        let end = (view.log_match.end.max(0) as usize).min(log_len);
                        if start < end {
                            area = area.highlight(start..end, t.warning.alpha(0.38));
                        }
                    }
                    let log_resp = area.response();

                    if view.log_search_scroll_request && view.log_match.count > 0 {
                        view.log_search_scroll_request = false;
                        let start = (view.log_match.start.max(0) as usize).min(log_len);
                        let end = (view.log_match.end.max(0) as usize).min(log_len);
                        if start < end {
                            ui.select_text(&log_resp, start..end);
                        }
                    } else if !view.log_search_open || view.log_follow_tail {
                        // CPUI reports the previous layout, treating a new area as already at the end.
                        // Pin that end through this layout unless the user scrolled away.
                        view.log_follow_tail = jump_to_latest || ui.is_scrolled_to_end(&log_resp);
                        if view.log_follow_tail {
                            ui.scroll_to_end(&log_resp);
                        }
                    }
                });
        });
}
