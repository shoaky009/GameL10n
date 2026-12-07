use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    fs,
    path::{Component, Path, PathBuf},
    sync::{
        Arc, Weak,
        atomic::{AtomicU64, Ordering},
    },
};

use gamel10n_engines::{
    protocol::{AdapterRequest, ExtractionResult, OP_BUILD, OP_EXTRACT, OP_VALIDATE},
    vntextpatch::VnTextPatch,
};
use gamel10n_translation::{
    SharedTextGroups, TranslationUnit,
    files::{hash_file, hash_text, read_json, write_json, write_json_compact},
    text::FixedOutputEncoding,
    validate_units,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, Notify, broadcast};

use crate::{
    CancellationToken, CoreError, GameProject, MAX_PAGE_SIZE, ProjectSummary, ToolPaths,
    engine_tasks::ADAPTATION_RESULT_FILE,
    logs::LogSource,
    patching::PATCHES_DIR,
    projects::ProjectStore,
    settings::project_settings_keys::RECOGNITION_GOAL,
    task_op,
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
                fields.iter().all(|(key, value)| saved.get(key) == Some(value))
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

/// One committed extraction file, cached in memory after its first load.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredAnalysis {
    pub schema_version: u32,
    /// An ordinary candidate's extraction awaiting intelligent coverage confirmation.
    #[serde(default)]
    pub coverage_pending: bool,
    pub format: String,
    /// Schema 1 points to a retained snapshot; schema 2 references the game root.
    pub source_directory: PathBuf,
    pub resource_files: Vec<String>,
    pub source_hashes: BTreeMap<String, String>,
    pub extraction: ExtractionResult,
    #[serde(default, deserialize_with = "crate::extraction_adapter::read_reference")]
    pub adapter: Option<crate::ExtractionAdapter>,
    #[serde(default)]
    pub probe: Option<gamel10n_engines::protocol::ProbeResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed_output_encoding: Option<FixedOutputEncoding>,
}

impl StoredAnalysis {
    pub(crate) fn resolve_adapter(
        &self,
        data: &Path,
    ) -> Result<gamel10n_engines::AdapterHandle, CoreError> {
        match &self.adapter {
            Some(reference) => reference.resolve(data),
            None => Ok(gamel10n_engines::AdapterHandle::Native {
                format: self.format.clone(),
            }),
        }
    }

    fn restore_output_encoding(&mut self, data: &Path) -> Result<(), CoreError> {
        if self.fixed_output_encoding.is_some() {
            return Ok(());
        }
        self.fixed_output_encoding = match &self.adapter {
            // Published package snapshots with a digest already captured their encoding.
            Some(crate::ExtractionAdapter::Package {
                manifest_sha256: Some(_),
                ..
            }) => None,
            Some(crate::ExtractionAdapter::Package { id, version, .. }) => {
                let directory = crate::catalog::package_version_directory(
                    &data.join(crate::catalog::EXTENSIONS_DIR),
                    id,
                    version,
                )?;
                gamel10n_engines::discovery::python_output_encoding(
                    id,
                    version,
                    Some(&directory),
                    self.probe.as_ref(),
                )?
            }
            _ => self
                .resolve_adapter(data)?
                .fixed_output_encoding(self.probe.as_ref())?,
        };
        Ok(())
    }

    pub(crate) fn output_encoding_warning(&self, target_language: &str) -> Option<String> {
        let encoding = self.fixed_output_encoding?;
        if encoding.incompatible_with_language(target_language) {
            Some(format!(
                "当前适配器仅能回填 {} 可表示的字符，无法完整支持目标语言（{target_language}）。建议先使用智能适配配置编码和字体支持，再进行全量翻译。",
                encoding.label()
            ))
        } else {
            None
        }
    }
}

#[derive(Debug)]
pub struct TextPage {
    pub total: usize,
    pub offset: usize,
    pub units: Vec<TranslationUnit>,
}

pub(crate) enum CachedAnalysis {
    Native(Box<StoredAnalysis>),
    Legacy(ExtractionResult),
    Preview(Arc<ExtractionResult>),
}

pub(crate) fn load_analysis(
    directory: &Path,
    project: &GameProject,
    markers: &mut BTreeMap<String, bool>,
) -> Result<Option<CachedAnalysis>, CoreError> {
    let path = directory.join(NATIVE_EXTRACTION_FILE);
    if path.is_file() {
        let mut native: StoredAnalysis = read_json(&path)?;
        if !matches!(
            native.schema_version,
            ANALYSIS_SCHEMA_SNAPSHOT | ANALYSIS_SCHEMA_REFERENCE
        ) {
            return Err(CoreError::InvalidData(
                "不支持的提取缓存版本，请重新提取。".into(),
            ));
        }
        validate_units(&native.extraction.units)?;
        // The saved extraction remains browsable if its runtime package is unavailable.
        if let Some(data) = directory.parent().and_then(Path::parent) {
            let _ = native.restore_output_encoding(data);
        }
        if let Some(crate::ExtractionAdapter::Native { format }) = &native.adapter {
            let excluded = gamel10n_engines::vntextpatch::incompatible_resources_with(
                format,
                &native.resource_files,
                |file| {
                    let exists = gamel10n_engines::discovery::resolve_relative(
                        &project.game_directory,
                        file,
                    )
                    .is_ok_and(|p| p.is_file());
                    markers.insert(file.to_owned(), exists);
                    exists
                },
            );
            if !excluded.is_empty() {
                native
                    .extraction
                    .units
                    .retain(|unit| !excluded.contains(&unit.resource_path));
                if native.extraction.units.is_empty() {
                    return Ok(None);
                }
                native
                    .resource_files
                    .retain(|path| !excluded.contains(path));
                native
                    .source_hashes
                    .retain(|path, _| !excluded.contains(path));
                if let Some(probe) = &mut native.probe {
                    probe.required_files.retain(|path| !excluded.contains(path));
                }
            }
        }
        return Ok(Some(CachedAnalysis::Native(Box::new(native))));
    }
    Ok(crate::legacy::load(directory, project)?.map(CachedAnalysis::Legacy))
}

impl CachedAnalysis {
    pub(crate) fn extraction(&self) -> &ExtractionResult {
        match self {
            Self::Native(native) => &native.extraction,
            Self::Legacy(extraction) => extraction,
            Self::Preview(extraction) => extraction,
        }
    }

    pub(crate) fn native(&self) -> Result<&StoredAnalysis, CoreError> {
        match self {
            Self::Native(native) => Ok(native),
            Self::Preview(_) => Err(CoreError::InvalidData(
                "补丁需要已完成识别的正式文本。".into(),
            )),
            Self::Legacy(_) => Err(CoreError::InvalidData(
                "已有旧版提取结果可浏览；对应引擎的补丁构建尚未迁入，不能改用通用脚本格式回填。"
                    .into(),
            )),
        }
    }

    fn retained_bytes(&self) -> usize {
        self.extraction()
            .units
            .iter()
            .map(|unit| {
                std::mem::size_of::<TranslationUnit>()
                    + unit.id.len()
                    + unit.resource_path.len()
                    + unit.locator.len()
                    + unit.source_text.len()
                    + unit.context.len()
                    + unit.kind.len()
                    + unit.speaker.as_ref().map_or(0, String::len)
                    + unit.shared_text_group.as_ref().map_or(0, String::len)
                    + unit
                        .protected_tokens
                        .as_ref()
                        .map_or(0, |tokens| tokens.iter().map(String::len).sum())
            })
            .sum()
    }
}

#[derive(Default)]
struct AnalysisCache {
    entries: VecDeque<(String, Arc<CachedAnalysis>, usize)>,
    retained_bytes: usize,
}

impl AnalysisCache {
    fn get(&mut self, id: &str) -> Option<Arc<CachedAnalysis>> {
        let position = self.entries.iter().position(|(key, _, _)| key == id)?;
        let entry = self.entries.remove(position)?;
        let result = Arc::clone(&entry.1);
        self.entries.push_back(entry);
        Some(result)
    }

