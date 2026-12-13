use super::*;
use std::fs::FileTimes;

struct Fixture {
    _root: tempfile::TempDir,
    game: PathBuf,
    patch: PathBuf,
    payload: PathBuf,
    installer: PatchInstaller,
}
impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        let patch = root.path().join("project/patches/fixture");
        let payload = patch.join(PAYLOAD_DIRECTORY);
        fs::create_dir_all(&game).unwrap();
        fs::create_dir_all(&payload).unwrap();
        let installer = PatchInstaller::new(root.path().join("project"));
        Self {
            _root: root,
            game,
            patch,
            payload,
            installer,
        }
    }
    fn prepare(&self) {
        fs::write(self.game.join("data.bin"), b"original").unwrap();
        fs::write(self.payload.join("data.bin"), b"translated").unwrap();
        build_manifest(
            &self.patch,
            &BTreeMap::from([("data.bin".into(), hash_text("original"))]),
        )
        .unwrap();
    }
    fn entry(&self) -> InstallationEntry {
        InstallationEntry {
            relative_path: "data.bin".into(),
            original_existed: true,
            original_sha256: Some(hash_text("original")),
            original_read_only: false,
            original_creation_time_utc: None,
            original_last_write_time_utc: None,
            backup_relative_path: Some("data.bin.bak".into()),
            installed_sha256: None,
            pending_sha256: Some(hash_text("translated")),
            restoring: false,
            extra: BTreeMap::new(),
        }
    }
    fn save_entry(&self, entry: InstallationEntry) {
        self.installer
            .save_journal(
                &self.game,
                &InstallationJournal {
                    schema_version: 1,
                    game_directory: Some(self.game.clone()),
                    entries: vec![entry],
                    installed_patch: None,
                    created_directories: Vec::new(),
                    extra: BTreeMap::new(),
                },
            )
            .unwrap();
    }
}

#[test]
fn reading_installation_records_does_not_require_the_game_directory() {
    let fixture = Fixture::new();
    fs::remove_dir(&fixture.game).unwrap();
    assert!(
        fixture
            .installer
            .read_journal(&fixture.game)
            .unwrap()
            .entries
            .is_empty()
    );
    let entry = fixture.entry();
    fixture.save_entry(entry.clone());
    let saved = fixture.installer.read_journal(&fixture.game).unwrap();
    assert_eq!(saved.entries[0].relative_path, entry.relative_path);
    assert_eq!(saved.entries[0].original_sha256, entry.original_sha256);
    assert!(!fixture.game.exists());
}

#[test]
fn unchanged_source_copies_are_removed_but_changed_and_new_paths_remain() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.payload.join("Data")).unwrap();
    fs::write(fixture.payload.join("data.bin"), b"modified").unwrap();
    fs::write(fixture.payload.join("Data/unchanged.bin"), b"original").unwrap();
    fs::write(fixture.payload.join("empty.bin"), b"").unwrap();
    fs::write(fixture.payload.join("renamed.bin"), b"original").unwrap();
    let originals = BTreeMap::from([
        ("data.bin".into(), hash_text("original")),
        ("DATA\\UNCHANGED.bin".into(), hash_text("original")),
        ("data/unchanged.bin".into(), hash_text("other")),
        ("empty.bin".into(), hash_text("")),
    ]);
    let mut manifest = build_manifest(&fixture.patch, &originals).unwrap();

    remove_unchanged_files(&fixture.patch, &mut manifest).unwrap();

    assert_eq!(
        manifest
            .files
            .iter()
            .map(|file| file.relative_path.as_str())
            .collect::<Vec<_>>(),
        ["data.bin", "renamed.bin"]
    );
    assert!(!fixture.payload.join("Data/unchanged.bin").exists());
    assert!(!fixture.payload.join("empty.bin").exists());
    assert_eq!(
        fs::read(fixture.payload.join("data.bin")).unwrap(),
        b"modified"
    );
    assert_eq!(
        fs::read(fixture.payload.join("renamed.bin")).unwrap(),
        b"original"
    );
}

#[test]
fn replacement_update_restores_only_required_originals() {
    let fixture = Fixture::new();
    fixture.prepare();
    for path in ["reverted.ks", "unselected.ks"] {
        fs::write(fixture.game.join(path), b"original").unwrap();
        fs::write(fixture.payload.join(path), b"translated").unwrap();
    }
    build_manifest(&fixture.patch, &BTreeMap::new()).unwrap();
    fixture
        .installer
        .install(&fixture.game, &fixture.patch)
        .unwrap();

    for path in ["reverted.ks", "unselected.ks"] {
        fs::remove_file(fixture.payload.join(path)).unwrap();
    }
    fs::write(fixture.payload.join("data.bin"), b"revised").unwrap();
    let mut manifest = build_manifest(&fixture.patch, &BTreeMap::new()).unwrap();
    manifest
        .required_sources
        .insert("reverted.ks".into(), hash_text("original"));
    write_json(&fixture.patch.join(MANIFEST_FILENAME), &manifest).unwrap();

    fs::write(fixture.game.join("reverted.ks"), b"external change").unwrap();
    assert!(
        matches!(fixture.installer.install(&fixture.game, &fixture.patch),
        Err(CoreError::ModifiedInstalledFiles(paths)) if paths == ["reverted.ks"])
    );
    assert_eq!(
        fs::read(fixture.game.join("data.bin")).unwrap(),
        b"translated"
    );
    fixture
        .installer
        .install_overwriting_modified(&fixture.game, &fixture.patch)
        .unwrap();
    assert_eq!(fs::read(fixture.game.join("data.bin")).unwrap(), b"revised");
    assert_eq!(
        fs::read(fixture.game.join("reverted.ks")).unwrap(),
        b"original"
    );
    assert_eq!(
        fs::read(fixture.game.join("unselected.ks")).unwrap(),
        b"translated"
    );
}

#[test]
fn retiring_runtime_files_removes_only_known_patch_additions() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.game.join("original")).unwrap();
    fs::write(fixture.game.join("original/winmm.dll"), b"game DLL").unwrap();
    fs::write(fixture.game.join("manual.dll"), b"old proxy").unwrap();
    fs::create_dir(fixture.payload.join("original")).unwrap();
    for path in ["winmm.dll", "original/winmm.dll", "other.dll"] {
        fs::write(fixture.payload.join(path), b"old proxy").unwrap();
    }
    build_manifest(&fixture.patch, &BTreeMap::new()).unwrap();
    fixture
        .installer
        .install(&fixture.game, &fixture.patch)
        .unwrap();

    let mut journal = fixture.installer.read_journal(&fixture.game).unwrap();
    let retired = ["winmm.dll", "original/winmm.dll", "manual.dll"]
        .into_iter()
        .map(|path| (path.into(), hash_text("old proxy")))
        .collect();
    fixture
        .installer
        .retire_replaced_runtime_files(&fixture.game, &mut journal, &retired)
        .unwrap();
    assert!(!fixture.game.join("winmm.dll").exists());
    for path in ["original/winmm.dll", "manual.dll", "other.dll"] {
        assert_eq!(fs::read(fixture.game.join(path)).unwrap(), b"old proxy");
    }
    let journal = fixture.installer.read_journal(&fixture.game).unwrap();
    assert!(
        journal
            .entries
            .iter()
            .all(|entry| entry.relative_path != "winmm.dll")
    );
}

