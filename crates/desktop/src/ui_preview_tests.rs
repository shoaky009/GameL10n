use crate::view::{App, MainWindow, NamedRow, ProjectRow, TermCandidateRow, TextRow, TokenDisplay};
use slint::{
    ComponentHandle, Model, ModelRc, VecModel,
    platform::{
        Platform, WindowAdapter,
        software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
    },
};
use std::{cell::Cell, path::Path, rc::Rc, time::Duration};

fn save_bitmap(path: &Path, width: u32, height: u32, pixels: &[slint::Rgb8Pixel]) {
    let stride = (width * 3).div_ceil(4) * 4;
    let size = 54 + stride * height;
    let mut bytes = vec![0; size as usize];
    bytes[..2].copy_from_slice(b"BM");
    bytes[2..6].copy_from_slice(&size.to_le_bytes());
    bytes[10..14].copy_from_slice(&54_u32.to_le_bytes());
    bytes[14..18].copy_from_slice(&40_u32.to_le_bytes());
    bytes[18..22].copy_from_slice(&width.to_le_bytes());
    bytes[22..26].copy_from_slice(&height.to_le_bytes());
    bytes[26..28].copy_from_slice(&1_u16.to_le_bytes());
    bytes[28..30].copy_from_slice(&24_u16.to_le_bytes());
    for y in 0..height {
        for x in 0..width {
            let pixel = pixels[(y * width + x) as usize];
            let offset = (54 + (height - 1 - y) * stride + x * 3) as usize;
            bytes[offset..offset + 3].copy_from_slice(&[pixel.b, pixel.g, pixel.r]);
        }
    }
    std::fs::write(path, bytes).unwrap();
}

