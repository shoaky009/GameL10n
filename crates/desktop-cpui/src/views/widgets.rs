//! Shared CPUI widget helpers matching the original Slint primitives using CPUI's default theme.

use std::time::Duration;

use cpui::{ButtonVariant, Color, CursorIcon, IconName, Key, Response, Sizing, Theme, Tone, Ui};

use crate::state::{SelectOption, TokenDisplay};

pub const TRANSPARENT: Color = Color::hex(0).alpha(0.0);
const COPY_RESET_DURATION: Duration = Duration::from_millis(1200);

/// Maps original icon identifiers from `crates/desktop/ui/icons.slint` to `cpui::IconName`.
pub fn icon_for(name: &str) -> IconName {
    match name {
        "plus" => IconName::Plus,
        "close" => IconName::Close,
        "check" => IconName::Check,
        "check-square" => IconName::SquareCheck,
        "list-checks" => IconName::Checklist,
        "trash" => IconName::Trash,
        "copy" => IconName::Copy,
        "edit" => IconName::Edit,
        "save" => IconName::Save,
        "folder" => IconName::Folder,
        "folder-open" => IconName::FolderOpen,
        "search" => IconName::Search,
        "locate" => IconName::Locate,
        "languages" => IconName::Globe,
        "package" => IconName::Package,
        "download" => IconName::Download,
        "settings" => IconName::Gear,
        "sliders" => IconName::Settings,
        "library" => IconName::Layers,
        "chart" => IconName::Diagram,
        "info" => IconName::Info,
        "refresh" => IconName::Refresh,
        "rotate-ccw" => IconName::RotateCcw,
        "chevron-up" => IconName::ChevronUp,
        "chevron-down" => IconName::ChevronDown,
        "chevron-left" => IconName::ChevronLeft,
        "chevron-right" => IconName::ChevronRight,
        "arrow-up" => IconName::ArrowUp,
        "arrow-down" => IconName::ArrowDown,
        "play" => IconName::Play,
        "pause" => IconName::Pause,
        "stop" => IconName::Stop,
        "send" => IconName::Send,
        "sparkles" => IconName::Sparkle,
        "wrench" => IconName::Wrench,
        "filter-x" => IconName::ClearResults,
        "terminal" => IconName::Terminal,
        "external-link" => IconName::ExternalLink,
        "book" => IconName::FileText,
        "list" => IconName::List,
        "shield" => IconName::Shield,
        "gamepad" => IconName::PlaySquare,
        "arrow-down-to-line" => IconName::DownloadLine,
        "pin" => IconName::Pin,
        "archive" => IconName::Archive,
        _ => IconName::Info,
    }
}

pub fn accent_tint(t: &Theme) -> Color {
    t.accent.alpha(if t.is_dark() { 0.18 } else { 0.11 })
}

pub fn danger_tint(t: &Theme) -> Color {
    t.danger.alpha(if t.is_dark() { 0.18 } else { 0.11 })
}

pub fn warning_tint(t: &Theme) -> Color {
    t.warning.alpha(if t.is_dark() { 0.18 } else { 0.12 })
}

/// Purple accent used for "manual edit" / "adaptation" badges & chart series, matching Slint Theme.
pub fn manual_color(t: &Theme) -> Color {
    if t.is_dark() {
        Color::hex(0xa78bfa)
    } else {
        Color::hex(0x7c3aed)
    }
}

pub fn status_dot(ui: &mut Ui<'_>, size: f32, color: Color) {
    ui.row()
        .size(size, size)
        .rounded_full()
        .bg(color)
        .children(|_| {});
}

/// Renders a semantic badge matching Slint tones:
/// 0 = neutral, 1 = accent/automatic, 2 = manual/adaptation (purple), 3 = success/terminology,
/// 4 = warning/pending, 5 = danger/error.
pub fn badge(ui: &mut Ui<'_>, text: &str, tone: i32) {
    if text.is_empty() {
        return;
    }
    if tone == 2 {
        let t = ui.theme();
        let fg = manual_color(&t);
        let bg = fg.alpha(if t.is_dark() { 0.18 } else { 0.12 });
        ui.row().px(8).py(2).bg(bg).rounded_full().children(|ui| {
            ui.text(text).text_sm().text_color(fg);
        });
        return;
    }
    let cpui_tone = match tone {
        1 => Tone::Accent,
        3 => Tone::Success,
        4 => Tone::Warning,
        5 => Tone::Danger,
        _ => Tone::Neutral,
    };
    ui.badge(text).tone(cpui_tone);
}