#[test]
fn bridge_installation_stops_if_the_old_proxy_was_edited() {
    let fixture = Fixture::new();
    let proxy = fixture.game.join("winmm.dll");
    fs::write(&proxy, b"external modification").unwrap();
    let mut entry = fixture.entry();
    entry.relative_path = "winmm.dll".into();
    entry.original_existed = false;
    entry.original_sha256 = None;
    entry.backup_relative_path = None;
    entry.installed_sha256 =
        Some("268f1c4b2fbddd3644cd3705e6bba79448c060ad890c3eb27001e76ac10a5c83".into());
    entry.pending_sha256 = None;
    fixture.save_entry(entry);
    fs::write(fixture.game.join("game.exe"), b"original exe").unwrap();
    for path in [
        "game.exe",
        "GameL10n.GdiBridge.dll",
        "GameL10n.GdiBridge.ini",
        "GameL10n.GdiBridge.LICENSE",
        "sjis_ext.bin",
    ] {
        fs::write(fixture.payload.join(path), b"bridge patch").unwrap();
    }
    build_manifest(
        &fixture.patch,
        &BTreeMap::from([("game.exe".into(), hash_text("original exe"))]),
    )
    .unwrap();

    for result in [
        fixture.installer.install(&fixture.game, &fixture.patch),
        fixture
            .installer
            .install_overwriting_modified(&fixture.game, &fixture.patch),
    ] {
        assert!(
            matches!(result, Err(CoreError::InvalidData(message)) if message.contains("winmm.dll"))
        );
    }
    assert_eq!(fs::read(&proxy).unwrap(), b"external modification");
    assert_eq!(
        fs::read(fixture.game.join("game.exe")).unwrap(),
        b"original exe"
    );
    assert!(!fixture.game.join("GameL10n.GdiBridge.dll").exists());
}

#[test]
fn unchanged_patch_launcher_uses_the_game_executable() {
    let fixture = Fixture::new();
    fixture.prepare();
    fs::write(fixture.payload.join("game.exe"), b"original executable").unwrap();
    let mut manifest = build_manifest(
        &fixture.patch,
        &BTreeMap::from([("game.exe".into(), hash_text("original executable"))]),
    )
    .unwrap();
    manifest.launch = Some(LaunchTarget {
        location: LaunchLocation::Patch,
        configuration: gamel10n_engines::protocol::LaunchConfiguration {
            executable: "game.exe".into(),
            arguments: "--windowed".into(),
            working_directory: ".".into(),
        },
    });

    remove_unchanged_files(&fixture.patch, &mut manifest).unwrap();

    let launch = manifest.launch.unwrap();
    assert_eq!(launch.location, LaunchLocation::Game);
    assert_eq!(launch.configuration.executable, "game.exe");
    assert_eq!(launch.configuration.arguments, "--windowed");
    assert!(!fixture.payload.join("game.exe").exists());
    assert_eq!(manifest.files.len(), 1);
}

#[test]
fn game_files_keep_game_relative_paths_and_exclude_patch_records() {
    let fixture = Fixture::new();
    fixture.prepare();
    fs::create_dir(fixture.payload.join("Data")).unwrap();
    fs::write(fixture.payload.join("Data/scene.bin"), b"translated scene").unwrap();
    fs::write(fixture.patch.join("translation-report.json"), b"report").unwrap();
    fs::write(fixture.patch.join("translation-snapshot.json"), b"snapshot").unwrap();
    fixture
        .installer
        .record_runtime_test(&fixture.patch, "passed", "fixture")
        .unwrap();
    let manifest = build_manifest(&fixture.patch, &BTreeMap::new()).unwrap();
    assert_eq!(manifest.schema_version, 2);
    assert_eq!(
        manifest
            .files
            .iter()
            .map(|file| file.relative_path.as_str())
            .collect::<Vec<_>>(),
        ["Data/scene.bin", "data.bin"]
    );

    let installed = fixture
        .installer
        .install(&fixture.game, &fixture.patch)
        .unwrap();
    assert_eq!(installed.installed_files, 2);
    assert_eq!(
        fs::read(fixture.game.join("data.bin")).unwrap(),
        b"translated"
    );
    assert_eq!(
        fs::read(fixture.game.join("Data/scene.bin")).unwrap(),
        b"translated scene"
    );
    assert_eq!(fs::read_dir(&fixture.game).unwrap().count(), 3);
    assert!(!fixture.game.join(PAYLOAD_DIRECTORY).exists());
    assert!(!fixture.game.join(MANIFEST_FILENAME).exists());
}

#[test]
fn flat_patch_layout_requires_regeneration_without_touching_game_files() {
    let fixture = Fixture::new();
    fixture.prepare();
    let mut manifest = read_manifest(&fixture.patch).unwrap();
    manifest.schema_version = 1;
    fs::rename(
        fixture.payload.join("data.bin"),
        fixture.patch.join("data.bin"),
    )
    .unwrap();
    write_json(&fixture.patch.join(MANIFEST_FILENAME), &manifest).unwrap();

    let error = fixture
        .installer
        .install(&fixture.game, &fixture.patch)
        .unwrap_err();
    assert!(error.to_string().contains("请重新生成补丁"));
    assert_eq!(
        fs::read(fixture.game.join("data.bin")).unwrap(),
        b"original"
    );
    assert!(!fixture.game.join("data.bin.bak").exists());
    assert!(!fixture.installer.journal_path().exists());
}

