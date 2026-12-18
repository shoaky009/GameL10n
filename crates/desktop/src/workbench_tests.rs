use crate::{
    Context, UiSession, install_actions, ui_contract::project_tab,
    view::{App, MainWindow},
};
use gamel10n_core::{Application, StoredAnalysis, ToolPaths, settings::ApiProfile};
use gamel10n_engines::protocol::ExtractionResult;
use gamel10n_translation::{TranslationUnit, files::write_json};
use slint::{ComponentHandle, Model};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::{RwLock, oneshot};

#[test]
fn workbench_gives_extra_window_height_to_content_instead_of_page_controls() {
    slint::slint! {
        import { Button } from "std-widgets.slint";
        import { Workbench } from "../ui/workbench.slint";
        import { App, TextRow } from "../ui/state.slint";
        export { App, TextRow }
        export component WorkbenchLayoutCheck inherits Window {
            default-font-family: "Microsoft YaHei UI";
            default-font-size: 14px;
            out property <length> action-height: actions.height;
            out property <length> tab-height: tabs.height;
            out property <length> content-height: workbench.height;
            out property <length> content-width: workbench.width;
            VerticalLayout {
                padding: 20px;
                spacing: 12px;
                Text { text: "游戏项目"; font-size: 26px; }
                actions := HorizontalLayout {
                    Button { text: "开始全量翻译"; }
                    Rectangle { horizontal-stretch: 1; }
                }
                tabs := HorizontalLayout {
                    Button { text: "识别与适配"; }
                    Button { text: "翻译与校对"; }
                    Rectangle { horizontal-stretch: 1; }
                }
                workbench := Workbench {}
            }
        }
    }
    i_slint_backend_testing::init_no_event_loop();
    let ui = WorkbenchLayoutCheck::new().unwrap();
    ui.show().unwrap();
    for loading in [true, false] {
        let app = ui.global::<App>();
        app.set_loading(loading);
        if !loading {
            app.set_texts(slint::ModelRc::new(slint::VecModel::from(vec![TextRow {
                id: "line-1".into(),
                location: "story.ks:1".into(),
                source: "原文".into(),
                translation: "译文".into(),
                ..Default::default()
            }])));
        }
        for (width, height) in [(1420, 900), (2560, 1440), (1920, 1080), (1420, 900)] {
            ui.window()
                .set_size(slint::PhysicalSize::new(width, height));
            assert!(
                ui.get_action_height() < 50.0 && ui.get_tab_height() < 50.0,
                "page controls stretched at {width}x{height}, loading={loading}: actions={}, tabs={}",
                ui.get_action_height(),
                ui.get_tab_height()
            );
            assert!(
                ui.get_content_height() > height as f32 - 200.0
                    && ui.get_content_width() > width as f32 - 50.0,
                "workbench did not fill the remaining area at {width}x{height}, loading={loading}: {}x{}",
                ui.get_content_width(),
                ui.get_content_height()
            );
        }
    }
}

#[test]
fn compact_window_keeps_workbench_pagination_and_editor_above_task_feedback_and_logs() {
    use crate::view::TextRow;
    use i_slint_backend_testing::ElementHandle;

    i_slint_backend_testing::init_no_event_loop();
    let ui = MainWindow::new().unwrap();
    let app = ui.global::<App>();
    app.set_ready(true);
    app.set_project_id("fixture".into());
    app.set_page(0);
    app.set_tab(1);
    app.set_project_name("测试项目".into());
    app.set_project_path("D:\\Games\\Test".into());
    app.set_counts("35190 条 · 已译 16421 · 已校对 0 · 格式问题 0 · 翻译失败 1114".into());
    app.set_has_saved_text(true);
    app.set_texts(slint::ModelRc::new(slint::VecModel::from(vec![
        TextRow {
            id: "line-1".into(),
            location: "GameData/data6.pack · [\"scenario\\\\y01-01.s\",37,\"name\"]".into(),
            source: "直人".into(),
            translation: "直人".into(),
            metadata: "角色名".into(),
            origin: 1,
            ..Default::default()
        },
        TextRow {
            id: "line-2".into(),
            location: "GameData/data6.pack · [\"scenario\\\\y01-01.s\",38,\"message\"]".into(),
            source: "「し、しぃーっ！　せ、先輩、師匠の前ですぞっ……」".into(),
            translation: "「嘘、嘘！师、师兄，师父还在这儿呢……」".into(),
            metadata: "对白 / 旁白".into(),
            origin: 1,
            ..Default::default()
        },
    ])));
    app.set_text_total(35190);
    app.set_shown(100);
    app.set_editor_id("line-1".into());
    app.set_editor_source("アイキャッチ".into());
    app.set_editor_text("转场插图".into());
    app.set_editor_origin(1);
    app.set_editor_status("已保存".into());
    app.set_log_text(
        "[23:44:56] 已完成 16321 / 35190 条文本\n[23:44:58] 正在翻译 50 条新文本".into(),
    );
    ui.show().unwrap();

    for (label, busy, activity, review) in [
        ("idle", false, "", false),
        ("translating", true, "", false),
        ("translating-with-activity", true, "正在翻译所选文本 · 12 / 24", false),
        ("translating-and-reviewing", true, "", true),
    ] {
        app.set_busy(busy);
        app.set_task_operation(if busy { "translate" } else { "" }.into());
        app.set_status(if busy { "正在翻译" } else { "文本可试译" }.into());
        app.set_task_rate(if busy { "3,001 条/分" } else { "" }.into());
        app.set_progress(if busy { 0.46 } else { 0.0 });
        app.set_activity(activity.into());
        app.set_review_running(review);
        for (width, height) in [(1120, 720), (1280, 760), (1420, 900)] {
            ui.window()
                .set_size(slint::PhysicalSize::new(width, height));
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
            let viewport = ui.get_project_viewport_height();
            let content = ui.get_project_content_height();
            assert!(
                viewport > 0.0 && content <= viewport + 1.0,
                "project area overflowed at {width}x{height} ({label}): content={content} > viewport={viewport}"
            );
            let list_viewport = app.get_text_list_viewport_height();
            assert!(
                list_viewport >= app.get_text_row_height(),
                "text list should show at least one full row at {width}x{height} ({label}): list_viewport={list_viewport}, row_height={}",
                app.get_text_row_height()
            );
            if busy && option_env!("SLINT_EMIT_DEBUG_INFO").is_some() {
                let next_page = ElementHandle::find_by_accessible_label(&ui, "下一页")
                    .next()
                    .expect("next-page button");
                let confirm_btn = ElementHandle::find_by_accessible_label(&ui, "确认并下一条")
                    .next()
                    .expect("confirm-and-next button");
                let stop_btn = ElementHandle::find_by_accessible_label(&ui, "暂停翻译")
                    .next()
                    .expect("pause-translation button");
                let task_top = stop_btn.absolute_position().y;
                assert!(
                    next_page.absolute_position().y + next_page.size().height <= task_top,
                    "pagination button overlapped TaskFeedback at {width}x{height} ({label}): paging_bottom={}, task_top={task_top}",
                    next_page.absolute_position().y + next_page.size().height
                );
                assert!(
                    confirm_btn.absolute_position().y + confirm_btn.size().height <= task_top,
                    "confirm button overlapped TaskFeedback at {width}x{height} ({label}): confirm_bottom={}, task_top={task_top}",
                    confirm_btn.absolute_position().y + confirm_btn.size().height
                );
            }
        }
    }
}

async fn invoke_action(ui: &MainWindow, ctx: &Context, action: &str, argument: &str) {
    ui.global::<App>()
        .invoke_action(action.into(), argument.into());
    wait_for_actions(ui, ctx, action).await;
}