#[test]
#[ignore = "Renders isolated desktop fixtures to target/ui-preview."]
fn render_desktop_preview_fixtures() {
    struct Backend {
        window: Rc<MinimalSoftwareWindow>,
        elapsed: Rc<Cell<Duration>>,
    }
    impl Platform for Backend {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.window.clone())
        }

        fn duration_since_start(&self) -> Duration {
            self.elapsed.get()
        }
    }
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let elapsed = Rc::new(Cell::new(Duration::from_millis(1)));
    slint::platform::set_platform(Box::new(Backend {
        window: window.clone(),
        elapsed: elapsed.clone(),
    }))
    .unwrap();
    let ui = MainWindow::new().unwrap();
    let app = ui.global::<App>();
    crate::workbench_ui::set_kind_labels(&app);
    assert_eq!(
        app.get_kind_labels().row_count(),
        crate::workbench_ui::kind_filters().count()
    );
    app.on_concise_text(|text| crate::recognition_ui::concise_text(&text).into());
    app.on_task_api_for(|operation, text| {
        crate::recognition_ui::task_api(&operation, &text).into()
    });
    app.set_ready(true);
    app.set_project_id("fixture".into());
    app.set_settings_loaded(true);
    app.set_loaded_settings_project_id(app.get_project_id());
    app.set_project_name("星海旅人 · 完整翻译项目".into());
    app.set_project_path("D:\\Games\\Visual Novels\\星海旅人\\Game\\资源与启动目录".into());
    app.set_project_files_path("D:\\GameL10n Data\\games\\fixture".into());
    app.set_projects(ModelRc::new(VecModel::from(vec![
        ProjectRow {
            id: "fixture".into(),
            name: "星海旅人 · 完整翻译项目".into(),
            path: "D:\\Games\\星海旅人".into(),
            status: "已提取 12,840 条文本".into(),
            ..Default::default()
        },
        ProjectRow {
            id: "second".into(),
            name: "雨后书店".into(),
            path: "D:\\Games\\雨后书店".into(),
            status: "覆盖待确认".into(),
            ..Default::default()
        },
    ])));
    app.set_counts("12,840 条 · 已译 8,210 · 已校对 2,460 · 格式问题 3 · 翻译失败 2".into());
    app.set_recognition("已提取 12,840 条文本 · 186 个脚本 / 资源".into());
    app.set_has_saved_text(true);
    app.set_recognition_ready(true);
    app.set_has_review_evidence(true);
    app.set_recognition_engine("KiriKiri".into());
    app.set_recognition_adapter("engine.kirikiri · 版本 1.2.0".into());
    app.set_recognition_warnings(
        "已覆盖脚本中的角色名、对白和选项；图片文字与系统菜单仍需确认。\n译文显示使用随补丁安装的字体，需在游戏内检查换行、存档和读档效果。".into(),
    );
    app.set_review_summary("已整理脚本文本提取、占位符保护及原文字节回填的验证经验。".into());
    app.set_review_summary_usage(crate::token_ui::analysis_usage(
        1_518_192,
        33_415,
        1_408_640,
        Some(60),
        false,
    ));
    app.set_status("文本可试译".into());
    app.set_resources(ModelRc::new(VecModel::from(vec![
        "全部资源".into(),
        "scenario/chapter01.ks".into(),
    ])));
    let rows = [
        (
            "旁白 · 对白 / 旁白",
            "空に浮かぶ島を、もう一度見たかった。",
            "我想再看一眼那座浮在天空中的岛。",
            1,
            false,
            false,
            false,
            false,
        ),
        (
            "店员 · 对白 / 旁白",
            "ここは私たちの小さな書店です。",
            "这里是我们的小书店。",
            2,
            true,
            false,
            false,
            false,
        ),
        (
            "旅人 · 对白 / 旁白",
            "明日の朝、駅で待っています。",
            "明早我在车站等你。",
            1,
            true,
            false,
            false,
            false,
        ),
        (
            "店员 · 对白 / 旁白",
            "[name]、忘れないで。",
            "别忘了。",
            0,
            false,
            true,
            true,
            true,
        ),
        (
            "选项",
            "旅を続けますか？",
            "",
            0,
            false,
            false,
            false,
            false,
        ),
    ]
    .into_iter()
    .enumerate()
    .map(
        |(i, (metadata, source, translation, origin, reviewed, invalid, failed, candidate))| {
            TextRow {
                id: format!("line-{i}").into(),
                location: format!("scenario/chapter01.ks · 第 {} 行", 128 + i).into(),
                source: source.into(),
                translation: translation.into(),
                metadata: metadata.into(),
                origin,
                reviewed,
                invalid,
                failed,
                candidate,
                selected: i == 1,
            }
        },
    )
    .collect::<Vec<_>>();
    app.set_texts(ModelRc::new(VecModel::from(rows.clone())));
    app.set_text_total(12840);
    app.set_shown(5);
    app.set_selected_texts(1);
    app.set_editor_id("line-1".into());
    app.set_editor_location("scenario/chapter01.ks\n位置：129 · dialogue".into());
    app.set_editor_source("ここは私たちの小さな書店です。".into());
    app.set_editor_text("这里是我们的小书店。".into());
    app.set_editor_origin(2);
    app.set_editor_reviewed(true);
    app.set_editor_status("已保存".into());
    app.set_editor_validation("文本格式检查通过。".into());
    app.set_editor_context("相邻文本：\n门口的风铃轻轻响起。\n角色：店员".into());
    app.set_patch_summary("已生成试译补丁 · 24 条译文 · 资源结构检查通过".into());
    app.set_patch_path("D:\\GameL10n Data\\games\\fixture\\patches\\current".into());
    app.set_launch_summary("Game.exe · 使用游戏目录作为工作目录".into());
    app.set_project_launch_methods(ModelRc::new(VecModel::from(vec![
        slint::SharedString::from("跟随全局设置"),
        slint::SharedString::from("直接启动"),
        slint::SharedString::from("Locale Emulator"),
    ])));
    app.set_project_launch_method(2);
    app.set_has_launch_path(true);
    app.set_launch_can_run(true);
    app.set_log_text(
        "[信息] 已载入项目与保存的校对结果\n[信息] 自动译文与人工修订分别显示来源".into(),
    );
    let api_rows: Vec<_> = [
        ("provider-a", "主力模型 A", "model-a · 并发上限 4"),
        ("provider-b", "主力模型 B", "model-b · 并发上限 2"),
        ("provider-c", "备用模型 C", "model-c · 并发上限 1"),
        ("provider-d", "备用模型 D", "model-d · 并发上限 1"),
        ("provider-e", "其他模型 E", "model-e · 并发上限 1"),
    ]
    .into_iter()
    .map(|(id, name, detail)| NamedRow {
        id: id.into(),
        name: name.into(),
        detail: detail.into(),
        enabled: true,
    })
    .collect();
    app.set_apis(ModelRc::new(VecModel::from(api_rows.clone())));
    app.set_api_names(ModelRc::new(VecModel::from(
        api_rows
            .iter()
            .map(|row| row.name.clone())
            .collect::<Vec<_>>(),
    )));
    app.set_analysis_index(0);
    app.set_repair_api_names(ModelRc::new(VecModel::from(
        std::iter::once("跟随识别 API".into())
            .chain(api_rows.iter().map(|row| row.name.clone()))
            .collect::<Vec<_>>(),
    )));
    app.set_repair_index(0);
    app.set_primary_chain(ModelRc::new(VecModel::from(api_rows[..2].to_vec())));
    app.set_fallback_chain(ModelRc::new(VecModel::from(api_rows[2..4].to_vec())));
    app.set_available_translation_apis(ModelRc::new(VecModel::from(api_rows[4..].to_vec())));
    app.set_available_translation_api_names(ModelRc::new(VecModel::from(vec![
        api_rows[4].name.clone(),
    ])));
    app.set_primary_concurrency(6);
    app.set_translation_api_inherited(false);
    app.set_candidate_api_index(0);
    app.set_chain_index(0);
    ui.show().unwrap();
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/ui-preview");
    std::fs::create_dir_all(&directory).unwrap();
    let capture = |name: &str, width: u32, height: u32| {
        ui.window()
            .set_size(slint::PhysicalSize::new(width, height));
        ui.window().request_redraw();
        let mut pixels = vec![slint::Rgb8Pixel::default(); (width * height) as usize];
        window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, width as usize);
        });
        elapsed.set(elapsed.get() + Duration::from_secs(1));
        slint::platform::update_timers_and_animations();
        ui.window().request_redraw();
        assert!(window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, width as usize);
        }));
        assert!(pixels.iter().any(|pixel| pixel.r != pixel.g));
        save_bitmap(
            &directory.join(format!("{name}-{width}x{height}.bmp")),
            width,
            height,
            &pixels,
        );
    };
    let click = |x, y| {
        use slint::platform::{PointerEventButton, WindowEvent};
        let position = slint::LogicalPosition::new(x, y);
        ui.window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        ui.window().dispatch_event(WindowEvent::PointerPressed {
            position,
            button: PointerEventButton::Left,
        });
        ui.window().dispatch_event(WindowEvent::PointerReleased {
            position,
            button: PointerEventButton::Left,
        });
    };
    for dark in [false, true] {
        #[cfg(target_os = "windows")]
        i_slint_core::window::WindowInner::from_pub(ui.window())
            .context()
            .set_color_scheme(if dark {
                i_slint_core::items::ColorScheme::Dark
            } else {
                i_slint_core::items::ColorScheme::Light
            });
        let suffix = if dark { "-dark" } else { "" };
        app.set_texts(ModelRc::new(VecModel::from(rows.clone())));
        for (tab, name) in [
            (1, "workbench"),
            (0, "recognition"),
            (2, "patch"),
            (3, "settings"),
        ] {
            app.set_tab(tab);
            for (width, height) in [(1420, 900), (1120, 720), (1920, 1080)] {
                capture(&format!("{name}{suffix}"), width, height);
            }
        }
        app.set_page(crate::ui_contract::page::APIS);
        app.set_loaded_settings_project_id(app.get_settings_project_id());
        capture(&format!("global-apis{suffix}"), 1420, 900);
        ui.window()
            .dispatch_event(slint::platform::WindowEvent::PointerScrolled {
                position: slint::LogicalPosition::new(900.0, 750.0),
                delta_x: 0.0,
                delta_y: -520.0,
            });
        capture(&format!("global-apis-groups{suffix}"), 1420, 900);
        app.set_page(crate::ui_contract::page::PROJECT);
        app.set_loaded_settings_project_id(app.get_settings_project_id());
        app.set_selected_texts(0);
        app.set_texts(ModelRc::new(VecModel::from(
            rows.iter()
                .cloned()
                .map(|mut row| {
                    row.selected = false;
                    row
                })
                .collect::<Vec<_>>(),
        )));
        app.set_tab(1);
        for (width, height) in [(1120, 720), (1420, 900)] {
            capture(&format!("workbench-unselected{suffix}"), width, height);
            if width == 1120 {
                click(565.0, 144.0);
                assert_eq!(app.get_modal(), "install");
                capture(&format!("workbench-install{suffix}"), width, height);
                app.set_modal("".into());
            }
        }
        app.set_selected_texts(1);
        let mut combined = rows.clone();
        combined.rotate_left(3);
        app.set_texts(ModelRc::new(VecModel::from(combined)));
        app.set_tab(1);
        capture(&format!("workbench-states{suffix}"), 1120, 720);
        app.set_text_query("書店".into());
        app.set_editor_has_issues(true);
        capture(&format!("workbench-filtered{suffix}"), 1120, 720);
        capture(&format!("workbench-filtered{suffix}"), 1420, 900);
        app.set_text_query("".into());
        app.set_editor_has_issues(false);
        app.set_busy(true);
        app.set_task_operation("translate".into());
        app.set_activity("正在翻译所选文本 · 12 / 24".into());
        app.set_task_message("正在翻译 scenario/chapter01.ks；保留角色占位符和换行结构。".into());
        app.set_task_api_summary("翻译 API：主翻译接口 · 本地测试配置".into());
        app.set_task_usage(TokenDisplay {
            text: "Token · 输入 12.4K · 输出 2.1K · 缓存 8.2K".into(),
            exact: "输入 12,400 · 输出 2,100 · 缓存 8,200".into(),
        });
        app.set_progress(0.5);
        capture(&format!("workbench-running{suffix}"), 1280, 760);
        capture(&format!("workbench-running{suffix}"), 1120, 720);
        click(1078.0, 517.0);
        capture(&format!("workbench-task-details{suffix}"), 1120, 720);
        ui.window()
            .dispatch_event(slint::platform::WindowEvent::PointerScrolled {
                position: slint::LogicalPosition::new(900.0, 70.0),
                delta_x: 0.0,
                delta_y: -1000.0,
            });
        capture(
            &format!("workbench-task-details-scrolled{suffix}"),
            1120,
            720,
        );
        click(1078.0, 446.0);
        app.set_tab(0);
        app.set_recognition_running(true);
        app.set_adaptation_running(true);
        app.set_task_operation("adapt".into());
        app.set_status("智能适配中".into());
        app.set_activity("".into());
        app.set_task_message("正在检查脚本结构与原文字节回填。".into());
        app.set_adaptation_progress("正在检查脚本结构与原文字节回填。".into());
        app.set_task_api_summary("分析 API：本地测试配置".into());
        capture(&format!("recognition-running{suffix}"), 1120, 720);
        app.set_modal("engine-review".into());
        capture(&format!("engine-review{suffix}"), 1120, 720);
        app.set_modal("".into());
        app.set_recognition_running(false);
        app.set_adaptation_running(false);
        app.set_tab(1);
        app.set_task_operation("translate".into());
        app.set_status("正在翻译".into());
        app.set_activity("".into());
        app.set_task_message("正在翻译对白。".into());
        app.set_review_running(true);
        app.set_review_message("正在整理同类引擎的验证经验。".into());
        let projects = app.get_projects();
        let initial = projects.row_data(0).unwrap();
        let mut row = initial.clone();
        row.status = app.get_status();
        row.running = true;
        row.review_running = true;
        projects.set_row_data(0, row.clone());
        capture(
            &format!("workbench-translation-and-review{suffix}"),
            1120,
            720,
        );
        app.set_busy(false);
        app.set_tab(0);
        row.running = false;
        projects.set_row_data(0, row);
        capture(&format!("recognition-reviewing{suffix}"), 1120, 720);
        projects.set_row_data(0, initial.clone());
        app.set_review_running(false);
        app.set_review_message("".into());
        app.set_busy(false);
        app.set_activity("".into());
        app.set_tab(1);
        app.set_has_json_batch_api(true);
        app.set_terminology_extracting(true);
        app.set_terminology_extract_api("主翻译接口（deepseek-chat）".into());
        app.set_terminology_extract_message(
            "正在统计高频角色名与代表性文本，并调用批量 JSON 翻译 API 提取术语…".into(),
        );
        let mut term_row = initial.clone();
        term_row.terminology_running = true;
        projects.set_row_data(0, term_row.clone());
        capture(&format!("workbench-terminology-extracting{suffix}"), 1120, 720);
        app.set_terminology_extracting(false);
        app.set_terminology_ready_count(2);
        app.set_terminology_extract_summary(
            "已提取 2 条候选术语（主翻译接口 / deepseek-chat · 输入 4.2K · 输出 0.8K）".into(),
        );
        app.set_terminology_extract_message(
            "已提取 2 条候选术语（主翻译接口 / deepseek-chat · 输入 4.2K · 输出 0.8K）。已有术语默认不勾选，可按需修改译文。".into(),
        );
        term_row.terminology_running = false;
        term_row.terminology_ready = true;
        projects.set_row_data(0, term_row);
        capture(&format!("workbench-terminology-ready{suffix}"), 1120, 720);
        app.set_terminology_candidates(ModelRc::new(VecModel::from(vec![
            TermCandidateRow {
                source: "星海図書館".into(),
                target: "星海图书馆".into(),
                category: "place".into(),
                count: 18,
                existing: "".into(),
                selected: true,
            },
            TermCandidateRow {
                source: "アリス".into(),
                target: "爱丽丝".into(),
                category: "character".into(),
                count: 42,
                existing: "艾丽丝".into(),
                selected: false,
            },
        ])));
        app.set_terminology_selected_count(1);
        app.set_modal("terminology-extract".into());
        capture(&format!("terminology-review-modal{suffix}"), 1120, 720);
        app.set_modal("".into());
        app.set_terminology_candidates(ModelRc::default());
        app.set_terminology_selected_count(0);
        app.set_terminology_ready_count(0);
        app.set_terminology_extract_summary("".into());
        app.set_terminology_extract_message("".into());
        app.set_terminology_extract_api("".into());
        projects.set_row_data(0, initial);
        app.set_page(1);
        app.set_loaded_settings_project_id(app.get_settings_project_id());
        app.set_recognition_failure_title("资源覆盖尚未确认".into());
        app.set_recognition_failure_message(
            "主文本脚本尚未通过完整性验收。现有译文与校对数据已保留，可返回识别页查看具体原因。"
                .into(),
        );
        capture(&format!("global-failure{suffix}"), 1120, 720);
        app.set_page(0);
        app.set_loaded_settings_project_id(app.get_settings_project_id());
        app.set_tab(0);
        app.set_can_resume_adaptation(true);
        capture(&format!("recognition-failed{suffix}"), 1120, 720);
        let saved_recognition = app.get_recognition();
        let saved_engine = app.get_recognition_engine();
        let saved_adapter = app.get_recognition_adapter();
        let saved_usage = app.get_adaptation_usage();
        let saved_summary = app.get_adaptation_summary();
        let saved_next_action = app.get_adaptation_next_action();
        app.set_recognition_failure_message("".into());
        app.set_recognition_ready(false);
        app.set_recognition("".into());
        app.set_recognition_engine("".into());
        app.set_recognition_adapter("".into());
        app.set_adaptation_usage(TokenDisplay {
            text: "第 4 轮 · 输入 95.16K · 输出 441 · 缓存输入 90.42K Token".into(),
            exact: "".into(),
        });
        app.set_adaptation_blocker(
            "现有 XP3 适配器读取脚本时过滤器校验失败；受保护资源的恢复或绕过无法继续。".into(),
        );
        app.set_adaptation_summary("尚未生成或验证适配器，中文回填与字体支持也无法验收。".into());
        app.set_adaptation_next_action(
            "请提供官方支持的未加密脚本或资源导出文件，以便继续实现和验证。".into(),
        );
        app.set_adaptation_question("是否有官方支持的未加密脚本或资源导出文件可供使用？".into());
        app.set_adaptation_question_type(crate::view::QuestionType::Text);
        app.set_adaptation_question_required(true);
        app.set_adaptation_question_options(ModelRc::default());
        app.set_adaptation_answer("".into());
        capture(&format!("recognition-awaiting-text{suffix}"), 1120, 720);
        capture(&format!("recognition-awaiting-text-wide{suffix}"), 1420, 900);
        app.set_adaptation_question("你实际通过哪种方式启动游戏？".into());
        app.set_adaptation_next_action(
            "确认启动方式后，模型会检查对应的区域设置与字体加载路径。".into(),
        );
        app.set_adaptation_question_type(crate::view::QuestionType::Single);
        app.set_adaptation_question_options(ModelRc::new(VecModel::from(vec![
            crate::view::AdaptationQuestionOption {
                id: "app".into(),
                label: "通过 GameL10n（Locale Emulator）启动".into(),
                selected: true,
            },
            crate::view::AdaptationQuestionOption {
                id: "direct".into(),
                label: "直接双击游戏目录中的主程序启动".into(),
                selected: false,
            },
            crate::view::AdaptationQuestionOption {
                id: "other".into(),
                label: "使用其他转区工具或快捷方式启动".into(),
                selected: false,
            },
        ])));
        capture(&format!("recognition-awaiting-choice{suffix}"), 1120, 720);
        app.set_adaptation_question("".into());
        app.set_adaptation_question_options(ModelRc::default());
        app.set_adaptation_blocker("".into());
        app.set_adaptation_result_title("上次适配结果".into());
        app.set_adaptation_summary("任务已取消，现有进度已保留。".into());
        app.set_adaptation_next_action(
            "点击“继续智能识别”，按项目当前的分析预算继续处理已保存的进度。".into(),
        );
        app.set_adaptation_notes(
            "仍在探索 · 模型说明：先核对当前 src 发布形态与已保存的字体绑定证据，再接入译文字体并启动完整验收。".into(),
        );
        capture(&format!("recognition-paused{suffix}"), 1120, 720);
        capture(&format!("recognition-paused-wide{suffix}"), 1420, 900);
        app.set_adaptation_result_title("".into());
        app.set_adaptation_notes("".into());
        app.set_can_resume_adaptation(false);
        app.set_adaptation_stopped(true);
        app.set_adaptation_blocker(
            "现有 XP3 适配器读取脚本时过滤器校验失败；受保护资源的恢复或绕过无法继续。".into(),
        );
        app.set_adaptation_summary("尚未生成或验证适配器，中文回填与字体支持也无法验收。".into());
        app.set_adaptation_next_action(
            "已手动停止本次智能适配。如需再次尝试，可点击上方“识别与适配”。".into(),
        );
        capture(&format!("recognition-stopped{suffix}"), 1120, 720);
        app.set_adaptation_stopped(false);
        app.set_adaptation_blocker("".into());
        app.set_adaptation_summary(saved_summary);
        app.set_adaptation_next_action(saved_next_action);
        app.set_adaptation_usage(saved_usage);
        app.set_recognition(saved_recognition);
        app.set_recognition_engine(saved_engine);
        app.set_recognition_adapter(saved_adapter);
        app.set_adaptation_pending_coverage("图片中的文字和运行时生成的菜单尚未覆盖。".into());
        app.set_adaptation_runtime_checks("需要在游戏内检查对话换行与字体显示。".into());
        capture(&format!("recognition-pending{suffix}"), 1120, 720);
        let project_name = app.get_project_name();
        app.set_project_name(
            "星海旅人 · 穿越星空与海洋的漫长旅途 · 完整翻译项目与扩展章节合集".into(),
        );
        capture(&format!("recognition-long-title{suffix}"), 1120, 720);
        app.set_project_name(project_name);
        app.set_adaptation_pending_coverage("".into());
        app.set_adaptation_runtime_checks("".into());
        app.set_recognition_ready(true);
        app.set_tab(1);
        app.set_texts(ModelRc::new(VecModel::default()));
        app.set_text_total(0);
        app.set_shown(0);
        app.set_selected_texts(0);
        app.set_editor_id("".into());
        app.set_editor_source("".into());
        app.set_editor_text("".into());
        app.set_editor_status("".into());
        app.set_editor_reviewed(false);
        capture(&format!("workbench-empty{suffix}"), 1120, 720);
        app.set_editor_id("line-1".into());
        app.set_editor_source("ここは私たちの小さな書店です。".into());
        app.set_editor_text("这里是我们的小书店。".into());
        app.set_editor_status("已保存".into());
        app.set_editor_reviewed(true);
        app.set_text_total(12840);
        app.set_shown(5);
        app.set_selected_texts(1);
        app.set_tab(0);
        app.set_modal("patch-repair".into());
        app.set_modal_title("反馈补丁问题".into());
        app.set_modal_message("".into());
        app.invoke_select_adaptation_objective(1);
        app.set_repair_issue(0);
        app.set_crash_stage(3);
        capture(&format!("patch-crash-feedback{suffix}"), 1120, 720);
        app.set_repair_issue(1);
        let font_state = crate::font_feedback_ui::FontFeedbackState {
            from_patch: true,
            total: 18,
            unfiltered_total: 18,
            offset: 0,
            active_row: 0,
            selected_symptoms: vec!["thin-some".into()],
            selected_chars: vec![
                crate::font_feedback_ui::SelectedFontChar {
                    ch: '请',
                    unit_id: "u1".into(),
                    line_text: "今天天气真好，请问你吃过早饭了吗？".into(),
                },
                crate::font_feedback_ui::SelectedFontChar {
                    ch: '吗',
                    unit_id: "u1".into(),
                    line_text: "今天天气真好，请问你吃过早饭了吗？".into(),
                },
            ],
            current_rows: vec![
                gamel10n_core::FontSampleRow {
                    unit_id: "u1".into(),
                    text: "今天天气真好，请问你吃过早饭了吗？".into(),
                    resource_path: "scn/001.ks".into(),
                },
                gamel10n_core::FontSampleRow {
                    unit_id: "u2".into(),
                    text: "这里是我们的小书店，欢迎随时过来看看。".into(),
                    resource_path: "scn/001.ks".into(),
                },
                gamel10n_core::FontSampleRow {
                    unit_id: "u3".into(),
                    text: "确认要返回标题画面吗？未保存的进度将会丢失。".into(),
                    resource_path: "ui/system.json".into(),
                },
                gamel10n_core::FontSampleRow {
                    unit_id: "u4".into(),
                    text: "继续上次的进度".into(),
                    resource_path: "ui/title.json".into(),
                },
            ],
            ..Default::default()
        };
        crate::font_feedback_ui::apply_reset_view(&app, &font_state);
        capture(&format!("patch-font-feedback{suffix}"), 1120, 720);
        app.set_modal("".into());
        app.invoke_select_adaptation_objective(0);
        let root = tempfile::tempdir().unwrap();
        let catalog = gamel10n_core::catalog::EngineCatalog::open(root.path()).unwrap();
        let project = serde_json::from_value(serde_json::json!({
            "schemaVersion": 2, "id": "fixture", "gameDirectory": root.path(), "name": "星海旅人",
            "analysis": {"adapterId": "vntextpatch-kirikiriks", "adapterVersion": "1.0.1"}
        }))
        .unwrap();
        crate::catalog_ui::show_adapter_picker(&ui, catalog.project_adapters(&project).unwrap());
        assert_eq!(app.get_adapter_index(), 0);
        assert_eq!(
            app.get_adapter_keys().row_data(0).unwrap(),
            "engine.vntextpatch-kirikiriks/1.0.1"
        );
        capture(&format!("project-adapter{suffix}"), 1120, 720);
        app.invoke_search_adapters("Siglus".into());
        assert_eq!(app.get_adapter_keys().row_count(), 1);
        assert_eq!(app.get_adapter_index(), -1);
        app.invoke_search_adapters("no-such-adapter".into());
        assert_eq!(app.get_adapter_items().row_count(), 0);
        app.set_modal("".into());
        app.set_page(2);
        app.set_engine_name("QLIE PACK 3.0 + ImoScripter FormatType=1".into());
        app.set_engine_tab(3);
        let entry = NamedRow {
            id: "filepack".into(),
            name: "QLIE FilePack 3.0 封包和 ImoScripter FormatType=1 脚本可以复用同一套提取与回填流程。中文试译需要核对 CP932 私用码位、字体选择和配套启动器。".into(),
            detail: "已启用 · 0 个工具".into(),
            enabled: true,
        };
        app.set_knowledge_id("".into());
        app.set_knowledge(ModelRc::new(VecModel::from(vec![entry.clone()])));
        capture(&format!("engine-knowledge{suffix}"), 1420, 900);
        app.set_knowledge_id(entry.id.clone());
        app.set_knowledge_enabled(true);
        app.set_knowledge(ModelRc::new(VecModel::from(vec![
            entry,
            NamedRow {
                id: "font".into(),
                name: "核对字体与转区配置。".into(),
                detail: "已停用 · 1 个工具".into(),
                enabled: false,
            },
        ])));
        capture(&format!("engine-knowledge-selected{suffix}"), 1120, 720);
        app.set_page(0);
    }
}

