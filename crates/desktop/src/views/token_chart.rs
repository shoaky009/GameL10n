//! Interactive daily token usage chart rendered with `Ui::canvas`.

use cpui::{Color, CursorIcon, FillRule, Font, Key, Path, Rect, Sizing, StrokeStyle, Theme, Ui};

use crate::{
    state::{MetricTick, TokenPoint, TokenSegment},
    views::ViewState,
};

pub fn token_input_color(t: &Theme) -> Color {
    Color::hex(if t.is_dark() { 0x94c5ff } else { 0x235b99 })
}

pub fn token_cached_color(t: &Theme) -> Color {
    Color::hex(if t.is_dark() { 0xc5a6ed } else { 0x895db5 })
}

pub fn token_output_color(t: &Theme) -> Color {
    Color::hex(if t.is_dark() { 0xffb366 } else { 0xa84d0d })
}

fn series_color(t: &Theme, mode: i32, series: i32) -> Color {
    if mode == 2 {
        token_output_color(t)
    } else if mode == 1 || series == 0 {
        token_input_color(t)
    } else if series == 1 {
        // Total input uses blue, so uncached input gets its own line color.
        Color::hex(if t.is_dark() { 0x91d8d2 } else { 0x206b67 })
    } else {
        token_cached_color(t)
    }
}

fn draw_marker(
    p: &mut cpui::Painter<'_>,
    center: (f32, f32),
    size: f32,
    series: i32,
    tint: Color,
    partial_bg: Option<Color>,
) {
    let (cx, cy) = center;
    let half = size * 0.5;
    let fill = partial_bg.unwrap_or(tint);
    match series {
        0 => {
            // Circle
            p.rounded(Rect::new(cx - half, cy - half, size, size), half, fill);
            p.circle((cx, cy), half, 1.5, tint);
        }
        1 => {
            // Square
            let r = Rect::new(cx - half, cy - half, size, size);
            p.rect(r, tint);
            if let Some(bg) = partial_bg {
                let inner = Rect::new(
                    cx - half + 1.5,
                    cy - half + 1.5,
                    (size - 3.0).max(1.0),
                    (size - 3.0).max(1.0),
                );
                p.rect(inner, bg);
            }
        }
        _ => {
            // Diamond
            let mut path = Path::new();
            path.move_to(cx, cy - half)
                .line_to(cx + half, cy)
                .line_to(cx, cy + half)
                .line_to(cx - half, cy)
                .close();
            p.fill_path(&path, FillRule::NonZero, fill);
            p.stroke_path(&path, StrokeStyle::new(1.5), tint);
        }
    }
}

fn draw_legend_swatch(ui: &mut Ui<'_>, series: i32, tint: Color) {
    ui.canvas(22, 16).paint(|p| {
        p.line((0.0, 8.0), (22.0, 8.0), 2.0, tint);
        draw_marker(p, (11.0, 8.0), 7.0, series, tint, None);
    });
}

