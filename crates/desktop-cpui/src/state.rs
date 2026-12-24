//! Central application UI state and data models mirroring `crates/desktop/ui/state.slint`.

use std::collections::VecDeque;

use crate::{
    token_ui,
    ui_contract::{
        NO_SELECTION, modal, page, page_arg, patch_install, project_filter, project_tab,
    },
};

pub const PROJECT_ROW_HEIGHT: f32 = 62.0;
pub const CATALOG_ROW_HEIGHT: f32 = 62.0;
pub const TEXT_ROW_HEIGHT: f32 = 108.0;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectRow {
    pub id: String,
    pub name: String,
    pub path: String,
    pub status: String,
    pub running: bool,
    pub review_running: bool,
    pub terminology_running: bool,
    pub terminology_ready: bool,
    pub failed: bool,
    pub completed: bool,
    pub pinned: bool,
    pub archived: bool,
    pub outdated: bool,
    pub selected: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextRow {
    pub id: String,
    pub location: String,
    pub source: String,
    pub translation: String,
    pub metadata: String,
    pub selected: bool,
    pub origin: i32,
    pub reviewed: bool,
    pub invalid: bool,
    pub failed: bool,
    pub candidate: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NamedRow {
    pub id: String,
    pub name: String,
    pub detail: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EngineRow {
    pub id: String,
    pub name: String,
    pub detail: String,
    pub enabled: bool,
    pub selected: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TermRow {
    pub source: String,
    pub target: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TermCandidateRow {
    pub source: String,
    pub target: String,
    pub category: String,
    pub count: i32,
    pub existing: String,
    pub selected: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TokenDisplay {
    pub text: String,
    pub exact: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LogMatch {
    pub count: i32,
    pub index: i32,
    pub start: i32,
    pub end: i32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CleanupRow {
    pub id: String,
    pub title: String,
    pub description: String,
    pub size: String,
    pub selected: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrashStageOption {
    pub id: i32,
    pub label: &'static str,
    pub tooltip: &'static str,
    pub description: &'static str,
}

pub const CRASH_STAGE_OPTIONS: &[CrashStageOption] = &[
    CrashStageOption {
        id: 1,
        label: "启动时",
        tooltip: "启动后立刻闪退、无响应或报错",
        description: "启动时",
    },
    CrashStageOption {
        id: 2,
        label: "标题/菜单",
        tooltip: "进入标题画面、系统菜单或设置界面时",
        description: "标题/菜单时",
    },
    CrashStageOption {
        id: 3,
        label: "剧情/对白",
        tooltip: "进入剧情或显示译文对白时",
        description: "进入剧情或显示对白时",
    },
    CrashStageOption {
        id: 4,
        label: "存档/读档",
        tooltip: "保存或读取存档时",
        description: "存档/读档时",
    },
    CrashStageOption {
        id: 5,
        label: "动画/过场",
        tooltip: "播放片头动画、过场或切换演出时",
        description: "播放动画或过场时",
    },
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FontSymptomRow {
    pub id: String,
    pub label: String,
    pub tooltip: String,
    pub selected: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FontSampleLineRow {
    pub id: String,
    pub text: String,
    pub detail: String,
    pub selected: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FontCharTile {
    pub ch: String,
    pub selected: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FontCharRow {
    pub tiles: Vec<FontCharTile>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SelectOption {
    pub key: String,
    pub label: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum QuestionType {
    #[default]
    Text,
    Single,
    Multiple,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AdaptationQuestionOption {
    pub id: String,
    pub label: String,
    pub selected: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MetricGroupRow {
    pub label: String,
    pub detail: String,
    pub value: String,
    pub share: String,
    pub exact: String,
    pub fraction: f32,
    pub uncached_fraction: f32,
    pub cached_fraction: f32,
    pub output_fraction: f32,
    pub project_id: String,
    pub can_open: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConsumptionRow {
    pub timestamp: String,
    pub project_name: String,
    pub project_id: String,
    pub can_open: bool,
    pub task_label: String,
    pub task_tone: i32,
    pub status_label: String,
    pub status_tone: i32,
    pub configuration: String,
    pub tokens_summary: String,
    pub tokens_detail: String,
    pub tokens_exact: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TokenPoint {
    pub label: String,
    pub axis_label: String,
    pub detail: String,
    pub total: String,
    pub uncached: String,
    pub cached: String,
    pub output: String,
    pub x: f32,
    pub primary_y: f32,
    pub secondary_y: f32,
    pub tertiary_y: f32,
    pub primary_known: bool,
    pub secondary_known: bool,
    pub tertiary_known: bool,
    pub primary_partial: bool,
    pub secondary_partial: bool,
    pub tertiary_partial: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TokenSegment {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
    pub series: i32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MetricTick {
    pub label: String,
    pub fraction: f32,
}

/// Complete reactive UI state matching Slint's `export global App`.
#[derive(Clone, Debug)]
pub struct AppState {
    // Metrics
    pub metric_groups: Vec<MetricGroupRow>,
    pub token_points: Vec<TokenPoint>,
    pub token_segments: Vec<TokenSegment>,
    pub token_ticks: Vec<MetricTick>,
    pub token_chart_known: bool,
    pub token_chart_mode: i32,
    pub consumption_rows: Vec<ConsumptionRow>,
    pub metrics_all_models: Vec<(String, String)>,
    pub metrics_all_projects: Vec<(String, String)>,
    pub metrics_model_options: Vec<SelectOption>,
    pub metrics_project_options: Vec<SelectOption>,
    pub metrics_model_key: String,
    pub metrics_model_label: String,
    pub metrics_project_key: String,
    pub metrics_project_label: String,
    pub metrics_task_index: i32,
    pub metrics_date_range: i32,
    pub metrics_from: String,
    pub metrics_through: String,
    pub metrics_dimension: i32,
    pub metrics_measure: i32,
    pub metrics_tab: i32,
    pub metrics_offset: i32,
    pub metrics_page_size: i32,
    pub metrics_total: i32,
    pub metrics_loading: bool,
    pub metrics_error: String,
    pub metrics_total_value: String,
    pub metrics_total_sub: String,
    pub metrics_total_exact: String,
    pub metrics_uncached_value: String,
    pub metrics_uncached_sub: String,
    pub metrics_uncached_exact: String,
    pub metrics_cached_value: String,
    pub metrics_cached_sub: String,
    pub metrics_cached_exact: String,
    pub metrics_output_value: String,
    pub metrics_output_sub: String,
    pub metrics_output_exact: String,
    pub metrics_notice: String,
    pub metrics_empty: String,

    // Projects & Lists
    pub projects: Vec<ProjectRow>,
    pub project_scroll_y: f32,
    pub pending_project_scroll_y: Option<f32>,
    pub texts: Vec<TextRow>,
    pub apis: Vec<NamedRow>,
    pub primary_chain: Vec<NamedRow>,
    pub fallback_chain: Vec<NamedRow>,
    pub available_translation_apis: Vec<NamedRow>,
    pub available_translation_api_names: Vec<String>,
    pub translation_api_inherited: bool,
    pub primary_concurrency: i32,
    pub engines: Vec<EngineRow>,
    pub versions: Vec<NamedRow>,
    pub adapter_all_rows: Vec<(String, String, String)>,
    pub adapter_search_query: String,
    pub adapter_items: Vec<String>,
    pub adapter_keys: Vec<String>,
    pub adapter_index: i32,
    pub games: Vec<NamedRow>,
    pub knowledge: Vec<NamedRow>,
    pub knowledge_origins: Vec<NamedRow>,
    pub catalog_scroll_y: f32,
    pub pending_catalog_scroll_y: Option<f32>,
    pub terms: Vec<TermRow>,
    pub api_names: Vec<String>,
    pub repair_api_names: Vec<String>,
    pub resources: Vec<String>,
    pub data_directory: String,
    pub can_add_app_bundle: bool,
    pub software_version: String,
    pub build_git_hash: String,
    pub repository_url: String,
    pub software_license: String,

    // Navigation & Project Header
    pub page: i32,
    pub tab: i32,
    pub project_id: String,
    pub project_name: String,
    pub project_path: String,
    pub project_files_path: String,
    pub project_pinned: bool,
    pub project_archived: bool,
    pub project_completed: bool,
    pub rename_draft: String,

    // Launch
    pub launch_executable: String,
    pub launch_arguments: String,
    pub launch_directory: String,
    pub launch_revision: String,
    pub launch_conflict_revision: String,
    pub launch_conflict_action: String,
    pub launch_summary: String,
    pub default_launch_method: i32,
    pub launch_methods: Vec<String>,
    pub project_launch_methods: Vec<String>,
    pub locale_emulator_path: String,
    pub project_launch_method: i32,
    pub launch_reason: String,
    pub has_launch_path: bool,
    pub launch_can_run: bool,
    pub launch_candidates: Vec<String>,
    pub launch_candidate_index: i32,

    // Sidebar filter & multi-selection
    pub project_query: String,
    pub project_filter: i32,
    pub project_list_empty: String,
    pub project_hidden_matches: i32,
    pub project_hidden_target_filter: i32,
    pub project_hidden_target_label: String,
    pub multi_projects: bool,
    pub selected_projects: i32,

    // Global task & preview translation state
    pub ready: bool,
    pub adding_game: bool,
    pub loading: bool,
    pub busy: bool,
    pub translation_preview: bool,
    pub has_saved_text: bool,
    pub preview_translation_running: bool,
    pub preview_translation_resumable: bool,
    pub has_preview_translated: bool,
    pub auto_install_after_adapt: bool,
    pub preview_translation_message: String,
    pub preview_translation_progress: f32,
    pub preview_translation_rate: String,
    pub preview_provider_progress: String,
    pub preview_translation_usage: TokenDisplay,
    pub activity: String,
    pub status: String,
    pub counts: String,
    pub task_message: String,
    pub patch_failure_unit_ids: Vec<String>,
    pub only_patch_failure: bool,
    pub task_operation: String,
    pub task_rate: String,
    pub task_provider_progress: String,
    pub task_usage: TokenDisplay,
    pub task_api_summary: String,
    pub error: String,
    pub progress: f32,
    pub log_text: String,

    // Recognition & Adaptation
    pub recognition: String,
    pub recognition_engine: String,
    pub recognition_adapter: String,
    pub recognition_ready: bool,
    pub recognition_running: bool,
    pub can_resume_adaptation: bool,
    pub adaptation_stopped: bool,
    pub recognition_warnings: String,
    pub recognition_failure_title: String,
    pub recognition_failure_message: String,
    pub recognition_failure_next_action: String,
    pub recognition_diagnostics: String,
    pub warnings: String,
    pub adaptation_progress: String,
    pub adaptation_running: bool,
    pub adaptation_result_title: String,
    pub adaptation_summary: String,
    pub adaptation_next_action: String,
    pub adaptation_blocker: String,
    pub adaptation_question: String,
    pub adaptation_answer: String,
    pub adaptation_question_type: QuestionType,
    pub adaptation_question_required: bool,
    pub adaptation_question_options: Vec<AdaptationQuestionOption>,
    pub adaptation_pending_coverage: String,
    pub adaptation_runtime_checks: String,
    pub adaptation_validation: String,
    pub adaptation_notes: String,
    pub adaptation_objective: i32,
    pub repair_issue: i32,
    pub repair_launch_choice: i32,
    pub repair_launch_app_label: String,
    pub crash_stage: i32,

    // Font feedback picker
    pub font_symptoms: Vec<FontSymptomRow>,
    pub font_sample_query: String,
    pub font_sample_loading: bool,
    pub font_sample_from_patch: bool,
    pub font_sample_offset: i32,
    pub font_sample_total: i32,
    pub font_sample_unfiltered_total: i32,
    pub font_sample_page_label: String,
    pub font_sample_lines: Vec<FontSampleLineRow>,
    pub font_char_rows: Vec<FontCharRow>,
    pub font_char_truncated: bool,
    pub font_selected_rows: Vec<FontCharRow>,
    pub font_selected_count: i32,
    pub font_selected_lines: i32,
    pub feedback_built_path: String,
    pub feedback_installed_path: String,
    pub feedback_build_choice: i32,
    pub force_intelligent: bool,
    pub adaptation_usage: TokenDisplay,

    // Review
    pub review_summary: String,
    pub review_summary_usage: TokenDisplay,
    pub has_review_evidence: bool,
    pub review_running: bool,
    pub review_message: String,
    pub review_usage: TokenDisplay,

    // Workbench
    pub text_query: String,
    pub resource_filter: i32,
    pub kind_labels: Vec<String>,
    pub kind_filter: i32,
    pub status_filter: i32,
    pub only_selected: bool,
    pub selected_texts: i32,
    pub selection_busy: bool,
    pub text_total: i32,
    pub offset: i32,
    pub shown: i32,
    pub editor_id: String,
    pub editor_location: String,
    pub editor_source: String,
    pub editor_context: String,
    pub editor_text: String,
    pub editor_draft: String,
    pub editor_status: String,
    pub editor_origin: i32,
    pub editor_invalid: bool,
    pub editor_validation: String,
    pub editor_has_issues: bool,
    pub editor_reviewed: bool,
    pub editor_dirty: bool,
    pub editor_editable: bool,
    pub text_scroll_y: f32,
    pub pending_text_scroll_y: Option<f32>,
    pub text_list_viewport_height: f32,
    pub editor_scroll_y: f32,
    pub pending_editor_scroll_y: Option<f32>,
    pub candidate: String,

    // Patch & Cleanup
    pub patch_summary: String,
    pub patch_path: String,
    pub patch_install_state: i32,
    pub patch_install_summary: String,
    pub patch_latest_not_installed: bool,
    pub patch_adapter_rebuild_needed: bool,
    pub patch_installed_adapter_outdated: bool,
    pub patch_pending_changes: i32,
    pub patch_diff_against_installed: bool,
    pub patch_diff_summary: String,
    pub patch_diff_invalid: i32,
    pub patch_launch: String,
    pub runtime_check: String,
    pub patch_scope: i32,
    pub runtime_note: String,
    pub cleanup_items: Vec<CleanupRow>,
    pub cleanup_loading: bool,
    pub cleanup_patch: String,
    pub cleanup_project_id: String,
    pub source_materials_cleared: bool,

    // Settings & APIs
    pub analysis_index: i32,
    pub repair_index: i32,
    pub chain_index: i32,
    pub candidate_api_index: i32,
    pub loaded_analysis_index: i32,
    pub loaded_settings_project_id: String,
    pub settings_loaded: bool,
    pub loaded_repair_index: i32,
    pub budget: String,
    pub loaded_budget: String,
    pub language: String,
    pub style: String,
    pub terminology: String,
    pub terminology_edited: bool,
    pub terminology_is_object: bool,
    pub terminology_count: i32,
    pub has_json_batch_api: bool,
    pub terminology_extracting: bool,
    pub terminology_extract_api: String,
    pub terminology_ready_count: i32,
    pub terminology_extract_summary: String,
    pub terminology_extract_message: String,
    pub terminology_extract_failed: bool,
    pub terminology_candidates: Vec<TermCandidateRow>,
    pub terminology_selected_count: i32,
    pub term_draft_source: String,
    pub term_draft_target: String,
    pub editor_speaker: String,
    pub terminology_affected_count: i32,
    pub batch_size: i32,
    pub concurrency: i32,
    pub isolation_supported: bool,
    pub isolate_llm_execution: bool,
    pub api_id: String,
    pub api_copying: bool,
    pub api_testing: bool,
    pub api_test_result: String,
    pub api_test_failed: bool,
    pub api_name: String,
    pub api_endpoint: String,
    pub api_model: String,
    pub api_key: String,
    pub api_key_edited: bool,
    pub api_remember_key: bool,
    pub api_protocol: i32,
    pub api_format: i32,
    pub api_reasoning: i32,
    pub api_reasoning_custom: String,
    pub api_output_tokens: String,
    pub api_concurrency: i32,

    // Catalog
    pub catalog_query: String,
    pub catalog_sort: i32,
    pub catalog_filter: i32,
    pub catalog_enabled_filter: i32,
    pub catalog_multi: bool,
    pub catalog_offset: i32,
    pub catalog_total: i32,
    pub engine_id: String,
    pub engine_name: String,
    pub engine_deletable: bool,
    pub engine_delete_target: String,
    pub version_delete_target: String,
    pub engine_summary: String,
    pub engine_enabled: bool,
    pub engine_tab: i32,
    pub version_id: String,
    pub version_detail: String,
    pub verification_project_names: Vec<String>,
    pub verification_project_ids: Vec<String>,
    pub verification_project_index: i32,
    pub knowledge_id: String,
    pub knowledge_content: String,
    pub knowledge_enabled: bool,
    pub compatible_query: String,

    // Modal
    pub modal: String,
    pub modal_title: String,
    pub modal_message: String,
    pub patch_text_offset: i32,
    pub patch_text_total: i32,
    pub patch_text_loading: bool,
    pub instruction: String,
    pub delete_files: bool,
    pub new_directory: String,
    pub migrate_data: bool,

    // Action & host command queues
    pub pending_actions: VecDeque<(String, String)>,
    pub pending_insert_term: Option<String>,
    pub pending_attention: bool,
    pub quit_requested: bool,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            metric_groups: Vec::new(),
            token_points: Vec::new(),
            token_segments: Vec::new(),
            token_ticks: Vec::new(),
            token_chart_known: false,
            token_chart_mode: 0,
            consumption_rows: Vec::new(),
            metrics_all_models: Vec::new(),
            metrics_all_projects: Vec::new(),
            metrics_model_options: Vec::new(),
            metrics_project_options: Vec::new(),
            metrics_model_key: String::new(),
            metrics_model_label: "全部模型".into(),
            metrics_project_key: String::new(),
            metrics_project_label: "全部游戏".into(),
            metrics_task_index: 0,
            metrics_date_range: 0,
            metrics_from: String::new(),
            metrics_through: String::new(),
            metrics_dimension: 0,
            metrics_measure: 0,
            metrics_tab: 0,
            metrics_offset: 0,
            metrics_page_size: 20,
            metrics_total: 0,
            metrics_loading: false,
            metrics_error: String::new(),
            metrics_total_value: String::new(),
            metrics_total_sub: String::new(),
            metrics_total_exact: String::new(),
            metrics_uncached_value: String::new(),
            metrics_uncached_sub: String::new(),
            metrics_uncached_exact: String::new(),
            metrics_cached_value: String::new(),
            metrics_cached_sub: String::new(),
            metrics_cached_exact: String::new(),
            metrics_output_value: String::new(),
            metrics_output_sub: String::new(),
            metrics_output_exact: String::new(),
            metrics_notice: String::new(),
            metrics_empty: String::new(),

            projects: Vec::new(),
            project_scroll_y: 0.0,
            pending_project_scroll_y: None,
            texts: Vec::new(),
            apis: Vec::new(),
            primary_chain: Vec::new(),
            fallback_chain: Vec::new(),
            available_translation_apis: Vec::new(),
            available_translation_api_names: Vec::new(),
            translation_api_inherited: false,
            primary_concurrency: 0,
            engines: Vec::new(),
            versions: Vec::new(),
            adapter_all_rows: Vec::new(),
            adapter_search_query: String::new(),
            adapter_items: Vec::new(),
            adapter_keys: Vec::new(),
            adapter_index: NO_SELECTION,
            games: Vec::new(),
            knowledge: Vec::new(),
            knowledge_origins: Vec::new(),
            catalog_scroll_y: 0.0,
            pending_catalog_scroll_y: None,
            terms: Vec::new(),
            api_names: Vec::new(),
            repair_api_names: Vec::new(),
            resources: Vec::new(),
            data_directory: String::new(),
            can_add_app_bundle: cfg!(target_os = "macos"),
            software_version: String::new(),
            build_git_hash: String::new(),
            repository_url: String::new(),
            software_license: String::new(),

            page: page::PROJECT,
            tab: project_tab::RECOGNITION,
            project_id: String::new(),
            project_name: String::new(),
            project_path: String::new(),
            project_files_path: String::new(),
            project_pinned: false,
            project_archived: false,
            project_completed: false,
            rename_draft: String::new(),

            launch_executable: String::new(),
            launch_arguments: String::new(),
            launch_directory: String::new(),
            launch_revision: String::new(),
            launch_conflict_revision: String::new(),
            launch_conflict_action: String::new(),
            launch_summary: String::new(),
            default_launch_method: 0,
            launch_methods: Vec::new(),
            project_launch_methods: Vec::new(),
            locale_emulator_path: String::new(),
            project_launch_method: 0,
            launch_reason: String::new(),
            has_launch_path: false,
            launch_can_run: false,
            launch_candidates: Vec::new(),
            launch_candidate_index: NO_SELECTION,

            project_query: String::new(),
            project_filter: project_filter::ALL,
            project_list_empty: String::new(),
            project_hidden_matches: 0,
            project_hidden_target_filter: 0,
            project_hidden_target_label: String::new(),
            multi_projects: false,
            selected_projects: 0,

            ready: false,
            adding_game: false,
            loading: false,
            busy: false,
            translation_preview: false,
            has_saved_text: false,
            preview_translation_running: false,
            preview_translation_resumable: false,
            has_preview_translated: false,
            auto_install_after_adapt: false,
            preview_translation_message: String::new(),
            preview_translation_progress: 0.0,
            preview_translation_rate: String::new(),
            preview_provider_progress: String::new(),
            preview_translation_usage: TokenDisplay::default(),
            activity: String::new(),
            status: "选择或添加游戏".into(),
            counts: String::new(),
            task_message: String::new(),
            patch_failure_unit_ids: Vec::new(),
            only_patch_failure: false,
            task_operation: String::new(),
            task_rate: String::new(),
            task_provider_progress: String::new(),
            task_usage: TokenDisplay::default(),
            task_api_summary: String::new(),
            error: String::new(),
            progress: 0.0,
            log_text: String::new(),

            recognition: String::new(),
            recognition_engine: String::new(),
            recognition_adapter: String::new(),
            recognition_ready: false,
            recognition_running: false,
            can_resume_adaptation: false,
            adaptation_stopped: false,
            recognition_warnings: String::new(),
            recognition_failure_title: String::new(),
            recognition_failure_message: String::new(),
            recognition_failure_next_action: String::new(),
            recognition_diagnostics: String::new(),
            warnings: String::new(),
            adaptation_progress: String::new(),
            adaptation_running: false,
            adaptation_result_title: String::new(),
            adaptation_summary: String::new(),
            adaptation_next_action: String::new(),
            adaptation_blocker: String::new(),
            adaptation_question: String::new(),
            adaptation_answer: String::new(),
            adaptation_question_type: QuestionType::Text,
            adaptation_question_required: true,
            adaptation_question_options: Vec::new(),
            adaptation_pending_coverage: String::new(),
            adaptation_runtime_checks: String::new(),
            adaptation_validation: String::new(),
            adaptation_notes: String::new(),
            adaptation_objective: 0,
            repair_issue: 3,
            repair_launch_choice: 0,
            repair_launch_app_label: String::new(),
            crash_stage: 0,

            font_symptoms: Vec::new(),
            font_sample_query: String::new(),
            font_sample_loading: false,
            font_sample_from_patch: false,
            font_sample_offset: 0,
            font_sample_total: 0,
            font_sample_unfiltered_total: 0,
            font_sample_page_label: String::new(),
            font_sample_lines: Vec::new(),
            font_char_rows: Vec::new(),
            font_char_truncated: false,
            font_selected_rows: Vec::new(),
            font_selected_count: 0,
            font_selected_lines: 0,
            feedback_built_path: String::new(),
            feedback_installed_path: String::new(),
            feedback_build_choice: 0,
            force_intelligent: false,
            adaptation_usage: TokenDisplay::default(),

            review_summary: String::new(),
            review_summary_usage: TokenDisplay::default(),
            has_review_evidence: false,
            review_running: false,
            review_message: String::new(),
            review_usage: TokenDisplay::default(),

            text_query: String::new(),
            resource_filter: 0,
            kind_labels: Vec::new(),
            kind_filter: 0,
            status_filter: 0,
            only_selected: false,
            selected_texts: 0,
            selection_busy: false,
            text_total: 0,
            offset: 0,
            shown: 0,
            editor_id: String::new(),
            editor_location: String::new(),
            editor_source: String::new(),
            editor_context: String::new(),
            editor_text: String::new(),
            editor_draft: String::new(),
            editor_status: String::new(),
            editor_origin: 0,
            editor_invalid: false,
            editor_validation: String::new(),
            editor_has_issues: false,
            editor_reviewed: false,
            editor_dirty: false,
            editor_editable: true,
            text_scroll_y: 0.0,
            pending_text_scroll_y: None,
            text_list_viewport_height: 0.0,
            editor_scroll_y: 0.0,
            pending_editor_scroll_y: None,
            candidate: String::new(),

            patch_summary: String::new(),
            patch_path: String::new(),
            patch_install_state: patch_install::NOT_INSTALLED,
            patch_install_summary: String::new(),
            patch_latest_not_installed: false,
            patch_adapter_rebuild_needed: false,
            patch_installed_adapter_outdated: false,
            patch_pending_changes: 0,
            patch_diff_against_installed: false,
            patch_diff_summary: String::new(),
            patch_diff_invalid: 0,
            patch_launch: String::new(),
            runtime_check: String::new(),
            patch_scope: 0,
            runtime_note: String::new(),
            cleanup_items: Vec::new(),
            cleanup_loading: false,
            cleanup_patch: String::new(),
            cleanup_project_id: String::new(),
            source_materials_cleared: false,

            analysis_index: NO_SELECTION,
            repair_index: 0,
            chain_index: NO_SELECTION,
            candidate_api_index: NO_SELECTION,
            loaded_analysis_index: NO_SELECTION,
            loaded_settings_project_id: String::new(),
            settings_loaded: false,
            loaded_repair_index: 0,
            budget: "1000000".into(),
            loaded_budget: "1000000".into(),
            language: "简体中文".into(),
            style: "自然流畅，保留人物语气、情绪和原文含义。".into(),
            terminology: String::new(),
            terminology_edited: false,
            terminology_is_object: false,
            terminology_count: 0,
            has_json_batch_api: false,
            terminology_extracting: false,
            terminology_extract_api: String::new(),
            terminology_ready_count: 0,
            terminology_extract_summary: String::new(),
            terminology_extract_message: String::new(),
            terminology_extract_failed: false,
            terminology_candidates: Vec::new(),
            terminology_selected_count: 0,
            term_draft_source: String::new(),
            term_draft_target: String::new(),
            editor_speaker: String::new(),
            terminology_affected_count: 0,
            batch_size: 50,
            concurrency: 2,
            isolation_supported: false,
            isolate_llm_execution: false,
            api_id: String::new(),
            api_copying: false,
            api_testing: false,
            api_test_result: String::new(),
            api_test_failed: false,
            api_name: String::new(),
            api_endpoint: String::new(),
            api_model: String::new(),
            api_key: String::new(),
            api_key_edited: false,
            api_remember_key: true,
            api_protocol: 0,
            api_format: 0,
            api_reasoning: 0,
            api_reasoning_custom: String::new(),
            api_output_tokens: String::new(),
            api_concurrency: 1,

            catalog_query: String::new(),
            catalog_sort: 0,
            catalog_filter: 0,
            catalog_enabled_filter: 0,
            catalog_multi: false,
            catalog_offset: 0,
            catalog_total: 0,
            engine_id: String::new(),
            engine_name: String::new(),
            engine_deletable: false,
            engine_delete_target: String::new(),
            version_delete_target: String::new(),
            engine_summary: String::new(),
            engine_enabled: false,
            engine_tab: 0,
            version_id: String::new(),
            version_detail: String::new(),
            verification_project_names: Vec::new(),
            verification_project_ids: Vec::new(),
            verification_project_index: 0,
            knowledge_id: String::new(),
            knowledge_content: String::new(),
            knowledge_enabled: false,
            compatible_query: String::new(),

            modal: String::new(),
            modal_title: String::new(),
            modal_message: String::new(),
            patch_text_offset: 0,
            patch_text_total: 0,
            patch_text_loading: false,
            instruction: String::new(),
            delete_files: false,
            new_directory: String::new(),
            migrate_data: true,

            pending_actions: VecDeque::new(),
            pending_insert_term: None,
            pending_attention: false,
            quit_requested: false,
        }
    }
}

impl AppState {
    pub fn invoke_action(&mut self, action: impl Into<String>, argument: impl Into<String>) {
        self.pending_actions
            .push_back((action.into(), argument.into()));
    }

    pub fn has_workbench_text(&self) -> bool {
        self.translation_preview || self.has_saved_text
    }

    pub fn can_start_translation(&self) -> bool {
        !self.preview_translation_running
            && (!self.busy
                || ((self.task_operation == "adapt" || self.task_operation == "recognize")
                    && (self.translation_preview || self.preview_translation_resumable)))
    }

    pub fn can_auto_install_after_adapt(&self) -> bool {
        self.recognition_running
            && (self.has_preview_translated
                || self.preview_translation_running
                || self.auto_install_after_adapt)
    }

    pub fn can_extract_terminology(&self) -> bool {
        self.has_workbench_text()
            && self.has_json_batch_api
            && !self.terminology_extracting
            && (!self.busy || self.task_operation == "adapt" || self.task_operation == "recognize")
    }

    pub fn can_locate_patch_failure(&self) -> bool {
        !self.patch_failure_unit_ids.is_empty()
            && !self.error.is_empty()
            && self.error == self.task_message
    }

    pub fn locate_patch_failure(&mut self) {
        if self.can_locate_patch_failure() {
            self.page = page::PROJECT;
            self.tab = project_tab::WORKBENCH;
            self.modal.clear();
            self.text_query.clear();
            self.resource_filter = 0;
            self.kind_filter = 0;
            self.status_filter = 0;
            self.only_selected = false;
            self.only_patch_failure = true;
            self.invoke_action("texts", page_arg::FIRST);
        }
    }

    pub fn task_api(&self) -> &str {
        crate::recognition_ui::task_api(&self.task_operation, &self.task_api_summary)
    }

    pub fn resume_adaptation_enabled(&self) -> bool {
        self.can_resume_adaptation
            && !self.recognition_running
            && !self.review_running
            && (!self.busy
                || (self.preview_translation_running && self.task_operation == "translate"))
    }

    pub fn adaptation_awaiting_input(&self) -> bool {
        self.can_resume_adaptation
            && !self.recognition_running
            && !self.adaptation_question.is_empty()
    }

    pub fn select_adaptation_objective(&mut self, goal: i32) {
        if goal != self.adaptation_objective {
            self.instruction.clear();
            self.adaptation_objective = goal;
        }
    }

    pub fn can_review_engine(&self) -> bool {
        !self.review_running
            && self.recognition_ready
            && !self.recognition_running
            && !self.can_resume_adaptation
            && self.has_review_evidence
            && !(self.busy
                && (self.task_operation == "adapt" || self.task_operation == "recognize"))
    }

    pub fn can_install_patch(&self) -> bool {
        !self.busy && !self.patch_path.is_empty() && !self.project_path.is_empty()
    }

    pub fn can_rebuild_install_patch(&self) -> bool {
        !self.busy
            && !self.recognition.is_empty()
            && !self.source_materials_cleared
            && !self.project_path.is_empty()
    }

    pub fn cleanup_selected(&self) -> bool {
        self.cleanup_items.len() == 4 && self.cleanup_items.iter().any(|item| item.selected)
    }

    pub fn settings_project_id(&self) -> &str {
        if self.page == page::PROJECT {
            &self.project_id
        } else {
            ""
        }
    }

    pub fn settings_ready(&self) -> bool {
        self.settings_loaded && self.loaded_settings_project_id == self.settings_project_id()
    }

    pub fn budget_preview(&self) -> TokenDisplay {
        token_ui::budget(&self.budget)
    }

    pub fn font_dialog_open(&self) -> bool {
        self.modal == modal::ADAPT || self.modal == modal::PATCH_REPAIR
    }

    pub fn set_project_scroll_y(&mut self, value: f32) {
        let clamped = value.max(0.0);
        self.project_scroll_y = clamped;
        self.pending_project_scroll_y = Some(clamped);
    }

    pub fn set_text_scroll_y(&mut self, value: f32) {
        let clamped = value.max(0.0);
        self.text_scroll_y = clamped;
        self.pending_text_scroll_y = Some(clamped);
    }

    pub fn set_editor_scroll_y(&mut self, value: f32) {
        let clamped = value.max(0.0);
        self.editor_scroll_y = clamped;
        self.pending_editor_scroll_y = Some(clamped);
    }

    pub fn set_catalog_scroll_y(&mut self, value: f32) {
        let clamped = value.max(0.0);
        self.catalog_scroll_y = clamped;
        self.pending_catalog_scroll_y = Some(clamped);
    }

    pub fn search_adapters(&mut self, query: &str) {
        self.adapter_search_query = query.to_owned();
        let previous = usize::try_from(self.adapter_index)
            .ok()
            .and_then(|i| self.adapter_keys.get(i))
            .cloned();
        let needle = query.trim().to_lowercase();
        let mut keys = Vec::new();
        let mut items = Vec::new();
        let mut index = NO_SELECTION;
        for (key, label, search) in &self.adapter_all_rows {
            if !search.contains(&needle) {
                continue;
            }
            if previous.as_deref() == Some(key.as_str()) {
                index = keys.len() as i32;
            }
            keys.push(key.clone());
            items.push(label.clone());
        }
        self.adapter_items = items;
        self.adapter_keys = keys;
        self.adapter_index = index;
    }

    pub fn search_metrics_projects(&mut self, query: &str) {
        self.metrics_project_options =
            crate::metrics_ui::filter_select_options(&self.metrics_all_projects, query);
    }

    pub fn search_metrics_models(&mut self, query: &str) {
        self.metrics_model_options =
            crate::metrics_ui::filter_select_options(&self.metrics_all_models, query);
    }
}
