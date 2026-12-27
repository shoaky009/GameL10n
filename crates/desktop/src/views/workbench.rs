//! Translation and proofreading workbench.

use std::time::Duration;

use cpui::{CursorIcon, Key, Shortcut, Sizing, Ui};

use crate::{
    state::{AppState, TEXT_ROW_HEIGHT},
    ui_contract::{modal, page_arg},
    views::{
        ViewState,
        widgets::{
            ActionBtn, accent_tint, badge, caption, consume_shortcut_over_input, copy_button,
            icon_button, icon_for, link_button, report_text, report_text_colored,
            select_index_strings, select_index_strs, warning_tint,
        },
    },
};

const STATUS_LABELS: [&str; 11] = [
    "全部状态与来源",
    "未翻译",
    "待校对",
    "已校对",
    "已保护译文",
    "格式问题",
    "翻译失败",
    "有候选",
    "自动译文",
    "人工译文",
    "历史来源未记录",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum SelectionControls {
    Ready,
    Loading,
    Pending,
    ShowingProgress,
}

impl SelectionControls {
    fn current(ui: &mut Ui<'_>, app: &AppState) -> Self {
        if app.loading {
            return Self::Loading;
        }
        if !app.selection_busy {
            return Self::Ready;
        }
        let now = ui.elapsed();
        let deadline = ui.local(("selection-notice", &app.project_id), || {
            now + Duration::from_millis(150)
        });
        if now < deadline {
            ui.request_repaint_after(deadline - now);
            Self::Pending
        } else {
            Self::ShowingProgress
        }
    }

    // Block actions on stale selections immediately. Brief saves should not flash
    // all the checkboxes and buttons or brighten controls that were already disabled.
    fn show(
        self,
        ui: &mut Ui<'_>,
        enabled: bool,
        draw: impl FnOnce(&mut Ui<'_>, bool) -> bool,
    ) -> bool {
        if self == Self::Pending && enabled {
            let mut theme = ui.theme();
            theme.disabled_opacity = 1.0;
            ui.with_theme(theme, |ui| draw(ui, false))
        } else {
            draw(ui, self == Self::Ready && enabled)
        }
    }

    fn button(self, ui: &mut Ui<'_>, enabled: bool, button: ActionBtn<'_>) -> bool {
        self.show(ui, enabled, |ui, enabled| button.enabled(enabled).show(ui))
    }
}

fn context_locate_button(ui: &mut Ui<'_>, tooltip: &str, enabled: bool) -> bool {
    let t = ui.theme();
    let (_, resp) = ui
        .row()
        .h(24)
        .px(5)
        .gap(4)
        .items_center()
        .rounded_sm()
        .hover(|s| s.bg(t.muted))
        .disabled(!enabled)
        .children_with_response(|ui| {
            ui.icon(icon_for("locate")).size(13).text_color(if enabled {
                t.accent
            } else {
                t.muted_foreground
            });
            ui.text("查看上下文")
                .text_sm()
                .truncate()
                .text_color(if enabled {
                    t.accent
                } else {
                    t.muted_foreground
                });
        });
    if resp.hovered() && enabled {
        ui.set_cursor(CursorIcon::Pointer);
    }
    if !tooltip.is_empty() {
        ui.tooltip(&resp, tooltip);
    }
    enabled && resp.clicked()
}

fn clear_all_filters(app: &mut AppState) {
    app.text_query.clear();
    app.resource_filter = 0;
    app.kind_filter = 0;
    app.status_filter = 0;
    app.only_selected = false;
    app.only_patch_failure = false;
    app.invoke_action("texts", page_arg::FIRST);
}

pub fn render(ui: &mut Ui<'_>, app: &mut AppState, view: &mut ViewState) {
    // Auto-collapse details when switching rows; auto-expand when a new candidate arrives.
    if view.last_editor_id != app.editor_id {
        view.last_editor_id = app.editor_id.clone();
        view.editor_details_open = false;
    }
    if view.last_candidate != app.candidate {
        view.last_candidate = app.candidate.clone();
        if !app.candidate.is_empty() {
            view.editor_details_open = true;
        }
    }

    let selection = SelectionControls::current(ui, app);
    let has_active_filters = !app.text_query.is_empty()
        || app.resource_filter > 0
        || app.kind_filter > 0
        || app.status_filter > 0
        || app.only_selected
        || app.only_patch_failure;
    let editor_ready = !app.editor_id.is_empty() && !app.loading;

    // Keyboard shortcuts (only when no modal is open).
    if app.modal.is_empty() {
        let shortcuts = &ui.input().shortcuts;
        if shortcuts.contains(&Shortcut::new('k').ctrl())
            || shortcuts.contains(&Shortcut::command('k'))
        {
            view.workbench_focus_search = true;
        } else if editor_ready
            && app.editor_editable
            && (shortcuts.contains(&Shortcut::new('s').ctrl())
                || shortcuts.contains(&Shortcut::command('s')))
        {
            app.invoke_action("save-edit", "");
        } else if editor_ready
            && app.editor_editable
            && consume_shortcut_over_input(ui, Shortcut::new(Key::Enter).ctrl(), Key::Enter)
        {
            app.invoke_action("review-next", "");
        } else if editor_ready
            && consume_shortcut_over_input(ui, Shortcut::new(Key::Up).alt(), Key::Up)
        {
            app.invoke_action("editor-step", "-1");
        } else if editor_ready
            && consume_shortcut_over_input(ui, Shortcut::new(Key::Down).alt(), Key::Down)
        {
            app.invoke_action("editor-step", "1");
        } else if editor_ready
            && has_active_filters
            && ui.input().shortcuts.contains(&Shortcut::new('g').alt())
        {
            let id = app.editor_id.clone();
            app.invoke_action("locate-context", id);
        }
    }

    let t = ui.theme();

    ui.column().fill().gap(6).children(|ui| {
        // Row 1: Primary action bar + counts
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            let translate_label =
                if app.preview_translation_resumable && !app.preview_translation_running {
                    "继续翻译…"
                } else {
                    "全量翻译"
                };
            if ActionBtn::new(translate_label)
                .icon("languages")
                .primary(app.selected_texts == 0)
                .enabled(
                    app.can_start_translation()
                        && (app.has_workbench_text() || app.preview_translation_resumable),
                )
                .show(ui)
            {
                app.invoke_action("translate", "all");
            }

            if selection.button(
                ui,
                app.selected_texts > 0 && !app.busy,
                ActionBtn::new("生成补丁")
                    .icon("package")
                    .tooltip("使用所选文本生成补丁，缺少的译文会先自动翻译。"),
            ) {
                app.invoke_action("translate", "trial");
            }

            if ActionBtn::new("安装补丁")
                .icon("download")
                .enabled(app.can_install_patch())
                .tooltip("安装本项目最近生成的补丁。")
                .show(ui)
            {
                app.modal = modal::INSTALL.into();
            }

            let term_label = if app.terminology_extracting {
                "提取术语中…".to_owned()
            } else if app.terminology_ready_count > 0 {
                format!("候选术语 ({})", app.terminology_ready_count)
            } else {
                "提取术语".to_owned()
            };
            let term_tip = if app.terminology_extracting {
                "正在后台提取术语，可继续其他操作；可在底部任务栏停止".to_owned()
            } else if app.terminology_ready_count > 0 {
                format!(
                    "查看并合并已提取的 {} 条候选术语",
                    app.terminology_ready_count
                )
            } else if !app.has_json_batch_api {
                "需在项目翻译设置中选用批量 JSON 格式的 API".to_owned()
            } else if !app.has_workbench_text() {
                "提取出游戏文本后即可自动提取术语".to_owned()
            } else {
                "在后台使用批量 JSON 翻译 API 自动提取角色名与术语".to_owned()
            };
            let term_ready = !app.terminology_extracting && app.terminology_ready_count > 0;
            if ActionBtn::new(&term_label)
                .icon("sparkles")
                .checked(term_ready)
                .enabled(term_ready || app.can_extract_terminology())
                .tooltip(&term_tip)
                .show(ui)
            {
                if term_ready {
                    app.invoke_action("terminology-review", "");
                } else {
                    app.invoke_action("terminology-extract", "");
                }
            }

            if app.can_auto_install_after_adapt() {
                let auto_label = if app.auto_install_after_adapt {
                    "已开启：适配后自动生成并安装"
                } else {
                    "适配后自动生成并安装"
                };
                let auto_tip = if app.auto_install_after_adapt {
                    "点击取消。适配完成后将自动使用已译文本生成并安装补丁（安装前请关闭游戏）。"
                } else {
                    "适配成功后，自动使用当前已译文本生成并安装补丁（安装前请关闭游戏）。"
                };
                if ActionBtn::new(auto_label)
                    .icon(if app.auto_install_after_adapt {
                        "check"
                    } else {
                        "download"
                    })
                    .checked(app.auto_install_after_adapt)
                    .primary(!app.auto_install_after_adapt)
                    .tooltip(auto_tip)
                    .show(ui)
                {
                    app.invoke_action("toggle-auto-install", "");
                }
            }

            let counts_str = if app.translation_preview {
                format!("识别中 · {}", app.counts)
            } else {
                app.counts.clone()
            };
            ui.text(&counts_str).text_sm().muted().truncate().w_fill();
        });

        // Row 2: Search + filter dropdowns + clear filters button
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            let search_resp = ui
                .text_input(&mut app.text_query)
                .placeholder("搜索原文/译文/位置，空格分隔关键词 (Ctrl+K)")
                .aria_label("搜索原文/译文/位置")
                .w_fill()
                .response();
            if view.workbench_focus_search {
                view.workbench_focus_search = false;
                ui.focus(&search_resp);
            }
            if search_resp.changed() {
                app.invoke_action("texts", page_arg::FIRST);
            }

            if select_index_strings(
                ui,
                &mut app.resource_filter,
                &app.resources,
                Some(Sizing::Fixed(150.0)),
                false,
            ) {
                app.invoke_action("texts", page_arg::FIRST);
            }
            if select_index_strings(
                ui,
                &mut app.kind_filter,
                &app.kind_labels,
                Some(Sizing::Fixed(120.0)),
                false,
            ) {
                app.invoke_action("texts", page_arg::FIRST);
            }
            if select_index_strs(
                ui,
                &mut app.status_filter,
                &STATUS_LABELS,
                Some(Sizing::Fixed(156.0)),
            ) {
                app.invoke_action("texts", page_arg::FIRST);
            }
            if icon_button(
                ui,
                "filter-x",
                "清除全部搜索与筛选条件",
                has_active_filters,
                false,
                false,
                false,
            ) {
                clear_all_filters(app);
            }
        });

        // Optional patch failure filter checkbox
        if !app.patch_failure_unit_ids.is_empty()
            && ui
                .checkbox(&mut app.only_patch_failure, "仅显示构建错误关联的译文")
                .changed()
        {
            app.invoke_action("texts", page_arg::FIRST);
        }

        // Row 3: Selection bar
        ui.row()
            .w_fill()
            .h(34)
            .px(8)
            .gap(8)
            .items_center()
            .rounded_md()
            .bg(if app.selected_texts > 0 {
                accent_tint(&t)
            } else {
                crate::views::widgets::TRANSPARENT
            })
            .children(|ui| {
                let only_selected_disabled = !(app.selected_texts > 0 || app.only_selected);
                if ui
                    .checkbox(&mut app.only_selected, "仅显示已选")
                    .disabled(only_selected_disabled)
                    .changed()
                {
                    app.invoke_action("texts", page_arg::FIRST);
                }
                ui.vertical_separator();

                if app.selected_texts == 0 {
                    ui.row().gap(12).items_center().children(|ui| {
                        if selection.show(ui, !app.texts.is_empty(), |ui, enabled| {
                            link_button(ui, "选本页", enabled, "")
                        }) {
                            app.invoke_action("select-page", "");
                        }
                        if selection.show(ui, app.text_total > 0, |ui, enabled| {
                            link_button(ui, "全选匹配", enabled, "")
                        }) {
                            app.invoke_action("select-matching", "");
                        }
                    });
                } else {
                    if selection.button(
                        ui,
                        app.can_start_translation() && (!app.busy || app.translation_preview),
                        ActionBtn::new("翻译所选")
                            .icon("languages")
                            .primary(true)
                            .compact(true),
                    ) {
                        app.invoke_action("translate", "selected");
                    }
                    if selection.button(
                        ui,
                        !app.busy,
                        ActionBtn::new("重新翻译")
                            .icon("refresh")
                            .compact(true)
                            .tooltip("重新翻译所选文本"),
                    ) {
                        app.invoke_action("retranslate-dialog", "");
                    }
                    if selection.button(
                        ui,
                        app.editor_editable,
                        ActionBtn::new("批量确认校对")
                            .icon("check-square")
                            .compact(true),
                    ) {
                        app.invoke_action("bulk-review", "");
                    }
                    if selection.button(
                        ui,
                        true,
                        ActionBtn::new("取消选择")
                            .icon("close")
                            .subtle(true)
                            .compact(true)
                            .tooltip("取消全部选择"),
                    ) {
                        app.invoke_action("select-clear", "");
                    }
                }

                let show_progress = selection == SelectionControls::ShowingProgress;
                if app.selected_texts > 0 || show_progress {
                    let msg = if show_progress {
                        "更新中…".to_owned()
                    } else {
                        format!("已选 {} 条", app.selected_texts)
                    };
                    ui.text(msg)
                        .text_sm()
                        .font_semibold()
                        .text_color(t.accent)
                        .truncate();
                }
                ui.spacer();
            });

        // Patch diff banner
        if app.patch_diff_against_installed && app.patch_pending_changes > 0 && !app.busy {
            let has_invalid = app.patch_diff_invalid > 0;
            ui.row()
                .w_fill()
                .px(10)
                .py(5)
                .gap(8)
                .items_center()
                .bg(if has_invalid {
                    warning_tint(&t)
                } else {
                    accent_tint(&t)
                })
                .border(
                    1,
                    if has_invalid {
                        t.warning.alpha(0.38)
                    } else {
                        t.accent.alpha(0.32)
                    },
                )
                .rounded_md()
                .children(|ui| {
                    let msg = if has_invalid {
                        format!(
                            "{}（含 {} 条格式问题）",
                            app.patch_diff_summary, app.patch_diff_invalid
                        )
                    } else {
                        app.patch_diff_summary.clone()
                    };
                    ui.text(msg).text_sm().w_fill();
                    if !has_invalid
                        && selection.button(
                            ui,
                            app.can_rebuild_install_patch(),
                            ActionBtn::new("更新并安装补丁")
                                .icon("refresh")
                                .primary(true)
                                .compact(true)
                                .tooltip(if app.source_materials_cleared {
                                    "原文工作资源已清理，重新生成补丁需要先重新识别"
                                } else {
                                    "使用最新译文重新生成补丁并直接安装到游戏目录（安装前请关闭游戏）"
                                }),
                        )
                    {
                        app.invoke_action("rebuild-install-patch", "");
                    }
                    if ActionBtn::new("补丁页")
                        .icon("package")
                        .subtle(true)
                        .compact(true)
                        .show(ui)
                    {
                        app.invoke_action("tab", "2");
                    }
                });
        }

        // Terminology affected banner
        if app.terminology_affected_count > 0 {
            ui.row()
                .w_fill()
                .px(10)
                .py(5)
                .gap(8)
                .items_center()
                .bg(accent_tint(&t))
                .border(1, t.accent.alpha(0.32))
                .rounded_md()
                .children(|ui| {
                    ui.text(format!(
                        "术语表已更新：有 {} 条已译文本包含变更的术语。",
                        app.terminology_affected_count
                    ))
                    .text_sm()
                    .w_fill();
                    if selection.button(
                        ui,
                        true,
                        ActionBtn::new("选中受影响文本").icon("check-square").compact(true),
                    ) {
                        app.invoke_action("terminology-select-affected", "");
                    }
                    if icon_button(ui, "close", "关闭提示", true, false, false, false) {
                        app.invoke_action("terminology-dismiss-affected", "");
                    }
                });
        }

        // Main split: left text list + right proofread editor
        ui.row().fill().gap(12).children(|ui| {
            render_text_list(ui, app, selection, has_active_filters);
            if !app.editor_id.is_empty() {
                render_editor_pane(ui, app, view, editor_ready, has_active_filters);
            }
        });
    });
}