pub fn token_caption(ui: &mut Ui<'_>, value: &TokenDisplay) {
    if value.text.is_empty() {
        return;
    }
    let resp = ui.text(&value.text).text_sm().muted().response();
    if !value.exact.is_empty() {
        ui.tooltip(&resp, &value.exact);
    }
}

pub fn report_text(ui: &mut Ui<'_>, text: &str) {
    ui.text(text).selectable();
}

pub fn report_text_colored(ui: &mut Ui<'_>, text: &str, color: Color) {
    ui.text(text).text_color(color).selectable();
}

pub fn section_heading(ui: &mut Ui<'_>, text: &str) {
    ui.text(text).text_size(16).font_semibold();
}

pub fn caption(ui: &mut Ui<'_>, text: &str) {
    ui.text(text).text_sm().muted();
}

/// Circular `?` help button with hover tooltip and click popover, matching Slint `HelpButton`.
pub fn help_button(ui: &mut Ui<'_>, id_salt: &str, topic: &str, description: &str) {
    if description.is_empty() {
        return;
    }
    ui.key(id_salt, |ui| {
        let aria = format!("{topic}说明");
        let resp = ui
            .button(&aria)
            .icon(IconName::Help)
            .icon_only()
            .ghost()
            .small()
            .tooltip(description)
            .response();
        ui.popover(&resp).w(324).children(|ui| {
            ui.text(description).text_sm();
        });
    });
}

/// Copy-to-clipboard icon button showing a temporary checkmark for 1200ms after click.
pub fn copy_button(ui: &mut Ui<'_>, id_salt: &str, label: &str, value: &str) {
    ui.key(("copy-btn", id_salt), |ui| {
        let now = ui.elapsed();
        let state = ui.local_mut(
            ("copy-state", id_salt),
            || (String::new(), Option::<Duration>::None),
            |(last_val, deadline)| {
                if *last_val != value {
                    *last_val = value.to_owned();
                    *deadline = None;
                }
                if let Some(until) = *deadline
                    && now >= until
                {
                    *deadline = None;
                }
                *deadline
            },
        );
        let copied = state.is_some();
        if let Some(until) = state {
            ui.request_repaint_after(until.saturating_sub(now));
        }
        let tip = if copied { "已复制" } else { label };
        let t = ui.theme();
        let enabled = !value.is_empty();
        let icon = if copied {
            IconName::Check
        } else {
            IconName::Copy
        };
        let clicked = ui.with_theme(
            if copied {
                cpui::Theme {
                    foreground: t.success,
                    ..t
                }
            } else {
                t
            },
            |ui| {
                ui.button(label)
                    .icon(icon)
                    .icon_only()
                    .ghost()
                    .small()
                    .disabled(!enabled)
                    .tooltip(tip)
                    .clicked()
            },
        );
        if clicked && enabled {
            ui.copy_text(value);
            let until = now + COPY_RESET_DURATION;
            ui.local_mut(
                ("copy-state", id_salt),
                || (String::new(), Option::<Duration>::None),
                |(last_val, deadline)| {
                    *last_val = value.to_owned();
                    *deadline = Some(until);
                },
            );
            ui.request_repaint_after(COPY_RESET_DURATION);
        }
    });
}

/// Small icon-only toolbar button matching Slint `IconButton`.
pub fn icon_button(
    ui: &mut Ui<'_>,
    icon: &str,
    tooltip: &str,
    enabled: bool,
    active: bool,
    danger: bool,
    primary: bool,
) -> bool {
    let t = ui.theme();
    let variant = if primary {
        ButtonVariant::Primary
    } else if active {
        ButtonVariant::Outline
    } else {
        ButtonVariant::Ghost
    };
    let custom_theme = if !primary && active && enabled {
        cpui::Theme {
            foreground: t.accent,
            border: t.accent,
            surface: accent_tint(&t),
            ..t
        }
    } else if !primary && danger && enabled {
        cpui::Theme {
            foreground: t.danger,
            ..t
        }
    } else {
        t
    };
    ui.with_theme(custom_theme, |ui| {
        let tip = if tooltip.is_empty() { icon } else { tooltip };
        ui.button(tip)
            .icon(icon_for(icon))
            .icon_only()
            .variant(variant)
            .small()
            .disabled(!enabled)
            .tooltip(tip)
            .clicked()
    })
}