#[test]
fn install_and_restore_preserve_dates_consume_backups_and_remove_added_files() {
    let fixture = Fixture::new();
    fixture.prepare();
    fs::write(fixture.game.join("unchanged.bin"), b"same").unwrap();
    fs::write(fixture.payload.join("unchanged.bin"), b"same").unwrap();
    fs::write(fixture.payload.join("added.bin"), b"new").unwrap();
    let modified = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
    OpenOptions::new()
        .write(true)
        .open(fixture.game.join("data.bin"))
        .unwrap()
        .set_times(FileTimes::new().set_modified(modified))
        .unwrap();
    let created = fs::metadata(fixture.game.join("data.bin"))
        .unwrap()
        .created()
        .ok();
    build_manifest(&fixture.patch, &BTreeMap::new()).unwrap();
    let installed = fixture
        .installer
        .install(&fixture.game, &fixture.patch)
        .unwrap();
    assert_eq!(
        (
            installed.installed_files,
            installed.unchanged_files,
            installed.backup_files.len()
        ),
        (2, 1, 1)
    );
    let again = fixture
        .installer
        .install(&fixture.game, &fixture.patch)
        .unwrap();
    assert_eq!((again.installed_files, again.unchanged_files), (0, 3));
    let restored = fixture.installer.restore(&fixture.game).unwrap();
    assert_eq!(
        (
            restored.restored_files,
            restored.removed_files,
            restored.conflicts.len()
        ),
        (1, 1, 0)
    );
    assert_eq!(
        fs::read(fixture.game.join("data.bin")).unwrap(),
        b"original"
    );
    assert_eq!(
        fs::metadata(fixture.game.join("data.bin"))
            .unwrap()
            .modified()
            .unwrap(),
        modified
    );
    assert_eq!(
        fs::metadata(fixture.game.join("data.bin"))
            .unwrap()
            .created()
            .ok(),
        created
    );
    assert!(!fixture.game.join("data.bin.bak").exists());
    assert!(!fixture.game.join("unchanged.bin.bak").exists());
    assert!(!fixture.game.join("added.bin").exists());
    assert!(
        fixture
            .installer
            .read_journal(&fixture.game)
            .unwrap()
            .entries
            .is_empty()
    );
}

#[test]
fn updating_added_files_keeps_their_origin_and_restores_a_clean_game_directory() {
    let fixture = Fixture::new();
    fixture.prepare();
    fs::create_dir(fixture.game.join("existing-empty")).unwrap();
    fs::create_dir_all(fixture.payload.join("patch-data/fonts")).unwrap();
    fs::write(fixture.payload.join("patch-data/fonts/added.bin"), b"first").unwrap();
    build_manifest(&fixture.patch, &BTreeMap::new()).unwrap();
    fixture
        .installer
        .install(&fixture.game, &fixture.patch)
        .unwrap();

    fs::write(
        fixture.payload.join("patch-data/fonts/added.bin"),
        b"updated",
    )
    .unwrap();
    fs::create_dir(fixture.payload.join("existing-empty")).unwrap();
    fs::write(fixture.payload.join("existing-empty/added.bin"), b"new").unwrap();
    build_manifest(&fixture.patch, &BTreeMap::new()).unwrap();
    let installer = PatchInstaller::new(fixture.installer.project_directory.clone());
    let updated = installer.install(&fixture.game, &fixture.patch).unwrap();
    assert!(updated.backup_files.is_empty());
    let journal: Value = read_json(&installer.journal_path()).unwrap();
    let added = journal["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["relativePath"] == "patch-data/fonts/added.bin")
        .unwrap();
    assert_eq!(added["originalExisted"], false);
    assert!(added["originalSha256"].is_null());
    assert!(added["backupRelativePath"].is_null());

    let restored = installer.restore(&fixture.game).unwrap();
    assert!(restored.conflicts.is_empty());
    assert_eq!((restored.restored_files, restored.removed_files), (1, 2));
    assert_eq!(
        fs::read(fixture.game.join("data.bin")).unwrap(),
        b"original"
    );
    assert!(!fixture.game.join("data.bin.bak").exists());
    assert!(!fixture.game.join("patch-data").exists());
    assert!(fixture.game.join("existing-empty").is_dir());
    assert_eq!(fs::read_dir(&fixture.game).unwrap().count(), 2);
}

#[test]
fn missing_targets_ignore_build_baselines_and_remain_added_across_reinstalls() {
    let fixture = Fixture::new();
    fs::write(fixture.payload.join("font.otf"), b"font patch").unwrap();
    let originals = BTreeMap::from([("font.otf".into(), hash_text("previous source"))]);
    build_manifest(&fixture.patch, &originals).unwrap();

    for _ in 0..2 {
        let installed = fixture
            .installer
            .install(&fixture.game, &fixture.patch)
            .unwrap();
        assert_eq!(installed.installed_files, 1);
        assert!(installed.backup_files.is_empty());
        assert!(
            !fixture
                .installer
                .read_journal(&fixture.game)
                .unwrap()
                .entries[0]
                .original_existed
        );
        assert_eq!(
            fixture
                .installer
                .install(&fixture.game, &fixture.patch)
                .unwrap()
                .unchanged_files,
            1
        );
        fs::remove_file(fixture.game.join("font.otf")).unwrap();
    }
    fixture
        .installer
        .install(&fixture.game, &fixture.patch)
        .unwrap();
    fs::write(fixture.payload.join("font.otf"), b"updated font").unwrap();
    build_manifest(&fixture.patch, &originals).unwrap();
    let updated = fixture
        .installer
        .install(&fixture.game, &fixture.patch)
        .unwrap();
    assert!(updated.backup_files.is_empty());
    assert_eq!(
        fs::read(fixture.game.join("font.otf")).unwrap(),
        b"updated font"
    );

    let restored = fixture.installer.restore(&fixture.game).unwrap();
    assert!(restored.conflicts.is_empty());
    assert_eq!(restored.removed_files, 1);
    assert_eq!(fs::read_dir(&fixture.game).unwrap().count(), 0);
}

#[test]
fn missing_installed_targets_can_be_replaced_without_losing_original_backup_records() {
    for keep_backup in [false, true] {
        let fixture = Fixture::new();
        fixture.prepare();
        fixture
            .installer
            .install(&fixture.game, &fixture.patch)
            .unwrap();
        fs::remove_file(fixture.game.join("data.bin")).unwrap();
        if !keep_backup {
            fs::remove_file(fixture.game.join("data.bin.bak")).unwrap();
        }
        let installed = fixture
            .installer
            .install(&fixture.game, &fixture.patch)
            .unwrap();
        assert_eq!(installed.installed_files, 1);
        assert!(installed.backup_files.is_empty());
        let journal = fixture.installer.read_journal(&fixture.game).unwrap();
        assert!(journal.entries[0].original_existed);
        assert_eq!(
            journal.entries[0].original_sha256,
            Some(hash_text("original"))
        );
        assert_eq!(
            fs::read(fixture.game.join("data.bin")).unwrap(),
            b"translated"
        );

        if keep_backup {
            let restored = fixture.installer.restore(&fixture.game).unwrap();
            assert!(restored.conflicts.is_empty());
            assert_eq!(
                fs::read(fixture.game.join("data.bin")).unwrap(),
                b"original"
            );
        } else {
            assert!(fixture.installer.restore(&fixture.game).is_err());
            assert_eq!(
                fs::read(fixture.game.join("data.bin")).unwrap(),
                b"translated"
            );
        }
    }
}

#[test]
fn interrupted_added_file_updates_and_removals_resume_without_backups() {
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.payload.join("patch-data/fonts")).unwrap();
    fs::write(fixture.payload.join("patch-data/fonts/added.bin"), b"new").unwrap();
    build_manifest(&fixture.patch, &BTreeMap::new()).unwrap();
    fixture
        .installer
        .install(&fixture.game, &fixture.patch)
        .unwrap();
    fs::write(
        fixture.payload.join("patch-data/fonts/added.bin"),
        b"updated",
    )
    .unwrap();
    build_manifest(&fixture.patch, &BTreeMap::new()).unwrap();
    let mut journal = fixture.installer.read_journal(&fixture.game).unwrap();
    journal.entries[0].pending_sha256 = Some(hash_text("updated"));
    fixture
        .installer
        .save_journal(&fixture.game, &journal)
        .unwrap();
    fs::remove_file(fixture.game.join("patch-data/fonts/added.bin")).unwrap();
    let updated = fixture
        .installer
        .install(&fixture.game, &fixture.patch)
        .unwrap();
    assert!(updated.backup_files.is_empty());
    assert_eq!(
        fs::read(fixture.game.join("patch-data/fonts/added.bin")).unwrap(),
        b"updated"
    );

    let mut journal = fixture.installer.read_journal(&fixture.game).unwrap();
    journal.entries[0].restoring = true;
    fixture
        .installer
        .save_journal(&fixture.game, &journal)
        .unwrap();
    fs::remove_file(fixture.game.join("patch-data/fonts/added.bin")).unwrap();
    fs::write(fixture.game.join("patch-data/user.txt"), b"keep").unwrap();

    let restored = fixture.installer.restore(&fixture.game).unwrap();
    assert!(restored.conflicts.is_empty());
    assert!(!fixture.game.join("patch-data/fonts").exists());
    assert_eq!(
        fs::read(fixture.game.join("patch-data/user.txt")).unwrap(),
        b"keep"
    );
    assert!(
        fixture
            .installer
            .read_journal(&fixture.game)
            .unwrap()
            .entries
            .is_empty()
    );
}