#[test]
fn log_search_keyboard_navigation_tracks_live_log_and_closes_on_project_change() {
    use crate::{log_ui::LogSearch, view::LogMatch};
    use i_slint_backend_testing::ElementHandle;
    use slint::{
        SharedString,
        platform::{Key, WindowEvent},
    };
    use std::cell::RefCell;

    i_slint_backend_testing::init_no_event_loop();
    let ui = MainWindow::new().unwrap();
    let app = ui.global::<App>();
    let results = Rc::new(RefCell::new(Vec::<(SharedString, LogMatch)>::new()));
    let mut search = LogSearch::default();
    let observed = results.clone();
    app.on_find_log(move |text, query, index| {
        let result = search.find(text, query.clone(), index);
        observed.borrow_mut().push((query, result.clone()));
        result
    });
    app.set_ready(true);
    app.set_project_id("first".into());
    let log = format!(
        "识别开始\nERROR first\n{}\nerror second",
        "处理中\n".repeat(30)
    );
    app.set_log_text(log.clone().into());
    ui.show().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(1420, 900));
    ui.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    let settle = || i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(100));
    settle();

    let key = |text: SharedString| {
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text });
        settle();
    };
    let modified_key = |modifier: Key, text: SharedString| {
        ui.window().dispatch_event(WindowEvent::KeyPressed {
            text: modifier.into(),
        });
        key(text);
        ui.window().dispatch_event(WindowEvent::KeyReleased {
            text: modifier.into(),
        });
        settle();
    };
    let type_query = || {
        for ch in "error".chars() {
            key(ch.into());
        }
    };
    let assert_result = |count: i32, index: i32| {
        let results = results.borrow();
        let (query, result) = results.last().expect("search should have run");
        assert_eq!(query.as_str(), "error");
        assert_eq!((result.count, result.index), (count, index));
        let text = app.get_log_text();
        assert_eq!(
            text[result.start as usize..result.end as usize].to_ascii_lowercase(),
            "error"
        );
        if option_env!("SLINT_EMIT_DEBUG_INFO").is_some() {
            let count_label = ElementHandle::find_by_element_id(&ui, "LogPanel::log-search-count")
                .next()
                .expect("search result count");
            assert_eq!(
                count_label.accessible_label().unwrap().as_str(),
                format!("{} / {}", index + 1, count)
            );
        }
    };

    // The shortcut works before any mouse click or Tab navigation in the project window.
    modified_key(Key::Control, "f".into());
    type_query();
    assert_result(2, 0);
    key(Key::Return.into());
    assert_result(2, 1);
    key(Key::Return.into());
    assert_result(2, 0);
    modified_key(Key::Shift, Key::Return.into());
    assert_result(2, 1);

    app.set_log_text(format!("{log}\nERROR third").into());
    settle();
    assert_result(3, 1);
    key(Key::Return.into());
    assert_result(3, 2);

    key(Key::Escape.into());
    let calls = results.borrow().len();
    app.set_log_text(format!("{log}\nERROR after close").into());
    settle();
    assert_eq!(
        results.borrow().len(),
        calls,
        "closed search must stay idle"
    );

    modified_key(Key::Control, "f".into());
    type_query();
    assert_result(3, 0);
    app.set_project_id("second".into());
    settle();
    let calls = results.borrow().len();
    app.set_log_text("Error new project".into());
    settle();
    assert_eq!(
        results.borrow().len(),
        calls,
        "project change must close search"
    );
}