/// Builder for styled action buttons mirroring Slint `ActionButton` with CPUI default button looks.
pub struct ActionBtn<'a> {
    text: &'a str,
    icon: Option<&'a str>,
    tooltip: &'a str,
    primary: bool,
    danger: bool,
    danger_solid: bool,
    subtle: bool,
    checked: bool,
    enabled: bool,
    compact: bool,
}

impl<'a> ActionBtn<'a> {
    pub fn new(text: &'a str) -> Self {
        Self {
            text,
            icon: None,
            tooltip: "",
            primary: false,
            danger: false,
            danger_solid: false,
            subtle: false,
            checked: false,
            enabled: true,
            compact: false,
        }
    }

    pub fn icon(mut self, icon: &'a str) -> Self {
        if !icon.is_empty() {
            self.icon = Some(icon);
        }
        self
    }

    pub fn tooltip(mut self, tooltip: &'a str) -> Self {
        self.tooltip = tooltip;
        self
    }

    pub fn primary(mut self, yes: bool) -> Self {
        self.primary = yes;
        self
    }

    pub fn danger(mut self, yes: bool) -> Self {
        self.danger = yes;
        self
    }

    pub fn danger_solid(mut self, yes: bool) -> Self {
        self.danger_solid = yes;
        self
    }

    pub fn subtle(mut self, yes: bool) -> Self {
        self.subtle = yes;
        self
    }

    pub fn checked(mut self, yes: bool) -> Self {
        self.checked = yes;
        self
    }

    pub fn enabled(mut self, yes: bool) -> Self {
        self.enabled = yes;
        self
    }

    pub fn compact(mut self, yes: bool) -> Self {
        self.compact = yes;
        self
    }

    pub fn show(self, ui: &mut Ui<'_>) -> bool {
        self.show_response(ui).clicked()
    }

    pub fn show_response(self, ui: &mut Ui<'_>) -> Response {
        let t = ui.theme();
        let variant = if self.danger_solid {
            ButtonVariant::Danger
        } else if self.primary {
            ButtonVariant::Primary
        } else if self.subtle && !self.checked {
            ButtonVariant::Ghost
        } else {
            ButtonVariant::Outline
        };
        let custom_theme = if !self.primary && !self.danger_solid && self.danger && self.enabled {
            cpui::Theme {
                foreground: t.danger,
                border: t.danger.alpha(0.45),
                ..t
            }
        } else if !self.primary && !self.danger_solid && self.checked && self.enabled {
            cpui::Theme {
                foreground: t.accent,
                border: t.accent,
                muted: accent_tint(&t),
                surface: accent_tint(&t),
                ..t
            }
        } else {
            t
        };
        ui.with_theme(custom_theme, |ui| {
            let mut btn = ui
                .button(self.text)
                .variant(variant)
                .disabled(!self.enabled);
            if self.compact {
                btn = btn.small();
            }
            if let Some(icon) = self.icon {
                btn = btn.icon(icon_for(icon));
            }
            if !self.tooltip.is_empty() {
                btn = btn.tooltip(self.tooltip);
            }
            btn.response()
        })
    }
}

pub fn link_button(ui: &mut Ui<'_>, text: &str, enabled: bool, tooltip: &str) -> bool {
    let mut btn = ui.button(text).link().small().disabled(!enabled);
    if !tooltip.is_empty() {
        btn = btn.tooltip(tooltip);
    }
    btn.clicked()
}

/// Sidebar navigation button matching Slint `NavigationButton`.
pub fn nav_button(ui: &mut Ui<'_>, text: &str, icon: &str, selected: bool) -> bool {
    let t = ui.theme();
    let bg = if selected {
        accent_tint(&t)
    } else {
        TRANSPARENT
    };
    let hover_bg = if selected { accent_tint(&t) } else { t.muted };
    let (_, resp) = ui
        .row()
        .w_fill()
        .h(36)
        .px(10)
        .gap(9)
        .items_center()
        .rounded_md()
        .bg(bg)
        .hover(|s| s.bg(hover_bg))
        .children_with_response(|ui| {
            ui.icon(icon_for(icon)).size(16).text_color(if selected {
                t.accent
            } else {
                t.muted_foreground
            });
            let txt =
                ui.text(text)
                    .truncate()
                    .text_color(if selected { t.accent } else { t.foreground });
            if selected {
                txt.font_semibold();
            }
        });
    if resp.hovered() {
        ui.set_cursor(CursorIcon::Pointer);
    }
    resp.clicked()
}

