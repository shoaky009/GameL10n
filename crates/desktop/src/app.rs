//! Application context, UI bridge, input capture, and action dispatcher.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use gamel10n_core::{
    Application, CoreError, ToolPaths, catalog::EngineCatalog, workbench::FILTER_ALL,
};
use tokio::sync::RwLock;

use crate::{
    adaptation_question, catalog_ui, font_feedback_ui, launch_ui, metrics_ui, project_ui,
    recognition_ui, settings_ui,
    state::{AppState, CRASH_STAGE_OPTIONS, PROJECT_ROW_HEIGHT, ProjectRow},
    terminology_ui,
    ui_contract::{modal, page, page_arg, project_filter, project_tab},
    workbench_ui,
};

pub(crate) const TASK_STOP_TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) const TASK_STOP_POLL_INTERVAL: Duration = Duration::from_millis(100);
pub(crate) const RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);
pub(crate) const REPOSITORY_URL: &str = env!("CARGO_PKG_REPOSITORY");
#[cfg(windows)]
pub(crate) const OPEN_COMMAND: &str = "explorer.exe";
#[cfg(target_os = "macos")]
pub(crate) const OPEN_COMMAND: &str = "open";
#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) const OPEN_COMMAND: &str = "xdg-open";

type UiUpdate = Box<dyn FnOnce(&mut AppState) + Send + 'static>;

/// Thread-safe bridge from background Tokio tasks back to the CPUI event loop.
#[derive(Default)]
pub struct UiBridge {
    queue: Mutex<VecDeque<UiUpdate>>,
    waker: Mutex<Option<cpui::Waker>>,
}

impl UiBridge {
    pub fn set_waker(&self, waker: cpui::Waker) {
        *self.waker.lock().unwrap_or_else(|e| e.into_inner()) = Some(waker);
    }

    pub fn post(&self, update: impl FnOnce(&mut AppState) + Send + 'static) {
        self.enqueue(Box::new(update));
    }

    fn enqueue(&self, update: UiUpdate) {
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(update);
        if let Some(waker) = self.waker.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            waker.wake();
        }
    }

    pub fn drain(&self, state: &mut AppState) -> usize {
        let updates: Vec<UiUpdate> = {
            let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            queue.drain(..).collect()
        };
        let count = updates.len();
        for update in updates {
            update(state);
        }
        count
    }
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
    pub project_list_query: String,
    pub project_list_filter: i32,
    pub text_selection: BTreeMap<String, Arc<Vec<String>>>,
    pub workbench_views: BTreeMap<String, workbench_ui::WorkbenchView>,
    pub font_feedback: font_feedback_ui::FontFeedbackState,
}

#[derive(Clone)]
pub struct Context {
    pub host: Arc<RwLock<Application>>,
    pub bridge: Arc<UiBridge>,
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

