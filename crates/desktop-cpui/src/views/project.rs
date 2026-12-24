//! Project recognition, patch & verification, and bottom task feedback views
//! mirroring `crates/desktop/ui/project.slint`.

use cpui::{Color, CursorIcon, Key, Shortcut, Sizing, Ui};

use crate::{
    recognition_ui,
    state::{AppState, QuestionType, TokenDisplay},
    ui_contract::{modal, page},
    views::{
        ViewState,
        widgets::{
            ActionBtn, accent_tint, badge, caption, consume_shortcut_over_input, danger_tint,
            help_button, icon_button, icon_for, link_button, report_text, report_text_colored,
            running_progress_bar, section_heading, select_index_strings, status_dot, warning_tint,
        },
    },
};

#[allow(clippy::too_many_arguments)]
fn running_task(
    ui: &mut Ui<'_>,
    key: &str,
    project_name: &str,
    title: &str,
    rate: &str,
    message: &str,
    api: &str,
    provider_progress: &str,
    usage: &TokenDisplay,
    progress: f32,
    determinate: bool,
    stop_label: &str,
    stop_icon: &str,
) -> bool {
    let mut stopped = false;
    let expanded = ui.local(("running-task-exp", key), || false);
    let mut toggle = false;
    ui.column().w_fill().gap(4).children(|ui| {
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            if !project_name.is_empty() {
                ui.text(project_name).muted().truncate().w(Sizing::Fit);
            }
            ui.text(title).font_semibold().truncate().w_fill();
            if !rate.is_empty() {
                ui.text(rate).text_sm().muted().truncate();
            }
            if ActionBtn::new(stop_label)
                .icon(stop_icon)
                .danger(true)
                .compact(true)
                .show(ui)
            {
                stopped = true;
            }
            if icon_button(
                ui,
                if expanded {
                    "chevron-up"
                } else {
                    "chevron-down"
                },
                if expanded {
                    "收起任务详情"
                } else {
                    "展开任务详情"
                },
                true,
                false,
                false,
                false,
            ) {
                toggle = true;
            }
        });
        if determinate {
            ui.progress(Some(f64::from(progress.clamp(0.0, 1.0))));
        } else {
            running_progress_bar(ui, 0.0);
        }
        if expanded {
            ui.column().w_fill().gap(4).pt(2).children(|ui| {
                if !api.is_empty() && provider_progress.is_empty() {
                    caption(ui, &format!("API：{api}"));
                }
                if !usage.text.is_empty() {
                    crate::views::widgets::token_caption(ui, usage);
                }
                let max_h = if provider_progress.is_empty() {
                    64.0
                } else {
                    138.0
                };
                ui.scroll().w_fill().max_h(max_h).children(|ui| {
                    ui.column().w_fill().gap(4).children(|ui| {
                        if !provider_progress.is_empty() {
                            report_text(ui, provider_progress);
                        }
                        if !message.is_empty() {
                            report_text(ui, message);
                        }
                    });
                });
            });
        }
    });
    if toggle {
        ui.local_mut(("running-task-exp", key), || false, |v| *v = !*v);
    }
    stopped
}

