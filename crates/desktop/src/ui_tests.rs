//! Headless CPUI interaction, layout, and controller integration tests.

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use cpui::{App, Key, Shortcut, Theme, Ui};
use cpui_test::{Harness, Role, Setup};
use gamel10n_core::{Application, StoredAnalysis, ToolPaths};
use gamel10n_engines::protocol::ExtractionResult;
use gamel10n_translation::{TranslationUnit, files::write_json};
use tokio::sync::RwLock;

use crate::{
    app::{Context, UiBridge, UiSession, trigger_action},
    state::{
        AdaptationQuestionOption, AppState, CleanupRow, EngineRow, MetricTick, ProjectRow,
        QuestionType, SelectOption, TEXT_ROW_HEIGHT, TermCandidateRow, TextRow, TokenPoint,
        TokenSegment,
    },
    ui_contract::{modal, page, page_arg, project_tab},
    views::{self, ViewState},
    workbench_ui,
};

struct TestApp {
    state: AppState,
    view: ViewState,
}

impl TestApp {
    fn new(state: AppState) -> Self {
        Self {
            state,
            view: ViewState::default(),
        }
    }

    fn take_actions(&mut self) -> Vec<(String, String)> {
        self.state.pending_actions.drain(..).collect()
    }
}

impl App for TestApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        views::render(ui, &mut self.state, &mut self.view, None);
    }
}

fn harness_with(state: AppState, width: f32, height: f32) -> Harness<TestApp> {
    Harness::with(Setup::new().size(width, height), TestApp::new(state))
}

fn base_project_state() -> AppState {
    let mut app = AppState {
        ready: true,
        page: page::PROJECT,
        tab: project_tab::RECOGNITION,
        project_id: "p1".into(),
        project_name: "星海旅人".into(),
        project_path: "/games/starlight".into(),
        project_files_path: "/data/games/p1".into(),
        settings_loaded: true,
        loaded_settings_project_id: "p1".into(),
        projects: vec![
            ProjectRow {
                id: "p1".into(),
                name: "星海旅人".into(),
                path: "/games/starlight".into(),
                status: "文本可试译".into(),
                ..Default::default()
            },
            ProjectRow {
                id: "p2".into(),
                name: "雨后书店".into(),
                path: "/games/bookstore".into(),
                status: "未识别".into(),
                ..Default::default()
            },
        ],
        has_saved_text: true,
        recognition_ready: true,
        recognition: "已提取 220 条文本 · 2 个脚本".into(),
        recognition_engine: "KiriKiri".into(),
        recognition_adapter: "engine.kirikiri · 1.0.0".into(),
        counts: "220 条 · 已译 120 · 已校对 40".into(),
        status: "文本可试译".into(),
        resources: vec!["全部资源".into(), "story.ks".into()],
        texts: vec![
            TextRow {
                id: "line-1".into(),
                location: "story.ks:1".into(),
                source: "空に浮かぶ島".into(),
                translation: "浮在天空中的岛".into(),
                metadata: "对白 / 旁白".into(),
                origin: 1,
                ..Default::default()
            },
            TextRow {
                id: "line-2".into(),
                location: "story.ks:2".into(),
                source: "ここは小さな書店".into(),
                translation: "这里是小书店".into(),
                metadata: "店员 · 对白 / 旁白".into(),
                origin: 2,
                reviewed: true,
                selected: true,
                ..Default::default()
            },
        ],
        text_total: 220,
        shown: 100,
        selected_texts: 1,
        editor_id: "line-1".into(),
        editor_location: "story.ks:1".into(),
        editor_source: "空に浮かぶ島".into(),
        editor_text: "浮在天空中的岛".into(),
        editor_status: "已保存".into(),
        editor_origin: 1,
        editor_editable: true,
        log_text: "识别开始\nERROR first\n处理中\nerror second".into(),
        ..AppState::default()
    };
    workbench_ui::set_kind_labels(&mut app);
    app
}