#[test]
fn legacy_null_original_hash_still_identifies_a_patch_added_file() {
    let fixture = Fixture::new();
    fs::write(fixture.game.join("added.bin"), b"new").unwrap();
    write_json(
        &fixture.installer.journal_path(),
        &serde_json::json!({
            "schemaVersion":1,
            "entries":[{
                "relativePath":"added.bin",
                "originalSha256":null,
                "backupRelativePath":null,
                "installedSha256":hash_text("new")
            }]
        }),
    )
    .unwrap();
    let restored = fixture.installer.restore(&fixture.game).unwrap();
    assert!(restored.conflicts.is_empty());
    assert_eq!(restored.removed_files, 1);
    assert_eq!(fs::read_dir(&fixture.game).unwrap().count(), 0);
}

#[test]
fn missing_origin_metadata_does_not_authorize_deleting_an_existing_file() {
    let fixture = Fixture::new();
    fs::write(fixture.game.join("existing.bin"), b"keep").unwrap();
    write_json(
        &fixture.installer.journal_path(),
        &serde_json::json!({
            "schemaVersion":1,
            "entries":[{
                "relativePath":"existing.bin",
                "installedSha256":hash_text("keep")
            }]
        }),
    )
    .unwrap();
    assert!(fixture.installer.restore(&fixture.game).is_err());
    assert_eq!(
        fs::read(fixture.game.join("existing.bin")).unwrap(),
        b"keep"
    );
}

#[test]
fn reinstall_after_game_reset_refreshes_backups_and_restores_the_reinstalled_original() {
    for (keep_backup, relink_backup) in [(false, false), (true, false), (true, true)] {
        let fixture = Fixture::new();
        fixture.prepare();
        fs::write(fixture.payload.join("added.bin"), b"new").unwrap();
        build_manifest(
            &fixture.patch,
            &BTreeMap::from([("data.bin".into(), hash_text("original"))]),
        )
        .unwrap();
        fixture
            .installer
            .install(&fixture.game, &fixture.patch)
            .unwrap();

        // A reinstall replaces patched resources and removes files added by the patch.
        fs::remove_file(fixture.game.join("data.bin")).unwrap();
        fs::remove_file(fixture.game.join("added.bin")).unwrap();
        if !keep_backup {
            fs::remove_file(fixture.game.join("data.bin.bak")).unwrap();
        }
        if relink_backup {
            fs::hard_link(
                fixture.game.join("data.bin.bak"),
                fixture.game.join("data.bin"),
            )
            .unwrap();
        } else {
            fs::write(fixture.game.join("data.bin"), b"original").unwrap();
        }
        let modified = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        OpenOptions::new()
            .write(true)
            .open(fixture.game.join("data.bin"))
            .unwrap()
            .set_times(FileTimes::new().set_modified(modified))
            .unwrap();
        let created = fs::metadata(fixture.game.join("data.bin"))
            .unwrap()
            .created()
            .ok();
        #[cfg(unix)]
        let reinstalled_inode = {
            use std::os::unix::fs::MetadataExt;
            fs::metadata(fixture.game.join("data.bin")).unwrap().ino()
        };

        let result = fixture
            .installer
            .install(&fixture.game, &fixture.patch)
            .unwrap();
        assert_eq!(result.installed_files, 2);
        assert_eq!(result.backup_files.len(), usize::from(!keep_backup));
        assert_eq!(
            fs::read(fixture.game.join("data.bin")).unwrap(),
            b"translated"
        );
        assert_eq!(
            fs::read(fixture.game.join("data.bin.bak")).unwrap(),
            b"original"
        );
        assert_eq!(fs::read_dir(&fixture.game).unwrap().count(), 3);
        assert_eq!(
            fixture
                .installer
                .install(&fixture.game, &fixture.patch)
                .unwrap()
                .unchanged_files,
            2
        );

        let restored = fixture.installer.restore(&fixture.game).unwrap();
        assert!(restored.conflicts.is_empty());
        assert_eq!((restored.restored_files, restored.removed_files), (1, 1));
        assert_eq!(
            fs::read(fixture.game.join("data.bin")).unwrap(),
            b"original"
        );
        let metadata = fs::metadata(fixture.game.join("data.bin")).unwrap();
        assert_eq!(metadata.modified().unwrap(), modified);
        assert_eq!(metadata.created().ok(), created);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(metadata.ino(), reinstalled_inode);
        }
        assert_eq!(fs::read_dir(&fixture.game).unwrap().count(), 1);
        assert!(
            fixture
                .installer
                .read_journal(&fixture.game)
                .unwrap()
                .entries
                .is_empty()
        );
    }
}