pub fn render(
    ui: &mut Ui<'_>,
    points: &[TokenPoint],
    segments: &[TokenSegment],
    ticks: &[MetricTick],
    known: bool,
    mode: i32,
    view: &mut ViewState,
) {
    // Reset hover/selection when point count changes.
    if view.last_token_points_len != points.len() {
        view.last_token_points_len = points.len();
        view.token_chart_hovered = -1;
        view.token_chart_selected = -1;
    }

    let t = ui.theme();
    let count = points.len() as i32;
    let active: usize = if count == 0 {
        0
    } else {
        let raw = if view.token_chart_hovered >= 0 {
            view.token_chart_hovered
        } else if view.token_chart_selected >= 0 {
            view.token_chart_selected
        } else {
            count - 1
        };
        raw.clamp(0, count - 1) as usize
    };

    ui.column().fill().gap(8).children(|ui| {
        // Legend row
        ui.row()
            .w_fill()
            .h(20)
            .gap(16)
            .items_center()
            .children(|ui| {
                ui.text("Token").text_sm().muted().w(52);
                if mode == 0 {
                    for (i, label) in ["总输入", "未缓存输入", "缓存输入"].iter().enumerate()
                    {
                        let color = series_color(&t, mode, i as i32);
                        ui.row().gap(6).items_center().children(|ui| {
                            draw_legend_swatch(ui, i as i32, color);
                            ui.text(*label).text_sm().text_color(color).truncate();
                        });
                    }
                } else if mode == 1 {
                    let color = token_input_color(&t);
                    ui.row().gap(6).items_center().children(|ui| {
                        draw_legend_swatch(ui, 0, color);
                        ui.text("总消耗 Token（输入 + 输出）")
                            .text_sm()
                            .text_color(color)
                            .truncate();
                    });
                } else {
                    let color = token_output_color(&t);
                    ui.row().gap(6).items_center().children(|ui| {
                        draw_legend_swatch(ui, 1, color);
                        ui.text("输出 Token（独立纵轴）")
                            .text_sm()
                            .text_color(color)
                            .truncate();
                    });
                }
                ui.spacer();
            });

        // Interactive plot canvas (includes left Y-axis ticks, plot area, and bottom X-axis labels)
        let left_margin = 60.0_f32;
        let right_margin = 20.0_f32;
        let top_margin = 8.0_f32;
        let bottom_margin = 28.0_f32;

        let canvas_resp = ui
            .canvas(Sizing::FILL, Sizing::FILL)
            .focusable()
            .keys(&[Key::Left, Key::Right])
            .track_pointer()
            .aria_label("Token 每日趋势折线图")
            .paint(|p| {
                let (w, h) = p.size();
                if w <= left_margin + right_margin || h <= top_margin + bottom_margin {
                    return;
                }
                let plot_x = left_margin;
                let plot_y = top_margin;
                let plot_w = (w - left_margin - right_margin).max(1.0);
                let plot_h = (h - top_margin - bottom_margin).max(1.0);
                let theme = *p.theme();
                let axis_font = Font::ui(12.0);

                // Horizontal grid lines + Y-axis labels
                for tick in ticks {
                    let y = plot_y + tick.fraction * plot_h;
                    p.line((plot_x, y), (plot_x + plot_w, y), 1.0, theme.border);
                    let show_label = plot_h >= 80.0
                        || tick.fraction == 0.0
                        || (tick.fraction - 0.5).abs() < 1e-3
                        || tick.fraction == 1.0;
                    if show_label && !tick.label.is_empty() {
                        p.text(
                            axis_font,
                            (2.0, (y - 7.0).max(0.0)),
                            &tick.label,
                            theme.muted_foreground,
                        );
                    }
                }

                // Active vertical cursor line
                if !points.is_empty() {
                    let cx = plot_x + points[active].x * plot_w;
                    p.line(
                        (cx, plot_y),
                        (cx, plot_y + plot_h),
                        1.0,
                        theme.muted_foreground.alpha(0.45),
                    );
                }

                // Series line segments
                for seg in segments {
                    let color = series_color(&theme, mode, seg.series);
                    let stroke_w = if seg.series == 0 { 2.6 } else { 2.0 };
                    p.line(
                        (plot_x + seg.x1 * plot_w, plot_y + seg.y1 * plot_h),
                        (plot_x + seg.x2 * plot_w, plot_y + seg.y2 * plot_h),
                        stroke_w,
                        color,
                    );
                }

                // Data point markers
                for (i, pt) in points.iter().enumerate() {
                    let cx = plot_x + pt.x * plot_w;
                    let sz = if i == active { 9.0 } else { 7.0 };
                    if pt.primary_known {
                        draw_marker(
                            p,
                            (cx, plot_y + pt.primary_y * plot_h),
                            sz,
                            if mode == 2 { 1 } else { 0 },
                            series_color(&theme, mode, 0),
                            pt.primary_partial.then_some(theme.background),
                        );
                    }
                    if pt.secondary_known {
                        draw_marker(
                            p,
                            (cx, plot_y + pt.secondary_y * plot_h),
                            sz,
                            1,
                            series_color(&theme, mode, 1),
                            pt.secondary_partial.then_some(theme.background),
                        );
                    }
                    if pt.tertiary_known {
                        draw_marker(
                            p,
                            (cx, plot_y + pt.tertiary_y * plot_h),
                            sz,
                            2,
                            series_color(&theme, mode, 2),
                            pt.tertiary_partial.then_some(theme.background),
                        );
                    }
                }

                if !known {
                    p.text(
                        Font::ui(13.0),
                        (
                            plot_x + (plot_w - 200.0).max(0.0) * 0.5,
                            plot_y + plot_h * 0.5 - 8.0,
                        ),
                        "此范围没有已记录的 Token 用量",
                        theme.muted_foreground,
                    );
                }

                // X-axis date labels
                for pt in points {
                    if !pt.axis_label.is_empty() {
                        let lx = (plot_x + pt.x * plot_w - 18.0)
                            .clamp(plot_x - 14.0, plot_x + plot_w - 40.0);
                        p.text(
                            axis_font,
                            (lx, plot_y + plot_h + 8.0),
                            &pt.axis_label,
                            theme.muted_foreground,
                        );
                    }
                }
            });

        // Pointer hover / click hit-testing across points
        if !points.is_empty() {
            let rect = canvas_resp.rect();
            let plot_w = (rect.w - left_margin - right_margin).max(1.0);
            if canvas_resp.hovered() {
                ui.set_cursor(CursorIcon::Pointer);
                if let Some((px, _)) = ui.pointer() {
                    let local_x = (px - rect.x) / ui.subtree_scale();
                    let norm_x = ((local_x - left_margin) / plot_w).clamp(0.0, 1.0);
                    let mut nearest = 0usize;
                    let mut best_dist = f32::MAX;
                    for (i, pt) in points.iter().enumerate() {
                        let d = (pt.x - norm_x).abs();
                        if d < best_dist {
                            best_dist = d;
                            nearest = i;
                        }
                    }
                    view.token_chart_hovered = nearest as i32;
                    if canvas_resp.clicked() {
                        view.token_chart_selected = nearest as i32;
                        ui.focus(&canvas_resp);
                    }
                }
            } else {
                view.token_chart_hovered = -1;
            }

            // Left / Right keyboard navigation when focused
            if ui.key_pressed_on(&canvas_resp, Key::Left) {
                view.token_chart_selected = (active as i32 - 1).max(0);
                view.token_chart_hovered = -1;
            } else if ui.key_pressed_on(&canvas_resp, Key::Right) {
                view.token_chart_selected = (active as i32 + 1).min(count - 1);
                view.token_chart_hovered = -1;
            }

            // Bottom active-point readout
            let pt = &points[active];
            ui.column().w_fill().h(48).gap(4).children(|ui| {
                ui.row().w_fill().gap(10).items_center().children(|ui| {
                    ui.text(&pt.label).font_semibold().truncate();
                    ui.text(format!("总计 {}", pt.total))
                        .font_semibold()
                        .text_color(token_input_color(&t))
                        .truncate();
                    ui.text(&pt.detail).text_sm().muted().truncate().w_fill();
                });
                ui.text(format!(
                    "未缓存输入 {}    ·    缓存输入 {}    ·    输出 {}",
                    pt.uncached, pt.cached, pt.output
                ))
                .text_sm()
                .muted()
                .truncate();
            });
        }
    });
}
