#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod catalog_ui;
mod events;
mod font_feedback_ui;
mod launch_ui;
mod log_ui;
mod metrics_ui;
mod project_ui;
mod recognition_ui;
#[cfg(target_os = "macos")]
mod rendering;
mod settings_ui;
mod terminology_ui;
mod time_ui;
mod token_ui;
mod ui_contract;
#[cfg(test)]
mod ui_preview_tests;
mod window_redraw;
mod window_state;
#[cfg(test)]
mod workbench_tests;
mod workbench_ui;

use clap::Parser;
use gamel10n_core::{
    Application, CoreError, ToolPaths, catalog::EngineCatalog, default_data_directory,
    workbench::FILTER_ALL,
};
#[cfg(target_os = "macos")]
use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, Model, ModelRc, VecModel};
#[cfg(target_os = "macos")]
use std::{cell::Cell, rc::Rc};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::RwLock;
use ui_contract::{modal, page, page_arg, project_filter, project_tab};

pub(crate) const TASK_STOP_TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) const TASK_STOP_POLL_INTERVAL: Duration = Duration::from_millis(100);
const RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);
pub(crate) const REPOSITORY_URL: &str = env!("CARGO_PKG_REPOSITORY");
#[cfg(windows)]
pub(crate) const OPEN_COMMAND: &str = "explorer.exe";
#[cfg(target_os = "macos")]
pub(crate) const OPEN_COMMAND: &str = "open";
#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) const OPEN_COMMAND: &str = "xdg-open";

#[expect(
    clippy::todo,
    reason = "Slint generates unused component-embedding stubs."
)]
mod view {
    slint::include_modules!();
}
use view::{App, MainWindow, ProjectRow};

#[derive(Parser)]
struct Arguments {
    #[arg(long)]
    data_directory: Option<PathBuf>,
    #[arg(long)]
    tools_directory: Option<PathBuf>,
}

#[derive(Default)]
pub struct UiSession {
    pub api_test: Option<gamel10n_core::CancellationToken>,
    pub terminology_starting: BTreeSet<String>,
    pub terminology_drafts: BTreeMap<String, terminology_ui::TerminologyDraft>,
    pub terminology_open_review: Option<(String, u64)>,
    pub terminology_affected: BTreeMap<String, Vec<String>>,
    pub engine_selection: BTreeSet<String>,
    pub engine_selection_anchor: Option<String>,
    pub engine_visible_ids: Vec<String>,
    pub requested_project: String,
    pub project_selection: BTreeSet<String>,
    project_list_query: String,
    pub project_list_filter: i32,
    pub text_selection: BTreeMap<String, Arc<Vec<String>>>,
    pub workbench_views: BTreeMap<String, workbench_ui::WorkbenchView>,
    pub font_feedback: font_feedback_ui::FontFeedbackState,
}

#[derive(Clone)]
pub struct Context {
    pub host: Arc<RwLock<Application>>,
    pub window: slint::Weak<MainWindow>,
    pub session: Arc<Mutex<UiSession>>,
    pub catalog: Arc<Mutex<Option<EngineCatalog>>>,
    pub generation: Arc<AtomicU64>,
    pub edit_generation: Arc<AtomicU64>,
    pub root_generation: Arc<AtomicU64>,
    pub log_generation: Arc<AtomicU64>,
    pub switching: Arc<AtomicBool>,
    pub active_actions: Arc<AtomicUsize>,
    pub runtime: tokio::runtime::Handle,
    pub tools: ToolPaths,
}
impl Context {
    pub async fn app(&self) -> Application {
        self.host.read().await.clone()
    }
    pub fn update(&self, update: impl FnOnce(MainWindow) + Send + 'static) {
        let generation = self.root_generation.clone();
        let epoch = generation.load(Ordering::Relaxed);
        let _ = self.window.upgrade_in_event_loop(move |ui| {
            if generation.load(Ordering::Relaxed) == epoch {
                update(ui);
            }
        });
    }
    pub fn selection(&self, id: &str) -> Vec<String> {
        self.session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .text_selection
            .get(id)
            .map(|ids| ids.to_vec())
            .unwrap_or_default()
    }
    pub fn is_requested_project(&self, id: &str) -> bool {
        self.session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .requested_project
            == id
    }
    pub fn set_selection(&self, id: &str, ids: Vec<String>) {
        self.session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .text_selection
            .insert(id.into(), Arc::new(ids));
    }
    pub fn refresh_texts(&self, id: &str) {
        let id = id.to_owned();
        self.update(move |ui| {
            let app = ui.global::<App>();
            if app.get_project_id().as_str() == id
                && app.get_page() == page::PROJECT
                && app.get_tab() == project_tab::WORKBENCH
            {
                app.invoke_action("texts".into(), page_arg::REFRESH.into());
            }
        });
    }