#[test]
fn sidebar_navigation_filters_and_multi_select_dispatch_expected_actions() {
    let mut h = harness_with(base_project_state(), 1420.0, 900.0);

    // Click each of the 4 sidebar project filter tabs (进行中 = 1, 已完成 = 2, 归档 = 3, 全部 = 0).
    h.click(Role::Label, "进行中");
    assert_eq!(
        h.app.take_actions(),
        vec![("project-filter".into(), "1".into())]
    );

    h.click(Role::Label, "归档");
    assert_eq!(
        h.app.take_actions(),
        vec![("project-filter".into(), "3".into())]
    );

    // Toggle sidebar multi-select mode.
    h.click(Role::Button, "批量选择项目");
    assert_eq!(
        h.app.take_actions(),
        vec![("project-selection".into(), "start".into())]
    );

    // Navigate to bottom sidebar pages.
    for (label, expected_arg) in [
        ("模型配置", "apis"),
        ("全局引擎库", "catalog"),
        ("消耗指标", "metrics"),
        ("程序设置", "settings"),
        ("关于", "about"),
    ] {
        h.click(Role::Label, label);
        assert_eq!(
            h.app.take_actions(),
            vec![("navigate".into(), expected_arg.to_string())]
        );
    }
}

#[test]
fn recognition_card_shows_live_and_saved_adaptation_usage() {
    let mut state = base_project_state();
    state.busy = true;
    state.recognition_running = true;
    state.adaptation_running = true;
    state.task_operation = "adapt".into();
    state.status = "正在智能适配".into();
    state.task_api_summary = "分析 API：测试模型".into();
    state.task_usage = crate::token_ui::analysis_usage(97_835, 573, 91_616, Some(4), false);
    state.adaptation_usage = crate::token_ui::saved_analysis(&serde_json::json!({
        "turn": 3,
        "usage": {"inputTokens": 72_000, "outputTokens": 415, "cachedTokens": 59_000}
    }));
    let mut h = harness_with(state, 1136.0, 630.0);

    let live = "第 4 轮 · 输入 97.84K · 输出 573 · 缓存输入 91.62K Token";
    let usage = h.get(Role::Label, live).rect();
    let api = h.get(Role::Label, "使用 API").rect();
    assert!(
        usage.bottom() <= api.y,
        "usage {usage:?} overlaps API row {api:?}"
    );
    h.hover(Role::Label, live);
    h.advance(Duration::from_secs(1));
    assert!(h.find(Role::Label, &h.app.state.task_usage.exact).is_some());

    h.app.state.busy = false;
    h.app.state.recognition_running = false;
    h.app.state.adaptation_running = false;
    h.frame();
    assert!(h.find(Role::Label, live).is_none());
    let saved = "第 ≥3 轮 · 输入 72.00K · 输出 415 · 缓存输入 59.00K Token";
    h.hover(Role::Label, saved);
    h.advance(Duration::from_secs(1));
    assert!(
        h.find(Role::Label, &h.app.state.adaptation_usage.exact)
            .is_some()
    );
}

#[test]
fn recognition_resume_bar_and_adaptation_question_interactions() {
    let mut state = base_project_state();
    state.tab = project_tab::RECOGNITION;
    state.recognition_ready = false;
    state.can_resume_adaptation = true;
    state.adaptation_result_title = "上次适配结果".into();
    state.adaptation_summary = "任务已暂停，进度已保存。".into();
    let mut h = harness_with(state, 1420.0, 900.0);

    // Pinned resume bar appears above previous result when paused without an active question.
    assert!(h.find(Role::Button, "继续智能识别").is_some());
    assert!(h.find(Role::Button, "停止适配").is_some());
    assert!(h.find(Role::Label, "上次适配结果").is_some());
    h.click(Role::Button, "继续智能识别");
    assert_eq!(
        h.app.take_actions(),
        vec![("resume-adaptation".into(), String::new())]
    );

    // Now enter awaiting-input state: AdaptationQuestion replaces AdaptationResumeBar.
    h.app.state.adaptation_question = "你实际通过哪种方式启动游戏？".into();
    h.app.state.adaptation_question_type = QuestionType::Single;
    h.app.state.adaptation_question_required = true;
    h.app.state.adaptation_question_options = vec![
        AdaptationQuestionOption {
            id: "direct".into(),
            label: "直接双击启动".into(),
            selected: false,
        },
        AdaptationQuestionOption {
            id: "le".into(),
            label: "通过 Locale Emulator 启动".into(),
            selected: false,
        },
    ];
    h.frame();
    assert!(h.find(Role::Button, "继续智能识别").is_none());

    // Submit button is disabled while another task is busy, and enabled once idle.
    h.app.state.busy = true;
    h.frame();
    assert!(h.get(Role::Button, "提交并继续").node.is_disabled());
    h.app.state.busy = false;
    h.frame();
    assert!(!h.get(Role::Button, "提交并继续").node.is_disabled());

    // Selecting the second option keeps radio exclusivity and submits cleanly.
    h.click(Role::Label, "通过 Locale Emulator 启动");
    assert!(!h.app.state.adaptation_question_options[0].selected);
    assert!(h.app.state.adaptation_question_options[1].selected);

    h.click(Role::Button, "提交并继续");
    assert_eq!(
        h.app.take_actions(),
        vec![("adaptation-answer".into(), String::new())]
    );

    // Switch to Multiple choice and verify independent toggling + Ctrl+Enter submission.
    h.app.state.adaptation_question_type = QuestionType::Multiple;
    h.app.state.adaptation_question_options[0].selected = false;
    h.app.state.adaptation_question_options[1].selected = false;
    h.frame();
    h.click(Role::Label, "直接双击启动");
    h.click(Role::Label, "通过 Locale Emulator 启动");
    assert!(h.app.state.adaptation_question_options[0].selected);
    assert!(h.app.state.adaptation_question_options[1].selected);

    h.shortcut(Shortcut::new(Key::Enter).ctrl());
    assert_eq!(
        h.app.take_actions(),
        vec![("adaptation-answer".into(), String::new())]
    );
}

