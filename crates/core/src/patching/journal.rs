//! Loads and validates installation records, including interrupted file operations.

use super::{
    BACKUP_SUFFIX, InstallationJournal, InstalledPatch, PatchInstaller, check_path, invalid,
    normalize_relative, read_manifest, same_hash, same_path, validate_hash,
};
use crate::CoreError;
use gamel10n_translation::files::{read_json, write_json};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
};

const INSTALLATION_JOURNAL_FILENAME: &str = "installation.json";

const JOURNAL_SCHEMA_VERSION: u32 = 1;

// The journal is validated in full on load and final save. Intermediate saves
// still check all record invariants, but only the affected file needs fresh I/O.
pub(super) enum JournalChange {
    Full,
    File(usize),
    Removed,
}

impl InstallationJournal {
    pub(super) fn reserved_paths(&self) -> HashSet<String> {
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

impl PatchInstaller {
    pub fn journal_path(&self) -> PathBuf {
        self.project_directory.join(INSTALLATION_JOURNAL_FILENAME)
    }

    pub fn read_journal(&self, game_directory: &Path) -> Result<InstallationJournal, CoreError> {
        let game = std::path::absolute(game_directory)?;
        self.load_journal(&game)
    }

    pub(super) fn load_journal(&self, game: &Path) -> Result<InstallationJournal, CoreError> {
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

    pub(super) fn save_journal(
        &self,
        game: &Path,
        journal: &InstallationJournal,
    ) -> Result<(), CoreError> {
        self.save_change(game, journal, JournalChange::Full)
    }

    pub(super) fn save_change(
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