pub fn render_task_feedback(ui: &mut Ui<'_>, app: &mut AppState, _view: &mut ViewState) {
    let show_task = app.busy && !app.project_id.is_empty();
    let show_preview_translation = app.preview_translation_running
        && app.task_operation != "translate"
        && !app.project_id.is_empty();
    let task_is_translation = matches!(
        app.task_operation.as_str(),
        "translate" | "retranslate" | "candidate"
    );
    let show_review = app.review_running && !app.project_id.is_empty();
    let show_terminology_running = app.terminology_extracting && !app.project_id.is_empty();
    let show_terminology_ready = !app.terminology_extracting
        && app.terminology_ready_count > 0
        && !app.project_id.is_empty();
    let show_terminology_notice = !app.terminology_extracting
        && app.terminology_ready_count == 0
        && !app.terminology_extract_message.is_empty()
        && !app.project_id.is_empty();
    let show_terminology_failure = show_terminology_notice && app.terminology_extract_failed;
    let show_terminology =
        show_terminology_running || show_terminology_ready || show_terminology_notice;
    let show_recognition_failure =
        !app.busy && app.error.is_empty() && !app.recognition_failure_message.is_empty();
    let has_error = !app.error.is_empty() || show_recognition_failure || show_terminology_failure;

    let t = ui.theme();
    let bg = if has_error {
        danger_tint(&t)
    } else {
        accent_tint(&t)
    };
    let border_color = if has_error {
        t.danger.alpha(0.28)
    } else {
        t.accent.alpha(0.22)
    };

    ui.column()
        .w_fill()
        .px(12)
        .py(9)
        .gap(6)
        .bg(bg)
        .border(1, border_color)
        .rounded_md()
        .children(|ui| {
            if show_task {
                let api = app.task_api().to_owned();
                let stop_label = if task_is_translation {
                    "暂停翻译"
                } else {
                    "停止任务"
                };
                let stop_icon = if task_is_translation { "pause" } else { "stop" };
                if running_task(
                    ui,
                    "main-task",
                    &app.project_name,
                    &app.status,
                    if task_is_translation {
                        &app.task_rate
                    } else {
                        ""
                    },
                    &app.task_message,
                    &api,
                    if task_is_translation {
                        &app.task_provider_progress
                    } else {
                        ""
                    },
                    &app.task_usage,
                    app.progress,
                    task_is_translation || app.progress > 0.0,
                    stop_label,
                    stop_icon,
                ) {
                    app.invoke_action("cancel", "");
                }
            }

            if show_preview_translation {
                let api = recognition_ui::task_api("translate", &app.task_api_summary).to_owned();
                if running_task(
                    ui,
                    "preview-task",
                    &app.project_name,
                    "正在翻译",
                    &app.preview_translation_rate,
                    &app.preview_translation_message,
                    &api,
                    &app.preview_provider_progress,
                    &app.preview_translation_usage,
                    app.preview_translation_progress,
                    true,
                    "暂停翻译",
                    "pause",
                ) {
                    app.invoke_action("cancel-preview-translation", "");
                }
            }

            if show_task && app.auto_install_after_adapt {
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text("已预约：适配成功后自动生成并安装补丁（安装前请关闭游戏）")
                        .text_sm()
                        .text_color(t.accent)
                        .w_fill();
                    if ActionBtn::new("取消自动安装")
                        .icon("close")
                        .subtle(true)
                        .compact(true)
                        .show(ui)
                    {
                        app.invoke_action("toggle-auto-install", "");
                    }
                });
            }

            if (show_task || show_preview_translation) && show_review {
                ui.separator();
            }

            if show_review {
                let api = recognition_ui::task_api("review", &app.task_api_summary).to_owned();
                if running_task(
                    ui,
                    "review-task",
                    &app.project_name,
                    "正在总结经验",
                    "",
                    &app.review_message,
                    &api,
                    "",
                    &app.review_usage,
                    0.0,
                    false,
                    "停止总结",
                    "stop",
                ) {
                    app.invoke_action("cancel-review", "");
                }
            }

            if (show_task || show_preview_translation || show_review) && show_terminology {
                ui.separator();
            }

            if show_terminology_running {
                let empty_usage = TokenDisplay::default();
                if running_task(
                    ui,
                    "terminology-task",
                    &app.project_name,
                    "正在提取术语",
                    "",
                    &app.terminology_extract_message,
                    &app.terminology_extract_api,
                    "",
                    &empty_usage,
                    0.0,
                    false,
                    "停止提取",
                    "stop",
                ) {
                    app.invoke_action("terminology-extract-cancel", "");
                }
            }

            if show_terminology_ready {
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text(&app.project_name).muted().truncate().w(Sizing::Fit);
                    ui.text(recognition_ui::concise_text(
                        &app.terminology_extract_summary,
                    ))
                    .font_semibold()
                    .truncate()
                    .w_fill();
                    if ActionBtn::new("查看候选术语")
                        .icon("sparkles")
                        .primary(true)
                        .compact(true)
                        .show(ui)
                    {
                        app.invoke_action("terminology-review", "");
                    }
                    if icon_button(ui, "close", "放弃本次候选术语", true, false, false, false)
                    {
                        app.invoke_action("terminology-dismiss", "");
                    }
                });
            }

            if show_terminology_notice {
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text(&app.project_name).muted().truncate().w(Sizing::Fit);
                    let msg = recognition_ui::concise_text(&app.terminology_extract_message);
                    let mut txt = ui.text(msg).truncate().w_fill();
                    if show_terminology_failure {
                        txt = txt.text_color(t.danger);
                    }
                    drop(txt);
                    if show_terminology_failure && ActionBtn::new("查看原因").compact(true).show(ui)
                    {
                        app.invoke_action("terminology-review", "");
                    }
                    if show_terminology_failure
                        && ActionBtn::new("重试")
                            .icon("refresh")
                            .compact(true)
                            .enabled(app.can_extract_terminology())
                            .show(ui)
                    {
                        app.invoke_action("terminology-extract", "");
                    }
                    if icon_button(ui, "close", "关闭提示", true, false, false, false) {
                        app.invoke_action("terminology-dismiss", "");
                    }
                });
            }

            if !app.error.is_empty() || show_recognition_failure || !app.activity.is_empty() {
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    let source_label = if app.page == page::PROJECT && !app.project_name.is_empty()
                    {
                        app.project_name.as_str()
                    } else {
                        "操作提示"
                    };
                    ui.text(source_label).muted().truncate().w(Sizing::Fit);
                    let raw = if !app.error.is_empty() {
                        app.error.as_str()
                    } else if show_recognition_failure {
                        app.recognition_failure_message.as_str()
                    } else {
                        app.activity.as_str()
                    };
                    let msg = recognition_ui::concise_text(raw);
                    let is_err = !app.error.is_empty() || show_recognition_failure;
                    let mut txt = ui.text(msg).truncate().w_fill();
                    if is_err {
                        txt = txt.text_color(t.danger);
                    }
                    drop(txt);
                    if app.can_locate_patch_failure()
                        && ActionBtn::new("定位译文").compact(true).show(ui)
                    {
                        app.locate_patch_failure();
                    }
                    if !app.error.is_empty() && ActionBtn::new("查看原因").compact(true).show(ui)
                    {
                        app.modal = modal::FEEDBACK.into();
                    }
                    if show_recognition_failure && ActionBtn::new("查看原因").compact(true).show(ui)
                    {
                        app.invoke_action("tab", "0");
                    }
                    if !app.error.is_empty()
                        && icon_button(ui, "close", "关闭错误提示", true, false, false, false)
                    {
                        app.error.clear();
                    }
                });
            }
        });
}

