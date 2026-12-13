use super::*;
use gamel10n_engines::discovery::PACKAGE_MANIFEST_FILE;
use gamel10n_translation::files::hash_text;

fn index(root: &Path, count: usize) {
    let mut families = serde_json::Map::new();
    for number in 0..count {
        let key = format!("fixture-{number:04}");
        families.insert(format!("engine.{key}"), json!({"family":{"kind":"engine","key":key,"name":format!("Fixture {number:04}")},"enabled":true,
            "versions":{"v1":{"version":"v1","source":1,"exists":true,"isCandidate":true,"discovery":{"recognition":{"required":["preserve"]}},"discoveryLoaded":true}},
            "games":[{"gameId":format!("game-{number}"),"title":format!("Game {number:04}"),"variant":"sample","adapterVersion":"v1","structureStatus":"passed","runtimeStatus":"not-tested","updatedAt":null}]}));
    }
    write_json(&root.join("library-index.json"), &json!({"schemaVersion":1,"families":families,"knowledge":{},"diagnostics":[],"futureProperty":{"keep":true}})).unwrap();
}

#[test]
fn thousands_of_families_browse_from_index_and_check_missing_paths_only_on_detail() {
    let root = tempfile::tempdir().unwrap();
    index(root.path(), 2000);
    let catalog = EngineCatalog::from_extensions_root(root.path()).unwrap();
    let page = catalog.snapshot("Game 1999", 0, 30).unwrap();
    assert_eq!(page.total, 1);
    assert!(page.families[0].versions[0].exists);
    assert!(
        !catalog
            .version_detail("engine.fixture-1999", "v1")
            .unwrap()
            .exists
    );
    assert!(catalog.snapshot("Game 1999", 0, 30).unwrap().families[0].versions[0].exists);
    assert_eq!(
        catalog
            .snapshot("Fixture", 1500, 50)
            .unwrap()
            .families
            .len(),
        50
    );
    assert_eq!(catalog.snapshot("Fixture", 1500, 50).unwrap().total, 2000);
}

#[test]
fn family_toggle_preserves_index_discovery_and_unknown_contract_fields() {
    let root = tempfile::tempdir().unwrap();
    index(root.path(), 1);
    let catalog = EngineCatalog::from_extensions_root(root.path()).unwrap();
    catalog
        .set_family_enabled(&["engine.fixture-0000".into()], false)
        .unwrap();
    assert!(!catalog.family("engine.fixture-0000").unwrap().enabled);
    let stored: Value = read_json(&root.path().join("library-index.json")).unwrap();
    assert_eq!(stored["futureProperty"]["keep"], true);
    assert_eq!(
        stored["families"]["engine.fixture-0000"]["versions"]["v1"]["discovery"]["recognition"]["required"]
            [0],
        "preserve"
    );
    assert!(
        catalog
            .disabled_family_ids()
            .unwrap()
            .contains("engine.fixture-0000")
    );
}

#[test]
fn delete_version_removes_files_compatibility_pins_and_index_without_deleting_project_data() {
    let root = tempfile::tempdir().unwrap();
    index(root.path(), 1);
    let package = root.path().join("packages/engine.fixture-0000/v1");
    fs::create_dir_all(&package).unwrap();
    fs::write(package.join("payload"), b"fixture").unwrap();
    let compatibility = root.path().join("catalog/engine.fixture-0000/games.json");
    write_json(&compatibility, &json!({"family":{"kind":"engine","key":"fixture-0000","name":"Fixture"},"games":[{"adapterVersion":"v1"}]})).unwrap();
    let pin = root.path().join("games/game-0/active.json");
    write_json(&pin, &json!({"id":"engine.fixture-0000","version":"v1"})).unwrap();
    let migrations = root.path().join("runtime-migrations.json");
    write_json(
        &migrations,
        &json!({"schemaVersion":1,"entries":{
            "engine.fixture-0000/old":{"target":"engine.fixture-0000/v1"},
            "engine.other/old":{"target":"engine.other/python"}
        }}),
    )
    .unwrap();
    fs::write(pin.parent().unwrap().join("unrelated"), b"keep").unwrap();
    let catalog = EngineCatalog::from_extensions_root(root.path()).unwrap();
    let running = EngineLibraryReference {
        adapter_id: "engine.fixture-0000".into(),
        version: "v1".into(),
        game_id: None,
        game_title: None,
        kind: "running".into(),
        path: None,
    };
    assert!(
        !catalog
            .delete_version("engine.fixture-0000", "v1", &[running])
            .unwrap()
            .deleted
    );
    assert!(package.is_dir());
    assert!(
        catalog
            .delete_version("engine.fixture-0000", "v1", &[])
            .unwrap()
            .deleted
    );
    assert!(!package.exists());
    assert!(!compatibility.exists());
    assert!(!pin.exists());
    assert_eq!(
        read_json::<Value>(&migrations).unwrap()["entries"],
        json!({
            "engine.other/old":{"target":"engine.other/python"}
        })
    );
    assert!(pin.parent().unwrap().join("unrelated").exists());
    assert!(
        catalog
            .snapshot("Fixture 0000", 0, 30)
            .unwrap()
            .families
            .is_empty()
    );
}

