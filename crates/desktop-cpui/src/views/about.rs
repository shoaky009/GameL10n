//! About page mirroring `crates/desktop/ui/about.slint`.

use cpui::Ui;

use crate::{
    state::AppState,
    views::widgets::{ActionBtn, caption, copy_button, section_heading},
};

pub fn render(ui: &mut Ui<'_>, app: &mut AppState) {
    ui.scroll().fill().children(|ui| {
        ui.column()
            .w_fill()
            .max_w(820)
            .gap(16)
            .pr(8)
            .children(|ui| {
                ui.text("关于 GameL10n").text_size(24).font_semibold();
                ui.text(
                    "用于制作游戏翻译补丁的桌面工具，支持资源识别、文本提取、AI 翻译和译文校对。",
                );

                // Version & git hash card
                ui.card().w_fill().p(16).children(|ui| {
                    ui.column().w_fill().gap(10).children(|ui| {
                        ui.row().w_fill().gap(10).items_center().children(|ui| {
                            ui.text("版本号").w(110);
                            let mut ver = app.software_version.clone();
                            ui.text_input(&mut ver).read_only().w_fill();
                            copy_button(ui, "about-version", "复制版本号", &app.software_version);
                        });
                        ui.row().w_fill().gap(10).items_center().children(|ui| {
                            ui.text("构建 Git hash").w(110);
                            let display_hash = if app.build_git_hash == "unknown" {
                                "未知".to_owned()
                            } else {
                                app.build_git_hash.clone()
                            };
                            let mut hash_buf = display_hash;
                            ui.text_input(&mut hash_buf).read_only().w_fill();
                            let copy_val = if app.build_git_hash == "unknown" {
                                ""
                            } else {
                                app.build_git_hash.as_str()
                            };
                            copy_button(ui, "about-hash", "复制 Git hash", copy_val);
                        });
                    });
                });

                // Repository & support links card
                ui.card().w_fill().p(16).children(|ui| {
                    ui.column().w_fill().gap(12).children(|ui| {
                        section_heading(ui, "项目与支持");
                        ui.row().w_fill().gap(8).items_center().children(|ui| {
                            ui.text("GitHub 仓库");
                            let mut repo = app.repository_url.clone();
                            ui.text_input(&mut repo).read_only().w_fill();
                            copy_button(ui, "about-repo", "复制仓库地址", &app.repository_url);
                            if ActionBtn::new("打开仓库").icon("external-link").show(ui) {
                                app.invoke_action("project-link", "repository");
                            }
                        });
                        ui.row().w_fill().gap(8).items_center().children(|ui| {
                            if ActionBtn::new("发布与更新")
                                .icon("external-link")
                                .compact(true)
                                .show(ui)
                            {
                                app.invoke_action("project-link", "releases");
                            }
                            if ActionBtn::new("问题反馈")
                                .icon("external-link")
                                .compact(true)
                                .show(ui)
                            {
                                app.invoke_action("project-link", "issues");
                            }
                            if ActionBtn::new("使用文档")
                                .icon("book")
                                .compact(true)
                                .show(ui)
                            {
                                app.invoke_action("project-link", "documentation");
                            }
                            if ActionBtn::new("更新日志")
                                .icon("list")
                                .compact(true)
                                .show(ui)
                            {
                                app.invoke_action("project-link", "changelog");
                            }
                            ui.spacer();
                        });
                    });
                });

                // Open-source license card
                ui.card().w_fill().p(16).children(|ui| {
                    ui.column().w_fill().gap(10).children(|ui| {
                        section_heading(ui, "开源许可");
                        ui.text(format!("主程序采用 {} 许可证。", app.software_license));
                        caption(ui, "独立组件和第三方材料保留各自的许可与版权声明。");
                        ui.row().w_fill().gap(8).items_center().children(|ui| {
                            if ActionBtn::new("查看许可证")
                                .icon("external-link")
                                .compact(true)
                                .show(ui)
                            {
                                app.invoke_action("project-link", "license");
                            }
                            if ActionBtn::new("第三方声明")
                                .icon("external-link")
                                .compact(true)
                                .show(ui)
                            {
                                app.invoke_action("project-link", "third-party");
                            }
                            ui.spacer();
                        });
                    });
                });
            });
    });
}