    fn insert(&mut self, id: &str, analysis: Arc<CachedAnalysis>) {
        if let Some(position) = self.entries.iter().position(|(key, _, _)| key == id)
            && let Some((_, _, bytes)) = self.entries.remove(position)
        {
            self.retained_bytes -= bytes;
        }
        let bytes = analysis.retained_bytes();
        self.retained_bytes += bytes;
        self.entries.push_back((id.into(), analysis, bytes));
        // Keep the current large project, but do not retain every game ever opened.
        while self.entries.len() > 1
            && (self.entries.len() > MAX_CACHED_PROJECTS || self.retained_bytes > MAX_CACHE_BYTES)
        {
            if let Some((_, _, bytes)) = self.entries.pop_front() {
                self.retained_bytes -= bytes;
            }
        }
    }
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

impl PreviewTranslationTarget {
    fn from_unit_ids(unit_ids: Option<&[String]>) -> Self {
        match unit_ids {
            Some(ids) => Self::Selected(ids.iter().cloned().collect()),
            None => Self::All,
        }
    }

    fn record(&mut self, unit_ids: Option<&[String]>) {
        match (self, unit_ids) {
            (Self::All, _) => {}
            (target, None) => *target = Self::All,
            (Self::Selected(existing), Some(ids)) => existing.extend(ids.iter().cloned()),
        }
    }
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
    parser: VnTextPatch,
    analysis: Arc<Mutex<AnalysisCache>>,
    tasks: Arc<Mutex<HashMap<String, TaskEntry>>>,
    pub(crate) reviews: Arc<std::sync::Mutex<HashMap<String, crate::engine_review::ReviewTask>>>,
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
            parser: VnTextPatch::new(tools),
            analysis: Arc::new(Mutex::new(AnalysisCache::default())),
            tasks: Arc::new(Mutex::new(HashMap::new())),
            reviews: Default::default(),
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
                (entry.visible_state().running || entry.reusable_terminal).then(|| StoredTaskState {
                    state: entry.visible_state().clone(),
                    task_summary: entry.summary.clone(),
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

    pub async fn task_states(&self) -> HashMap<String, TaskState> {
        self.tasks
            .lock()
            .await
            .iter()
            .map(|(id, entry)| (id.clone(), entry.visible_state().clone()))
            .collect()
    }

    pub(crate) async fn has_running_tasks(&self) -> bool {
        self.tasks
            .lock()
            .await
            .values()
            .any(|task| task.visible_state().running)
    }

    pub async fn cancel(&self, id: &str) {
        if let Some(entry) = self.tasks.lock().await.get(id) {
            if entry.state.running {
                entry.cancellation.cancel();
            } else if let Some(run) = &entry.translation {
                run.cancellation.cancel();
            }
        }
    }

    pub async fn cancel_preview_translation(&self, id: &str) {
        if let Some(run) = self
            .tasks
            .lock()
            .await
            .get(id)
            .and_then(|task| task.translation.as_ref())
        {
            run.cancellation.cancel();
        }
    }

    pub async fn task_state(&self, id: &str) -> Option<TaskState> {
        self.tasks
            .lock()
            .await
            .get(id)
            .map(|entry| entry.visible_state().clone())
    }

    pub(crate) async fn writing_review_evidence(&self, id: &str) -> bool {
        self.tasks
            .lock()
            .await
            .get(id)
            .is_some_and(|entry| entry.state.running && entry.writes_review_evidence)
    }

    /// Requests cancellation of all active project tasks and reviews before closing the host.
    pub async fn cancel_all_tasks(&self) -> bool {
        let mut active = false;
        for task in self.tasks.lock().await.values() {
            if task.state.running {
                task.cancellation.cancel();
                active = true;
            }
            if let Some(run) = &task.translation {
                run.cancellation.cancel();
                active = true;
            }
        }
        for review in self
            .review_tasks()
            .values()
            .filter(|review| review.state.running)
        {
            review.cancellation.cancel();
            active = true;
        }
        active
    }

    pub(crate) async fn cached_analysis(
        &self,
        id: &str,
    ) -> Result<Option<Arc<CachedAnalysis>>, CoreError> {
        let revision = self.workbench_revision.load(Ordering::Relaxed);
        if let Some(cached) = self.analysis.lock().await.get(id) {
            return Ok(Some(cached));
        }
        let directory = self.store.directory(id)?;
        let project = self.store.get(id).await?;
        let stored = tokio::task::spawn_blocking(move || {
            load_analysis(&directory, &project, &mut BTreeMap::new())
        })
        .await??;
        let Some(stored) = stored else {
            return Ok(None);
        };
        let stored = Arc::new(stored);
        let mut cache = self.analysis.lock().await;
        if let Some(current) = cache.get(id) {
            return Ok(Some(current));
        }
        if self.workbench_revision.load(Ordering::Relaxed) == revision {
            cache.insert(id, Arc::clone(&stored));
        }
        Ok(Some(stored))
    }

    pub(crate) async fn live_workbench(&self, id: &str) -> bool {
        self.tasks.lock().await.get(id).is_some_and(|t| {
            t.preview.is_some() || t.visible_state().running || t.translation.is_some()
        })
    }

    pub(crate) async fn workbench_analysis(
        &self,
        id: &str,
    ) -> Result<Option<Arc<CachedAnalysis>>, CoreError> {
        if let Some(preview) = self
            .tasks
            .lock()
            .await
            .get(id)
            .and_then(|task| task.preview.clone())
        {
            return Ok(Some(preview));
        }
        self.cached_analysis(id).await
    }

    pub(crate) async fn publish_translation_preview(
        &self,
        id: &str,
        extraction: Arc<ExtractionResult>,
    ) {
        if extraction.units.is_empty() {
            return;
        }
        let previous = {
            let tasks = self.tasks.lock().await;
            let Some(task) = tasks.get(id) else {
                return;
            };
            if !task.state.running || task.cancellation.is_cancelled() {
                return;
            }
            task.preview.clone()
        };
        if let Some(old) = previous.as_ref()
            && (std::ptr::eq(old.extraction(), extraction.as_ref())
                || old.extraction().units == extraction.units)
        {
            return;
        }
        let mut tasks = self.tasks.lock().await;
        if let Some(task) = tasks.get_mut(id)
            && task.state.running
            && !task.cancellation.is_cancelled()
        {
            let same_previous = match (&previous, &task.preview) {
                (None, None) => true,
                (Some(prev), Some(current)) => Arc::ptr_eq(prev, current),
                _ => false,
            };
            if !same_previous
                && task.preview.as_ref().is_some_and(|current| {
                    std::ptr::eq(current.extraction(), extraction.as_ref())
                        || current.extraction().units == extraction.units
                })
            {
                return;
            }
            task.preview = Some(Arc::new(CachedAnalysis::Preview(extraction)));
            let _ = self.events.send(AppEvent::PreviewChanged {
                project_id: id.into(),
            });
        }
    }

    pub(crate) async fn project_task_snapshot(
        &self,
        id: &str,
    ) -> (Option<TaskState>, bool, Option<PreviewTranslationStatus>) {
        let tasks = self.tasks.lock().await;
        let task = tasks.get(id);
        (
            task.map(|entry| entry.state.clone()),
            task.is_some_and(|entry| entry.preview.is_some()),
            task.and_then(|entry| entry.translation.as_ref().map(|run| run.status.clone())),
        )
    }

    pub(crate) async fn set_task_engine_progress(&self, id: &str, snapshot: serde_json::Value) {
        let mut tasks = self.tasks.lock().await;
        if let Some(entry) = tasks.get_mut(id)
            && entry.state.running
        {
            entry.engine_progress = Some(snapshot);
        }
    }

    pub(crate) async fn running_engine_progress(&self, id: &str) -> Option<serde_json::Value> {
        let tasks = self.tasks.lock().await;
        tasks
            .get(id)
            .filter(|entry| entry.state.running)
            .and_then(|entry| entry.engine_progress.clone())
    }

    pub(crate) async fn set_task_translation_progress(
        &self,
        id: &str,
        progress: &gamel10n_translation::execution::TranslationProgress,
    ) {
        let mut tasks = self.tasks.lock().await;
        if let Some(entry) = tasks.get_mut(id)
            && entry.state.running
        {
            entry.translation_progress = Some(LiveTranslationProgress {
                completed: progress.completed,
                total: progress.total,
                cache_hits: progress.cache_hits,
                failed: progress.failed,
                usage: progress.usage.clone(),
                units_per_second: progress.units_per_second,
                provider_states: progress.provider_states.clone(),
            });
        }
    }

    pub(crate) async fn running_translation_progress(
        &self,
        id: &str,
    ) -> Option<LiveTranslationProgress> {
        let tasks = self.tasks.lock().await;
        tasks
            .get(id)
            .filter(|entry| entry.state.running)
            .and_then(|entry| entry.translation_progress.clone())
    }

    pub(crate) async fn begin_preview_translation(
        &self,
        id: &str,
        resuming: bool,
        unit_ids: Option<&[String]>,
    ) -> Result<Option<(TaskGuard<'_>, Option<Arc<CachedAnalysis>>)>, CoreError> {
        let _project = self.lock_project(id).await?;
        if resuming {
            self.ensure_writable().await?;
            if self.store.get(id).await?.is_removed {
                return Err(CoreError::ProjectMissing(id.into()));
            }
        }
        let mut tasks = self.tasks.lock().await;
        let Some(entry) = tasks.get_mut(id) else {
            return Ok(None);
        };
        if entry.translation.is_some() {
            return Err(CoreError::ProjectBusy);
        }
        if entry.state.running {
            if !matches!(
                entry.state.operation.as_str(),
                task_op::ADAPT | task_op::RECOGNIZE
            ) || (!resuming && entry.preview.is_none())
            {
                return Err(CoreError::ProjectBusy);
            }
        } else if !resuming {
            return Ok(None);
        }
        if entry.state.running {
            match &mut entry.preview_translation_target {
                Some(existing) => existing.record(unit_ids),
                slot @ None => *slot = Some(PreviewTranslationTarget::from_unit_ids(unit_ids)),
            }
        }
        let state = TaskState {
            project_id: id.into(),
            operation: task_op::TRANSLATE.into(),
            running: true,
            message: "翻译任务等待执行。".into(),
            succeeded: None,
            patch_failure_unit_ids: Vec::new(),
        };
        let cancellation = CancellationToken::new();
        let active = Arc::new(());
        let done = Arc::new(Notify::new());
        let guard = TaskGuard::new(self, id, TaskKind::Preview, &active, cancellation.clone());
        entry.translation = Some(PreviewTranslation {
            _active: active,
            cancellation: cancellation.clone(),
            done,
            status: PreviewTranslationStatus {
                task: state,
                completed: 0,
                total: 0,
                usage: Default::default(),
                units_per_second: None,
                provider_states: Vec::new(),
            },
        });
        let _ = self.events.send(AppEvent::PreviewChanged {
            project_id: id.into(),
        });
        Ok(Some((guard, entry.preview.clone())))
    }

    pub async fn set_auto_install_after_adaptation(
        &self,
        id: &str,
        enabled: bool,
    ) -> Result<bool, CoreError> {
        let updated = {
            let mut tasks = self.tasks.lock().await;
            let Some(entry) = tasks.get_mut(id) else {
                return Err(CoreError::InvalidData("当前没有正在进行的智能适配任务。".into()));
            };
            if !entry.state.running
                || !matches!(
                    entry.state.operation.as_str(),
                    task_op::ADAPT | task_op::RECOGNIZE
                )
            {
                return Err(CoreError::InvalidData("仅可在识别与适配运行期间设置自动生成并安装补丁。".into()));
            }
            if enabled
                && entry.preview_translation_target.is_none()
                && entry.translation.is_none()
            {
                return Err(CoreError::InvalidData(
                    "请先在「翻译与校对」选择并翻译部分文本，再开启自动生成并安装。".into(),
                ));
            }
            entry.auto_install_after_adaptation = enabled;
            enabled
        };
        let _ = self.events.send(AppEvent::PreviewChanged {
            project_id: id.into(),
        });
        self.log_task_message(
            id,
            if updated {
                "已预约：适配完成后将自动使用已译文本生成并安装补丁。"
            } else {
                "已取消适配完成后自动生成并安装补丁。"
            },
        )
        .await;
        Ok(updated)
    }

    pub(crate) async fn preview_auto_install_state(&self, id: &str) -> (bool, bool) {
        self.tasks.lock().await.get(id).map_or((false, false), |entry| {
            let active_adapt = entry.state.running
                && matches!(
                    entry.state.operation.as_str(),
                    task_op::ADAPT | task_op::RECOGNIZE
                );
            if !active_adapt {
                return (false, false);
            }
            (
                entry.preview_translation_target.is_some() || entry.translation.is_some(),
                entry.auto_install_after_adaptation,
            )
        })
    }

    pub(crate) async fn is_auto_install_armed(&self, id: &str) -> bool {
        self.tasks
            .lock()
            .await
            .get(id)
            .is_some_and(|entry| entry.auto_install_after_adaptation)
    }

    pub(crate) async fn take_auto_install_plan(&self, id: &str) -> Option<PreviewTranslationTarget> {
        let mut tasks = self.tasks.lock().await;
        let entry = tasks.get_mut(id)?;
        let armed = entry.auto_install_after_adaptation;
        entry.auto_install_after_adaptation = false;
        let target = entry.preview_translation_target.take();
        armed.then(|| target.unwrap_or(PreviewTranslationTarget::All))
    }

    pub(crate) async fn clear_auto_install_state(&self, id: &str) {
        if let Some(entry) = self.tasks.lock().await.get_mut(id) {
            entry.auto_install_after_adaptation = false;
            entry.preview_translation_target = None;
        }
    }

    pub(crate) async fn await_preview_translation(
        &self,
        id: &str,
        cancellation: &CancellationToken,
        wait_message: &str,
    ) -> Result<(), CoreError> {
        let mut notified_user = false;
        loop {
            if cancellation.is_cancelled() {
                return Err(gamel10n_engines::EngineError::Cancelled.into());
            }
            let wait = {
                let tasks = self.tasks.lock().await;
                let Some(done) = tasks
                    .get(id)
                    .and_then(|entry| entry.translation.as_ref().map(|run| Arc::clone(&run.done)))
                else {
                    return Ok(());
                };
                let operation = tasks
                    .get(id)
                    .map(|entry| entry.state.operation.clone())
                    .unwrap_or_else(|| task_op::ADAPT.into());
                (done, operation)
            };
            let notified = wait.0.notified();
            // Re-check after registering the notification so a concurrent finish cannot be missed.
            let still_running = self
                .tasks
                .lock()
                .await
                .get(id)
                .is_some_and(|entry| entry.translation.is_some());
            if !still_running {
                return Ok(());
            }
            if !notified_user {
                self.progress(id, &wait.1, wait_message).await;
                notified_user = true;
            }
            tokio::select! {
                biased;
                _ = cancellation.cancelled() => {
                    return Err(gamel10n_engines::EngineError::Cancelled.into());
                }
                _ = notified => {}
            }
        }
    }

    pub(crate) async fn preview_translation_progress(
        &self,
        id: &str,
        message: &str,
        progress: Option<&gamel10n_translation::execution::TranslationProgress>,
    ) {
        if let Some(run) = self
            .tasks
            .lock()
            .await
            .get_mut(id)
            .and_then(|entry| entry.translation.as_mut())
        {
            run.status.task.message = message.into();
            if let Some(progress) = progress {
                run.status.completed = progress.completed;
                run.status.total = progress.total;
                run.status.usage = progress.usage.clone();
                run.status.units_per_second = progress.units_per_second;
                run.status.provider_states.clone_from(&progress.provider_states);
            }
        }
        self.log_task_message(id, message).await;
    }

    pub(crate) async fn finish_preview_translation(
        &self,
        id: &str,
        result: Result<String, String>,
    ) -> Result<(), CoreError> {
        let project = self.lock_project(id).await?;
        let message = {
            let mut tasks = self.tasks.lock().await;
            let Some(run) = tasks.get_mut(id).and_then(|entry| entry.translation.take()) else {
                return Ok(());
            };
            let _ = self
                .events
                .send(AppEvent::OperationEnded(task_op::PREVIEW_TRANSLATE));
            let _ = self.events.send(AppEvent::PreviewChanged {
                project_id: id.into(),
            });
            if run.cancellation.is_cancelled() {
                "翻译已暂停。".into()
            } else {
                result.unwrap_or_else(|error| {
                    self.report_task_warning(id, &error);
                    error
                })
            }
        };
        self.log_task_message(id, &message).await;
        drop(project);
        if let Err(error) = self.clean_replaced_adapters().await {
            self.report_task_warning(id, &format!("旧适配器版本暂未清理：{error}"));
        }
        Ok(())
    }

    pub async fn text_page(
        &self,
        id: &str,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> Result<TextPage, CoreError> {
        let Some(analysis) = self.workbench_analysis(id).await? else {
            return Ok(TextPage {
                total: 0,
                offset: 0,
                units: Vec::new(),
            });
        };
        if query.is_empty() {
            let all = &analysis.extraction().units;
            let offset = offset.min(all.len());
            let end = offset
                .saturating_add(limit.clamp(1, MAX_PAGE_SIZE))
                .min(all.len());
            return Ok(TextPage {
                total: all.len(),
                offset,
                units: all[offset..end].to_vec(),
            });
        }
        let query = query.to_lowercase();
        let mut total = 0;
        let mut units = Vec::new();
        for unit in &analysis.extraction().units {
            if !query.is_empty()
                && !unit.source_text.to_lowercase().contains(&query)
                && !unit.resource_path.to_lowercase().contains(&query)
            {
                continue;
            }
            if total >= offset && units.len() < limit.clamp(1, MAX_PAGE_SIZE) {
                units.push(unit.clone());
            }
            total += 1;
        }
        Ok(TextPage {
            total,
            offset,
            units,
        })
    }

    pub async fn extract_native(&self, id: &str, format: &str) -> Result<usize, CoreError> {
        let project = self.store.get(id).await?;
        let cancellation = self
            .begin(id, task_op::EXTRACT, "正在检查脚本格式。")
            .await?;
        let result = self.extract_inner(&project, format, &cancellation).await;
        self.finish(
            id,
            task_op::EXTRACT,
            result
                .as_ref()
                .map(|count| format!("提取完成，共 {count} 条文本。"))
                .map_err(ToString::to_string),
        )
        .await?;
        result
    }

    async fn extract_inner(
        &self,
        project: &GameProject,
        format: &str,
        cancellation: &CancellationToken,
    ) -> Result<usize, CoreError> {
        let response = self
            .parser
            .probe(&project.game_directory, format, cancellation)
            .await?;
        let probe = response.probe.ok_or_else(|| {
            CoreError::InvalidData(
                "该目录没有匹配的已解包脚本；封包或其他格式需要对应的引擎适配。".into(),
            )
        })?;
        self.progress(&project.id, task_op::EXTRACT, "正在核对原始脚本。")
            .await;
        let project_directory = self.store.directory(&project.id)?;
        let files = probe.required_files.clone();
        if files.is_empty() {
            return Err(CoreError::InvalidData("解析器未声明必需资源。".into()));
        }
        let source = project.game_directory.clone();
        let selected = files.clone();
        let token = cancellation.clone();
        let (input, hashes) = self
            .run_file_task(&project.id, task_op::EXTRACT, move |progress| {
                crate::engine_tasks::prepare_source(
                    &project_directory,
                    &source,
                    &selected,
                    None,
                    &token,
                    Some(progress),
                )
            })
            .await?;
        self.progress(&project.id, task_op::EXTRACT, "正在提取脚本文本。")
            .await;
        let mut request = AdapterRequest::new(OP_EXTRACT, input.directory());
        request.format = Some(format.into());
        request.resource_files = Some(files.clone());
        let response = self.parser.execute(&request, cancellation).await?;
        let extraction = response
            .extraction
            .ok_or_else(|| CoreError::InvalidData("解析器未返回提取结果。".into()))?;
        validate_units(&extraction.units)?;
        self.progress(&project.id, task_op::EXTRACT, "正在验证原文字节回填。")
            .await;
        let roundtrip = tempfile::tempdir()?;
        request.operation = OP_BUILD.into();
        request.output_directory = Some(roundtrip.path().to_path_buf());
        self.parser.execute(&request, cancellation).await?;
        for (relative, expected) in &hashes {
            if hash_file(&resolve_relative(roundtrip.path(), relative)?)? != *expected {
                return Err(CoreError::InvalidData(format!(
                    "原文回填改变了文件：{relative}"
                )));
            }
        }
        let count = extraction.units.len();
        let stored = StoredAnalysis {
            schema_version: ANALYSIS_SCHEMA_REFERENCE,
            coverage_pending: false,
            fixed_output_encoding: None,
            format: format.into(),
            source_directory: project.game_directory.clone(),
            resource_files: files,
            source_hashes: hashes,
            extraction,
            adapter: None,
            probe: Some(probe),
        };
        self.commit_analysis(&project.id, stored).await?;
        Ok(count)
    }

    /// Builds only inside the project domain. No files are installed in the game directory.
    pub async fn build_native(
        &self,
        id: &str,
        translations: BTreeMap<String, String>,
    ) -> Result<PathBuf, CoreError> {
        let cancellation = self
            .begin(id, task_op::BUILD, "正在检查原始脚本和译文。")
            .await?;
        let result = self.build_inner(id, translations, &cancellation).await;
        self.finish(
            id,
            task_op::BUILD,
            result
                .as_ref()
                .map(|path| format!("补丁已生成：{}", path.display()))
                .map_err(ToString::to_string),
        )
        .await?;
        result
    }

    async fn build_inner(
        &self,
        id: &str,
        mut translations: BTreeMap<String, String>,
        cancellation: &CancellationToken,
    ) -> Result<PathBuf, CoreError> {
        let cached = self
            .cached_analysis(id)
            .await?
            .ok_or_else(|| CoreError::InvalidData("请先提取脚本文本。".into()))?;
        let analysis = cached.native()?;
        SharedTextGroups::new(&analysis.extraction.units)?
            .expand_translations(&mut translations)?;
        gamel10n_engines::vntextpatch::normalize_patch_translations(
            &gamel10n_engines::AdapterHandle::Native { format: analysis.format.clone() },
            analysis.probe.as_ref(),
            &analysis.extraction.units,
            &mut translations,
        );
        let project = self.store.get(id).await?;
        let root = self.store.directory(id)?;
        let baseline = Arc::clone(&cached);
        let token = cancellation.clone();
        let (source, _) = self
            .run_file_task(id, task_op::BUILD, move |progress| {
                let baseline = baseline.native()?;
                let inputs = crate::engine_tasks::source_inputs(
                    &root,
                    &project.game_directory,
                    Some(baseline),
                    &token,
                    Some(progress.clone()),
                )?;
                crate::engine_tasks::prepare_source(
                    &root,
                    &project.game_directory,
                    &baseline.resource_files,
                    Some(&inputs),
                    &token,
                    Some(progress),
                )
            })
            .await?;
        let patch_root = self.store.directory(id)?.join(PATCHES_DIR);
        fs::create_dir_all(&patch_root)?;
        let patch = tempfile::Builder::new()
            .prefix("native-")
            .tempdir_in(&patch_root)?;
        let mut request = AdapterRequest::new(OP_BUILD, source.directory());
        request.format = Some(analysis.format.clone());
        request.resource_files = Some(analysis.resource_files.clone());
        request.output_directory = Some(patch.path().to_path_buf());
        request.translations = Some(translations.into());
        self.progress(id, task_op::BUILD, "正在回填译文并检查脚本结构。")
            .await;
        self.parser.execute(&request, cancellation).await?;
        request.operation = OP_VALIDATE.into();
        let response = self.parser.execute(&request, cancellation).await?;
        let validation = response
            .validation
            .ok_or_else(|| CoreError::InvalidData("解析器未返回验证结果。".into()))?;
        if !validation.passed || !validation.issues.is_empty() {
            return Err(CoreError::InvalidData("补丁未通过脚本结构验证。".into()));
        }
        Ok(patch.keep())
    }

    pub(crate) async fn commit_analysis(
        &self,
        id: &str,
        mut stored: StoredAnalysis,
    ) -> Result<(), CoreError> {
        let count = stored.extraction.units.len();
        let _project = self.lock_project(id).await?;
        let mut project = self.store.get(id).await?;
        stored.restore_output_encoding(self.data_directory())?;
        let encoding_warning =
            stored.output_encoding_warning(&crate::workbench::policy(&project.settings).target_language);
        if let Some(warning) = &encoding_warning
            && !stored.extraction.warnings.contains(warning)
        {
            stored.extraction.warnings.push(warning.clone());
        }
        let probe = stored.probe.as_ref();
        project.extra.remove("materialsCleanup");
        project.extra.insert(
            "analysis".into(),
            serde_json::json!({
                "adapterId": probe.map(|p| p.adapter_id.as_str()).unwrap_or(&stored.format),
                "adapterVersion": probe.map(|p| p.adapter_version.as_str()).unwrap_or("native-v1"),
                "sourceFingerprint": hash_text(&serde_json::to_string(&stored.source_hashes)
                    .map_err(|e| CoreError::InvalidData(e.to_string()))?),
                "unitCount": count,
                "resourceCount": stored.resource_files.len(),
                "engineId": probe.map(|p| p.engine_id.as_str()).unwrap_or(&stored.format),
                "completedAt": chrono::Utc::now().to_rfc3339(),
                "warnings": stored.extraction.warnings,
                "fixedOutputEncoding": stored.fixed_output_encoding,
                "coveragePending": stored.coverage_pending,
                "sourceMode": if stored.schema_version == ANALYSIS_SCHEMA_REFERENCE { "reference" } else { "snapshot" },
            }),
        );
        if let Some(probe) = probe {
            project
                .extra
                .insert("adapterId".into(), serde_json::json!(probe.adapter_id));
            project.extra.insert(
                "adapterVersion".into(),
                serde_json::json!(probe.adapter_version),
            );
        }
        let path = self.project_directory(id)?.join(NATIVE_EXTRACTION_FILE);
        let (stored, project) = tokio::task::spawn_blocking(move || -> Result<_, CoreError> {
            crate::launch::discover(&mut project, stored.probe.as_ref())?;
            write_json_compact(&path, &stored)?;
            Ok((stored, project))
        })
        .await??;
        // The extraction file is the commit point. Even if the lightweight summary
        // cannot be saved, subsequent operations must use these committed texts.
        self.analysis
            .lock()
            .await
            .insert(id, Arc::new(CachedAnalysis::Native(Box::new(stored))));
        if let Some(entry) = self.tasks.lock().await.get_mut(id) {
            entry.clear_preview(&self.events);
        }
        self.workbenches.lock().await.remove(id);
        self.invalidate_paged_workbench(id);
        self.store.save(&project).await?;
        if let Some(warning) = encoding_warning {
            self.log_task_message(id, &warning).await;
        }
        let _ = self.events.send(AppEvent::ProjectsChanged);
        Ok(())
    }

    pub(crate) async fn invalidate_project_cache(&self, id: &str) {
        let mut cache = self.analysis.lock().await;
        if let Some(position) = cache.entries.iter().position(|(key, _, _)| key == id)
            && let Some((_, _, bytes)) = cache.entries.remove(position)
        {
            cache.retained_bytes -= bytes;
        }
        drop(cache);
        self.workbenches.lock().await.remove(id);
        self.invalidate_paged_workbench(id);
        self.tasks.lock().await.remove(id);
        self.review_tasks().remove(id);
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

    pub(crate) async fn begin(
        &self,
        id: &str,
        operation: &str,
        message: &str,
    ) -> Result<TaskGuard<'_>, CoreError> {
        self.begin_with_review_evidence(
            id,
            operation,
            message,
            matches!(operation, task_op::RECOGNIZE | task_op::ADAPT),
        )
        .await
    }

    pub(crate) async fn begin_with_review_evidence(
        &self,
        id: &str,
        operation: &str,
        message: &str,
        writes_review_evidence: bool,
    ) -> Result<TaskGuard<'_>, CoreError> {
        let _project = self.lock_project(id).await?;
        let _lifecycle = self.project_lifecycle.lock().await;
        if self.store.get(id).await?.is_removed {
            return Err(CoreError::ProjectMissing(id.into()));
        }
        self.ensure_writable().await?;
        if self.tasks.lock().await.get(id).is_some_and(|entry| {
            entry.state.running
                || (entry.translation.is_some()
                    && !matches!(operation, task_op::ADAPT | task_op::RECOGNIZE))
        }) {
            return Err(CoreError::ProjectBusy);
        }
        if writes_review_evidence && self.review_running(id) {
            return Err(CoreError::InvalidData(
                "经验总结正在读取适配资料，请在总结结束或停止后重试。".into(),
            ));
        }
        let cancellation = CancellationToken::new();
        let state = TaskState {
            project_id: id.into(),
            operation: operation.into(),
            running: true,
            message: message.into(),
            succeeded: None,
            patch_failure_unit_ids: Vec::new(),
        };
        let project_directory = self.project_directory(id)?;
        let path = project_directory.join(TASK_STATE_FILENAME);
        let saved = state.clone();
        tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
            crate::engine_tasks::preserve_legacy_recognition(&project_directory, &path)?;
            write_json(&path, &saved)?;
            Ok(())
        })
        .await??;
        let order = self.next_task_order.fetch_add(1, Ordering::Relaxed);
        let mut tasks = self.tasks.lock().await;
        let (translation, preview_translation_target, auto_install_after_adaptation) =
            if let Some(previous) = tasks.get_mut(id) {
                let translation = previous.translation.take();
                let preserve_preview_auto = matches!(operation, task_op::ADAPT | task_op::RECOGNIZE)
                    && matches!(
                        previous.state.operation.as_str(),
                        task_op::ADAPT | task_op::RECOGNIZE
                    )
                    && (previous.preview_translation_target.is_some()
                        || previous.auto_install_after_adaptation);
                if preserve_preview_auto {
                    (
                        translation,
                        previous.preview_translation_target.take(),
                        previous.auto_install_after_adaptation,
                    )
                } else {
                    (translation, None, false)
                }
            } else {
                (None, None, false)
            };
        let active = Arc::new(());
        let mut guard = TaskGuard::new(
            self,
            id,
            TaskKind::Project(operation.into()),
            &active,
            cancellation.clone(),
        );
        if matches!(operation, task_op::ADAPT | task_op::RECOGNIZE) {
            guard.previous_build_failure = tasks.get(id).and_then(|previous| {
                let state = &previous.state;
                (state.operation == task_op::BUILD && !state.running && state.succeeded == Some(false))
                    .then(|| state.message.clone())
            });
        }
        tasks.insert(
            id.into(),
            TaskEntry {
                active: Some(active),
                preview: None,
                translation,
                preview_translation_target,
                auto_install_after_adaptation,
                translation_progress: None,
                engine_progress: None,
                state: state.clone(),
                writes_review_evidence,
                reusable_terminal: false,
                summary: None,
                cancellation: cancellation.clone(),
                order,
            },
        );
        drop(tasks);
        self.start_metrics(id, operation).await;
        let _ = self.events.send(AppEvent::TaskChanged(state));
        drop(_lifecycle);
        self.log_task_message(id, message).await;
        Ok(guard)
    }