#[test]
fn delete_missing_version_cleans_metadata_and_does_not_return_after_index_rebuild() {
    let root = tempfile::tempdir().unwrap();
    index(root.path(), 2);
    let id = "engine.fixture-0000";
    let compatibility = root.path().join(format!("catalog/{id}/games.json"));
    write_json(&compatibility, &json!({"family":{"kind":"engine","key":"fixture-0000","name":"Fixture"},"games":[{"gameId":"game-0","title":"Game","adapterVersion":"v1"}]})).unwrap();
    let pin = root.path().join("games/game-0/active.json");
    write_json(&pin, &json!({"id":id,"version":"v1"})).unwrap();
    let state = root.path().join("library-state.json");
    write_json(&state, &json!({"schemaVersion":1,"families":{id:{"enabled":true,"releases":[{"version":"v1"}],"excludedVersions":["v1"]}}})).unwrap();
    let migrations = root.path().join("runtime-migrations.json");
    write_json(
        &migrations,
        &json!({"entries":{
            "engine.fixture-0000/v1":{"target":"engine.fixture-0000/v2"},
            "engine.other/v1":{"target":"engine.other/v2"}
        }}),
    )
    .unwrap();
    let catalog = EngineCatalog::from_extensions_root(root.path()).unwrap();
    assert!(!catalog.version_detail(id, "v1").unwrap().exists);

    let result = catalog.delete_version(id, "v1", &[]).unwrap();

    assert!(result.deleted);
    assert!(result.diagnostics.is_empty());
    assert!(!compatibility.exists());
    assert!(!pin.exists());
    assert!(catalog.family(id).is_err());
    assert!(catalog.family("engine.fixture-0001").is_ok());
    let state: Value = read_json(&state).unwrap();
    assert_eq!(state["families"][id]["releases"], json!([]));
    assert_eq!(state["families"][id]["excludedVersions"], json!([]));
    assert_eq!(
        read_json::<Value>(&migrations).unwrap()["entries"],
        json!({
            "engine.other/v1":{"target":"engine.other/v2"}
        })
    );
    assert!(
        EngineCatalog::from_extensions_root(root.path())
            .unwrap()
            .family(id)
            .is_err()
    );
    fs::remove_file(root.path().join("library-index.json")).unwrap();
    assert!(
        EngineCatalog::from_extensions_root(root.path())
            .unwrap()
            .family(id)
            .is_err()
    );
}

#[test]
#[cfg(windows)]
fn unreadable_version_can_be_inspected_and_removed_with_a_payload_warning() {
    use std::os::windows::fs::OpenOptionsExt;

    let root = tempfile::tempdir().unwrap();
    index(root.path(), 1);
    let id = "engine.fixture-0000";
    let package = root.path().join("packages").join(id).join("v1");
    fs::create_dir_all(&package).unwrap();
    let manifest = package.join("package.json");
    fs::write(&manifest, b"{}").unwrap();
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&manifest)
        .unwrap();
    let catalog = EngineCatalog::from_extensions_root(root.path()).unwrap();
    let detail = catalog.version_detail(id, "v1").unwrap();
    assert!(!detail.exists);
    assert!(!detail.diagnostics.is_empty());

    let result = catalog.delete_version(id, "v1", &[]).unwrap();

    assert!(result.deleted);
    assert!(result.diagnostics[0].contains(&package.display().to_string()));
    assert!(catalog.family(id).is_err());
    assert!(
        EngineCatalog::from_extensions_root(root.path())
            .unwrap()
            .family(id)
            .is_err()
    );
    drop(held);
    assert!(manifest.is_file());
}

