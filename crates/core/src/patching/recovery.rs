//! Resolves original files and recovers interrupted patch installation and restoration.

use super::{
    BACKUP_SUFFIX, InstallationEntry, InstallationJournal, JournalChange, PatchInstaller,
    PatchRestoreResult, check_path, directory_root, ensure_hash, hash_if_present, invalid,
    make_writable, missing_original, normalize_relative, remove_file, safe_path, same_hash,
    same_path, same_relative,
};
use crate::CoreError;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, FileTimes, OpenOptions},
    io,
    path::{Path, PathBuf},
};

impl PatchInstaller {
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

    pub(super) fn retire_replaced_runtime_files(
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

    pub(super) fn restore_selected(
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

    pub(super) fn recover_inner(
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

    pub(super) fn find_original_backup(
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

    pub(super) fn ensure_original_backup(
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

    pub(super) fn record_original_backup(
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

    pub(super) fn complete_restore(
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

    pub(super) fn record_missing_directories(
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