    pub fn update(&self, update: impl FnOnce(&mut AppState) + Send + 'static) {
        let generation = self.root_generation.clone();
        let epoch = generation.load(Ordering::Relaxed);
        self.bridge.post(move |state| {
            if generation.load(Ordering::Relaxed) == epoch {
                update(state);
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
        self.update(move |app| {
            if app.project_id == id
                && app.page == page::PROJECT
                && app.tab == project_tab::WORKBENCH
            {
                app.invoke_action("texts", page_arg::REFRESH);
            }
        });
    }

    pub fn prepare_action(&self, app: &mut AppState, action: &str, input: &mut UiInput) {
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
        if action == "adaptation-answer" {
            input.adaptation_answer = Some(adaptation_question::Answer::capture(app));
        }
        if action == "confirm" && input.argument == modal::VERSION_DELETE {
            input.engine_id.clone_from(&app.engine_delete_target);
            input.version_id.clone_from(&app.version_delete_target);
        }
        if selection {
            app.selection_busy = true;
            if action == "select-page" {
                input.visible_text_ids = app.texts.iter().map(|row| row.id.clone()).collect();
            }
        }
        if input.page == page::PROJECT
            && input.tab == project_tab::WORKBENCH
            && (matches!(action, "editor-step" | "review-next" | "locate-context")
                || action == "texts" && (list_navigation || app.texts.is_empty()))
        {
            app.loading = true;
        }
    }

    pub fn show_error(&self, id: &str, message: String) {
        let id = id.to_string();
        self.update(move |app| {
            if id.is_empty() || app.project_id == id {
                app.error = message;
                app.loading = false;
                app.activity.clear();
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
    pub adaptation_answer: Option<adaptation_question::Answer>,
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
    pub fn capture(a: &AppState, argument: String) -> Self {
        Self {
            metrics: metrics_ui::MetricsInput::capture(a),
            view_revision: 0,
            editor_revision: 0,
            auto_install_after_adapt: a.auto_install_after_adapt,
            visible_text_ids: Vec::new(),
            text_scroll_y: a.text_scroll_y,
            editor_scroll_y: a.editor_scroll_y,
            argument,
            project_id: a.project_id.clone(),
            editor_id: a.editor_id.clone(),
            editor_text: a.editor_text.clone(),
            editor_dirty: a.editor_dirty,
            text_query: a.text_query.clone(),
            resource_filter: if a.resource_filter > 0 {
                a.resources
                    .get(a.resource_filter as usize)
                    .cloned()
                    .unwrap_or_default()
            } else {
                String::new()
            },
            kind_filter: workbench_ui::kind_filters()
                .nth(a.kind_filter.max(0) as usize)
                .map_or(FILTER_ALL, |(key, _)| key)
                .into(),
            status_filter: workbench_ui::STATUS_FILTERS
                .get(a.status_filter.max(0) as usize)
                .unwrap_or(&FILTER_ALL)
                .to_string(),
            only_selected: a.only_selected,
            patch_failure_filter: a
                .only_patch_failure
                .then(|| a.patch_failure_unit_ids.clone()),
            offset: a.offset.max(0) as usize,
            engine_id: a.engine_id.clone(),
            version_id: a.version_id.clone(),
            knowledge_id: a.knowledge_id.clone(),
            catalog_query: a.catalog_query.clone(),
            compatible_query: a.compatible_query.clone(),
            catalog_filter: a.catalog_filter,
            catalog_enabled_filter: a.catalog_enabled_filter,
            catalog_sort: a.catalog_sort,
            catalog_offset: a.catalog_offset,
            knowledge_enabled: a.knowledge_enabled,
            verification_project_id: a
                .verification_project_ids
                .get(a.verification_project_index.max(0) as usize)
                .cloned()
                .unwrap_or_default(),
            project_query: a.project_query.clone(),
            rename_draft: a.rename_draft.clone(),
            page: a.page,
            tab: a.tab,
            api_id: a.api_id.clone(),
            api_copying: a.api_copying,
            api_test_draft: a.modal == modal::API,
            api_name: a.api_name.clone(),
            api_endpoint: a.api_endpoint.clone(),
            api_model: a.api_model.clone(),
            api_key: a.api_key.clone(),
            api_key_edited: a.api_key_edited,
            api_remember_key: a.api_remember_key,
            api_protocol: a.api_protocol,
            api_format: a.api_format,
            api_reasoning: a.api_reasoning,
            api_reasoning_custom: a.api_reasoning_custom.clone(),
            api_output_tokens: a.api_output_tokens.clone(),
            api_concurrency: a.api_concurrency,
            analysis_index: a.analysis_index,
            repair_index: a.repair_index,
            chain_index: a.chain_index,
            candidate_api_id: a
                .available_translation_apis
                .get(a.candidate_api_index as usize)
                .map(|row| row.id.clone())
                .unwrap_or_default(),
            chain: a
                .primary_chain
                .iter()
                .chain(a.fallback_chain.iter())
                .map(|r| r.id.clone())
                .collect(),
            primary_profile_count: a.primary_chain.len(),
            loaded_analysis_index: a.loaded_analysis_index,
            loaded_repair_index: a.loaded_repair_index,
            budget: a.budget.clone(),
            loaded_budget: a.loaded_budget.clone(),
            language: a.language.clone(),
            style: a.style.clone(),
            terminology: a.terminology.clone(),
            terminology_edited: a.terminology_edited,
            terminology_is_object: a.terminology_is_object,
            term_draft_source: a.term_draft_source.clone(),
            term_draft_target: a.term_draft_target.clone(),
            terminology_selected: if a.modal == modal::TERMINOLOGY_EXTRACT {
                a.terminology_candidates
                    .iter()
                    .filter(|row| row.selected)
                    .map(|row| (row.source.clone(), row.target.clone()))
                    .collect()
            } else {
                Vec::new()
            },
            batch_size: a.batch_size,
            concurrency: a.concurrency,
            isolate_llm_execution: a.isolate_llm_execution,
            instruction: a.instruction.clone(),
            adaptation_answer: None,
            adaptation_objective: a.adaptation_objective,
            repair_issue: a.repair_issue,
            repair_launch_choice: a.repair_launch_choice,
            crash_stage: CRASH_STAGE_OPTIONS
                .iter()
                .find(|stage| stage.id == a.crash_stage)
                .map(|stage| stage.description.to_string()),
            feedback_patch: if a.feedback_build_choice == 0 && !a.feedback_installed_path.is_empty()
            {
                a.feedback_installed_path.clone()
            } else {
                a.feedback_built_path.clone()
            },
            feedback_manual_latest: a.feedback_build_choice == 1,
            font_feedback_patch: (a.modal == modal::PATCH_REPAIR)
                .then(|| {
                    if a.feedback_build_choice == 0 && !a.feedback_installed_path.is_empty() {
                        a.feedback_installed_path.clone()
                    } else {
                        a.feedback_built_path.clone()
                    }
                })
                .filter(|path| !path.is_empty()),
            force_intelligent: a.force_intelligent,
            delete_files: a.delete_files,
            cleanup_categories: a
                .cleanup_items
                .iter()
                .filter(|row| row.selected)
                .filter_map(|row| {
                    gamel10n_core::cleanup::CleanupCategory::ALL
                        .into_iter()
                        .find(|category| category.id() == row.id.as_str())
                })
                .collect(),
            cleanup_patch: (!a.cleanup_patch.is_empty()).then(|| PathBuf::from(&a.cleanup_patch)),
            cleanup_project_id: a.cleanup_project_id.clone(),
            new_directory: a.new_directory.clone(),
            migrate_data: a.migrate_data,
            patch_scope: a.patch_scope,
            patch_path: a.patch_path.clone(),
            runtime_note: a.runtime_note.clone(),
            launch_executable: a.launch_executable.clone(),
            default_launch_method: a.default_launch_method,
            locale_emulator_path: a.locale_emulator_path.clone(),
            launch_arguments: a.launch_arguments.clone(),
            launch_directory: a.launch_directory.clone(),
            launch_revision: a.launch_revision.clone(),
            launch_conflict_revision: a.launch_conflict_revision.clone(),
            launch_conflict_action: a.launch_conflict_action.clone(),
        }
    }
}

pub fn trigger_action(ctx: &Context, app: &mut AppState, action: &str, argument: &str) {
    if ctx.switching.load(Ordering::Acquire) {
        return;
    }
    let mut input = UiInput::capture(app, argument.to_string());
    let action = action.to_string();
    if action == "terminology-draft-save" {
        terminology_ui::save_open_draft(ctx, app);
        return;
    }
    // A background save or translation result must not supersede pending user navigation.
    if action == "texts" && input.argument == page_arg::REFRESH && app.loading {
        return;
    }
    if matches!(
        action.as_str(),
        "adapt" | "resume-adaptation" | "adaptation-answer" | "stop-adaptation"
    ) {
        recognition_ui::clear_failure(app);
    }
    if action == "project" {
        let mut session = ctx.session.lock().unwrap_or_else(|e| e.into_inner());
        if input.page == page::PROJECT
            && input.project_id == input.argument
            && session.requested_project == input.argument
        {
            return;
        }
        session.requested_project.clone_from(&input.argument);
    }
    if workbench_ui::selection_action(&action) && app.selection_busy {
        return;
    }
    let pending_addition = if action == "browse" {
        let Some(pending) = PendingGameAddition::start(ctx, app) else {
            return;
        };
        Some(pending)
    } else {
        None
    };
    let pending_api_test = if action == "api-test" {
        let Some(pending) = settings_ui::PendingApiTest::start(ctx, app) else {
            return;
        };
        Some(pending)
    } else {
        None
    };
    let pending_terminology = if action == "terminology-extract" {
        let Some(pending) =
            terminology_ui::TerminologyStartGuard::try_start(ctx, app, &input.project_id)
        else {
            return;
        };
        Some(pending)
    } else {
        None
    };
    ctx.prepare_action(app, &action, &mut input);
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
}

struct PendingGameAddition(Arc<UiBridge>);

impl PendingGameAddition {
    fn start(ctx: &Context, app: &mut AppState) -> Option<Self> {
        if app.adding_game {
            return None;
        }
        app.adding_game = true;
        Some(Self(ctx.bridge.clone()))
    }
}

impl Drop for PendingGameAddition {
    fn drop(&mut self) {
        self.0.post(|app| {
            app.adding_game = false;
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
            ctx.update(|app| app.modal.clear());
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
            project_filter::IN_PROGRESS => category == gamel10n_core::ProjectCategory::InProgress,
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
            id: p.id.clone(),
            name: p.name,
            path: p.game_directory.display().to_string(),
            running,
            review_running: app.review_running(&p.id),
            terminology_running,
            terminology_ready,
            failed,
            completed,
            pinned: library.pinned,
            archived: library.archived,
            outdated: library.patch_outdated && !running && !failed,
            status,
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
    let (hidden_matches, hidden_target_filter, hidden_target_label) = if !trimmed.is_empty()
        || rows.is_empty()
    {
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
            project_filter::ARCHIVED if unarchived > 0 => (unarchived, project_filter::ALL, "全部"),
            _ => (0, project_filter::ALL, ""),
        }
    } else {
        (0, project_filter::ALL, "")
    };
    let session = ctx.session.clone();
    ctx.update(move |a| {
        if a.project_query == query && a.project_filter == active_filter {
            let (preserve_position, selected_projects) = {
                let mut session = session.lock().unwrap_or_else(|e| e.into_inner());
                let preserve_position = session.project_list_query == query;
                session.project_list_query = query;
                for row in &mut rows {
                    row.selected = session.project_selection.contains(row.id.as_str());
                }
                (preserve_position, session.project_selection.len())
            };
            a.project_list_empty = empty_message;
            a.project_hidden_matches = hidden_matches.min(i32::MAX as usize) as i32;
            a.project_hidden_target_filter = hidden_target_filter;
            a.project_hidden_target_label = hidden_target_label.into();
            let same_order = a.projects.len() == rows.len()
                && a.projects
                    .iter()
                    .zip(&rows)
                    .all(|(old, new)| old.id == new.id);
            if same_order {
                a.projects = rows;
            } else {
                let offset = a.project_scroll_y;
                let row_height = PROJECT_ROW_HEIGHT;
                let first = (offset / row_height).floor().max(0.0) as usize;
                let anchor = (preserve_position && offset > 0.0)
                    .then(|| a.projects.get(first))
                    .flatten()
                    .and_then(|row| rows.iter().position(|new| new.id == row.id));
                let next_offset = if !preserve_position {
                    0.0
                } else if let Some(index) = anchor {
                    (offset + (index as f32 - first as f32) * row_height).max(0.0)
                } else {
                    offset
                };
                a.projects = rows;
                a.set_project_scroll_y(next_offset);
            }
            if !preserve_position {
                a.set_project_scroll_y(0.0);
            }
            a.selected_projects = selected_projects as i32;
        }
    });
    Ok(())
}

pub fn show_dialog(ctx: &Context, kind: &str, title: &str, message: String) {
    let kind = kind.to_owned();
    let title = title.to_owned();
    ctx.update(move |a| {
        a.modal_title = title;
        a.modal_message = message;
        a.modal = kind;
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