#[test]
fn knowledge_toggle_preserves_guidance_and_tools() {
    let root = tempfile::tempdir().unwrap();
    index(root.path(), 0);
    let id = "engine.fixture.knowledge";
    let family = json!({"kind":"engine","key":"fixture","name":"Fixture"});
    let path = root.path().join(format!("engine-knowledge/{id}.json"));
    write_json(&path, &json!({"key":"knowledge","family":family,"aliases":[],"conditions":"Fixture","summary":"Summary","origins":[],"revision":"abc","enabled":true,"guidance":"keep","tools":[{"files":{"x.py":"print(1)"}}]})).unwrap();
    let catalog = EngineCatalog::from_extensions_root(root.path()).unwrap();
    catalog.register_knowledge(id).unwrap();
    catalog.register_knowledge(id).unwrap();
    assert_eq!(catalog.family("engine.fixture").unwrap().knowledge.len(), 1);
    assert_eq!(
        EngineCatalog::from_extensions_root(root.path())
            .unwrap()
            .family("engine.fixture")
            .unwrap()
            .knowledge
            .len(),
        1
    );
    catalog.set_knowledge_enabled(id, false).unwrap();
    let entry = catalog.knowledge_detail(id).unwrap();
    assert_eq!(entry["guidance"], "keep");
    assert_eq!(entry["tools"][0]["files"]["x.py"], "print(1)");
    assert!(!catalog.family("engine.fixture").unwrap().knowledge[0].enabled);
}

#[test]
fn python_package_registration_updates_discovery_state_and_selected_version_detail() {
    let root = tempfile::tempdir().unwrap();
    let package = root.path().join("packages/engine.fixture/v4");
    fs::create_dir_all(package.join("src")).unwrap();
    fs::write(package.join("src/adapter.py"), b"print('fixture')").unwrap();
    write_json(&package.join("package.json"), &json!({"id":"engine.fixture","version":"v4","manifestVersion":4,"family":{"kind":"engine","key":"fixture","name":"Fixture"},"resourceFiles":[],"resourcePatterns":["*.dat"],"recognition":{"schemaVersion":1}})).unwrap();
    let catalog = EngineCatalog::from_extensions_root(root.path()).unwrap();
    catalog
        .register_package(
            &package,
            Some(GameCompatibility {
                game_id: "fixture-game".into(),
                title: "Fixture game".into(),
                variant: "sample".into(),
                adapter_version: "v4".into(),
                structure_status: "passed".into(),
                coverage_confirmed: true,
                runtime_status: "not-tested".into(),
                updated_at: None,
            }),
        )
        .unwrap();
    assert!(
        catalog
            .version_detail("engine.fixture", "v4")
            .unwrap()
            .exists
    );
    assert_eq!(catalog.candidate_package_directories().unwrap(), [package]);
    assert_eq!(catalog.family("engine.fixture").unwrap().games.len(), 1);
    assert!(
        root.path()
            .join("catalog/engine.fixture/games.json")
            .is_file()
    );
}