/// Horizontal underline tab matching Slint `TabItem`.
pub fn tab_item(
    ui: &mut Ui<'_>,
    text: &str,
    icon: Option<&str>,
    selected: bool,
    has_indicator: bool,
    indicator_color: Color,
) -> bool {
    let t = ui.theme();
    let hover_bg = if selected { TRANSPARENT } else { t.muted };
    let (_, resp) = ui
        .column()
        .h(34)
        .rounded_sm()
        .hover(|s| s.bg(hover_bg))
        .justify_between()
        .children_with_response(|ui| {
            ui.row().px(12).h(32).gap(7).items_center().children(|ui| {
                if let Some(name) = icon {
                    ui.icon(icon_for(name)).size(15).text_color(if selected {
                        t.accent
                    } else {
                        t.muted_foreground
                    });
                }
                let mut label = ui.text(text).truncate().text_color(if selected {
                    t.accent
                } else {
                    t.foreground
                });
                if selected {
                    label = label.font_semibold();
                }
                drop(label);
                if has_indicator {
                    status_dot(ui, 6.0, indicator_color);
                }
            });
            if selected {
                ui.row().w_fill().px(8).children(|ui| {
                    ui.row()
                        .w_fill()
                        .h(2)
                        .rounded(1)
                        .bg(t.accent)
                        .children(|_| {});
                });
            }
        });
    if resp.hovered() {
        ui.set_cursor(CursorIcon::Pointer);
    }
    resp.clicked()
}

/// Progress bar matching Slint `RunningProgressBar`: indeterminate when `value <= 0.0`.
pub fn running_progress_bar(ui: &mut Ui<'_>, fraction: f32) {
    let value = (fraction > 0.0).then_some(f64::from(fraction.clamp(0.0, 1.0)));
    ui.progress(value);
}

