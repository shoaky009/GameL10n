//! Consumption metrics page mirroring `crates/desktop/ui/metrics.slint`.

use cpui::{Color, Rect, Sizing, Ui};

use crate::{
    state::AppState,
    ui_contract::page_arg,
    views::{
        ViewState, token_chart,
        widgets::{
            ActionBtn, badge, caption, icon_button, searchable_select, select_index_strs, tab_item,
        },
    },
};

const DATE_RANGES: [&str; 5] = ["全部日期", "今天", "近 7 天", "近 30 天", "自定义日期"];
const TASK_FILTERS: [&str; 5] = ["全部任务", "文本翻译", "识别与适配", "术语提取", "经验总结"];
const DIMENSIONS: [&str; 3] = ["按游戏项目", "按模型配置", "按任务类型"];
const MEASURES: [&str; 5] = [
    "按总 Token 排序",
    "按未缓存输入排序",
    "按输出 Token 排序",
    "按缓存命中率排序",
    "按耗时排序",
];
const CHART_MODES: [&str; 3] = ["输入与缓存趋势", "总 Token 趋势", "输出 Token 趋势"];

fn metric_stat_cell(
    ui: &mut Ui<'_>,
    title: &str,
    value: &str,
    sub: &str,
    exact: &str,
    value_color: Color,
) {
    let (_, resp) = ui.column().w_fill().gap(4).children_with_response(|ui| {
        ui.text(title).text_sm().muted().truncate();
        ui.text(value)
            .text_size(20)
            .font_bold()
            .text_color(value_color)
            .truncate();
        ui.text(sub).text_sm().muted().truncate();
    });
    if !exact.is_empty() {
        ui.tooltip(&resp, exact);
    }
}

fn legend_dot(ui: &mut Ui<'_>, label: &str, color: Color) {
    ui.row().gap(5).items_center().children(|ui| {
        ui.row().size(8, 8).rounded(2).bg(color).children(|_| {});
        ui.text(label).text_sm().muted().truncate();
    });
}