#[test]
fn registered_release_keeps_its_publication_date_after_reuse_and_rebuild() {
    let root = tempfile::tempdir().unwrap();
    let catalog = EngineCatalog::from_extensions_root(root.path()).unwrap();
    let package = root.path().join("packages/engine.fixture/v1");
    fs::create_dir_all(&package).unwrap();
    write_json(
        &package.join(PACKAGE_MANIFEST_FILE),
        &json!({
            "id":"engine.fixture", "version":"v1",
            "family":{"kind":"engine","key":"fixture","name":"Fixture"}
        }),
    )
    .unwrap();
    catalog.register_package(&package, None).unwrap();
    let date = || {
        catalog.family("engine.fixture").unwrap().versions[0]
            .published_at
            .clone()
    };
    let first = date().unwrap();
    catalog.register_package(&package, None).unwrap();
    assert_eq!(date().as_deref(), Some(first.as_str()));
    fs::remove_file(root.path().join(LIBRARY_INDEX_FILE)).unwrap();
    catalog.refresh().unwrap();
    assert_eq!(date().as_deref(), Some(first.as_str()));

    let legacy_date = "2026-01-01T00:00:00Z";
    let mut state = load_state(root.path()).unwrap();
    state["families"]["engine.fixture"]["releases"][0]
        .as_object_mut()
        .unwrap()
        .remove("activatedAt");
    write_json(&root.path().join(LIBRARY_STATE_FILE), &state).unwrap();
    write_json(
        &package.join("verification.json"),
        &json!({"verifiedAt":legacy_date}),
    )
    .unwrap();
    catalog.refresh().unwrap();
    assert_eq!(date().as_deref(), Some(legacy_date));
    catalog.register_package(&package, None).unwrap();
    assert_eq!(date().as_deref(), Some(legacy_date));
    fs::remove_file(root.path().join(LIBRARY_INDEX_FILE)).unwrap();
    catalog.refresh().unwrap();
    assert_eq!(date().as_deref(), Some(legacy_date));
    fs::remove_file(package.join("verification.json")).unwrap();
    catalog.register_package(&package, None).unwrap();
    assert_eq!(date(), None);
}