/// Selectable row container with a 3px left accent strip when selected, matching `SelectableListRow`.
pub fn selectable_row<R>(
    ui: &mut Ui<'_>,
    height: Option<f32>,
    selected: bool,
    body: impl FnOnce(&mut Ui<'_>) -> R,
) -> (R, Response) {
    let t = ui.theme();
    let bg = if selected {
        accent_tint(&t)
    } else {
        TRANSPARENT
    };
    let hover_bg = if selected { accent_tint(&t) } else { t.muted };
    let mut row = ui
        .row()
        .w_fill()
        .bg(bg)
        .hover(|s| s.bg(hover_bg))
        .overflow_hidden();
    if let Some(h) = height {
        row = row.h(h);
    }
    let (res, resp) = row.children_with_response(|ui| {
        if selected {
            ui.row().w(3).h_fill().py(8).children(|ui| {
                ui.row().w(3).h_fill().bg(t.accent).children(|_| {});
            });
        }
        body(ui)
    });
    if resp.hovered() {
        ui.set_cursor(CursorIcon::Pointer);
    }
    (res, resp)
}

/// Convenience wrapper for `ui.select` backed by an `i32` index and `&[&str]` / `&[String]` labels.
pub fn select_index_strs(
    ui: &mut Ui<'_>,
    current: &mut i32,
    labels: &[&str],
    width: Option<Sizing>,
) -> bool {
    let options: Vec<(i32, &str)> = labels
        .iter()
        .enumerate()
        .map(|(i, label)| (i as i32, *label))
        .collect();
    let mut sel = ui.select(current, &options);
    if let Some(w) = width {
        sel = sel.w(w);
    }
    sel.changed()
}

pub fn select_index_strings(
    ui: &mut Ui<'_>,
    current: &mut i32,
    labels: &[String],
    width: Option<Sizing>,
    disabled: bool,
) -> bool {
    let options: Vec<(i32, &str)> = labels
        .iter()
        .enumerate()
        .map(|(i, label)| (i as i32, label.as_str()))
        .collect();
    let mut sel = ui.select(current, &options).disabled(disabled);
    if let Some(w) = width {
        sel = sel.w(w);
    }
    sel.changed()
}

/// Searchable dropdown matching Slint `SearchableSelect` in `metrics.slint`.
#[allow(clippy::too_many_arguments)]
pub fn searchable_select(
    ui: &mut Ui<'_>,
    id_salt: &str,
    selected_key: &str,
    selected_label: &str,
    empty_label: &str,
    search_placeholder: &str,
    options: &[SelectOption],
    width: Sizing,
    mut on_search: impl FnMut(&str),
    mut on_select: impl FnMut(&str, &str),
) {
    ui.key(("searchable-select", id_salt), |ui| {
        let t = ui.theme();
        let display = if selected_label.is_empty() {
            empty_label
        } else {
            selected_label
        };
        let mut cleared = false;
        let (_, trigger) = ui
            .row()
            .w(width)
            .h(32)
            .px(10)
            .gap(4)
            .items_center()
            .bg_surface()
            .bordered()
            .rounded_md()
            .hover(|s| s.border(1, t.border_strong))
            .children_with_response(|ui| {
                ui.text(display)
                    .truncate()
                    .w_fill()
                    .text_color(if selected_key.is_empty() {
                        t.muted_foreground
                    } else {
                        t.foreground
                    });
                if !selected_key.is_empty() {
                    let clr = ui
                        .button("清除筛选")
                        .icon(IconName::Close)
                        .icon_only()
                        .ghost()
                        .small()
                        .tooltip("清除筛选")
                        .clicked();
                    if clr {
                        cleared = true;
                    }
                }
                ui.icon(IconName::ChevronDown)
                    .size(13)
                    .text_color(t.muted_foreground);
            });
        if trigger.hovered() {
            ui.set_cursor(CursorIcon::Pointer);
        }
        if cleared {
            on_select("", empty_label);
            return;
        }
        if trigger.clicked() {
            ui.local_mut(("ss-query", id_salt), String::new, |q| q.clear());
            on_search("");
        }
        let popup_w = trigger.rect().w.max(260.0);
        ui.popover(&trigger).w(popup_w).children(|ui| {
            let mut query = ui.local(("ss-query", id_salt), String::new);
            let mut query_changed = false;
            let mut submitted = false;
            ui.row().w_fill().gap(4).items_center().children(|ui| {
                let input = ui
                    .text_input(&mut query)
                    .placeholder(search_placeholder)
                    .autofocus()
                    .w_fill()
                    .response();
                query_changed = input.changed();
                submitted = input.submitted();
                if !query.is_empty()
                    && ui
                        .button("清空搜索")
                        .icon(IconName::Close)
                        .icon_only()
                        .ghost()
                        .small()
                        .tooltip("清空搜索")
                        .clicked()
                {
                    query.clear();
                    query_changed = true;
                }
            });
            if query_changed {
                ui.local_mut(("ss-query", id_salt), String::new, |q| {
                    q.clone_from(&query);
                });
                on_search(&query);
            }
            if submitted && let Some(first) = options.first() {
                on_select(&first.key, &first.label);
                ui.close_popover();
                return;
            }
            ui.separator();
            if options.is_empty() {
                ui.row().w_fill().p(12).children(|ui| {
                    ui.text("没有匹配项").text_sm().muted();
                });
            } else {
                let row_h = 30.0_f32;
                let list_h = (options.len() as f32 * row_h).min(240.0);
                let mut picked: Option<(String, String)> = None;
                ui.list(options.len())
                    .row_height(row_h)
                    .h(list_h)
                    .show(|ui, idx| {
                        let opt = &options[idx];
                        let is_sel = opt.key == selected_key;
                        let (_, row_resp) = ui
                            .row()
                            .w_fill()
                            .h(row_h)
                            .px(10)
                            .gap(6)
                            .items_center()
                            .rounded_sm()
                            .bg(if is_sel { accent_tint(&t) } else { TRANSPARENT })
                            .hover(|s| s.bg(if is_sel { accent_tint(&t) } else { t.muted }))
                            .children_with_response(|ui| {
                                let mut label = ui
                                    .text(&opt.label)
                                    .text_sm()
                                    .truncate()
                                    .w_fill()
                                    .text_color(if is_sel { t.accent } else { t.foreground });
                                if is_sel {
                                    label = label.font_semibold();
                                }
                                drop(label);
                                if is_sel {
                                    ui.icon(IconName::Check).size(13).text_color(t.accent);
                                }
                            });
                        if row_resp.hovered() {
                            ui.set_cursor(CursorIcon::Pointer);
                        }
                        if row_resp.clicked() {
                            picked = Some((opt.key.clone(), opt.label.clone()));
                        }
                    });
                if let Some((k, l)) = picked {
                    on_select(&k, &l);
                    ui.close_popover();
                }
            }
        });
    });
}

/// Checks if a shortcut was pressed in `ui.input().shortcuts` and optionally consumes its key
/// (needed for `Ctrl+Enter`, `Alt+Up`, `Alt+Down` which focused `TextInput`s would otherwise eat).
pub fn consume_shortcut_over_input(ui: &mut Ui<'_>, shortcut: cpui::Shortcut, key: Key) -> bool {
    if ui.input().shortcuts.contains(&shortcut) {
        ui.take_key(key);
        true
    } else {
        false
    }
}