    fn prepare_action(&self, ui: &MainWindow, action: &str, input: &mut UiInput) {
        let selection = workbench_ui::selection_action(action);
        let navigation = matches!(action, "project" | "project-reference" | "tab" | "navigate")
            || (action == "open"
                && input.page == page::PROJECT
                && matches!(input.argument.as_str(), "adapter" | "knowledge"));
        let list_navigation = action == "texts"
            && matches!(
                input.argument.as_str(),
                page_arg::FIRST | page_arg::NEXT | page_arg::PREVIOUS
            );
        // Stamp every action at the click, including actions that only refresh an existing view.
        input.view_revision = if navigation
            || matches!(action, "editor-step" | "review-next" | "locate-context")
            || action == "texts" && input.argument != page_arg::REFRESH
            || action == "metrics" && input.argument != "auto"
        {
            self.generation.fetch_add(1, Ordering::SeqCst) + 1
        } else {
            self.generation.load(Ordering::SeqCst)
        };
        input.editor_revision = if navigation
            || list_navigation
            || (action == "confirm" && input.argument != modal::INSTALL)
            || matches!(
                action,
                "edit-changed"
                    | "edit-text"
                    | "save-edit"
                    | "editor-step"
                    | "review-next"
                    | "locate-context"
                    | "unreview"
                    | "accept-candidate"
                    | "discard-candidate"
                    | "undo-edit"
                    | "translate"
                    | "candidate"
                    | "generate-patch"
                    | "rebuild-install-patch"
                    | "close"
            ) {
            self.edit_generation.fetch_add(1, Ordering::SeqCst) + 1
        } else {
            self.edit_generation.load(Ordering::SeqCst)
        };
        let app = ui.global::<App>();
        if action == "confirm" && input.argument == modal::VERSION_DELETE {
            input.engine_id = app.get_engine_delete_target().into();
            input.version_id = app.get_version_delete_target().into();
        }
        if selection {
            app.set_selection_busy(true);
            if action == "select-page" {
                input.visible_text_ids = app
                    .get_texts()
                    .iter()
                    .map(|row| row.id.to_string())
                    .collect();
            }
        }
        if input.page == page::PROJECT
            && input.tab == project_tab::WORKBENCH
            && (matches!(action, "editor-step" | "review-next" | "locate-context")
                || action == "texts" && (list_navigation || app.get_texts().row_count() == 0))
        {
            app.set_loading(true);
        }
    }
    pub fn show_error(&self, id: &str, message: String) {
        let id = id.to_string();
        self.update(move |ui| {
            let app = ui.global::<App>();
            if id.is_empty() || app.get_project_id().as_str() == id {
                app.set_error(message.into());
                app.set_loading(false);
                app.set_activity("".into());
            }
        });
    }
}