#[cfg(unix)]
#[test]
fn finished_installation_releases_lock_with_outstanding_duplicate_descriptors() {
    let fixture = Fixture::new();
    fixture.prepare();
    let held = fixture.installer.operation_lock(&fixture.game).unwrap();
    // Forked children can retain the same open file descriptions until exec.
    let _copy = held.file.try_clone().unwrap();
    let blocked = fixture
        .installer
        .install(&fixture.game, &fixture.patch)
        .unwrap_err();
    assert!(blocked.to_string().contains("另一个进程正在安装或恢复"));
    drop(held);

    fixture
        .installer
        .install(&fixture.game, &fixture.patch)
        .unwrap();
    fixture.installer.restore(&fixture.game).unwrap();
    assert_eq!(
        fs::read(fixture.game.join("data.bin")).unwrap(),
        b"original"
    );
}

#[test]
fn invalid_payload_does_not_change_game_or_create_backups() {
    let fixture = Fixture::new();
    fixture.prepare();
    fs::write(fixture.payload.join("data.bin"), b"tampered").unwrap();
    assert!(
        fixture
            .installer
            .install(&fixture.game, &fixture.patch)
            .is_err()
    );
    assert_eq!(
        fs::read(fixture.game.join("data.bin")).unwrap(),
        b"original"
    );
    assert!(!fixture.game.join("data.bin.bak").exists());
    assert!(!fixture.installer.journal_path().exists());
}

#[test]
fn replacement_installs_back_up_current_bytes_instead_of_requiring_build_baseline() {
    let fixture = Fixture::new();
    fixture.prepare();
    fs::write(fixture.game.join("data.bin"), b"game update").unwrap();

    let installed = fixture
        .installer
        .install(&fixture.game, &fixture.patch)
        .unwrap();
    assert_eq!(installed.installed_files, 1);
    assert_eq!(installed.backup_files, ["data.bin.bak"]);
    assert_eq!(
        fs::read(fixture.game.join("data.bin")).unwrap(),
        b"translated"
    );
    assert_eq!(
        fs::read(fixture.game.join("data.bin.bak")).unwrap(),
        b"game update"
    );
    assert_eq!(
        fixture
            .installer
            .read_journal(&fixture.game)
            .unwrap()
            .entries[0]
            .original_sha256,
        Some(hash_text("game update"))
    );

    fs::write(fixture.payload.join("data.bin"), b"updated translation").unwrap();
    build_manifest(
        &fixture.patch,
        &BTreeMap::from([("data.bin".into(), hash_text("another source version"))]),
    )
    .unwrap();
    let updated = fixture
        .installer
        .install(&fixture.game, &fixture.patch)
        .unwrap();
    assert_eq!(updated.installed_files, 1);
    assert!(updated.backup_files.is_empty());
    assert_eq!(
        fs::read(fixture.game.join("data.bin")).unwrap(),
        b"updated translation"
    );

    let restored = fixture.installer.restore(&fixture.game).unwrap();
    assert!(restored.conflicts.is_empty());
    assert_eq!(restored.restored_files, 1);
    assert_eq!(
        fs::read(fixture.game.join("data.bin")).unwrap(),
        b"game update"
    );
    assert!(!fixture.game.join("data.bin.bak").exists());
}

#[cfg(unix)]
#[test]
fn interrupted_reinstall_before_backup_move_keeps_the_live_original() {
    use std::os::unix::fs::MetadataExt;

    let fixture = Fixture::new();
    fixture.prepare();
    let target = fixture.game.join("data.bin");
    let backup = fixture.game.join("data.bin.bak");
    fs::copy(&target, &backup).unwrap();
    let inode = fs::metadata(&target).unwrap().ino();
    fixture.save_entry(fixture.entry());

    assert!(fixture.installer.recover(&fixture.game).unwrap().is_empty());
    assert_eq!(fs::metadata(&target).unwrap().ino(), inode);
    assert_eq!(fs::read(target).unwrap(), b"original");
    assert!(!backup.exists());
}

#[test]
fn recovery_rolls_back_interruption_after_original_was_moved() {
    let fixture = Fixture::new();
    fixture.prepare();
    fixture.save_entry(fixture.entry());
    fs::rename(
        fixture.game.join("data.bin"),
        fixture.game.join("data.bin.bak"),
    )
    .unwrap();
    assert!(fixture.installer.recover(&fixture.game).unwrap().is_empty());
    assert_eq!(
        fs::read(fixture.game.join("data.bin")).unwrap(),
        b"original"
    );
    assert!(!fixture.game.join("data.bin.bak").exists());
    assert!(
        fixture
            .installer
            .read_journal(&fixture.game)
            .unwrap()
            .entries
            .is_empty()
    );
    assert_eq!(
        fixture
            .installer
            .install(&fixture.game, &fixture.patch)
            .unwrap()
            .installed_files,
        1
    );
}

#[test]
fn retry_commits_pending_payload_and_restore_finishes_already_moved_backup() {
    let fixture = Fixture::new();
    fixture.prepare();
    fixture.save_entry(fixture.entry());
    fs::rename(
        fixture.game.join("data.bin"),
        fixture.game.join("data.bin.bak"),
    )
    .unwrap();
    fs::copy(
        fixture.payload.join("data.bin"),
        fixture.game.join("data.bin"),
    )
    .unwrap();
    assert_eq!(
        fixture
            .installer
            .install(&fixture.game, &fixture.patch)
            .unwrap()
            .unchanged_files,
        1
    );
    let mut journal = fixture.installer.read_journal(&fixture.game).unwrap();
    journal.entries[0].restoring = true;
    fixture
        .installer
        .save_journal(&fixture.game, &journal)
        .unwrap();
    fs::rename(
        fixture.game.join("data.bin.bak"),
        fixture.game.join("data.bin"),
    )
    .unwrap();
    assert!(fixture.installer.recover(&fixture.game).unwrap().is_empty());
    assert!(
        fixture
            .installer
            .read_journal(&fixture.game)
            .unwrap()
            .entries
            .is_empty()
    );
}

#[test]
fn install_preserves_an_external_edit_made_after_the_initial_check() {
    let fixture = Fixture::new();
    fixture.prepare();
    fixture
        .installer
        .install(&fixture.game, &fixture.patch)
        .unwrap();
    fs::write(fixture.payload.join("data.bin"), b"translated v2").unwrap();
    for name in ["next.bin", "tail.bin"] {
        fs::write(fixture.game.join(name), b"unchanged").unwrap();
        fs::write(fixture.payload.join(name), b"unchanged").unwrap();
    }
    build_manifest(&fixture.patch, &BTreeMap::new()).unwrap();
    let journal = fs::read(fixture.installer.journal_path()).unwrap();
    let target = fixture.game.join("data.bin");

    // Once next.bin is being checked, data.bin has been hashed. The single
    // buffered slot can hold tail.bin but cannot also admit the first write.
    let (progress, mut messages) = FileProgress::channel(1);
    let installer = fixture.installer.clone().with_progress(progress);
    let result = std::thread::scope(|scope| {
        let game = &fixture.game;
        let patch = &fixture.patch;
        let worker = scope.spawn(move || installer.install(game, patch));
        while let Some(message) = messages.blocking_recv() {
            if message.starts_with("正在校验游戏文件：next.bin") {
                fs::write(&target, b"game saved settings").unwrap();
                break;
            }
        }
        drop(messages);
        worker.join().unwrap()
    });
    assert!(matches!(
        result,
        Err(CoreError::ModifiedInstalledFiles(paths)) if paths == ["data.bin"]
    ));
    assert_eq!(fs::read(target).unwrap(), b"game saved settings");
    assert_eq!(
        fs::read(fixture.game.join("data.bin.bak")).unwrap(),
        b"original"
    );
    assert_eq!(fs::read(fixture.installer.journal_path()).unwrap(), journal);
}