#[test]
fn workbench_shortcuts_support_editing_and_term_insertion() {
    let mut state = base_project_state();
    state.tab = project_tab::WORKBENCH;
    state.text_query = "島".into();
    let mut h = harness_with(state, 1420.0, 900.0);

    // Ctrl+K focuses workbench search box.
    h.shortcut(Shortcut::new('k').ctrl());
    h.frame();
    assert_eq!(
        h.focused().and_then(|e| e.name().map(str::to_owned)),
        Some("搜索原文/译文/位置".into())
    );

    // Ctrl+S saves current edit.
    h.shortcut(Shortcut::new('s').ctrl());
    assert_eq!(
        h.app.take_actions(),
        vec![("save-edit".into(), String::new())]
    );

    // Ctrl+Enter confirms and advances even when translation textarea has focus.
    h.click(Role::MultilineTextInput, "译文编辑");
    h.shortcut(Shortcut::new(Key::Enter).ctrl());
    assert_eq!(
        h.app.take_actions(),
        vec![("review-next".into(), String::new())]
    );

    // Alt+Up / Alt+Down step through rows even while textarea has focus.
    h.shortcut(Shortcut::new(Key::Up).alt());
    assert_eq!(
        h.app.take_actions(),
        vec![("editor-step".into(), "-1".into())]
    );
    h.shortcut(Shortcut::new(Key::Down).alt());
    assert_eq!(
        h.app.take_actions(),
        vec![("editor-step".into(), "1".into())]
    );

    // Alt+G locates context when filters are active.
    h.shortcut(Shortcut::new('g').alt());
    assert_eq!(
        h.app.take_actions(),
        vec![("locate-context".into(), "line-1".into())]
    );

    // Typing into translation textarea marks dirty and emits edit-changed.
    h.click(Role::MultilineTextInput, "译文编辑");
    h.type_text("！");
    assert!(h.app.state.editor_dirty);
    assert!(h.app.state.editor_text.ends_with('！'));
    assert!(
        h.app
            .take_actions()
            .contains(&("edit-changed".into(), String::new()))
    );

    // pending_insert_term inserts into the focused translation textarea and clears the queue.
    h.app.state.pending_insert_term = Some("星海".into());
    h.frame();
    assert!(h.app.state.pending_insert_term.is_none());
    assert!(h.app.state.editor_text.contains("星海"));
    assert!(
        h.app
            .take_actions()
            .contains(&("edit-changed".into(), String::new()))
    );
}

#[test]
fn compact_window_keeps_workbench_controls_above_task_feedback_and_logs() {
    let mut state = base_project_state();
    state.tab = project_tab::WORKBENCH;
    state.busy = true;
    state.task_operation = "translate".into();
    state.status = "正在翻译".into();
    state.task_rate = "3,001 条/分".into();
    state.progress = 0.46;
    state.activity = "正在翻译所选文本 · 12 / 24".into();
    state.review_running = true;
    state.review_message = "正在整理验证经验".into();

    for (width, height) in [
        (1136.0, 630.0),
        (1120.0, 720.0),
        (1280.0, 760.0),
        (1420.0, 900.0),
    ] {
        let h = harness_with(state.clone(), width, height);
        assert!(
            h.app.state.text_list_viewport_height >= TEXT_ROW_HEIGHT,
            "text list viewport should fit at least one full row at {width}x{height}: got {}",
            h.app.state.text_list_viewport_height
        );
        let next_page = h.get(Role::Button, "下一页").rect();
        let confirm_btn = h.get(Role::Button, "确认并下一条").rect();
        let stop_btn = h.get(Role::Button, "暂停翻译").rect();
        assert!(
            next_page.y + next_page.h <= stop_btn.y + 1.0,
            "pagination overlapped TaskFeedback at {width}x{height}: next_bottom={}, stop_top={}",
            next_page.y + next_page.h,
            stop_btn.y
        );
        assert!(
            confirm_btn.y + confirm_btn.h <= stop_btn.y + 1.0,
            "confirm button overlapped TaskFeedback at {width}x{height}: confirm_bottom={}, stop_top={}",
            confirm_btn.y + confirm_btn.h,
            stop_btn.y
        );
    }
}