pub fn render(ui: &mut Ui<'_>, app: &mut AppState, view: &mut ViewState) {
    let t = ui.theme();
    let c_input = token_chart::token_input_color(&t);
    let c_cached = token_chart::token_cached_color(&t);
    let c_output = token_chart::token_output_color(&t);

    ui.column().fill().gap(12).children(|ui| {
        // Header + reset/refresh icons
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            ui.text("消耗指标").text_size(24).font_semibold();
            ui.spacer();
            if icon_button(ui, "filter-x", "重置筛选条件", true, false, false, false) {
                app.metrics_date_range = 0;
                app.metrics_from.clear();
                app.metrics_through.clear();
                app.metrics_project_key.clear();
                app.metrics_project_label = "全部游戏".into();
                app.metrics_model_key.clear();
                app.metrics_model_label = "全部模型".into();
                app.metrics_task_index = 0;
                app.metrics_offset = 0;
                app.invoke_action("metrics", page_arg::REFRESH);
            }
            if icon_button(
                ui,
                "refresh",
                if app.metrics_loading {
                    "正在刷新…"
                } else {
                    "刷新消耗指标"
                },
                !app.metrics_loading,
                false,
                false,
                false,
            ) {
                app.invoke_action("metrics", page_arg::REFRESH);
            }
        });

        // Filter bar
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            if select_index_strs(ui, &mut app.metrics_date_range, &DATE_RANGES, None) {
                app.metrics_offset = 0;
                app.invoke_action("metrics", page_arg::REFRESH);
            }

            let proj_key = app.metrics_project_key.clone();
            let proj_label = app.metrics_project_label.clone();
            let proj_opts = app.metrics_project_options.clone();
            let mut proj_search: Option<String> = None;
            let mut proj_pick: Option<(String, String)> = None;
            searchable_select(
                ui,
                "metrics-project",
                &proj_key,
                &proj_label,
                "全部游戏",
                "搜索游戏名称…",
                &proj_opts,
                Sizing::FILL,
                |q| proj_search = Some(q.to_owned()),
                |k, l| proj_pick = Some((k.to_owned(), l.to_owned())),
            );
            if let Some(q) = proj_search {
                app.search_metrics_projects(&q);
            }
            if let Some((k, l)) = proj_pick {
                app.metrics_project_key = k;
                app.metrics_project_label = l;
                app.metrics_offset = 0;
                app.invoke_action("metrics", page_arg::REFRESH);
            }

            let model_key = app.metrics_model_key.clone();
            let model_label = app.metrics_model_label.clone();
            let model_opts = app.metrics_model_options.clone();
            let mut model_search: Option<String> = None;
            let mut model_pick: Option<(String, String)> = None;
            searchable_select(
                ui,
                "metrics-model",
                &model_key,
                &model_label,
                "全部模型",
                "搜索模型配置…",
                &model_opts,
                Sizing::FILL,
                |q| model_search = Some(q.to_owned()),
                |k, l| model_pick = Some((k.to_owned(), l.to_owned())),
            );
            if let Some(q) = model_search {
                app.search_metrics_models(&q);
            }
            if let Some((k, l)) = model_pick {
                app.metrics_model_key = k;
                app.metrics_model_label = l;
                app.metrics_offset = 0;
                app.invoke_action("metrics", page_arg::REFRESH);
            }

            if select_index_strs(ui, &mut app.metrics_task_index, &TASK_FILTERS, None) {
                app.metrics_offset = 0;
                app.invoke_action("metrics", page_arg::REFRESH);
            }
        });

        // Custom date range row
        if app.metrics_date_range == 4 {
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                ui.text("开始日期");
                let from_resp = ui
                    .text_input(&mut app.metrics_from)
                    .placeholder("YYYY-MM-DD")
                    .w(140)
                    .response();
                ui.text("结束日期");
                let through_resp = ui
                    .text_input(&mut app.metrics_through)
                    .placeholder("YYYY-MM-DD")
                    .w(140)
                    .response();
                let apply_clicked = ActionBtn::new("应用日期")
                    .icon("check")
                    .compact(true)
                    .show(ui);
                if from_resp.submitted() || through_resp.submitted() || apply_clicked {
                    app.metrics_offset = 0;
                    app.invoke_action("metrics", page_arg::REFRESH);
                }
                ui.spacer();
            });
        }

        // Error or 4-stat summary card
        if !app.metrics_error.is_empty() {
            ui.text(&app.metrics_error).text_color(t.danger);
        } else {
            ui.card().w_fill().p(14).children(|ui| {
                ui.row().w_fill().gap(14).items_stretch().children(|ui| {
                    metric_stat_cell(
                        ui,
                        "总消耗 Token",
                        &app.metrics_total_value,
                        &app.metrics_total_sub,
                        &app.metrics_total_exact,
                        t.foreground,
                    );
                    ui.vertical_separator();
                    metric_stat_cell(
                        ui,
                        "未缓存输入",
                        &app.metrics_uncached_value,
                        &app.metrics_uncached_sub,
                        &app.metrics_uncached_exact,
                        c_input,
                    );
                    ui.vertical_separator();
                    metric_stat_cell(
                        ui,
                        "缓存输入",
                        &app.metrics_cached_value,
                        &app.metrics_cached_sub,
                        &app.metrics_cached_exact,
                        c_cached,
                    );
                    ui.vertical_separator();
                    metric_stat_cell(
                        ui,
                        "输出 Token",
                        &app.metrics_output_value,
                        &app.metrics_output_sub,
                        &app.metrics_output_exact,
                        c_output,
                    );
                });
            });
        }

        // Tabs
        ui.column().w_fill().gap(0).children(|ui| {
            ui.row().w_fill().gap(4).children(|ui| {
                if tab_item(
                    ui,
                    "消耗分布",
                    Some("list"),
                    app.metrics_tab == 0,
                    false,
                    t.accent,
                ) {
                    app.metrics_tab = 0;
                    app.metrics_offset = 0;
                    app.invoke_action("metrics", page_arg::REFRESH);
                }
                if tab_item(
                    ui,
                    "每日趋势",
                    Some("chart"),
                    app.metrics_tab == 1,
                    false,
                    t.accent,
                ) {
                    app.metrics_tab = 1;
                    app.metrics_offset = 0;
                    app.invoke_action("metrics", page_arg::REFRESH);
                }
                if tab_item(
                    ui,
                    "执行记录",
                    Some("list-checks"),
                    app.metrics_tab == 2,
                    false,
                    t.accent,
                ) {
                    app.metrics_tab = 2;
                    app.metrics_offset = 0;
                    app.invoke_action("metrics", page_arg::REFRESH);
                }
                ui.spacer();
            });
            ui.separator();
        });

        // Sub-controls per tab
        if app.metrics_tab == 0 {
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                if select_index_strs(ui, &mut app.metrics_dimension, &DIMENSIONS, None) {
                    app.metrics_offset = 0;
                    app.invoke_action("metrics", page_arg::REFRESH);
                }
                if select_index_strs(ui, &mut app.metrics_measure, &MEASURES, None) {
                    app.metrics_offset = 0;
                    app.invoke_action("metrics", page_arg::REFRESH);
                }
                ui.spacer();
                if app.metrics_measure == 0 && app.metrics_total > 0 {
                    ui.row().gap(14).items_center().children(|ui| {
                        legend_dot(ui, "未缓存输入", c_input);
                        legend_dot(ui, "缓存输入", c_cached);
                        legend_dot(ui, "输出", c_output);
                    });
                }
            });
        } else if app.metrics_tab == 1 {
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                if select_index_strs(ui, &mut app.token_chart_mode, &CHART_MODES, None) {
                    app.invoke_action("metrics", page_arg::REFRESH);
                }
                ui.spacer();
            });
        }

        // Main content area
        ui.column().fill().min_h(180).children(|ui| {
            if app.metrics_total == 0 && app.metrics_error.is_empty() {
                ui.row().w_fill().px(12).py(20).children(|ui| {
                    ui.text(if app.metrics_loading {
                        "正在读取指标…"
                    } else {
                        &app.metrics_empty
                    })
                    .muted();
                });
            } else if app.metrics_tab == 0 && app.metrics_total > 0 {
                let mut open_proj: Option<String> = None;
                let measure = app.metrics_measure;
                let count = app.metric_groups.len();
                ui.list(count).row_height(82.0).fill().show(|ui, idx| {
                    let group = &app.metric_groups[idx];
                    let (_, row_resp) = ui
                        .column()
                        .w_fill()
                        .h(82)
                        .pt(6)
                        .pb(10)
                        .pr(12)
                        .gap(6)
                        .children_with_response(|ui| {
                            ui.row().w_fill().gap(8).items_center().children(|ui| {
                                ui.text(&group.label).font_semibold().truncate().w_fill();
                                let val_color = match measure {
                                    2 => c_output,
                                    3 => c_cached,
                                    _ => t.accent,
                                };
                                ui.text(&group.value)
                                    .font_semibold()
                                    .text_color(val_color)
                                    .truncate();
                                if !group.share.is_empty() {
                                    ui.text(&group.share).text_sm().muted().truncate();
                                }
                                if group.can_open
                                    && icon_button(
                                        ui,
                                        "external-link",
                                        "打开项目",
                                        true,
                                        false,
                                        false,
                                        false,
                                    )
                                {
                                    open_proj = Some(group.project_id.clone());
                                }
                            });

                            // Stacked or single bar
                            let frac = group.fraction;
                            let uncached_f = group.uncached_fraction;
                            let cached_f = group.cached_fraction;
                            ui.canvas(Sizing::FILL, 8).paint(|p| {
                                let (w, h) = p.size();
                                let th = *p.theme();
                                p.rounded(Rect::new(0.0, 0.0, w, h), 4.0, th.border);
                                let bar_w = (w * frac).max(0.0);
                                if bar_w <= 0.0 {
                                    return;
                                }
                                if measure == 0 {
                                    let u_w = bar_w * uncached_f;
                                    let c_w = bar_w * cached_f;
                                    let o_w = (bar_w - u_w - c_w).max(0.0);
                                    if u_w > 0.0 {
                                        p.rounded(
                                            Rect::new(0.0, 0.0, u_w, h),
                                            [4.0, 0.0, 0.0, 4.0],
                                            c_input,
                                        );
                                    }
                                    if c_w > 0.0 {
                                        p.rect(Rect::new(u_w, 0.0, c_w, h), c_cached);
                                    }
                                    if o_w > 0.0 {
                                        p.rounded(
                                            Rect::new(u_w + c_w, 0.0, o_w, h),
                                            [0.0, 4.0, 4.0, 0.0],
                                            c_output,
                                        );
                                    }
                                } else {
                                    let color = match measure {
                                        1 => c_input,
                                        2 => c_output,
                                        3 => c_cached,
                                        _ => th.accent,
                                    };
                                    p.rounded(Rect::new(0.0, 0.0, bar_w, h), 4.0, color);
                                }
                            });

                            ui.text(&group.detail).text_sm().muted().truncate();
                        });
                    if !group.exact.is_empty() {
                        ui.tooltip(&row_resp, &group.exact);
                    }
                });
                if let Some(id) = open_proj {
                    app.invoke_action("project", id);
                }
            } else if app.metrics_tab == 1 && app.metrics_total > 0 {
                token_chart::render(
                    ui,
                    &app.token_points,
                    &app.token_segments,
                    &app.token_ticks,
                    app.token_chart_known,
                    app.token_chart_mode,
                    view,
                );
            } else if app.metrics_tab == 2 && app.metrics_total > 0 {
                let mut open_proj: Option<String> = None;
                let count = app.consumption_rows.len();
                ui.list(count).row_height(100.0).fill().show(|ui, idx| {
                    let rec = &app.consumption_rows[idx];
                    ui.column()
                        .w_fill()
                        .h(100)
                        .py(8)
                        .pr(12)
                        .gap(5)
                        .overflow_hidden()
                        .children(|ui| {
                            ui.row().w_fill().gap(8).items_center().children(|ui| {
                                badge(ui, &rec.task_label, rec.task_tone);
                                ui.text(&rec.project_name)
                                    .font_semibold()
                                    .truncate()
                                    .w_fill();
                                if !rec.status_label.is_empty() {
                                    badge(ui, &rec.status_label, rec.status_tone);
                                }
                                ui.text(&rec.timestamp).text_sm().muted().truncate();
                                let tok_resp = ui
                                    .text(&rec.tokens_summary)
                                    .font_semibold()
                                    .text_color(t.accent)
                                    .truncate()
                                    .response();
                                if !rec.tokens_exact.is_empty() {
                                    ui.tooltip(&tok_resp, &rec.tokens_exact);
                                }
                                if rec.can_open
                                    && icon_button(
                                        ui,
                                        "external-link",
                                        "打开项目",
                                        true,
                                        false,
                                        false,
                                        false,
                                    )
                                {
                                    open_proj = Some(rec.project_id.clone());
                                }
                            });
                            ui.text(&rec.tokens_detail).text_sm().truncate();
                            let cfg_resp = ui
                                .text(&rec.configuration)
                                .text_sm()
                                .muted()
                                .truncate()
                                .response();
                            ui.tooltip(&cfg_resp, &rec.configuration);
                            ui.separator();
                        });
                });
                if let Some(id) = open_proj {
                    app.invoke_action("project", id);
                }
            }
        });

        // Footer pagination
        if app.metrics_total > 0 {
            ui.row().w_fill().gap(6).items_center().children(|ui| {
                let page_text = if app.metrics_tab == 1 {
                    format!("共 {} 天", app.metrics_total)
                } else {
                    format!(
                        "{}–{} / {}",
                        app.metrics_offset + 1,
                        (app.metrics_offset + app.metrics_page_size).min(app.metrics_total),
                        app.metrics_total
                    )
                };
                caption(ui, &page_text);
                ui.spacer();
                if app.metrics_tab != 1 {
                    if icon_button(
                        ui,
                        "chevron-left",
                        "上一页",
                        app.metrics_offset > 0,
                        false,
                        false,
                        false,
                    ) {
                        app.metrics_offset = (app.metrics_offset - app.metrics_page_size).max(0);
                        app.invoke_action("metrics", page_arg::REFRESH);
                    }
                    if icon_button(
                        ui,
                        "chevron-right",
                        "下一页",
                        app.metrics_offset + app.metrics_page_size < app.metrics_total,
                        false,
                        false,
                        false,
                    ) {
                        app.metrics_offset += app.metrics_page_size;
                        app.invoke_action("metrics", page_arg::REFRESH);
                    }
                } else if app.metrics_total > app.metrics_page_size {
                    if icon_button(
                        ui,
                        "chevron-left",
                        "更早日期",
                        app.metrics_offset + app.metrics_page_size < app.metrics_total,
                        false,
                        false,
                        false,
                    ) {
                        app.metrics_offset += app.metrics_page_size;
                        app.invoke_action("metrics", page_arg::REFRESH);
                    }
                    if icon_button(
                        ui,
                        "chevron-right",
                        "更近日期",
                        app.metrics_offset > 0,
                        false,
                        false,
                        false,
                    ) {
                        app.metrics_offset = (app.metrics_offset - app.metrics_page_size).max(0);
                        app.invoke_action("metrics", page_arg::REFRESH);
                    }
                }
            });
        }

        if !app.metrics_notice.is_empty() {
            caption(ui, &app.metrics_notice);
        }
    });
}