#[test]
fn icon_action_and_copy_buttons_show_tooltips_on_hover_without_blocking_clicks() {
    use i_slint_backend_testing::ElementHandle;
    use slint::{
        LogicalPosition,
        platform::{PointerEventButton, WindowEvent},
    };
    use std::cell::RefCell;

    i_slint_backend_testing::init_no_event_loop();
    let ui = MainWindow::new().unwrap();
    let app = ui.global::<App>();
    let actions = Rc::new(RefCell::new(Vec::<String>::new()));
    let recorded = actions.clone();
    app.on_action(move |name, _| {
        recorded.borrow_mut().push(name.to_string());
    });
    app.set_ready(true);
    app.set_page(crate::ui_contract::page::PROJECT);
    app.set_tab(crate::ui_contract::project_tab::WORKBENCH);
    app.set_project_id("fixture".into());
    app.set_project_name("测试项目".into());
    app.set_project_files_path("D:\\Data\\games\\fixture".into());
    app.set_project_path("D:\\Games\\fixture".into());
    ui.show().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(1420, 900));
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(100));

    if option_env!("SLINT_EMIT_DEBUG_INFO").is_none() {
        return;
    }

    let center_of = |label: &str| {
        let elem = ElementHandle::find_by_accessible_label(&ui, label)
            .next()
            .unwrap_or_else(|| panic!("expected element with accessible label `{label}`"));
        let pos = elem.absolute_position();
        let size = elem.size();
        LogicalPosition::new(pos.x + size.width / 2.0, pos.y + size.height / 2.0)
    };
    let active_tooltips = || ElementHandle::find_by_element_id(&ui, "ToolTipImpl::root").count();
    let hover = |pos: LogicalPosition| {
        ui.window()
            .dispatch_event(WindowEvent::PointerMoved { position: pos });
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(600));
    };
    let clear_hover = || {
        ui.window().dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(1.0, 1.0),
        });
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(100));
    };

    assert_eq!(active_tooltips(), 0);

    // 1. Enabled IconButton shows tooltip on hover and still handles clicks.
    let pin = center_of("置顶到列表上方");
    hover(pin);
    assert!(
        active_tooltips() >= 1,
        "IconButton tooltip must appear after hover delay"
    );
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position: pin,
        button: PointerEventButton::Left,
    });
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position: pin,
        button: PointerEventButton::Left,
    });
    assert!(
        actions.borrow().iter().any(|name| name == "project-pin"),
        "TooltipArea must not swallow IconButton clicks"
    );
    clear_hover();
    assert_eq!(active_tooltips(), 0, "tooltip must hide when pointer leaves");

    // 2. CopyButton shows tooltip on hover.
    hover(center_of("复制项目文件路径"));
    assert!(
        active_tooltips() >= 1,
        "CopyButton tooltip must appear after hover delay"
    );
    clear_hover();

    // 3. ActionButton with tooltip shows tooltip on hover.
    hover(center_of("项目文件"));
    assert!(
        active_tooltips() >= 1,
        "ActionButton tooltip must appear after hover delay"
    );
    clear_hover();

    // 4. Disabled IconButton still shows its tooltip so users understand what it does.
    hover(center_of("清除全部搜索与筛选条件"));
    assert!(
        active_tooltips() >= 1,
        "disabled IconButton tooltip must still appear on hover"
    );
    clear_hover();
}