#[test]
fn project_log_follows_the_latest_entry_across_tabs_and_reopening() {
    let mut state = base_project_state();
    state.log_text = format!("{}识别完成", "正在提取文本\n".repeat(40));
    let mut h = harness_with(state, 1420.0, 900.0);

    for tab in [
        project_tab::RECOGNITION,
        project_tab::WORKBENCH,
        project_tab::PATCH,
        project_tab::SETTINGS,
        project_tab::RECOGNITION,
    ] {
        h.app.state.tab = tab;
        h.frame();
        // The scroll position is reported after layout.
        h.frame();
        assert!(h.app.view.log_follow_tail, "log left the end on tab {tab}");
    }

    h.resize(1136.0, 630.0);
    h.frame();
    assert!(h.app.view.log_follow_tail);

    h.click(Role::Button, "收起日志");
    h.app.state.log_text.push_str("\n翻译完成\n");
    h.frame();
    assert!(h.find(Role::Label, "翻译完成").is_some());
    h.click(Role::Button, "项目日志");
    h.frame();
    assert!(h.app.view.log_follow_tail);

    h.app.state.page = page::ABOUT;
    h.frame();
    h.app.state.page = page::PROJECT;
    h.frame();
    h.frame();
    assert!(h.app.view.log_follow_tail);
}

#[test]
fn project_log_keeps_manual_scroll_until_returning_to_latest() {
    let mut state = base_project_state();
    state.log_text = "正在提取文本\n".repeat(40);
    let mut h = harness_with(state, 1420.0, 900.0);
    let log = h.get(Role::MultilineTextInput, "项目日志").center();
    h.scroll_at(log, 0.0, -120.0);
    h.frame();
    assert!(!h.app.view.log_follow_tail);

    h.app.state.tab = project_tab::WORKBENCH;
    h.frame();
    assert!(!h.app.view.log_follow_tail);
    h.scroll_at(log, 0.0, 120.0);
    h.frame();
    assert!(h.app.view.log_follow_tail);

    h.scroll_at(log, 0.0, -120.0);
    h.app.state.log_text.push_str("识别完成");
    h.frame();
    assert!(!h.app.view.log_follow_tail);

    h.click(Role::Button, "回到最新");
    h.frame();
    assert!(h.app.view.log_follow_tail);
    h.app.state.log_text.push_str("\n翻译完成");
    h.frame();
    h.frame();
    assert!(h.app.view.log_follow_tail);
}

#[test]
fn log_search_keyboard_navigation_tracks_live_log_and_resets_on_project_switch() {
    let mut state = base_project_state();
    let log = format!(
        "识别开始\nERROR first\n{}\nerror second",
        "处理中\n".repeat(30)
    );
    state.log_text = log.clone();
    let mut h = harness_with(state, 1420.0, 900.0);

    // Ctrl+F opens search bar and focuses the search input without prior mouse clicks.
    h.shortcut(Shortcut::new('f').ctrl());
    h.frame();
    assert!(h.app.view.log_search_open);

    h.type_text("error");
    assert_eq!(h.app.view.log_match.count, 2);
    assert_eq!(h.app.view.log_match.index, 0);
    assert!(h.find(Role::Label, "1 / 2").is_some());

    h.app.state.tab = project_tab::WORKBENCH;
    h.frame();
    assert!(!h.app.view.log_follow_tail);
    assert_eq!(h.focused().unwrap().name(), Some("搜索日志"));

    // Enter advances to match 2 / 2, then wraps to 1 / 2; Shift+Enter goes back to 2 / 2.
    h.key(Key::Enter);
    assert_eq!(h.app.view.log_match.index, 1);
    assert!(h.find(Role::Label, "2 / 2").is_some());

    h.key(Key::Enter);
    assert_eq!(h.app.view.log_match.index, 0);

    h.shortcut(Shortcut::new(Key::Enter).shift());
    assert_eq!(h.app.view.log_match.index, 1);

    // Live log append refreshes match count automatically.
    h.app.state.log_text = format!("{log}\nERROR third");
    h.frame();
    assert_eq!(h.app.view.log_match.count, 3);
    assert!(h.find(Role::Label, "2 / 3").is_some());

    // Esc closes search bar.
    h.key(Key::Escape);
    assert!(!h.app.view.log_search_open);

    // Reopen search, then switch project: search resets and follow-tail restores.
    h.shortcut(Shortcut::new('f').ctrl());
    h.frame();
    assert!(h.app.view.log_search_open);
    h.app.state.project_id = "p2".into();
    h.frame();
    assert!(!h.app.view.log_search_open);
    assert!(h.app.view.log_follow_tail);
}