    pub(crate) async fn progress(&self, id: &str, operation: &str, message: &str) {
        if !self.update_task_progress(id, operation, message).await {
            return;
        }
        self.log_task_message(id, message).await;
    }

    pub(crate) async fn update_task_progress(
        &self,
        id: &str,
        operation: &str,
        message: &str,
    ) -> bool {
        let mut tasks = self.tasks.lock().await;
        let Some(entry) = tasks.get_mut(id) else {
            return false;
        };
        if !entry.state.running || (entry.state.operation == operation && entry.state.message == message) {
            return false;
        }
        let state = TaskState {
            project_id: id.into(),
            operation: operation.into(),
            running: true,
            message: message.into(),
            succeeded: None,
            patch_failure_unit_ids: Vec::new(),
        };
        entry.state = state.clone();
        let _ = self.events.send(AppEvent::TaskChanged(state));
        true
    }

    pub(crate) async fn set_patch_failure_units(&self, id: &str, unit_ids: Vec<String>) {
        if let Some(entry) = self.tasks.lock().await.get_mut(id) {
            entry.state.patch_failure_unit_ids = unit_ids;
        }
    }

    pub(crate) async fn finish(
        &self,
        id: &str,
        operation: &str,
        result: Result<String, String>,
    ) -> Result<(), CoreError> {
        self.finish_with_log_source(id, operation, result, LogSource::Application)
            .await
    }

