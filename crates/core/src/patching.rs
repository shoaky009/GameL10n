//! Verified patch manifests and recoverable installation with originals kept beside game files.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File, FileTimes, OpenOptions},
    io::{self, Write},
    path::{Component, Path, PathBuf},
};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use chrono::{DateTime, Utc};
use gamel10n_engines::protocol::{BuildMode, GAME_ROOT_DIR, LaunchLocation, LaunchTarget};
use gamel10n_translation::{
    files::{hash_file, hash_text, read_json, write_json},
    storage::SHA256_HEX_LEN,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tempfile::NamedTempFile;

use crate::{CoreError, logs::FileProgress};

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unix_process;

pub const MANIFEST_FILENAME: &str = "patch-manifest.json";
pub const PAYLOAD_DIRECTORY: &str = "files";
pub const PATCHES_DIR: &str = "patches";
pub const RUNTIME_TEST_FILENAME: &str = "runtime-test.json";
pub const TEST_STATUS_PASSED: &str = "passed";
pub const TEST_STATUS_FAILED: &str = "failed";
pub const TEST_STATUS_NOT_TESTED: &str = "not-tested";
pub(crate) const BACKUP_SUFFIX: &str = ".bak";

const INSTALLATION_JOURNAL_FILENAME: &str = "installation.json";
const MANIFEST_SCHEMA_VERSION: u32 = 2;
const JOURNAL_SCHEMA_VERSION: u32 = 1;
const RUNTIME_TEST_SCHEMA_VERSION: u32 = 1;
const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;
#[cfg(windows)]
const WIN32_CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(unix)]
const UNIX_OWNER_WRITE_BIT: u32 = 0o200;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchManifest {
    pub schema_version: u32,
    pub files: Vec<PatchFile>,
    #[serde(default, skip_serializing_if = "BuildMode::is_replace")]
    pub mode: BuildMode,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub required_sources: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<LaunchTarget>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchFile {
    pub relative_path: String,
    pub sha256: String,
    /// Execute bits of the built file, retained when transport drops POSIX permissions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unix_execute_bits: Option<u32>,
    /// Build-time source identity; replacement installs back up the actual current file.
    #[serde(default)]
    pub expected_original_sha256: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchInstallResult {
    pub installed_files: usize,
    pub unchanged_files: usize,
    pub backup_files: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchRestoreResult {
    pub restored_files: usize,
    pub removed_files: usize,
    pub conflicts: Vec<String>,
}

/// A user observation, kept separate from structural validation results.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeTestRecord {
    pub schema_version: u32,
    pub tested_at: DateTime<Utc>,
    pub patch_directory: PathBuf,
    pub status: String,
    pub notes: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallationJournal {
    pub schema_version: u32,
    #[serde(default)]
    pub game_directory: Option<PathBuf>,
    pub entries: Vec<InstallationEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_patch: Option<InstalledPatch>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub created_directories: Vec<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledPatch {
    pub patch_id: String,
    pub installed_at: DateTime<Utc>,
    /// Selection used for this installation, when supplied by the project build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_trial: Option<bool>,
}

impl InstallationJournal {
    fn reserved_paths(&self) -> HashSet<String> {
        self.entries
            .iter()
            .flat_map(|entry| {
                std::iter::once(&entry.relative_path).chain(&entry.backup_relative_path)
            })
            .map(|path| path.to_lowercase())
            .collect()
    }

    pub(crate) fn operation_pending(&self) -> bool {
        self.extra.get("launchPending") == Some(&Value::Bool(true))
            || self
                .entries
                .iter()
                .any(|entry| entry.pending_sha256.is_some() || entry.restoring)
    }

    pub fn confirmed_installation(&self) -> Option<&InstalledPatch> {
        self.installed_patch
            .as_ref()
            .filter(|_| !self.operation_pending())
    }

    pub(crate) fn installation_evidence(&self, patch: &Path) -> Value {
        if self.operation_pending() {
            return serde_json::json!({"status":"incomplete"});
        }
        if let Some(receipt) = &self.installed_patch {
            let mut evidence = serde_json::json!({
                "status": "recorded", "patchId": receipt.patch_id, "installedAt": receipt.installed_at,
            });
            if let Some(is_trial) = receipt.is_trial {
                evidence["isTrial"] = Value::Bool(is_trial);
            }
            return evidence;
        }
        // Legacy journals identify installed file content but lack a build ID and timestamp.
        if !self.entries.is_empty()
            && let Ok(manifest) = read_manifest(patch)
        {
            let hashes: BTreeMap<_, _> = self
                .entries
                .iter()
                .map(|entry| {
                    (
                        entry.relative_path.to_lowercase(),
                        entry.installed_sha256.as_deref(),
                    )
                })
                .collect();
            if manifest.files.len() == hashes.len()
                && manifest.files.iter().all(|file| {
                    same_hash(
                        hashes
                            .get(&file.relative_path.to_lowercase())
                            .copied()
                            .flatten(),
                        Some(&file.sha256),
                    )
                })
            {
                return serde_json::json!({"status":"journalMatchesPatchFiles"});
            }
        }
        serde_json::json!({"status":"unconfirmed"})
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallationEntry {
    pub relative_path: String,
    #[serde(default = "default_original_existed", skip_serializing_if = "is_true")]
    pub original_existed: bool,
    #[serde(default)]
    pub original_sha256: Option<String>,
    #[serde(default)]
    pub original_read_only: bool,
    #[serde(default)]
    pub original_creation_time_utc: Option<DateTime<Utc>>,
    #[serde(default)]
    pub original_last_write_time_utc: Option<DateTime<Utc>>,
    #[serde(default)]
    pub backup_relative_path: Option<String>,
    #[serde(default)]
    pub installed_sha256: Option<String>,
    #[serde(default)]
    pub pending_sha256: Option<String>,
    #[serde(default)]
    pub restoring: bool,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl InstallationEntry {
    fn is_external_change(&self, current: Option<&str>) -> bool {
        current.is_some()
            && !same_hash(current, self.installed_sha256.as_deref())
            && !same_hash(current, self.original_sha256.as_deref())
    }
}

fn default_original_existed() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

#[derive(Clone, Debug)]
pub struct PatchInstaller {
    project_directory: PathBuf,
    cancellation: Option<crate::CancellationToken>,
    progress: Option<FileProgress>,
    launch_fallback: Option<LaunchTarget>,
}

struct InstallationLock {
    file: File,
}

impl Drop for InstallationLock {
    fn drop(&mut self) {
        // A concurrent fork can retain the open file descriptions until the child executes.
        let _ = self.file.unlock();
    }
}

// The journal is validated in full on load and final save. Intermediate saves
// still check all record invariants, but only the affected file needs fresh I/O.
enum JournalChange {
    Full,
    File(usize),
    Removed,
}

impl PatchInstaller {
    pub fn new(project_directory: impl Into<PathBuf>) -> Self {
        Self {
            project_directory: project_directory.into(),
            cancellation: None,
            progress: None,
            launch_fallback: None,
        }
    }

    pub fn journal_path(&self) -> PathBuf {
        self.project_directory.join(INSTALLATION_JOURNAL_FILENAME)
    }

    pub fn with_launch_fallback(mut self, launch: Option<LaunchTarget>) -> Self {
        self.launch_fallback = launch;
        self
    }

    pub fn with_cancellation(mut self, cancellation: crate::CancellationToken) -> Self {
        self.cancellation = Some(cancellation);
        self
    }

    pub(crate) fn with_progress(mut self, progress: FileProgress) -> Self {
        self.progress = Some(progress);
        self
    }

    fn report_file(&self, action: &str, path: &Path, name: &str) {
        if let Some(progress) = &self.progress {
            progress.file(action, path, name);
        }
    }

    fn check_cancelled(&self) -> Result<(), CoreError> {
        if self
            .cancellation
            .as_ref()
            .is_some_and(crate::CancellationToken::is_cancelled)
        {
            return Err(gamel10n_engines::EngineError::Cancelled.into());
        }
        Ok(())
    }

    pub fn read_journal(&self, game_directory: &Path) -> Result<InstallationJournal, CoreError> {
        let game = std::path::absolute(game_directory)?;
        self.load_journal(&game)
    }

    /// Validates the complete payload before any game or installation-record write.
    pub fn install(
        &self,
        game_directory: &Path,
        patch_directory: &Path,
    ) -> Result<PatchInstallResult, CoreError> {
        self.install_with_options(game_directory, patch_directory, false, None)
    }

    pub fn install_overwriting_modified(
        &self,
        game_directory: &Path,
        patch_directory: &Path,
    ) -> Result<PatchInstallResult, CoreError> {
        self.install_with_options(game_directory, patch_directory, true, None)
    }

    pub(crate) fn install_with_options(
        &self,
        game_directory: &Path,
        patch_directory: &Path,
        overwrite_modified: bool,
        is_trial: Option<bool>,
    ) -> Result<PatchInstallResult, CoreError> {
        let game = directory_root(game_directory)?;
        let patch = directory_root(patch_directory)?;
        if paths_overlap(&game, &patch) {
            return Err(invalid("游戏目录与补丁目录必须分开。"));
        }
        let mut manifest = read_manifest(&patch)?;
        if manifest.launch.is_none() {
            manifest.launch.clone_from(&self.launch_fallback);
            validate_manifest(&mut manifest)?;
        }
        let payload = directory_root(&safe_path(&patch, PAYLOAD_DIRECTORY)?)?;
        if let Some(launch) = &manifest.launch {
            let executable = safe_path(
                if launch.location == LaunchLocation::Patch {
                    &payload
                } else {
                    &game
                },
                &launch.configuration.executable,
            )?;
            if launch.location == LaunchLocation::Game {
                crate::launch::validate_program(&executable)?;
            } else if !executable.is_file() {
                return Err(invalid(format!("启动程序不存在：{}", executable.display())));
            }
            let working = &launch.configuration.working_directory;
            let directory = if working == GAME_ROOT_DIR {
                game.clone()
            } else {
                safe_path(&game, working)?
            };
            let output_directory = if working == GAME_ROOT_DIR {
                payload.clone()
            } else {
                safe_path(&payload, working)?
            };
            if !directory.is_dir() && !output_directory.is_dir() {
                return Err(invalid("补丁启动工作目录不存在。"));
            }
        }
        let targets: HashSet<_> = manifest
            .files
            .iter()
            .map(|file| file.relative_path.to_lowercase())
            .collect();
        for file in &manifest.files {
            self.check_cancelled()?;
            let target = safe_path(&game, &file.relative_path)?;
            if target.is_dir() {
                return Err(invalid(format!(
                    "补丁目标被目录占用：{}",
                    file.relative_path
                )));
            }
            let source = safe_path(&payload, &file.relative_path)?;
            self.report_file("正在校验补丁文件", &source, &file.relative_path);
            ensure_hash(&source, Some(&file.sha256))?;
        }
        let _lock = self.operation_lock(&game)?;
        let mut journal = self.load_journal(&game)?;
        let conflicts = self.recover_inner(&game, &mut journal)?;
        if !conflicts.is_empty() {
            return Err(invalid(format!(
                "中断操作与现有游戏文件冲突：{}",
                conflicts.join("、")
            )));
        }
        let mut reserved = targets.clone();
        for entry in &journal.entries {
            if let Some(backup) = &entry.backup_relative_path {
                if targets.contains(&backup.to_lowercase()) {
                    return Err(invalid("补丁会覆盖已保存的原始备份。"));
                }
                reserved.insert(backup.to_lowercase());
            }
        }
        // Protect recorded originals and detect external changes before installing any payload.
        let mut modified = Vec::new();
        for file in &manifest.files {
            let target = safe_path(&game, &file.relative_path)?;
            if target.is_file() {
                self.report_file("正在校验游戏文件", &target, &file.relative_path);
            }
            let current = hash_if_present(&target)?;
            if current.is_none() || same_hash(current.as_deref(), Some(&file.sha256)) {
                continue;
            }
            let entry = journal
                .entries
                .iter()
                .find(|entry| same_relative(&entry.relative_path, &file.relative_path));
            if let Some(entry) = entry {
                let original_present =
                    same_hash(current.as_deref(), entry.original_sha256.as_deref());
                if !original_present
                    && entry.original_existed
                    && self.find_original_backup(&game, entry)?.is_none()
                {
                    return Err(missing_original(entry));
                }
                if !overwrite_modified && entry.is_external_change(current.as_deref()) {
                    modified.push(file.relative_path.clone());
                }
            }
        }
        let mut originals_to_restore = HashSet::new();
        if !manifest.required_sources.is_empty() {
            let previous: HashMap<_, _> = journal
                .entries
                .iter()
                .map(|entry| (entry.relative_path.to_ascii_lowercase(), entry))
                .collect();
            for (relative, expected) in &manifest.required_sources {
                self.check_cancelled()?;
                let target = safe_path(&game, relative)?;
                self.report_file("正在校验补丁所需原资源", &target, relative);
                let current = hash_if_present(&target)?;
                let key = relative.to_ascii_lowercase();
                let original_present = same_hash(current.as_deref(), Some(expected));
                if let Some(entry) = previous.get(&key)
                    && same_hash(entry.original_sha256.as_deref(), Some(expected))
                {
                    if !original_present {
                        if self.find_original_backup(&game, entry)?.is_none() {
                            return Err(missing_original(entry));
                        }
                        if !overwrite_modified
                            && !same_hash(current.as_deref(), entry.installed_sha256.as_deref())
                        {
                            modified.push(relative.clone());
                        }
                    }
                    originals_to_restore.insert(key);
                } else if !original_present || previous.contains_key(&key) {
                    return Err(invalid(format!(
                        "补丁所需原资源与当前游戏不一致：{relative}"
                    )));
                }
            }
        }
        if !modified.is_empty() {
            return Err(CoreError::ModifiedInstalledFiles(modified));
        }
        let switching_overlay = manifest.mode == BuildMode::Overlay
            || journal.extra.get("patchMode").and_then(Value::as_str) == Some("overlay");
        if !switching_overlay {
            let replaced_originals = manifest.files.iter().filter_map(|file| {
                file.expected_original_sha256
                    .as_deref()
                    .filter(|original| !same_hash(Some(original), Some(&file.sha256)))
                    .map(|_| file.relative_path.as_str())
            });
            let retired = gamel10n_engines::retired_patch_runtime_files(&targets, replaced_originals)?;
            self.retire_replaced_runtime_files(&game, &mut journal, &retired)?;
        }
        if switching_overlay || !originals_to_restore.is_empty() {
            let restored =
                self.restore_selected(&game, &mut journal, overwrite_modified, |entry| {
                    if switching_overlay {
                        !targets.contains(&entry.relative_path.to_lowercase())
                    } else {
                        originals_to_restore.contains(&entry.relative_path.to_ascii_lowercase())
                    }
                })?;
            if !restored.conflicts.is_empty() {
                return Err(invalid(format!(
                    "旧补丁文件发生变化，未安装新补丁：{}",
                    restored.conflicts.join("、")
                )));
            }
        }
        let previous_mode = journal.extra.remove("patchMode");
        if manifest.mode == BuildMode::Overlay {
            journal
                .extra
                .insert("patchMode".into(), Value::String("overlay".into()));
        }
        if previous_mode.as_ref() != journal.extra.get("patchMode") {
            self.save_journal(&game, &journal)?;
        }
        let mut result = PatchInstallResult {
            installed_files: 0,
            unchanged_files: 0,
            backup_files: Vec::new(),
        };
        for file in &manifest.files {
            self.check_cancelled()?;
            let source = safe_path(&payload, &file.relative_path)?;
            let target = safe_path(&game, &file.relative_path)?;
            self.report_file("正在准备安装文件", &source, &file.relative_path);
            let current = hash_if_present(&target)?;
            let existing = journal
                .entries
                .iter()
                .position(|entry| same_relative(&entry.relative_path, &file.relative_path));
            if same_hash(current.as_deref(), Some(&file.sha256)) {
                #[cfg(unix)]
                let needs_execute = {
                    let original = match existing {
                        Some(position) => journal.entries[position]
                            .backup_relative_path
                            .as_deref()
                            .map(|relative| safe_path(&game, relative))
                            .transpose()?,
                        None => Some(target.clone()),
                    };
                    let payload_mode = fs::metadata(&source)?.permissions().mode();
                    let expected = unix_install_mode(file, payload_mode, original.as_deref())?;
                    fs::metadata(&target)?.permissions().mode() & 0o111 != expected & 0o111
                };
                #[cfg(not(unix))]
                let needs_execute = false;
                if !needs_execute {
                    result.unchanged_files += 1;
                    continue;
                }
            } else if !overwrite_modified
                && let Some(position) = existing
                && journal.entries[position].is_external_change(current.as_deref())
            {
                // A game can save settings after preflight. Do not use those bytes
                // as the expected target of the atomic replacement.
                return Err(CoreError::ModifiedInstalledFiles(vec![
                    file.relative_path.clone(),
                ]));
            }
            let original_present = existing.is_some_and(|position| {
                let entry = &journal.entries[position];
                same_hash(current.as_deref(), entry.original_sha256.as_deref())
                    && !same_hash(current.as_deref(), entry.installed_sha256.as_deref())
            });
            let mut move_original_to_backup = false;
            let mut refresh_existing_backup = false;
            let position = if let Some(position) = existing.filter(|&position| {
                !journal.entries[position].original_existed || !original_present
            }) {
                if journal.entries[position].original_existed && current.is_some() {
                    let (backup, recovered) =
                        self.ensure_original_backup(&game, &mut journal, position, &mut reserved)?;
                    if recovered {
                        result.backup_files.push(backup);
                    }
                }
                position
            } else {
                let metadata = if current.is_some() {
                    Some(fs::metadata(&target)?)
                } else {
                    None
                };
                let backup = if current.is_none() {
                    None
                } else if let Some(position) = existing
                    && let Some(source) =
                        self.find_original_backup(&game, &journal.entries[position])?
                {
                    // Unix can retain the reinstalled file's inode, including its birth time.
                    refresh_existing_backup = cfg!(unix);
                    Some(
                        self.record_original_backup(
                            &game,
                            &mut journal,
                            position,
                            &mut reserved,
                            &source,
                        )?
                        .0,
                    )
                } else {
                    if let Some(position) = existing
                        && let Some(relative) = &journal.entries[position].backup_relative_path
                    {
                        reserved.remove(&relative.to_lowercase());
                    }
                    move_original_to_backup = true;
                    Some(choose_backup(&game, &file.relative_path, &reserved)?)
                };
                if let Some(backup) = &backup {
                    reserved.insert(backup.to_lowercase());
                }
                // A reinstalled original starts a fresh backup cycle, including its current file dates.
                let entry = InstallationEntry {
                    relative_path: file.relative_path.clone(),
                    original_existed: current.is_some(),
                    original_sha256: current.clone(),
                    original_read_only: metadata
                        .as_ref()
                        .is_some_and(|metadata| metadata.permissions().readonly()),
                    original_creation_time_utc: metadata
                        .as_ref()
                        .and_then(|metadata| metadata.created().ok())
                        .map(DateTime::from),
                    original_last_write_time_utc: metadata
                        .as_ref()
                        .and_then(|metadata| metadata.modified().ok())
                        .map(DateTime::from),
                    backup_relative_path: backup,
                    installed_sha256: None,
                    pending_sha256: None,
                    restoring: false,
                    extra: BTreeMap::new(),
                };
                if let Some(position) = existing {
                    journal.entries[position] = entry;
                    position
                } else {
                    journal.entries.push(entry);
                    journal.entries.len() - 1
                }
            };
            self.record_missing_directories(&game, &target, &mut journal)?;
            journal.entries[position].pending_sha256 = Some(file.sha256.clone());
            journal
                .extra
                .insert("launchPending".into(), Value::Bool(true));
            self.save_change(&game, &journal, JournalChange::File(position))?;
            let entry = &journal.entries[position];
            let mut expected_current = current.as_deref();
            if (move_original_to_backup || refresh_existing_backup)
                && let Some(relative) = &entry.backup_relative_path
            {
                let backup = safe_path(&game, relative)?;
                self.report_file(
                    "正在移动并校验原文件",
                    &target,
                    &format!("{} → {relative}", file.relative_path),
                );
                ensure_hash(&target, entry.original_sha256.as_deref())?;
                if refresh_existing_backup {
                    ensure_hash(&backup, entry.original_sha256.as_deref())?;
                } else if backup.exists() {
                    return Err(invalid("原始备份位置已被占用。"));
                }
                // Rename preserves creation/modification dates and attributes, without duplicating original bytes.
                fs::rename(&target, &backup)?;
                ensure_hash(&backup, entry.original_sha256.as_deref())?;
                // POSIX rename leaves both paths in place when they are hard links to one inode.
                if !refresh_existing_backup || !target.try_exists()? {
                    expected_current = None;
                }
                if move_original_to_backup {
                    result.backup_files.push(relative.clone());
                }
            }
            self.report_file("正在复制补丁到游戏目录", &source, &file.relative_path);
            #[cfg(unix)]
            let original = entry
                .backup_relative_path
                .as_deref()
                .map(|relative| safe_path(&game, relative))
                .transpose()?;
            atomic_copy(
                &source,
                &target,
                file,
                expected_current,
                #[cfg(unix)]
                original.as_deref(),
            )?;
            journal.entries[position].installed_sha256 = Some(file.sha256.clone());
            journal.entries[position].pending_sha256 = None;
            self.save_change(&game, &journal, JournalChange::File(position))?;
            result.installed_files += 1;
        }
        journal.extra.remove("launchPending");
        if let Some(launch) = &manifest.launch {
            journal.extra.insert(
                "launch".into(),
                serde_json::to_value(&launch.configuration).map_err(|e| invalid(e.to_string()))?,
            );
            journal.extra.insert(
                "launchPatch".into(),
                Value::String(hash_file(&patch.join(MANIFEST_FILENAME))?),
            );
        } else {
            journal.extra.remove("launch");
            journal.extra.remove("launchPatch");
        }
        journal.installed_patch =
            patch
                .file_name()
                .and_then(|name| name.to_str())
                .map(|id| InstalledPatch {
                    patch_id: id.to_owned(),
                    installed_at: Utc::now(),
                    is_trial,
                });
        self.save_journal(&game, &journal)?;
        Ok(result)
    }

    pub fn restore(&self, game_directory: &Path) -> Result<PatchRestoreResult, CoreError> {
        self.restore_with_options(game_directory, false)
    }

    pub fn restore_overwriting_modified(
        &self,
        game_directory: &Path,
    ) -> Result<PatchRestoreResult, CoreError> {
        self.restore_with_options(game_directory, true)
    }

    fn restore_with_options(
        &self,
        game_directory: &Path,
        overwrite_modified: bool,
    ) -> Result<PatchRestoreResult, CoreError> {
        let game = directory_root(game_directory)?;
        let _lock = self.operation_lock(&game)?;
        let mut journal = self.load_journal(&game)?;
        let result = self.restore_selected(&game, &mut journal, overwrite_modified, |_| true)?;
        if result.conflicts.is_empty() {
            journal.installed_patch = None;
            journal.extra.remove("launch");
            journal.extra.remove("launchPatch");
            journal.extra.remove("launchPending");
            self.save_journal(&game, &journal)?;
        }
        Ok(result)
    }

    fn retire_replaced_runtime_files(
        &self,
        game: &Path,
        journal: &mut InstallationJournal,
        retired: &BTreeMap<String, String>,
    ) -> Result<(), CoreError> {
        if retired.is_empty() {
            return Ok(());
        }
        let mut paths = HashSet::new();
        for entry in &journal.entries {
            let path = entry.relative_path.replace('\\', "/").to_lowercase();
            let Some(expected) = retired.get(&path) else {
                continue;
            };
            if entry.original_existed
                || !same_hash(entry.installed_sha256.as_deref(), Some(expected))
            {
                continue;
            }
            self.check_cancelled()?;
            let target = safe_path(game, &entry.relative_path)?;
            self.report_file("正在校验旧补丁运行文件", &target, &entry.relative_path);
            if let Some(current) = hash_if_present(&target)?
                && !same_hash(Some(&current), Some(expected))
            {
                return Err(invalid(format!(
                    "旧运行文件「{}」的内容已发生变化。请检查该文件后再安装补丁。",
                    entry.relative_path
                )));
            }
            paths.insert(path);
        }
        if paths.is_empty() {
            return Ok(());
        }
        let restored = self.restore_selected(game, journal, false, |entry| {
            paths.contains(&entry.relative_path.replace('\\', "/").to_lowercase())
        })?;
        if !restored.conflicts.is_empty() {
            return Err(invalid(format!(
                "旧运行文件「{}」的内容已发生变化。请检查这些文件后再安装补丁。",
                restored.conflicts.join("、")
            )));
        }
        Ok(())
    }

    fn restore_selected(
        &self,
        game: &Path,
        journal: &mut InstallationJournal,
        overwrite_modified: bool,
        include: impl Fn(&InstallationEntry) -> bool,
    ) -> Result<PatchRestoreResult, CoreError> {
        let mut result = PatchRestoreResult {
            restored_files: 0,
            removed_files: 0,
            conflicts: self.recover_inner_with_options(game, journal, overwrite_modified)?,
        };
        let mut reserved = journal.reserved_paths();
        for position in (0..journal.entries.len()).rev() {
            self.check_cancelled()?;
            let entry = &journal.entries[position];
            if !include(entry) {
                continue;
            }
            if result
                .conflicts
                .iter()
                .any(|path| same_relative(path, &entry.relative_path))
            {
                continue;
            }
            let target = safe_path(game, &entry.relative_path)?;
            self.report_file("正在校验待恢复文件", &target, &entry.relative_path);
            let current = hash_if_present(&target)?;
            if same_hash(current.as_deref(), entry.original_sha256.as_deref()) {
                if !self.complete_restore(game, journal, position)? {
                    result
                        .conflicts
                        .push(journal.entries[position].relative_path.clone());
                }
                continue;
            }
            if !overwrite_modified
                && !same_hash(current.as_deref(), entry.installed_sha256.as_deref())
            {
                result.conflicts.push(entry.relative_path.clone());
                continue;
            }
            let backup = if entry.original_existed {
                Some(
                    self.ensure_original_backup(game, journal, position, &mut reserved)?
                        .0,
                )
            } else {
                None
            };
            // A first install can still be pending. Its journal already covers both
            // rollback outcomes (the original is back, or an added file is absent).
            let entry = &mut journal.entries[position];
            entry.restoring = entry.installed_sha256.is_some();
            journal
                .extra
                .insert("launchPending".into(), Value::Bool(true));
            self.save_change(game, journal, JournalChange::File(position))?;
            let entry = &journal.entries[position];
            let expected_target = if overwrite_modified {
                current.as_deref()
            } else {
                entry.installed_sha256.as_deref()
            };
            ensure_hash(&target, expected_target)?;
            if let Some(backup) = backup {
                self.restore_original(
                    &safe_path(game, &backup)?,
                    &target,
                    entry,
                    overwrite_modified,
                    expected_target,
                )?;
                result.restored_files += 1;
            } else {
                remove_file(&target)?;
                result.removed_files += 1;
            }
            if !self.complete_restore(game, journal, position)? {
                result
                    .conflicts
                    .push(journal.entries[position].relative_path.clone());
            }
        }
        self.remove_created_directories(game, journal)?;
        Ok(result)
    }

    /// Resolves journal interruptions and returns paths requiring the user's external conflict resolution.
    pub fn recover(&self, game_directory: &Path) -> Result<Vec<String>, CoreError> {
        let game = directory_root(game_directory)?;
        let _lock = self.operation_lock(&game)?;
        let mut journal = self.load_journal(&game)?;
        self.recover_inner(&game, &mut journal)
    }

    /// Finds original source bytes without changing the game, journal, backups, or snapshots.
    pub fn resolve_original_file(
        &self,
        game_directory: &Path,
        relative: &str,
    ) -> Result<PathBuf, CoreError> {
        self.resolve_source_file(game_directory, relative, None)
    }

    pub(crate) fn resolve_source_file(
        &self,
        game_directory: &Path,
        relative: &str,
        expected_original: Option<&str>,
    ) -> Result<PathBuf, CoreError> {
        let game = directory_root(game_directory)?;
        let relative = normalize_relative(relative)?;
        let target = safe_path(&game, &relative)?;
        self.report_file("正在查找并校验原始资源", &target, &relative);
        let journal = self.load_journal(&game)?;
        let Some(entry) = journal
            .entries
            .iter()
            .find(|entry| same_relative(&entry.relative_path, &relative))
        else {
            return target
                .is_file()
                .then_some(target)
                .ok_or_else(|| invalid("所需游戏资源不存在。"));
        };
        let current = hash_if_present(&target)?;
        if current.is_some() && same_hash(current.as_deref(), entry.original_sha256.as_deref()) {
            return Ok(target);
        }
        if current.is_some()
            && !same_hash(current.as_deref(), entry.installed_sha256.as_deref())
            && !same_hash(current.as_deref(), entry.pending_sha256.as_deref())
        {
            // A game may save settings in a previously patched file. A bound extraction
            // can still read its exact original from the journal without touching that file.
            if expected_original.is_some()
                && same_hash(expected_original, entry.original_sha256.as_deref())
                && let Some(backup) = self.find_original_backup(&game, entry)?
            {
                return Ok(backup);
            }
            return Ok(target);
        }
        if !entry.original_existed {
            return Err(invalid("所需文件由补丁新增，没有原始资源。"));
        }
        self.find_original_backup(&game, entry)?
            .ok_or_else(|| missing_original(entry))
    }

    pub fn record_runtime_test(
        &self,
        patch_directory: &Path,
        status: &str,
        notes: &str,
    ) -> Result<RuntimeTestRecord, CoreError> {
        if !matches!(
            status,
            TEST_STATUS_PASSED | TEST_STATUS_FAILED | TEST_STATUS_NOT_TESTED
        ) {
            return Err(invalid("实机验证状态无效。"));
        }
        let patch_directory = directory_root(patch_directory)?;
        let project = std::path::absolute(&self.project_directory)?;
        if !patch_directory.starts_with(project.join(PATCHES_DIR)) {
            return Err(invalid("实机记录必须属于当前项目的补丁。"));
        }
        let record = RuntimeTestRecord {
            schema_version: RUNTIME_TEST_SCHEMA_VERSION,
            tested_at: Utc::now(),
            patch_directory,
            status: status.into(),
            notes: notes.into(),
        };
        write_json(
            &safe_path(&record.patch_directory, RUNTIME_TEST_FILENAME)?,
            &record,
        )?;
        Ok(record)
    }

    pub fn runtime_test(
        &self,
        patch_directory: &Path,
    ) -> Result<Option<RuntimeTestRecord>, CoreError> {
        let path = safe_path(patch_directory, RUNTIME_TEST_FILENAME)?;
        if path.is_file() {
            Ok(Some(read_json(&path)?))
        } else {
            Ok(None)
        }
    }

    fn operation_lock(&self, game: &Path) -> Result<InstallationLock, CoreError> {
        self.check_cancelled()?;
        let project = std::path::absolute(&self.project_directory)?;
        check_path(&project)?;
        if paths_overlap(game, &project) {
            return Err(invalid("项目数据目录与游戏目录必须分开。"));
        }
        ensure_game_closed(game)?;
        let identity = if cfg!(windows) {
            game.to_string_lossy()
                .chars()
                .map(|character| {
                    let mut upper = character.to_uppercase();
                    let first = upper.next().unwrap_or(character);
                    if upper.next().is_none() {
                        first
                    } else {
                        character
                    }
                })
                .collect()
        } else {
            game.to_string_lossy().into_owned()
        };
        let temporary = std::env::temp_dir();
        // Development launchers redirect scratch files. Real games must share the
        // same installation lock with a separately launched desktop or CLI.
        let lock_directory = std::env::var_os("GAMEL10N_INSTALL_LOCK_TEMP")
            .filter(|_| !game.starts_with(&temporary))
            .map_or(temporary, PathBuf::from);
        let path = lock_directory.join(format!("GameL10n-install-{}.lock", hash_text(&identity)));
        check_path(&path)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        lock.try_lock()
            .map_err(|error| invalid(format!("另一个进程正在安装或恢复此游戏：{error}")))?;
        Ok(InstallationLock { file: lock })
    }

    fn load_journal(&self, game: &Path) -> Result<InstallationJournal, CoreError> {
        let current = self.journal_path();
        check_path(&current)?;
        let journal = if current.try_exists()? {
            Some(read_installation_journal(&current)?)
        } else {
            None
        };
        let mut journal = journal.unwrap_or_else(|| InstallationJournal {
            schema_version: JOURNAL_SCHEMA_VERSION,
            game_directory: Some(game.to_path_buf()),
            entries: Vec::new(),
            installed_patch: None,
            created_directories: Vec::new(),
            extra: BTreeMap::new(),
        });
        validate_journal(&journal, game, JournalChange::Full)?;
        for entry in &mut journal.entries {
            entry.relative_path = normalize_relative(&entry.relative_path)?;
            if let Some(backup) = &mut entry.backup_relative_path {
                *backup = normalize_relative(backup)?;
            }
        }
        for directory in &mut journal.created_directories {
            *directory = normalize_relative(directory)?;
        }
        journal.game_directory = Some(game.to_path_buf());
        Ok(journal)
    }

    fn save_journal(&self, game: &Path, journal: &InstallationJournal) -> Result<(), CoreError> {
        self.save_change(game, journal, JournalChange::Full)
    }

    fn save_change(
        &self,
        game: &Path,
        journal: &InstallationJournal,
        change: JournalChange,
    ) -> Result<(), CoreError> {
        validate_journal(journal, game, change)?;
        check_path(&self.journal_path())?;
        write_json(&self.journal_path(), journal)?;
        Ok(())
    }

    fn recover_inner(
        &self,
        game: &Path,
        journal: &mut InstallationJournal,
    ) -> Result<Vec<String>, CoreError> {
        self.recover_inner_with_options(game, journal, false)
    }

    fn recover_inner_with_options(
        &self,
        game: &Path,
        journal: &mut InstallationJournal,
        overwrite_modified: bool,
    ) -> Result<Vec<String>, CoreError> {
        let mut conflicts = Vec::new();
        for position in (0..journal.entries.len()).rev() {
            self.check_cancelled()?;
            let entry = &journal.entries[position];
            if entry.pending_sha256.is_none() && !entry.restoring {
                continue;
            }
            let target = safe_path(game, &entry.relative_path)?;
            self.report_file("正在检查中断文件", &target, &entry.relative_path);
            let current = hash_if_present(&target)?;
            if !entry.original_existed && current.is_none() {
                if !self.complete_restore(game, journal, position)? {
                    conflicts.push(journal.entries[position].relative_path.clone());
                }
                continue;
            }
            if entry.restoring {
                if same_hash(current.as_deref(), entry.original_sha256.as_deref()) {
                    if !self.complete_restore(game, journal, position)? {
                        conflicts.push(journal.entries[position].relative_path.clone());
                    }
                    continue;
                }
                if same_hash(current.as_deref(), entry.installed_sha256.as_deref()) {
                    journal.entries[position].restoring = false;
                } else if current.is_none() && entry.original_existed {
                    if self.recover_missing_target(game, journal, position)? {
                        continue;
                    }
                    conflicts.push(journal.entries[position].relative_path.clone());
                    continue;
                } else if overwrite_modified
                    && (!entry.original_existed
                        || self.find_original_backup(game, entry)?.is_some())
                {
                    journal.entries[position].restoring = false;
                } else {
                    conflicts.push(entry.relative_path.clone());
                    continue;
                }
            } else if same_hash(current.as_deref(), entry.pending_sha256.as_deref()) {
                if entry.installed_sha256.is_none()
                    && same_hash(current.as_deref(), entry.original_sha256.as_deref())
                    && self.find_original_backup(game, entry)?.is_none()
                {
                    // A permissions-only install was interrupted before moving the original.
                    if !self.complete_restore(game, journal, position)? {
                        conflicts.push(journal.entries[position].relative_path.clone());
                    }
                    continue;
                }
                let entry = &mut journal.entries[position];
                entry.installed_sha256 = entry.pending_sha256.take();
            } else if (entry.installed_sha256.is_some()
                && same_hash(current.as_deref(), entry.installed_sha256.as_deref()))
                || (entry.installed_sha256.is_none()
                    && same_hash(current.as_deref(), entry.original_sha256.as_deref()))
            {
                if entry.installed_sha256.is_none() {
                    if !self.complete_restore(game, journal, position)? {
                        conflicts.push(journal.entries[position].relative_path.clone());
                    }
                    continue;
                }
                journal.entries[position].pending_sha256 = None;
            } else if current.is_none()
                && entry.installed_sha256.is_none()
                && entry.original_existed
            {
                if self.recover_missing_target(game, journal, position)? {
                    continue;
                }
                conflicts.push(journal.entries[position].relative_path.clone());
                continue;
            } else if overwrite_modified
                && (!entry.original_existed || self.find_original_backup(game, entry)?.is_some())
            {
                if entry.installed_sha256.is_none() {
                    // Keep the only recorded payload until restore_selected finishes rollback.
                    continue;
                }
                journal.entries[position].pending_sha256 = None;
            } else {
                conflicts.push(entry.relative_path.clone());
                continue;
            }
            self.save_journal(game, journal)?;
        }
        Ok(conflicts)
    }

    fn recover_missing_target(
        &self,
        game: &Path,
        journal: &mut InstallationJournal,
        position: usize,
    ) -> Result<bool, CoreError> {
        let Some(source) = self.find_original_backup(game, &journal.entries[position])? else {
            return Ok(false);
        };
        let mut reserved = journal.reserved_paths();
        let (backup, _) =
            self.record_original_backup(game, journal, position, &mut reserved, &source)?;
        let entry = &journal.entries[position];
        self.restore_original(
            &safe_path(game, &backup)?,
            &safe_path(game, &entry.relative_path)?,
            entry,
            false,
            None,
        )?;
        self.complete_restore(game, journal, position)
    }

    fn find_original_backup(
        &self,
        game: &Path,
        entry: &InstallationEntry,
    ) -> Result<Option<PathBuf>, CoreError> {
        if !entry.original_existed {
            return Ok(None);
        }
        let Some(expected) = &entry.original_sha256 else {
            return Ok(None);
        };
        if let Some(relative) = &entry.backup_relative_path {
            let path = safe_path(game, relative)?;
            if same_hash(hash_if_present(&path)?.as_deref(), Some(expected)) {
                return Ok(Some(path));
            }
        }
        let target = safe_path(game, &entry.relative_path)?;
        let parent = target
            .parent()
            .ok_or_else(|| invalid("原始资源路径无父目录。"))?;
        if parent.is_dir() {
            let prefix = target
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase()
                + ".";
            let mut candidates: Vec<_> = fs::read_dir(parent)?.collect::<Result<Vec<_>, _>>()?;
            candidates.sort_by_key(|entry| entry.file_name());
            for candidate in candidates {
                let name = candidate.file_name().to_string_lossy().to_lowercase();
                if name.starts_with(&prefix) && name.ends_with(BACKUP_SUFFIX) {
                    check_path(&candidate.path())?;
                    if same_hash(
                        hash_if_present(&candidate.path())?.as_deref(),
                        Some(expected),
                    ) {
                        return Ok(Some(candidate.path()));
                    }
                }
            }
        }
        Ok(None)
    }

    fn ensure_original_backup(
        &self,
        game: &Path,
        journal: &mut InstallationJournal,
        position: usize,
        reserved: &mut HashSet<String>,
    ) -> Result<(String, bool), CoreError> {
        let entry = &journal.entries[position];
        let source = self
            .find_original_backup(game, entry)?
            .ok_or_else(|| missing_original(entry))?;
        self.record_original_backup(game, journal, position, reserved, &source)
    }

    fn record_original_backup(
        &self,
        game: &Path,
        journal: &mut InstallationJournal,
        position: usize,
        reserved: &mut HashSet<String>,
        source: &Path,
    ) -> Result<(String, bool), CoreError> {
        let entry = &journal.entries[position];
        let recorded = entry
            .backup_relative_path
            .as_ref()
            .ok_or_else(|| invalid("原始文件缺少备份位置。"))?;
        if same_path(source, &safe_path(game, recorded)?) {
            return Ok((recorded.clone(), false));
        }
        let relative = source
            .strip_prefix(game)
            .map_err(|_| invalid("原始备份必须位于游戏目录内。"))?
            .to_string_lossy()
            .replace('\\', "/");
        if reserved.contains(&relative.to_lowercase()) {
            return Err(invalid(format!("原始备份已被其他文件占用：{relative}")));
        }
        journal.entries[position].backup_relative_path = Some(relative.clone());
        reserved.insert(relative.to_lowercase());
        self.save_journal(game, journal)?;
        Ok((relative, true))
    }

    fn complete_restore(
        &self,
        game: &Path,
        journal: &mut InstallationJournal,
        position: usize,
    ) -> Result<bool, CoreError> {
        let entry = &journal.entries[position];
        let target = safe_path(game, &entry.relative_path)?;
        if target.is_file() {
            self.report_file("正在校验恢复结果", &target, &entry.relative_path);
        }
        ensure_hash(&target, entry.original_sha256.as_deref())?;
        if let Some(relative) = &entry.backup_relative_path {
            let backup = safe_path(game, relative)?;
            if backup.is_file() {
                if !same_hash(
                    hash_if_present(&backup)?.as_deref(),
                    entry.original_sha256.as_deref(),
                ) {
                    return Ok(false);
                }
                if cfg!(unix) && entry.installed_sha256.is_none() && entry.pending_sha256.is_some()
                {
                    // Interrupted before moving the current original into its backup.
                    // The target still carries the metadata recorded for this install.
                    ensure_hash(&target, entry.original_sha256.as_deref())?;
                    remove_file(&backup)?;
                } else {
                    self.restore_original(&backup, &target, entry, false, None)?;
                }
            }
        }
        if entry.original_existed {
            let metadata = fs::metadata(&target)?;
            let mut times = FileTimes::new();
            let mut changed = false;
            if let Some(modified) = entry.original_last_write_time_utc {
                let expected: std::time::SystemTime = modified.into();
                if metadata.modified()? != expected {
                    times = times.set_modified(expected);
                    changed = true;
                }
            }
            #[cfg(any(windows, target_os = "macos"))]
            {
                #[cfg(target_os = "macos")]
                use std::os::darwin::fs::FileTimesExt;
                #[cfg(windows)]
                use std::os::windows::fs::FileTimesExt;
                if let Some(created) = entry.original_creation_time_utc {
                    let expected: std::time::SystemTime = created.into();
                    if metadata.created()? != expected {
                        times = times.set_created(expected);
                        changed = true;
                    }
                }
            }
            if changed {
                if metadata.permissions().readonly() {
                    make_writable(&target)?;
                }
                OpenOptions::new()
                    .write(true)
                    .open(&target)?
                    .set_times(times)?;
            }
            if entry.original_read_only {
                let mut permissions = fs::metadata(&target)?.permissions();
                permissions.set_readonly(true);
                fs::set_permissions(&target, permissions)?;
            } else if fs::metadata(&target)?.permissions().readonly() {
                make_writable(&target)?;
            }
        }
        journal.entries.remove(position);
        journal.installed_patch = None;
        self.save_change(game, journal, JournalChange::Removed)?;
        Ok(true)
    }

    fn restore_original(
        &self,
        backup: &Path,
        target: &Path,
        entry: &InstallationEntry,
        overwrite_modified: bool,
        expected_target: Option<&str>,
    ) -> Result<(), CoreError> {
        self.report_file("正在移动备份恢复原版", backup, &entry.relative_path);
        move_original(backup, target, entry, overwrite_modified, expected_target)
    }

    fn record_missing_directories(
        &self,
        game: &Path,
        target: &Path,
        journal: &mut InstallationJournal,
    ) -> Result<(), CoreError> {
        let mut missing = Vec::new();
        let mut parent = target.parent();
        while let Some(directory) = parent.filter(|path| *path != game) {
            if directory.exists() {
                break;
            }
            missing.push(
                directory
                    .strip_prefix(game)
                    .map_err(|_| invalid("补丁目录不属于当前游戏。"))?
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
            parent = directory.parent();
        }
        for directory in missing.into_iter().rev() {
            if !journal
                .created_directories
                .iter()
                .any(|path| same_relative(path, &directory))
            {
                journal.created_directories.push(directory);
            }
        }
        Ok(())
    }

    fn remove_created_directories(
        &self,
        game: &Path,
        journal: &mut InstallationJournal,
    ) -> Result<(), CoreError> {
        if journal.created_directories.is_empty() {
            return Ok(());
        }
        // Remove only directories created by installation, from children to parents.
        let mut directories = journal.created_directories.clone();
        directories.sort_unstable_by_key(|path| std::cmp::Reverse(path.len()));
        for relative in directories {
            self.check_cancelled()?;
            let path = safe_path(game, &relative)?;
            match fs::remove_dir(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => continue,
                Err(error) => return Err(error.into()),
            }
            journal
                .created_directories
                .retain(|directory| !same_relative(directory, &relative));
        }
        self.save_journal(game, journal)
    }
}

fn read_installation_journal(path: &Path) -> Result<InstallationJournal, CoreError> {
    let mut document: Value = read_json(path)?;
    if let Some(entries) = document.get_mut("entries").and_then(Value::as_array_mut) {
        for entry in entries {
            // Older records explicitly stored a null original hash for patch-added files.
            // Missing metadata alone does not establish that a file can be deleted.
            if let Some(entry) = entry.as_object_mut()
                && !entry.contains_key("originalExisted")
                && entry.get("originalSha256").is_some_and(Value::is_null)
                && entry.get("backupRelativePath").is_none_or(Value::is_null)
            {
                entry.insert("originalExisted".into(), Value::Bool(false));
            }
        }
    }
    serde_json::from_value(document).map_err(|error| invalid(format!("安装记录无效：{error}")))
}

/// Reads metadata only; installation additionally checks the payload bytes.
pub fn read_manifest(patch_directory: &Path) -> Result<PatchManifest, CoreError> {
    let path = safe_path(patch_directory, MANIFEST_FILENAME)?;
    if fs::metadata(&path)?.len() > MAX_MANIFEST_BYTES {
        return Err(invalid("补丁清单过大。"));
    }
    let mut manifest: PatchManifest = read_json(&path)?;
    validate_manifest(&mut manifest)?;
    Ok(manifest)
}

/// Hashes game-ready files in `files/`, keeping patch records outside the payload.
pub fn build_manifest(
    patch_directory: &Path,
    originals: &BTreeMap<String, String>,
) -> Result<PatchManifest, CoreError> {
    let root = directory_root(patch_directory)?;
    let payload = directory_root(&safe_path(&root, PAYLOAD_DIRECTORY)?)?;
    let mut paths = Vec::new();
    collect_files(&payload, &payload, &mut paths)?;
    paths.sort();
    let mut manifest = PatchManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        files: Vec::new(),
        mode: BuildMode::Replace,
        required_sources: BTreeMap::new(),
        launch: None,
    };
    let mut original_hashes = HashMap::with_capacity(originals.len());
    for (path, hash) in originals {
        // Legacy inputs may spell the same path twice. The first BTreeMap entry takes precedence.
        original_hashes.entry(relative_path_key(path)).or_insert(hash);
    }
    for relative in paths {
        let source = safe_path(&payload, &relative)?;
        manifest.files.push(PatchFile {
            sha256: hash_file(&source)?,
            #[cfg(unix)]
            unix_execute_bits: Some(fs::metadata(&source)?.permissions().mode() & 0o111),
            #[cfg(not(unix))]
            unix_execute_bits: None,
            expected_original_sha256: original_hashes
                .get(&relative_path_key(&relative))
                .map(|&hash| hash.clone()),
            relative_path: relative,
        });
    }
    validate_manifest(&mut manifest)?;
    write_json(&safe_path(&root, MANIFEST_FILENAME)?, &manifest)?;
    Ok(manifest)
}

/// Removes unchanged source copies from the payload and its install list.
pub(crate) fn remove_unchanged_files(
    patch_directory: &Path,
    manifest: &mut PatchManifest,
) -> Result<(), CoreError> {
    let payload = directory_root(&safe_path(patch_directory, PAYLOAD_DIRECTORY)?)?;
    for file in &manifest.files {
        if same_hash(Some(&file.sha256), file.expected_original_sha256.as_deref()) {
            remove_file(&safe_path(&payload, &file.relative_path)?)?;
            if let Some(launch) = &mut manifest.launch
                && launch.location == LaunchLocation::Patch
                && same_relative(&launch.configuration.executable, &file.relative_path)
            {
                launch.location = LaunchLocation::Game;
            }
        }
    }
    manifest
        .files
        .retain(|file| !same_hash(Some(&file.sha256), file.expected_original_sha256.as_deref()));
    validate_manifest(manifest)
}

fn validate_manifest(manifest: &mut PatchManifest) -> Result<(), CoreError> {
    if let Some(launch) = &manifest.launch {
        launch.configuration.validate_relative()?;
        if launch.location == LaunchLocation::Patch
            && !manifest.files.iter().any(|file| {
                file.relative_path
                    .eq_ignore_ascii_case(&launch.configuration.executable)
            })
        {
            return Err(invalid("补丁启动程序必须包含在补丁文件清单中。"));
        }
    }
    if manifest.schema_version != MANIFEST_SCHEMA_VERSION {
        return Err(invalid("补丁清单版本不支持，请重新生成补丁。"));
    }
    let mut paths = HashSet::new();
    for file in &mut manifest.files {
        file.relative_path = normalize_relative(&file.relative_path)?;
        if file
            .unix_execute_bits
            .is_some_and(|bits| bits & !0o111 != 0)
        {
            return Err(invalid("补丁清单包含无效的执行权限。"));
        }
        validate_hash(&file.sha256)?;
        file.sha256.make_ascii_lowercase();
        if let Some(original) = &file.expected_original_sha256 {
            validate_hash(original)?;
        }
        if !paths.insert(file.relative_path.to_lowercase()) {
            return Err(invalid("补丁清单含重复目标。"));
        }
    }
    for path in &paths {
        let mut parent = Path::new(path).parent();
        while let Some(directory) = parent {
            if paths.contains(&directory.to_string_lossy().into_owned()) {
                return Err(invalid("补丁文件同时被用作目录。"));
            }
            parent = directory.parent();
        }
    }
    if manifest.mode == BuildMode::Overlay && manifest.required_sources.is_empty() {
        return Err(invalid("覆盖包缺少原资源版本信息。"));
    }
    let mut sources = BTreeMap::new();
    let mut source_paths = HashSet::new();
    for (relative, hash) in std::mem::take(&mut manifest.required_sources) {
        let relative = normalize_relative(&relative)?;
        validate_hash(&hash)?;
        let normalized = relative.to_lowercase();
        if !source_paths.insert(normalized.clone()) || paths.contains(&normalized) {
            return Err(invalid("补丁所需原资源重复或与输出路径重叠。"));
        }
        sources.insert(relative, hash.to_ascii_lowercase());
    }
    manifest.required_sources = sources;
    Ok(())
}

fn validate_journal(
    journal: &InstallationJournal,
    game: &Path,
    change: JournalChange,
) -> Result<(), CoreError> {
    if journal.schema_version != JOURNAL_SCHEMA_VERSION {
        return Err(invalid("安装记录版本不支持。"));
    }
    if journal
        .game_directory
        .as_ref()
        .is_some_and(|directory| !same_path(directory, game))
    {
        return Err(invalid(
            "安装记录属于另一个游戏目录，请使用对应的项目数据。",
        ));
    }
    let mut paths = HashSet::with_capacity(journal.entries.len());
    let mut backups = HashSet::new();
    for (index, entry) in journal.entries.iter().enumerate() {
        let check_file = match change {
            JournalChange::Full => true,
            JournalChange::File(changed) => index == changed,
            JournalChange::Removed => false,
        };
        let relative = normalize_relative(&entry.relative_path)?;
        if check_file {
            check_path(&game.join(&relative))?;
        }
        if !paths.insert(relative.to_lowercase()) {
            return Err(invalid("安装记录含重复目标。"));
        }
        if entry.original_existed {
            let original = entry
                .original_sha256
                .as_ref()
                .ok_or_else(|| invalid("原始文件缺少哈希，不能按新增文件处理。"))?;
            validate_hash(original)?;
            let backup = entry
                .backup_relative_path
                .as_ref()
                .ok_or_else(|| invalid("原始文件没有备份位置。"))?;
            let backup = normalize_relative(backup)?;
            if check_file {
                check_path(&game.join(&backup))?;
            }
            let backup = backup.to_lowercase();
            if !backup.starts_with(&(relative.to_lowercase() + "."))
                || !backup.ends_with(BACKUP_SUFFIX)
                || !backups.insert(backup)
            {
                return Err(invalid("原始备份位置无效。"));
            }
        } else if entry.original_sha256.is_some() || entry.backup_relative_path.is_some() {
            return Err(invalid("新增文件不能有原始备份。"));
        }
        if let Some(hash) = &entry.installed_sha256 {
            validate_hash(hash)?;
        }
        if let Some(hash) = &entry.pending_sha256 {
            validate_hash(hash)?;
        }
        if (entry.installed_sha256.is_none() && entry.pending_sha256.is_none())
            || (entry.restoring
                && (entry.installed_sha256.is_none() || entry.pending_sha256.is_some()))
        {
            return Err(invalid("安装记录的待完成操作无效。"));
        }
    }
    if !paths.is_disjoint(&backups) {
        return Err(invalid("安装记录会覆盖原始备份。"));
    }
    let mut directories = HashSet::new();
    for directory in &journal.created_directories {
        let directory = normalize_relative(directory)?;
        // Any new directories are ancestors of the file checked above. Cleanup
        // checks each path again immediately before trying to remove it.
        if matches!(change, JournalChange::Full) {
            check_path(&game.join(&directory))?;
        }
        let key = directory.to_lowercase();
        if !directories.insert(key.clone()) || paths.contains(&key) || backups.contains(&key) {
            return Err(invalid("安装记录的新增目录无效。"));
        }
    }
    Ok(())
}

/// Rejects Windows aliases and traversal consistently on every supported host.
pub(crate) fn normalize_relative(relative: &str) -> Result<String, CoreError> {
    let relative = relative.replace('\\', "/");
    if relative.is_empty() || relative.starts_with('/') {
        return Err(invalid("文件路径必须为非空相对路径。"));
    }
    for part in relative.split('/') {
        if part.is_empty()
            || matches!(part, "." | "..")
            || part.ends_with([' ', '.'])
            || part
                .chars()
                .any(|character| character.is_control() || "<>:\"|?*".contains(character))
        {
            return Err(invalid(format!("不安全的相对路径：{relative}")));
        }
        if gamel10n_translation::files::is_windows_reserved_name(part) {
            return Err(invalid("路径包含保留文件名。"));
        }
    }
    Ok(relative)
}

pub(crate) fn safe_path(root: &Path, relative: &str) -> Result<PathBuf, CoreError> {
    let relative = normalize_relative(relative)?;
    let root = std::path::absolute(root)?;
    let path = root.join(relative);
    check_path(&path)?;
    Ok(path)
}

/// Every existing ancestor is checked so junctions cannot redirect a mutation or recursive deletion.
pub(crate) fn check_path(path: &Path) -> Result<(), CoreError> {
    let absolute = std::path::absolute(path)?;
    for component in absolute.components() {
        if matches!(component, Component::ParentDir) {
            return Err(invalid("绝对路径包含上级目录。"));
        }
    }
    for ancestor in absolute.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(metadata) => {
                let linked = metadata.file_type().is_symlink();
                #[cfg(windows)]
                let linked = {
                    use std::os::windows::fs::MetadataExt;
                    linked || metadata.file_attributes() & crate::WIN32_FILE_ATTRIBUTE_REPARSE_POINT != 0
                };
                if linked {
                    return Err(invalid(format!(
                        "路径不允许符号链接或重解析点：{}",
                        ancestor.display()
                    )));
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn directory_root(path: &Path) -> Result<PathBuf, CoreError> {
    let path = std::path::absolute(path)?;
    check_path(&path)?;
    if !path.is_dir() {
        return Err(invalid(format!("目录不存在：{}", path.display())));
    }
    Ok(path)
}

fn hash_if_present(path: &Path) -> Result<Option<String>, CoreError> {
    check_path(path)?;
    if path.is_dir() {
        return Err(invalid(format!("文件路径被目录占用：{}", path.display())));
    }
    match fs::metadata(path) {
        Ok(_) => Ok(Some(hash_file(path)?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn ensure_hash(path: &Path, expected: Option<&str>) -> Result<(), CoreError> {
    if same_hash(hash_if_present(path)?.as_deref(), expected) {
        Ok(())
    } else {
        Err(invalid(format!(
            "文件校验不一致，已保留当前内容：{}",
            path.display()
        )))
    }
}

fn validate_hash(hash: &str) -> Result<(), CoreError> {
    if hash.len() == SHA256_HEX_LEN && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(invalid("SHA-256 必须为 64 位十六进制字符串。"))
    }
}

fn same_hash(left: Option<&str>, right: Option<&str>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => left.eq_ignore_ascii_case(right),
        _ => false,
    }
}
pub(crate) fn relative_path_key(path: &str) -> String {
    let mut key = path.replace('\\', "/");
    key.make_ascii_lowercase();
    key
}

fn same_relative(left: &str, right: &str) -> bool {
    left.len() == right.len()
        && left.bytes().zip(right.bytes()).all(|(a, b)| {
            a.eq_ignore_ascii_case(&b) || matches!((a, b), (b'/', b'\\') | (b'\\', b'/'))
        })
}

fn same_path(left: &Path, right: &Path) -> bool {
    if cfg!(windows) {
        same_relative(
            left.to_string_lossy().trim_end_matches(['/', '\\']),
            right.to_string_lossy().trim_end_matches(['/', '\\']),
        )
    } else {
        left == right
    }
}
fn paths_overlap(left: &Path, right: &Path) -> bool {
    let key = |path: &Path| {
        let value = path
            .to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_owned();
        if cfg!(windows) {
            value.to_lowercase()
        } else {
            value
        }
    };
    let left = key(left);
    let right = key(right);
    left == right || left.starts_with(&(right.clone() + "/")) || right.starts_with(&(left + "/"))
}
fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::InvalidData(message.into())
}
fn missing_original(entry: &InstallationEntry) -> CoreError {
    invalid(format!(
        "无法找到可用的原始备份：{}。游戏目录中的备份缺失或校验未通过；请恢复游戏原文件后重试。已保存的译文仍可继续使用。",
        entry.relative_path
    ))
}

fn choose_backup(
    game: &Path,
    relative: &str,
    reserved: &HashSet<String>,
) -> Result<String, CoreError> {
    let mut candidate = relative.to_owned() + BACKUP_SUFFIX;
    let mut suffix = 0_u32;
    while reserved.contains(&candidate.to_lowercase()) || safe_path(game, &candidate)?.exists() {
        suffix += 1;
        candidate = format!(
            "{relative}.{}.{suffix}{BACKUP_SUFFIX}",
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        );
    }
    Ok(candidate)
}

#[cfg(unix)]
fn unix_install_mode(
    file: &PatchFile,
    payload_mode: u32,
    original: Option<&Path>,
) -> Result<u32, CoreError> {
    let execute_bits = file.unix_execute_bits.unwrap_or(payload_mode & 0o111);
    if let Some(original) = original {
        match fs::metadata(original) {
            Ok(metadata) => {
                let mode = metadata.permissions().mode() & 0o777;
                return Ok(if mode & 0o111 == 0 {
                    mode | execute_bits
                } else {
                    mode
                });
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok((payload_mode & 0o666) | execute_bits)
}

fn atomic_copy(
    source: &Path,
    target: &Path,
    file: &PatchFile,
    expected_current: Option<&str>,
    #[cfg(unix)] original: Option<&Path>,
) -> Result<(), CoreError> {
    check_path(source)?;
    check_path(target)?;
    let parent = target.parent().ok_or_else(|| invalid("文件没有父目录。"))?;
    fs::create_dir_all(parent)?;
    check_path(target)?;
    let mut temporary = NamedTempFile::new_in(parent)?;
    let mut input = File::open(source)?;
    io::copy(&mut input, temporary.as_file_mut())?;
    #[cfg(unix)]
    {
        let payload_mode = input.metadata()?.permissions().mode();
        let mode = unix_install_mode(file, payload_mode, original)?;
        temporary
            .as_file()
            .set_permissions(fs::Permissions::from_mode(mode))?;
    }
    temporary.flush()?;
    temporary.as_file().sync_all()?;
    ensure_hash(temporary.path(), Some(&file.sha256))?;
    ensure_hash(target, expected_current)?;
    check_path(target)?;
    let original_permissions = if target.is_file() {
        Some(fs::metadata(target)?.permissions())
    } else {
        None
    };
    if original_permissions
        .as_ref()
        .is_some_and(|permissions| permissions.readonly())
    {
        make_writable(target)?;
    }
    if let Err(error) = temporary.persist(target) {
        if let Some(permissions) = original_permissions
            && target.is_file()
        {
            fs::set_permissions(target, permissions)?;
        }
        return Err(error.error.into());
    }
    Ok(())
}

fn move_original(
    backup: &Path,
    target: &Path,
    entry: &InstallationEntry,
    overwrite_modified: bool,
    expected_target: Option<&str>,
) -> Result<(), CoreError> {
    ensure_hash(backup, entry.original_sha256.as_deref())?;
    let current = hash_if_present(target)?;
    let matches_expected = if overwrite_modified {
        same_hash(current.as_deref(), expected_target)
    } else {
        same_hash(current.as_deref(), entry.installed_sha256.as_deref())
    };
    if !matches_expected
        && !same_hash(current.as_deref(), entry.original_sha256.as_deref())
        && current.is_some()
    {
        return Err(invalid("恢复目标已被其他程序修改。"));
    }
    let permissions = if target.is_file() {
        Some(fs::metadata(target)?.permissions())
    } else {
        None
    };
    if permissions
        .as_ref()
        .is_some_and(|permissions| permissions.readonly())
    {
        make_writable(target)?;
    }
    check_path(backup)?;
    check_path(target)?;
    if let Err(error) = fs::rename(backup, target) {
        if let Some(permissions) = permissions
            && target.is_file()
        {
            fs::set_permissions(target, permissions)?;
        }
        return Err(error.into());
    }
    Ok(())
}

fn make_writable(path: &Path) -> Result<(), CoreError> {
    let mut permissions = fs::metadata(path)?.permissions();
    #[cfg(windows)]
    #[expect(
        clippy::permissions_set_readonly_false,
        reason = "This Windows-only branch clears the read-only attribute; Unix sets only the owner's write bit below."
    )]
    permissions.set_readonly(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(permissions.mode() | UNIX_OWNER_WRITE_BIT);
    }
    fs::set_permissions(path, permissions)?;
    Ok(())
}

fn remove_file(path: &Path) -> Result<(), CoreError> {
    check_path(path)?;
    if path.is_file() {
        if fs::metadata(path)?.permissions().readonly() {
            make_writable(path)?;
        }
        fs::remove_file(path)?;
    }
    Ok(())
}

fn collect_files(root: &Path, directory: &Path, output: &mut Vec<String>) -> Result<(), CoreError> {
    check_path(directory)?;
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        check_path(&entry.path())?;
        if entry.file_type()?.is_dir() {
            collect_files(root, &entry.path(), output)?;
        } else if entry.file_type()?.is_file() {
            output.push(
                entry
                    .path()
                    .strip_prefix(root)
                    .map_err(|error| invalid(error.to_string()))?
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
        }
    }
    Ok(())
}

/// Checks processes only for an operation that can change game files.
pub fn ensure_game_closed(game_directory: &Path) -> Result<(), CoreError> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        let root = game_directory
            .to_string_lossy()
            .trim_end_matches(['/', '\\'])
            .to_owned()
            + "\\";
        let output = Command::new("powershell.exe").creation_flags(WIN32_CREATE_NO_WINDOW).args(["-NoProfile", "-NonInteractive", "-Command", "$ErrorActionPreference='Stop'; $root=[Environment]::GetEnvironmentVariable('GAMEL10N_INSTALL_GAME_ROOT'); Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -and $_.ExecutablePath.StartsWith($root,[StringComparison]::OrdinalIgnoreCase) } | Select-Object -ExpandProperty Name"]).env("GAMEL10N_INSTALL_GAME_ROOT", root).stdin(Stdio::null()).output()?;
        if !output.status.success() {
            return Err(invalid("无法检查游戏进程，请确认系统进程查询可用后重试。"));
        }
        let processes = String::from_utf8_lossy(&output.stdout);
        if !processes.trim().is_empty() {
            return Err(invalid(format!(
                "游戏或补丁启动器仍在运行：{}。请关闭后重试。",
                processes.trim()
            )));
        }
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if unix_process::game_running(&game_directory.canonicalize()?)? {
        return Err(invalid("游戏或补丁启动器仍在运行，请关闭后重试。"));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