fn adaptation_option_row(
    ui: &mut Ui<'_>,
    label: &str,
    selected: bool,
    single: bool,
    enabled: bool,
) -> bool {
    let t = ui.theme();
    let bg = if !enabled {
        t.muted
    } else if selected {
        accent_tint(&t)
    } else {
        t.surface
    };
    let border = if selected { t.accent } else { t.border };
    let hover_bg = if !enabled {
        t.muted
    } else if selected {
        accent_tint(&t)
    } else {
        t.muted
    };
    let (_, resp) = ui
        .row()
        .w_fill()
        .min_h(32)
        .px(10)
        .py(5)
        .gap(9)
        .items_center()
        .bg(bg)
        .border(1, border)
        .rounded_md()
        .hover(|s| s.bg(hover_bg))
        .disabled(!enabled)
        .children_with_response(|ui| {
            if single {
                ui.row()
                    .size(15, 15)
                    .center()
                    .rounded_full()
                    .bg_surface()
                    .border(
                        1.5,
                        if selected {
                            t.accent
                        } else {
                            t.muted_foreground
                        },
                    )
                    .children(|ui| {
                        if selected {
                            ui.row()
                                .size(7, 7)
                                .rounded_full()
                                .bg(t.accent)
                                .children(|_| {});
                        }
                    });
            } else {
                ui.row()
                    .size(15, 15)
                    .center()
                    .rounded_sm()
                    .bg(if selected { t.accent } else { t.surface })
                    .when(!selected, |c| c.border(1.5, t.muted_foreground))
                    .children(|ui| {
                        if selected {
                            ui.icon(icon_for("check"))
                                .size(11)
                                .text_color(t.accent_foreground);
                        }
                    });
            }
            let txt = ui.text(label).w_fill();
            if selected {
                txt.font_semibold();
            }
        });
    if resp.hovered() && enabled {
        ui.set_cursor(CursorIcon::Pointer);
    }
    enabled && resp.clicked()
}

fn render_adaptation_resume_bar(ui: &mut Ui<'_>, app: &mut AppState) {
    let enabled = app.resume_adaptation_enabled();
    ui.row()
        .w_fill()
        .px(12)
        .py(8)
        .gap(8)
        .items_center()
        .bg_muted()
        .children(|ui| {
            if ActionBtn::new("继续智能识别")
                .icon("play")
                .primary(true)
                .compact(true)
                .enabled(enabled)
                .show(ui)
            {
                app.invoke_action("resume-adaptation", "");
            }
            if ActionBtn::new("停止适配")
                .icon("stop")
                .danger(true)
                .compact(true)
                .enabled(enabled)
                .tooltip("停止本次智能适配并结束可续接状态，已保存的工作文件和已有提取结果不会删除")
                .show(ui)
            {
                app.invoke_action("stop-adaptation", "");
            }
            ui.text("已保存上次智能适配会话，可继续分析或停止本次适配。")
                .text_sm()
                .muted()
                .w_fill();
        });
}

fn render_adaptation_question(ui: &mut Ui<'_>, app: &mut AppState) {
    let t = ui.theme();
    let enabled = app.resume_adaptation_enabled();
    let has_guidance = !app.adaptation_next_action.is_empty()
        && app.adaptation_next_action != app.adaptation_question;

    // Intercept Ctrl+Enter before TextArea can consume Key::Enter.
    if app.modal.is_empty()
        && enabled
        && consume_shortcut_over_input(ui, Shortcut::new(Key::Enter).ctrl(), Key::Enter)
    {
        app.invoke_action("adaptation-answer", "");
    }

    ui.row()
        .w_fill()
        .bg_surface()
        .border(1, t.warning.alpha(0.42))
        .rounded_md()
        .overflow_hidden()
        .children(|ui| {
            // Left 3px warning indicator bar
            ui.row().w(3).h_fill().bg(t.warning).children(|_| {});
            ui.column()
                .w_fill()
                .pl(12)
                .pr(14)
                .py(10)
                .gap(8)
                .children(|ui| {
                    if !app.adaptation_blocker.is_empty() {
                        ui.row()
                            .w_fill()
                            .px(10)
                            .py(6)
                            .gap(10)
                            .bg_muted()
                            .bordered()
                            .rounded_sm()
                            .children(|ui| {
                                ui.text("暂停原因")
                                    .text_sm()
                                    .font_semibold()
                                    .text_color(t.warning)
                                    .w(56);
                                report_text(ui, &app.adaptation_blocker);
                            });
                    }

                    ui.column().w_fill().gap(3).children(|ui| {
                        ui.text(&app.adaptation_question)
                            .text_size(15)
                            .font_semibold();
                        if has_guidance {
                            report_text_colored(ui, &app.adaptation_next_action, t.muted_foreground);
                        }
                    });

                    if app.adaptation_question_type != QuestionType::Text {
                        let single = app.adaptation_question_type == QuestionType::Single;
                        let mut toggled_idx: Option<usize> = None;
                        ui.column().w_fill().gap(4).children(|ui| {
                            for (idx, option) in app.adaptation_question_options.iter().enumerate() {
                                if adaptation_option_row(
                                    ui,
                                    &option.label,
                                    option.selected,
                                    single,
                                    enabled,
                                ) {
                                    toggled_idx = Some(idx);
                                }
                            }
                        });
                        if let Some(idx) = toggled_idx {
                            if single {
                                crate::adaptation_question::select_option(app, idx);
                            } else if let Some(opt) = app.adaptation_question_options.get_mut(idx) {
                                opt.selected = !opt.selected;
                            }
                        }
                    }

                    let placeholder = if app.adaptation_question_type == QuestionType::Text {
                        if app.adaptation_question_required {
                            "填写模型需要的事实、现象、文件路径或测试结果…"
                        } else {
                            "填写补充信息（可留空直接提交）…"
                        }
                    } else {
                        "补充说明（可选）"
                    };
                    let height = if app.adaptation_question_type == QuestionType::Text {
                        76.0
                    } else {
                        48.0
                    };
                    ui.textarea(&mut app.adaptation_answer)
                        .placeholder(placeholder)
                        .w_fill()
                        .h(height);

                    ui.row().w_fill().pt(2).gap(8).items_center().children(|ui| {
                        if ActionBtn::new("提交并继续")
                            .icon("send")
                            .primary(true)
                            .enabled(enabled)
                            .tooltip("提交回复并从已保存会话继续分析 (Ctrl+Enter)")
                            .show(ui)
                        {
                            app.invoke_action("adaptation-answer", "");
                        }
                        if ActionBtn::new("停止适配")
                            .icon("stop")
                            .danger(true)
                            .enabled(enabled)
                            .tooltip("停止本次智能适配并结束当前等待，已保存的工作文件和已有提取结果不会删除")
                            .show(ui)
                        {
                            app.invoke_action("stop-adaptation", "");
                        }
                        ui.text("继续当前会话 · Ctrl+Enter 提交")
                            .text_sm()
                            .muted()
                            .truncate()
                            .w_fill();
                    });
                });
        });
}