    pub(crate) async fn finish_with_log_source(
        &self,
        id: &str,
        operation: &str,
        result: Result<String, String>,
        log_source: LogSource,
    ) -> Result<(), CoreError> {
        let project_guard = self.lock_project(id).await?;
        let _lifecycle = self.project_lifecycle.lock().await;
        let (cancelled, patch_failure_unit_ids) = self.tasks.lock().await
            .get_mut(id)
            .map(|entry| {
                let cancelled = entry.cancellation.is_cancelled();
                let ids = if !cancelled && result.is_err() && operation == task_op::BUILD {
                    std::mem::take(&mut entry.state.patch_failure_unit_ids)
                } else {
                    Vec::new()
                };
                (cancelled, ids)
            })
            .unwrap_or_default();
        let succeeded = result.is_ok();
        let mut state = TaskState {
            project_id: id.into(),
            operation: operation.into(),
            running: false,
            message: if cancelled {
                "任务已暂停，已保存的结果可继续使用。".into()
            } else {
                result.unwrap_or_else(|error| error)
            },
            succeeded: if cancelled { None } else { Some(succeeded) },
            patch_failure_unit_ids,
        };
        let (summary, detail_error) = match self.completed_task_summary(&state) {
            Ok(summary) => (summary, None),
            Err(error) => (task_summary(&state), Some(error)),
        };
        self.finish_metrics(id, operation, state.succeeded).await;
        let path = self.store.directory(id)?.join(TASK_STATE_FILENAME);
        let saved = StoredTaskState {
            state: state.clone(),
            task_summary: Some(summary.clone()),
        };
        let persisted = tokio::task::spawn_blocking(move || write_json(&path, &saved))
            .await
            .map_err(CoreError::from)
            .and_then(|result| result.map_err(CoreError::from));
        if let Err(error) = &persisted {
            state.message = format!("任务终态保存失败：{error}；任务结果：{}", state.message);
            state.succeeded = Some(false);
        }
        if let Some(entry) = self.tasks.lock().await.get_mut(id) {
            entry.clear_preview(&self.events);
            entry.active = None;
            entry.state = state.clone();
            entry.reusable_terminal = persisted.is_ok();
            entry.summary = Some(summary.clone());
        }
        let _ = self.events.send(AppEvent::TaskChanged(state.clone()));
        persisted?;
        let summary_result = async {
            let mut project = self.store.get(id).await?;
            self.save_task_summary(&mut project, summary).await
        }
        .await;
        drop(_lifecycle);
        let source = if cancelled {
            LogSource::Application
        } else {
            log_source
        };
        self.log_task_message_from(id, &state.message, source).await;
        drop(project_guard);
        if matches!(
            operation,
            task_op::RECOGNIZE
                | task_op::ADAPT
                | task_op::EXTRACT
                | task_op::TRANSLATE
                | task_op::RETRANSLATE
                | task_op::BUILD
                | task_op::INSTALL
                | task_op::RESTORE
                | task_op::CLEANUP
        ) {
            let summary = if matches!(
                operation,
                task_op::TRANSLATE
                    | task_op::RETRANSLATE
                    | task_op::RECOGNIZE
                    | task_op::ADAPT
                    | task_op::EXTRACT
            ) {
                self.current_workbench_summary(id).await.ok().flatten()
            } else {
                None
            };
            let outdated = match operation {
                task_op::INSTALL if state.succeeded == Some(true) => Some(false),
                task_op::RESTORE if state.succeeded == Some(true) => Some(false),
                _ => None,
            };
            let _ = self
                .sync_project_library_state(id, summary.as_ref(), outdated)
                .await;
        }
        if let Some(error) = detail_error {
            self.report_task_warning(
                id,
                &format!("任务结果已保存，适配详情暂未加入摘要：{error}"),
            );
        }
        if let Err(error) = summary_result {
            self.report_task_warning(
                id,
                &format!("任务结果已保存，项目列表摘要暂未更新：{error}"),
            );
        }
        if let Err(error) = self.clean_replaced_adapters().await {
            self.report_task_warning(
                id,
                &format!("任务结果已保存，旧适配器版本暂未清理：{error}"),
            );
        }
        Ok(())
    }