#[test]
fn catalog_modifier_clicks_select_engines_and_tabs_switch_details() {
    let mut state = base_project_state();
    state.page = page::CATALOG;
    state.catalog_total = 3;
    state.engine_id = "eng-1".into();
    state.engine_name = "KiriKiri".into();
    state.engine_summary = "支持 KiriKiri XP3 脚本。".into();
    state.engines = vec![
        EngineRow {
            id: "eng-1".into(),
            name: "KiriKiri".into(),
            detail: "内置 · 2 个版本".into(),
            enabled: true,
            selected: true,
        },
        EngineRow {
            id: "eng-2".into(),
            name: "SiglusEngine".into(),
            detail: "扩展 · 1 个版本".into(),
            enabled: true,
            selected: false,
        },
        EngineRow {
            id: "eng-3".into(),
            name: "QLIE".into(),
            detail: "扩展 · 1 个版本".into(),
            enabled: false,
            selected: false,
        },
    ];
    let mut h = harness_with(state, 1420.0, 900.0);

    // Plain click -> engine
    h.click(Role::Label, "SiglusEngine");
    assert_eq!(
        h.app.take_actions(),
        vec![("engine".into(), "eng-2".into())]
    );

    // Shift+click -> engine-range
    h.hold_shift(true);
    h.click(Role::Label, "QLIE");
    h.hold_shift(false);
    assert_eq!(
        h.app.take_actions(),
        vec![("engine-range".into(), "eng-3".into())]
    );

    // Ctrl/Cmd+click -> engine-toggle (first "KiriKiri" label is the list row; second is detail heading)
    let kirikiri_row = h
        .all(Role::Label)
        .into_iter()
        .find(|el| el.name() == Some("KiriKiri"))
        .expect("KiriKiri list row")
        .center();
    h.hold_command(true);
    h.click_at(kirikiri_row);
    h.hold_command(false);
    assert_eq!(
        h.app.take_actions(),
        vec![("engine-toggle".into(), "eng-1".into())]
    );

    // Detail tab switching (版本 / 兼容游戏 / 相关经验).
    h.click(Role::Label, "版本");
    assert_eq!(h.app.state.engine_tab, 1);
    h.click(Role::Label, "兼容游戏");
    assert_eq!(h.app.state.engine_tab, 2);
    h.click(Role::Label, "相关经验");
    assert_eq!(h.app.state.engine_tab, 3);
}