async fn wait_for_actions(ui: &MainWindow, ctx: &Context, action: &str) {
    // Confirming adaptation can start several native and Python processes.
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            if ctx.active_actions.load(Ordering::Acquire) == 0 {
                // Actions enqueue their UI updates before dropping PendingAction.
                // Cross the queue once more to include updates that start another action.
                let (sender, receiver) = oneshot::channel();
                slint::invoke_from_event_loop(move || {
                    let _ = sender.send(());
                })
                .unwrap();
                receiver.await.unwrap();
                if ctx.active_actions.load(Ordering::Acquire) == 0 {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("workbench action {action:?} did not finish"));
    assert!(
        ui.global::<App>().get_error().is_empty(),
        "workbench action {action:?} failed: {}",
        ui.global::<App>().get_error()
    );
}

#[test]
#[ignore = "Requires prepared NativeAOT and portable Python tools."]
fn confirmed_adaptation_rechecks_source_on_a_small_worker_stack() {
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    i_slint_backend_testing::init_integration_test_with_system_time();
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    std::fs::create_dir(&game).unwrap();
    std::fs::write(game.join("text.json"), br#"["Original line"]"#).unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_stack_size(1536 * 1024)
        .enable_all()
        .build()
        .unwrap();
    let tools = ToolPaths::development();
    let host = runtime
        .block_on(Application::open(root.path().join("data"), &tools))
        .unwrap();
    let project = runtime.block_on(host.add_project(&game)).unwrap();
    let directory = host.project_directory(&project.id).unwrap();
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    runtime
        .block_on(host.save_api_profile(
            ApiProfile {
                id: "fixture".into(),
                name: "Fixture".into(),
                endpoint,
                model: "fixture".into(),
                protocol: "ChatCompletions".into(),
                ..ApiProfile::default()
            },
            None,
            false,
        ))
        .unwrap();
    let server = runtime.spawn(async move {
        let recipe = json!({"kind":"engine","key":"fixture","name":"Fixture","resourcePatterns":["*.json"]});
        let replies = [
            ("stage_resources", json!({"files":["text.json"]})),
            ("write_file", json!({
                "path":"src/adapter.py",
                "content":include_str!("../../engines/tests/fixtures/json_adapter.py"),
                "testArguments":recipe
            })),
            ("test_adapter", recipe),
        ];
        for (name, args) in replies {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut length = None;
            loop {
                let mut line = String::new();
                assert!(stream.read_line(&mut line).await.unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = Some(value.trim().parse().unwrap());
                }
            }
            stream.read_exact(&mut vec![0; length.unwrap()]).await.unwrap();
            let reply = json!({
                "choices":[{"index":0,"finish_reason":"tool_calls","delta":{
                    "role":"assistant","tool_calls":[{"index":0,"id":name,"type":"function",
                        "function":{"name":name,"arguments":args.to_string()}}]
                }}],
                "usage":{"prompt_tokens":99_980,"completion_tokens":20}
            });
            let body = format!("data: {reply}\n\ndata: [DONE]\n\n");
            stream.get_mut().write_all(format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            ).as_bytes()).await.unwrap();
        }
    });
    let ui = MainWindow::new().unwrap();
    let ctx = Context {
        host: Arc::new(RwLock::new(host)),
        window: ui.as_weak(),
        session: Arc::new(Mutex::new(UiSession {
            requested_project: project.id.clone(),
            ..Default::default()
        })),
        catalog: Arc::new(Mutex::new(None)),
        generation: Arc::new(AtomicU64::new(0)),
        edit_generation: Arc::new(AtomicU64::new(0)),
        root_generation: Arc::new(AtomicU64::new(0)),
        log_generation: Arc::new(AtomicU64::new(0)),
        switching: Arc::new(AtomicBool::new(false)),
        active_actions: Arc::new(AtomicUsize::new(0)),
        runtime: runtime.handle().clone(),
        tools,
    };
    install_actions(&ui, &ctx);
    let app = ui.global::<App>();
    app.set_project_id(project.id.into());
    app.set_force_intelligent(true);
    app.set_budget("300000".into());
    let _runtime_guard = runtime.enter();
    slint::spawn_local(async move {
        invoke_action(&ui, &ctx, "confirm", "adapt").await;
        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap();
        let log = std::fs::read_dir(directory.join("logs"))
            .unwrap()
            .map(Result::unwrap)
            .find(|file| {
                file.file_name()
                    .to_string_lossy()
                    .starts_with("adaptation-")
            })
            .unwrap();
        let text = std::fs::read_to_string(log.path()).unwrap();
        let events: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(events.iter().any(|row| {
            let event = &row["entry"];
            event["operation"] == "host-step-end" && event["passed"] == true
        }));
        assert!(events.iter().any(|row| {
            let event = &row["entry"];
            event["operation"] == "tool-end"
                && event["call"]["name"] == "test_adapter"
                && event["result"]["passed"] == true
        }));
        invoke_action(&ui, &ctx, "adapt-dialog", "").await;
        assert_eq!(ui.global::<App>().get_adaptation_objective(), 0);
        slint::quit_event_loop().unwrap();
    })
    .unwrap();
    slint::run_event_loop().unwrap();
}

#[test]
fn project_actions_keep_settings_selection_and_saved_edits_in_sync_across_tabs() {
    i_slint_backend_testing::init_integration_test_with_system_time();
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    std::fs::create_dir(&game).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let tools = ToolPaths::new(root.path().join("tools"));
    let host = runtime
        .block_on(Application::open(root.path().join("data"), &tools))
        .unwrap();
    let project = runtime.block_on(host.add_project(&game)).unwrap();
    let other_game = root.path().join("other-game");
    std::fs::create_dir(&other_game).unwrap();
    let other_project = runtime.block_on(host.add_project(&other_game)).unwrap();
    let units = (0..221)
        .map(|index| TranslationUnit {
            id: format!("line-{index:03}"),
            resource_path: if index < 120 { "story-a" } else { "story-b" }.into(),
            locator: index.to_string(),
            source_text: format!("Source line {index:03}"),
            context: "Local proofreading fixture".into(),
            speaker: (index == 1).then(|| "ミナ".into()),
            kind: "dialogue".into(),
            protected_tokens: None,
            shared_text_group: None,
        })
        .collect();
    write_json(
        &host
            .project_directory(&project.id)
            .unwrap()
            .join("extraction/native.json"),
        &StoredAnalysis {
            schema_version: 1,
            coverage_pending: false,
            format: "test".into(),
            source_directory: game,
            resource_files: vec!["story-a".into(), "story-b".into()],
            source_hashes: BTreeMap::new(),
            extraction: ExtractionResult {
                units,
                warnings: Vec::new(),
            },
            adapter: None,
            probe: None,
            fixed_output_encoding: None,
        },
    )
    .unwrap();

    let ui = MainWindow::new().unwrap();
    assert_eq!(ui.global::<App>().get_adaptation_objective(), 0);
    let ctx = Context {
        host: Arc::new(RwLock::new(host)),
        window: ui.as_weak(),
        session: Arc::new(Mutex::new(UiSession {
            requested_project: project.id.clone(),
            ..Default::default()
        })),
        catalog: Arc::new(Mutex::new(None)),
        generation: Arc::new(AtomicU64::new(0)),
        edit_generation: Arc::new(AtomicU64::new(0)),
        root_generation: Arc::new(AtomicU64::new(0)),
        log_generation: Arc::new(AtomicU64::new(0)),
        switching: Arc::new(AtomicBool::new(false)),
        active_actions: Arc::new(AtomicUsize::new(0)),
        runtime: runtime.handle().clone(),
        tools,
    };
    install_actions(&ui, &ctx);
    ui.global::<App>().on_task_api_for(|operation, summary| {
        crate::recognition_ui::task_api(&operation, &summary).into()
    });
    ui.global::<App>().set_project_id(project.id.clone().into());
    ui.global::<App>().set_page(0);
    ui.global::<App>().set_tab(1);

    let _runtime_guard = runtime.enter();
    slint::spawn_local(async move {
        let app = ui.global::<App>();
        let pending = crate::PendingGameAddition::start(&ui).unwrap();
        assert!(app.get_adding_game());
        for _ in 0..8 {
            app.invoke_action("browse".into(), "".into());
        }
        assert_eq!(ctx.active_actions.load(Ordering::Acquire), 0);
        drop(pending);
        wait_for_actions(&ui, &ctx, "game addition released").await;
        assert!(!app.get_adding_game());
        let pending = crate::PendingGameAddition::start(&ui).unwrap();
        let cancelled = async move {
            let _pending = pending;
            std::future::pending::<()>().await;
        };
        drop(cancelled);
        wait_for_actions(&ui, &ctx, "game addition cancelled before execution").await;
        assert!(!app.get_adding_game());
        invoke_action(&ui, &ctx, "texts", "0").await;
        assert_eq!(app.get_text_total(), 221);
        assert_eq!(app.get_texts().row_count(), 100);
        assert_eq!(
            app.get_texts().row_data(0).unwrap().metadata.as_str(),
            "对白 / 旁白"
        );
        assert_eq!(
            app.get_texts().row_data(1).unwrap().metadata.as_str(),
            "ミナ · 对白 / 旁白"
        );
        assert_eq!(
            app.get_editor_context().as_str(),
            "上一条：（本资源首条文本）\n\n下一条：Source line 001\n\n提取上下文：Local proofreading fixture"
        );
        assert_eq!(
            app.get_editor_validation().as_str(),
            "尚未翻译，可输入译文或使用翻译功能。"
        );
        ui.show().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(1420, 900));

        // Slint exposes the live widget tree when compiled with SLINT_EMIT_DEBUG_INFO.
        if option_env!("SLINT_EMIT_DEBUG_INFO").is_some() {
            let first_checkbox = || {
                i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, "选择原文 Source line 000")
                    .next().expect("first text checkbox")
            };
            first_checkbox().invoke_accessible_default_action();
            wait_for_actions(&ui, &ctx, "check first text").await;
            assert_eq!(app.get_selected_texts(), 1);
            assert_eq!(first_checkbox().accessible_checked(), Some(true));
            invoke_action(&ui, &ctx, "select-clear", "").await;
            assert_eq!(first_checkbox().accessible_checked(), Some(false));
            first_checkbox().invoke_accessible_default_action();
            wait_for_actions(&ui, &ctx, "reselect first text").await;
            first_checkbox().invoke_accessible_default_action();
            wait_for_actions(&ui, &ctx, "uncheck first text").await;
            assert_eq!(first_checkbox().accessible_checked(), Some(false));
            assert_eq!(app.get_selected_texts(), 0);
            assert!(ctx.app().await.load_text_selection(&project.id).await.unwrap().is_empty());
        }

        app.set_text_query("STORY-A".into());
        invoke_action(&ui, &ctx, "texts", "0").await;
        assert_eq!(app.get_text_total(), 120);
        invoke_action(&ui, &ctx, "texts", "next").await;
        assert_eq!((app.get_offset(), app.get_texts().row_count()), (100, 20));
        assert_eq!(app.get_texts().row_data(0).unwrap().id.as_str(), "line-100");
        assert_eq!(app.get_texts().row_data(19).unwrap().id.as_str(), "line-119");
        invoke_action(&ui, &ctx, "texts", "previous").await;
        assert_eq!(app.get_texts().row_data(0).unwrap().id.as_str(), "line-000");
        app.set_text_query("".into());
        invoke_action(&ui, &ctx, "texts", "0").await;

        invoke_action(&ui, &ctx, "select-page", "").await;
        assert_eq!(app.get_selected_texts(), 100);
        assert!(app.get_texts().iter().all(|row| row.selected));

        app.set_error("缺少字形 U+C9C1".into());
        app.set_task_message(app.get_error());
        crate::events::set_patch_failure_units(&app, &["line-137".into(), "line-219".into()]);
        app.set_tab(project_tab::PATCH);
        app.invoke_locate_patch_failure();
        app.set_error("".into());
        wait_for_actions(&ui, &ctx, "locate affected translations").await;
        assert_eq!(app.get_tab(), project_tab::WORKBENCH);
        assert_eq!(app.get_text_total(), 2);
        assert_eq!(app.get_editor_id().as_str(), "line-137");
        assert_eq!(app.get_texts().row_data(1).unwrap().id.as_str(), "line-219");
        assert_eq!(app.get_selected_texts(), 100);
        crate::events::set_patch_failure_units(&app, &[]);
        wait_for_actions(&ui, &ctx, "clear obsolete build error").await;
        assert!(!app.get_only_patch_failure());
        assert_eq!(app.get_text_total(), 221);

        invoke_action(&ui, &ctx, "texts", "next").await;
        assert_eq!(app.get_offset(), 100);
        assert!(app.get_texts().iter().all(|row| !row.selected));
        invoke_action(&ui, &ctx, "select-text", "line-100").await;
        invoke_action(&ui, &ctx, "select-text", "line-100").await;
        assert_eq!(app.get_selected_texts(), 101);
        assert!(app.get_texts().row_data(0).unwrap().selected);
        assert!(app.get_texts().iter().skip(1).all(|row| !row.selected));
        invoke_action(&ui, &ctx, "texts", "previous").await;
        assert_eq!(app.get_selected_texts(), 101);
        assert!(app.get_texts().iter().all(|row| row.selected));

        let resource = app
            .get_resources()
            .iter()
            .position(|resource| resource.as_str() == "story-b")
            .unwrap();
        app.set_resource_filter(resource as i32);
        invoke_action(&ui, &ctx, "texts", "0").await;
        assert_eq!(app.get_text_total(), 101);
        assert!(app.get_texts().iter().all(|row| !row.selected));
        invoke_action(&ui, &ctx, "select-matching", "").await;
        assert_eq!(app.get_selected_texts(), 202);
        assert!(app.get_texts().iter().all(|row| row.selected));
        invoke_action(&ui, &ctx, "texts", "next").await;
        assert_eq!(app.get_offset(), 100);
        let last = app.get_texts().row_data(0).unwrap();
        assert_eq!(last.id.as_str(), "line-220");
        assert!(last.selected);
        let persisted = ctx
            .app()
            .await
            .load_text_selection(&project.id)
            .await
            .unwrap();
        assert_eq!(persisted.len(), 202);
        assert!(persisted.iter().any(|id| id == "line-000"));
        assert!(persisted.iter().any(|id| id == "line-100"));
        assert!(persisted.iter().any(|id| id == "line-220"));
        assert!(!persisted.iter().any(|id| id == "line-101"));

        app.set_only_selected(true);
        invoke_action(&ui, &ctx, "texts", "0").await;
        assert_eq!(app.get_text_total(), 101);
        assert!(app.get_texts().iter().all(|row| row.selected));
        invoke_action(&ui, &ctx, "select-clear", "").await;
        assert_eq!(app.get_selected_texts(), 0);
        assert!(ctx.app().await.load_text_selection(&project.id).await.unwrap().is_empty());
        assert!(!app.get_only_selected());
        assert_eq!(app.get_resource_filter(), resource as i32);
        assert_eq!(app.get_text_total(), 101);
        assert!(app.get_texts().iter().all(|row| !row.selected));
        assert_eq!(app.get_offset(), 0);

        app.set_resource_filter(0);
        invoke_action(&ui, &ctx, "texts", "0").await;
        invoke_action(&ui, &ctx, "select-page", "").await;
        app.set_only_selected(true);
        invoke_action(&ui, &ctx, "texts", "0").await;
        invoke_action(&ui, &ctx, "deselect-text", "line-000").await;
        assert_eq!(app.get_selected_texts(), 99);
        assert_eq!(app.get_text_total(), 99);
        assert_eq!(app.get_texts().row_count(), 99);
        assert!(
            app.get_texts()
                .iter()
                .all(|row| row.selected && row.id.as_str() != "line-000")
        );
        invoke_action(&ui, &ctx, "select-clear", "").await;
        assert!(!app.get_only_selected());
        assert_eq!(app.get_text_total(), 221);

        invoke_action(&ui, &ctx, "texts", "0").await;
        invoke_action(&ui, &ctx, "edit-text", "line-099").await;
        assert_eq!(app.get_editor_id().as_str(), "line-099");
        app.set_editor_text("保存后切换到下一页".into());
        app.set_editor_dirty(true);
        app.invoke_action("edit-changed".into(), "".into());
        app.invoke_action("editor-step".into(), "1".into());
        // A previous save can finish while the next-page editor is being loaded.
        ctx.refresh_texts(&project.id);
        wait_for_actions(&ui, &ctx, "editor-step with background refresh").await;
        assert_eq!(app.get_editor_id().as_str(), "line-100");
        assert_eq!(app.get_editor_source().as_str(), "Source line 100");
        assert_eq!(app.get_offset(), 100);
        assert_eq!(app.get_texts().row_data(0).unwrap().id.as_str(), "line-100");
        assert!(!app.get_editor_dirty());

        invoke_action(&ui, &ctx, "editor-step", "-1").await;
        assert_eq!(app.get_offset(), 0);
        assert_eq!(app.get_editor_id().as_str(), "line-099");
        assert_eq!(app.get_editor_text().as_str(), "保存后切换到下一页");
        assert_eq!(
            app.get_texts().row_data(99).unwrap().translation.as_str(),
            "保存后切换到下一页"
        );
        app.set_editor_text("确认校对后切换到下一页".into());
        app.set_editor_dirty(true);
        invoke_action(&ui, &ctx, "review-next", "").await;
        assert_eq!(app.get_offset(), 100);
        assert_eq!(app.get_editor_id().as_str(), "line-100");
        assert!(!app.get_editor_dirty());
        let reviewed = ctx
            .app()
            .await
            .workbench_row(&project.id, "line-099")
            .await
            .unwrap();
        assert!(reviewed.reviewed);
        assert_eq!(reviewed.text.as_deref(), Some("确认校对后切换到下一页"));

        invoke_action(&ui, &ctx, "editor-step", "-1").await;
        assert_eq!(app.get_offset(), 0);
        assert_eq!(app.get_editor_id().as_str(), "line-099");
        assert!(app.get_editor_reviewed());
        assert_eq!(app.get_editor_text().as_str(), "确认校对后切换到下一页");
        let row = app.get_texts().row_data(99).unwrap();
        assert_eq!(row.translation.as_str(), "确认校对后切换到下一页");
        assert!(row.reviewed);
        assert_eq!(row.origin, 2);
        assert_eq!(app.get_editor_origin(), 2);
        assert!(!app.get_editor_invalid());

        for (filter, total) in [(8, 0), (9, 1), (10, 0)] {
            app.set_status_filter(filter);
            invoke_action(&ui, &ctx, "texts", "0").await;
            assert_eq!(app.get_text_total(), total);
        }
        app.set_status_filter(0);
        invoke_action(&ui, &ctx, "texts", "0").await;
        invoke_action(&ui, &ctx, "edit-text", "line-099").await;

        // Saving an unchanged reviewed text must not revoke its review.
        invoke_action(&ui, &ctx, "save-edit", "").await;
        assert!(app.get_editor_reviewed());
        invoke_action(&ui, &ctx, "unreview", "").await;
        app.set_status_filter(2);
        invoke_action(&ui, &ctx, "texts", "0").await;
        assert_eq!(app.get_text_total(), 1);
        assert_eq!(app.get_editor_id().as_str(), "line-099");
        invoke_action(&ui, &ctx, "review-next", "").await;
        assert_eq!(app.get_text_total(), 0);
        assert!(app.get_editor_id().is_empty());
        assert!(app.get_editor_text().is_empty());
        assert!(app.get_editor_status().is_empty());
        assert!(!app.get_editor_reviewed());

        // Returning to a previous filter may restore an editor only from that result set.
        app.set_status_filter(0);
        app.set_text_query("line 100".into());
        invoke_action(&ui, &ctx, "texts", "0").await;
        assert_eq!(app.get_text_total(), 1);
        assert_eq!(app.get_editor_id().as_str(), "line-100");
        app.set_editor_text("切换筛选前保存".into());
        app.set_editor_dirty(true);
        app.invoke_action("edit-changed".into(), "".into());
        app.set_text_query("no matching text".into());
        invoke_action(&ui, &ctx, "texts", "0").await;
        assert_eq!(app.get_text_total(), 0);
        assert!(app.get_editor_id().is_empty());
        assert_eq!(
            ctx.app()
                .await
                .workbench_row(&project.id, "line-100")
                .await
                .unwrap()
                .text
                .as_deref(),
            Some("切换筛选前保存")
        );
        assert!(
            ctx.app()
                .await
                .load_text_selection(&project.id)
                .await
                .unwrap()
                .is_empty()
        );

        // Jumping to context clears every search/filter condition, flushes edits, and lands on the item's page.
        invoke_action(&ui, &ctx, "select-text", "line-137").await;
        invoke_action(&ui, &ctx, "select-text", "line-145").await;
        crate::events::set_patch_failure_units(&app, &["line-137".into(), "line-145".into()]);
        let story_b = app
            .get_resources()
            .iter()
            .position(|resource| resource.as_str() == "story-b")
            .unwrap() as i32;
        app.set_text_query("Source line 1".into());
        app.set_resource_filter(story_b);
        app.set_kind_filter(1);
        app.set_status_filter(1);
        app.set_only_selected(true);
        app.set_only_patch_failure(true);
        invoke_action(&ui, &ctx, "texts", "0").await;
        assert_eq!(app.get_text_total(), 2);
        assert_eq!(app.get_editor_id().as_str(), "line-137");
        app.set_editor_text("跳转前自动保存的译文".into());
        app.set_editor_dirty(true);
        invoke_action(&ui, &ctx, "locate-context", "line-145").await;
        assert_eq!(app.get_text_query().as_str(), "");
        assert_eq!(app.get_resource_filter(), 0);
        assert_eq!(app.get_kind_filter(), 0);
        assert_eq!(app.get_status_filter(), 0);
        assert!(!app.get_only_selected());
        assert!(!app.get_only_patch_failure());
        assert_eq!(app.get_text_total(), 221);
        assert_eq!(app.get_offset(), 100);
        assert_eq!(app.get_texts().row_count(), 100);
        assert_eq!(app.get_editor_id().as_str(), "line-145");
        assert_eq!(app.get_editor_source().as_str(), "Source line 145");
        assert_eq!(
            app.get_texts().row_data(37).unwrap().translation.as_str(),
            "跳转前自动保存的译文"
        );
        let row_height = app.get_text_row_height();
        let expected_mid_scroll = -((45 - 2) as f32 * row_height);
        assert!(
            (app.get_text_scroll_y() - expected_mid_scroll).abs() < 1.0,
            "expected scroll near {expected_mid_scroll}, got {}",
            app.get_text_scroll_y()
        );

        app.set_text_query("line 001".into());
        invoke_action(&ui, &ctx, "texts", "0").await;
        assert_eq!(app.get_text_total(), 1);
        assert_eq!(app.get_editor_id().as_str(), "line-001");
        invoke_action(&ui, &ctx, "locate-context", "").await;
        assert_eq!(app.get_text_query().as_str(), "");
        assert_eq!(app.get_offset(), 0);
        assert_eq!(app.get_editor_id().as_str(), "line-001");
        assert_eq!(app.get_text_scroll_y(), 0.0);

        app.set_text_query("line 220".into());
        invoke_action(&ui, &ctx, "texts", "0").await;
        assert_eq!(app.get_text_total(), 1);
        invoke_action(&ui, &ctx, "locate-context", "line-220").await;
        assert_eq!(app.get_offset(), 200);
        assert_eq!(app.get_texts().row_count(), 21);
        assert_eq!(app.get_editor_id().as_str(), "line-220");
        let viewport = app.get_text_list_viewport_height();
        assert!(viewport > 0.0, "expected laid out viewport height");
        let max_scroll = ((21.0 * row_height) - viewport).max(0.0);
        let expected_last_scroll = -((18.0 * row_height).min(max_scroll));
        assert!(
            (app.get_text_scroll_y() - expected_last_scroll).abs() < 1.0,
            "expected scroll near {expected_last_scroll} (viewport={viewport}), got {}",
            app.get_text_scroll_y()
        );
        crate::events::set_patch_failure_units(&app, &[]);
        invoke_action(&ui, &ctx, "select-clear", "").await;

        let directory = ctx.app().await.project_directory(&project.id).unwrap();
        write_json(
            &directory.join("rust-task.json"),
            &serde_json::json!({
                "projectId": project.id, "operation": "recognize",
                "running": false, "succeeded": true, "message": "识别完成"
            }),
        )
        .unwrap();
        invoke_action(&ui, &ctx, "adapt-dialog", "").await;
        assert_eq!(app.get_modal().as_str(), "adapt");
        assert_eq!(app.get_adaptation_objective(), 1);
        app.invoke_select_adaptation_objective(1);
        app.set_instruction("人物名换行异常".into());
        app.invoke_select_adaptation_objective(1);
        assert_eq!(app.get_instruction(), "人物名换行异常");
        app.invoke_select_adaptation_objective(2);
        assert!(app.get_instruction().is_empty());
        app.set_instruction("先处理当前项目的序章".into());
        app.set_modal("".into());

        app.set_text_query("line 100".into());
        invoke_action(&ui, &ctx, "texts", "0").await;
        app.set_editor_text("离开项目前保存".into());
        app.set_editor_dirty(true);
        app.invoke_action("edit-changed".into(), "".into());
        invoke_action(&ui, &ctx, "project", &other_project.id).await;
        ctx.refresh_texts(&project.id);
        wait_for_actions(&ui, &ctx, "previous project refresh").await;
        assert_eq!(app.get_project_id().as_str(), other_project.id);
        assert!(app.get_instruction().is_empty());
        assert_eq!(
            app.get_project_files_path().as_str(),
            ctx.app()
                .await
                .project_directory(&other_project.id)
                .unwrap()
                .to_string_lossy()
        );
        invoke_action(&ui, &ctx, "adapt-dialog", "").await;
        assert_eq!(app.get_modal().as_str(), "adapt");
        assert_eq!(app.get_adaptation_objective(), 0);
        app.set_modal("".into());
        assert_eq!(app.get_texts().row_count(), 0);
        assert_eq!(app.get_selected_texts(), 0);
        assert!(app.get_editor_id().is_empty());
        assert!(app.get_editor_text().is_empty());
        assert!(app.get_editor_status().is_empty());
        assert_eq!(app.get_terms().row_count(), 0);
        assert_eq!(
            ctx.app()
                .await
                .workbench_row(&project.id, "line-100")
                .await
                .unwrap()
                .text
                .as_deref(),
            Some("离开项目前保存")
        );

        let host = ctx.app().await;
        for (id, protocol, concurrency) in [
            ("first", "ChatCompletions", 2),
            ("second", "Responses", 3),
            ("third", "ChatCompletions", 4),
        ] {
            host.save_api_profile(
                ApiProfile {
                    id: id.into(),
                    name: id.into(),
                    model: format!("{id}-model"),
                    endpoint: "http://127.0.0.1:1/v1".into(),
                    protocol: protocol.into(),
                    max_concurrency: Some(concurrency),
                    ..Default::default()
                },
                Some(String::new()),
                true,
            )
            .await
            .unwrap();
        }
        host.save_project_settings(
            &other_project.id,
            serde_json::json!({"translationProfileId": "second", "terminology": {"Alice": "爱丽丝"}}),
        )
        .await
        .unwrap();
        invoke_action(&ui, &ctx, "tab", "3").await;
        assert!(app.get_terminology_is_object());
        assert!(app.get_terminology().contains("爱丽丝"));
        app.set_batch_size(12);
        invoke_action(&ui, &ctx, "save-project-settings", "").await;
        assert_eq!(
            host.open_project(&other_project.id).await.unwrap().settings["terminology"],
            serde_json::json!({"Alice": "爱丽丝"})
        );
        assert_eq!(app.get_primary_chain().row_count(), 1);
        assert_eq!(app.get_primary_chain().row_data(0).unwrap().id, "second");
        assert_eq!(app.get_fallback_chain().row_count(), 0);
        assert!(
            app.get_task_api_summary()
                .contains("翻译 API：second（second-model · Responses）")
        );
        let providers = host.translation_providers(&other_project.id).await.unwrap();
        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0].display_name(), "second");
        assert!(!app.get_translation_api_inherited());
        assert_eq!(app.get_primary_concurrency(), 3);
        assert_eq!(app.get_available_translation_apis().row_count(), 2);
        assert_eq!(app.get_available_translation_apis().row_data(0).unwrap().id, "first");
        app.set_candidate_api_index(0);
        invoke_action(&ui, &ctx, "chain-add-fallback", "").await;
        assert_eq!(app.get_fallback_chain().row_data(0).unwrap().id, "first");
        assert_eq!(app.get_available_translation_apis().row_data(0).unwrap().id, "third");
        invoke_action(&ui, &ctx, "chain-add-fallback", "").await;
        assert_eq!(app.get_fallback_chain().row_count(), 2);
        app.set_chain_index(2);
        invoke_action(&ui, &ctx, "chain-up", "").await;
        assert_eq!(app.get_fallback_chain().row_data(0).unwrap().id, "third");
        assert_eq!(app.get_chain_index(), 1);
        invoke_action(&ui, &ctx, "chain-down", "").await;
        assert_eq!(app.get_fallback_chain().row_data(0).unwrap().id, "first");
        assert_eq!(app.get_chain_index(), 2);
        invoke_action(&ui, &ctx, "chain-promote", "").await;
        assert_eq!(app.get_primary_chain().row_count(), 2);
        assert_eq!(app.get_primary_chain().row_data(1).unwrap().id, "third");
        assert_eq!(app.get_primary_concurrency(), 7);
        assert_eq!(
            host.open_project(&other_project.id).await.unwrap().settings["translationPrimaryProfileCount"],
            2,
        );
        invoke_action(&ui, &ctx, "chain-demote", "").await;
        assert_eq!(app.get_primary_chain().row_count(), 1);
        assert_eq!(app.get_fallback_chain().row_data(1).unwrap().id, "third");
        app.set_chain_index(0);
        invoke_action(&ui, &ctx, "chain-remove", "").await;
        assert_eq!(app.get_primary_chain().row_data(0).unwrap().id, "first");
        assert_eq!(app.get_fallback_chain().row_data(0).unwrap().id, "third");
        invoke_action(&ui, &ctx, "chain-inherit", "").await;
        assert!(app.get_translation_api_inherited());
        assert_eq!(app.get_primary_chain().row_data(0).unwrap().id, "first");
        assert_eq!(app.get_fallback_chain().row_count(), 0);
        assert_eq!(host.open_project(&other_project.id).await.unwrap().settings["translationPrimaryProfileCount"], serde_json::Value::Null);
        invoke_action(&ui, &ctx, "navigate", "apis").await;
        assert_eq!(app.get_available_translation_apis().row_data(0).unwrap().id, "second");
        app.set_candidate_api_index(0);
        invoke_action(&ui, &ctx, "chain-add-primary", "").await;
        assert_eq!(app.get_primary_chain().row_count(), 2);
        assert_eq!(app.get_primary_concurrency(), 5);
        invoke_action(&ui, &ctx, "chain-add-fallback", "").await;
        assert_eq!(app.get_fallback_chain().row_data(0).unwrap().id, "third");
        invoke_action(&ui, &ctx, "tab", "3").await;
        assert!(app.get_translation_api_inherited());
        assert_eq!(app.get_primary_chain().row_count(), 2);
        assert_eq!(app.get_fallback_chain().row_data(0).unwrap().id, "third");
        invoke_action(&ui, &ctx, "navigate", "apis").await;
        app.set_chain_index(2);
        invoke_action(&ui, &ctx, "chain-remove", "").await;
        app.set_chain_index(1);
        invoke_action(&ui, &ctx, "chain-remove", "").await;
        assert_eq!(app.get_primary_chain().row_count(), 1);
        assert_eq!(app.get_fallback_chain().row_count(), 0);
        host.save_project_settings(
            &other_project.id,
            serde_json::json!({"translationProfileId": "second"}),
        ).await.unwrap();
        invoke_action(&ui, &ctx, "tab", "3").await;
        app.set_task_operation("adapt".into());
        app.set_task_api_summary(
            host.task_api_summary(&other_project.id)
                .await
                .unwrap()
                .into(),
        );
        for (index, id, protocol) in [(1, "second", "Responses"), (0, "first", "ChatCompletions")] {
            invoke_action(&ui, &ctx, "tab", "3").await;
            app.set_analysis_index(index);
            invoke_action(&ui, &ctx, "analysis-api", "").await;
            invoke_action(&ui, &ctx, "tab", "0").await;
            let (provider, _) = host.analysis_provider(&other_project.id).await.unwrap();
            assert_eq!(provider.model(), format!("{id}-model"));
            assert_eq!(provider.display_name(), id);
            assert_eq!(
                app.get_task_api().as_str(),
                format!("{id}（{} · {protocol}）", provider.model())
            );
            assert_eq!(
                host.settings()
                    .await
                    .unwrap()
                    .api_configuration
                    .analysis_profile_id
                    .as_deref(),
                Some("first")
            );
            assert_eq!(app.get_loaded_analysis_index(), index);
        }

        invoke_action(&ui, &ctx, "navigate", "apis").await;
        crate::settings_ui::refresh(&ctx, Some(&other_project.id)).await.unwrap();
        wait_for_actions(&ui, &ctx, "late project settings").await;
        assert_eq!(app.get_repair_api_names().row_data(0).unwrap(), "跟随识别 API");
        assert_eq!(app.get_repair_index(), 0);
        app.set_repair_index(2);
        invoke_action(&ui, &ctx, "repair-api", "").await;
        assert_eq!(host.settings().await.unwrap().api_configuration.repair_profile_id.as_deref(), Some("second"));
        invoke_action(&ui, &ctx, "tab", "3").await;
        assert_eq!(app.get_repair_api_names().row_data(0).unwrap(), "使用全局配置");
        assert_eq!(app.get_repair_index(), 0);
        app.set_repair_index(3);
        invoke_action(&ui, &ctx, "repair-api", "").await;
        assert_eq!(host.open_project(&other_project.id).await.unwrap().settings["repairProfileId"], "third");
        app.set_repair_index(0);
        invoke_action(&ui, &ctx, "repair-api", "").await;
        assert_eq!(host.open_project(&other_project.id).await.unwrap().settings["repairProfileId"], serde_json::Value::Null);
        assert_eq!(host.settings().await.unwrap().api_configuration.repair_profile_id.as_deref(), Some("second"));
        invoke_action(&ui, &ctx, "navigate", "apis").await;
        app.set_repair_index(0);
        invoke_action(&ui, &ctx, "repair-api", "").await;
        assert!(host.settings().await.unwrap().api_configuration.repair_profile_id.is_none());

        let directory = host.data_directory().join("metrics");
        std::fs::create_dir_all(&directory).unwrap();
        let records = [
            ("Profile A", "high", "adapt", 100, 80, "2026-11-11T04:00:00Z"),
            ("Profile B", "low", "translate", 1000, 900, "2026-11-12T04:00:00Z"),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, (profile, reasoning, task, input, cached, started))| {
            serde_json::json!({
                "id": format!("metrics-{index}"), "projectId": project.id, "projectName": "Metrics fixture",
                "softwareVersion": "0.1.0", "buildGitHash": format!("build-{index}"), "model": "shared-model", "profileName": profile,
                "reasoningEffort": if task == "translate" { serde_json::Value::Null } else { serde_json::json!(reasoning) },
                "task": task, "mode": "new", "status": "completed", "startedAt": started, "endedAt": started, "elapsedMs": 60000,
                "api": {"requests":1,"usageRequests":1,"cacheRequests":1,"inputTokens":input,"outputTokens":20,"cachedTokens":cached,"cacheInputTokens":input,"apiMs":50000}
            })
            .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n");
        std::fs::write(directory.join("runs-202611.jsonl"), records).unwrap();
        invoke_action(&ui, &ctx, "navigate", "metrics").await;
        assert_eq!(app.get_page(), 5);
        assert_eq!(app.get_metrics_total_value().as_str(), "1.14K");
        assert_eq!(app.get_metrics_uncached_value().as_str(), "120");
        assert_eq!(app.get_metrics_cached_value().as_str(), "980");
        assert_eq!(app.get_metrics_output_value().as_str(), "40");
        assert!(app.get_metrics_notice().is_empty());
        // Breakdown by model is sorted descending by total tokens.
        app.set_metrics_dimension(1);
        app.set_metrics_measure(0);
        invoke_action(&ui, &ctx, "metrics", "refresh").await;
        assert_eq!(app.get_metric_groups().row_count(), 2);
        assert_eq!(
            app.get_metric_groups().row_data(0).unwrap().label.as_str(),
            "Profile B / shared-model / 默认"
        );
        // Daily trend tab renders chronological points and supports dedicated output mode.
        app.set_metrics_tab(1);
        invoke_action(&ui, &ctx, "metrics", "refresh").await;
        assert_eq!(app.get_token_points().row_count(), 2);
        assert_eq!(app.get_token_segments().row_count(), 3);
        app.set_token_chart_mode(2);
        invoke_action(&ui, &ctx, "metrics", "refresh").await;
        assert_eq!(app.get_token_segments().row_count(), 1);
        // Searchable model filter narrows options by keyword and narrows summary & trend cleanly.
        app.invoke_search_metrics_models("profile b".into());
        assert_eq!(app.get_metrics_model_options().row_count(), 1);
        let model_option = app
            .get_metrics_model_options()
            .row_data(0)
            .unwrap();
        assert_eq!(
            model_option.label.as_str(),
            "Profile B / shared-model / 默认"
        );
        app.set_metrics_model_key(model_option.key);
        app.set_metrics_model_label(model_option.label);
        invoke_action(&ui, &ctx, "metrics", "refresh").await;
        assert_eq!(app.get_token_points().row_count(), 1);
        assert_eq!(app.get_token_segments().row_count(), 0);
        assert_eq!(app.get_metrics_total_value().as_str(), "1.02K");
        // Custom date validation and filtering.
        app.set_metrics_date_range(4);
        app.set_metrics_from("invalid date".into());
        invoke_action(&ui, &ctx, "metrics", "refresh").await;
        assert!(!app.get_metrics_error().is_empty());
        assert_eq!(app.get_metric_groups().row_count(), 0);
        assert_eq!(app.get_token_points().row_count(), 0);
        app.set_metrics_from("2026-11-13".into());
        invoke_action(&ui, &ctx, "metrics", "refresh").await;
        assert!(app.get_metrics_error().is_empty());
        assert_eq!(app.get_metrics_total(), 0);
        // Execution records tab lists runs with task badges and open-project availability.
        app.set_metrics_date_range(0);
        app.set_metrics_model_key("".into());
        app.set_metrics_model_label("全部模型".into());
        app.set_metrics_tab(2);
        invoke_action(&ui, &ctx, "metrics", "refresh").await;
        assert_eq!(app.get_consumption_rows().row_count(), 2);
        assert_eq!(
            app.get_consumption_rows().row_data(0).unwrap().task_label.as_str(),
            "文本翻译"
        );
        assert!(app.get_consumption_rows().row_data(0).unwrap().can_open);

        let pending = crate::settings_ui::PendingApiTest::start(&ctx, &ui).unwrap();
        assert!(app.get_api_testing());
        for _ in 0..8 { app.invoke_action("api-test".into(),"analysis".into()); }
        assert_eq!(ctx.active_actions.load(Ordering::Acquire),0);
        crate::settings_ui::cancel_api_test(&ctx);
        assert!(ctx.session.lock().unwrap().api_test.as_ref().unwrap().is_cancelled());
        drop(pending);
        wait_for_actions(&ui,&ctx,"API test released").await;
        assert!(!app.get_api_testing());
        let settings_before = host.settings().await.unwrap().api_configuration.profiles.len();
        invoke_action(&ui, &ctx, "tab", "0").await;
        assert_eq!((app.get_page(), app.get_tab()), (0, 0));
        invoke_action(&ui,&ctx,"navigate","apis").await;
        invoke_action(&ui,&ctx,"api-add","").await;
        app.set_api_name("Unsaved fixture".into());
        app.set_api_endpoint("invalid endpoint".into());
        app.set_api_model("fixture".into());
        invoke_action(&ui,&ctx,"api-test","translation").await;
        assert_eq!(app.get_modal(),"api");
        assert!(app.get_api_test_failed());
        assert!(app.get_api_test_result().contains("API 地址"));
        assert!(!app.get_api_testing());
        assert_eq!(host.settings().await.unwrap().api_configuration.profiles.len(),settings_before);

        app.set_modal("".into());
        let mut source = host.settings().await.unwrap().api_configuration.profiles[1].clone();
        source.translation_format = "PlainText".into();
        source.analysis_reasoning_effort = Some("custom".into());
        source.analysis_max_output_tokens = Some(8192);
        source.extra.insert("providerOption".into(), serde_json::json!(42));
        host.save_api_profile(source.clone(), Some("session-fixture".into()), false).await.unwrap();
        invoke_action(&ui, &ctx, "api-copy", &source.id).await;
        assert_eq!(app.get_api_name(), "second（副本）");
        assert_eq!(app.get_api_key(), "session-fixture");
        assert!(!app.get_api_remember_key());
        assert_eq!(host.settings().await.unwrap().api_configuration.profiles.len(), settings_before);
        app.set_api_model("another-model".into());
        invoke_action(&ui, &ctx, "confirm", "api").await;
        let config = host.settings().await.unwrap().api_configuration;
        let copy = config.profiles.last().unwrap();
        assert_eq!(copy.id, app.get_api_id().as_str());
        assert_ne!(copy.id, source.id);
        assert_eq!(copy.model, "another-model");
        assert_eq!(config.profiles[1].model, source.model);
        assert_eq!(copy.endpoint, source.endpoint);
        assert_eq!(copy.protocol, source.protocol);
        assert_eq!(copy.analysis_reasoning_effort, source.analysis_reasoning_effort);
        assert_eq!(copy.analysis_max_output_tokens, source.analysis_max_output_tokens);
        assert_eq!(copy.translation_format, source.translation_format);
        assert_eq!(copy.extra, source.extra);
        assert_eq!(host.decrypt_key(copy).await.unwrap(), "session-fixture");
        assert!(copy.requires_session_key && copy.encrypted_api_key.is_none());
        invoke_action(&ui, &ctx, "api-copy", &source.id).await;
        assert_eq!(app.get_api_name(), "second（副本 2）");
        app.set_modal("".into());
        let mut unreadable = source.clone();
        unreadable.id = "unreadable-key".into();
        unreadable.name = "Unreadable key".into();
        unreadable.encrypted_api_key = Some("fixture-invalid-ciphertext".into());
        unreadable.requires_session_key = false;
        host.save_api_profile(unreadable.clone(), None, true).await.unwrap();
        app.invoke_action("api-edit".into(), unreadable.id.as_str().into());
        tokio::time::timeout(Duration::from_secs(5), async {
            while app.get_modal() != "api" {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }).await.unwrap();
        assert!(!app.get_error().is_empty());
        assert!(app.get_api_key().is_empty());
        app.set_api_name("Renamed".into());
        invoke_action(&ui, &ctx, "confirm", "api").await;
        let saved = host.settings().await.unwrap().api_configuration.profiles.into_iter()
            .find(|profile| profile.id == unreadable.id).unwrap();
        assert_eq!(saved.name, "Renamed");
        assert_eq!(saved.encrypted_api_key, unreadable.encrypted_api_key);
        invoke_action(&ui, &ctx, "project", &project.id).await;
        assert_eq!(
            app.get_project_files_path().as_str(),
            host.project_directory(&project.id).unwrap().to_string_lossy()
        );
        let game_directory = host.open_project(&project.id).await.unwrap().game_directory;
        let project_dir = host.project_directory(&project.id).unwrap();
        let patch = project_dir.join("patches/trial");
        std::fs::create_dir_all(patch.join("files")).unwrap();
        std::fs::write(patch.join("files/dialogue.txt"), "补丁中的试译").unwrap();
        gamel10n_core::patching::build_manifest(&patch, &BTreeMap::new()).unwrap();
        write_json(
            &project_dir.join("latest-result.json"),
            &serde_json::json!({"patchDirectory":"patches/trial","isTrial":true,"translatedUnits":1,"totalUnits":221,"validation":{"passed":true}}),
        ).unwrap();
        invoke_action(&ui, &ctx, "refresh-project", "").await;
        invoke_action(&ui, &ctx, "tab", "1").await;
        assert!(app.get_can_install_patch());
        assert_eq!(app.get_selected_texts(), 0);
        let editor_id = app.get_editor_id();
        app.set_editor_text("试译生成后的新修改".into());
        app.set_editor_dirty(true);
        app.invoke_action("edit-changed".into(), "".into());
        app.set_modal("install".into());
        invoke_action(&ui, &ctx, "confirm", "install").await;
        assert_eq!(app.get_modal(), "");
        assert_eq!(app.get_tab(), 1);
        assert_eq!(std::fs::read_to_string(game_directory.join("dialogue.txt")).unwrap(), "补丁中的试译");
        assert_eq!(host.workbench_row(&project.id, &editor_id).await.unwrap().text.as_deref(), Some("试译生成后的新修改"));

        std::fs::write(project_dir.join("translation-scope.json"), b"incomplete JSON").unwrap();
        invoke_action(&ui, &ctx, "select-text", editor_id.as_str()).await;
        invoke_action(&ui, &ctx, "translate", "selected").await;
        let scope = host.translation_scope(&project.id).await.unwrap().unwrap();
        assert!(scope.completed);
        assert_eq!(scope.unit_ids, Some(vec![editor_id.to_string()]));

        let executable = if cfg!(windows) { "game.exe" } else { "game" };
        #[cfg(windows)]
        {
            std::fs::write(game_directory.join(executable), "launch fixture").unwrap();
            std::fs::write(game_directory.join("Config.exe"), "configuration fixture").unwrap();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = game_directory.join(executable);
            std::fs::write(&path, "#!/bin/sh\n: > game-launched\n").unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        invoke_action(&ui, &ctx, "launch-settings", "").await;
        assert_eq!(app.get_modal(), "launch");
        assert_eq!(app.get_launch_candidates().row_count(), if cfg!(windows) { 2 } else { 1 });
        assert_eq!(app.get_launch_executable(), executable);
        assert!(app.get_launch_can_run());
        #[cfg(unix)]
        {
            invoke_action(&ui, &ctx, "launch-game", "").await;
            tokio::time::timeout(Duration::from_secs(5), async {
                while !game_directory.join("game-launched").is_file() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }).await.unwrap();
        }
        app.set_launch_arguments("--name \"空格 参数\" \"\"".into());
        invoke_action(&ui, &ctx, "confirm", "launch").await;
        assert_eq!(app.get_modal(), "");
        assert_eq!(host.launch_view(&project.id).await.unwrap().configuration.unwrap().arguments, "--name \"空格 参数\" \"\"");
        #[cfg(windows)]
        {
            let leproc = root.path().join("LEProc.exe");
            std::fs::write(&leproc, "launcher fixture").unwrap();
            invoke_action(&ui, &ctx, "navigate", "settings").await;
            app.set_locale_emulator_path(leproc.display().to_string().into());
            app.set_default_launch_method(1);
            invoke_action(&ui, &ctx, "save-application", "").await;
            invoke_action(&ui, &ctx, "tab", "3").await;
            assert_eq!(app.get_project_launch_method(), 0);
            assert!(app.get_launch_summary().contains("Locale Emulator"));
            invoke_action(&ui, &ctx, "project-launch-method", "1").await;
            assert!(app.get_launch_summary().contains("直接启动"));
            invoke_action(&ui, &ctx, "project-launch-method", "0").await;
            assert!(app.get_launch_summary().contains("Locale Emulator"));
        }
        invoke_action(&ui, &ctx, "launch-settings", "").await;
        app.set_launch_executable("missing.exe".into());
        app.invoke_action("confirm".into(), "launch".into());
        tokio::time::timeout(Duration::from_secs(5), async {
            while app.get_error().is_empty() { tokio::time::sleep(Duration::from_millis(1)).await; }
        }).await.unwrap();
        assert_eq!(app.get_modal(), "launch");
        assert!(app.get_error().contains("启动程序不存在"));
        assert!(app.get_launch_reason().contains("启动程序不存在"));
        invoke_action(&ui, &ctx, "launch-reset", "").await;
        assert_eq!(app.get_launch_executable(), executable);
        assert!(app.get_error().is_empty());

        let baseline = app.get_launch_revision();
        app.set_launch_arguments("--draft".into());
        let configuration = gamel10n_engines::protocol::LaunchConfiguration {
            executable: executable.into(),
            arguments: "--background".into(),
            working_directory: ".".into(),
        };
        host.save_launch(&project.id, Some(configuration.clone()), baseline.as_str()).await.unwrap();
        crate::launch_ui::refresh(&ctx, &project.id, false).await.unwrap();
        invoke_action(&ui, &ctx, "confirm", "launch").await;
        assert_eq!(app.get_modal(), "launch");
        assert_eq!(app.get_launch_revision(), baseline);
        assert_eq!(app.get_launch_arguments(), "--draft");
        assert!(!app.get_launch_conflict_revision().is_empty());
        assert_eq!(host.launch_view(&project.id).await.unwrap().configuration, Some(configuration.clone()));
        let conflict = app.get_launch_conflict_revision();
        let mut newer = configuration.clone();
        newer.arguments = "--newer-background".into();
        host.save_launch(&project.id, Some(newer), conflict.as_str()).await.unwrap();
        invoke_action(&ui, &ctx, "confirm", "launch").await;
        assert_eq!(app.get_modal(), "launch");
        assert_ne!(app.get_launch_conflict_revision(), conflict);
        assert_eq!(app.get_launch_arguments(), "--draft");
        invoke_action(&ui, &ctx, "confirm", "launch").await;
        assert_eq!(app.get_modal(), "");
        assert_eq!(host.launch_view(&project.id).await.unwrap().configuration.unwrap().arguments, "--draft");

        invoke_action(&ui, &ctx, "launch-settings", "").await;
        host.save_launch(&project.id, Some(configuration), app.get_launch_revision().as_str()).await.unwrap();
        invoke_action(&ui, &ctx, "launch-reset", "").await;
        assert_eq!(app.get_launch_conflict_action(), "launch-reset");
        invoke_action(&ui, &ctx, "launch-reload", "").await;
        assert_eq!(app.get_launch_arguments(), "--background");
        assert!(app.get_launch_conflict_revision().is_empty());
        invoke_action(&ui, &ctx, "launch-reset", "").await;
        assert_eq!(app.get_launch_arguments(), "");

        // Confirming a partial/trial patch prompts to start full translation and install.
        let patch_dir = host.project_directory(&project.id).unwrap().join("patches/trial-1");
        std::fs::create_dir_all(&patch_dir).unwrap();
        write_json(
            &host
                .project_directory(&project.id)
                .unwrap()
                .join("patches/trial-1.texts.json"),
            &serde_json::json!({
                "line-000": "请问你今天还好吗？",
                "line-001": "返回主菜单选项",
                "line-002": "第一行\n这里显示正常"
            }),
        )
        .unwrap();
        write_json(
            &host.project_directory(&project.id).unwrap().join("latest-result.json"),
            &serde_json::json!({
                "patchDirectory": "patches/trial-1",
                "totalUnits": 150,
                "translatedUnits": 3,
                "isTrial": true,
                "validation": {"passed": true},
                "warnings": [],
                "sourceFingerprint": "fp"
            }),
        )
        .unwrap();
        invoke_action(&ui, &ctx, "refresh-project", "").await;
        assert!(!app.get_patch_path().is_empty());
        app.set_runtime_note("".into());
        invoke_action(&ui, &ctx, "patch-repair-dialog", "").await;
        assert_eq!(app.get_modal(), "patch-repair");
        let installer = gamel10n_core::patching::PatchInstaller::new(host.project_directory(&project.id).unwrap());
        app.set_instruction(" \t ".into());
        app.set_feedback_build_choice(1);
        app.invoke_action("confirm".into(), "patch-repair".into());
        tokio::time::timeout(Duration::from_secs(5), async {
            while app.get_error().is_empty() { tokio::time::sleep(Duration::from_millis(1)).await; }
        }).await.unwrap();
        assert_eq!(app.get_modal(), "patch-repair");
        assert!(app.get_error().contains("请先填写遇到的问题"));
        assert!(installer.runtime_test(&patch_dir).unwrap().is_none());
        // Font feedback lets users pick symptom tags and abnormal chars from patch translations without typing.
        app.set_error("".into());
        app.set_instruction("".into());
        app.set_feedback_build_choice(0);
        app.set_repair_issue(1);
        invoke_action(&ui, &ctx, "font-sample-refresh", "").await;
        assert!(app.get_font_sample_from_patch());
        assert_eq!(app.get_font_sample_lines().row_count(), 3);
        app.invoke_toggle_font_symptom("thin-some".into());
        app.invoke_select_font_line(0);
        app.invoke_toggle_font_char("请".into());
        app.invoke_toggle_font_char("吗".into());
        assert_eq!(app.get_font_selected_count(), 2);
        assert_eq!(app.get_font_selected_lines(), 1);
        app.invoke_remove_font_char("吗".into());
        assert_eq!(app.get_font_selected_count(), 1);
        app.invoke_toggle_font_char("吗".into());
        assert_eq!(app.get_font_selected_count(), 2);
        // Querying narrows visible lines without dropping already selected characters.
        invoke_action(&ui, &ctx, "font-sample-query", "主菜单").await;
        assert_eq!(app.get_font_sample_lines().row_count(), 1);
        assert_eq!(app.get_font_selected_count(), 2);
        invoke_action(&ui, &ctx, "confirm", "patch-repair").await;
        assert_eq!(
            installer.runtime_test(&patch_dir).unwrap().unwrap().notes,
            "字体显示异常（部分字明显偏细，与同句其他字粗细不一致）\n异常字符：请、吗\n示例译文：请问你今天还好吗？"
        );
        app.set_runtime_note("".into());
        invoke_action(&ui, &ctx, "patch-repair-dialog", "").await;
        assert_eq!(app.get_font_selected_count(), 0);
        app.set_feedback_build_choice(0);
        app.set_repair_issue(0);
        app.set_crash_stage(3);
        invoke_action(&ui, &ctx, "confirm", "patch-repair").await;
        assert_eq!(installer.runtime_test(&patch_dir).unwrap().unwrap().notes, "游戏崩溃（进入剧情或显示对白时）");
        invoke_action(&ui, &ctx, "runtime", "passed").await;
        assert_eq!(app.get_modal().as_str(), "full-translate-prompt");
        assert!(app.get_modal_message().contains("尚未翻译"));
        app.set_modal("".into());
        invoke_action(&ui, &ctx, "project", &other_project.id).await;

        // Library actions: rename, pin, archive, and category filter tabs.
        invoke_action(&ui, &ctx, "rename-project-dialog", "").await;
        assert_eq!(app.get_modal().as_str(), "rename-project");
        app.set_rename_draft("自定义显示名".into());
        invoke_action(&ui, &ctx, "confirm", "rename-project").await;
        assert!(app.get_modal().is_empty());
        assert_eq!(app.get_project_name().as_str(), "自定义显示名");

        invoke_action(&ui, &ctx, "project-pin", "").await;
        assert!(app.get_project_pinned());
        assert_eq!(
            app.get_projects().row_data(0).unwrap().id.as_str(),
            other_project.id
        );
        assert!(app.get_projects().row_data(0).unwrap().pinned);

        invoke_action(&ui, &ctx, "project-archive", "").await;
        assert!(app.get_project_archived());
        assert!(
            app.get_projects()
                .iter()
                .all(|row| row.id.as_str() != other_project.id)
        );
        invoke_action(&ui, &ctx, "project-filter", "3").await;
        assert_eq!(app.get_project_filter(), 3);
        assert_eq!(app.get_projects().row_count(), 1);
        assert_eq!(
            app.get_projects().row_data(0).unwrap().id.as_str(),
            other_project.id
        );
        invoke_action(&ui, &ctx, "project-archive", "").await;
        assert!(!app.get_project_archived());
        invoke_action(&ui, &ctx, "project-filter", "0").await;
        assert_eq!(app.get_project_filter(), 0);
        assert_eq!(app.get_projects().row_count(), 2);

        invoke_action(&ui, &ctx, "project-selection", "start").await;
        invoke_action(&ui, &ctx, "toggle-project", &project.id).await;
        invoke_action(&ui, &ctx, "toggle-project", &other_project.id).await;
        assert!(app.get_multi_projects());
        assert_eq!(app.get_selected_projects(), 2);
        invoke_action(&ui, &ctx, "project-selection", "cancel").await;
        assert!(!app.get_multi_projects());
        assert_eq!(app.get_selected_projects(), 0);
        assert!(ctx.session.lock().unwrap().project_selection.is_empty());
        assert!(app.get_projects().iter().all(|row| !row.selected));

        // Background terminology extraction never blocks navigation, isolates per project,
        // keeps completed candidates across project switches, and preserves review drafts on close.
        crate::events::connect(ctx.clone()).await;
        {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
            let (started_tx, started_rx) = oneshot::channel();
            let (release_tx, release_rx) = oneshot::channel();
            let (auto_done_tx, auto_done_rx) = oneshot::channel();
            let (global_started_tx, global_started_rx) = oneshot::channel();
            let (global_release_tx, global_release_rx) = oneshot::channel();
            let (modal_started_tx, modal_started_rx) = oneshot::channel();
            let (modal_release_tx, modal_release_rx) = oneshot::channel();
            let server = tokio::spawn(async move {
                let respond = |content: &str| {
                    let body = serde_json::json!({
                        "choices": [{
                            "finish_reason": "stop",
                            "message": { "content": content }
                        }],
                        "usage": {"prompt_tokens": 110, "completion_tokens": 35}
                    })
                    .to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                };
                // 1. Background completion while viewing another project.
                {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut buf = vec![0u8; 65536];
                    let _ = socket.read(&mut buf).await;
                    let _ = started_tx.send(());
                    let _ = release_rx.await;
                    let response = respond(
                        r#"{"terms":[{"source":"Source","target":"原文","category":"term"},{"source":"line","target":"台词","category":"term"}]}"#,
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                }
                // 2. Active project completion auto-opens candidate review modal.
                {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut buf = vec![0u8; 65536];
                    let _ = socket.read(&mut buf).await;
                    let response = respond(
                        r#"{"terms":[{"source":"Source","target":"来源","category":"term"},{"source":"001","target":"零零一","category":"term"}]}"#,
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = auto_done_tx.send(());
                }
                // 3. Completion while on a global page does not open modal.
                {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut buf = vec![0u8; 65536];
                    let _ = socket.read(&mut buf).await;
                    let _ = global_started_tx.send(());
                    let _ = global_release_rx.await;
                    let response = respond(
                        r#"{"terms":[{"source":"Source","target":"来源","category":"term"}]}"#,
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                }
                // 4. Completion while another modal is open does not overwrite it.
                {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut buf = vec![0u8; 65536];
                    let _ = socket.read(&mut buf).await;
                    let _ = modal_started_tx.send(());
                    let _ = modal_release_rx.await;
                    let response = respond(
                        r#"{"terms":[{"source":"Source","target":"来源","category":"term"}]}"#,
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                }
                // 5. Empty candidate result on active project does not auto-open modal.
                {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut buf = vec![0u8; 65536];
                    let _ = socket.read(&mut buf).await;
                    let response = respond(r#"{"terms":[]}"#);
                    let _ = socket.write_all(response.as_bytes()).await;
                }
            });
            host.save_api_profile(
                ApiProfile {
                    id: "term-batch".into(),
                    name: "Term Batch".into(),
                    endpoint,
                    model: "term-model".into(),
                    protocol: "ChatCompletions".into(),
                    translation_format: "JsonBatch".into(),
                    ..Default::default()
                },
                None,
                false,
            )
            .await
            .unwrap();
            host.save_project_settings(
                &project.id,
                serde_json::json!({"translationProfileIds": ["term-batch"]}),
            )
            .await
            .unwrap();
            invoke_action(&ui, &ctx, "project", &project.id).await;
            app.invoke_action("terminology-extract".into(), "".into());
            started_rx.await.unwrap();
            tokio::time::timeout(Duration::from_secs(5), async {
                while !app.get_terminology_extracting()
                    || !app
                        .get_projects()
                        .iter()
                        .any(|row| row.id.as_str() == project.id && row.terminology_running)
                {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            assert!(app.get_modal().is_empty());
            assert!(!app.get_busy());
            assert_eq!(app.get_terminology_extract_api().as_str(), "Term Batch（term-model）");

            // Switching to another project while extraction is running works without blocking.
            app.invoke_action("project".into(), other_project.id.clone().into());
            tokio::time::timeout(Duration::from_secs(5), async {
                while app.get_project_id().as_str() != other_project.id
                    || app.get_terminology_extracting()
                {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            assert_eq!(app.get_terminology_ready_count(), 0);

            // Finishing extraction while viewing another project does not steal focus.
            let _ = release_tx.send(());
            wait_for_actions(&ui, &ctx, "background terminology extract").await;
            tokio::time::timeout(Duration::from_secs(5), async {
                while !app.get_projects().iter().any(|row| {
                    row.id.as_str() == project.id
                        && !row.terminology_running
                        && row.terminology_ready
                }) {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            assert!(app.get_modal().is_empty());
            assert_eq!(app.get_terminology_ready_count(), 0);

            // Returning to the project restores pending candidates and preserves draft edits across modal closes.
            invoke_action(&ui, &ctx, "project", &project.id).await;
            assert_eq!(app.get_terminology_ready_count(), 2);
            assert!(
                app.get_terminology_extract_summary()
                    .contains("已提取 2 条候选术语")
            );
            invoke_action(&ui, &ctx, "terminology-review", "").await;
            assert_eq!(app.get_modal().as_str(), "terminology-extract");
            let candidates = app.get_terminology_candidates();
            assert_eq!(candidates.row_count(), 2);
            let mut edited = candidates.row_data(0).unwrap();
            let edited_source = edited.source.to_string();
            edited.target = "自定义译名".into();
            edited.selected = false;
            candidates.set_row_data(0, edited);
            app.invoke_action("terminology-draft-save".into(), "".into());
            app.set_modal("".into());
            assert_eq!(app.get_terminology_ready_count(), 2);

            invoke_action(&ui, &ctx, "terminology-review", "").await;
            assert_eq!(app.get_modal().as_str(), "terminology-extract");
            let restored = app.get_terminology_candidates().row_data(0).unwrap();
            assert_eq!(restored.source.as_str(), edited_source);
            assert_eq!(restored.target.as_str(), "自定义译名");
            assert!(!restored.selected);

            let candidates = app.get_terminology_candidates();
            let mut updated = restored;
            updated.selected = true;
            candidates.set_row_data(0, updated);
            invoke_action(&ui, &ctx, "confirm", "terminology-extract").await;
            assert!(app.get_modal().is_empty());
            assert_eq!(app.get_terminology_ready_count(), 0);
            assert!(
                host.open_project(&project.id)
                    .await
                    .unwrap()
                    .settings["terminology"]
                    .as_str()
                    .unwrap_or("")
                    .contains(&format!("{edited_source}=自定义译名"))
            );

            // Finishing extraction while staying on the active project auto-opens the review modal.
            invoke_action(&ui, &ctx, "terminology-extract", "").await;
            auto_done_rx.await.unwrap();
            assert_eq!(app.get_modal().as_str(), "terminology-extract");
            assert_eq!(app.get_terminology_ready_count(), 2);
            assert_eq!(app.get_terminology_candidates().row_count(), 2);
            let mut auto_edited = app.get_terminology_candidates().row_data(0).unwrap();
            auto_edited.target = "自动弹窗草稿".into();
            app.get_terminology_candidates().set_row_data(0, auto_edited);
            app.invoke_action("terminology-draft-save".into(), "".into());
            app.set_modal("".into());
            invoke_action(&ui, &ctx, "terminology-review", "").await;
            assert_eq!(
                app.get_terminology_candidates()
                    .row_data(0)
                    .unwrap()
                    .target
                    .as_str(),
                "自动弹窗草稿"
            );
            app.set_modal("".into());
            invoke_action(&ui, &ctx, "terminology-dismiss", "").await;

            // Finishing extraction while on a global page does not pop up the project's review modal.
            app.invoke_action("terminology-extract".into(), "".into());
            global_started_rx.await.unwrap();
            app.invoke_action("navigate".into(), "apis".into());
            tokio::time::timeout(Duration::from_secs(5), async {
                while app.get_page() != crate::ui_contract::page::APIS {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            let _ = global_release_tx.send(());
            wait_for_actions(&ui, &ctx, "terminology extract on global page").await;
            assert!(app.get_modal().is_empty());
            invoke_action(&ui, &ctx, "project", &project.id).await;
            assert!(app.get_modal().is_empty());
            assert_eq!(app.get_terminology_ready_count(), 1);
            invoke_action(&ui, &ctx, "terminology-dismiss", "").await;

            // Finishing extraction while another modal is open must not overwrite that modal.
            app.invoke_action("terminology-extract".into(), "".into());
            modal_started_rx.await.unwrap();
            app.invoke_action("add-term-dialog".into(), "".into());
            tokio::time::timeout(Duration::from_secs(5), async {
                while app.get_modal().as_str() != "add-term" {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            let _ = modal_release_tx.send(());
            wait_for_actions(&ui, &ctx, "terminology extract while modal open").await;
            tokio::time::timeout(Duration::from_secs(5), async {
                while app.get_terminology_ready_count() != 1 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            assert_eq!(app.get_modal().as_str(), "add-term");
            app.set_modal("".into());
            invoke_action(&ui, &ctx, "terminology-dismiss", "").await;

            // Finishing extraction with zero candidates on the active project stays in the taskbar notice.
            invoke_action(&ui, &ctx, "terminology-extract", "").await;
            tokio::time::timeout(Duration::from_secs(5), async {
                while !app.get_terminology_extract_message().contains("未提取到") {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            assert!(app.get_modal().is_empty());
            assert_eq!(app.get_terminology_ready_count(), 0);
            invoke_action(&ui, &ctx, "terminology-dismiss", "").await;

            server.await.unwrap();
            invoke_action(&ui, &ctx, "project", &other_project.id).await;
        }

        // Switching between two recognized projects must swap atomically without flashing
        // the loading activity banner, the primary recognition button state, empty workbench
        // rows, or unready settings.
        {
            use gamel10n_core::GameProject;
            use gamel10n_translation::files::read_json;

            let host = ctx.app().await;
            let ready_a_dir = root.path().join("ready-game-a");
            let ready_b_dir = root.path().join("ready-game-b");
            std::fs::create_dir(&ready_a_dir).unwrap();
            std::fs::create_dir(&ready_b_dir).unwrap();
            let ready_a = host.add_project(&ready_a_dir).await.unwrap();
            let ready_b = host.add_project(&ready_b_dir).await.unwrap();
            for (proj, dir, prefix) in [
                (&ready_a, &ready_a_dir, "Alpha"),
                (&ready_b, &ready_b_dir, "Beta"),
            ] {
                let proj_dir = host.project_directory(&proj.id).unwrap();
                let mut meta: GameProject = read_json(&proj_dir.join("game.json")).unwrap();
                meta.extra.insert(
                    "analysis".into(),
                    serde_json::json!({
                        "unitCount": 2,
                        "format": "test",
                        "engineId": "fixture",
                        "adapterId": "fixture",
                        "adapterVersion": "1.0.0"
                    }),
                );
                write_json(&proj_dir.join("game.json"), &meta).unwrap();
                write_json(
                    &proj_dir.join("extraction/native.json"),
                    &StoredAnalysis {
                        schema_version: 1,
                        coverage_pending: false,
                        format: "test".into(),
                        source_directory: dir.clone(),
                        resource_files: vec!["script.txt".into()],
                        source_hashes: BTreeMap::new(),
                        extraction: ExtractionResult {
                            units: vec![
                                TranslationUnit {
                                    id: format!("{prefix}-1"),
                                    resource_path: "script.txt".into(),
                                    locator: "0".into(),
                                    source_text: format!("{prefix} line 1"),
                                    context: String::new(),
                                    speaker: None,
                                    kind: "dialogue".into(),
                                    protected_tokens: None,
                                    shared_text_group: None,
                                },
                                TranslationUnit {
                                    id: format!("{prefix}-2"),
                                    resource_path: "script.txt".into(),
                                    locator: "1".into(),
                                    source_text: format!("{prefix} line 2"),
                                    context: String::new(),
                                    speaker: None,
                                    kind: "dialogue".into(),
                                    protected_tokens: None,
                                    shared_text_group: None,
                                },
                            ],
                            warnings: Vec::new(),
                        },
                        adapter: None,
                        probe: None,
                        fixed_output_encoding: None,
                    },
                )
                .unwrap();
            }

            async fn switch_and_sample(
                ui: &MainWindow,
                ctx: &Context,
                target_id: &str,
                check: impl Fn(&App<'_>),
            ) {
                let app = ui.global::<App>();
                app.invoke_action("project".into(), target_id.into());
                tokio::time::timeout(Duration::from_secs(5), async {
                    loop {
                        check(&app);
                        if ctx.active_actions.load(Ordering::Acquire) == 0 {
                            let (tx, rx) = oneshot::channel();
                            slint::invoke_from_event_loop(move || {
                                let _ = tx.send(());
                            })
                            .unwrap();
                            rx.await.unwrap();
                            check(&app);
                            if ctx.active_actions.load(Ordering::Acquire) == 0 {
                                break;
                            }
                        }
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                })
                .await
                .unwrap();
                assert!(app.get_error().is_empty(), "switch failed: {}", app.get_error());
            }

            // 1. Recognition tab: never flashes loading banner, never drops recognition_ready
            //    (so "重新识别…" never turns primary blue), and keeps name/path/id in sync.
            invoke_action(&ui, &ctx, "tab", &project_tab::RECOGNITION.to_string()).await;
            invoke_action(&ui, &ctx, "project", &ready_a.id).await;
            assert!(app.get_recognition_ready());
            assert!(app.get_activity().is_empty());
            switch_and_sample(&ui, &ctx, &ready_b.id, |a| {
                assert!(
                    a.get_activity().is_empty(),
                    "fast switch flashed activity: {:?}",
                    a.get_activity()
                );
                assert!(
                    a.get_recognition_ready(),
                    "switching between recognized projects dropped recognition_ready"
                );
                assert!(!a.get_project_path().is_empty());
                if a.get_project_id().as_str() == ready_a.id {
                    assert_eq!(a.get_project_name().as_str(), ready_a.name);
                } else {
                    assert_eq!(a.get_project_id().as_str(), ready_b.id);
                    assert_eq!(a.get_project_name().as_str(), ready_b.name);
                }
            })
            .await;
            assert_eq!(app.get_project_id().as_str(), ready_b.id);
            assert!(app.get_recognition_ready());
            assert!(app.get_settings_ready());

            // 2. Workbench tab: preloads rows and editor atomically without flashing empty/loading.
            invoke_action(&ui, &ctx, "tab", &project_tab::WORKBENCH.to_string()).await;
            assert_eq!(app.get_texts().row_count(), 2);
            switch_and_sample(&ui, &ctx, &ready_a.id, |a| {
                assert!(a.get_activity().is_empty());
                assert!(!a.get_loading(), "workbench switch flashed loading state");
                assert!(
                    a.get_texts().row_count() > 0,
                    "workbench switch flashed empty text list"
                );
            })
            .await;
            assert_eq!(app.get_project_id().as_str(), ready_a.id);
            assert_eq!(app.get_texts().row_count(), 2);
            assert_eq!(app.get_editor_id().as_str(), "Alpha-1");

            // 3. Settings tab: settings-ready never drops to false across project switch.
            invoke_action(&ui, &ctx, "tab", &project_tab::SETTINGS.to_string()).await;
            assert!(app.get_settings_ready());
            switch_and_sample(&ui, &ctx, &ready_b.id, |a| {
                assert!(a.get_activity().is_empty());
                assert!(a.get_settings_ready(), "settings tab flashed unready");
            })
            .await;
            assert_eq!(app.get_project_id().as_str(), ready_b.id);
            assert!(app.get_settings_ready());

            // 4. Delayed loading fallback: fast disarm never shows activity; slow load shows
            //    activity without touching recognition_ready and clears it on abort/drop.
            let view_rev = ctx.generation.load(Ordering::SeqCst);
            let edit_rev = ctx.edit_generation.load(Ordering::SeqCst);
            let fast_notice = crate::project_ui::DelayedProjectLoading::start_after(
                &ctx,
                &ready_b.id,
                view_rev,
                edit_rev,
                Duration::from_millis(40),
            );
            fast_notice.disarm();
            drop(fast_notice);
            tokio::time::sleep(Duration::from_millis(60)).await;
            let (tx, rx) = oneshot::channel();
            slint::invoke_from_event_loop(move || {
                let _ = tx.send(());
            })
            .unwrap();
            rx.await.unwrap();
            assert!(app.get_activity().is_empty());

            let slow_notice = crate::project_ui::DelayedProjectLoading::start_after(
                &ctx,
                &ready_b.id,
                view_rev,
                edit_rev,
                Duration::from_millis(15),
            );
            tokio::time::timeout(Duration::from_secs(2), async {
                while app.get_activity().is_empty() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            assert_eq!(app.get_activity().as_str(), "正在读取保存的项目状态…");
            assert!(app.get_recognition_ready());
            drop(slow_notice);
            tokio::time::timeout(Duration::from_secs(2), async {
                while !app.get_activity().is_empty() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();

            invoke_action(&ui, &ctx, "project", &other_project.id).await;
        }

        assert_eq!(app.get_project_id().as_str(), other_project.id);
        invoke_action(&ui, &ctx, "remove", "").await;
        assert!(app.get_project_files_path().is_empty());
        assert!(host.open_project(&other_project.id).await.unwrap().is_removed);
        assert!(!host.open_project(&project.id).await.unwrap().is_removed);

        slint::quit_event_loop().unwrap();
    })
    .unwrap();
    slint::run_event_loop().unwrap();
}