    async fn save_task_summary(
        &self,
        project: &mut GameProject,
        summary: serde_json::Value,
    ) -> Result<(), CoreError> {
        if crate::projects::recognition_completed(&summary)
            && project.settings[RECOGNITION_GOAL] != task_op::REPAIR
        {
            if !project.settings.is_object() {
                project.settings = serde_json::json!({});
            }
            project.settings[RECOGNITION_GOAL] = task_op::REPAIR.into();
        } else if project.extra.get("taskSummary") == Some(&summary) {
            return Ok(());
        }
        project.extra.insert("taskSummary".into(), summary);
        self.store.save(project).await?;
        let _ = self.events.send(AppEvent::ProjectsChanged);
        Ok(())
    }

    fn completed_task_summary(&self, state: &TaskState) -> Result<serde_json::Value, CoreError> {
        let mut summary = task_summary(state);
        if state.operation == task_op::ADAPT && state.succeeded == Some(true) {
            let path = self
                .store
                .directory(&state.project_id)?
                .join(ADAPTATION_RESULT_FILE);
            if path.is_file() {
                let result: serde_json::Value = read_json(&path)?;
                summary["adaptationStatus"] = result["status"].clone();
                summary["pendingCoverageCount"] =
                    serde_json::json!(result["pendingCoverage"].as_array().map_or(0, Vec::len));
            }
        }
        Ok(summary)
    }