fn render_text_list(
    ui: &mut Ui<'_>,
    app: &mut AppState,
    selection: SelectionControls,
    has_active_filters: bool,
) {
    let t = ui.theme();
    ui.column()
        .fill()
        .bg_surface()
        .bordered()
        .rounded_md()
        .overflow_hidden()
        .children(|ui| {
            if !app.texts.is_empty() {
                // Column header
                ui.row()
                    .w_fill()
                    .h(24)
                    .pl(34)
                    .pr(12)
                    .gap(16)
                    .items_center()
                    .bg_muted()
                    .children(|ui| {
                        ui.text("原文").text_sm().muted().w_fill();
                        ui.text("译文").text_sm().muted().w_fill();
                    });
                ui.separator();

                let mut toggle_select: Option<(String, bool)> = None;
                let mut edit_row: Option<String> = None;
                let mut locate_row: Option<String> = None;
                let editor_id = app.editor_id.clone();
                let loading = app.loading;
                let count = app.texts.len();

                let list_resp = ui
                    .list(count)
                    .row_height(TEXT_ROW_HEIGHT)
                    .fill()
                    .show(|ui, idx| {
                        let row = &app.texts[idx];
                        let is_active = row.id == editor_id;
                        ui.column()
                            .w_fill()
                            .h(TEXT_ROW_HEIGHT)
                            .bg(if is_active {
                                accent_tint(&t)
                            } else {
                                t.surface
                            })
                            .overflow_hidden()
                            .children(|ui| {
                                ui.row().w_fill().h_fill().children(|ui| {
                                    if is_active {
                                        ui.row()
                                            .w(3)
                                            .h_fill()
                                            .py(6)
                                            .children(|ui| {
                                                ui.row()
                                                    .w(3)
                                                    .h_fill()
                                                    .bg(t.accent)
                                                    .children(|_| {});
                                            });
                                    }
                                    ui.row()
                                        .fill()
                                        .pl(if is_active { 5 } else { 8 })
                                        .pr(12)
                                        .py(6)
                                        .gap(8)
                                        .items_start()
                                        .children(|ui| {
                                            let mut sel = row.selected;
                                            if selection.show(ui, true, |ui, enabled| {
                                                ui.checkbox(&mut sel, "")
                                                    .aria_label(format!("选择原文 {}", row.source))
                                                    .disabled(!enabled)
                                                    .changed()
                                            }) {
                                                toggle_select = Some((row.id.clone(), sel));
                                            }

                                            ui.column().fill().gap(3).children(|ui| {
                                                // Top line: location + metadata
                                                let (_, loc_resp) = ui
                                                    .row()
                                                    .w_fill()
                                                    .h(18)
                                                    .gap(8)
                                                    .items_center()
                                                    .children_with_response(|ui| {
                                                        ui.text(&row.location)
                                                            .text_sm()
                                                            .muted()
                                                            .truncate()
                                                            .w_fill();
                                                        if !row.metadata.is_empty() {
                                                            ui.text(&row.metadata)
                                                                .text_sm()
                                                                .muted()
                                                                .truncate()
                                                                .w(Sizing::Fit);
                                                        }
                                                    });
                                                if loc_resp.hovered() && !loading {
                                                    ui.set_cursor(CursorIcon::Pointer);
                                                }
                                                if !loading && loc_resp.clicked() {
                                                    edit_row = Some(row.id.clone());
                                                }

                                                // Middle line: status badges + optional locate-context
                                                ui.row()
                                                    .w_fill()
                                                    .h(24)
                                                    .gap(6)
                                                    .items_center()
                                                    .children(|ui| {
                                                        let (orig_label, orig_tone) =
                                                            if row.translation.is_empty() {
                                                                ("未翻译", 0)
                                                            } else if row.origin == 1 {
                                                                ("自动", 1)
                                                            } else if row.origin == 2 {
                                                                ("人工", 2)
                                                            } else {
                                                                ("来源未知", 0)
                                                            };
                                                        badge(ui, orig_label, orig_tone);
                                                        if row.invalid
                                                            || !row.translation.is_empty()
                                                        {
                                                            let (st_label, st_tone) = if row.invalid
                                                            {
                                                                ("格式问题", 5)
                                                            } else if row.reviewed {
                                                                ("已校对", 3)
                                                            } else {
                                                                ("待校对", 4)
                                                            };
                                                            badge(ui, st_label, st_tone);
                                                        }
                                                        if row.failed {
                                                            badge(ui, "翻译失败", 5);
                                                        }
                                                        if row.candidate {
                                                            badge(ui, "有候选", 1);
                                                        }
                                                        ui.spacer();
                                                        if has_active_filters
                                                            && context_locate_button(
                                                                ui,
                                                                "清空搜索与筛选，跳到该条所在页查看相邻文本",
                                                                !loading,
                                                            )
                                                        {
                                                            locate_row = Some(row.id.clone());
                                                        }
                                                    });

                                                // Bottom 2 columns: source & translation + copy
                                                ui.row()
                                                    .w_fill()
                                                    .h(44)
                                                    .gap(16)
                                                    .items_start()
                                                    .children(|ui| {
                                                        let (_, src_resp) = ui
                                                            .row()
                                                            .fill()
                                                            .gap(4)
                                                            .overflow_hidden()
                                                            .children_with_response(|ui| {
                                                                ui.text(&row.source)
                                                                    .muted()
                                                                    .line_clamp(2)
                                                                    .w_fill();
                                                                copy_button(
                                                                    ui,
                                                                    &format!("src-{}", row.id),
                                                                    "复制原文",
                                                                    &row.source,
                                                                );
                                                            });
                                                        if src_resp.hovered() && !loading {
                                                            ui.set_cursor(CursorIcon::Pointer);
                                                        }
                                                        if !loading
                                                            && src_resp.clicked()
                                                            && row.id != editor_id
                                                        {
                                                            edit_row = Some(row.id.clone());
                                                        }

                                                        let (_, tr_resp) = ui
                                                            .row()
                                                            .fill()
                                                            .gap(4)
                                                            .overflow_hidden()
                                                            .children_with_response(|ui| {
                                                                ui.text(&row.translation)
                                                                    .line_clamp(2)
                                                                    .w_fill();
                                                                copy_button(
                                                                    ui,
                                                                    &format!("tr-{}", row.id),
                                                                    "复制译文",
                                                                    &row.translation,
                                                                );
                                                            });
                                                        if tr_resp.hovered() && !loading {
                                                            ui.set_cursor(CursorIcon::Pointer);
                                                        }
                                                        if !loading
                                                            && tr_resp.clicked()
                                                            && row.id != editor_id
                                                        {
                                                            edit_row = Some(row.id.clone());
                                                        }
                                                    });
                                            });
                                        });
                                });
                                ui.separator();
                            });
                    });

                app.text_list_viewport_height = list_resp.rect().h;
                if let Some(target) = app.pending_text_scroll_y.take() {
                    ui.set_scroll_offset(&list_resp, target);
                }
                app.text_scroll_y = ui.scroll_offset(&list_resp);

                if let Some((id, checked)) = toggle_select {
                    if let Some(row) = app.texts.iter_mut().find(|r| r.id == id) {
                        row.selected = checked;
                    }
                    app.invoke_action(
                        if checked {
                            "select-text"
                        } else {
                            "deselect-text"
                        },
                        id,
                    );
                } else if let Some(id) = locate_row {
                    app.invoke_action("locate-context", id);
                } else if let Some(id) = edit_row {
                    app.invoke_action("edit-text", id);
                }
            } else {
                ui.column().fill().p(12).gap(8).children(|ui| {
                    let msg = if app.loading {
                        "正在加载文本…"
                    } else if !app.has_workbench_text() {
                        if app.preview_translation_resumable {
                            "可继续上次翻译。识别完成后可查看正式文本。"
                        } else if app.preview_translation_running {
                            "正在翻译上次提取的文本。识别完成后可查看正式文本。"
                        } else if app.recognition_running {
                            "正在识别游戏。原文通过重复提取检查后会显示在这里。"
                        } else {
                            "尚未提取文本，请先进行识别与适配。"
                        }
                    } else {
                        "没有符合条件的文本。"
                    };
                    caption(ui, msg);
                    if !app.loading
                        && !app.busy
                        && !app.has_workbench_text()
                        && link_button(ui, "前往识别与适配", true, "")
                    {
                        app.invoke_action("tab", "0");
                    }
                    if !app.loading
                        && app.has_workbench_text()
                        && has_active_filters
                        && link_button(ui, "清除筛选", true, "")
                    {
                        clear_all_filters(app);
                    }
                });
            }

            // Paging footer
            if app.text_total > 0 {
                ui.separator();
                let multiple_pages = app.offset > 0 || app.shown < app.text_total;
                ui.row()
                    .w_fill()
                    .h(34)
                    .px(8)
                    .gap(6)
                    .items_center()
                    .bg_muted()
                    .children(|ui| {
                        if multiple_pages {
                            if selection.show(ui, app.offset > 0, |ui, enabled| {
                                icon_button(ui, "chevron-left", "上一页", enabled, false, false, false)
                            }) {
                                app.invoke_action("texts", page_arg::PREVIOUS);
                            }
                            if selection.show(ui, app.offset + app.shown < app.text_total, |ui, enabled| {
                                icon_button(ui, "chevron-right", "下一页", enabled, false, false, false)
                            }) {
                                app.invoke_action("texts", page_arg::NEXT);
                            }
                        }
                        let page_text = if multiple_pages {
                            format!(
                                "{}–{} / {}",
                                app.offset + 1,
                                app.offset + app.shown,
                                app.text_total
                            )
                        } else {
                            format!("共 {} 条", app.text_total)
                        };
                        caption(ui, &page_text);
                        ui.spacer();
                    });
            }
        });
}