fn render_adaptation_report(ui: &mut Ui<'_>, app: &AppState) {
    let t = ui.theme();
    let awaiting = app.adaptation_awaiting_input();
    ui.column().w_fill().gap(14).children(|ui| {
        if !awaiting && !app.adaptation_blocker.is_empty() {
            ui.column().w_fill().gap(6).children(|ui| {
                ui.text("当前阻碍")
                    .text_size(16)
                    .font_semibold()
                    .text_color(if app.adaptation_stopped {
                        t.muted_foreground
                    } else {
                        t.warning
                    });
                report_text(ui, &app.adaptation_blocker);
            });
        }
        if !app.adaptation_summary.is_empty() {
            ui.column().w_fill().gap(6).children(|ui| {
                if awaiting {
                    ui.text("当前状态").text_size(16).font_semibold().muted();
                }
                if awaiting {
                    report_text_colored(ui, &app.adaptation_summary, t.muted_foreground);
                } else {
                    report_text(ui, &app.adaptation_summary);
                }
            });
        }
        if !awaiting && !app.adaptation_next_action.is_empty() {
            ui.column().w_fill().gap(6).children(|ui| {
                ui.text("下一步")
                    .text_size(16)
                    .font_semibold()
                    .text_color(t.accent);
                report_text(ui, &app.adaptation_next_action);
            });
        }
        if !app.adaptation_pending_coverage.is_empty() {
            ui.column().w_fill().gap(8).children(|ui| {
                ui.text("尚未覆盖的文字")
                    .text_size(16)
                    .font_semibold()
                    .text_color(t.warning);
                report_text(ui, &app.adaptation_pending_coverage);
            });
        }
        if !app.adaptation_runtime_checks.is_empty() {
            ui.column().w_fill().gap(8).children(|ui| {
                ui.text("游戏运行验证")
                    .text_size(16)
                    .font_semibold()
                    .text_color(t.warning);
                report_text(ui, &app.adaptation_runtime_checks);
            });
        }
        if !app.adaptation_validation.is_empty() {
            ui.column().w_fill().gap(8).children(|ui| {
                section_heading(ui, "资源验收");
                report_text(ui, &app.adaptation_validation);
            });
        }
        if !app.recognition_warnings.is_empty() {
            ui.column().w_fill().gap(8).children(|ui| {
                ui.text("支持范围与注意事项")
                    .text_size(16)
                    .font_semibold()
                    .text_color(t.warning);
                report_text(ui, &app.recognition_warnings);
            });
        }
        if !app.recognition_diagnostics.is_empty() {
            ui.column().w_fill().gap(8).children(|ui| {
                section_heading(ui, "识别诊断");
                report_text(ui, &app.recognition_diagnostics);
            });
        }
    });
}

fn render_recognition_failure(ui: &mut Ui<'_>, app: &AppState) {
    let t = ui.theme();
    ui.column().w_fill().gap(8).children(|ui| {
        ui.text(&app.recognition_failure_title)
            .text_size(16)
            .font_semibold()
            .text_color(t.danger);
        report_text(ui, &app.recognition_failure_message);
        if !app.recognition_failure_next_action.is_empty() {
            report_text_colored(
                ui,
                &format!("处理方式：{}", app.recognition_failure_next_action),
                t.muted_foreground,
            );
        }
    });
}

fn result_line(ui: &mut Ui<'_>, title: &str, value: &str, title_color: Option<Color>) {
    let t = ui.theme();
    ui.row().w_fill().gap(12).items_start().children(|ui| {
        ui.text(title)
            .text_sm()
            .text_color(title_color.unwrap_or(t.muted_foreground))
            .w(76);
        ui.column().w_fill().children(|ui| {
            report_text(ui, value);
        });
    });
}

fn render_recognition_summary(ui: &mut Ui<'_>, app: &mut AppState) {
    ui.column().w_fill().gap(6).children(|ui| {
        if !app.recognition_engine.is_empty() {
            let engine = app.recognition_engine.clone();
            ui.row().w_fill().gap(12).items_center().children(|ui| {
                ui.text("引擎").text_sm().muted().w(76);
                if link_button(ui, &engine, true, "") {
                    app.invoke_action("open", "adapter");
                }
            });
        }
        if !app.recognition_adapter.is_empty() {
            let adapter = app.recognition_adapter.clone();
            ui.row().w_fill().gap(12).items_center().children(|ui| {
                ui.text("适配器版本").text_sm().muted().w(76);
                if link_button(ui, &adapter, true, "") {
                    app.invoke_action("open", "adapter");
                }
            });
        }
        if !app.recognition.is_empty() {
            caption(ui, &app.recognition);
        }
    });
}