#[test]
fn install_and_restore_keep_external_changes_and_report_conflict() {
    let fixture = Fixture::new();
    fixture.prepare();
    fixture
        .installer
        .install(&fixture.game, &fixture.patch)
        .unwrap();
    fs::write(fixture.game.join("data.bin"), b"external change").unwrap();
    let journal = fs::read(fixture.installer.journal_path()).unwrap();
    assert!(
        fixture
            .installer
            .install(&fixture.game, &fixture.patch)
            .unwrap_err()
            .to_string()
            .contains("已安装文件被其他程序修改")
    );
    assert_eq!(fs::read(fixture.installer.journal_path()).unwrap(), journal);
    assert_eq!(
        fixture.installer.restore(&fixture.game).unwrap().conflicts,
        ["data.bin"]
    );
    assert_eq!(
        fs::read(fixture.game.join("data.bin")).unwrap(),
        b"external change"
    );
    assert_eq!(
        fs::read(fixture.game.join("data.bin.bak")).unwrap(),
        b"original"
    );
}

#[test]
fn overwrite_confirmed_restore_and_install_preserve_verified_original_backup() {
    let fixture = Fixture::new();
    fixture.prepare();
    fixture
        .installer
        .install(&fixture.game, &fixture.patch)
        .unwrap();
    // Simulate a game saving runtime settings into a patched config file.
    fs::write(fixture.game.join("data.bin"), b"game saved settings").unwrap();

    // Default install returns typed ModifiedInstalledFiles; confirmed overwrite installs v2
    // while keeping the original .bak untouched.
    fs::write(fixture.payload.join("data.bin"), b"translated v2").unwrap();
    build_manifest(
        &fixture.patch,
        &BTreeMap::from([("data.bin".into(), hash_text("original"))]),
    )
    .unwrap();
    assert!(matches!(
        fixture.installer.install(&fixture.game, &fixture.patch),
        Err(CoreError::ModifiedInstalledFiles(ref paths)) if paths == &["data.bin"]
    ));
    let installed = fixture
        .installer
        .install_overwriting_modified(&fixture.game, &fixture.patch)
        .unwrap();
    assert_eq!(installed.installed_files, 1);
    assert_eq!(
        fs::read(fixture.game.join("data.bin")).unwrap(),
        b"translated v2"
    );
    assert_eq!(
        fs::read(fixture.game.join("data.bin.bak")).unwrap(),
        b"original"
    );

    // Simulate the game saving settings again, then confirm overwrite-restore.
    fs::write(fixture.game.join("data.bin"), b"game saved settings 2").unwrap();
    assert_eq!(
        fixture.installer.restore(&fixture.game).unwrap().conflicts,
        ["data.bin"]
    );
    let restored = fixture
        .installer
        .restore_overwriting_modified(&fixture.game)
        .unwrap();
    assert!(restored.conflicts.is_empty());
    assert_eq!(restored.restored_files, 1);
    assert_eq!(
        fs::read(fixture.game.join("data.bin")).unwrap(),
        b"original"
    );
    assert!(!fixture.game.join("data.bin.bak").exists());
    let journal = fixture.installer.read_journal(&fixture.game).unwrap();
    assert!(journal.entries.is_empty());
    assert!(!journal.extra.contains_key("launchPending"));
}

#[test]
fn confirmed_restore_can_undo_an_interrupted_first_install_after_an_external_edit() {
    for original_existed in [true, false] {
        let fixture = Fixture::new();
        let target = fixture.game.join("data.bin");
        let backup = fixture.game.join("data.bin.bak");
        let mut entry = fixture.entry();
        if original_existed {
            fs::write(&backup, b"original").unwrap();
        } else {
            entry.original_existed = false;
            entry.original_sha256 = None;
            entry.backup_relative_path = None;
        }
        fixture.save_entry(entry);
        fs::write(&target, b"game saved settings").unwrap();

        let installer = &fixture.installer;
        let declined = installer.restore(&fixture.game).unwrap();
        assert_eq!(declined.conflicts, ["data.bin"]);
        assert_eq!(fs::read(&target).unwrap(), b"game saved settings");
        assert!(
            installer
                .read_journal(&fixture.game)
                .unwrap()
                .operation_pending()
        );

        let restored = installer
            .restore_overwriting_modified(&fixture.game)
            .unwrap();
        assert!(restored.conflicts.is_empty());
        if original_existed {
            assert_eq!(restored.restored_files, 1);
            assert_eq!(fs::read(&target).unwrap(), b"original");
            assert!(!backup.exists());
        } else {
            assert_eq!(restored.removed_files, 1);
            assert!(!target.exists());
        }
        let journal = installer.read_journal(&fixture.game).unwrap();
        assert!(journal.entries.is_empty());
        assert!(!journal.operation_pending());
    }
}

#[test]
fn restore_overwriting_modified_still_rejects_tampered_backup() {
    let fixture = Fixture::new();
    fixture.prepare();
    fixture
        .installer
        .install(&fixture.game, &fixture.patch)
        .unwrap();
    fs::write(fixture.game.join("data.bin"), b"game saved settings").unwrap();
    fs::write(fixture.game.join("data.bin.bak"), b"tampered backup").unwrap();

    let error = fixture
        .installer
        .restore_overwriting_modified(&fixture.game)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("游戏目录中的备份缺失或校验未通过"),
        "{error}"
    );
    assert_eq!(
        fs::read(fixture.game.join("data.bin")).unwrap(),
        b"game saved settings"
    );
}

#[test]
fn original_resolver_reads_backup_when_installed_target_is_missing() {
    let fixture = Fixture::new();
    fixture.prepare();
    fixture
        .installer
        .install(&fixture.game, &fixture.patch)
        .unwrap();
    fs::remove_file(fixture.game.join("data.bin")).unwrap();
    let journal = fs::read(fixture.installer.journal_path()).unwrap();
    let backup = fixture.game.join("data.bin.bak");

    assert_eq!(
        fixture
            .installer
            .resolve_original_file(&fixture.game, "data.bin")
            .unwrap(),
        backup
    );
    assert!(!fixture.game.join("data.bin").exists());
    assert_eq!(fs::read(backup).unwrap(), b"original");
    assert_eq!(fs::read(fixture.installer.journal_path()).unwrap(), journal);
}

