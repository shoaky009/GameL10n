//! Project library classification, ordering metadata, installation status and translation diffing.
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use chrono::{DateTime, Utc};
use gamel10n_engines::protocol::PatchTextPolicy;
use gamel10n_translation::files::read_json;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    AppEvent, Application, CoreError, GameProject,
    adapter_feedback::current_adapter,
    application::resolve_relative,
    catalog::AdapterVersion,
    engine_tasks::{LATEST_PATCH_RESULT_FILE, PATCH_RESULT_SUFFIX, PatchResult},
    patching::{PATCHES_DIR, PatchInstaller, RuntimeTestRecord, TEST_STATUS_PASSED},
    projects::extraction_coverage_pending,
    workbench::WorkbenchSummary,
};

pub const LIBRARY_EXTRA_KEY: &str = "library";
const LIBRARY_SYNC_VERSION: u32 = 2;
const MAX_PROJECT_NAME_CHARS: usize = 120;

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectCategory {
    InProgress,
    Completed,
    Archived,
}

/// Lightweight project library state stored in `project.extra["library"]` and mirrored in `index.json`.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct ProjectLibraryState {
    #[serde(default, skip_serializing_if = "is_false")]
    pub archived: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub sync_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_units: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translated_units: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_units: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_patch_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_patch_is_trial: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_patch_translated: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_patch_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_is_trial: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_translated: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_total: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_verified: Option<bool>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub install_pending: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub legacy_installed: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub patch_outdated: bool,
}

impl ProjectLibraryState {
    pub fn from_extra(extra: &BTreeMap<String, Value>) -> Self {
        extra
            .get(LIBRARY_EXTRA_KEY)
            .and_then(|value| serde_json::from_value(value.clone()).ok())
            .unwrap_or_default()
    }

    pub fn write_to_extra(&self, extra: &mut BTreeMap<String, Value>) -> Result<(), CoreError> {
        let value =
            serde_json::to_value(self).map_err(|error| CoreError::InvalidData(error.to_string()))?;
        extra.insert(LIBRARY_EXTRA_KEY.into(), value);
        Ok(())
    }

    pub fn has_installed_patch(&self) -> bool {
        !self.install_pending && (self.installed_patch_id.is_some() || self.legacy_installed)
    }

    /// Automatic completion: all extracted units are translated (no failures) and a full (non-trial)
    /// patch is currently installed in the game directory.
    pub fn is_completed(&self, extra: &BTreeMap<String, Value>) -> bool {
        if self.install_pending || extraction_coverage_pending(extra) {
            return false;
        }
        let full_installed = (self.installed_patch_id.is_some()
            && self.installed_is_trial == Some(false))
            || (self.legacy_installed && self.installed_is_trial == Some(false));
        if !full_installed {
            return false;
        }
        if let (Some(total), Some(translated)) = (self.total_units, self.translated_units) {
            return total > 0 && translated >= total && self.failed_units.unwrap_or(0) == 0;
        }
        if let (Some(total), Some(translated)) = (self.installed_total, self.installed_translated) {
            return total > 0 && translated >= total;
        }
        false
    }