#[test]
fn metrics_searchable_select_and_token_chart_keyboard_navigation() {
    let mut state = base_project_state();
    state.page = page::METRICS;
    state.metrics_total = 2;
    state.metrics_tab = 1;
    state.metrics_total_value = "12.5K".into();
    state.metrics_uncached_value = "8.0K".into();
    state.metrics_cached_value = "3.0K".into();
    state.metrics_output_value = "1.5K".into();
    state.metrics_all_projects = vec![
        ("".into(), "全部游戏".into()),
        ("p1".into(), "星海旅人".into()),
        ("p2".into(), "雨后书店".into()),
    ];
    state.metrics_project_options = state
        .metrics_all_projects
        .iter()
        .map(|(k, l)| SelectOption {
            key: k.clone(),
            label: l.clone(),
        })
        .collect();
    state.token_chart_known = true;
    state.token_chart_mode = 0;
    state.token_ticks = vec![
        MetricTick {
            label: "10K".into(),
            fraction: 0.0,
        },
        MetricTick {
            label: "0".into(),
            fraction: 1.0,
        },
    ];
    state.token_points = vec![
        TokenPoint {
            label: "2026-01-01".into(),
            total: "4.5K".into(),
            uncached: "3.0K".into(),
            cached: "1.0K".into(),
            output: "500".into(),
            detail: "2 次记录".into(),
            x: 0.0,
            primary_y: 0.5,
            primary_known: true,
            ..Default::default()
        },
        TokenPoint {
            label: "2026-01-02".into(),
            total: "8.0K".into(),
            uncached: "5.0K".into(),
            cached: "2.0K".into(),
            output: "1.0K".into(),
            detail: "3 次记录".into(),
            x: 1.0,
            primary_y: 0.2,
            primary_known: true,
            ..Default::default()
        },
    ];
    state.token_segments = vec![TokenSegment {
        series: 0,
        x1: 0.0,
        y1: 0.5,
        x2: 1.0,
        y2: 0.2,
    }];

    let mut h = harness_with(state, 1420.0, 900.0);

    // Default active point is the last point (index 1: 2026-01-02).
    assert!(h.find(Role::Label, "2026-01-02").is_some());

    // Clicking the chart focuses it; pressing Left moves active readout to 2026-01-01.
    let chart_rect = h.get(Role::Image, "Token 每日趋势折线图").rect();
    h.click_at((
        chart_rect.x + chart_rect.w * 0.9,
        chart_rect.y + chart_rect.h * 0.5,
    ));
    h.key(Key::Left);
    assert_eq!(h.app.view.token_chart_selected, 0);
    assert!(h.find(Role::Label, "2026-01-01").is_some());

    h.key(Key::Right);
    assert_eq!(h.app.view.token_chart_selected, 1);
    assert!(h.find(Role::Label, "2026-01-02").is_some());

    // Open SearchableSelect for projects, search "书店", and submit Enter to pick it.
    h.click(Role::Label, "全部游戏");
    h.type_text("书店");
    assert_eq!(h.app.state.metrics_project_options.len(), 1);
    h.key(Key::Enter);
    assert_eq!(h.app.state.metrics_project_key, "p2");
    assert_eq!(h.app.state.metrics_project_label, "雨后书店");
    assert_eq!(
        h.app.take_actions(),
        vec![("metrics".into(), page_arg::REFRESH.into())]
    );
}

#[test]
fn modals_enforce_esc_cleanup_scrim_policy_and_confirm_enablement() {
    // 1. Readonly modal (FEEDBACK) dismisses on scrim click and Esc.
    let mut state = base_project_state();
    state.modal = modal::FEEDBACK.into();
    state.error = "补丁回填失败详情".into();
    let mut h = harness_with(state, 1420.0, 900.0);
    assert!(h.find(Role::Label, "任务需要处理").is_some());
    h.click_at((12.0, 12.0));
    assert!(h.app.state.modal.is_empty());

    // 2. Non-readonly modal (RENAME_PROJECT) ignores scrim click, validates empty draft, dismisses on Esc.
    h.app.state.modal = modal::RENAME_PROJECT.into();
    h.app.state.rename_draft.clear();
    h.frame();
    assert!(h.get(Role::Button, "保存名称").node.is_disabled());
    h.click_at((12.0, 12.0));
    assert_eq!(h.app.state.modal, modal::RENAME_PROJECT);
    h.app.state.rename_draft = "新项目名".into();
    h.frame();
    assert!(!h.get(Role::Button, "保存名称").node.is_disabled());
    h.key(Key::Escape);
    assert!(h.app.state.modal.is_empty());

    // 3. ADAPT modal Esc triggers adapt-cancel.
    h.app.state.modal = modal::ADAPT.into();
    h.frame();
    h.key(Key::Escape);
    assert!(h.app.state.modal.is_empty());
    assert_eq!(
        h.app.take_actions(),
        vec![("adapt-cancel".into(), String::new())]
    );

    // 4. API modal editing draft clears api_test_result; Esc while testing triggers api-test-cancel.
    h.app.state.modal = modal::API.into();
    h.app.state.api_name = "Old".into();
    h.app.state.api_test_result = "连接成功".into();
    h.frame();
    h.click(Role::TextInput, "配置名称");
    h.type_text("2");
    assert!(h.app.state.api_test_result.is_empty());
    h.app.state.api_testing = true;
    h.frame();
    h.key(Key::Escape);
    assert!(h.app.state.modal.is_empty());
    assert_eq!(
        h.app.take_actions(),
        vec![("api-test-cancel".into(), String::new())]
    );

    // 5. TERMINOLOGY_EXTRACT Esc saves open draft; confirm enablement tracks selected count.
    h.app.state.modal = modal::TERMINOLOGY_EXTRACT.into();
    h.app.state.terminology_candidates = vec![TermCandidateRow {
        source: "星海図書館".into(),
        target: "星海图书馆".into(),
        category: "place".into(),
        count: 10,
        existing: String::new(),
        selected: false,
    }];
    h.app.state.terminology_selected_count = 0;
    h.frame();
    assert!(
        h.get(Role::Button, "合并到术语表（0 条）")
            .node
            .is_disabled()
    );
    h.key(Key::Escape);
    assert!(h.app.state.modal.is_empty());
    assert_eq!(
        h.app.take_actions(),
        vec![("terminology-draft-save".into(), String::new())]
    );

    // 6. CLEANUP confirm disabled until all 4 categories are loaded and at least one is selected.
    h.app.state.modal = modal::CLEANUP.into();
    h.app.state.cleanup_items = ["adaptation", "source", "patches", "logs"]
        .into_iter()
        .map(|id| CleanupRow {
            id: id.into(),
            title: id.into(),
            description: "清理项".into(),
            size: "12 MB".into(),
            selected: false,
        })
        .collect();
    h.frame();
    assert!(h.get(Role::Button, "清理所选文件").node.is_disabled());
    h.app.state.cleanup_items[0].selected = true;
    h.frame();
    assert!(!h.get(Role::Button, "清理所选文件").node.is_disabled());
}