    pub(crate) async fn log_task_message(&self, id: &str, message: &str) {
        self.log_task_message_from(id, message, LogSource::Application)
            .await;
    }

    pub(crate) async fn log_task_message_from(&self, id: &str, message: &str, source: LogSource) {
        if let Err(error) = self.log_from(id, message, source).await {
            self.report_task_warning(id, &format!("日志写入失败：{error}"));
        }
    }

    pub(crate) fn report_task_warning(&self, id: &str, message: &str) {
        let _ = self.events.send(AppEvent::Log {
            project_id: id.into(),
            line: message.into(),
        });
    }
}

fn task_summary(state: &TaskState) -> serde_json::Value {
    serde_json::json!({
        "stage": match state.succeeded {
            Some(true) => "任务已完成",
            Some(false) => "任务失败",
            None => "任务已暂停",
        },
        "operation": state.operation,
        "succeeded": state.succeeded,
        "running": false,
    })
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
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_completed_recognition_changes_the_next_goal_to_repair() {
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        fs::create_dir(&game).unwrap();
        let app = Application::open(root.path().join("data"), &ToolPaths::new("missing"))
            .await
            .unwrap();
        let id = app.add_project(&game).await.unwrap().id;
        let details = app
            .project_directory(&id)
            .unwrap()
            .join("adaptation-result.json");
        for (operation, status, succeeded, expected) in [
            ("recognize", "", true, "repair"),
            ("recognize", "", true, "repair"),
            ("recognize", "", false, "recognize"),
            ("adapt", "Activated", true, "repair"),
            ("adapt", "Reused", true, "repair"),
            ("adapt", "BudgetExhausted", true, "recognize"),
            ("adapt", "WaitingForUser", true, "recognize"),
            ("adapt", "Incomplete", true, "recognize"),
            ("adapt", "Unsupported", true, "recognize"),
            ("adapt", "Failed", false, "recognize"),
            ("adapt", "Activated", false, "recognize"),
        ] {
            app.save_project_settings(&id, serde_json::json!({"recognitionGoal": "recognize"}))
                .await
                .unwrap();
            let _task = app.begin(&id, operation, "识别中").await.unwrap();
            write_json(&details, &serde_json::json!({"status": status})).unwrap();
            let result = if succeeded {
                Ok("结束".into())
            } else {
                Err("失败".into())
            };
            app.finish(&id, operation, result).await.unwrap();
            let project = app.open_project(&id).await.unwrap();
            assert_eq!(
                project.next_recognition_goal(),
                Some(expected),
                "{operation} {status}"
            );
            assert_eq!(
                project.settings["recognitionGoal"], expected,
                "{operation} {status}"
            );
        }
    }

    #[tokio::test]
    async fn repeated_successful_adaptation_recovers_its_new_summary_without_rereading_details() {
        let temporary = tempfile::tempdir().unwrap();
        let data = temporary.path().join("data");
        let game = temporary.path().join("game");
        fs::create_dir(&game).unwrap();
        let app = Application::open(data.clone(), &ToolPaths::new("missing"))
            .await
            .unwrap();
        let project = app.add_project(&game).await.unwrap();
        let directory = app.project_directory(&project.id).unwrap();
        let details = directory.join("adaptation-result.json");
        write_json(
            &details,
            &serde_json::json!({"status":"Activated", "pendingCoverage":[]}),
        )
        .unwrap();
        let _task = app
            .begin(&project.id, "adapt", "first adaptation")
            .await
            .unwrap();
        app.finish(&project.id, "adapt", Ok("first result".into()))
            .await
            .unwrap();
        drop(_task);
        let metadata = directory.join("game.json");
        let previous = fs::read(&metadata).unwrap();

        write_json(
            &details,
            &serde_json::json!({"status":"Activated", "pendingCoverage":["menu", "settings"]}),
        )
        .unwrap();
        let _task = app
            .begin(&project.id, "adapt", "second adaptation")
            .await
            .unwrap();
        fs::remove_file(&metadata).unwrap();
        fs::create_dir(&metadata).unwrap();
        app.finish(&project.id, "adapt", Ok("second result".into()))
            .await
            .unwrap();
        fs::remove_dir(&metadata).unwrap();
        fs::write(&metadata, previous).unwrap();
        fs::write(&details, "must recover from the committed task summary").unwrap();
        drop(_task);
        drop(app);

        let reopened = Application::open(data, &ToolPaths::new("missing"))
            .await
            .unwrap();
        let recovered = reopened.open_project(&project.id).await.unwrap();
        assert_eq!(recovered.extra["taskSummary"]["pendingCoverageCount"], 2);
        let saved: GameProject = read_json(&metadata).unwrap();
        assert_eq!(saved.extra["taskSummary"], recovered.extra["taskSummary"]);
        assert_eq!(
            reopened.task_state(&project.id).await.unwrap().message,
            "second result"
        );
    }

    #[tokio::test]
    async fn unavailable_adaptation_details_do_not_prevent_persisting_a_terminal_result() {
        let temporary = tempfile::tempdir().unwrap();
        let game = temporary.path().join("game");
        fs::create_dir(&game).unwrap();
        let app = Application::open(temporary.path().join("data"), &ToolPaths::new("missing"))
            .await
            .unwrap();
        let project = app.add_project(&game).await.unwrap();
        let directory = app.project_directory(&project.id).unwrap();
        fs::write(
            directory.join("adaptation-result.json"),
            "invalid detail payload",
        )
        .unwrap();
        let _task = app.begin(&project.id, "adapt", "starting").await.unwrap();
        let mut events = app.subscribe();

        app.finish(&project.id, "adapt", Ok("finished".into()))
            .await
            .unwrap();
        let saved: StoredTaskState = read_json(&directory.join("rust-task.json")).unwrap();
        assert_eq!(saved.state.succeeded, Some(true));
        assert_eq!(saved.task_summary.unwrap()["succeeded"], true);
        assert!(std::iter::from_fn(|| events.try_recv().ok()).any(|event| {
            matches!(event, AppEvent::Log { line, .. } if line.contains("适配详情暂未加入摘要"))
        }));
    }

    #[tokio::test]
    async fn cached_terminal_tasks_do_not_reread_task_or_adaptation_payloads() {
        let temporary = tempfile::tempdir().unwrap();
        let game = temporary.path().join("game");
        fs::create_dir(&game).unwrap();
        let app = Application::open(temporary.path().join("data"), &ToolPaths::new("missing"))
            .await
            .unwrap();
        let project = app.add_project(&game).await.unwrap();
        let directory = app.project_directory(&project.id).unwrap();
        write_json(
            &directory.join("adaptation-result.json"),
            &serde_json::json!({
                "status":"Activated", "pendingCoverage":[],
            }),
        )
        .unwrap();
        let _task = app.begin(&project.id, "adapt", "starting").await.unwrap();
        app.finish(&project.id, "adapt", Ok("finished".into()))
            .await
            .unwrap();
        fs::write(directory.join("rust-task.json"), "must not be read again").unwrap();
        fs::write(
            directory.join("adaptation-result.json"),
            "must not be read again",
        )
        .unwrap();
        let mut events = app.subscribe();

        app.open_project(&project.id).await.unwrap();
        assert_eq!(
            app.task_state(&project.id).await.unwrap().message,
            "finished"
        );
        assert!(events.try_recv().is_err());
    }

    #[tokio::test]
    async fn reopening_a_read_only_project_keeps_the_previous_writers_latest_task() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let game = root.path().join("game");
        fs::create_dir(&game).unwrap();
        let tools = ToolPaths::new("missing");
        let writer = Application::open(data.clone(), &tools).await.unwrap();
        let id = writer.add_project(&game).await.unwrap().id;
        writer
            .cleanup_materials(&id, &[crate::cleanup::CleanupCategory::SourceResources], None)
            .await
            .unwrap();
        let reader = Application::open(data.clone(), &tools).await.unwrap();
        assert_eq!(
            reader.open_project(&id).await.unwrap().extra["taskSummary"]["operation"],
            task_op::CLEANUP
        );

        assert!(writer.install_patch(&id).await.is_err());
        let latest = writer.open_project(&id).await.unwrap().extra["taskSummary"].clone();
        assert_eq!(latest["operation"], task_op::INSTALL);
        drop(writer);

        assert_eq!(reader.open_project(&id).await.unwrap().extra["taskSummary"], latest);
        assert_eq!(reader.task_state(&id).await.unwrap().operation, task_op::INSTALL);
        let reopened = Application::open(data, &tools).await.unwrap();
        assert_eq!(reopened.list_projects("").await[0].extra["taskSummary"], latest);
        assert_eq!(reopened.store.get(&id).await.unwrap().extra["taskSummary"], latest);
    }