#[test]
fn missing_or_changed_backup_does_not_restore_from_working_sources() {
    for changed in [false, true] {
        let fixture = Fixture::new();
        fixture.prepare();
        fixture
            .installer
            .install(&fixture.game, &fixture.patch)
            .unwrap();
        let backup = fixture.game.join("data.bin.bak");
        if changed {
            fs::write(&backup, b"external backup").unwrap();
        } else {
            fs::remove_file(&backup).unwrap();
        }
        let source = fixture
            .installer
            .project_directory
            .join("sources")
            .join("a".repeat(64));
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("data.bin"), b"original").unwrap();
        let journal = fs::read(fixture.installer.journal_path()).unwrap();

        let error = fixture.installer.restore(&fixture.game).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("游戏目录中的备份缺失或校验未通过")
        );
        assert_eq!(
            fs::read(fixture.game.join("data.bin")).unwrap(),
            b"translated"
        );
        assert_eq!(fs::read(source.join("data.bin")).unwrap(), b"original");
        assert_eq!(fs::read(fixture.installer.journal_path()).unwrap(), journal);
        if changed {
            assert_eq!(fs::read(&backup).unwrap(), b"external backup");
        } else {
            assert!(!backup.exists());
        }
    }
}

#[test]
fn restore_uses_a_verified_alternate_backup_in_the_game_directory() {
    let fixture = Fixture::new();
    fixture.prepare();
    let original_metadata = fs::metadata(fixture.game.join("data.bin")).unwrap();
    let original_created = original_metadata.created().ok();
    let original_modified = original_metadata.modified().unwrap();
    fixture
        .installer
        .install(&fixture.game, &fixture.patch)
        .unwrap();
    let backup = fixture.game.join("data.bin.previous.bak");
    fs::rename(fixture.game.join("data.bin.bak"), &backup).unwrap();
    fs::write(fixture.game.join("data.bin.bak"), b"external backup").unwrap();
    assert_eq!(
        fixture
            .installer
            .restore(&fixture.game)
            .unwrap()
            .restored_files,
        1
    );
    assert_eq!(
        fs::read(fixture.game.join("data.bin")).unwrap(),
        b"original"
    );
    assert_eq!(
        fs::read(fixture.game.join("data.bin.bak")).unwrap(),
        b"external backup"
    );
    assert_eq!(fs::read_dir(&fixture.game).unwrap().count(), 2);
    assert!(!backup.exists());
    assert_eq!(
        fs::metadata(fixture.game.join("data.bin"))
            .unwrap()
            .created()
            .ok(),
        original_created
    );
    assert_eq!(
        fs::metadata(fixture.game.join("data.bin"))
            .unwrap()
            .modified()
            .unwrap(),
        original_modified
    );
}

#[test]
fn intermediate_journal_saves_reject_conflicts_and_invalid_unchanged_entries() {
    let f = Fixture::new();
    let mut journal = f.installer.read_journal(&f.game).unwrap();
    journal.entries.push(f.entry());
    f.installer.save_journal(&f.game, &journal).unwrap();
    let saved = fs::read(f.installer.journal_path()).unwrap();
    let mut other = f.entry();
    other.relative_path = "DATA.bin.bak".into();
    other.backup_relative_path = Some("DATA.bin.bak.bak".into());
    journal.entries.push(other);
    let save =
        |journal: &InstallationJournal, change| f.installer.save_change(&f.game, journal, change);
    assert!(save(&journal, JournalChange::File(1)).is_err());
    journal.entries.pop();
    journal.created_directories.push("Data.bin".into());
    assert!(save(&journal, JournalChange::Removed).is_err());
    journal.created_directories.clear();
    journal.entries[0].pending_sha256 = None;
    assert!(save(&journal, JournalChange::Removed).is_err());
    assert_eq!(fs::read(f.installer.journal_path()).unwrap(), saved);
}

#[test]
#[cfg(any(unix, windows))]
fn journal_rechecks_redirected_directories_on_use_and_at_commit() {
    let f = Fixture::new();
    let mut journal = f.installer.read_journal(&f.game).unwrap();
    let mut second = f.entry();
    second.relative_path = "sub/file".into();
    second.backup_relative_path = Some("sub/file.bak".into());
    journal.entries = vec![f.entry(), second];
    journal.created_directories.push("sub".into());
    let sub = f.game.join("sub");
    fs::create_dir(&sub).unwrap();
    f.installer.save_journal(&f.game, &journal).unwrap();
    let outside = f._root.path().join("outside");
    fs::rename(&sub, &outside).unwrap();
    fs::write(outside.join("file"), b"original").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, &sub).unwrap();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let linked = std::process::Command::new("powershell.exe")
            .creation_flags(WIN32_CREATE_NO_WINDOW)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "New-Item -ItemType Junction -Path $env:LINK_DIR -Target $env:TARGET_DIR -ErrorAction Stop | Out-Null",
            ])
            .env("LINK_DIR", &sub)
            .env("TARGET_DIR", &outside)
            .status()
            .unwrap();
        assert!(linked.success());
    }
    f.installer
        .save_change(&f.game, &journal, JournalChange::File(0))
        .unwrap();
    assert!(
        f.installer
            .save_change(&f.game, &journal, JournalChange::File(1))
            .is_err()
    );
    assert!(f.installer.save_journal(&f.game, &journal).is_err());
    assert!(f.installer.read_journal(&f.game).is_err());
    assert!(
        f.installer
            .complete_restore(&f.game, &mut journal, 1)
            .is_err()
    );
    assert_eq!(fs::read(outside.join("file")).unwrap(), b"original");
}

#[test]
fn relative_path_comparison_matches_the_manifest_key() {
    let paths = [
        "Data/台词.rpy",
        r"DATA\台词.RPY",
        "data/台词.rpy/",
        "data//台词.rpy",
        "data/台词.rpy2",
        "data/Ä",
        "data/ä",
    ];
    for left in paths {
        for right in paths {
            assert_eq!(
                same_relative(left, right),
                relative_path_key(left) == relative_path_key(right),
                "{left:?} vs {right:?}"
            );
        }
    }
}

#[test]
fn path_validation_rejects_traversal_aliases_and_case_duplicates() {
    for path in [
        "../outside",
        "a/../../outside",
        "C:/outside",
        "a\\..\\outside",
        "NUL.txt",
        "a. /b",
    ] {
        assert!(normalize_relative(path).is_err(), "{path}");
    }
    let mut manifest = PatchManifest {
        schema_version: 2,
        mode: BuildMode::Replace,
        required_sources: BTreeMap::new(),
        launch: None,
        files: vec![
            PatchFile {
                relative_path: "Data.bin".into(),
                sha256: hash_text("a"),
                unix_execute_bits: None,
                expected_original_sha256: None,
            },
            PatchFile {
                relative_path: "data.bin".into(),
                sha256: hash_text("b"),
                unix_execute_bits: None,
                expected_original_sha256: None,
            },
        ],
    };
    assert!(validate_manifest(&mut manifest).is_err());
}