#[test]
fn settings_scope_readiness_gates_form_and_dark_theme_renders_cleanly() {
    let mut state = base_project_state();
    state.tab = project_tab::SETTINGS;
    state.settings_loaded = false;
    state.loaded_settings_project_id.clear();
    let mut h = Harness::with(
        Setup::new().size(1420.0, 900.0).theme(Theme::dark()),
        TestApp::new(state),
    );
    assert!(h.find(Role::Button, "保存项目设置").is_none());

    h.app.state.settings_loaded = true;
    h.app.state.loaded_settings_project_id = "p1".into();
    h.frame();
    assert!(h.find(Role::Button, "保存项目设置").is_some());
    assert!(!h.get(Role::Button, "保存项目设置").node.is_disabled());
}

fn drain_sync(ctx: &Context, state: &mut AppState) {
    for _ in 0..16 {
        let drained = ctx.bridge.drain(state);
        let mut dispatched = false;
        while let Some((action, arg)) = state.pending_actions.pop_front() {
            dispatched = true;
            trigger_action(ctx, state, &action, &arg);
        }
        if drained == 0 && !dispatched {
            break;
        }
    }
}

async fn run_action(ctx: &Context, state: &mut AppState, action: &str, argument: &str) {
    trigger_action(ctx, state, action, argument);
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            drain_sync(ctx, state);
            if ctx.active_actions.load(Ordering::Acquire) == 0 {
                tokio::time::sleep(Duration::from_millis(2)).await;
                drain_sync(ctx, state);
                if ctx.active_actions.load(Ordering::Acquire) == 0 {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("action {action:?} timed out"));
    assert!(
        state.error.is_empty(),
        "action {action:?} failed: {}",
        state.error
    );
}

fn project_context(
    host: Application,
    tools: ToolPaths,
    runtime: &tokio::runtime::Runtime,
    project_id: &str,
) -> Context {
    Context {
        host: Arc::new(RwLock::new(host)),
        bridge: Arc::new(UiBridge::default()),
        session: Arc::new(Mutex::new(UiSession {
            requested_project: project_id.into(),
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
    }
}

#[test]
#[ignore = "Requires prepared NativeAOT and portable Python tools."]
fn confirmed_adaptation_rechecks_source_on_a_small_worker_stack() {
    use gamel10n_core::settings::ApiProfile;
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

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
    let ctx = project_context(host, tools, &runtime, &project.id);
    let mut state = AppState {
        ready: true,
        page: page::PROJECT,
        project_id: project.id,
        force_intelligent: true,
        budget: "300000".into(),
        ..AppState::default()
    };
    runtime.block_on(async {
        run_action(&ctx, &mut state, "confirm", modal::ADAPT).await;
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
        run_action(&ctx, &mut state, "adapt-dialog", "").await;
        assert_eq!(state.adaptation_objective, 0);
    });
}

#[test]
fn workbench_controllers_sync_selection_edits_review_and_positive_scroll_offsets() {
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    std::fs::create_dir(&game).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let tools = ToolPaths::new(root.path().join("tools"));
    let host = runtime
        .block_on(Application::open(root.path().join("data"), &tools))
        .unwrap();
    let project = runtime.block_on(host.add_project(&game)).unwrap();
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

    let ctx = project_context(host, tools, &runtime, &project.id);

    let mut state = AppState {
        ready: true,
        project_id: project.id.clone(),
        page: page::PROJECT,
        tab: project_tab::WORKBENCH,
        text_list_viewport_height: 540.0,
        ..AppState::default()
    };
    workbench_ui::set_kind_labels(&mut state);

    runtime.block_on(async {
        run_action(&ctx, &mut state, "texts", page_arg::FIRST).await;
        assert_eq!(state.text_total, 221);
        assert_eq!(state.texts.len(), 100);
        assert_eq!(state.texts[0].metadata, "对白 / 旁白");
        assert_eq!(state.texts[1].metadata, "ミナ · 对白 / 旁白");

        // Selection across pages & persistence
        run_action(&ctx, &mut state, "select-page", "").await;
        assert_eq!(state.selected_texts, 100);
        assert!(state.texts.iter().all(|r| r.selected));

        run_action(&ctx, &mut state, "texts", page_arg::NEXT).await;
        assert_eq!(state.offset, 100);
        run_action(&ctx, &mut state, "select-text", "line-100").await;
        assert_eq!(state.selected_texts, 101);
        assert!(state.texts[0].selected);

        // Editing, saving, stepping across page boundaries, and reviewing
        run_action(&ctx, &mut state, "texts", page_arg::FIRST).await;
        run_action(&ctx, &mut state, "edit-text", "line-099").await;
        state.editor_text = "确认校对后切换到下一页".into();
        state.editor_dirty = true;
        run_action(&ctx, &mut state, "review-next", "").await;
        assert_eq!(state.offset, 100);
        assert_eq!(state.editor_id, "line-100");
        let reviewed = ctx
            .app()
            .await
            .workbench_row(&project.id, "line-099")
            .await
            .unwrap();
        assert!(reviewed.reviewed);
        assert_eq!(reviewed.text.as_deref(), Some("确认校对后切换到下一页"));

        // locate-context clears all filters and sets positive CPUI scroll offset
        state.text_query = "line 145".into();
        run_action(&ctx, &mut state, "texts", page_arg::FIRST).await;
        assert_eq!(state.text_total, 1);
        run_action(&ctx, &mut state, "locate-context", "line-145").await;
        assert!(state.text_query.is_empty());
        assert_eq!(state.offset, 100);
        assert_eq!(state.editor_id, "line-145");
        let expected_mid = (45 - 2) as f32 * TEXT_ROW_HEIGHT;
        assert!(
            (state.text_scroll_y - expected_mid).abs() < 1.0,
            "expected positive CPUI scroll offset {expected_mid}, got {}",
            state.text_scroll_y
        );

        // Patch failure jump switches tab and filters to failed units
        state.tab = project_tab::PATCH;
        state.error = "缺少字形 U+C9C1".into();
        state.task_message = state.error.clone();
        crate::events::set_patch_failure_units(&mut state, &["line-137".into(), "line-219".into()]);
        state.locate_patch_failure();
        state.error.clear();
        drain_sync(&ctx, &mut state);
        run_action(&ctx, &mut state, "texts", page_arg::FIRST).await;
        assert_eq!(state.tab, project_tab::WORKBENCH);
        assert_eq!(state.text_total, 2);
        assert_eq!(state.editor_id, "line-137");

        // Adapter picker search parity
        let catalog = gamel10n_core::catalog::EngineCatalog::open(root.path()).unwrap();
        let proj_obj = serde_json::from_value(serde_json::json!({
            "schemaVersion": 2, "id": "fixture", "gameDirectory": root.path(), "name": "星海旅人",
            "analysis": {"adapterId": "vntextpatch-kirikiriks", "adapterVersion": "1.0.1"}
        }))
        .unwrap();
        crate::catalog_ui::show_adapter_picker(
            &mut state,
            catalog.project_adapters(&proj_obj).unwrap(),
        );
        assert_eq!(state.adapter_index, 0);
        assert_eq!(state.adapter_keys[0], "engine.vntextpatch-kirikiriks/1.0.1");
        state.search_adapters("Siglus");
        assert!(!state.adapter_keys.is_empty());
        assert!(
            state
                .adapter_items
                .iter()
                .all(|item| item.to_lowercase().contains("siglus"))
        );
        assert_eq!(state.adapter_index, -1);
        state.search_adapters("no-such-adapter");
        assert!(state.adapter_items.is_empty());
    });
}
