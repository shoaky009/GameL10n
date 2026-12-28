//! Batch planning, durable request receipts, cache reuse and translation API fallback.

mod batches;
mod planning;

use crate::{
    TokenUsage, TranslationUnit,
    compatibility::legacy_json,
    edits::{EditChanges, EditStore},
    files::{hash_text, read_json, write_json},
    provider::{OpenAiProvider, ProviderError, TranslationResponse, diagnostic_codes},
    storage::{
        MemoryEntry, PreparedPolicy, StorageError, TranslationEdit, TranslationMemory,
        TranslationPolicy, now, read_recoverable,
    },
    text,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    fs::{self, File, OpenOptions},
    io::{BufReader, BufWriter, Seek, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

pub const MEMORY_DIR: &str = "memory";
pub const TRANSLATION_ERRORS_FILE: &str = "translation-errors.json";
pub const RETRANSLATION_ID_HEX_LEN: usize = 32;
pub const ISSUE_PROVIDER_REFUSAL: &str = "provider-refusal";
pub const ISSUE_PROVIDER_REQUEST_FAILED: &str = "provider-request-failed";
pub const ISSUE_REQUEST_OUTCOME_UNKNOWN: &str = "request-outcome-unknown";

const MAX_BATCH_RETRIES: usize = 5;
const RETRY_DELAY_SECS: u64 = 10;
const NETWORK_RECOVERY_DELAY_SECS: u64 = 15;
const MAX_SINGLE_ITEM_ATTEMPTS: usize = 2;
const MAX_NETWORK_RECOVERY_PASSES: usize = 10;
/// Legacy response diagnostics that can be discarded after a run.
pub const LEGACY_RESPONSES_DIR: &str = "responses";
const LEGACY_REQUEST_SUFFIX: &str = ".request.json";
const LEGACY_REFUSAL_SUFFIX: &str = ".refusal.json";
const STAGE_CACHE_LOOKUP: &str = "查询缓存";
const STAGE_TRANSLATING: &str = "翻译";
const RATE_WINDOW: Duration = Duration::from_secs(60);
const MIN_RATE_ELAPSED_SECS: f64 = 0.1;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TranslationOptions {
    pub batch_size: usize,
    /// The initial providers accept new batches in parallel. Later providers are ordered backups.
    pub primary_provider_count: usize,
    pub unit_ids: Option<Vec<String>>,
    pub candidate_only: bool,
    pub retranslation_id: Option<String>,
    pub retry_uncertain_requests: bool,
    /// Host requests a patch after successful translation; resource building remains in core.
    pub build_patch_after: bool,
    /// Host requests installing the built patch after successful translation.
    #[serde(default)]
    pub install_patch_after: bool,
    /// Materialize the returned text map only when the caller needs it. Never persisted.
    #[serde(skip)]
    pub collect_translations: bool,
}
impl TranslationOptions {
    pub const DEFAULT_BATCH_SIZE: usize = 50;
    pub const MAX_BATCH_SIZE: usize = 80;
}
impl Default for TranslationOptions {
    fn default() -> Self {
        Self {
            batch_size: Self::DEFAULT_BATCH_SIZE,
            primary_provider_count: 1,
            unit_ids: None,
            candidate_only: false,
            retranslation_id: None,
            retry_uncertain_requests: true,
            build_patch_after: false,
            install_patch_after: false,
            collect_translations: true,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranslationProgress {
    pub stage: String,
    pub completed: usize,
    pub total: usize,
    pub cache_hits: usize,
    pub failed: usize,
    pub usage: TokenUsage,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub units_per_second: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provider_states: Vec<TranslationProviderProgress>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub updates: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub failure_updates: BTreeMap<String, Option<String>>,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TranslationProviderProgress {
    pub provider_index: usize,
    pub display_name: String,
    pub model: String,
    pub is_primary: bool,
    pub max_concurrency: usize,
    pub in_flight: usize,
    pub completed: usize,
    pub disabled: bool,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranslationRunResult {
    pub translations: BTreeMap<String, String>,
    pub cache_hits: usize,
    pub usage: TokenUsage,
    pub total: usize,
    pub completed: usize,
    pub failed: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum ExecutionError {
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error(transparent)]
    File(#[from] crate::files::FileError),
    #[error("文件操作失败：{0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Invalid(String),
    #[error("任务已暂停，已完成译文已保存。再次开始可继续处理。")]
    Cancelled,
    #[error("上次请求结果未知，服务商可能已处理或计费。请确认是否重新发送；已保存译文不会重发。")]
    Uncertain,
    #[error("所有可用翻译 API 均未返回该批次译文。已完成译文已保存。")]
    Refused,
    #[error("API 请求重试 5 次后仍失败。已完成译文已保存。最后一次失败：{0}")]
    Retries(String),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedIssue {
    pub code: String,
    pub message: String,
    pub unit_id: Option<String>,
    #[serde(default)]
    pub memory_key: Option<String>,
}
pub fn load_issues(directory: &Path) -> Vec<RecordedIssue> {
    read_json::<Vec<RecordedIssue>>(&directory.join(TRANSLATION_ERRORS_FILE)).unwrap_or_default()
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct PendingTranslation {
    id: String,
    memory_key: String,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct TranslationIntent {
    request_key: String,
    provider: String,
    sent_at: String,
    units: Vec<PendingTranslation>,
    #[serde(default)]
    candidate_only: bool,
    #[serde(default)]
    retranslation_id: Option<String>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    request: TranslationIntent,
    #[serde(default)]
    response: Option<TranslationResponse>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    prior_outcome_unknown: bool,
}
#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExecutionJournal {
    #[serde(default)]
    pending: BTreeMap<String, Receipt>,
    /// Refusal routing belongs to one resumable translation task. Paid receipts span tasks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refusal_task_id: Option<uuid::Uuid>,
    #[serde(default)]
    refusals: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    refused_units: BTreeMap<String, BTreeSet<String>>,
    #[serde(default)]
    usage: TokenUsage,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    legacy_receipts: BTreeSet<String>,
}

fn cancelled(cancellation: &CancellationToken) -> Result<(), ExecutionError> {
    if cancellation.is_cancelled() {
        Err(ExecutionError::Cancelled)
    } else {
        Ok(())
    }
}

#[derive(Clone)]
pub struct TranslationEngine {
    directory: PathBuf,
    legacy_memory: Option<PathBuf>,
    #[cfg(test)]
    retry_delay_override: Option<Duration>,
    #[cfg(test)]
    network_recovery_delay_override: Option<Duration>,
}

/// The host saves the ID with a resumable task and passes it again on each continuation.
/// A missing ID identifies a scope saved before task IDs were introduced.
#[derive(Clone, Copy)]
pub struct TranslationTask<'a> {
    pub id: Option<uuid::Uuid>,
    pub options: &'a TranslationOptions,
}
type Batch<'a> = Vec<Vec<&'a TranslationUnit>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BatchFailureKind {
    Terminal,
    Content { batch_size: usize },
    Network,
    Uncertain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecoveryKind {
    Network,
    Content { failed_batch_size: usize },
    Terminal,
}

#[derive(Default)]
struct RecoveryTracker {
    pending: HashMap<String, RecoveryKind>,
    terminal_units: HashSet<String>,
    single_item_attempts: HashMap<String, usize>,
    last_network_failure: Option<tokio::time::Instant>,
    network_stopped: bool,
    network_passes: usize,
}

impl RecoveryTracker {
    fn record_success(&mut self, memory_key: &str) {
        self.pending.remove(memory_key);
    }

    fn record_failure(
        &mut self,
        memory_key: &str,
        kind: BatchFailureKind,
        all_active_refused: bool,
        retry_uncertain: bool,
    ) {
        if all_active_refused {
            self.pending
                .insert(memory_key.to_owned(), RecoveryKind::Terminal);
            return;
        }
        let next = match kind {
            BatchFailureKind::Terminal => RecoveryKind::Terminal,
            BatchFailureKind::Uncertain if !retry_uncertain => RecoveryKind::Terminal,
            BatchFailureKind::Uncertain | BatchFailureKind::Network => {
                self.last_network_failure = Some(tokio::time::Instant::now());
                RecoveryKind::Network
            }
            BatchFailureKind::Content { batch_size } => {
                if batch_size <= 1 {
                    let attempts = self
                        .single_item_attempts
                        .entry(memory_key.to_owned())
                        .or_insert(0);
                    *attempts += 1;
                    if *attempts >= MAX_SINGLE_ITEM_ATTEMPTS {
                        RecoveryKind::Terminal
                    } else {
                        RecoveryKind::Content {
                            failed_batch_size: 1,
                        }
                    }
                } else {
                    let effective = match self.pending.get(memory_key) {
                        Some(RecoveryKind::Content { failed_batch_size }) => {
                            (*failed_batch_size).min(batch_size)
                        }
                        _ => batch_size,
                    };
                    RecoveryKind::Content {
                        failed_batch_size: effective,
                    }
                }
            }
        };
        self.pending.insert(memory_key.to_owned(), next);
    }
}

enum RecoveryLane {
    Content { batch_limit: usize },
    Network,
}

struct RecoveryPass<'a> {
    lane: RecoveryLane,
    groups: Batch<'a>,
}

fn shrink_batch_size(size: usize) -> usize {
    if size <= 4 { 1 } else { size / 4 }
}

struct TranslationRun<'a, F> {
    engine: &'a TranslationEngine,
    providers: &'a [OpenAiProvider],
    refusal_scopes: Vec<String>,
    policy: &'a Arc<PreparedPolicy>,
    options: &'a TranslationOptions,
    cancellation: &'a CancellationToken,
    journal: ExecutionJournal,
    journal_path: PathBuf,
    completed: CompletedTranslations,
    failed: BTreeSet<String>,
    recovery: RecoveryTracker,
    cache_hits: usize,
    usage: TokenUsage,
    total: usize,
    rate_tracker: Option<RateTracker>,
    provider_states: Vec<TranslationProviderProgress>,
    batching: Vec<batches::ProviderBatching>,
    report: F,
}

struct RateTracker {
    window_start: Instant,
    samples: VecDeque<(Instant, usize)>,
    window_units: usize,
}

impl RateTracker {
    fn start(now: Instant) -> Self {
        Self {
            window_start: now,
            samples: VecDeque::new(),
            window_units: 0,
        }
    }

    fn record(&mut self, now: Instant, delta: usize) {
        if delta == 0 {
            return;
        }
        self.samples.push_back((now, delta));
        self.window_units += delta;
        while self.samples.len() > 1
            && let Some(&(at, count)) = self.samples.front()
            && now.saturating_duration_since(at) > RATE_WINDOW
        {
            self.samples.pop_front();
            self.window_units = self.window_units.saturating_sub(count);
            self.window_start = at;
        }
    }

    fn units_per_second(&self, now: Instant) -> Option<f64> {
        if self.window_units == 0 || self.samples.is_empty() {
            return None;
        }
        let mut window_start = self.window_start;
        let mut window_units = self.window_units;
        for &(at, count) in self.samples.iter().take(self.samples.len() - 1) {
            if now.saturating_duration_since(at) <= RATE_WINDOW {
                break;
            }
            window_units = window_units.saturating_sub(count);
            window_start = at;
        }
        let elapsed = now.saturating_duration_since(window_start).as_secs_f64();
        if window_units == 0 || elapsed < MIN_RATE_ELAPSED_SECS {
            return None;
        }
        let rate = window_units as f64 / elapsed;
        (rate.is_finite() && rate > 0.0).then_some(rate)
    }
}
struct CommitState {
    memory: TranslationMemory,
    issues: Vec<RecordedIssue>,
}
#[derive(Default)]
struct CommittedResponse {
    // Receipt settlement follows the paid result, even when a draft overrides the visible text.
    settled_keys: HashSet<String>,
    effective: BTreeMap<String, String>,
    draft_failed: HashSet<String>,
}

struct CommitOptions {
    candidate_only: bool,
    retranslation_id: Option<String>,
}

// Keep result snapshots on disk so API waits retain IDs, not every completed translation.
// These snapshots also preserve results if a user edits or deletes a correction during the run.
struct CompletedTranslations {
    ids: HashSet<String>,
    writer: Option<BufWriter<File>>,
}
impl CompletedTranslations {
    fn new(directory: &Path, collect_translations: bool) -> Result<Self, ExecutionError> {
        fs::create_dir_all(directory)?;
        Ok(Self {
            ids: HashSet::new(),
            writer: if collect_translations {
                Some(BufWriter::new(tempfile::tempfile_in(directory)?))
            } else {
                None
            },
        })
    }

    fn insert(&mut self, id: &str, text: &str) -> Result<(), ExecutionError> {
        if let Some(writer) = &mut self.writer {
            serde_json::to_writer(&mut *writer, &(id, text)).map_err(Self::json_error)?;
            writer.write_all(b"\n")?;
        }
        self.ids.insert(id.into());
        Ok(())
    }

    fn contains_key(&self, id: &str) -> bool {
        self.ids.contains(id)
    }

    fn len(&self) -> usize {
        self.ids.len()
    }

    fn into_translations(self) -> Result<BTreeMap<String, String>, ExecutionError> {
        drop(self.ids);
        let Some(mut writer) = self.writer else {
            return Ok(BTreeMap::new());
        };
        writer.rewind()?;
        let file = writer.into_inner().map_err(|error| error.into_error())?;
        serde_json::Deserializer::from_reader(BufReader::new(file))
            .into_iter::<(String, String)>()
            .map(|entry| entry.map_err(Self::json_error))
            .collect()
    }

    fn json_error(source: serde_json::Error) -> ExecutionError {
        crate::files::FileError::Json {
            path: "临时翻译结果".into(),
            source,
        }
        .into()
    }
}

impl TranslationEngine {
    pub fn new(directory: PathBuf, legacy_memory: Option<PathBuf>) -> Self {
        Self {
            directory,
            legacy_memory,
            #[cfg(test)]
            retry_delay_override: None,
            #[cfg(test)]
            network_recovery_delay_override: None,
        }
    }

    #[cfg(test)]
    fn with_test_delays(mut self, retry: Duration, network_recovery: Duration) -> Self {
        self.retry_delay_override = Some(retry);
        self.network_recovery_delay_override = Some(network_recovery);
        self
    }

    fn retry_delay(&self) -> Duration {
        #[cfg(test)]
        if let Some(delay) = self.retry_delay_override {
            return delay;
        }
        Duration::from_secs(RETRY_DELAY_SECS)
    }

    fn network_recovery_delay(&self) -> Duration {
        #[cfg(test)]
        if let Some(delay) = self.network_recovery_delay_override {
            return delay;
        }
        Duration::from_secs(NETWORK_RECOVERY_DELAY_SECS)
    }

    /// Starts an independent task. Use `run_task` with a saved ID to resume refusal routing.
    pub async fn run<F>(
        &self,
        all_units: &[TranslationUnit],
        providers: &[OpenAiProvider],
        policy: &TranslationPolicy,
        options: &TranslationOptions,
        cancellation: &CancellationToken,
        report: F,
    ) -> Result<TranslationRunResult, ExecutionError>
    where
        F: FnMut(TranslationProgress),
    {
        self.run_task(
            all_units,
            providers,
            policy,
            TranslationTask {
                id: Some(uuid::Uuid::new_v4()),
                options,
            },
            cancellation,
            report,
        )
        .await
    }

    pub async fn run_task<F>(
        &self,
        all_units: &[TranslationUnit],
        providers: &[OpenAiProvider],
        policy: &TranslationPolicy,
        task: TranslationTask<'_>,
        cancellation: &CancellationToken,
        report: F,
    ) -> Result<TranslationRunResult, ExecutionError>
    where
        F: FnMut(TranslationProgress),
    {
        let options = task.options;
        let (selected, units) = planning::select_units(all_units, providers, policy, options)?;
        let memory = TranslationMemory::load(
            self.directory.join(MEMORY_DIR),
            self.legacy_memory.as_deref(),
        )?;
        let journal_path = self.directory.join("translation-execution.json");
        let mut journal = if journal_path.is_file() {
            read_json(&journal_path)?
        } else {
            ExecutionJournal::default()
        };
        // Candidate requests have no resumable scope and can run between a pause and a resume.
        if !options.candidate_only && journal.refusal_task_id != task.id {
            journal.refusals.clear();
            journal.refused_units.clear();
            journal.refusal_task_id = task.id;
        }
        let mut state = CommitState {
            memory,
            issues: load_issues(&self.directory),
        };
        let prepared = Arc::new(policy.clone().prepare(units.len()));
        // Row refusals survive regrouping on resume and belong to one provider and operation.
        let refusal_scopes = batches::provider_refusal_scopes(providers, options);
        let mut run = TranslationRun {
            engine: self,
            providers,
            refusal_scopes,
            policy: &prepared,
            options,
            cancellation,
            journal,
            journal_path,
            completed: CompletedTranslations::new(&self.directory, options.collect_translations)?,
            failed: BTreeSet::new(),
            recovery: RecoveryTracker::default(),
            cache_hits: 0,
            usage: TokenUsage::default(),
            total: units.len(),
            rate_tracker: None,
            batching: providers
                .iter()
                .map(batches::ProviderBatching::new)
                .collect(),
            provider_states: providers
                .iter()
                .enumerate()
                .map(|(index, provider)| TranslationProviderProgress {
                    provider_index: index,
                    display_name: provider.display_name().into(),
                    model: provider.model().into(),
                    is_primary: index < options.primary_provider_count,
                    max_concurrency: if options.candidate_only {
                        1
                    } else {
                        provider.max_concurrency()
                    },
                    in_flight: 0,
                    completed: 0,
                    disabled: false,
                })
                .collect(),
            report,
        };

        run.emit(STAGE_CACHE_LOOKUP, "正在加载历史译文。".into());
        state = run
            .recover_receipts(all_units, selected.as_ref(), state)
            .await?;
        drop(selected);
        let directory = self.directory.clone();
        let edit_store = tokio::task::spawn_blocking(move || EditStore::open(&directory))
            .await
            .map_err(|error| ExecutionError::Invalid(error.to_string()))??;
        run.load_history(&units, &edit_store, &mut state)?;
        let groups = run.group_pending(&units, &mut state.issues)?;
        run.emit(
            STAGE_CACHE_LOOKUP,
            format!("已加载 {} 条历史译文。", run.cache_hits),
        );

        state = run
            .execute_with_recovery(&units, groups, &edit_store, state)
            .await?;
        run.resolve_manual_edits(&units, &edit_store, &mut state.issues)?;
        tokio::task::spawn_blocking(move || edit_store.compact())
            .await
            .map_err(|error| ExecutionError::Invalid(error.to_string()))??;
        run.finish()
    }

    async fn commit_responses(
        &self,
        units: &[&TranslationUnit],
        policy: &Arc<PreparedPolicy>,
        options: &TranslationOptions,
        responses: Vec<(TranslationIntent, TranslationResponse)>,
        mut state: CommitState,
    ) -> Result<(CommitState, CommittedResponse), ExecutionError> {
        let engine = self.clone();
        let units: Vec<_> = units.iter().map(|unit| (*unit).clone()).collect();
        let policy = Arc::clone(policy);
        let options = CommitOptions {
            candidate_only: options.candidate_only,
            retranslation_id: options.retranslation_id.clone(),
        };
        tokio::task::spawn_blocking(move || {
            let updates = engine
                .commit_responses_locked(&units, &policy, &options, &responses, &mut state)?;
            Ok((state, updates))
        })
        .await
        .map_err(|error| ExecutionError::Invalid(format!("保存翻译结果失败：{error}")))?
    }

    fn commit_responses_locked(
        &self,
        units: &[TranslationUnit],
        policy: &PreparedPolicy,
        options: &CommitOptions,
        responses: &[(TranslationIntent, TranslationResponse)],
        state: &mut CommitState,
    ) -> Result<CommittedResponse, ExecutionError> {
        let CommitState { memory, issues } = state;
        let mut committed = CommittedResponse::default();
        let mut translations = HashMap::new();
        for (intent, response) in responses {
            for unit in &intent.units {
                if let Some(text) = response.translations.get(&unit.id) {
                    translations.insert(unit.memory_key.as_str(), (text, &intent.provider));
                }
            }
        }
        let mut entries = BTreeMap::new();
        let store = EditStore::open(&self.directory)?;
        store.update(|edits| -> Result<_, ExecutionError> {
            let mut changes = EditChanges::default();
            for unit in units {
                let key = policy.memory_key(unit);
                let paid = translations.get(key.as_str()).copied();
                let response_text = paid.map(|(text, _)| text);
                let validation =
                    response_text.map_or_else(Vec::new, |text| text::validate(unit, text));
                if response_text.is_some() && validation.is_empty() {
                    committed.settled_keys.insert(key.clone());
                }
                let ordinary = !options.candidate_only && options.retranslation_id.is_none();
                if ordinary
                    && validation.is_empty()
                    && let Some((text, provider)) = paid
                {
                    entries.insert(
                        key.clone(),
                        MemoryEntry {
                            key: None,
                            source_text: unit.source_text.clone(),
                            context: unit.context.clone(),
                            translation: text.clone(),
                            provider: provider.clone(),
                            created_at: now(),
                        },
                    );
                }
                // Preserve drafts saved during a request and edits already committed by a resumed retranslation.
                let saved_edit =
                    edits
                        .find(unit, &policy.settings.target_language)
                        .filter(|edit| {
                            !options.candidate_only
                                && (ordinary || edit.retranslation_id == options.retranslation_id)
                        });
                let (text, validation, from_saved_edit) = if let Some(edit) = saved_edit {
                    (&edit.text, text::validate(unit, &edit.text), true)
                } else if let Some(text) = response_text {
                    (text, validation, false)
                } else {
                    continue;
                };
                issues.retain(|issue| issue.unit_id.as_deref() != Some(&unit.id));
                if !validation.is_empty() {
                    issues.extend(record_validation_issues(validation, &key));
                    if from_saved_edit {
                        committed.draft_failed.insert(unit.id.clone());
                    }
                    continue;
                }
                if !ordinary && saved_edit.is_none() {
                    let mut edit = TranslationEdit::new(
                        unit,
                        &policy.settings.target_language,
                        text.clone(),
                        false,
                    );
                    edit.is_generated = true;
                    edit.origin = crate::storage::TranslationOrigin::Automatic;
                    if options.candidate_only {
                        changes.candidates.insert(unit.id.clone(), Some(edit));
                    } else {
                        edit.retranslation_id = options.retranslation_id.clone();
                        changes.entries.insert(unit.id.clone(), Some(edit));
                        changes.candidates.insert(unit.id.clone(), None);
                    }
                }
                if options.retranslation_id.is_some() && saved_edit.is_some() {
                    committed.settled_keys.insert(key);
                }
                committed.effective.insert(unit.id.clone(), text.clone());
            }
            Ok(((), changes))
        })?;
        memory.store_batch(entries.into_iter().collect())?;
        write_json(&self.directory.join(TRANSLATION_ERRORS_FILE), issues)?;
        Ok(committed)
    }

    fn import_legacy_receipts(&self, journal: &mut ExecutionJournal) -> Result<(), ExecutionError> {
        let directory = self.directory.join(LEGACY_RESPONSES_DIR);
        if !directory.is_dir() {
            return Ok(());
        }
        for entry in fs::read_dir(directory)? {
            let path = entry?.path();
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let Some(key) = name.strip_suffix(LEGACY_REQUEST_SUFFIX) else {
                continue;
            };
            if !crate::storage::valid_key(key)
                || journal.pending.contains_key(key)
                || journal.legacy_receipts.contains(key)
            {
                continue;
            }
            let intent: TranslationIntent = read_json(&path)?;
            if intent.request_key != key {
                return Err(ExecutionError::Invalid("旧版请求回执键不一致。".into()));
            }
            let response = read_recoverable(&path.with_file_name(format!("{key}.json")))?;
            if !path
                .with_file_name(format!("{key}{LEGACY_REFUSAL_SUFFIX}"))
                .is_file()
            {
                journal.pending.insert(
                    key.into(),
                    Receipt {
                        request: intent,
                        response,
                        prior_outcome_unknown: false,
                    },
                );
            }
        }
        Ok(())
    }

    fn log_provider_error(
        &self,
        intent: &TranslationIntent,
        attempt: usize,
        error: &ProviderError,
    ) -> Result<(), ExecutionError> {
        let directory = self.directory.join("logs");
        fs::create_dir_all(&directory)?;
        let mut output = OpenOptions::new()
            .create(true)
            .append(true)
            .open(directory.join("translation-provider-errors.jsonl"))?;
        let record = json!({"timestamp":now(),"requestKey":intent.request_key,"provider":intent.provider,"attempt":attempt,"message":error.message,"usage":error.usage,
            "outcomeUnknown":error.outcome_unknown,"statusCode":error.status_code,"diagnostic":error.diagnostic});
        serde_json::to_writer(&mut output, &record)
            .map_err(|error| ExecutionError::Invalid(error.to_string()))?;
        output.write_all(b"\n")?;
        output.flush()?;
        Ok(())
    }
}

impl<F: FnMut(TranslationProgress)> TranslationRun<'_, F> {
    fn progress(&self, stage: &str, message: String) -> TranslationProgress {
        TranslationProgress {
            stage: stage.into(),
            message,
            completed: self.completed.len(),
            total: self.total,
            cache_hits: self.cache_hits,
            failed: self.failed.len(),
            usage: self.usage.clone(),
            units_per_second: self
                .rate_tracker
                .as_ref()
                .and_then(|tracker| tracker.units_per_second(Instant::now())),
            provider_states: self.provider_states.clone(),
            updates: BTreeMap::new(),
            failure_updates: BTreeMap::new(),
        }
    }

    fn emit(&mut self, stage: &str, message: String) {
        let progress = self.progress(stage, message);
        (self.report)(progress);
    }

    fn emit_changes(
        &mut self,
        message: String,
        units: &[&TranslationUnit],
        updates: BTreeMap<String, String>,
        issues: &[RecordedIssue],
    ) {
        let mut progress = self.progress(STAGE_TRANSLATING, message);
        progress.failure_updates = units
            .iter()
            .map(|unit| {
                let reason = if updates.contains_key(&unit.id) {
                    None
                } else {
                    issues
                        .iter()
                        .find(|issue| issue.unit_id.as_deref() == Some(&unit.id))
                        .map(|issue| issue.message.clone())
                };
                (unit.id.clone(), reason)
            })
            .collect();
        progress.updates = updates;
        (self.report)(progress);
    }

    // When the last provider is disabled this batch can contain the entire remaining project.
    fn emit_failure_changes(&mut self, message: String, units: &[&TranslationUnit], reason: &str) {
        let mut progress = self.progress(STAGE_TRANSLATING, message);
        progress.failure_updates = units
            .iter()
            .map(|unit| (unit.id.clone(), Some(reason.to_owned())))
            .collect();
        (self.report)(progress);
    }

    fn save_journal(&self) -> Result<(), ExecutionError> {
        Ok(write_json(&self.journal_path, &self.journal)?)
    }

    fn save_issues(&self, issues: &[RecordedIssue]) -> Result<(), ExecutionError> {
        Ok(write_json(
            &self.engine.directory.join(TRANSLATION_ERRORS_FILE),
            &issues,
        )?)
    }

    /// An ordinary translation respects the user's draft even when it needs correction.
    fn reuse_saved_edit(
        &mut self,
        unit: &TranslationUnit,
        edit: &TranslationEdit,
        issues: &mut Vec<RecordedIssue>,
    ) -> Result<(), ExecutionError> {
        let validation = text::validate(unit, &edit.text);
        if validation.is_empty() {
            self.completed.insert(&unit.id, &edit.text)?;
            self.cache_hits += 1;
        } else {
            self.failed.insert(unit.id.clone());
            self.recovery.terminal_units.insert(unit.id.clone());
            issues.extend(record_validation_issues(
                validation,
                &self.policy.memory_key(unit),
            ));
        }
        Ok(())
    }

    fn all_providers_disabled(&self) -> bool {
        self.provider_states.iter().all(|state| state.disabled)
    }

    fn all_active_providers_refused(&self, memory_key: &str) -> bool {
        let mut active = 0usize;
        for (index, state) in self.provider_states.iter().enumerate() {
            if state.disabled {
                continue;
            }
            active += 1;
            let scope = &self.refusal_scopes[index];
            if !self
                .journal
                .refused_units
                .get(scope)
                .is_some_and(|keys| keys.contains(memory_key))
            {
                return false;
            }
        }
        active > 0
    }

    fn next_recovery_pass<'a>(&self, units: &[&'a TranslationUnit]) -> Option<RecoveryPass<'a>> {
        let mut content_entries: Vec<(usize, String, &'a TranslationUnit)> = Vec::new();
        let mut network_entries: Vec<(String, &'a TranslationUnit)> = Vec::new();

        for &unit in units {
            if !self.failed.contains(&unit.id) || self.recovery.terminal_units.contains(&unit.id) {
                continue;
            }
            let key = self.policy.memory_key(unit);
            if self.all_active_providers_refused(&key) {
                continue;
            }
            match self.recovery.pending.get(&key).copied() {
                Some(RecoveryKind::Content { failed_batch_size }) => {
                    if failed_batch_size <= 1
                        && self
                            .recovery
                            .single_item_attempts
                            .get(&key)
                            .copied()
                            .unwrap_or(0)
                            >= MAX_SINGLE_ITEM_ATTEMPTS
                    {
                        continue;
                    }
                    let target = shrink_batch_size(failed_batch_size).min(self.options.batch_size);
                    content_entries.push((target, key, unit));
                }
                Some(RecoveryKind::Network) if !self.recovery.network_stopped => {
                    network_entries.push((key, unit));
                }
                _ => {}
            }
        }

        if let Some(batch_limit) = content_entries.iter().map(|(target, _, _)| *target).max() {
            let mut groups: Batch<'a> = Vec::new();
            let mut by_key: HashMap<String, usize> = HashMap::new();
            for (target, key, unit) in content_entries {
                if target != batch_limit {
                    continue;
                }
                let index = *by_key.entry(key).or_insert_with(|| {
                    let index = groups.len();
                    groups.push(Vec::new());
                    index
                });
                groups[index].push(unit);
            }
            if !groups.is_empty() {
                return Some(RecoveryPass {
                    lane: RecoveryLane::Content { batch_limit },
                    groups,
                });
            }
        }

        if !network_entries.is_empty() {
            let mut groups: Batch<'a> = Vec::new();
            let mut by_key: HashMap<String, usize> = HashMap::new();
            for (key, unit) in network_entries {
                let index = *by_key.entry(key).or_insert_with(|| {
                    let index = groups.len();
                    groups.push(Vec::new());
                    index
                });
                groups[index].push(unit);
            }
            if !groups.is_empty() {
                return Some(RecoveryPass {
                    lane: RecoveryLane::Network,
                    groups,
                });
            }
        }

        None
    }

    async fn execute_with_recovery(
        &mut self,
        units: &[&TranslationUnit],
        initial_groups: Batch<'_>,
        edit_store: &EditStore,
        mut state: CommitState,
    ) -> Result<CommitState, ExecutionError> {
        state = self
            .execute_batches(initial_groups, self.options.batch_size, edit_store, state)
            .await?;
        if self.options.candidate_only || self.failed.is_empty() {
            return Ok(state);
        }

        let mut round = 1usize;
        loop {
            cancelled(self.cancellation)?;
            if self.failed.is_empty() || self.all_providers_disabled() {
                break;
            }
            self.resolve_manual_edits(units, edit_store, &mut state.issues)?;
            if self.failed.is_empty() {
                break;
            }
            let Some(pass) = self.next_recovery_pass(units) else {
                break;
            };
            round += 1;
            let pass_unit_count: usize = pass.groups.iter().map(Vec::len).sum();
            let before_completed = self.completed.len();

            match pass.lane {
                RecoveryLane::Content { batch_limit } => {
                    let effective_limit = batch_limit.min(pass.groups.len());
                    let mode_label = if effective_limit <= 1 {
                        "逐条纠错".to_owned()
                    } else {
                        format!("缩批至每批 {effective_limit} 条")
                    };
                    self.emit(
                        STAGE_TRANSLATING,
                        format!(
                            "开始自动补跑失败文本（第 {round} 轮，{mode_label}，待处理 {pass_unit_count} 条）。"
                        ),
                    );
                    state = self
                        .execute_batches(pass.groups, effective_limit, edit_store, state)
                        .await?;
                }
                RecoveryLane::Network => {
                    let batch_limit = self.options.batch_size;
                    if let Some(last_failure) = self.recovery.last_network_failure {
                        let cooldown = self.engine.network_recovery_delay();
                        if let Some(remaining) = cooldown.checked_sub(last_failure.elapsed())
                            && !remaining.is_zero()
                        {
                            let secs = remaining.as_secs().max(1);
                            self.emit(
                                "等待补跑",
                                format!(
                                    "等待 {secs} 秒后自动补跑网络失败文本（保持每批 {batch_limit} 条，待处理 {pass_unit_count} 条）。"
                                ),
                            );
                            tokio::select! {
                                biased;
                                _ = self.cancellation.cancelled() => return Err(ExecutionError::Cancelled),
                                _ = tokio::time::sleep(remaining) => {}
                            }
                        }
                    }
                    self.recovery.network_passes += 1;
                    self.emit(
                        STAGE_TRANSLATING,
                        format!(
                            "开始自动补跑网络失败文本（第 {round} 轮，保持每批 {batch_limit} 条，待处理 {pass_unit_count} 条）。"
                        ),
                    );
                    let network_keys: HashSet<String> = pass
                        .groups
                        .iter()
                        .map(|group| self.policy.memory_key(group[0]))
                        .collect();
                    state = self
                        .execute_batches(pass.groups, batch_limit, edit_store, state)
                        .await?;
                    let progressed = self.completed.len() > before_completed
                        || network_keys.iter().any(|key| {
                            !matches!(self.recovery.pending.get(key), Some(RecoveryKind::Network))
                        });
                    if !progressed || self.recovery.network_passes >= MAX_NETWORK_RECOVERY_PASSES {
                        self.recovery.network_stopped = true;
                        if !progressed && !self.failed.is_empty() {
                            self.emit(
                                STAGE_TRANSLATING,
                                "网络失败文本补跑无新进展，停止继续重试网络失败批次。".into(),
                            );
                        }
                    }
                }
            }
        }

        if round > 1 && !self.failed.is_empty() {
            self.emit(
                STAGE_TRANSLATING,
                format!(
                    "自动补跑结束，仍有 {} 条文本无法自动通过，可在工作台筛选“翻译失败”检查。",
                    self.failed.len()
                ),
            );
        }
        Ok(state)
    }

    fn resolve_manual_edits(
        &mut self,
        units: &[&TranslationUnit],
        edit_store: &EditStore,
        issues: &mut Vec<RecordedIssue>,
    ) -> Result<(), ExecutionError> {
        // Existing edits remain usable after a failed retranslation, but do not fulfil that request.
        if self.options.candidate_only
            || self.options.retranslation_id.is_some()
            || self.failed.is_empty()
        {
            return Ok(());
        }
        let mut resolved = Vec::new();
        let mut updates = BTreeMap::new();
        edit_store.read(|edits| -> Result<(), ExecutionError> {
            for &unit in units {
                if self.failed.contains(&unit.id)
                    && let Some(edit) = edits.find(unit, &self.policy.settings.target_language)
                    && text::validate(unit, &edit.text).is_empty()
                {
                    self.completed.insert(&unit.id, &edit.text)?;
                    updates.insert(unit.id.clone(), edit.text.clone());
                    self.failed.remove(&unit.id);
                    issues.retain(|issue| issue.unit_id.as_deref() != Some(&unit.id));
                    resolved.push(unit);
                }
            }
            Ok(())
        })??;
        if !resolved.is_empty() {
            self.save_issues(issues)?;
            self.emit_changes(
                format!("已保存 {} 条手工修正的译文。", resolved.len()),
                &resolved,
                updates,
                issues,
            );
        }
        Ok(())
    }

    fn finish(mut self) -> Result<TranslationRunResult, ExecutionError> {
        let completed = self.completed.len();
        let failed = self.failed.len();
        let stage = if failed > 0 {
            "翻译完成（有失败）"
        } else {
            "翻译完成"
        };
        let progress = self.progress(
            stage,
            format!("本次翻译已保存：成功 {completed} 条，失败 {failed} 条。"),
        );
        let translations = self.completed.into_translations()?;
        (self.report)(progress);
        Ok(TranslationRunResult {
            completed,
            failed,
            cache_hits: self.cache_hits,
            total: self.total,
            usage: self.usage,
            translations,
        })
    }
}

fn record_validation_issues(
    validation: Vec<crate::ValidationIssue>,
    key: &str,
) -> impl Iterator<Item = RecordedIssue> {
    validation.into_iter().map(move |issue| RecordedIssue {
        code: issue.code,
        message: issue.message,
        unit_id: issue.unit_id,
        memory_key: Some(key.to_owned()),
    })
}

fn mark_failed(
    units: &[&TranslationUnit],
    policy: &PreparedPolicy,
    code: &str,
    message: &str,
    issues: &mut Vec<RecordedIssue>,
    failed: &mut BTreeSet<String>,
) {
    let ids: HashSet<_> = units.iter().map(|unit| unit.id.as_str()).collect();
    issues.retain(|issue| issue.unit_id.as_deref().is_none_or(|id| !ids.contains(id)));
    for unit in units {
        failed.insert(unit.id.clone());
        issues.push(RecordedIssue {
            code: code.into(),
            message: message.into(),
            unit_id: Some(unit.id.clone()),
            memory_key: Some(policy.memory_key(unit)),
        });
    }
}

#[cfg(test)]
mod tests;
