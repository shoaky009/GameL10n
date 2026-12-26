//! Application state, project access and events shared by task coordinators.

mod analysis;
mod preview;
mod tasks;

use analysis::AnalysisCache;
pub(crate) use analysis::load_analysis;
use tasks::task_summary;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    path::{Component, Path, PathBuf},
    sync::{
        Arc, Weak,
        atomic::{AtomicU64, Ordering},
    },
};

use gamel10n_engines::protocol::ExtractionResult;
use gamel10n_translation::{
    TranslationUnit,
    files::{read_json, write_json},
    text::FixedOutputEncoding,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, Notify, broadcast};

use crate::{
    CancellationToken, CoreError, GameProject, ProjectSummary, ToolPaths, projects::ProjectStore,
};

pub(crate) const MAX_CACHED_PROJECTS: usize = 4;
pub(crate) const MAX_CACHE_BYTES: usize = 128 * 1024 * 1024;
pub(crate) const EXTRACTION_DIR: &str = "extraction";
pub(crate) const NATIVE_EXTRACTION_FILE: &str = "extraction/native.json";
pub(crate) const ANALYSIS_SCHEMA_SNAPSHOT: u32 = 1;
pub(crate) const ANALYSIS_SCHEMA_REFERENCE: u32 = 2;

const TASK_STATE_FILENAME: &str = "rust-task.json";
const EVENT_CHANNEL_CAPACITY: usize = 256;

/// UI-neutral task state. Status records belong to the project, not to a window.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskState {
    pub project_id: String,
    pub operation: String,
    pub running: bool,
    pub message: String,
    pub succeeded: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub patch_failure_unit_ids: Vec<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct StoredTaskState {
    #[serde(flatten)]
    state: TaskState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    task_summary: Option<serde_json::Value>,
}

impl StoredTaskState {
    fn summary_matches(&self, project: &GameProject) -> bool {
        let saved = project.extra.get("taskSummary");
        if let Some(summary) = &self.task_summary {
            return saved == Some(summary);
        }
        // Legacy task files omit adaptation details that may already be in the project summary.
        let summary = task_summary(&self.state);
        saved.is_some_and(|saved| {
            summary.as_object().is_some_and(|fields| {
                fields
                    .iter()
                    .all(|(key, value)| saved.get(key) == Some(value))
            })
        })
    }
}

#[derive(Clone, Debug)]
pub enum AppEvent {
    ProjectsChanged,
    EngineLibraryChanged,
    TaskChanged(TaskState),
    /// A phase or parallel task ended independently of the project's main task.
    OperationEnded(&'static str),
    PreviewChanged {
        project_id: String,
    },
    ReviewChanged {
        project_id: String,
        state: crate::ReviewState,
    },
    TerminologyChanged {
        project_id: String,
        state: Option<crate::TerminologyTaskState>,
    },
    TranslationChanged {
        project_id: String,
        progress: gamel10n_translation::execution::TranslationProgress,
        parallel: bool,
    },
    Log {
        project_id: String,
        line: String,
    },
    EngineProgress {
        project_id: String,
        progress: gamel10n_engines::EngineProgress,
    },
    AdaptationApiSelected {
        project_id: String,
        api: String,
    },
}

/// One committed extraction file. The in-memory form shares its immutable
/// extraction with a matching verification and any live translation preview.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredAnalysis<T = ExtractionResult> {
    pub schema_version: u32,
    /// An ordinary candidate's extraction awaiting intelligent coverage confirmation.
    #[serde(default)]
    pub coverage_pending: bool,
    pub format: String,
    /// Schema 1 points to a retained snapshot; schema 2 references the game root.
    pub source_directory: PathBuf,
    pub resource_files: Vec<String>,
    pub source_hashes: BTreeMap<String, String>,
    pub extraction: T,
    #[serde(
        default,
        deserialize_with = "gamel10n_engines::discovery::read_reference"
    )]
    pub adapter: Option<crate::ExtractionAdapter>,
    #[serde(default)]
    pub probe: Option<gamel10n_engines::protocol::ProbeResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed_output_encoding: Option<FixedOutputEncoding>,
}