    pub fn category(&self, extra: &BTreeMap<String, Value>) -> ProjectCategory {
        if self.archived {
            ProjectCategory::Archived
        } else if self.is_completed(extra) {
            ProjectCategory::Completed
        } else {
            ProjectCategory::InProgress
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PatchInstallState {
    #[default]
    NotInstalled,
    Installed,
    LegacyInstalled,
    Interrupted,
    Unavailable(String),
}

#[derive(Clone, Debug, Default)]
pub struct InstalledPatchInfo {
    pub state: PatchInstallState,
    pub patch_id: Option<String>,
    pub patch_directory: Option<PathBuf>,
    pub installed_at: Option<DateTime<Utc>>,
    pub is_trial: Option<bool>,
    pub translated_units: Option<usize>,
    pub total_units: Option<usize>,
    pub matches_latest: bool,
    pub runtime_status: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PatchTranslationDiff {
    pub added: usize,
    pub modified: usize,
    pub removed: usize,
    pub invalid_units: usize,
}

impl PatchTranslationDiff {
    pub fn changed(&self) -> usize {
        self.added + self.modified + self.removed
    }
}

#[derive(Clone, Debug, Default)]
pub struct ProjectPatchStatus {
    pub latest: Option<PatchResult>,
    pub latest_runtime: Option<RuntimeTestRecord>,
    pub installed: InstalledPatchInfo,
    /// Whether the latest build used the project's current adapter, when both identities are known.
    pub latest_matches_current_adapter: Option<bool>,
    /// Whether the installed build used the project's current adapter, when both identities are known.
    pub installed_matches_current_adapter: Option<bool>,
    pub translation_diff: Option<PatchTranslationDiff>,
    /// True when `translation_diff` compares current translations against the installed patch;
    /// false when comparing against the latest built patch (not yet installed).
    pub diff_against_installed: bool,
    /// True when `latest` exists and is not what is currently installed.
    pub latest_not_installed: bool,
}

fn patch_id_from_dir(directory: &Path) -> Option<String> {
    directory
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
}

fn read_latest_patch_sync(root: &Path) -> Option<PatchResult> {
    let path = root.join(LATEST_PATCH_RESULT_FILE);
    if !path.is_file() {
        return None;
    }
    let mut result: PatchResult = read_json(&path).ok()?;
    if result.patch_directory.is_relative() {
        result.patch_directory =
            resolve_relative(root, &result.patch_directory.to_string_lossy()).ok()?;
    }
    Some(result)
}

fn read_patch_by_id_sync(root: &Path, patch_id: &str) -> Option<PatchResult> {
    let directory = resolve_relative(root, &format!("{PATCHES_DIR}/{patch_id}")).ok()?;
    let result_path = directory.with_file_name(format!("{patch_id}{PATCH_RESULT_SUFFIX}"));
    if !directory.is_dir() || !result_path.is_file() {
        return None;
    }
    let mut result: PatchResult = read_json(&result_path).ok()?;
    result.patch_directory = directory;
    Some(result)
}

fn patch_matches_current_adapter(
    current: &AdapterVersion,
    patch: Option<&PatchResult>,
) -> Option<bool> {
    let adapter = AdapterVersion::deserialize(patch?.extra.get("adapterVersionRef")?).ok()?;
    if current.adapter_id.is_empty()
        || current.version.is_empty()
        || adapter.adapter_id.is_empty()
        || adapter.version.is_empty()
    {
        return None;
    }
    Some(&adapter == current)
}

/// Immutable effective texts recorded for a patch. Copied aliases count as changes
/// when edited independently, and can be absent from the editable workbench.
pub(crate) struct PatchBaseline {
    texts: HashMap<String, String>,
    copied: HashSet<String>,
    text_policy: PatchTextPolicy,
}

impl PatchBaseline {
    fn differs_at(&self, edit: &EditedText) -> bool {
        // Count only this ID as initially missing, just as start_diff does for the whole patch.
        let mut diff = PatchTranslationDiff {
            removed: usize::from(
                self.texts.contains_key(&edit.id) && !self.copied.contains(&edit.id),
            ),
            ..Default::default()
        };
        self.compare(&mut diff, &edit.id, &edit.source, edit.text.as_deref());
        diff.changed() > 0
    }

    pub(crate) fn start_diff(&self) -> PatchTranslationDiff {
        // Every expected ID starts as missing. Visiting its current text clears that
        // count, so both workbench readers can compare without cloning the snapshot.
        PatchTranslationDiff {
            removed: self.texts.len()
                - self
                    .copied
                    .iter()
                    .filter(|id| self.texts.contains_key(*id))
                    .count(),
            ..Default::default()
        }
    }

    pub(crate) fn compare(
        &self,
        diff: &mut PatchTranslationDiff,
        id: &str,
        source: &str,
        current: Option<&str>,
    ) {
        let Some(text) = current else { return };
        if let Some(old) = self.texts.get(id) {
            diff.removed -= usize::from(!self.copied.contains(id));
            diff.modified += usize::from(self.text_policy.effective(source, text) != old);
        } else {
            diff.added += 1;
        }
    }
}

fn legacy_patch_text_policy(
    patch: &PatchResult,
    extensions: &Path,
    project: &GameProject,
) -> PatchTextPolicy {
    let Some(adapter) = patch.extra.get("adapterVersionRef") else {
        return PatchTextPolicy::Verbatim;
    };
    let Some(id) = adapter["adapterId"].as_str() else {
        return PatchTextPolicy::Verbatim;
    };
    if let Some(policy) = PatchTextPolicy::for_adapter_id(id) {
        return policy;
    }
    if let Some(current) = current_adapter(&project.extra)
        && let Some(engine_id) = project
            .extra
            .get("analysis")
            .and_then(|a| a["engineId"].as_str())
        && current.adapter_id == id
        && Some(current.version.as_str()) == adapter["version"].as_str()
        && let Ok(dir) = crate::catalog::package_version_directory(extensions, id, &current.version)
    {
        return PatchTextPolicy::for_package(&dir, engine_id);
    }
    PatchTextPolicy::Verbatim
}

fn copied_unit_ids(patch: &PatchResult) -> HashSet<String> {
    patch
        .extra
        .get("copiedUnitIds")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn inspect_installed_patch(
    root: &Path,
    game_directory: &Path,
    latest: Option<&PatchResult>,
) -> (InstalledPatchInfo, Option<PatchResult>) {
    let installer = PatchInstaller::new(root.to_path_buf());
    let journal = match installer.read_journal(game_directory) {
        Ok(journal) => journal,
        Err(error) => {
            return (
                InstalledPatchInfo {
                    state: PatchInstallState::Unavailable(error.to_string()),
                    ..Default::default()
                },
                None,
            );
        }
    };
    let latest_id = latest.and_then(|patch| patch_id_from_dir(&patch.patch_directory));
    if journal.operation_pending() {
        return (
            InstalledPatchInfo {
                state: PatchInstallState::Interrupted,
                patch_id: journal.installed_patch.map(|receipt| receipt.patch_id),
                ..Default::default()
            },
            None,
        );
    }
    if let Some(receipt) = journal.confirmed_installation() {
        let matched_latest = latest_id.as_deref() == Some(receipt.patch_id.as_str());
        let patch = read_patch_by_id_sync(root, &receipt.patch_id).or_else(|| {
            matched_latest
                .then(|| latest.cloned())
                .flatten()
        });
        let patch_directory = patch
            .as_ref()
            .map(|item| item.patch_directory.clone())
            .or_else(|| resolve_relative(root, &format!("{PATCHES_DIR}/{}", receipt.patch_id)).ok());
        let runtime_status = patch_directory
            .as_deref()
            .and_then(|dir| installer.runtime_test(dir).ok().flatten())
            .map(|record| record.status);
        let info = InstalledPatchInfo {
            state: PatchInstallState::Installed,
            patch_id: Some(receipt.patch_id.clone()),
            patch_directory,
            installed_at: Some(receipt.installed_at),
            is_trial: receipt
                .is_trial
                .or_else(|| patch.as_ref().map(|item| item.is_trial)),
            translated_units: patch.as_ref().map(|item| item.translated_units),
            total_units: patch.as_ref().map(|item| item.total_units),
            matches_latest: matched_latest,
            runtime_status,
        };
        return (info, patch);
    }
    if !journal.entries.is_empty() {
        let matches_latest = latest.is_some_and(|patch| {
            journal.installation_evidence(&patch.patch_directory)["status"].as_str()
                == Some("journalMatchesPatchFiles")
        });
        let matched_patch = matches_latest
            .then(|| {
                latest_id
                    .as_deref()
                    .and_then(|id| read_patch_by_id_sync(root, id))
                    .or_else(|| latest.cloned())
            })
            .flatten();
        let runtime_status = matched_patch
            .as_ref()
            .and_then(|patch| installer.runtime_test(&patch.patch_directory).ok().flatten())
            .map(|record| record.status);
        let info = InstalledPatchInfo {
            state: PatchInstallState::LegacyInstalled,
            patch_id: matched_patch
                .as_ref()
                .and_then(|patch| patch_id_from_dir(&patch.patch_directory)),
            patch_directory: matched_patch
                .as_ref()
                .map(|patch| patch.patch_directory.clone()),
            installed_at: None,
            is_trial: matched_patch.as_ref().map(|patch| patch.is_trial),
            translated_units: matched_patch.as_ref().map(|patch| patch.translated_units),
            total_units: matched_patch.as_ref().map(|patch| patch.total_units),
            matches_latest,
            runtime_status,
        };
        return (info, matched_patch);
    }
    (InstalledPatchInfo::default(), None)
}

fn project_library_state(
    status: &ProjectPatchStatus,
    mut state: ProjectLibraryState,
    analysis_unit_count: Option<usize>,
    summary: Option<&WorkbenchSummary>,
    installed_outdated: Option<bool>,
) -> ProjectLibraryState {
    let latest = &status.latest;
    let installed = &status.installed;

    if let Some(latest) = latest {
        state.latest_patch_id = patch_id_from_dir(&latest.patch_directory);
        state.latest_patch_is_trial = Some(latest.is_trial);
        state.latest_patch_translated = Some(latest.translated_units);
    } else {
        state.latest_patch_id = None;
        state.latest_patch_is_trial = None;
        state.latest_patch_translated = None;
    }

    match installed.state {
        PatchInstallState::Unavailable(_) => {}
        PatchInstallState::Installed => {
            state.install_pending = false;
            state.legacy_installed = false;
            state.installed_patch_id.clone_from(&installed.patch_id);
            state.installed_is_trial = installed.is_trial;
            state.installed_translated = installed.translated_units;
            state.installed_total = installed.total_units;
            state.installed_verified = installed
                .runtime_status
                .as_deref()
                .map(|status| status == TEST_STATUS_PASSED);
        }
        PatchInstallState::LegacyInstalled => {
            state.install_pending = false;
            state.legacy_installed = true;
            state.installed_patch_id.clone_from(&installed.patch_id);
            state.installed_is_trial = installed.is_trial;
            state.installed_translated = installed.translated_units;
            state.installed_total = installed.total_units;
            state.installed_verified = installed
                .runtime_status
                .as_deref()
                .map(|status| status == TEST_STATUS_PASSED);
        }
        PatchInstallState::Interrupted => {
            state.install_pending = true;
            state.legacy_installed = false;
            state.installed_patch_id.clone_from(&installed.patch_id);
            state.installed_verified = None;
            state.patch_outdated = false;
        }
        PatchInstallState::NotInstalled => {
            state.install_pending = false;
            state.legacy_installed = false;
            state.installed_patch_id = None;
            state.installed_is_trial = None;
            state.installed_translated = None;
            state.installed_total = None;
            state.installed_verified = None;
            state.patch_outdated = false;
        }
    }

    if let Some(summary) = summary {
        state.total_units = Some(summary.total);
        state.translated_units = Some(summary.translated);
        state.failed_units = Some(summary.failed);
    } else {
        let extraction_changed = analysis_unit_count.is_some()
            && state.total_units.is_some_and(|saved| Some(saved) != analysis_unit_count);
        if extraction_changed {
            state.total_units = analysis_unit_count;
            state.translated_units = None;
            state.failed_units = None;
        } else if state.total_units.is_none() {
            state.total_units = analysis_unit_count.or(state.installed_total);
        }
    }

    if let Some(outdated) = installed_outdated {
        state.patch_outdated = outdated;
    }
    state
}

fn validate_project_name(name: &str) -> Result<String, CoreError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidData("项目名称不能为空。".into()));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(CoreError::InvalidData("项目名称不能包含换行或控制字符。".into()));
    }
    if trimmed.chars().count() > MAX_PROJECT_NAME_CHARS {
        return Err(CoreError::InvalidData(format!(
            "项目名称最多 {MAX_PROJECT_NAME_CHARS} 个字符。"
        )));
    }
    Ok(trimmed.to_owned())
}

pub(crate) struct EditedText {
    pub id: String,
    pub source: String,
    pub text: Option<String>,
}

pub(crate) enum LibraryRefresh {
    Metadata,
    Workbench,
    EditedText(EditedText),
    PatchDetails,
}

impl ProjectPatchStatus {
    fn read(
        root: &Path,
        extensions: &Path,
        project: &GameProject,
        refresh: &LibraryRefresh,
    ) -> (Self, Option<PatchBaseline>) {
        let latest = read_latest_patch_sync(root);
        let installer = PatchInstaller::new(root.to_path_buf());
        let latest_runtime = latest.as_ref().and_then(|patch| {
            installer
                .runtime_test(&patch.patch_directory)
                .ok()
                .flatten()
        });
        let (installed, installed_patch) =
            inspect_installed_patch(root, &project.game_directory, latest.as_ref());
        let current = current_adapter(&project.extra);
        let latest_matches_current_adapter = current
            .as_ref()
            .and_then(|current| patch_matches_current_adapter(current, latest.as_ref()));
        let installed_matches_current_adapter = current
            .as_ref()
            .and_then(|current| patch_matches_current_adapter(current, installed_patch.as_ref()));
        let (baseline_dir, baseline_patch, diff_against_installed) = match installed.state {
            PatchInstallState::Installed | PatchInstallState::LegacyInstalled => (
                installed.patch_directory.as_deref(),
                installed_patch.as_ref(),
                true,
            ),
            PatchInstallState::NotInstalled | PatchInstallState::Interrupted => (
                latest.as_ref().map(|p| p.patch_directory.as_path()),
                latest.as_ref(),
                false,
            ),
            PatchInstallState::Unavailable(_) => (None, None, false),
        };
        let compare = match refresh {
            LibraryRefresh::Metadata => false,
            LibraryRefresh::Workbench | LibraryRefresh::EditedText(_) => diff_against_installed,
            LibraryRefresh::PatchDetails => true,
        };
        let baseline_texts = baseline_dir
            .filter(|_| compare)
            .and_then(|dir| Application::read_patch_text_map(dir, false).ok().flatten());
        let baseline = baseline_texts.map(|texts| PatchBaseline {
            texts,
            copied: baseline_patch.map(copied_unit_ids).unwrap_or_default(),
            text_policy: baseline_patch.map_or(PatchTextPolicy::Verbatim, |p| {
                p.text_policy
                    .unwrap_or_else(|| legacy_patch_text_policy(p, extensions, project))
            }),
        });
        let latest_not_installed = latest.is_some()
            && match installed.state {
                PatchInstallState::Installed | PatchInstallState::LegacyInstalled => {
                    !installed.matches_latest
                }
                PatchInstallState::NotInstalled | PatchInstallState::Interrupted => true,
                PatchInstallState::Unavailable(_) => false,
            };
        let status = Self {
            latest,
            latest_runtime,
            installed,
            latest_matches_current_adapter,
            installed_matches_current_adapter,
            translation_diff: None,
            diff_against_installed,
            latest_not_installed,
        };
        (status, baseline)
    }
}

impl Application {
    pub async fn rename_project(&self, id: &str, name: &str) -> Result<GameProject, CoreError> {
        let name = validate_project_name(name)?;
        let _project = self.lock_project(id).await?;
        let _lifecycle = self.project_lifecycle.lock().await;
        self.ensure_writable().await?;
        let mut project = self.store.get(id).await?;
        if project.name == name {
            return Ok(project);
        }
        project.name = name;
        self.store.save(&project).await?;
        let _ = self.events.send(AppEvent::ProjectsChanged);
        Ok(project)
    }

    pub async fn set_project_pinned(&self, id: &str, pinned: bool) -> Result<GameProject, CoreError> {
        let _project = self.lock_project(id).await?;
        let _lifecycle = self.project_lifecycle.lock().await;
        self.ensure_writable().await?;
        let mut project = self.store.get(id).await?;
        let mut state = ProjectLibraryState::from_extra(&project.extra);
        if state.pinned == pinned {
            return Ok(project);
        }
        state.pinned = pinned;
        state.write_to_extra(&mut project.extra)?;
        self.store.save(&project).await?;
        let _ = self.events.send(AppEvent::ProjectsChanged);
        Ok(project)
    }

    pub async fn set_project_archived(
        &self,
        id: &str,
        archived: bool,
    ) -> Result<GameProject, CoreError> {
        let _project = self.lock_project(id).await?;
        let _lifecycle = self.project_lifecycle.lock().await;
        self.ensure_writable().await?;
        let mut project = self.store.get(id).await?;
        let mut state = ProjectLibraryState::from_extra(&project.extra);
        if state.archived == archived {
            return Ok(project);
        }
        state.archived = archived;
        state.write_to_extra(&mut project.extra)?;
        self.store.save(&project).await?;
        let _ = self.events.send(AppEvent::ProjectsChanged);
        Ok(project)
    }

    /// Reads the latest built patch, the actual installation state in the game directory, and the
    /// exact translation diff against the installed (or latest built) patch snapshot.
    pub async fn project_patch_status(&self, id: &str) -> Result<ProjectPatchStatus, CoreError> {
        let guard = Arc::new(self.lock_project(id).await?);
        self.refresh_library(id, guard, None, LibraryRefresh::PatchDetails)
            .await
    }

    /// Checks the installed patch's adapter without reading the workbench or translation snapshot.
    pub async fn installed_patch_matches_current_adapter(
        &self,
        id: &str,
    ) -> Result<Option<bool>, CoreError> {
        let _guard = self.lock_project(id).await?;
        let project = self.store.get(id).await?;
        let Some(current) = current_adapter(&project.extra) else {
            return Ok(None);
        };
        let root = self.project_directory(id)?;
        Ok(tokio::task::spawn_blocking(move || {
            let latest = read_latest_patch_sync(&root);
            let (_, installed) =
                inspect_installed_patch(&root, &project.game_directory, latest.as_ref());
            patch_matches_current_adapter(&current, installed.as_ref())
        })
        .await?)
    }

    /// Hold the same project lock while reading the workbench, installation receipt and saved
    /// summary so that a late detail refresh cannot overwrite a newer edit's list entry.
    pub(crate) async fn refresh_library(
        &self,
        id: &str,
        guard: Arc<tokio::sync::OwnedMutexGuard<()>>,
        summary: Option<WorkbenchSummary>,
        refresh: LibraryRefresh,
    ) -> Result<ProjectPatchStatus, CoreError> {
        let writable = self.ensure_writable().await.is_ok();
        let project = self.store.get(id).await?;
        let root = self.project_directory(id)?;
        let extensions = self.data_directory().join(crate::catalog::EXTENSIONS_DIR);
        let refresh_workbench = !matches!(refresh, LibraryRefresh::Metadata);
        let reading_details = matches!(refresh, LibraryRefresh::PatchDetails);
        let (mut status, baseline, mut project, edited_text_differs) =
            tokio::task::spawn_blocking(move || {
                let (status, baseline) =
                    ProjectPatchStatus::read(&root, &extensions, &project, &refresh);
                let edited_text_differs = matches!(
                    (&refresh, &baseline),
                    (LibraryRefresh::EditedText(edit), Some(baseline)) if baseline.differs_at(edit)
                );
                // One differing edited text establishes the list flag. A matching edit may
                // have reverted the last change and still needs the complete comparison.
                (
                    status,
                    baseline.filter(|_| !edited_text_differs),
                    project,
                    edited_text_differs,
                )
            })
            .await?;

        let (compared_summary, translation_diff) = match baseline {
            Some(baseline) => match self
                .diff_workbench_against_patch(id, Arc::new(baseline), guard.clone())
                .await
            {
                Ok(Some((summary, diff))) => (Some(summary), Some(diff)),
                _ => (None, None),
            },
            None => (None, None),
        };
        let summary = match compared_summary.or(summary) {
            Some(summary) => Some(summary),
            None if refresh_workbench => self
                .current_workbench_summary(id, guard.clone())
                .await
                .ok()
                .flatten(),
            None => None,
        };
        status.translation_diff = translation_diff;
        if writable {
            let existing = ProjectLibraryState::from_extra(&project.extra);
            let analysis_units = project
                .extra
                .get("analysis")
                .and_then(|analysis| analysis["unitCount"].as_u64())
                .map(|count| count as usize);
            let installed_outdated = if edited_text_differs {
                Some(true)
            } else {
                status
                    .translation_diff
                    .as_ref()
                    .filter(|_| status.diff_against_installed)
                    .map(|diff| diff.changed() > 0)
            };
            let mut updated = project_library_state(
                &status,
                existing.clone(),
                analysis_units,
                summary.as_ref(),
                installed_outdated,
            );
            if refresh_workbench {
                updated.sync_version = LIBRARY_SYNC_VERSION;
            }
            if updated != existing || !project.extra.contains_key(LIBRARY_EXTRA_KEY) {
                updated.write_to_extra(&mut project.extra)?;
                match self.store.save(&project).await {
                    Ok(()) => {
                        let _ = self.events.send(AppEvent::ProjectsChanged);
                    }
                    Err(error) if reading_details => {
                        self.report_task_warning(
                            id,
                            &format!("已读取补丁状态，项目列表摘要暂未保存：{error}"),
                        );
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(status)
    }

    pub(crate) async fn sync_project_library_state(
        &self,
        id: &str,
        refresh: LibraryRefresh,
    ) -> Result<(), CoreError> {
        let guard = Arc::new(self.lock_project(id).await?);
        self.refresh_library(id, guard, None, refresh).await?;
        Ok(())
    }

    /// Recomputes older list summaries once using the current workbench and installation.
    pub async fn backfill_project_library_states(&self) -> Result<usize, CoreError> {
        if self.ensure_writable().await.is_err() {
            return Ok(0);
        }
        let candidates: Vec<String> = self
            .store
            .list("")
            .await
            .into_iter()
            .filter(|project| {
                ProjectLibraryState::from_extra(&project.extra).sync_version < LIBRARY_SYNC_VERSION
            })
            .map(|project| project.id)
            .collect();
        let mut updated_count = 0;
        for id in candidates {
            if self.task_state(&id).await.is_some_and(|task| task.running) {
                continue;
            }
            if self
                .sync_project_library_state(&id, LibraryRefresh::Workbench)
                .await
                .is_ok()
            {
                updated_count += 1;
            }
        }
        Ok(updated_count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ToolPaths,
        engine_tasks::{PATCH_TEXTS_SUFFIX, PatchResult},
        patching::{MANIFEST_FILENAME, PAYLOAD_DIRECTORY, PatchFile, PatchManifest, build_manifest},
    };
    use gamel10n_translation::{
        TranslationUnit,
        files::{hash_bytes, write_json, write_json_compact},
    };
    use serde_json::json;
    use std::fs;

    #[test]
    fn single_edit_uses_patch_whitespace_and_copied_alias_rules() {
        let baseline = PatchBaseline {
            texts: HashMap::from([
                ("line".into(), "译文".into()),
                ("alias".into(), "译文".into()),
            ]),
            copied: HashSet::from(["alias".into()]),
            text_policy: PatchTextPolicy::SourceBoundedWhitespace,
        };
        let differs = |id: &str, text: Option<&str>| {
            baseline.differs_at(&EditedText {
                id: id.into(),
                source: "original".into(),
                text: text.map(str::to_owned),
            })
        };
        assert!(!differs("line", Some(" 译文 ")));
        assert!(differs("line", None));
        assert!(!differs("alias", None));
        assert!(differs("alias", Some("独立校对")));
        assert!(!differs("new", None));
        assert!(differs("new", Some("新增")));
    }

    #[test]
    fn library_category_distinguishes_adapted_untranslated_trial_and_full_installed() {
        let empty_extra = BTreeMap::new();

        // Adapted with units but untranslated -> InProgress.
        let adapted_only = ProjectLibraryState {
            total_units: Some(100),
            translated_units: Some(0),
            ..Default::default()
        };
        assert_eq!(adapted_only.category(&empty_extra), ProjectCategory::InProgress);

        // Trial patch installed -> InProgress.
        let trial_installed = ProjectLibraryState {
            total_units: Some(100),
            translated_units: Some(10),
            installed_patch_id: Some("p1".into()),
            installed_is_trial: Some(true),
            installed_translated: Some(10),
            installed_total: Some(100),
            ..Default::default()
        };
        assert_eq!(trial_installed.category(&empty_extra), ProjectCategory::InProgress);

        // Fully translated but not installed -> InProgress.
        let ready_to_install = ProjectLibraryState {
            total_units: Some(100),
            translated_units: Some(100),
            failed_units: Some(0),
            ..Default::default()
        };
        assert_eq!(ready_to_install.category(&empty_extra), ProjectCategory::InProgress);

        // Fully translated and full patch installed -> Completed.
        let completed = ProjectLibraryState {
            total_units: Some(100),
            translated_units: Some(100),
            failed_units: Some(0),
            installed_patch_id: Some("p2".into()),
            installed_is_trial: Some(false),
            installed_translated: Some(100),
            installed_total: Some(100),
            ..Default::default()
        };
        assert_eq!(completed.category(&empty_extra), ProjectCategory::Completed);

        // Pending coverage or failed units keep it in progress.
        let mut pending_extra = BTreeMap::new();
        pending_extra.insert("analysis".into(), json!({"coveragePending": true}));
        assert_eq!(completed.category(&pending_extra), ProjectCategory::InProgress);

        let with_failures = ProjectLibraryState {
            failed_units: Some(1),
            ..completed.clone()
        };
        assert_eq!(with_failures.category(&empty_extra), ProjectCategory::InProgress);

        // Manual archive overrides any completion state.
        let archived = ProjectLibraryState {
            archived: true,
            ..completed
        };
        assert_eq!(archived.category(&empty_extra), ProjectCategory::Archived);
    }

    #[tokio::test]
    async fn rename_pin_archive_and_sorting_preserve_project_identity() {
        let temporary = tempfile::tempdir().unwrap();
        let app = Application::open(temporary.path().join("data"), &ToolPaths::new("missing"))
            .await
            .unwrap();
        let mut ids = Vec::new();
        for (idx, folder) in ["game-a", "game-b", "game-c", "game-d"].iter().enumerate() {
            let dir = temporary.path().join(folder);
            fs::create_dir(&dir).unwrap();
            let mut project = app.add_project(&dir).await.unwrap();
            project.extra.insert(
                "updatedAt".into(),
                json!(format!("2026-12-0{}T00:00:00Z", idx + 1)),
            );
            app.store.save(&project).await.unwrap();
            ids.push(project.id);
        }

        // Mark game-b and game-c as completed.
        for id in [&ids[1], &ids[2]] {
            let mut project = app.open_project(id).await.unwrap();
            let state = ProjectLibraryState {
                sync_version: LIBRARY_SYNC_VERSION,
                total_units: Some(10),
                translated_units: Some(10),
                failed_units: Some(0),
                installed_patch_id: Some("full".into()),
                installed_is_trial: Some(false),
                installed_translated: Some(10),
                installed_total: Some(10),
                ..Default::default()
            };
            state.write_to_extra(&mut project.extra).unwrap();
            app.store.save(&project).await.unwrap();
        }
        // Pin completed game-b; archive in-progress game-d; rename game-a.
        let original_dir = app.open_project(&ids[0]).await.unwrap().game_directory;
        let renamed = app.rename_project(&ids[0], "  星海旅人  ").await.unwrap();
        assert_eq!(renamed.id, ids[0]);
        assert_eq!(renamed.game_directory, original_dir);
        assert_eq!(renamed.name, "星海旅人");
        assert!(app.rename_project(&ids[0], "   ").await.is_err());
        assert!(app.rename_project(&ids[0], "bad\nname").await.is_err());

        app.set_project_pinned(&ids[1], true).await.unwrap();
        app.set_project_archived(&ids[3], true).await.unwrap();

        let ordered: Vec<_> = app
            .list_projects("")
            .await
            .into_iter()
            .map(|p| p.id)
            .collect();
        // Order: pinned (game-b) -> unpinned in-progress (game-a) -> unpinned completed (game-c) -> archived (game-d).
        assert_eq!(ordered, vec![ids[1].clone(), ids[0].clone(), ids[2].clone(), ids[3].clone()]);
    }

    #[tokio::test]
    async fn project_patch_status_tracks_adapter_changes_through_rebuild_and_install() {
        let temporary = tempfile::tempdir().unwrap();
        let game = temporary.path().join("game");
        fs::create_dir(&game).unwrap();
        fs::write(game.join("script.txt"), b"original").unwrap();
        let app = Application::open(temporary.path().join("data"), &ToolPaths::new("missing"))
            .await
            .unwrap();
        let mut project = app.add_project(&game).await.unwrap();
        let root = app.project_directory(&project.id).unwrap();
        let latest_result = root.join(LATEST_PATCH_RESULT_FILE);

        let build_patch = |version: &str| {
            let patch_id = format!("patch-{version}");
            let relative = PathBuf::from(PATCHES_DIR).join(&patch_id);
            let patch = root.join(&relative);
            let payload = patch.join(PAYLOAD_DIRECTORY);
            fs::create_dir_all(&payload).unwrap();
            fs::write(payload.join("script.txt"), version).unwrap();
            let manifest = build_manifest(&patch, &BTreeMap::new()).unwrap();
            write_json(&patch.join(MANIFEST_FILENAME), &manifest).unwrap();
            let result = json!({
                "patchDirectory": relative,
                "adapterVersionRef": { "adapterId": "engine.fixture", "version": version },
            });
            write_json(
                &root.join(PATCHES_DIR).join(format!("{patch_id}{PATCH_RESULT_SUFFIX}")),
                &result,
            )
            .unwrap();
            write_json(&latest_result, &result).unwrap();
        };

        build_patch("v1");
        app.install_patch(&project.id).await.unwrap();
        let unknown = app.project_patch_status(&project.id).await.unwrap();
        assert_eq!(unknown.installed_matches_current_adapter, None);

        project = app.open_project(&project.id).await.unwrap();
        project.extra.insert(
            "analysis".into(),
            json!({ "adapterId": "engine.fixture", "adapterVersion": "v2" }),
        );
        app.store.save(&project).await.unwrap();
        let stale = app.project_patch_status(&project.id).await.unwrap();
        assert_eq!(stale.latest_matches_current_adapter, Some(false));
        assert_eq!(stale.installed_matches_current_adapter, Some(false));
        assert!(!stale.latest_not_installed);
        assert_eq!(
            app.installed_patch_matches_current_adapter(&project.id).await.unwrap(),
            Some(false)
        );

        build_patch("v2");
        let rebuilt = app.project_patch_status(&project.id).await.unwrap();
        assert_eq!(rebuilt.latest_matches_current_adapter, Some(true));
        assert_eq!(rebuilt.installed_matches_current_adapter, Some(false));
        assert!(rebuilt.latest_not_installed);

        app.install_patch(&project.id).await.unwrap();
        let current = app.project_patch_status(&project.id).await.unwrap();
        assert_eq!(current.installed_matches_current_adapter, Some(true));
        assert_eq!(
            app.installed_patch_matches_current_adapter(&project.id).await.unwrap(),
            Some(true)
        );
    }

    #[tokio::test]
    async fn project_patch_status_detects_installed_state_and_exact_translation_diff() {
        let temporary = tempfile::tempdir().unwrap();
        let game = temporary.path().join("game");
        fs::create_dir(&game).unwrap();
        fs::write(game.join("script.txt"), b"original").unwrap();

        let app = Application::open(temporary.path().join("data"), &ToolPaths::new("missing"))
            .await
            .unwrap();
        let project = app.add_project(&game).await.unwrap();
        let root = app.project_directory(&project.id).unwrap();

        let units = vec![
            TranslationUnit {
                id: "u1".into(),
                resource_path: "script.txt".into(),
                locator: "line:1".into(),
                kind: "dialogue".into(),
                speaker: None,
                source_text: "こんにちは".into(),
                context: String::new(),
                protected_tokens: None,
                shared_text_group: None,
            },
            TranslationUnit {
                id: "u2".into(),
                resource_path: "script.txt".into(),
                locator: "line:2".into(),
                kind: "dialogue".into(),
                speaker: None,
                source_text: "さようなら".into(),
                context: String::new(),
                protected_tokens: None,
                shared_text_group: None,
            },
        ];
        write_json(
            &root.join("extraction/native.json"),
            &crate::StoredAnalysis {
                schema_version: 1,
                coverage_pending: false,
                fixed_output_encoding: None,
                format: "test".into(),
                source_directory: game.clone(),
                resource_files: vec!["script.txt".into()],
                source_hashes: BTreeMap::new(),
                adapter: None,
                probe: None,
                extraction: gamel10n_engines::protocol::ExtractionResult {
                    units,
                    warnings: Vec::new(),
                },
            },
        )
        .unwrap();
        // Save initial translations via workbench edits.
        app.save_translation_edit(&project.id, "u1", "你好".into(), false)
            .await
            .unwrap();
        app.save_translation_edit(&project.id, "u2", "再见".into(), false)
            .await
            .unwrap();

        // Write a full patch and install it.
        let patch_id = "patch-full";
        let patch_dir = root.join(PATCHES_DIR).join(patch_id);
        let payload = patch_dir.join(PAYLOAD_DIRECTORY);
        fs::create_dir_all(&payload).unwrap();
        let patched_bytes = b"patched-v1";
        fs::write(payload.join("script.txt"), patched_bytes).unwrap();
        let manifest = PatchManifest {
            schema_version: 2,
            files: vec![PatchFile {
                relative_path: "script.txt".into(),
                sha256: hash_bytes(patched_bytes),
                unix_execute_bits: None,
                expected_original_sha256: None,
            }],
            mode: Default::default(),
            required_sources: BTreeMap::new(),
            launch: None,
        };
        write_json(&patch_dir.join(MANIFEST_FILENAME), &manifest).unwrap();
        let result = PatchResult {
            patch_directory: PathBuf::from(format!("{PATCHES_DIR}/{patch_id}")),
            launch_executable: None,
            total_units: 2,
            translated_units: 2,
            is_trial: false,
            text_policy: None,
            validation: json!({"passed": true}),
            warnings: Vec::new(),
            source_fingerprint: "fp".into(),
            extra: BTreeMap::new(),
        };
        write_json(&root.join(PATCHES_DIR).join(format!("{patch_id}{PATCH_RESULT_SUFFIX}")), &result).unwrap();
        write_json(&root.join(LATEST_PATCH_RESULT_FILE), &result).unwrap();
        write_json_compact(
            &root.join(PATCHES_DIR).join(format!("{patch_id}{PATCH_TEXTS_SUFFIX}")),
            &json!({"u1": "你好", "u2": "再见"}),
        )
        .unwrap();

        // Before install: NotInstalled, latest_not_installed == true.
        let before = app.project_patch_status(&project.id).await.unwrap();
        assert_eq!(before.installed.state, PatchInstallState::NotInstalled);
        assert!(before.latest_not_installed);
        assert_eq!(before.translation_diff.unwrap().changed(), 0);

        // Install patch -> Installed, completed, 0 changes.
        app.install_patch(&project.id).await.unwrap();
        let installed = app.project_patch_status(&project.id).await.unwrap();
        assert_eq!(installed.installed.state, PatchInstallState::Installed);
        assert!(!installed.latest_not_installed);
        assert!(installed.diff_against_installed);
        assert_eq!(installed.translation_diff.unwrap().changed(), 0);
        let refreshed = app.open_project(&project.id).await.unwrap();
        assert!(ProjectLibraryState::from_extra(&refreshed.extra).is_completed(&refreshed.extra));

        // Earlier summaries could miss edits or retain a difference after reverting them.
        let mut legacy = refreshed;
        let mut stale = ProjectLibraryState::from_extra(&legacy.extra);
        stale.sync_version = 1;
        stale.patch_outdated = true;
        stale.translated_units = Some(1);
        stale.write_to_extra(&mut legacy.extra).unwrap();
        app.store.save(&legacy).await.unwrap();
        assert_eq!(app.backfill_project_library_states().await.unwrap(), 1);
        let list = app.list_projects("").await;
        let upgraded = ProjectLibraryState::from_extra(&list[0].extra);
        assert_eq!(upgraded.translated_units, Some(2));
        assert!(!upgraded.patch_outdated);
        assert_eq!(app.backfill_project_library_states().await.unwrap(), 0);

        // Edit one translation -> exact diff detects 1 modification and marks outdated.
        app.save_translation_edit(&project.id, "u1", "你好呀".into(), true)
            .await
            .unwrap();
        let list = app.list_projects("").await;
        assert!(ProjectLibraryState::from_extra(&list[0].extra).patch_outdated);
        let edited = app.project_patch_status(&project.id).await.unwrap();
        assert_eq!(
            edited.translation_diff,
            Some(PatchTranslationDiff {
                added: 0,
                modified: 1,
                removed: 0,
                invalid_units: 0,
            })
        );
        let refreshed = app.open_project(&project.id).await.unwrap();
        assert!(ProjectLibraryState::from_extra(&refreshed.extra).patch_outdated);

        let confirmed = ProjectLibraryState::from_extra(&refreshed.extra);
        let texts = root.join(PATCHES_DIR).join(format!("{patch_id}{PATCH_TEXTS_SUFFIX}"));
        let snapshot = fs::read(&texts).unwrap();
        fs::remove_file(&texts).unwrap();
        let unavailable = app.project_patch_status(&project.id).await.unwrap();
        assert!(unavailable.translation_diff.is_none());
        let persisted = app.store.get(&project.id).await.unwrap();
        assert_eq!(ProjectLibraryState::from_extra(&persisted.extra), confirmed);
        fs::write(texts, snapshot).unwrap();

        let journal = PatchInstaller::new(root.clone()).journal_path();
        let receipt = fs::read(&journal).unwrap();
        fs::write(&journal, "{").unwrap();
        let unavailable = app.project_patch_status(&project.id).await.unwrap();
        assert!(matches!(unavailable.installed.state, PatchInstallState::Unavailable(_)));
        assert!(!unavailable.latest_not_installed && unavailable.translation_diff.is_none());
        let persisted = app.store.get(&project.id).await.unwrap();
        assert_eq!(ProjectLibraryState::from_extra(&persisted.extra), confirmed);
        assert_eq!(fs::read(game.join("script.txt")).unwrap(), patched_bytes);
        fs::write(journal, receipt).unwrap();

        // Returning one of two edited rows to the installed text leaves the other difference.
        app.save_translation_edit(&project.id, "u2", "下次见".into(), true)
            .await
            .unwrap();
        app.save_translation_edit(&project.id, "u2", "再见".into(), true)
            .await
            .unwrap();
        assert!(
            ProjectLibraryState::from_extra(&app.list_projects("").await[0].extra).patch_outdated
        );

        // Edit back to original -> diff drops back to 0 and clears outdated flag.
        app.save_translation_edit(&project.id, "u1", "你好".into(), true)
            .await
            .unwrap();
        let list = app.list_projects("").await;
        assert!(!ProjectLibraryState::from_extra(&list[0].extra).patch_outdated);
        app.save_project_settings(&project.id, json!({"targetLanguage": "English"}))
            .await
            .unwrap();
        let list = app.list_projects("").await;
        let changed = ProjectLibraryState::from_extra(&list[0].extra);
        assert_eq!(changed.translated_units, Some(0));
        assert!(changed.patch_outdated);
        app.save_project_settings(&project.id, json!({"targetLanguage": null}))
            .await
            .unwrap();
        let reverted = app.project_patch_status(&project.id).await.unwrap();
        assert_eq!(reverted.translation_diff.unwrap().changed(), 0);
        let refreshed = app.open_project(&project.id).await.unwrap();
        assert!(!ProjectLibraryState::from_extra(&refreshed.extra).patch_outdated);

        // Restore original -> back to NotInstalled and InProgress.
        app.restore_game(&project.id).await.unwrap();
        let restored = app.project_patch_status(&project.id).await.unwrap();
        assert_eq!(restored.installed.state, PatchInstallState::NotInstalled);
        let refreshed = app.open_project(&project.id).await.unwrap();
        assert!(!ProjectLibraryState::from_extra(&refreshed.extra).is_completed(&refreshed.extra));

        // Simulate legacy project without library extra -> backfill recovers state.
        let mut legacy = app.open_project(&project.id).await.unwrap();
        legacy.extra.remove(LIBRARY_EXTRA_KEY);
        app.store.save(&legacy).await.unwrap();
        let backfilled = app.backfill_project_library_states().await.unwrap();
        assert_eq!(backfilled, 1);
        let after_backfill = app.open_project(&project.id).await.unwrap();
        assert_eq!(
            ProjectLibraryState::from_extra(&after_backfill.extra).sync_version,
            LIBRARY_SYNC_VERSION
        );
    }
}