    #[tokio::test]
    async fn unavailable_logs_do_not_prevent_starting_or_finishing_tasks() {
        let temporary = tempfile::tempdir().unwrap();
        let game = temporary.path().join("game");
        fs::create_dir(&game).unwrap();
        let app = Application::open(temporary.path().join("data"), &ToolPaths::new("missing"))
            .await
            .unwrap();
        let project = app.add_project(&game).await.unwrap();
        let directory = app.project_directory(&project.id).unwrap();
        fs::write(directory.join("logs"), "unavailable").unwrap();
        let mut events = app.subscribe();

        let _task = app
            .begin(&project.id, "translate", "starting")
            .await
            .unwrap();
        assert!(matches!(
            app.begin(&project.id, "build", "overlapping").await,
            Err(CoreError::ProjectBusy)
        ));
        app.finish(&project.id, "translate", Ok("finished".into()))
            .await
            .unwrap();

        let saved: TaskState = read_json(&directory.join("rust-task.json")).unwrap();
        assert!(!saved.running && saved.succeeded == Some(true));
        assert_eq!(
            app.task_state(&project.id).await.unwrap().message,
            "finished"
        );
        assert!(std::iter::from_fn(|| events.try_recv().ok()).any(|event| {
            matches!(event, AppEvent::Log { line, .. } if line.contains("日志写入失败"))
        }));
    }

    #[tokio::test]
    async fn failed_start_state_write_preserves_the_previous_terminal_state() {
        let temporary = tempfile::tempdir().unwrap();
        let game = temporary.path().join("game");
        fs::create_dir(&game).unwrap();
        let app = Application::open(temporary.path().join("data"), &ToolPaths::new("missing"))
            .await
            .unwrap();
        let project = app.add_project(&game).await.unwrap();
        let _task = app
            .begin(&project.id, "translate", "starting")
            .await
            .unwrap();
        app.finish(&project.id, "translate", Ok("finished".into()))
            .await
            .unwrap();
        let path = app
            .project_directory(&project.id)
            .unwrap()
            .join("rust-task.json");
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();

        assert!(app.begin(&project.id, "build", "starting").await.is_err());
        let state = app.task_state(&project.id).await.unwrap();
        assert!(!state.running && state.succeeded == Some(true) && state.message == "finished");
    }

    #[tokio::test]
    async fn terminal_state_write_failure_is_reported_without_leaving_a_busy_task() {
        let temporary = tempfile::tempdir().unwrap();
        let game = temporary.path().join("game");
        fs::create_dir(&game).unwrap();
        let app = Application::open(temporary.path().join("data"), &ToolPaths::new("missing"))
            .await
            .unwrap();
        let project = app.add_project(&game).await.unwrap();
        let _task = app
            .begin(&project.id, "translate", "starting")
            .await
            .unwrap();
        let path = app
            .project_directory(&project.id)
            .unwrap()
            .join("rust-task.json");
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        let mut events = app.subscribe();

        assert!(
            app.finish(&project.id, "translate", Ok("finished".into()))
                .await
                .is_err()
        );
        let state = app.task_state(&project.id).await.unwrap();
        assert!(!state.running && state.succeeded == Some(false));
        assert!(state.message.contains("任务终态保存失败"));
        assert!(
            matches!(events.try_recv().unwrap(), AppEvent::TaskChanged(state) if !state.running && state.succeeded == Some(false))
        );
        assert!(
            !app.update_task_progress(&project.id, "translate", "late progress")
                .await
        );
        fs::remove_dir(&path).unwrap();
        let _task = app.begin(&project.id, "build", "next task").await.unwrap();
    }