pub(crate) type ResidentAnalysis = StoredAnalysis<Arc<ExtractionResult>>;

#[derive(Debug)]
pub struct TextPage {
    pub total: usize,
    pub offset: usize,
    pub units: Vec<TranslationUnit>,
}

pub(crate) enum CachedAnalysis {
    Native {
        data: Box<ResidentAnalysis>,
        stamp: crate::project_migrations::Stamp,
        markers: BTreeMap<String, bool>,
    },
    Legacy(ExtractionResult),
    Preview(Arc<ExtractionResult>),
}

#[derive(Clone, Debug)]
pub struct PreviewTranslationStatus {
    pub task: TaskState,
    pub completed: usize,
    pub total: usize,
    pub usage: gamel10n_translation::TokenUsage,
    pub units_per_second: Option<f64>,
    pub provider_states: Vec<gamel10n_translation::execution::TranslationProviderProgress>,
}

#[derive(Clone, Debug)]
pub struct LiveTranslationProgress {
    pub completed: usize,
    pub total: usize,
    pub cache_hits: usize,
    pub failed: usize,
    pub usage: gamel10n_translation::TokenUsage,
    pub units_per_second: Option<f64>,
    pub provider_states: Vec<gamel10n_translation::execution::TranslationProviderProgress>,
}

#[derive(Clone)]
pub(crate) enum TaskKind {
    Project(String),
    Preview,
    Review,
    Terminology,
}

#[must_use = "keep the task guard until its terminal state is recorded"]
pub(crate) struct TaskGuard<'a> {
    app: &'a Application,
    id: String,
    kind: TaskKind,
    active: Weak<()>,
    runtime: tokio::runtime::Handle,
    token: CancellationToken,
    pub(crate) previous_build_failure: Option<String>,
}

impl<'a> TaskGuard<'a> {
    pub(crate) fn new(
        app: &'a Application,
        id: &str,
        kind: TaskKind,
        active: &Arc<()>,
        token: CancellationToken,
    ) -> Self {
        Self {
            app,
            id: id.into(),
            kind,
            active: Arc::downgrade(active),
            runtime: tokio::runtime::Handle::current(),
            token,
            previous_build_failure: None,
        }
    }
}

impl std::ops::Deref for TaskGuard<'_> {
    type Target = CancellationToken;
    fn deref(&self) -> &CancellationToken {
        &self.token
    }
}