pub fn render_recognition(ui: &mut Ui<'_>, app: &mut AppState) {
    let t = ui.theme();
    let awaiting = app.adaptation_awaiting_input();
    let show_resume_bar = !app.recognition_running && app.can_resume_adaptation && !awaiting;

    ui.column().w_fill().gap(12).children(|ui| {
        // Action toolbar
        ui.row().w_fill().gap(12).items_center().children(|ui| {
            ui.row().gap(8).items_center().children(|ui| {
                let rec_label = if app.recognition_ready || app.can_resume_adaptation {
                    "重新识别…"
                } else {
                    "识别与适配"
                };
                let rec_icon = if app.recognition_ready || app.can_resume_adaptation {
                    "refresh"
                } else {
                    "search"
                };
                if ActionBtn::new(rec_label)
                    .icon(rec_icon)
                    .primary(!app.recognition_ready && !app.can_resume_adaptation)
                    .enabled(!app.busy)
                    .show(ui)
                {
                    app.invoke_action("adapt-dialog", "");
                }

                let text_label = if app.translation_preview {
                    "查看已提取文本"
                } else if app.recognition_ready {
                    "查看文本并试译"
                } else {
                    "查看保留文本"
                };
                if ActionBtn::new(text_label)
                    .icon("languages")
                    .primary(
                        app.translation_preview
                            || (app.recognition_ready && !app.can_resume_adaptation),
                    )
                    .enabled(app.has_workbench_text())
                    .show(ui)
                {
                    app.invoke_action("tab", "1");
                }
            });

            ui.vertical_separator();

            ui.row().gap(8).items_center().children(|ui| {
                if ActionBtn::new("手动执行适配器…")
                    .icon("wrench")
                    .enabled(!app.busy && !app.review_running)
                    .show(ui)
                {
                    app.invoke_action("project-adapter-dialog", "");
                }

                let review_tip = if app.review_running {
                    "正在总结经验"
                } else if app.recognition_running {
                    "请等待当前适配完成后总结经验"
                } else if !app.recognition_ready || app.can_resume_adaptation {
                    "适配完成后可总结同类引擎经验"
                } else if !app.has_review_evidence {
                    "此项目没有可用于总结的智能适配记录，或相关工作文件已清理"
                } else {
                    "从本次智能适配记录中总结可供同类引擎复用的经验"
                };
                if ActionBtn::new("总结经验")
                    .icon("book")
                    .enabled(app.can_review_engine())
                    .tooltip(review_tip)
                    .show(ui)
                {
                    app.invoke_action("review", "");
                }

                if !app.recognition_engine.is_empty() || !app.review_summary.is_empty() {
                    ui.row().gap(12).items_center().children(|ui| {
                        if link_button(ui, "同类引擎经验", true, "") {
                            app.invoke_action("open", "knowledge");
                        }
                        if !app.review_summary.is_empty()
                            && link_button(ui, "查看总结", true, "")
                        {
                            app.modal = modal::ENGINE_REVIEW.into();
                        }
                    });
                }
            });

            ui.spacer();
        });

        if !app.review_running && !app.review_message.is_empty() {
            caption(ui, &app.review_message);
        }

        // Status Card + pinned AdaptationResumeBar
        ui.column()
            .w_fill()
            .bg_surface()
            .bordered()
            .rounded_md()
            .overflow_hidden()
            .children(|ui| {
                ui.row()
                    .w_fill()
                    .px(12)
                    .py(8)
                    .gap(10)
                    .items_center()
                    .children(|ui| {
                        let dot_color = if app.recognition_running {
                            t.accent
                        } else if awaiting {
                            t.warning
                        } else if !app.recognition_failure_message.is_empty() {
                            t.danger
                        } else if app.recognition_ready {
                            if !app.adaptation_pending_coverage.is_empty() {
                                t.warning
                            } else {
                                t.success
                            }
                        } else if !app.recognition.is_empty() || app.can_resume_adaptation {
                            t.warning
                        } else if app.adaptation_stopped {
                            t.muted_foreground
                        } else if !app.adaptation_blocker.is_empty() {
                            t.danger
                        } else {
                            t.muted_foreground
                        };
                        status_dot(ui, 9.0, dot_color);

                        let heading = if app.recognition_running {
                            app.status.as_str()
                        } else if awaiting {
                            "等待补充信息"
                        } else if !app.recognition_failure_message.is_empty() {
                            "识别未完成"
                        } else if app.recognition_ready {
                            if !app.adaptation_pending_coverage.is_empty() {
                                "部分文字可试译"
                            } else {
                                "文本可试译"
                            }
                        } else if !app.recognition.is_empty() {
                            "覆盖待确认"
                        } else if app.can_resume_adaptation {
                            "适配已暂停，可继续"
                        } else if app.adaptation_stopped {
                            "适配已停止"
                        } else if !app.adaptation_blocker.is_empty() {
                            "当前方案无法适配"
                        } else {
                            "等待识别"
                        };
                        ui.text(heading).text_size(16).font_semibold();

                        if awaiting {
                            let badge_text = match app.adaptation_question_type {
                                QuestionType::Single => {
                                    if app.adaptation_question_required {
                                        "单选 · 必选"
                                    } else {
                                        "单选 · 可选"
                                    }
                                }
                                QuestionType::Multiple => {
                                    if app.adaptation_question_required {
                                        "多选 · 至少选一项"
                                    } else {
                                        "多选 · 可选"
                                    }
                                }
                                QuestionType::Text => {
                                    if app.adaptation_question_required {
                                        "需回复"
                                    } else {
                                        "可留空"
                                    }
                                }
                            };
                            badge(
                                ui,
                                badge_text,
                                if app.adaptation_question_required {
                                    4
                                } else {
                                    0
                                },
                            );
                        }

                        ui.spacer();

                        let usage = if app.recognition_running {
                            &app.task_usage
                        } else {
                            &app.adaptation_usage
                        };
                        if !usage.text.is_empty() {
                            crate::views::widgets::token_caption(ui, usage);
                        }
                    });

                if show_resume_bar {
                    ui.separator();
                    render_adaptation_resume_bar(ui, app);
                }
            });

        // Body: Completed / Running / Unready report
        if app.recognition_ready && !app.recognition_running {
            ui.column().w_fill().py(2).gap(10).children(|ui| {
                if awaiting {
                    render_adaptation_question(ui, app);
                }
                if !app.recognition_failure_message.is_empty() {
                    render_recognition_failure(ui, app);
                }
                if app.source_materials_cleared
                    || !app.recognition_failure_message.is_empty()
                    || app.adaptation_result_title
                        == recognition_ui::PREVIOUS_ADAPTATION_RESULT_TITLE
                {
                    caption(
                        ui,
                        if app.source_materials_cleared {
                            "工作文件已清理，成果已保留"
                        } else {
                            "已有提取结果仍可用"
                        },
                    );
                }
                render_recognition_summary(ui, app);
                ui.separator();
                if !awaiting && !app.adaptation_blocker.is_empty() {
                    result_line(
                        ui,
                        "当前阻碍",
                        &app.adaptation_blocker,
                        Some(if app.adaptation_stopped {
                            t.muted_foreground
                        } else {
                            t.warning
                        }),
                    );
                }
                if !app.adaptation_pending_coverage.is_empty() {
                    result_line(
                        ui,
                        "尚未覆盖",
                        &app.adaptation_pending_coverage,
                        Some(t.warning),
                    );
                }
                if !app.recognition_warnings.is_empty() {
                    result_line(ui, "注意事项", &app.recognition_warnings, Some(t.warning));
                }
                if !app.recognition_diagnostics.is_empty() {
                    result_line(ui, "识别诊断", &app.recognition_diagnostics, None);
                }
                if !app.adaptation_summary.is_empty()
                    && app.adaptation_pending_coverage.is_empty()
                    && app.adaptation_runtime_checks.is_empty()
                    && app.recognition_warnings.is_empty()
                {
                    result_line(ui, "适配结论", &app.adaptation_summary, None);
                }
                if !app.adaptation_validation.is_empty() {
                    result_line(ui, "资源验收", &app.adaptation_validation, None);
                }
                if app.patch_adapter_rebuild_needed || app.patch_installed_adapter_outdated {
                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                        let note = if app.patch_adapter_rebuild_needed {
                            if app.source_materials_cleared {
                                "适配器已更新，请先重新识别以准备原文资源，再生成补丁。"
                            } else {
                                "适配器已更新，请用现有译文重新生成补丁后试用。"
                            }
                        } else {
                            "当前装的是旧补丁，请安装已生成的新补丁后试用。"
                        };
                        ui.text(note).text_sm().text_color(t.warning).w_fill();
                        if link_button(ui, "查看补丁", true, "") {
                            app.invoke_action("tab", "2");
                        }
                    });
                }
                let runtime_msg = if !app.adaptation_runtime_checks.is_empty() {
                    app.adaptation_runtime_checks.as_str()
                } else {
                    "译文显示、字体、换行和存档效果仍需进入游戏确认。"
                };
                result_line(ui, "待验证项", runtime_msg, Some(t.warning));
                if !awaiting
                    && app.recognition_failure_message.is_empty()
                    && !app.patch_adapter_rebuild_needed
                    && !app.patch_installed_adapter_outdated
                {
                    let next = if app.source_materials_cleared {
                        "可以查看文本、译文或安装已有补丁。重新生成补丁需要重新识别。"
                    } else if !app.adaptation_next_action.is_empty() {
                        app.adaptation_next_action.as_str()
                    } else {
                        "选择少量文本试译，生成并安装补丁后确认效果。"
                    };
                    result_line(ui, "下一步", next, None);
                }
            });
        } else if app.recognition_running {
            ui.column().w_fill().p(10).gap(8).children(|ui| {
                let api = app.task_api().to_owned();
                if !api.is_empty() {
                    result_line(ui, "使用 API", &api, None);
                }
                running_progress_bar(ui, 0.0);
                let step = if !app.adaptation_progress.is_empty() {
                    app.adaptation_progress.as_str()
                } else {
                    app.task_message.as_str()
                };
                result_line(ui, "当前步骤", step, None);
                if !app.adaptation_notes.is_empty() {
                    result_line(ui, "适配进展", &app.adaptation_notes, None);
                }
                if !app.recognition.is_empty() {
                    ui.separator();
                    ui.row().w_fill().gap(12).items_start().children(|ui| {
                        ui.text(if app.recognition_ready {
                            "已有结果"
                        } else {
                            "保留文本"
                        })
                        .text_sm()
                        .muted()
                        .w(76);
                        render_recognition_summary(ui, app);
                    });
                }
            });
        } else {
            ui.column().w_fill().py(2).gap(14).children(|ui| {
                if awaiting {
                    render_adaptation_question(ui, app);
                }
                if !app.recognition_failure_message.is_empty() {
                    render_recognition_failure(ui, app);
                }
                let is_empty_initial = app.recognition.is_empty()
                    && app.adaptation_summary.is_empty()
                    && !app.adaptation_running
                    && !awaiting
                    && !app.adaptation_stopped
                    && app.adaptation_blocker.is_empty()
                    && !app.can_resume_adaptation;
                let has_prev_title = app.adaptation_result_title
                    == recognition_ui::PREVIOUS_ADAPTATION_RESULT_TITLE;
                if has_prev_title || !app.recognition.is_empty() || is_empty_initial {
                    ui.column().w_fill().gap(8).children(|ui| {
                        if has_prev_title {
                            caption(ui, &app.adaptation_result_title);
                        }
                        if !app.recognition.is_empty() {
                            render_recognition_summary(ui, app);
                        }
                        if is_empty_initial {
                            ui.row().gap(6).items_center().children(|ui| {
                                caption(ui, "尚未识别游戏，点击上方“识别与适配”开始。");
                                help_button(
                                    ui,
                                    "recognition-empty-help",
                                    "识别与适配",
                                    "识别时先尝试已有适配器，未匹配时自动进入智能适配。智能适配使用项目或全局设置中的分析 API。",
                                );
                            });
                        }
                    });
                }
                render_adaptation_report(ui, app);
                if !app.adaptation_running && !app.adaptation_notes.is_empty() {
                    ui.column().w_fill().gap(8).children(|ui| {
                        section_heading(ui, "最近关键进展");
                        report_text(ui, &app.adaptation_notes);
                    });
                }
            });
        }
    });
}