    #[tokio::test]
    async fn interrupted_tasks_are_durably_recovered_with_their_summary() {
        let temporary = tempfile::tempdir().unwrap();
        let data = temporary.path().join("data");
        let game = temporary.path().join("game");
        fs::create_dir(&game).unwrap();
        let app = Application::open(data.clone(), &ToolPaths::new("missing"))
            .await
            .unwrap();
        let project = app.add_project(&game).await.unwrap();
        let _task = app
            .begin(&project.id, "translate", "starting")
            .await
            .unwrap();
        // A process exit skips the task guard destructor.
        std::mem::forget(_task);
        drop(app);

        let reopened = Application::open(data, &ToolPaths::new("missing"))
            .await
            .unwrap();
        let recovered = reopened.open_project(&project.id).await.unwrap();
        let state: TaskState = read_json(
            &reopened
                .project_directory(&project.id)
                .unwrap()
                .join("rust-task.json"),
        )
        .unwrap();
        assert!(!state.running && state.succeeded.is_none() && state.message.contains("中断"));
        assert_eq!(
            recovered.extra["taskSummary"],
            serde_json::json!({
                "stage":"任务已暂停", "operation":"translate", "succeeded":null, "running":false,
            })
        );
        assert_eq!(
            reopened.list_projects("").await[0].extra["taskSummary"],
            recovered.extra["taskSummary"]
        );
    }

    #[tokio::test]
    async fn opening_a_terminal_task_recovers_a_failed_project_summary_write() {
        let temporary = tempfile::tempdir().unwrap();
        let data = temporary.path().join("data");
        let game = temporary.path().join("game");
        fs::create_dir(&game).unwrap();
        let app = Application::open(data.clone(), &ToolPaths::new("missing"))
            .await
            .unwrap();
        let project = app.add_project(&game).await.unwrap();
        let _task = app
            .begin(&project.id, "translate", "starting")
            .await
            .unwrap();
        let path = app
            .project_directory(&project.id)
            .unwrap()
            .join("game.json");
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();

        app.finish(&project.id, "translate", Ok("finished".into()))
            .await
            .unwrap();
        assert_eq!(
            app.task_state(&project.id).await.unwrap().succeeded,
            Some(true)
        );
        fs::remove_dir(&path).unwrap();
        write_json(&path, &project).unwrap();
        drop(_task);
        drop(app);

        let reopened = Application::open(data, &ToolPaths::new("missing"))
            .await
            .unwrap();
        let recovered = reopened.open_project(&project.id).await.unwrap();
        let saved: GameProject = read_json(&path).unwrap();
        assert_eq!(saved.extra["taskSummary"]["succeeded"], true);
        assert_eq!(saved.extra["taskSummary"], recovered.extra["taskSummary"]);
    }

    #[tokio::test]
    async fn completed_tasks_keep_full_details_outside_the_project_index() {
        let temporary = tempfile::tempdir().unwrap();
        let data = temporary.path().join("data");
        let game = temporary.path().join("game");
        fs::create_dir(&game).unwrap();
        let app = Application::open(data.clone(), &ToolPaths::new("missing"))
            .await
            .unwrap();
        let project = app.add_project(&game).await.unwrap();
        let message = "完整适配结果。\n支持对白，但设置文字未覆盖。\n先试译并进游戏检查字体。";
        write_json(
            &app.project_directory(&project.id)
                .unwrap()
                .join("adaptation-result.json"),
            &serde_json::json!({"status":"Activated", "pendingCoverage":["设置文字"]}),
        )
        .unwrap();
        let _task = app.begin(&project.id, "adapt", "starting").await.unwrap();
        app.finish(&project.id, "adapt", Ok(message.into()))
            .await
            .unwrap();
        let index = app.list_projects("").await.remove(0);
        let reopened = Application::open(data, &ToolPaths::new("missing"))
            .await
            .unwrap();
        reopened.open_project(&project.id).await.unwrap();
        assert_eq!(
            (
                &index.extra["taskSummary"],
                reopened
                    .task_state(&project.id)
                    .await
                    .unwrap()
                    .message
                    .as_str()
            ),
            (
                &serde_json::json!({"stage":"任务已完成", "operation":"adapt", "succeeded":true, "running":false, "adaptationStatus":"Activated", "pendingCoverageCount":1}),
                message
            ),
        );
    }

    #[tokio::test]
    async fn running_projects_keep_start_order_until_the_task_finishes() {
        let temporary = tempfile::tempdir().unwrap();
        let app = Application::open(temporary.path().join("data"), &ToolPaths::new("missing"))
            .await
            .unwrap();
        let mut ids = Vec::new();
        for (index, name) in ["Z first task", "A second task", "Newest idle"]
            .iter()
            .enumerate()
        {
            let directory = temporary.path().join(name);
            fs::create_dir(&directory).unwrap();
            let mut project = app.add_project(&directory).await.unwrap();
            project.extra.insert(
                "updatedAt".into(),
                serde_json::json!(format!("2026-11-0{}T00:00:00Z", index + 1)),
            );
            app.store.save(&project).await.unwrap();
            ids.push(project.id);
        }
        let _task = app.begin(&ids[0], "translate", "queued").await.unwrap();
        let _task = app.begin(&ids[1], "translate", "queued").await.unwrap();
        let initial: Vec<_> = app
            .list_projects("")
            .await
            .into_iter()
            .map(|p| p.id)
            .collect();
        app.update_task_progress(&ids[1], "translate", "progress")
            .await;
        let progress: Vec<_> = app
            .list_projects("")
            .await
            .into_iter()
            .map(|p| p.id)
            .collect();
        app.finish(&ids[0], "translate", Ok("finished".into()))
            .await
            .unwrap();
        let finished: Vec<_> = app
            .list_projects("")
            .await
            .into_iter()
            .map(|p| p.id)
            .collect();
        assert_eq!(
            [initial, progress, finished],
            [
                vec![ids[0].clone(), ids[1].clone(), ids[2].clone()],
                vec![ids[0].clone(), ids[1].clone(), ids[2].clone()],
                vec![ids[1].clone(), ids[2].clone(), ids[0].clone()],
            ]
        );
        app.finish(&ids[1], "translate", Ok("finished".into()))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn project_snapshot_exposes_live_translation_progress_while_running() {
        let temporary = tempfile::tempdir().unwrap();
        let app = Application::open(temporary.path().join("data"), &ToolPaths::new("missing"))
            .await
            .unwrap();
        let game = temporary.path().join("game");
        fs::create_dir(&game).unwrap();
        let project = app.add_project(&game).await.unwrap();
        let _task = app
            .begin(&project.id, "translate", "正在翻译")
            .await
            .unwrap();
        let progress = gamel10n_translation::execution::TranslationProgress {
            stage: "翻译".into(),
            message: "已完成 12 / 50 条。".into(),
            completed: 12,
            total: 50,
            cache_hits: 4,
            failed: 1,
            usage: gamel10n_translation::TokenUsage {
                input_tokens: 1200,
                output_tokens: 400,
                cached_tokens: Some(300),
                estimated: false,
            },
            units_per_second: Some(2.5),
            provider_states: Vec::new(),
            updates: Default::default(),
            failure_updates: Default::default(),
        };
        app.set_task_translation_progress(&project.id, &progress)
            .await;

        let running = app.project_snapshot(&project.id).await.unwrap();
        let live = running.translation_progress.unwrap();
        assert_eq!(
            (
                live.completed,
                live.total,
                live.cache_hits,
                live.failed,
                live.usage.input_tokens,
                live.usage.output_tokens,
                live.usage.cached_tokens,
                live.units_per_second,
            ),
            (12, 50, 4, 1, 1200, 400, Some(300), Some(2.5))
        );

        app.finish(&project.id, "translate", Ok("done".into()))
            .await
            .unwrap();
        let finished = app.project_snapshot(&project.id).await.unwrap();
        assert!(finished.translation_progress.is_none());
    }
}