impl Drop for TaskGuard<'_> {
    // Let interrupted tasks share the completion futures compiled for the normal path.
    #[inline]
    fn drop(&mut self) {
        if self.active.strong_count() == 0 {
            return;
        }
        self.token.cancel();
        let app = self.app.clone();
        let id = self.id.clone();
        let kind = self.kind.clone();
        self.runtime.spawn(async move {
            let reason = "任务已中断，已保存的结果可继续使用。".to_owned();
            let result = match kind {
                TaskKind::Project(operation) => app.finish(&id, &operation, Err(reason)).await,
                TaskKind::Preview => app.finish_preview_translation(&id, Err(reason)).await,
                TaskKind::Review => app.finish_review(&id, Err(reason)).await,
                TaskKind::Terminology => app.finish_terminology_extraction(&id, Err(reason)).await,
            };
            if let Err(error) = result {
                app.report_task_warning(&id, &error.to_string());
            }
        });
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PreviewTranslationTarget {
    Selected(BTreeSet<String>),
    All,
}

struct PreviewTranslation {
    _active: Arc<()>,
    cancellation: CancellationToken,
    done: Arc<Notify>,
    status: PreviewTranslationStatus,
}

impl Drop for PreviewTranslation {
    fn drop(&mut self) {
        self.done.notify_waiters();
    }
}

struct TaskEntry {
    active: Option<Arc<()>>,
    preview: Option<Arc<CachedAnalysis>>,
    translation: Option<PreviewTranslation>,
    preview_translation_target: Option<PreviewTranslationTarget>,
    auto_install_after_adaptation: bool,
    translation_progress: Option<LiveTranslationProgress>,
    engine_progress: Option<serde_json::Value>,
    state: TaskState,
    writes_review_evidence: bool,
    reusable_terminal: bool,
    summary: Option<serde_json::Value>,
    cancellation: CancellationToken,
    order: u64,
}

impl TaskEntry {
    fn clear_preview(&mut self, events: &broadcast::Sender<AppEvent>) {
        if self.preview.take().is_some() {
            let _ = events.send(AppEvent::PreviewChanged {
                project_id: self.state.project_id.clone(),
            });
        }
    }

    fn visible_state(&self) -> &TaskState {
        if !self.state.running
            && let Some(run) = &self.translation
        {
            return &run.status.task;
        }
        &self.state
    }
}

#[derive(Clone)]
pub struct Application {
    pub(crate) store: Arc<ProjectStore>,
    write_ready: Arc<tokio::sync::OnceCell<()>>,
    pub(crate) discovery_catalog: Arc<std::sync::Mutex<crate::catalog::DiscoveryCatalogCache>>,
    analysis: Arc<Mutex<AnalysisCache>>,
    tasks: Arc<Mutex<HashMap<String, TaskEntry>>>,
    pub(crate) reviews: Arc<std::sync::Mutex<HashMap<String, crate::engine_review::ReviewTask>>>,
    pub(crate) terminology_tasks:
        Arc<std::sync::Mutex<HashMap<String, crate::terminology::TerminologyTask>>>,
    pub(crate) next_task_order: Arc<AtomicU64>,
    pub(crate) events: broadcast::Sender<AppEvent>,
    pub(crate) settings_gate: Arc<Mutex<()>>,
    pub(crate) project_lifecycle: Arc<Mutex<()>>,
    project_access: Arc<Mutex<HashMap<String, Weak<Mutex<()>>>>>,
    pub(crate) log_gates: Arc<Mutex<HashMap<String, Weak<Mutex<()>>>>>,
    pub(crate) metrics: Arc<Mutex<crate::metrics::MetricsState>>,
    pub(crate) session_keys: Arc<Mutex<HashMap<String, String>>>,
    pub(crate) tools: ToolPaths,
    pub(crate) shared_helper_dir: gamel10n_engines::SharedHelperDir,
    pub(crate) workbenches: Arc<Mutex<HashMap<String, Arc<Mutex<crate::workbench::Workbench>>>>>,
    pub(crate) paged_workbench:
        Arc<std::sync::Mutex<Option<crate::workbench::paged::CachedProject>>>,
    pub(crate) workbench_revision: Arc<AtomicU64>,
    pub(crate) translation_scheduler: Arc<crate::translation_tasks::TranslationScheduler>,
}

impl Application {
    pub async fn open(data_directory: PathBuf, tools: &ToolPaths) -> Result<Self, CoreError> {
        let (events, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        Ok(Self {
            store: Arc::new(ProjectStore::open(data_directory).await?),
            write_ready: Default::default(),
            discovery_catalog: Default::default(),
            analysis: Arc::new(Mutex::new(AnalysisCache::default())),
            tasks: Arc::new(Mutex::new(HashMap::new())),
            reviews: Default::default(),
            terminology_tasks: Default::default(),
            next_task_order: Arc::new(AtomicU64::new(0)),
            events,
            settings_gate: Arc::new(Mutex::new(())),
            project_lifecycle: Arc::new(Mutex::new(())),
            project_access: Arc::new(Mutex::new(HashMap::new())),
            log_gates: Arc::new(Mutex::new(HashMap::new())),
            metrics: Arc::new(Mutex::new(crate::metrics::MetricsState::default())),
            session_keys: Arc::new(Mutex::new(HashMap::new())),
            tools: tools.clone(),
            shared_helper_dir: Default::default(),
            workbenches: Arc::new(Mutex::new(HashMap::new())),
            workbench_revision: Default::default(),
            paged_workbench: Default::default(),
            translation_scheduler: Arc::new(
                crate::translation_tasks::TranslationScheduler::default(),
            ),
        })
    }

    pub fn data_directory(&self) -> &Path {
        self.store.root()
    }

    pub async fn ensure_writable(&self) -> Result<(), CoreError> {
        self.write_ready
            .get_or_try_init(|| async {
                self.store.ensure_writable().await?;
                let root = self.data_directory().to_owned();
                let pages = self.paged_workbench.clone();
                tokio::task::spawn_blocking(move || {
                    pages.lock().unwrap_or_else(|e| e.into_inner()).take();
                    gamel10n_translation::edits::EditStore::invalidate_under(&root)
                })
                .await??;
                let mut analysis = self.analysis.lock().await;
                *analysis = AnalysisCache::default();
                let mut workbenches = self.workbenches.lock().await;
                self.workbench_revision.fetch_add(1, Ordering::Relaxed);
                drop(analysis);
                workbenches.clear();
                drop(workbenches);
                self.tasks.lock().await.clear();
                Ok::<(), CoreError>(())
            })
            .await?;
        Ok(())
    }

    pub fn project_directory(&self, id: &str) -> Result<PathBuf, CoreError> {
        self.store.directory(id)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<AppEvent> {
        self.events.subscribe()
    }

    pub async fn list_projects(&self, query: &str) -> Vec<ProjectSummary> {
        let mut projects = self.store.list(query.trim()).await;
        let tasks = self.tasks.lock().await;
        let reviews = self.review_tasks();
        projects.sort_by_cached_key(|project| {
            let task_order = tasks
                .get(&project.id)
                .filter(|entry| entry.visible_state().running)
                .map_or(u64::MAX, |entry| entry.order);
            let running_order = task_order.min(
                reviews
                    .get(&project.id)
                    .filter(|review| review.state.running)
                    .map_or(u64::MAX, |review| review.order),
            );
            let library = crate::library::ProjectLibraryState::from_extra(&project.extra);
            let category_rank = match library.category(&project.extra) {
                crate::library::ProjectCategory::InProgress => 0u8,
                crate::library::ProjectCategory::Completed => 1u8,
                crate::library::ProjectCategory::Archived => 2u8,
            };
            (
                running_order,
                library.archived,
                !library.pinned,
                category_rank,
                std::cmp::Reverse(project.updated_at()),
                project.name.to_lowercase(),
                project.id.clone(),
            )
        });
        projects
    }

    pub async fn add_project(&self, game_directory: &Path) -> Result<GameProject, CoreError> {
        let id = crate::projects::project_id(game_directory)?;
        let _project = self.lock_project(&id).await?;
        let _lifecycle = self.project_lifecycle.lock().await;
        self.ensure_writable().await?;
        let project = self.store.add(game_directory).await?;
        let _ = self.events.send(AppEvent::ProjectsChanged);
        Ok(project)
    }

    /// Reads saved metadata only; never starts recognition or resource hashing.
    pub async fn open_project(&self, id: &str) -> Result<GameProject, CoreError> {
        let _project = self.lock_project(id).await?;
        let _lifecycle = self.project_lifecycle.lock().await;
        let mut writable = self.write_ready.initialized();
        let mut project = self.store.get(id).await?;
        let cached = {
            let mut tasks = self.tasks.lock().await;
            if !writable {
                // A read-only observation may already have been superseded by the writer.
                tasks.remove(id);
            }
            tasks.get(id).and_then(|entry| {
                (entry.visible_state().running || entry.reusable_terminal).then(|| {
                    StoredTaskState {
                        state: entry.visible_state().clone(),
                        task_summary: entry.summary.clone(),
                    }
                })
            })
        };
        if cached.as_ref().is_some_and(|saved| saved.state.running) {
            return Ok(project);
        }
        let saved = if let Some(saved) = cached {
            saved
        } else {
            let path = self.project_directory(id)?.join(TASK_STATE_FILENAME);
            if !path.is_file() {
                return Ok(project);
            }
            let saved_path = path.clone();
            let saved =
                tokio::task::spawn_blocking(move || read_json::<StoredTaskState>(&saved_path))
                    .await?;
            let Ok(mut saved) = saved else {
                return Ok(project);
            };
            if saved.state.project_id != id {
                return Ok(project);
            }
            if !writable && (saved.state.running || !saved.summary_matches(&project)) {
                // Any recovery write must use records read under the data-directory lease.
                if let Err(error) = self.ensure_writable().await {
                    self.report_task_warning(id, &format!("任务恢复状态暂未保存：{error}"));
                    return Ok(project);
                }
                writable = true;
                project = self.store.get(id).await?;
                let saved_path = path.clone();
                saved =
                    tokio::task::spawn_blocking(move || read_json::<StoredTaskState>(&saved_path))
                        .await??;
                if saved.state.project_id != id {
                    return Ok(project);
                }
            }
            if saved.state.running {
                saved.state.running = false;
                saved.state.succeeded = None;
                saved.state.message = "上次任务已中断，已保存结果可继续使用。".into();
                saved.task_summary = Some(task_summary(&saved.state));
                let recovered = saved.clone();
                tokio::task::spawn_blocking(move || write_json(&path, &recovered)).await??;
            }
            self.tasks.lock().await.insert(
                id.into(),
                TaskEntry {
                    preview: None,
                    translation: None,
                    preview_translation_target: None,
                    auto_install_after_adaptation: false,
                    translation_progress: None,
                    engine_progress: None,
                    state: saved.state.clone(),
                    writes_review_evidence: false,
                    active: None,
                    reusable_terminal: writable,
                    summary: saved.task_summary.clone(),
                    cancellation: CancellationToken::new(),
                    order: 0,
                },
            );
            saved
        };
        let recovery = if saved.summary_matches(&project) {
            Ok(())
        } else {
            async {
                let summary = match saved.task_summary {
                    Some(summary) => summary,
                    None => self.completed_task_summary(&saved.state)?,
                };
                self.save_task_summary(&mut project, summary).await
            }
            .await
        };
        if let Err(error) = recovery {
            self.report_task_warning(
                id,
                &format!("任务结果已保存，项目列表摘要暂未更新：{error}"),
            );
        }
        Ok(project)
    }

    /// Excludes deletion and short writes for one project without blocking other projects.
    pub(crate) async fn lock_project(
        &self,
        id: &str,
    ) -> Result<tokio::sync::OwnedMutexGuard<()>, CoreError> {
        crate::projects::validate_id(id)?;
        let gate = {
            let mut gates = self.project_access.lock().await;
            gates.retain(|_, gate| gate.strong_count() > 0);
            match gates.get(id).and_then(Weak::upgrade) {
                Some(gate) => gate,
                None => {
                    let gate = Arc::new(Mutex::new(()));
                    gates.insert(id.into(), Arc::downgrade(&gate));
                    gate
                }
            }
        };
        Ok(gate.lock_owned().await)
    }
}

pub(crate) fn resolve_relative(root: &Path, relative: &str) -> Result<PathBuf, CoreError> {
    let path = Path::new(relative);
    if relative.is_empty()
        || path
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(CoreError::InvalidData(format!(
            "无效的资源相对路径：{relative}"
        )));
    }
    let mut resolved = root.to_path_buf();
    for part in path.components() {
        resolved.push(part);
        if let Ok(metadata) = fs::symlink_metadata(&resolved) {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if metadata.file_attributes() & crate::WIN32_FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    return Err(CoreError::InvalidData("资源路径包含重解析点。".into()));
                }
            }
            if metadata.file_type().is_symlink() {
                return Err(CoreError::InvalidData("资源路径包含符号链接。".into()));
            }
        }
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests;