fn patch_step_header(ui: &mut Ui<'_>, step: &str, title: &str, help_id: &str, help: &str) {
    let t = ui.theme();
    ui.row().gap(8).items_center().children(|ui| {
        ui.row()
            .size(22, 22)
            .center()
            .rounded_full()
            .bg(accent_tint(&t))
            .children(|ui| {
                ui.text(step).text_sm().font_bold().text_color(t.accent);
            });
        ui.text(title).text_size(17).font_semibold();
        if !help.is_empty() {
            help_button(ui, help_id, title, help);
        }
    });
}

pub fn render_patch(ui: &mut Ui<'_>, app: &mut AppState) {
    let t = ui.theme();
    ui.column().w_fill().max_w(920).p(4).gap(14).children(|ui| {
        // Step 1: 生成补丁
        ui.card().w_fill().p(16).children(|ui| {
            ui.column().w_fill().gap(10).children(|ui| {
                patch_step_header(
                    ui,
                    "1",
                    "生成补丁",
                    "patch-step-1",
                    "使用已保存的有效译文生成补丁，未包含的文本保留原文，不会调用翻译 API。",
                );
                ui.text(if app.patch_summary.is_empty() {
                    "尚未生成补丁"
                } else {
                    &app.patch_summary
                });
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    if ActionBtn::new("生成补丁…")
                        .icon("package")
                        .primary(app.patch_path.is_empty())
                        .enabled(
                            !app.busy && !app.recognition.is_empty() && !app.source_materials_cleared,
                        )
                        .show(ui)
                    {
                        app.invoke_action("patch-dialog", "");
                    }
                    if ActionBtn::new("查看本次文本")
                        .icon("list")
                        .enabled(!app.patch_path.is_empty())
                        .show(ui)
                    {
                        app.invoke_action("patch-texts", "");
                    }
                    if ActionBtn::new("打开补丁文件")
                        .icon("folder-open")
                        .enabled(!app.patch_path.is_empty())
                        .show(ui)
                    {
                        app.invoke_action("open", "patch");
                    }
                    ui.spacer();
                });
                if !app.patch_path.is_empty() {
                    ui.text_input(&mut app.patch_path).read_only().w_fill();
                }
                if app.recognition.is_empty() || app.source_materials_cleared {
                    ui.row().w_fill().gap(12).items_center().children(|ui| {
                        caption(ui, "生成补丁需要先识别游戏并准备原文资源。");
                        if link_button(ui, "前往识别", true, "") {
                            app.invoke_action("tab", "0");
                        }
                        ui.spacer();
                    });
                }
                if !app.warnings.is_empty() {
                    ui.column().w_fill().gap(6).children(|ui| {
                        ui.text("补丁注意事项")
                            .text_size(16)
                            .font_semibold()
                            .text_color(t.warning);
                        report_text(ui, &app.warnings);
                    });
                }
            });
        });

        // Step 2: 安装到游戏
        ui.card().w_fill().p(16).children(|ui| {
            ui.column().w_fill().gap(10).children(|ui| {
                patch_step_header(
                    ui,
                    "2",
                    "安装到游戏",
                    "patch-step-2",
                    "安装或恢复前请先关闭游戏，原文件会按需备份为 .bak。如需手动安装，可将补丁 files 文件夹中的全部内容复制到游戏目录并覆盖。",
                );
                if !app.patch_install_summary.is_empty() {
                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                        let dot_color = if app.patch_install_state == 3
                            || app.patch_install_state == 4
                        {
                            t.danger
                        } else if app.patch_pending_changes > 0
                            || app.patch_latest_not_installed
                            || app.patch_installed_adapter_outdated
                        {
                            t.warning
                        } else if app.patch_install_state == 1 || app.patch_install_state == 2 {
                            t.success
                        } else {
                            t.muted_foreground
                        };
                        status_dot(ui, 8.0, dot_color);
                        let lbl = ui
                            .text(&app.patch_install_summary)
                            .font_semibold()
                            .w_fill();
                        if app.patch_install_state == 3 || app.patch_install_state == 4 {
                            lbl.text_color(t.danger);
                        }
                    });
                }
                if app.patch_pending_changes > 0 || app.patch_adapter_rebuild_needed {
                    let has_invalid = app.patch_diff_invalid > 0;
                    ui.row()
                        .w_fill()
                        .px(10)
                        .py(7)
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
                            ui.column().w_fill().gap(2).children(|ui| {
                                if app.patch_adapter_rebuild_needed {
                                    ui.text("适配器已更新，请重新生成补丁。")
                                        .text_sm()
                                        .font_semibold();
                                }
                                if app.patch_pending_changes > 0 {
                                    ui.text(&app.patch_diff_summary).text_sm().font_semibold();
                                }
                                if has_invalid {
                                    ui.text(format!(
                                        "当前有 {} 条译文存在格式问题，请先在工作台修正后再更新补丁。",
                                        app.patch_diff_invalid
                                    ))
                                    .text_sm()
                                    .text_color(t.warning);
                                }
                            });
                            if has_invalid {
                                if ActionBtn::new("去工作台修正")
                                    .icon("languages")
                                    .compact(true)
                                    .show(ui)
                                {
                                    app.invoke_action("tab", "1");
                                }
                            } else if ActionBtn::new("重新生成并安装")
                                .icon("refresh")
                                .primary(true)
                                .compact(true)
                                .enabled(app.can_rebuild_install_patch())
                                .tooltip(if app.source_materials_cleared {
                                    "原文工作资源已清理，重新生成补丁需要先重新识别"
                                } else {
                                    "使用全部最新有效译文重新生成补丁并直接安装到游戏目录（安装前请关闭游戏）"
                                })
                                .show(ui)
                            {
                                app.invoke_action("rebuild-install-patch", "");
                            }
                        });
                }
                if app.patch_pending_changes == 0
                    && !app.patch_adapter_rebuild_needed
                    && (app.patch_latest_not_installed || app.patch_installed_adapter_outdated)
                {
                    ui.row()
                        .w_fill()
                        .px(10)
                        .py(7)
                        .gap(8)
                        .items_center()
                        .bg(warning_tint(&t))
                        .border(1, t.warning.alpha(0.38))
                        .rounded_md()
                        .children(|ui| {
                            ui.text("已生成新版补丁，尚未安装到游戏目录。")
                                .text_sm()
                                .w_fill();
                            if ActionBtn::new("安装最新补丁…")
                                .icon("download")
                                .primary(true)
                                .compact(true)
                                .enabled(app.can_install_patch())
                                .show(ui)
                            {
                                app.modal = modal::INSTALL.into();
                            }
                        });
                }
                caption(
                    ui,
                    &format!("安装或恢复前请关闭游戏。安装位置：{}", app.project_path),
                );
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    if ActionBtn::new("安装翻译补丁…")
                        .icon("download")
                        .primary(
                            !app.patch_path.is_empty()
                                && app.patch_pending_changes == 0
                                && !app.patch_latest_not_installed
                                && !app.patch_adapter_rebuild_needed,
                        )
                        .enabled(app.can_install_patch())
                        .show(ui)
                    {
                        app.modal = modal::INSTALL.into();
                    }
                    if ActionBtn::new("恢复原版…")
                        .icon("rotate-ccw")
                        .danger(true)
                        .enabled(!app.busy && app.patch_install_state != 0)
                        .show(ui)
                    {
                        app.invoke_action("restore-dialog", "");
                    }
                    ui.spacer();
                });
            });
        });

        // Step 3: 启动与验证
        ui.card().w_fill().p(16).children(|ui| {
            ui.column().w_fill().gap(10).children(|ui| {
                patch_step_header(
                    ui,
                    "3",
                    "启动与验证",
                    "patch-step-3",
                    "结构校验不代表游戏内译文显示已经验证。试用补丁后可填写运行备注，并点击“效果正常”或“有问题，继续修复”记录效果。",
                );
                if !app.patch_launch.is_empty() {
                    ui.text(&app.patch_launch);
                }
                if !app.launch_summary.is_empty() {
                    caption(ui, &app.launch_summary);
                }
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    if ActionBtn::new("启动游戏")
                        .icon("play")
                        .enabled(app.launch_can_run)
                        .show(ui)
                    {
                        app.invoke_action("launch-game", "");
                    }
                    if ActionBtn::new("配置启动入口…").icon("settings").show(ui) {
                        app.invoke_action("launch-settings", "");
                    }
                    ui.vertical_separator();
                    caption(ui, "启动方式");
                    let mut method = app.project_launch_method;
                    if select_index_strings(
                        ui,
                        &mut method,
                        &app.project_launch_methods,
                        Some(Sizing::Fixed(176.0)),
                        false,
                    ) {
                        app.project_launch_method = method;
                        app.invoke_action("project-launch-method", method.to_string());
                    }
                });
                if !app.launch_can_run && !app.launch_reason.is_empty() {
                    caption(ui, &app.launch_reason);
                }
                ui.separator();
                ui.text(if app.runtime_check.is_empty() {
                    "尚未记录游戏内显示结果"
                } else {
                    &app.runtime_check
                });
                caption(ui, "运行备注");
                ui.textarea(&mut app.runtime_note).w_fill().h(76);
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    if ActionBtn::new("效果正常")
                        .icon("check")
                        .enabled(!app.busy && !app.patch_path.is_empty())
                        .show(ui)
                    {
                        app.invoke_action("runtime", "passed");
                    }
                    if ActionBtn::new("有问题，继续修复")
                        .icon("wrench")
                        .danger(true)
                        .enabled(!app.busy && !app.patch_path.is_empty())
                        .show(ui)
                    {
                        app.invoke_action("patch-repair-dialog", "");
                    }
                    ui.spacer();
                });
            });
        });
    });
}