#[derive(Clone, Default)]
pub struct UiInput {
    pub auto_install_after_adapt: bool,
    pub metrics: metrics_ui::MetricsInput,
    pub view_revision: u64,
    pub editor_revision: u64,
    pub visible_text_ids: Vec<String>,
    pub text_scroll_y: f32,
    pub editor_scroll_y: f32,
    pub argument: String,
    pub project_id: String,
    pub editor_id: String,
    pub editor_text: String,
    pub editor_dirty: bool,
    pub text_query: String,
    pub resource_filter: String,
    pub kind_filter: String,
    pub status_filter: String,
    pub only_selected: bool,
    pub patch_failure_filter: Option<Vec<String>>,
    pub offset: usize,
    pub engine_id: String,
    pub version_id: String,
    pub knowledge_id: String,
    pub catalog_query: String,
    pub compatible_query: String,
    pub catalog_filter: i32,
    pub catalog_enabled_filter: i32,
    pub catalog_sort: i32,
    pub catalog_offset: i32,
    pub knowledge_enabled: bool,
    pub verification_project_id: String,
    pub project_query: String,
    pub project_filter: i32,
    pub rename_draft: String,
    pub page: i32,
    pub tab: i32,
    pub api_id: String,
    pub api_copying: bool,
    pub api_test_draft: bool,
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
    pub analysis_index: i32,
    pub repair_index: i32,
    pub chain_index: i32,
    pub candidate_api_id: String,
    pub chain: Vec<String>,
    pub primary_profile_count: usize,
    pub loaded_analysis_index: i32,
    pub loaded_repair_index: i32,
    pub budget: String,
    pub loaded_budget: String,
    pub language: String,
    pub style: String,
    pub terminology: String,
    pub terminology_edited: bool,
    pub terminology_is_object: bool,
    pub term_draft_source: String,
    pub term_draft_target: String,
    pub terminology_selected: Vec<(String, String)>,
    pub batch_size: i32,
    pub concurrency: i32,
    pub isolate_llm_execution: bool,
    pub instruction: String,
    pub adaptation_answer: String,
    pub adaptation_question_type: String,
    pub adaptation_question_prompt: String,
    pub adaptation_question_required: bool,
    pub adaptation_question_options: Vec<(String, String)>,
    pub adaptation_objective: i32,
    pub repair_issue: i32,
    pub repair_launch_choice: i32,
    pub crash_stage: Option<String>,
    pub feedback_patch: String,
    pub feedback_manual_latest: bool,
    pub font_feedback_patch: Option<String>,
    pub force_intelligent: bool,
    pub delete_files: bool,
    pub cleanup_categories: Vec<gamel10n_core::cleanup::CleanupCategory>,
    pub cleanup_patch: Option<PathBuf>,
    pub cleanup_project_id: String,
    pub new_directory: String,
    pub migrate_data: bool,
    pub patch_scope: i32,
    pub patch_path: String,
    pub runtime_note: String,
    pub launch_executable: String,
    pub default_launch_method: i32,
    pub locale_emulator_path: String,
    pub launch_arguments: String,
    pub launch_directory: String,
    pub launch_revision: String,
    pub launch_conflict_revision: String,
    pub launch_conflict_action: String,
}
impl UiInput {
    fn capture(ui: &MainWindow, argument: String) -> Self {
        let a = ui.global::<App>();
        Self {
            metrics: metrics_ui::MetricsInput::capture(&a),
            view_revision: 0,
            editor_revision: 0,
            auto_install_after_adapt: a.get_auto_install_after_adapt(),
            visible_text_ids: Vec::new(),
            text_scroll_y: a.get_text_scroll_y(),
            editor_scroll_y: a.get_editor_scroll_y(),
            argument,
            project_id: a.get_project_id().into(),
            editor_id: a.get_editor_id().into(),
            editor_text: a.get_editor_text().into(),
            editor_dirty: a.get_editor_dirty(),
            text_query: a.get_text_query().into(),
            resource_filter: if a.get_resource_filter() > 0 {
                a.get_resources()
                    .row_data(a.get_resource_filter() as usize)
                    .unwrap_or_default()
                    .into()
            } else {
                String::new()
            },
            kind_filter: workbench_ui::kind_filters()
                .nth(a.get_kind_filter().max(0) as usize)
                .map_or(FILTER_ALL, |(key, _)| key)
                .into(),
            status_filter: workbench_ui::STATUS_FILTERS
                .get(a.get_status_filter().max(0) as usize)
                .unwrap_or(&FILTER_ALL)
                .to_string(),
            only_selected: a.get_only_selected(),
            patch_failure_filter: a.get_only_patch_failure().then(|| {
                a.get_patch_failure_unit_ids()
                    .iter()
                    .map(Into::into)
                    .collect()
            }),
            offset: a.get_offset().max(0) as usize,
            engine_id: a.get_engine_id().into(),
            version_id: a.get_version_id().into(),
            knowledge_id: a.get_knowledge_id().into(),
            catalog_query: a.get_catalog_query().into(),
            compatible_query: a.get_compatible_query().into(),
            catalog_filter: a.get_catalog_filter(),
            catalog_enabled_filter: a.get_catalog_enabled_filter(),
            catalog_sort: a.get_catalog_sort(),
            catalog_offset: a.get_catalog_offset(),
            knowledge_enabled: a.get_knowledge_enabled(),
            verification_project_id: a
                .get_verification_project_ids()
                .row_data(a.get_verification_project_index().max(0) as usize)
                .unwrap_or_default()
                .into(),
            project_query: a.get_project_query().into(),
            project_filter: a.get_project_filter(),
            rename_draft: a.get_rename_draft().into(),
            page: a.get_page(),
            tab: a.get_tab(),
            api_id: a.get_api_id().into(),
            api_copying: a.get_api_copying(),
            api_test_draft: a.get_modal() == modal::API,
            api_name: a.get_api_name().into(),
            api_endpoint: a.get_api_endpoint().into(),
            api_model: a.get_api_model().into(),
            api_key: a.get_api_key().into(),
            api_key_edited: a.get_api_key_edited(),
            api_remember_key: a.get_api_remember_key(),
            api_protocol: a.get_api_protocol(),
            api_format: a.get_api_format(),
            api_reasoning: a.get_api_reasoning(),
            api_reasoning_custom: a.get_api_reasoning_custom().into(),
            api_output_tokens: a.get_api_output_tokens().into(),
            api_concurrency: a.get_api_concurrency(),
            analysis_index: a.get_analysis_index(),
            repair_index: a.get_repair_index(),
            chain_index: a.get_chain_index(),
            candidate_api_id: a
                .get_available_translation_apis()
                .row_data(a.get_candidate_api_index() as usize)
                .map(|row| row.id.to_string())
                .unwrap_or_default(),
            chain: a
                .get_primary_chain()
                .iter()
                .chain(a.get_fallback_chain().iter())
                .map(|r| r.id.to_string())
                .collect(),
            primary_profile_count: a.get_primary_chain().row_count(),
            loaded_analysis_index: a.get_loaded_analysis_index(),
            loaded_repair_index: a.get_loaded_repair_index(),
            budget: a.get_budget().into(),
            loaded_budget: a.get_loaded_budget().into(),
            language: a.get_language().into(),
            style: a.get_style().into(),
            terminology: a.get_terminology().into(),
            terminology_edited: a.get_terminology_edited(),
            terminology_is_object: a.get_terminology_is_object(),
            term_draft_source: a.get_term_draft_source().into(),
            term_draft_target: a.get_term_draft_target().into(),
            terminology_selected: if a.get_modal().as_str() == modal::TERMINOLOGY_EXTRACT {
                a.get_terminology_candidates()
                    .iter()
                    .filter(|row| row.selected)
                    .map(|row| (row.source.to_string(), row.target.to_string()))
                    .collect()
            } else {
                Vec::new()
            },
            batch_size: a.get_batch_size(),
            concurrency: a.get_concurrency(),
            isolate_llm_execution: a.get_isolate_llm_execution(),
            instruction: a.get_instruction().into(),
            adaptation_answer: a.get_adaptation_answer().into(),
            adaptation_question_type: a.get_adaptation_question_type().into(),
            adaptation_question_prompt: a.get_adaptation_question().into(),
            adaptation_question_required: a.get_adaptation_question_required(),
            adaptation_question_options: a
                .get_adaptation_question_options()
                .iter()
                .filter(|option| option.selected)
                .map(|option| (option.id.to_string(), option.label.to_string()))
                .collect(),
            adaptation_objective: a.get_adaptation_objective(),
            repair_issue: a.get_repair_issue(),
            repair_launch_choice: a.get_repair_launch_choice(),
            crash_stage: a
                .get_crash_stage_options()
                .iter()
                .find(|stage| stage.id == a.get_crash_stage())
                .map(|stage| stage.description.to_string()),
            feedback_patch: if a.get_feedback_build_choice() == 0
                && !a.get_feedback_installed_path().is_empty()
            {
                a.get_feedback_installed_path().into()
            } else {
                a.get_feedback_built_path().into()
            },
            feedback_manual_latest: a.get_feedback_build_choice() == 1,
            font_feedback_patch: (a.get_modal().as_str() == modal::PATCH_REPAIR).then(|| {
                if a.get_feedback_build_choice() == 0 && !a.get_feedback_installed_path().is_empty()
                {
                    a.get_feedback_installed_path().to_string()
                } else {
                    a.get_feedback_built_path().to_string()
                }
            })
            .filter(|path| !path.is_empty()),
            force_intelligent: a.get_force_intelligent(),
            delete_files: a.get_delete_files(),
            cleanup_categories: a
                .get_cleanup_items()
                .iter()
                .filter(|row| row.selected)
                .filter_map(|row| {
                    gamel10n_core::cleanup::CleanupCategory::ALL
                        .into_iter()
                        .find(|category| category.id() == row.id.as_str())
                })
                .collect(),
            cleanup_patch: (!a.get_cleanup_patch().is_empty())
                .then(|| PathBuf::from(a.get_cleanup_patch().as_str())),
            cleanup_project_id: a.get_cleanup_project_id().into(),
            new_directory: a.get_new_directory().into(),
            migrate_data: a.get_migrate_data(),
            patch_scope: a.get_patch_scope(),
            patch_path: a.get_patch_path().into(),
            runtime_note: a.get_runtime_note().into(),
            launch_executable: a.get_launch_executable().into(),
            default_launch_method: a.get_default_launch_method(),
            locale_emulator_path: a.get_locale_emulator_path().into(),
            launch_arguments: a.get_launch_arguments().into(),
            launch_directory: a.get_launch_directory().into(),
            launch_revision: a.get_launch_revision().into(),
            launch_conflict_revision: a.get_launch_conflict_revision().into(),
            launch_conflict_action: a.get_launch_conflict_action().into(),
        }
    }
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        let _ = rfd::MessageDialog::new()
            .set_title("GameL10n 启动失败")
            .set_description(error.to_string())
            .show();
        std::process::exit(1);
    }
}
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args = Arguments::parse();
    #[cfg(target_os = "macos")]
    let renderer = rendering::StartupRenderer::select()?;
    #[cfg(target_os = "macos")]
    let ui = MainWindow::new()?;
    let runtime = tokio::runtime::Runtime::new()?;
    let data = args.data_directory.unwrap_or_else(default_data_directory);
    let tools = match args.tools_directory {
        Some(root) => ToolPaths::new(root),
        None => ToolPaths::for_application()?,
    };
    let host = runtime.block_on(Application::open(data.clone(), &tools))?;
    #[cfg(not(target_os = "macos"))]
    let ui = MainWindow::new()?;
    let window_state = window_state::WindowState::install(ui.window());
    ui.global::<App>()
        .set_software_version(gamel10n_core::metrics::SOFTWARE_VERSION.into());
    ui.global::<App>()
        .set_build_git_hash(gamel10n_core::metrics::BUILD_GIT_HASH.into());
    ui.global::<App>()
        .set_repository_url(REPOSITORY_URL.into());
    ui.global::<App>()
        .set_software_license(env!("CARGO_PKG_LICENSE").into());
    ui.global::<App>()
        .on_format_token_budget(|input| token_ui::budget(&input));
    ui.global::<App>()
        .on_concise_text(|input| recognition_ui::concise_text(&input).into());
    ui.global::<App>().on_task_api_for(|operation, summary| {
        recognition_ui::task_api(&operation, &summary).into()
    });
    let context = Context {
        host: Arc::new(RwLock::new(host)),
        window: ui.as_weak(),
        session: Arc::new(Mutex::new(UiSession::default())),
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
    ui.global::<App>()
        .set_data_directory(data.display().to_string().into());
    ui.global::<App>().set_ready(true);
    install_actions(&ui, &context);
    let load_initial_view = {
        let ctx = context.clone();
        async move {
            events::connect(ctx.clone()).await;
            if let Err(error) = refresh_projects(&ctx, "").await {
                ctx.show_error("", error.to_string());
            }
            if let Err(error) = settings_ui::refresh(&ctx, None).await {
                ctx.show_error("", error.to_string());
            }
            if let Ok(settings) = ctx.app().await.settings().await
                && let Some(id) = settings.last_game_id
            {
                ctx.update(move |ui| {
                    ui.global::<App>()
                        .invoke_action("project".into(), id.into())
                });
            }
        }
    };
    #[cfg(target_os = "macos")]
    let window_initialized = Rc::new(Cell::new(false));
    #[cfg(target_os = "macos")]
    {
        let window = ui.as_weak();
        let handle = runtime.handle().clone();
        let window_initialized = window_initialized.clone();
        slint::spawn_local(async move {
            let Some(ui) = window.upgrade() else {
                return;
            };
            if ui.window().winit_window().await.is_err() {
                return;
            }
            window_initialized.set(true);
            handle.spawn(load_initial_view);
        })?;
    }
    #[cfg(not(target_os = "macos"))]
    runtime.spawn(load_initial_view);
    {
        let ctx = context.clone();
        let window_state = window_state.clone();
        ui.window().on_close_requested(move || {
            if ctx.switching.swap(true, Ordering::AcqRel) {
                return slint::CloseRequestResponse::KeepWindowShown;
            }
            let Some(ui) = ctx.window.upgrade() else {
                return slint::CloseRequestResponse::HideWindow;
            };
            window_state.capture(ui.window());
            let mut input = UiInput::capture(&ui, String::new());
            settings_ui::cancel_api_test(&ctx);
            ctx.prepare_action(&ui, "close", &mut input);
            ui.global::<App>().set_ready(false);
            ui.global::<App>()
                .set_activity("正在保存编辑并暂停后台任务…".into());
            let ctx = ctx.clone();
            ctx.runtime.clone().spawn(async move {
                let app = ctx.app().await;
                let flushed = workbench_ui::flush_editor(&ctx, &input).await;
                if !matches!(flushed, Ok(true)) {
                    ctx.switching.store(false, Ordering::Release);
                    ctx.update(|ui| {
                        let app = ui.global::<App>();
                        app.set_ready(true);
                        app.set_activity("".into());
                    });
                    if let Err(error) = flushed {
                        ctx.show_error(&input.project_id, error.to_string());
                    }
                    return;
                }
                let stopped = tokio::time::timeout(TASK_STOP_TIMEOUT, async {
                    loop {
                        if !app.cancel_all_tasks().await
                            && ctx.active_actions.load(Ordering::Acquire) == 0
                        {
                            break;
                        }
                        tokio::time::sleep(TASK_STOP_POLL_INTERVAL).await;
                    }
                })
                .await;
                if stopped.is_err() {
                    ctx.switching.store(false, Ordering::Release);
                    ctx.update(|ui| ui.global::<App>().set_ready(true));
                    ctx.show_error(
                        &input.project_id,
                        "后台操作仍在退出，程序暂未关闭。请稍后重试。".into(),
                    );
                    return;
                }
                let _ = slint::quit_event_loop();
            });
            slint::CloseRequestResponse::KeepWindowShown
        });
    }
    if let Err(error) = ui.run() {
        runtime.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);
        #[cfg(target_os = "macos")]
        if !window_initialized.get()
            && let Some(result) = renderer.retry(&error)
        {
            return Ok(result?);
        }
        return Err(error.into());
    }
    if let Err(error) = window_state.save() {
        eprintln!("无法保存窗口状态：{error}");
    }
    runtime.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);
    Ok(())
}

