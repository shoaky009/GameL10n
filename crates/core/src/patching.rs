//! Verified patch manifests and recoverable installation with originals kept beside game files.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File, OpenOptions},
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

mod journal;
mod manifest;
mod recovery;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unix_process;

use journal::JournalChange;
pub(crate) use manifest::remove_unchanged_files;
use manifest::validate_manifest;
pub use manifest::{build_manifest, read_manifest};

pub const MANIFEST_FILENAME: &str = "patch-manifest.json";
pub const PAYLOAD_DIRECTORY: &str = "files";
pub const PATCHES_DIR: &str = "patches";
pub const RUNTIME_TEST_FILENAME: &str = "runtime-test.json";
pub const TEST_STATUS_PASSED: &str = "passed";
pub const TEST_STATUS_FAILED: &str = "failed";
pub const TEST_STATUS_NOT_TESTED: &str = "not-tested";
pub(crate) const BACKUP_SUFFIX: &str = ".bak";

const RUNTIME_TEST_SCHEMA_VERSION: u32 = 1;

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

impl PatchInstaller {
    pub fn new(project_directory: impl Into<PathBuf>) -> Self {
        Self {
            project_directory: project_directory.into(),
            cancellation: None,
            progress: None,
            launch_fallback: None,
        }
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
            let retired =
                gamel10n_engines::retired_patch_runtime_files(&targets, replaced_originals)?;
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
                    linked
                        || metadata.file_attributes() & crate::WIN32_FILE_ATTRIBUTE_REPARSE_POINT
                            != 0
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