#[test]
fn runtime_observations_are_recorded_separately_from_structural_manifest() {
    let fixture = Fixture::new();
    fixture.prepare();
    let before = fs::read(fixture.patch.join(MANIFEST_FILENAME)).unwrap();
    fixture
        .installer
        .record_runtime_test(&fixture.patch, "failed", "菜单正常，场景文字乱码")
        .unwrap();
    assert_eq!(
        fixture
            .installer
            .runtime_test(&fixture.patch)
            .unwrap()
            .unwrap()
            .status,
        "failed"
    );
    assert_eq!(
        fs::read(fixture.patch.join(MANIFEST_FILENAME)).unwrap(),
        before
    );
}

#[test]
fn read_only_original_is_restored_with_its_read_only_attribute() {
    let fixture = Fixture::new();
    fixture.prepare();
    let path = fixture.game.join("data.bin");
    let mut permissions = fs::metadata(&path).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&path, permissions).unwrap();
    fixture
        .installer
        .install(&fixture.game, &fixture.patch)
        .unwrap();
    fixture.installer.restore(&fixture.game).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"original");
    assert!(fs::metadata(&path).unwrap().permissions().readonly());
    assert!(!fixture.game.join("data.bin.bak").exists());
    make_writable(&path).unwrap();
}

#[cfg(unix)]
#[test]
fn installation_preserves_new_launcher_and_replaced_game_executable_modes() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    let game = fixture.game.join("game");
    let launcher = fixture.game.join("launch");
    let payload_game = fixture.payload.join("game");
    let payload_launcher = fixture.payload.join("launch");
    fs::write(&game, b"#!/bin/sh\nprintf original").unwrap();
    fs::set_permissions(&game, fs::Permissions::from_mode(0o750)).unwrap();
    fs::write(&payload_game, b"#!/bin/sh\nprintf translated").unwrap();
    fs::set_permissions(&payload_game, fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(&payload_launcher, b"#!/bin/sh\nexec ./game").unwrap();
    fs::set_permissions(&payload_launcher, fs::Permissions::from_mode(0o751)).unwrap();
    build_manifest(&fixture.patch, &BTreeMap::new()).unwrap();

    // Archive extractors can clear execute bits on otherwise identical payload bytes.
    fs::set_permissions(&payload_launcher, fs::Permissions::from_mode(0o640)).unwrap();
    for attempt in 0..2 {
        if attempt == 1 {
            fs::set_permissions(&game, fs::Permissions::from_mode(0o640)).unwrap();
            fs::set_permissions(&launcher, fs::Permissions::from_mode(0o641)).unwrap();
        }
        fixture
            .installer
            .install(&fixture.game, &fixture.patch)
            .unwrap();
        assert_eq!(
            fs::metadata(&game).unwrap().permissions().mode() & 0o777,
            0o750
        );
        assert_eq!(
            fs::metadata(&launcher).unwrap().permissions().mode() & 0o777,
            0o751
        );
        let output = std::process::Command::new(&launcher)
            .current_dir(&fixture.game)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"translated");
    }
    fixture.installer.restore(&fixture.game).unwrap();
    assert_eq!(
        fs::metadata(&game).unwrap().permissions().mode() & 0o777,
        0o750
    );
    assert!(!launcher.exists());
    assert_eq!(
        std::process::Command::new(&game).output().unwrap().stdout,
        b"original"
    );
}

#[cfg(unix)]
#[test]
fn legacy_manifest_uses_payload_execute_bits_and_restores_identical_original() {
    let fixture = Fixture::new();
    let launcher = fixture.game.join("launch");
    let payload = fixture.payload.join("launch");
    fs::write(&payload, b"#!/bin/sh\nprintf legacy").unwrap();
    fs::copy(&payload, &launcher).unwrap();
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o644)).unwrap();
    fs::set_permissions(&payload, fs::Permissions::from_mode(0o755)).unwrap();
    let mut manifest = build_manifest(&fixture.patch, &BTreeMap::new()).unwrap();
    manifest.files[0].unix_execute_bits = None;
    write_json(&fixture.patch.join(MANIFEST_FILENAME), &manifest).unwrap();

    let result = fixture
        .installer
        .install(&fixture.game, &fixture.patch)
        .unwrap();
    assert_eq!(result.installed_files, 1);
    assert_eq!(
        std::process::Command::new(&launcher)
            .output()
            .unwrap()
            .stdout,
        b"legacy"
    );
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o644)).unwrap();
    fixture
        .installer
        .install(&fixture.game, &fixture.patch)
        .unwrap();
    let result = fixture
        .installer
        .install(&fixture.game, &fixture.patch)
        .unwrap();
    assert_eq!(result.unchanged_files, 1);
    fixture.installer.restore(&fixture.game).unwrap();
    assert_eq!(
        fs::metadata(&launcher).unwrap().permissions().mode() & 0o777,
        0o644
    );
    assert!(!fixture.game.join("launch.bak").exists());
}

#[cfg(unix)]
#[test]
fn interrupted_permissions_only_install_retries_before_backup_move() {
    let fixture = Fixture::new();
    fixture.prepare();
    let target = fixture.game.join("data.bin");
    let payload = fixture.payload.join("data.bin");
    fs::write(&payload, b"original").unwrap();
    fs::set_permissions(&payload, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
    build_manifest(&fixture.patch, &BTreeMap::new()).unwrap();
    let mut entry = fixture.entry();
    entry.pending_sha256.clone_from(&entry.original_sha256);
    fixture.save_entry(entry);

    fixture
        .installer
        .install(&fixture.game, &fixture.patch)
        .unwrap();
    assert_eq!(
        fs::metadata(&target).unwrap().permissions().mode() & 0o777,
        0o755
    );
    fixture.installer.restore(&fixture.game).unwrap();
    assert_eq!(
        fs::metadata(&target).unwrap().permissions().mode() & 0o777,
        0o644
    );
}

#[test]
fn cancelled_install_does_not_move_originals_or_write_a_journal() {
    let fixture = Fixture::new();
    fixture.prepare();
    let cancellation = crate::CancellationToken::new();
    cancellation.cancel();
    assert!(
        fixture
            .installer
            .clone()
            .with_cancellation(cancellation)
            .install(&fixture.game, &fixture.patch)
            .is_err()
    );
    assert_eq!(
        fs::read(fixture.game.join("data.bin")).unwrap(),
        b"original"
    );
    assert!(!fixture.installer.journal_path().exists());
}