fn install_actions(ui: &MainWindow, context: &Context) {
    let font = if cfg!(windows) {
        "Microsoft YaHei UI"
    } else if cfg!(target_os = "macos") {
        "PingFang SC"
    } else {
        "sans-serif"
    };
    ui.set_interface_font(font.into());
    workbench_ui::set_kind_labels(&ui.global::<App>());
    ui.global::<App>()
        .set_can_add_app_bundle(cfg!(target_os = "macos"));
    font_feedback_ui::install_callbacks(ui, context);
    log_ui::install_callbacks(ui);
    let ctx = context.clone();
    ui.global::<App>().on_action(move |action, argument| {
        if ctx.switching.load(Ordering::Acquire) {
            return;
        }
        let Some(ui) = ctx.window.upgrade() else {
            return;
        };
        let mut input = UiInput::capture(&ui, argument.to_string());
        let action = action.to_string();
        if action == "terminology-draft-save" {
            terminology_ui::save_open_draft(&ctx, &ui);
            return;
        }
        // A background save or translation result must not supersede pending user navigation.
        if action == "texts"
            && input.argument == page_arg::REFRESH
            && ui.global::<App>().get_loading()
        {
            return;
        }
        if matches!(action.as_str(), "adapt" | "resume-adaptation") {
            recognition_ui::clear_failure(&ui.global::<App>());
        }
        if action == "project" {
            let mut session = ctx.session.lock().unwrap_or_else(|e| e.into_inner());
            if input.page == page::PROJECT
                && input.project_id == input.argument
                && session.requested_project == input.argument
            {
                return;
            }
            session.requested_project = input.argument.clone();
        }
        if workbench_ui::selection_action(&action) && ui.global::<App>().get_selection_busy() {
            return;
        }
        let pending_addition = if action == "browse" {
            let Some(pending) = PendingGameAddition::start(&ui) else {
                return;
            };
            Some(pending)
        } else {
            None
        };
        let pending_api_test = if action == "api-test" {
            let Some(pending) = settings_ui::PendingApiTest::start(&ctx, &ui) else {
                return;
            };
            Some(pending)
        } else {
            None
        };
        let pending_terminology = if action == "terminology-extract" {
            let Some(pending) =
                terminology_ui::TerminologyStartGuard::try_start(&ctx, &ui, &input.project_id)
            else {
                return;
            };
            Some(pending)
        } else {
            None
        };
        ctx.prepare_action(&ui, &action, &mut input);
        let ctx = ctx.clone();
        ctx.active_actions.fetch_add(1, Ordering::AcqRel);
        ctx.runtime.clone().spawn(async move {
            let _pending = PendingAction(ctx.active_actions.clone());
            let _addition = pending_addition;
            let _api_test = pending_api_test;
            let _terminology = pending_terminology;
            if let Err(error) = dispatch(&ctx, &action, &input).await {
                let app = ctx.app().await;
                let message = error.to_string();
                let state = app.task_state(&input.project_id).await;
                if matches!(
                    &error,
                    CoreError::Engine(gamel10n_engines::EngineError::Cancelled)
                ) || state
                    .as_ref()
                    .is_some_and(|s| !s.running && s.succeeded.is_none())
                    && message.contains("暂停")
                {
                    return;
                }
                if !state.as_ref().is_some_and(|s| s.message == message) {
                    let _ = app
                        .log_error(
                            if input.page == page::PROJECT {
                                &input.project_id
                            } else {
                                ""
                            },
                            &error,
                        )
                        .await;
                }
                if !state.as_ref().is_some_and(|state| {
                    !state.running
                        && state.succeeded == Some(false)
                        && recognition_ui::recognition_task(&state.operation)
                        && state.message == message
                }) {
                    ctx.show_error(&input.project_id, message);
                }
            }
        });
    });
}