#[test]
fn trial_history_preserves_source_reuse_and_runtime_matching_policy() {
    let root = tempfile::tempdir().unwrap();
    let package = root.path().join("packages/engine.fixture/v1");
    fs::create_dir_all(package.join("src")).unwrap();
    fs::write(package.join("src/adapter.py"), b"print('fixture')").unwrap();
    write_json(&package.join("package.json"), &json!({
        "id":"engine.fixture", "version":"v1", "manifestVersion":4,
        "family":{"kind":"engine","key":"fixture","name":"Fixture"}, "resourcePatterns":["*.dat"]
    })).unwrap();
    let catalog = EngineCatalog::from_extensions_root(root.path()).unwrap();
    catalog
        .register_trial_package(
            &package,
            GameCompatibility {
                game_id: "game-a".into(),
                title: "Game A".into(),
                variant: "fixture".into(),
                adapter_version: "v1".into(),
                structure_status: "passed".into(),
                coverage_confirmed: true,
                runtime_status: "not-tested".into(),
                updated_at: None,
            },
            None,
        )
        .unwrap();
    assert!(catalog.discovery_candidates(None).unwrap().is_empty());
    assert_eq!(
        catalog.adaptation_reference_directories().unwrap(),
        std::slice::from_ref(&package)
    );
    assert!(
        catalog
            .discovery_candidates_for_game("game-b", None)
            .unwrap()
            .is_empty()
    );
    let known = catalog
        .discovery_candidates_for_game("game-a", None)
        .unwrap();
    assert_eq!(known.len(), 1);
    assert!(known[0].is_known_game && !known[0].is_pinned);
    catalog.forget_game("game-a").unwrap();
    fs::remove_file(root.path().join("library-index.json")).unwrap();
    let catalog = EngineCatalog::from_extensions_root(root.path()).unwrap();
    assert_eq!(
        catalog.adaptation_reference_directories().unwrap(),
        std::slice::from_ref(&package)
    );
    assert_eq!(
        catalog
            .discovery_candidates_for_game("game-a", None)
            .unwrap()
            .len(),
        1
    );
    assert!(catalog.discovery_candidates(None).unwrap().is_empty());
    catalog
        .set_family_enabled(&["engine.fixture".into()], false)
        .unwrap();
    assert!(
        catalog
            .adaptation_reference_directories()
            .unwrap()
            .is_empty()
    );
    assert!(
        catalog
            .discovery_candidates_for_game("game-a", None)
            .unwrap()
            .is_empty()
    );
    catalog
        .set_family_enabled(&["engine.fixture".into()], true)
        .unwrap();
    let mut state = load_state(root.path()).unwrap();
    state["families"]["engine.fixture"]["excludedVersions"] = json!(["v1"]);
    write_json(&root.path().join("library-state.json"), &state).unwrap();
    assert!(
        catalog
            .adaptation_reference_directories()
            .unwrap()
            .is_empty()
    );
    assert!(
        catalog
            .discovery_candidates_for_game("game-a", None)
            .unwrap()
            .is_empty()
    );
    state["families"]["engine.fixture"]["excludedVersions"] = json!([]);
    write_json(&root.path().join("library-state.json"), &state).unwrap();
    catalog
        .record_version_feedback(
            &AdapterVersion {
                adapter_id: "engine.fixture".into(),
                version: "v1".into(),
            },
            "game-a",
            VersionFeedback {
                status: "failed".into(),
                notes: "Unsupported layout".into(),
                patch_id: "fixture-patch".into(),
                updated_at: "2026-11-12T00:00:00Z".into(),
            },
        )
        .unwrap();
    assert!(
        catalog
            .adaptation_reference_directories()
            .unwrap()
            .is_empty()
    );
    assert!(
        catalog
            .discovery_candidates_for_game("game-a", None)
            .unwrap()
            .is_empty()
    );
    assert!(
        catalog
            .discovery_candidates_for_game("game-a", Some(("engine.fixture", "v1")))
            .unwrap()
            .is_empty()
    );
    catalog
        .record_version_feedback(
            &AdapterVersion {
                adapter_id: "engine.fixture".into(),
                version: "v1".into(),
            },
            "game-a",
            VersionFeedback {
                status: "passed".into(),
                notes: "Runtime verified".into(),
                patch_id: "verified-patch".into(),
                updated_at: "2026-11-12T01:00:00Z".into(),
            },
        )
        .unwrap();
    let newer = root.path().join("packages/engine.fixture/v2");
    fs::create_dir_all(newer.join("src")).unwrap();
    fs::copy(package.join("src/adapter.py"), newer.join("src/adapter.py")).unwrap();
    let mut manifest: Value = read_json(&package.join("package.json")).unwrap();
    manifest["version"] = json!("v2");
    write_json(&newer.join("package.json"), &manifest).unwrap();
    catalog
        .register_trial_package(
            &newer,
            GameCompatibility {
                game_id: "game-a".into(),
                title: "Game A".into(),
                variant: "fixture".into(),
                adapter_version: "v2".into(),
                structure_status: "passed".into(),
                coverage_confirmed: true,
                runtime_status: "not-tested".into(),
                updated_at: None,
            },
            None,
        )
        .unwrap();
    catalog
        .record_version_feedback(
            &AdapterVersion {
                adapter_id: "engine.fixture".into(),
                version: "v2".into(),
            },
            "game-a",
            VersionFeedback {
                status: "failed".into(),
                notes: "Layout regression".into(),
                patch_id: "new-patch".into(),
                updated_at: "2026-11-12T02:00:00Z".into(),
            },
        )
        .unwrap();
    let fallback = catalog
        .discovery_candidates_for_game("game-a", None)
        .unwrap();
    assert_eq!(fallback.len(), 1);
    assert_eq!(fallback[0].version, "v1");
    assert!(fallback[0].is_known_game);
    assert!(
        catalog
            .delete_version("engine.fixture", "v1", &[])
            .unwrap()
            .deleted
    );
    assert!(
        catalog
            .discovery_candidates_for_game("game-a", None)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn forgetting_game_promotes_legacy_active_pin_and_preserves_compatibility_history() {
    let root = tempfile::tempdir().unwrap();
    index(root.path(), 1);
    let id = "engine.fixture-0000";
    let package = root.path().join("packages").join(id).join("v1");
    write_json(&package.join("package.json"), &json!({"id":id,"version":"v1","family":{"kind":"engine","key":"fixture-0000","name":"Fixture"}})).unwrap();
    let index_path = root.path().join("library-index.json");
    let mut stored: Value = read_json(&index_path).unwrap();
    stored["families"][id]["versions"]["v1"]["source"] = json!(2);
    stored["families"][id]["versions"]["v1"]["exists"] = json!(false);
    stored["families"][id]["versions"]["v1"]["isCandidate"] = json!(false);
    write_json(&index_path, &stored).unwrap();
    let compatibility_path = root.path().join("catalog").join(id).join("games.json");
    let compatibility =
        json!({"family":stored["families"][id]["family"],"games":stored["families"][id]["games"]});
    write_json(&compatibility_path, &compatibility).unwrap();
    let game_id = "game-0";
    let pin_directory = root.path().join("games").join(hash_text(game_id));
    let activation =
        json!({"id":id,"version":"v1","gameId":game_id,"activatedAt":"2026-01-01T00:00:00Z"});
    write_json(&pin_directory.join("active.json"), &activation).unwrap();
    write_json(
        &pin_directory.join("previous.json"),
        &json!({"id":id,"version":"v0"}),
    )
    .unwrap();
    let unrelated_pin = root.path().join("games/other/active.json");
    write_json(&unrelated_pin, &activation).unwrap();
    let catalog = EngineCatalog::from_extensions_root(root.path()).unwrap();

    catalog.forget_game(game_id).unwrap();

    assert_eq!(
        catalog.family(id).unwrap().versions[0]
            .published_at
            .as_deref(),
        activation["activatedAt"].as_str()
    );
    assert!(!pin_directory.exists());
    assert!(unrelated_pin.is_file());
    assert_eq!(
        read_json::<Value>(&compatibility_path).unwrap(),
        compatibility
    );
    assert_eq!(catalog.family(id).unwrap().games.len(), 1);
    assert_eq!(
        catalog.candidate_package_directories().unwrap(),
        std::slice::from_ref(&package)
    );
    let state = load_state(root.path()).unwrap();
    assert_eq!(state["families"][id]["releases"], json!([activation]));
    fs::remove_file(index_path).unwrap();
    let rebuilt = EngineCatalog::from_extensions_root(root.path()).unwrap();
    assert_eq!(rebuilt.candidate_package_directories().unwrap(), [package]);
    assert_eq!(
        rebuilt.family(id).unwrap().versions[0]
            .published_at
            .as_deref(),
        activation["activatedAt"].as_str()
    );
}

#[test]
fn forgetting_game_keeps_both_pins_when_retention_cannot_be_committed() {
    let root = tempfile::tempdir().unwrap();
    let package = root.path().join("packages/engine.fixture/v1");
    fs::create_dir_all(&package).unwrap();
    let pin_directory = root.path().join("games").join(hash_text("game-0"));
    let activation = json!({"id":"engine.fixture","version":"v1"});
    write_json(&pin_directory.join("active.json"), &activation).unwrap();
    write_json(&pin_directory.join("previous.json"), &activation).unwrap();
    fs::create_dir(root.path().join("library-index.json")).unwrap();
    let catalog = EngineCatalog::from_extensions_root(root.path()).unwrap();

    assert!(catalog.forget_game("game-0").is_err());
    assert!(pin_directory.join("active.json").is_file());
    assert!(pin_directory.join("previous.json").is_file());
    assert!(package.is_dir());
}

#[test]
fn source_and_enabled_filters_can_be_combined_for_historical_versions() {
    let root = tempfile::tempdir().unwrap();
    index(root.path(), 2);
    let path = root.path().join("library-index.json");
    let mut stored: Value = read_json(&path).unwrap();
    stored["families"]["engine.fixture-0001"]["versions"]["v1"]["source"] = json!(2);
    write_json(&path, &stored).unwrap();
    let catalog = EngineCatalog::from_extensions_root(root.path()).unwrap();
    catalog
        .set_family_enabled(&["engine.fixture-0001".into()], false)
        .unwrap();
    assert_eq!(
        catalog
            .snapshot_filtered(
                "fixture",
                LibraryFilter::History,
                Some(false),
                LibrarySort::Name,
                0,
                100
            )
            .unwrap()
            .total,
        1
    );
    assert_eq!(
        catalog
            .snapshot_filtered(
                "fixture",
                LibraryFilter::External,
                Some(false),
                LibrarySort::Name,
                0,
                100
            )
            .unwrap()
            .total,
        0
    );
    assert_eq!(
        catalog
            .snapshot_filtered(
                "fixture",
                LibraryFilter::External,
                Some(true),
                LibrarySort::Name,
                0,
                100
            )
            .unwrap()
            .total,
        1
    );
}

#[test]
fn discovery_uses_only_candidates_or_explicit_pin_and_filters_from_index_metadata() {
    let root = tempfile::tempdir().unwrap();
    index(root.path(), 4);
    let path = root.path().join("library-index.json");
    let mut stored: Value = read_json(&path).unwrap();
    stored["families"]["engine.fixture-0000"]["versions"]["v1"]["discovery"] =
        json!({"resourceFiles":[],"resourcePatterns":["*.dat"],"recognition":null});
    stored["families"]["engine.fixture-0001"]["versions"]["v1"]["isCandidate"] = json!(false);
    stored["families"]["engine.fixture-0002"]["enabled"] = json!(false);
    stored["families"]["engine.fixture-0003"]["versions"]["v1"]["discovery"] = json!({"discoveryIndexVersion":1,"resourceFiles":[],"resourcePatterns":["*.png"],"recognition":null});
    write_json(&path, &stored).unwrap();
    let game = root.path().join("game");
    fs::create_dir_all(&game).unwrap();
    fs::write(game.join("script.dat"), b"fixture").unwrap();
    let inventory = gamel10n_engines::discovery::Inventory::scan(&game).unwrap();
    let catalog = EngineCatalog::from_extensions_root(root.path()).unwrap();
    let candidates = catalog.discovery_candidates(None).unwrap();
    let matching = catalog
        .matching_packages(&inventory, |path| Some(game.join(path)))
        .unwrap();
    assert!(matching.contains_key("engine.fixture-0000"));
    assert!(!matching.contains_key("engine.fixture-0003"));
    let sources = catalog.adaptation_package_index(&matching).unwrap();
    assert!(!sources.contains_key(&root.path().join("packages/engine.fixture-0000/v1")));
    assert!(!sources[&root.path().join("packages/engine.fixture-0003/v1")].matches_game);
    assert_eq!(candidates.len(), 2);
    assert_eq!(
        candidates
            .iter()
            .filter(|candidate| candidate.matches_inventory(&inventory))
            .count(),
        1
    );
    assert!(
        catalog
            .discovery_candidates(Some(("engine.fixture-0001", "v1")))
            .unwrap()
            .iter()
            .any(|candidate| candidate.is_pinned && candidate.adapter_id == "engine.fixture-0001")
    );
    assert!(
        catalog
            .discovery_candidates(Some(("engine.fixture-0002", "v1")))
            .unwrap()
            .iter()
            .any(|candidate| candidate.is_pinned && candidate.adapter_id == "engine.fixture-0002")
    );
    assert!(!root.path().join("packages").exists());
}

#[test]
fn large_catalog_excludes_unrelated_packages_before_opening_manifests() {
    use gamel10n_engines::discovery::Inventory;
    use std::{cell::Cell, time::Instant};

    for count in [1_000, 10_000] {
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        fs::create_dir(&game).unwrap();
        fs::write(game.join("GAME.EXE"), b"MZ").unwrap();
        fs::write(game.join("story.arc"), b"GOOD").unwrap();
        let inventory = Inventory::scan(&game).unwrap();
        let mut versions = serde_json::Map::new();
        for number in 0..count {
            let version = format!("v{number}");
            let rule = match number {
                0 => {
                    json!({"patterns":["**/*.arc"],"signatures":[{"offset":0,"hex":"474f4f44"}]})
                }
                n if n % 2 == 0 => {
                    json!({"patterns":["**/*.arc"],"signatures":[{"offset":0,"hex":"4e4f5045"}]})
                }
                _ => json!({"patterns":[format!("**/format{number}.bin")]}),
            };
            versions.insert(version.clone(), json!({"source":1, "version":version, "exists":true, "isCandidate":true,
                "discovery":{"discoveryIndexVersion":1,"resourcePatterns":["*.exe","*.arc"],"recognition":{"schemaVersion":1,"required":[rule]}}}));
        }
        write_json(&root.path().join("library-index.json"), &json!({"schemaVersion":1,"families":{
            "engine.archive":{"family":{"kind":"engine","key":"archive","name":"Archive"},"versions":versions}
        }})).unwrap();
        let cold = Instant::now();
        let catalog = EngineCatalog::from_extensions_root(root.path()).unwrap();
        for run in 0..2 {
            let start = Instant::now();
            let reads = Cell::new(0);
            let matching = catalog
                .matching_packages(&inventory, |path| {
                    reads.set(reads.get() + 1);
                    Some(game.join(path))
                })
                .unwrap();
            let candidates = catalog
                .matching_candidates_for_game("new-game", None, Some(&matching))
                .unwrap();
            assert_eq!(candidates.len(), 1);
            assert_eq!(candidates[0].version, "v0");
            assert_eq!(reads.get(), 2);
            eprintln!(
                "versions={count} run={run} select={:?} since_open={:?}",
                start.elapsed(),
                cold.elapsed()
            );
        }
        assert!(!root.path().join("packages").exists());
    }
}