fn render_editor_pane(
    ui: &mut Ui<'_>,
    app: &mut AppState,
    view: &mut ViewState,
    editor_ready: bool,
    has_active_filters: bool,
) {
    let t = ui.theme();
    ui.column()
        .w(340)
        .min_w(280)
        .max_w(390)
        .h_fill()
        .p(10)
        .gap(6)
        .bg_surface()
        .bordered()
        .rounded_md()
        .children(|ui| {
            // Header: 校对 + badges + prev/next
            ui.row().w_fill().gap(6).items_center().children(|ui| {
                ui.text("校对").text_size(16).font_semibold();
                let (orig_label, orig_tone) = if app.editor_text.is_empty() {
                    ("未翻译", 0)
                } else if app.editor_dirty || app.editor_origin == 2 {
                    ("人工", 2)
                } else if app.editor_origin == 1 {
                    ("自动", 1)
                } else {
                    ("来源未知", 0)
                };
                badge(ui, orig_label, orig_tone);
                if app.editor_invalid || !app.editor_text.is_empty() {
                    let (st_label, st_tone) = if app.editor_invalid {
                        ("格式问题", 5)
                    } else if app.editor_reviewed && !app.editor_dirty {
                        ("已校对", 3)
                    } else {
                        ("待校对", 4)
                    };
                    badge(ui, st_label, st_tone);
                }
                ui.spacer();
                if icon_button(
                    ui,
                    "arrow-up",
                    "上一条文本 (Alt+↑)",
                    editor_ready,
                    false,
                    false,
                    false,
                ) {
                    app.invoke_action("editor-step", "-1");
                }
                if icon_button(
                    ui,
                    "arrow-down",
                    "下一条文本 (Alt+↓)",
                    editor_ready,
                    false,
                    false,
                    false,
                ) {
                    app.invoke_action("editor-step", "1");
                }
            });

            // Source & details header
            ui.row().w_fill().gap(6).items_center().children(|ui| {
                ui.text("原文").font_semibold();
                let toggle_label = if view.editor_details_open {
                    "收起详情"
                } else if app.editor_has_issues || !app.candidate.is_empty() {
                    "查看问题与候选"
                } else {
                    "展开详情"
                };
                if link_button(ui, toggle_label, true, "") {
                    view.editor_details_open = !view.editor_details_open;
                }
                ui.spacer();
                if has_active_filters
                    && context_locate_button(
                        ui,
                        "清空搜索与筛选，跳到该条所在页查看相邻文本 (Alt+G)",
                        editor_ready,
                    )
                {
                    let id = app.editor_id.clone();
                    app.invoke_action("locate-context", id);
                }
                copy_button(
                    ui,
                    "editor-source-copy",
                    "复制原文",
                    if editor_ready { &app.editor_source } else { "" },
                );
            });

            // Scrollable source + expandable details
            let (_, src_scroll_resp) = ui
                .scroll()
                .w_fill()
                .h(Sizing::Grow(if view.editor_details_open {
                    2.0
                } else {
                    1.0
                }))
                .min_h(44)
                .children_with_response(|ui| {
                    ui.column().w_fill().gap(8).pr(4).children(|ui| {
                        report_text(ui, &app.editor_source);

                        if view.editor_details_open {
                            if !app.editor_validation.is_empty() {
                                report_text_colored(
                                    ui,
                                    &app.editor_validation,
                                    if app.editor_has_issues {
                                        t.danger
                                    } else {
                                        t.muted_foreground
                                    },
                                );
                            }
                            if app.editor_reviewed {
                                ui.row().w_fill().children(|ui| {
                                    if ActionBtn::new("标为待校对")
                                        .compact(true)
                                        .enabled(app.editor_editable)
                                        .show(ui)
                                    {
                                        app.invoke_action("unreview", "");
                                    }
                                    ui.spacer();
                                });
                            }
                            if !app.editor_location.is_empty() {
                                caption(ui, &app.editor_location);
                            }
                            if !app.editor_context.is_empty() {
                                ui.column().w_fill().gap(2).children(|ui| {
                                    caption(ui, "相邻文本与上下文");
                                    report_text_colored(
                                        ui,
                                        &app.editor_context,
                                        t.muted_foreground,
                                    );
                                });
                            }
                            if !app.editor_draft.is_empty() {
                                ui.column().w_fill().gap(2).children(|ui| {
                                    caption(ui, "模型初稿");
                                    report_text_colored(ui, &app.editor_draft, t.muted_foreground);
                                });
                            }
                            if !app.terms.is_empty() {
                                caption(ui, "相关术语 · 点击插入");
                                let mut insert_term: Option<String> = None;
                                ui.column().w_fill().gap(4).children(|ui| {
                                    for term in &app.terms {
                                        let label = format!("{} → {}", term.source, term.target);
                                        if ActionBtn::new(&label)
                                            .compact(true)
                                            .enabled(app.editor_editable)
                                            .show(ui)
                                        {
                                            insert_term = Some(term.target.clone());
                                        }
                                    }
                                });
                                if let Some(term) = insert_term {
                                    app.invoke_action("insert-term", term);
                                }
                            }
                            if !app.candidate.is_empty() {
                                ui.column().w_fill().gap(6).children(|ui| {
                                    ui.text("新候选").font_semibold();
                                    report_text(ui, &app.candidate);
                                    ui.row().w_fill().gap(6).children(|ui| {
                                        if ActionBtn::new("采用候选")
                                            .icon("check")
                                            .primary(true)
                                            .compact(true)
                                            .enabled(app.editor_editable)
                                            .show(ui)
                                        {
                                            app.invoke_action("accept-candidate", "");
                                        }
                                        if ActionBtn::new("放弃候选")
                                            .compact(true)
                                            .enabled(app.editor_editable)
                                            .show(ui)
                                        {
                                            app.invoke_action("discard-candidate", "");
                                        }
                                        ui.spacer();
                                    });
                                });
                            }
                            ui.row().w_fill().children(|ui| {
                                if ActionBtn::new("撤销已保存修改")
                                    .icon("rotate-ccw")
                                    .compact(true)
                                    .enabled(editor_ready && app.editor_editable)
                                    .show(ui)
                                {
                                    app.invoke_action("undo-edit", "");
                                }
                                ui.spacer();
                            });
                        }
                    });
                });
            if let Some(target) = app.pending_editor_scroll_y.take() {
                ui.set_scroll_offset(&src_scroll_resp, target);
            }
            app.editor_scroll_y = ui.scroll_offset(&src_scroll_resp);

            // Translation label + status + add term + copy
            ui.row().w_fill().gap(6).items_center().children(|ui| {
                ui.text("译文").font_semibold();
                if app.editor_dirty || !app.editor_status.is_empty() {
                    let st = if app.editor_dirty {
                        "未保存"
                    } else {
                        &app.editor_status
                    };
                    ui.text(st)
                        .text_sm()
                        .text_color(if app.editor_dirty {
                            t.warning
                        } else {
                            t.muted_foreground
                        })
                        .truncate()
                        .w_fill();
                } else {
                    ui.spacer();
                }
                if ActionBtn::new("添加术语")
                    .icon("plus")
                    .subtle(true)
                    .compact(true)
                    .tooltip("将人名或专有名词快速添加到术语表")
                    .enabled(editor_ready)
                    .show(ui)
                {
                    app.invoke_action("add-term-dialog", "");
                }
                copy_button(
                    ui,
                    "editor-text-copy",
                    "复制译文",
                    if editor_ready { &app.editor_text } else { "" },
                );
            });

            // Editable translation TextArea
            let mut area = ui
                .textarea(&mut app.editor_text)
                .aria_label("译文编辑")
                .w_fill()
                .h_fill()
                .disabled(!editor_ready);
            if !app.editor_editable {
                area = area.read_only();
            }
            let editor_resp = area.response();
            if editor_resp.changed() {
                app.editor_dirty = true;
                app.invoke_action("edit-changed", "");
            }
            if let Some(term) = app.pending_insert_term.take() {
                let range = ui
                    .text_selection(&editor_resp)
                    .map(|sel| sel.range())
                    .unwrap_or_else(|| app.editor_text.len()..app.editor_text.len());
                ui.replace_text(&editor_resp, range, &term);
                ui.focus(&editor_resp);
                app.editor_dirty = true;
                app.invoke_action("edit-changed", "");
            }

            // Bottom editor actions: save / 新候选 / 确认并下一条
            ui.row().w_fill().gap(6).items_center().children(|ui| {
                if icon_button(
                    ui,
                    "save",
                    "保存译文 (Ctrl+S)",
                    editor_ready && app.editor_editable,
                    false,
                    false,
                    false,
                ) {
                    app.invoke_action("save-edit", "");
                }
                if ActionBtn::new("新候选")
                    .icon("sparkles")
                    .compact(true)
                    .tooltip("调用模型为当前条重新生成候选译文")
                    .enabled(editor_ready && !app.busy)
                    .show(ui)
                {
                    app.invoke_action("candidate", "");
                }
                ui.spacer();
                if ActionBtn::new("确认并下一条")
                    .icon("check")
                    .primary(true)
                    .compact(true)
                    .tooltip("确认校对并切换到下一条 (Ctrl+Enter)")
                    .enabled(editor_ready && app.editor_editable)
                    .show(ui)
                {
                    app.invoke_action("review-next", "");
                }
            });
        });
}