struct PendingGameAddition(slint::Weak<MainWindow>);

impl PendingGameAddition {
    fn start(ui: &MainWindow) -> Option<Self> {
        let app = ui.global::<App>();
        if app.get_adding_game() {
            return None;
        }
        app.set_adding_game(true);
        Some(Self(ui.as_weak()))
    }
}

impl Drop for PendingGameAddition {
    fn drop(&mut self) {
        let _ = self.0.upgrade_in_event_loop(|ui| {
            ui.global::<App>().set_adding_game(false);
        });
    }
}

struct PendingAction(Arc<AtomicUsize>);
impl Drop for PendingAction {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

async fn dispatch(ctx: &Context, action: &str, input: &UiInput) -> Result<(), CoreError> {
    // Resolve the confirmation before awaiting a handler so it shares the same dispatcher frame.
    let mut confirmed;
    let (action, input) = if action == "confirm" {
        confirmed = input.clone();
        let action = match input.argument.as_str() {
            modal::API => "api-save",
            modal::LAUNCH => {
                if !input.launch_conflict_revision.is_empty() {
                    confirmed
                        .launch_revision
                        .clone_from(&input.launch_conflict_revision);
                    if input.launch_conflict_action == "launch-reset" {
                        "launch-reset"
                    } else {
                        "launch-save"
                    }
                } else {
                    "launch-save"
                }
            }
            modal::LAUNCH_OLD_PATCH => "launch-old-patch",
            modal::ADAPT | modal::PATCH_REPAIR => "adapt",
            modal::FULL_TRANSLATE_PROMPT => {
                confirmed.argument = "full-install".into();
                "translate"
            }
            modal::ADD_TERM => "add-term-save",
            modal::TERMINOLOGY_EXTRACT => "terminology-apply",
            modal::REMOVE => "remove",
            modal::RENAME_PROJECT => "rename-project",
            modal::PATCH => "generate-patch",
            modal::DIRECTORY => "switch-directory",
            modal::RETRANSLATE => {
                confirmed.argument = "retranslate".into();
                "translate"
            }
            modal::INSTALL => "install",
            modal::INSTALL_OVERWRITE => "install-overwrite",
            modal::RESTORE => "restore",
            modal::RESTORE_OVERWRITE => "restore-overwrite",
            modal::CLEANUP => "cleanup",
            modal::API_DELETE => "api-delete",
            modal::VERSION_DELETE => "version-delete",
            modal::VERIFY_VERSION => "verify-version-confirm",
            modal::BULK_REVIEW => "bulk-review-confirm",
            modal::RESUME_TRANSLATION => {
                confirmed.argument = "resume".into();
                "translate"
            }
            _ => return Ok(()),
        };
        if !matches!(
            input.argument.as_str(),
            modal::LAUNCH | modal::ADD_TERM | modal::TERMINOLOGY_EXTRACT | modal::RENAME_PROJECT
        ) {
            ctx.update(|ui| ui.global::<App>().set_modal("".into()));
        }
        (action, &confirmed)
    } else {
        (action, input)
    };
    if action == "switch-directory" {
        settings_ui::cancel_api_test(ctx);
    }
    if metrics_ui::handle(ctx, action, input).await?
        || launch_ui::handle(ctx, action, input).await?
        || terminology_ui::handle(ctx, action, input).await?
        || font_feedback_ui::handle(ctx, action, input).await?
        || settings_ui::handle(ctx, action, input).await?
        || catalog_ui::handle(ctx, action, input).await?
        || workbench_ui::handle(ctx, action, input).await?
        || project_ui::handle(ctx, action, input).await?
    {
        return Ok(());
    }
    Err(CoreError::InvalidData(format!("未知界面操作：{action}")))
}

pub async fn refresh_projects(ctx: &Context, query: &str) -> Result<(), CoreError> {
    let app = ctx.app().await;
    let query = query.to_owned();
    let active_filter = ctx
        .session
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .project_list_filter;
    let mut rows = Vec::new();
    let mut states = app.task_states().await;
    let mut in_progress_count = 0usize;
    let mut completed_count = 0usize;
    let mut archived_count = 0usize;
    for p in app.list_projects(&query).await {
        let state = states.remove(&p.id);
        let library = gamel10n_core::ProjectLibraryState::from_extra(&p.extra);
        let category = library.category(&p.extra);
        match category {
            gamel10n_core::ProjectCategory::InProgress => in_progress_count += 1,
            gamel10n_core::ProjectCategory::Completed => completed_count += 1,
            gamel10n_core::ProjectCategory::Archived => archived_count += 1,
        }
        let matches_filter = match active_filter {
            project_filter::IN_PROGRESS => {
                category == gamel10n_core::ProjectCategory::InProgress
            }
            project_filter::COMPLETED => category == gamel10n_core::ProjectCategory::Completed,
            project_filter::ARCHIVED => category == gamel10n_core::ProjectCategory::Archived,
            _ => category != gamel10n_core::ProjectCategory::Archived,
        };
        if !matches_filter {
            continue;
        }
        let status = recognition_ui::project_status(state.as_ref(), &p.extra);
        let failed = recognition_ui::project_failed(state.as_ref(), &p.extra);
        let running = state.as_ref().is_some_and(|s| s.running);
        let terminology = app.terminology_state(&p.id);
        let terminology_running = terminology.as_ref().is_some_and(|s| s.running);
        let terminology_ready = terminology
            .as_ref()
            .is_some_and(|s| s.pending_candidate_count() > 0);
        let completed = category == gamel10n_core::ProjectCategory::Completed;
        rows.push(ProjectRow {
            id: p.id.clone().into(),
            name: p.name.into(),
            path: p.game_directory.display().to_string().into(),
            running,
            review_running: app.review_running(&p.id),
            terminology_running,
            terminology_ready,
            failed,
            completed,
            pinned: library.pinned,
            archived: library.archived,
            outdated: library.patch_outdated && !running && !failed,
            status: status.into(),
            selected: false,
        });
    }
    let trimmed = query.trim();
    let empty_message = if !trimmed.is_empty() {
        format!("没有匹配“{trimmed}”的游戏")
    } else {
        match active_filter {
            project_filter::IN_PROGRESS => "当前没有进行中的项目".into(),
            project_filter::COMPLETED => "暂无已完成全量汉化并安装补丁的项目".into(),
            project_filter::ARCHIVED => "暂无已归档项目".into(),
            _ => "暂无游戏项目，点击右上角 + 添加游戏目录。".into(),
        }
    };
    let (hidden_matches, hidden_target_filter, hidden_target_label) =
        if !trimmed.is_empty() || rows.is_empty() {
            let unarchived = in_progress_count + completed_count;
            match active_filter {
                project_filter::ALL if archived_count > 0 => {
                    (archived_count, project_filter::ARCHIVED, "归档")
                }
                project_filter::IN_PROGRESS => {
                    if completed_count > 0 {
                        (completed_count, project_filter::COMPLETED, "已完成")
                    } else if archived_count > 0 {
                        (archived_count, project_filter::ARCHIVED, "归档")
                    } else {
                        (0, project_filter::ALL, "")
                    }
                }
                project_filter::COMPLETED => {
                    if in_progress_count > 0 {
                        (in_progress_count, project_filter::IN_PROGRESS, "进行中")
                    } else if archived_count > 0 {
                        (archived_count, project_filter::ARCHIVED, "归档")
                    } else {
                        (0, project_filter::ALL, "")
                    }
                }
                project_filter::ARCHIVED if unarchived > 0 => {
                    (unarchived, project_filter::ALL, "全部")
                }
                _ => (0, project_filter::ALL, ""),
            }
        } else {
            (0, project_filter::ALL, "")
        };
    let session = ctx.session.clone();
    ctx.update(move |ui| {
        let a = ui.global::<App>();
        if a.get_project_query().as_str() == query && a.get_project_filter() == active_filter {
            let (preserve_position, selected_projects) = {
                let mut session = session.lock().unwrap_or_else(|e| e.into_inner());
                let preserve_position = session.project_list_query == query;
                session.project_list_query = query;
                for row in &mut rows {
                    row.selected = session.project_selection.contains(row.id.as_str());
                }
                (preserve_position, session.project_selection.len())
            };
            a.set_project_list_empty(empty_message.into());
            a.set_project_hidden_matches(hidden_matches.min(i32::MAX as usize) as i32);
            a.set_project_hidden_target_filter(hidden_target_filter);
            a.set_project_hidden_target_label(hidden_target_label.into());
            let current = a.get_projects();
            let same_order = current.row_count() == rows.len()
                && current.iter().zip(&rows).all(|(old, new)| old.id == new.id);
            if same_order {
                for (index, row) in rows.into_iter().enumerate() {
                    if current.row_data(index).as_ref() != Some(&row) {
                        current.set_row_data(index, row);
                    }
                }
            } else {
                let offset = a.get_project_scroll_y();
                let row_height = a.get_project_row_height();
                let first = (-offset / row_height).floor().max(0.0) as usize;
                let anchor = (preserve_position && offset < 0.0)
                    .then(|| current.row_data(first))
                    .flatten()
                    .and_then(|row| rows.iter().position(|new| new.id == row.id));
                let next_offset = if !preserve_position {
                    0.0
                } else if let Some(index) = anchor {
                    offset + (first as f32 - index as f32) * row_height
                } else {
                    offset
                };
                a.set_projects(ModelRc::new(VecModel::from(rows)));
                a.set_project_scroll_y(next_offset);
            }
            if !preserve_position {
                a.set_project_scroll_y(0.0);
            }
            a.set_selected_projects(selected_projects as i32);
        }
    });
    Ok(())
}

pub fn show_dialog(ctx: &Context, kind: &str, title: &str, message: String) {
    let kind = kind.to_owned();
    let title = title.to_owned();
    ctx.update(move |ui| {
        let a = ui.global::<App>();
        a.set_modal_title(title.into());
        a.set_modal_message(message.into());
        a.set_modal(kind.into());
    });
}
pub fn open_path(path: PathBuf) -> Result<(), CoreError> {
    // Opening the bundle itself would launch the game.
    #[cfg(target_os = "macos")]
    let path = if path.is_dir()
        && path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
    {
        path.join("Contents")
    } else {
        path
    };
    if !path.exists() {
        return Err(CoreError::InvalidData(format!(
            "文件或目录不存在：{}",
            path.display()
        )));
    }
    std::process::Command::new(OPEN_COMMAND).arg(path).spawn()?;
    Ok(())
}
