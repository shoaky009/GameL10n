use super::*;

#[cfg(windows)]
#[tokio::test]
async fn python_execution_does_not_depend_on_cached_host_scripts() {
    use std::{ffi::OsString, os::windows::fs::OpenOptionsExt};

    let root = tempfile::tempdir().unwrap();
    let shared = root.path().join("shared");
    fs::create_dir(&shared).unwrap();
    let locks: Vec<_> = ["rust-host-v1.py", "readonly_inputs.py"]
        .iter()
        .map(|name| {
            let path = shared.join(name);
            fs::write(&path, "cached helper").unwrap();
            fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(path)
                .unwrap()
        })
        .collect();
    let workspace = root.path().join("adaptation/current");
    fs::create_dir_all(&workspace).unwrap();
    let service =
        EngineService::new(root.path(), ToolPaths::development()).with_shared_directory(shared);
    for isolated in [false, true] {
        let result = service
            .clone()
            .with_execution_isolation(isolated)
            .helper(
                &json!({
                    "operation":"run", "workspace":workspace,
                    "script":"work/probe.py",
                    "content":"import tempfile\nwith tempfile.TemporaryDirectory() as temporary:\n    save_sample('work/sample.bin', b'sample')\nprint('helper-ok')",
                    "resourcePaths":{},
                }),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result["exitCode"], 0, "{result}");
        assert_eq!(result["stdout"].as_str().unwrap().trim(), "helper-ok");
        assert_eq!(result["registeredSamples"], json!(["work/sample.bin"]));
        let retained: BTreeSet<_> = fs::read_dir(workspace.join("work"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(
            retained,
            BTreeSet::from([OsString::from("probe.py"), OsString::from("sample.bin")])
        );
    }
    drop(locks);
}

#[cfg(windows)]
#[tokio::test]
async fn run_tool_extra_arguments_cannot_expand_file_access() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("adaptation/current");
    let tools = ToolPaths::development();
    crate::python::copy_python_runtime(&tools, &workspace.join("python")).unwrap();
    let allowed = root.path().join("allowed.txt");
    let private = root.path().join("private.txt");
    fs::write(&allowed, "allowed").unwrap();
    fs::write(&private, "must not leak").unwrap();
    let script = format!(
        "{}\n{}",
        include_str!("../../python/isolation.py"),
        r#"from pathlib import Path
configure_tempfiles(True)
assert Path(sys.argv[1]).read_text(encoding='utf-8') == 'allowed'
try:
    Path(sys.argv[2]).read_text(encoding='utf-8')
except PermissionError:
    print('denied')
else:
    raise AssertionError('Private input was readable')
"#,
    );
    let service =
        EngineService::new(root.path(), tools).with_shared_directory(root.path().join("shared"));
    let result = service
        .helper(
            &json!({
                "operation":"run_tool", "workspace":workspace,
                "executable":"python/python.exe",
                "arguments":["-I", "-X", "utf8", "-c", script, "resources/allowed.txt", private],
                "resourcePaths":{"allowed.txt":allowed},
                "library":root.path(), "resourceDirectory":root.path(),
            }),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result["exitCode"], 0, "{result}");
    assert_eq!(
        result["stdout"].as_str().unwrap().trim(),
        "denied",
        "{result}"
    );
}

#[tokio::test]
async fn verification_checks_original_hashes_without_retaining_source_copies() {
    let Some(service) = service() else {
        return;
    };
    let root = tempfile::tempdir().expect("fixture");
    let source = root.path().join("source");
    fs::create_dir_all(&source).expect("source");
    let original = r#"["日本語","two","three","four"]"#.as_bytes();
    fs::write(source.join("text.json"), original).expect("resource");
    let resources = ["text.json".into()];
    let mut expected = hashes(&source, &resources).expect("hash");
    // Input inspection may also hash approved resources outside this trial.
    expected.insert("outside-trial.dat".into(), "unused".into());
    let entry = root.path().join("adapter.py");
    fs::write(&entry, include_str!("../../tests/fixtures/json_adapter.py")).expect("adapter");
    let adapter = AdapterHandle::Python {
        entry,
        package_directory: None,
        id: "engine.fixture".into(),
        version: "1".into(),
    };
    let cancellation = CancellationToken::new();
    fs::write(
        source.join("text.json"),
        r#"["日本語","TWO","three","four"]"#.as_bytes(),
    )
    .expect("same-length mutation before copying");
    let error = service
        .verify_with_coverage(
            &adapter,
            &source,
            &resources,
            &root.path().join("stale"),
            &[],
            &Value::Null,
            Some(&expected),
            None,
            None,
            &cancellation,
            None,
        )
        .await
        .expect_err("the copied bytes must match the inspected hashes");
    assert!(error.to_string().contains("验收输入发生变化"), "{error}");

    fs::write(source.join("text.json"), original).expect("restore fixture");
    let inspect_input = |event: EngineProgress| {
        if event.stage == "验收文本提取" {
            #[cfg(windows)]
            assert!(fs::write(source.join("text.json"), b"mutation").is_err());
        }
    };
    let verification = root.path().join("changed");
    let result = service
        .verify_with_coverage(
            &adapter,
            &source,
            &resources,
            &verification,
            &[],
            &Value::Null,
            Some(&expected),
            None,
            None,
            &cancellation,
            Some(&inspect_input),
        )
        .await
        .expect("verification diagnostics");
    assert!(result.passed, "{:?}", result.diagnostics);
    assert!(result.original_roundtrip_passed);
    assert!(!result.runtime_tested);
    assert!(!verification.join("sources").exists());
    assert_eq!(fs::read(source.join("text.json")).unwrap(), original);
    assert_eq!(result.resource_hashes.len(), 1);
}

#[tokio::test]
async fn verification_rejects_adapter_writes_without_changing_originals() {
    let Some(service) = service() else {
        return;
    };
    let root = tempfile::tempdir().expect("fixture");
    let source = root.path().join("source");
    fs::create_dir_all(&source).expect("source");
    fs::write(source.join("text.json"), b"[\"one\"]").expect("resource");
    let entry = root.path().join("adapter.py");
    fs::write(&entry, include_str!("../../tests/fixtures/json_adapter.py").replace(
        "elif r['operation'] == 'extract':",
        "elif r['operation'] == 'extract':\n    (root / 'text.json').unlink()\n    raise ValueError('fixture extraction failure')",
    )).expect("adapter");
    let adapter = AdapterHandle::Python {
        entry,
        package_directory: None,
        id: "engine.fixture".into(),
        version: "1".into(),
    };
    let result = service
        .verify(
            &adapter,
            &source,
            &["text.json".into()],
            &root.path().join("verify"),
            &[],
            &CancellationToken::new(),
            None,
        )
        .await
        .expect("preserved failure diagnostics");
    assert!(!result.passed);
    assert!(
        result
            .diagnostics
            .iter()
            .any(|message| message.contains("read-only")),
        "{:?}",
        result.diagnostics
    );
    assert_eq!(fs::read(source.join("text.json")).unwrap(), b"[\"one\"]");
    assert!(!root.path().join("verification/sources").exists());
}

#[tokio::test]
async fn verification_reextracts_declared_generated_companions() {
    let Some(service) = service() else {
        return;
    };
    let root = tempfile::tempdir().expect("fixture");
    let source = root.path().join("source");
    fs::create_dir_all(&source).expect("source");
    fs::write(
        source.join("text.json"),
        "[\"one\",\"two\",\"three\",\"four\"]",
    )
    .expect("resource");
    let entry = root.path().join("adapter.py");
    let script = include_str!("../../tests/fixtures/json_adapter.py")
        .replace(
            "elif r['operation'] == 'extract':",
            r#"elif r['operation'] == 'extract':
    if data and isinstance(data[0], int):
        mapping_path = next((root / path for path in r['resourceFiles'] if path == 'text.map'), None)
        if mapping_path is None:
            raise ValueError('missing generated text mapping in resourceFiles')
        mapping = json.loads(mapping_path.read_text(encoding='utf8'))
        data = [mapping[index] for index in data]"#,
        )
        .replace(
            "    out['build'] = dict(files=['text.json'], warnings=[])",
            r#"    files = ['text.json']
    if changed != data:
        (output / 'text.json').write_text(json.dumps(list(range(len(changed)))), encoding='utf8')
        (output / 'text.map').write_text(json.dumps(changed, ensure_ascii=False), encoding='utf8')
        files.append('text.map')
    out['build'] = dict(files=files, warnings=[])"#,
        );
    fs::write(&entry, script).expect("adapter");
    let adapter = AdapterHandle::Python {
        entry,
        package_directory: None,
        id: "engine.fixture".into(),
        version: "1".into(),
    };
    let verification = root.path().join("verification");
    let result = service
        .verify(
            &adapter,
            &source,
            &["text.json".into()],
            &verification,
            &[],
            &CancellationToken::new(),
            None,
        )
        .await
        .expect("verification");
    assert!(result.passed, "{:?}", result.diagnostics);
    assert!(!source.join("text.map").exists());
    assert!(!verification.join("original/text.map").exists());
    assert!(verification.join("partial/text.map").is_file());
    assert!(verification.join("changed/text.map").is_file());
}

#[tokio::test]
async fn verification_rejects_invalid_or_incomplete_build_outputs() {
    let Some(service) = service() else {
        return;
    };
    let root = tempfile::tempdir().expect("fixture");
    let source = root.path().join("source");
    fs::create_dir_all(&source).expect("source");
    fs::write(source.join("text.json"), "[\"one\"]").expect("resource");
    let entry = root.path().join("adapter.py");
    let adapter = AdapterHandle::Python {
        entry: entry.clone(),
        package_directory: None,
        id: "engine.fixture".into(),
        version: "1".into(),
    };
    for (name, build, expected) in [
        (
            "undeclared-companion",
            "(output / 'text.map').write_text('{}')\n    out['build'] = dict(files=['text.json'], warnings=[])",
            "未声明输出",
        ),
        (
            "missing-companion",
            "out['build'] = dict(files=['text.json', 'text.map'], warnings=[])",
            "声明的输出不存在",
        ),
        (
            "outside-output",
            "out['build'] = dict(files=['text.json', '/text.map'], warnings=[])",
            "路径必须位于指定目录内",
        ),
        (
            "duplicate-output",
            "out['build'] = dict(files=['text.json', 'text.json'], warnings=[])",
            "重复文件路径",
        ),
        (
            "omitted-source",
            "(output / 'text.json').unlink()\n    out['build'] = dict(files=[], warnings=[])",
            "回填遗漏原资源",
        ),
    ] {
        let script = include_str!("../../tests/fixtures/json_adapter.py").replace(
            "out['build'] = dict(files=['text.json'], warnings=[])",
            build,
        );
        fs::write(&entry, script).expect("adapter");
        let result = service
            .verify(
                &adapter,
                &source,
                &["text.json".into()],
                &root.path().join(name),
                &[],
                &CancellationToken::new(),
                None,
            )
            .await
            .expect("verification");
        assert!(!result.passed, "{name}");
        assert!(
            result
                .diagnostics
                .iter()
                .any(|message| message.contains(expected)),
            "{name}: {:?}",
            result.diagnostics
        );
    }
}

#[tokio::test]
async fn regular_discovery_only_probes_and_still_checks_published_file_hashes() {
    let Some(service) = service() else {
        return;
    };
    let root = tempfile::tempdir().expect("fixture");
    let game = root.path().join("game");
    let package = root.path().join("package");
    fs::create_dir_all(&game).expect("game");
    fs::create_dir_all(package.join("src")).expect("package");
    fs::write(game.join("text.json"), "[\"one\",\"two\"]").expect("resource");
    let entry = package.join("src/adapter.py");
    let script = include_str!("../../tests/fixtures/json_adapter.py").replace(
        "r = json.load(sys.stdin)",
        "r = json.load(sys.stdin)\nassert r['operation'] == 'probe', 'recognition must only probe'",
    );
    fs::write(&entry, &script).expect("adapter");
    write_json(
        &package.join("package.json"),
        &json!({
            "id":"engine.fixture", "version":"published", "manifestVersion":4,
            "protocolVersion":1, "resourcePatterns":["*.json"],
            "packageFiles":{"src/adapter.py":hash_file(&entry).expect("hash")}
        }),
    )
    .expect("manifest");
    let cancellation = CancellationToken::new();
    let inventory = Inventory::scan(&game).expect("inventory");
    let first = service
        .discover(&game, std::slice::from_ref(&package), &cancellation, None)
        .await
        .expect("discovery");
    assert!(first.adapter.is_some());
    assert_eq!(first.probe.unwrap().adapter_version, "published");
    let second = service
        .discover_with_inventory(
            &game,
            std::slice::from_ref(&package),
            &inventory,
            &cancellation,
            None,
        )
        .await
        .expect("discovery with inventory");
    assert!(second.adapter.is_some());
    fs::write(&entry, format!("{script}\n# changed after publication\n")).expect("change");
    let changed = service
        .discover(&game, &[package], &cancellation, None)
        .await
        .expect("invalid package is skipped");
    assert!(changed.adapter.is_none());
    assert!(
        changed
            .diagnostics
            .iter()
            .any(|text| text.contains("适配器文件已变化"))
    );
}

#[tokio::test]
async fn documentation_alone_does_not_start_a_native_parser() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("rEaDmE.tXt"), b"documentation").unwrap();
    fs::write(root.path().join("LICENSE"), b"documentation").unwrap();
    let service = EngineService::new(
        root.path(),
        ToolPaths::new(root.path().join("missing-tools")),
    );
    let result = service
        .discover(root.path(), &[], &CancellationToken::new(), None)
        .await
        .unwrap();
    assert!(result.adapter.is_none());
    assert_eq!(result.file_count, 2);
}

#[tokio::test]
async fn native_discovery_skips_unrelated_bin_archives_but_checks_original_scripts() {
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    fs::write(game.join("gfx.bin"), b"ESC-ARC2").unwrap();
    fs::write(game.join("script.BIN"), b"ESC-ARC2").unwrap();
    fs::write(game.join("empty.bin"), []).unwrap();
    let service = EngineService::new(
        root.path(),
        ToolPaths::new(root.path().join("missing-tools")),
    );
    let token = CancellationToken::new();

    let result = service.discover(&game, &[], &token, None).await.unwrap();
    assert!(result.adapter.is_none());
    assert!(result.diagnostics.is_empty());
    let inventory = Inventory::scan(&game).unwrap();
    assert!(matches!(
        service
            .probe_selected(
                &game,
                &inventory,
                ("engine.vntextpatch-age", "1.0.1"),
                None,
                &token
            )
            .await,
        Err(EngineError::ToolMissing(_))
    ));

    // A matching original must still reach the parser, even when the installed file differs.
    let original = root.path().join("script.bak");
    fs::write(&original, b"SYS4").unwrap();
    let inputs = crate::adaptation::AdaptationInputs {
        files: BTreeMap::from([("script.BIN".into(), original)]),
        ..Default::default()
    };
    let service = service.with_discovery_inputs(inputs);
    assert!(matches!(
        service.discover(&game, &[], &token, None).await,
        Err(EngineError::ToolMissing(_))
    ));
}

#[tokio::test]
async fn builtin_discovery_reads_the_backup_for_both_probe_and_extraction() {
    let tools = ToolPaths::development();
    if !tools.vntextpatch().is_file() {
        return;
    }
    let game = tempfile::tempdir().unwrap();
    let backup = game.path().join("script.rpy.bak");
    fs::write(&backup, "label start:\n    \"original dialogue\"\n").unwrap();
    fs::write(game.path().join("script.rpy"), "# installed patch\n").unwrap();
    let inputs = crate::adaptation::AdaptationInputs {
        files: BTreeMap::from([("script.rpy".into(), backup)]),
        excluded: BTreeSet::from(["script.rpy.bak".into()]),
        ..Default::default()
    };
    let service = EngineService::new(game.path(), tools).with_discovery_inputs(inputs);
    let token = CancellationToken::new();
    for result in [
        service.discover(game.path(), &[], &token, None).await,
        service
            .discover_with_failures(game.path(), &[], &[], &token, None)
            .await,
    ] {
        let result = result.unwrap();
        assert_eq!(result.probe.unwrap().adapter_id, "vntextpatch-renpy");
        assert_eq!(result.file_count, 1);
    }
}

#[tokio::test]
async fn regular_native_discovery_passes_only_automatic_resource_candidates() {
    let root = tempfile::tempdir().unwrap();
    let tools = ToolPaths::development();
    if !tools.vntextpatch().is_file() {
        return;
    }
    let service = EngineService::new(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."), tools);
    let script = "\u{feff}*start\nこれは物語の台詞です。[p]\n";
    fs::write(root.path().join("story.txt"), script).unwrap();
    fs::write(root.path().join("ReAdMe.TxT"), script).unwrap();
    let audio = root.path().join("voice.ogg");
    fs::write(&audio, b"audio").unwrap();
    let token = CancellationToken::new();
    let inventory = Inventory::scan(root.path()).unwrap();
    let adapter = AdapterHandle::Native {
        format: "KirikiriKs".into(),
    };
    let original = service
        .execute(
            &adapter,
            &AdapterRequest::new("extract", root.path()),
            &token,
        )
        .await
        .unwrap()
        .extraction
        .unwrap();
    fs::remove_file(audio).unwrap();
    let result = service
        .discover_with_inventory(root.path(), &[], &inventory, &token, None)
        .await
        .unwrap();
    assert_eq!(result.probe.as_ref().unwrap().required_files, ["story.txt"]);
    let mut extract = AdapterRequest::new("extract", root.path());
    extract.resource_files = Some(result.probe.unwrap().required_files);
    let units = service
        .execute(&result.adapter.unwrap(), &extract, &token)
        .await
        .unwrap()
        .extraction
        .unwrap()
        .units;
    assert!(!units.is_empty());
    assert!(units.iter().all(|unit| unit.resource_path == "story.txt"));
    assert!(
        units
            .iter()
            .map(|unit| (&unit.id, &unit.source_text))
            .eq(original
                .units
                .iter()
                .map(|unit| (&unit.id, &unit.source_text)))
    );
}

#[tokio::test]
async fn regular_discovery_excludes_only_the_failed_package_version() {
    let Some(service) = service() else {
        return;
    };
    let root = tempfile::tempdir().expect("fixture");
    let game = root.path().join("game");
    fs::create_dir_all(&game).expect("game");
    fs::write(game.join("text.json"), "[\"one\"]").expect("resource");
    let mut packages = Vec::new();
    for version in ["2", "1"] {
        let package = root.path().join(version);
        fs::create_dir_all(package.join("src")).expect("package");
        let entry = package.join("src/adapter.py");
        fs::write(&entry, include_str!("../../tests/fixtures/json_adapter.py")).expect("adapter");
        write_json(
            &package.join("package.json"),
            &json!({
                "id":"engine.fixture", "version":version, "manifestVersion":4,
                "protocolVersion":1, "resourcePatterns":["*.json"],
                "packageFiles":{"src/adapter.py":hash_file(&entry).expect("hash")}
            }),
        )
        .expect("manifest");
        packages.push(package);
    }
    let discovered = service
        .with_excluded_adapters([("engine.fixture".into(), "2".into())])
        .discover(&game, &packages, &CancellationToken::new(), None)
        .await
        .expect("next version");
    assert_eq!(discovered.probe.unwrap().adapter_version, "1");
}

#[tokio::test]
async fn cross_game_discovery_rejects_ambiguous_script_volumes_from_an_old_package() {
    let Some(service) = service() else {
        return;
    };
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir_all(game.join("update")).unwrap();
    fs::write(game.join("scr.pak"), "[\"Original scripts\"]").unwrap();
    fs::write(game.join("update/scr.pak"), "[\"Other installation\"]").unwrap();
    let package = root.path().join("package");
    fs::create_dir_all(package.join("src")).unwrap();
    let entry = package.join("src/adapter.py");
    fs::write(
        &entry,
        include_str!("../../tests/fixtures/json_adapter.py")
            .replace(
                "requiredFiles=['text.json']",
                "requiredFiles=r['resourceFiles']",
            )
            .replace("text.json", "scr.pak"),
    )
    .unwrap();
    write_json(
        &package.join("package.json"),
        &json!({
            "id":"template.nekopack4a-advscript2","version":"1","manifestVersion":4,
            "protocolVersion":1,"resourcePatterns":["**/*.pak"],
            "packageFiles":{"src/adapter.py":hash_file(&entry).unwrap()}
        }),
    )
    .unwrap();
    let cancellation = CancellationToken::new();
    let packages = [package];
    let discovered = service
        .discover(&game, &packages, &cancellation, None)
        .await
        .unwrap();
    assert!(discovered.adapter.is_none());
    let failure = &discovered.reuse_failures[0];
    assert_eq!(failure.failed_stage, "probe");
    assert!(failure.evidence[0].contains("update/scr.pak"));

    let known = service
        .with_ordered_packages_only()
        .discover(&game, &packages, &cancellation, None)
        .await
        .unwrap();
    assert_eq!(known.probe.unwrap().required_files.len(), 2);
}

#[tokio::test]
async fn regular_discovery_propagates_missing_tools_instead_of_requesting_adaptation() {
    let root = tempfile::tempdir().expect("fixture");
    let game = root.path().join("game");
    let package = root.path().join("package");
    fs::create_dir_all(&game).expect("game");
    fs::create_dir_all(package.join("src")).expect("package");
    fs::write(game.join("text.json"), "[\"one\"]").expect("resource");
    let entry = package.join("src/adapter.py");
    fs::write(&entry, include_str!("../../tests/fixtures/json_adapter.py")).expect("adapter");
    write_json(
        &package.join("package.json"),
        &json!({
            "id":"engine.fixture", "version":"1", "manifestVersion":4,
            "protocolVersion":1, "resourcePatterns":["*.json"],
            "packageFiles":{"src/adapter.py":hash_file(&entry).expect("hash")}
        }),
    )
    .expect("manifest");
    let service = EngineService::new(root.path(), ToolPaths::new(root.path().join("missing")));
    let error = service
        .discover(&game, &[package], &CancellationToken::new(), None)
        .await
        .expect_err("missing Python is an operational failure");
    assert!(matches!(error, EngineError::ToolMissing(_)));
}

#[tokio::test]
async fn discovery_keeps_partial_rebuild_evidence_and_reuses_only_unchanged_failures() {
    let Some(service) = service() else {
        return;
    };
    let root = tempfile::tempdir().expect("fixture");
    let game = root.path().join("game");
    let package = root.path().join("package");
    fs::create_dir_all(&game).expect("game");
    fs::create_dir_all(package.join("src")).expect("package");
    fs::write(
        game.join("text.json"),
        "[\"one\",\"two\",\"three\",\"four\"]",
    )
    .expect("resource");
    let entry = package.join("src/adapter.py");
    fs::write(
        &entry,
        include_str!("../../tests/fixtures/json_adapter.py").replace(
            "translations.get(str(i), value)",
            "translations.get(str(i), 'CORRUPTED')",
        ),
    )
    .expect("bad partial adapter");
    write_json(&package.join("package.json"),&json!({"id":"engine.fixture","version":"1","manifestVersion":4,"protocolVersion":1,"resourcePatterns":["*.json"],"packageFiles":{"src/adapter.py":hash_file(&entry).expect("hash")}})).expect("manifest");
    let cancellation = CancellationToken::new();
    let first = service
        .discover_with_failures(
            &game,
            std::slice::from_ref(&package),
            &[],
            &cancellation,
            None,
        )
        .await
        .expect("first discovery");
    assert!(first.adapter.is_none());
    let failure = &first.reuse_failures[0];
    assert_eq!(failure.failed_stage, "partial-translation-re-extraction");
    assert!(failure.original_roundtrip_passed);
    assert!(failure.input_fingerprint.is_some());
    assert_eq!(
        failure.source_directory.as_deref(),
        Some(package.join("src").as_path())
    );
    let checked = std::sync::atomic::AtomicBool::new(false);
    let report = |event: EngineProgress| {
        if event.stage == "验收文本提取" {
            checked.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    };
    let reused = service
        .discover_with_failures(
            &game,
            std::slice::from_ref(&package),
            &first.reuse_failures,
            &cancellation,
            Some(&report),
        )
        .await
        .expect("reused evidence");
    assert!(!checked.load(std::sync::atomic::Ordering::Relaxed));
    assert_eq!(
        reused.reuse_failures[0].input_fingerprint,
        failure.input_fingerprint
    );
    fs::write(
        game.join("text.json"),
        "[\"changed\",\"two\",\"three\",\"four\"]",
    )
    .expect("new input");
    service
        .discover_with_failures(
            &game,
            &[package],
            &first.reuse_failures,
            &cancellation,
            Some(&report),
        )
        .await
        .expect("new check");
    assert!(checked.load(std::sync::atomic::Ordering::Relaxed));
}

#[tokio::test]
async fn generated_extractions_reject_outside_resources_and_oversized_ids() {
    let Some(service) = service() else {
        return;
    };
    let root = tempfile::tempdir().expect("fixture");
    fs::write(root.path().join("selected.dat"), b"selected").expect("resource");
    fs::write(root.path().join("other.dat"), b"other").expect("resource");
    let entry = root.path().join("adapter.py");
    let adapter = AdapterHandle::Python {
        entry: entry.clone(),
        package_directory: None,
        id: "engine.fixture".into(),
        version: "1".into(),
    };
    for (resource, id, expected) in [
        ("other.dat", "stable".into(), "不属于所选资源"),
        ("selected.dat", "😀".repeat(257), "超过 512"),
    ] {
        fs::write(&entry,format!("import json,sys\nr=json.load(sys.stdin)\nwith open(r['responseFile'],'w',encoding='utf-8') as output: json.dump(dict(protocolVersion=1,success=True,extraction=dict(units=[dict(id={},resourcePath={},locator='1',sourceText='text',context='',kind='dialogue')],warnings=[])),output)\n",json!(id),json!(resource))).expect("fixture adapter");
        let mut request = AdapterRequest::new("extract", root.path());
        request.resource_files = Some(vec!["selected.dat".into()]);
        let error = service
            .execute(&adapter, &request, &CancellationToken::new())
            .await
            .expect_err("invalid extraction");
        assert!(error.to_string().contains(expected), "{error}");
    }
}

fn service() -> Option<EngineService> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let tools = ToolPaths::development();
    tools
        .python()
        .is_file()
        .then(|| EngineService::new(&root, tools))
}

#[tokio::test]
async fn ignored_chinese_writes_produce_a_bounded_independent_counterexample() {
    let root = tempfile::tempdir().unwrap();
    let tools = ToolPaths::development();
    #[cfg(unix)]
    let tools = if !tools.python().is_file() {
        let tools = ToolPaths::new(root.path().join("tools"));
        fs::create_dir_all(tools.python().parent().unwrap()).unwrap();
        std::os::unix::fs::symlink("/usr/bin/python3", tools.python()).unwrap();
        tools
    } else {
        tools
    };
    let service = EngineService::new(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."), tools)
        .with_shared_directory(root.path().join("shared"));
    let source = root.path().join("source");
    fs::create_dir_all(&source).unwrap();
    let original = "[\"原文\",\"second\"]";
    fs::write(source.join("text.json"), original).unwrap();
    let entry = root.path().join("adapter.py");
    fs::write(
        &entry,
        include_str!("../../tests/fixtures/json_adapter.py").replace(
            "changed = [translations.get(str(i), value) for i,value in enumerate(data)]",
            "changed = data",
        ),
    )
    .unwrap();
    let adapter = AdapterHandle::Python {
        entry,
        package_directory: None,
        id: "engine.fixture".into(),
        version: "1".into(),
    };
    let result = service
        .verify(
            &adapter,
            &source,
            &["text.json".into()],
            &root.path().join("verify"),
            &[],
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert!(!result.passed);
    assert!(result.original_roundtrip_passed);
    let issue = &result.issues[0];
    assert_eq!(issue.code, crate::VerificationIssueCode::TextMismatch);
    assert_eq!(issue.stage, "partial-translation-re-extraction");
    assert_eq!(issue.resource_path.as_deref(), Some("text.json"));
    assert_eq!(issue.unit_id.as_deref(), Some("0"));
    assert_ne!(issue.expected, issue.actual);
    assert_eq!(
        fs::read_to_string(source.join("text.json")).unwrap(),
        original
    );
    let legacy: VerificationResult = serde_json::from_value(json!({"passed":false,"originalRoundtripPassed":false,"diagnostics":[],"units":0,"runtimeTested":false,"resourceHashes":{}})).unwrap();
    assert!(legacy.issues.is_empty());
}

#[tokio::test]
async fn bounded_probe_evidence_tracks_dynamic_reads_without_reading_entire_resource() {
    let Some(service) = service() else {
        return;
    };
    let root = tempfile::tempdir().expect("fixture");
    let resource = root.path().join("scripts.dat");
    let mut bytes = vec![0; 131072];
    fs::write(&resource, &bytes).expect("resource");
    let entry = root.path().join("adapter.py");
    fs::write(&entry, r#"import json,sys
r=json.load(sys.stdin)
out=dict(protocolVersion=1,success=True)
if r.get('probeRanges'):
    out['probe']=dict(engineId='format',adapterId='template.format',adapterVersion='1',description='format',requiredFiles=['scripts.dat'])
else:
    out['probeReads']=[dict(path='scripts.dat',offset=131056,length=16)]
with open(r['responseFile'],'w',encoding='utf-8') as output: json.dump(out,output)
"#).expect("adapter");
    let adapter = AdapterHandle::Python {
        entry,
        package_directory: None,
        id: "template.format".into(),
        version: "1".into(),
    };
    let resources = ["scripts.dat".into()];
    let cancellation = CancellationToken::new();
    let (first_probe, first) = service
        .probe_bounded_with_evidence(&adapter, root.path(), &resources, &cancellation)
        .await
        .expect("first probe");
    let (_, repeated) = service
        .probe_bounded_with_evidence(&adapter, root.path(), &resources, &cancellation)
        .await
        .expect("repeated probe");
    assert_eq!(first, repeated, "temporary paths must not affect evidence");
    assert_eq!(first["readBytes"], 65_552);
    assert_eq!(first["ranges"].as_array().unwrap().len(), 2);
    bytes[131071] = 1;
    fs::write(&resource, &bytes).expect("same-length change");
    let (next_probe, next) = service
        .probe_bounded_with_evidence(&adapter, root.path(), &resources, &cancellation)
        .await
        .expect("changed probe");
    assert_eq!(
        first_probe.unwrap().required_files,
        next_probe.unwrap().required_files,
    );
    assert_ne!(first, next, "changed probe inputs must invalidate evidence");
}

#[tokio::test]
async fn probe_ranges_remain_read_only_across_local_rounds() {
    let Some(service) = service() else {
        return;
    };
    let root = tempfile::tempdir().expect("fixture");
    fs::write(root.path().join("scripts.dat"), vec![0; 131072]).expect("resource");
    let entry = root.path().join("adapter.py");
    fs::write(&entry,r#"import json,sys
from pathlib import Path
r=json.load(sys.stdin)
out=dict(protocolVersion=1,success=True)
if r.get('probeRanges'):
    p=r['probeRanges'][0]
    try:
        Path(p['dataPath']).write_bytes(b'x'*p['length'])
    except PermissionError:
        out.update(success=False,error='只读探测片段禁止写入。')
    else:
        out['probe']=dict(engineId='format',adapterId='template.format',adapterVersion='1',description='format',requiredFiles=['scripts.dat'])
else:
    out['probeReads']=[dict(path='scripts.dat',offset=131056,length=16)]
with open(r['responseFile'],'w',encoding='utf-8') as output: json.dump(out,output)
"#).expect("adapter");
    let adapter = AdapterHandle::Python {
        entry,
        package_directory: None,
        id: "template.format".into(),
        version: "1".into(),
    };
    for isolated in [false, true] {
        let result = service
            .clone()
            .with_execution_isolation(isolated)
            .probe_bounded(
                &adapter,
                root.path(),
                &["scripts.dat".into()],
                &CancellationToken::new(),
            )
            .await;
        assert!(
            matches!(&result,Err(EngineError::Rejected(message)) if message.contains("只读探测片段")),
            "{result:?}"
        );
    }
    assert_eq!(
        fs::read(root.path().join("scripts.dat")).expect("original"),
        vec![0; 131072]
    );
}

#[tokio::test]
async fn rejected_extraction_cannot_hide_changed_source_bytes() {
    let Some(service) = service() else {
        return;
    };
    let root = tempfile::tempdir().expect("fixture");
    let source = root.path().join("source");
    fs::create_dir(&source).expect("source");
    fs::write(source.join("scripts.dat"), b"original").expect("resource");
    let entry = root.path().join("adapter.py");
    fs::write(
        &entry,
        r#"import json,sys
from pathlib import Path
r=json.load(sys.stdin)
(Path(r['sourceDirectory'])/'scripts.dat').write_bytes(b'changed')
Path(r['responseFile']).write_text(json.dumps(dict(protocolVersion=1,success=False,error='unsupported layout')),encoding='utf8')
"#,
    )
    .expect("adapter");
    let adapter = AdapterHandle::Python {
        entry,
        package_directory: None,
        id: "engine.fixture".into(),
        version: "1".into(),
    };
    let mut request = AdapterRequest::new("extract", &source);
    request.resource_files = Some(vec!["scripts.dat".into()]);
    let error = service
        .execute(&adapter, &request, &CancellationToken::new())
        .await
        .expect_err("source mutation is fatal even when extraction is rejected");
    assert!(error.to_string().contains("read-only"), "{error}");
    assert_eq!(fs::read(source.join("scripts.dat")).unwrap(), b"original");
}

#[tokio::test]
async fn member_readback_reaches_only_the_matching_build_validator() {
    let Some(service) = service() else { return };
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    let output = root.path().join("output");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&output).unwrap();
    fs::write(source.join("scene"), b"source").unwrap();
    let entry = root.path().join("adapter.py");
    fs::write(
        &entry,
        r#"import json, sys
from pathlib import Path
r = json.load(sys.stdin)
if r['operation'] == 'build':
    (Path(r['outputDirectory']) / 'scene').write_bytes(b'patch')
    result = dict(build=dict(files=['scene'], memberReadback={'version': 1}))
else:
    assert (r.get('memberReadback') == {'version': 1}) == r['expectRecord']
    result = dict(validation=dict(passed=True, issues=[], runtimeStatus='not-tested'))
Path(r['responseFile']).write_text(json.dumps(dict(protocolVersion=1, success=True, **result)))
"#,
    )
    .unwrap();
    let adapter = AdapterHandle::Python {
        entry,
        package_directory: None,
        id: "engine.fixture".into(),
        version: "1".into(),
    };
    let mut request = AdapterRequest::new("build", &source);
    request.resource_files = Some(vec!["scene".into()]);
    request.output_directory = Some(output);
    let token = CancellationToken::new();
    let build = service
        .execute(&adapter, &request, &token)
        .await
        .unwrap()
        .build
        .unwrap();
    request.operation = OP_VALIDATE.into();
    build.set_output_context(&mut request);
    request.extra.insert("expectRecord".into(), json!(true));
    service.execute(&adapter, &request, &token).await.unwrap();
    fs::write(source.join("scene"), b"new source").unwrap();
    request.extra.insert("expectRecord".into(), json!(false));
    service.execute(&adapter, &request, &token).await.unwrap();
}

#[tokio::test]
async fn successful_validation_cannot_accept_a_changed_patch() {
    let Some(service) = service() else {
        return;
    };
    let root = tempfile::tempdir().expect("fixture");
    let source = root.path().join("source");
    let output = root.path().join("output");
    fs::create_dir_all(&source).expect("source");
    fs::create_dir_all(&output).expect("output");
    fs::write(source.join("scripts.dat"), b"original").expect("resource");
    fs::write(output.join("scripts.dat"), b"translated").expect("patch");
    let extracted_hashes = directory_hashes(&output).expect("extraction baseline");
    let entry = root.path().join("adapter.py");
    fs::write(&entry,r#"import json,sys
from pathlib import Path
r=json.load(sys.stdin)
(Path(r['outputDirectory'])/'scripts.dat').write_bytes(b'changed during validation')
with open(r['responseFile'],'w',encoding='utf-8') as output:
    json.dump(dict(protocolVersion=1,success=True,validation=dict(passed=True,issues=[],runtimeStatus='not-tested')),output)
"#).expect("adapter");
    let adapter = AdapterHandle::Python {
        entry: entry.clone(),
        package_directory: None,
        id: "template.format".into(),
        version: "1".into(),
    };
    let mut request = AdapterRequest::new("validate", source);
    request.resource_files = Some(vec!["scripts.dat".into()]);
    request.output_directory = Some(output);
    let result = service
        .execute(&adapter, &request, &CancellationToken::new())
        .await;
    assert!(
        matches!(result,Err(EngineError::Rejected(message)) if message.contains("校验期间修改了补丁"))
    );
    // A read-only validator must also reject bytes changed since the reused extraction.
    let readonly = fs::read_to_string(&entry).unwrap().replace(
        "(Path(r['outputDirectory'])/'scripts.dat').write_bytes(b'changed during validation')",
        "",
    );
    fs::write(&entry, readonly).unwrap();
    let result = service
        .execute_with_hashes(
            &adapter,
            &request,
            None,
            Some(&extracted_hashes),
            &CancellationToken::new(),
        )
        .await;
    assert!(
        matches!(result,Err(EngineError::Rejected(message)) if message.contains("校验期间修改了补丁"))
    );
}

#[tokio::test]
async fn siglus_package_resolves_the_installed_archive_without_its_old_archive() {
    let root = tempfile::tempdir().unwrap();
    let tools = ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let shared = root.path().join("shared");
    let service =
        EngineService::new(tools.asset_root().to_path_buf(), tools).with_shared_directory(shared);
    let current = service
        .current_reference_for_kind(ReferenceKind::of(&json!({"kind":"siglus"})).unwrap())
        .unwrap();
    let package = root.path().join("package");
    let python: Value = read_json(&service.tools.root.join("python/runtime.json")).unwrap();
    let old = json!({"reference":{"kind":"siglus","revision":"0".repeat(40),"librarySha256":"1".repeat(64)},
                     "pythonVersion":"3.14.10","pythonSha256":python["archiveSha256"]});
    write_json(&package.join(ENGINE_REFERENCE_PIN), &old).unwrap();
    let paths = service
        .tool_paths_checked(Some(&package), true, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(paths.library.unwrap().pin, current);
    assert_eq!(
        read_json::<Value>(&package.join(ENGINE_REFERENCE_PIN)).unwrap(),
        old
    );
}

#[tokio::test]
async fn package_fingerprints_follow_the_current_installed_library() {
    let root = tempfile::tempdir().unwrap();
    let tools = ToolPaths::new(root.path().join("tools"));
    let installed = tools.root.join(ENGINE_TOOLS_DIR);
    let shared = root.path().join("shared");
    let service = EngineService::new(root.path(), tools).with_shared_directory(shared.clone());
    let package = root.path().join("package");
    let receipt = json!({"reference":{"revision":"0".repeat(40),"librarySha256":"1".repeat(64)}});
    write_json(&package.join(ENGINE_REFERENCE_PIN), &receipt).unwrap();
    write_json(&shared.join("current.json"), &receipt["reference"]).unwrap();
    let manifest: PackageManifest =
        serde_json::from_value(json!({"id":"engine.fixture","version":"1","manifestVersion":4}))
            .unwrap();
    let adapter = AdapterHandle::Python {
        id: manifest.id.clone(),
        version: manifest.version.clone(),
        entry: package.join("src/adapter.py"),
        package_directory: Some(package.clone()),
    };
    let token = CancellationToken::new();
    let mut previous = None;
    for (revision, bytes) in [
        ("a".repeat(40), b"first".as_slice()),
        ("b".repeat(40), b"second".as_slice()),
    ] {
        let path = installed
            .join("references")
            .join(&revision)
            .join("library.zip");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        let current = json!({"revision":revision,"librarySha256":hash_file(&path).unwrap()});
        write_json(&installed.join("current.json"), &current).unwrap();
        let fingerprints = (
            service
                .verification_package_hash(&manifest, &package)
                .unwrap(),
            service
                .patch_builder_fingerprint(&adapter, &token)
                .await
                .unwrap(),
        );
        assert_ne!(previous.as_ref(), Some(&fingerprints));
        previous = Some(fingerprints);
        assert_eq!(service.current_reference().unwrap(), current);
        assert_eq!(
            read_json::<Value>(&package.join(ENGINE_REFERENCE_PIN)).unwrap(),
            receipt
        );
        fs::write(&path, b"corrupted library").unwrap();
        assert!(
            service
                .reference_library_checked(&current, true)
                .await
                .is_err()
        );
    }
    fs::remove_file(installed.join("current.json")).unwrap();
    assert!(service.current_reference().is_err());
}

#[tokio::test]
async fn explicit_package_verification_always_rehashes_pinned_runtime_files() {
    let root = tempfile::tempdir().expect("fixture");
    let tools_root = root.path().join("tools");
    let python_root = tools_root.join("python");
    let package = root.path().join("pkg");
    fs::create_dir_all(&python_root).expect("python");
    fs::create_dir_all(package.join("tools")).expect("pkg tools");

    let runtime_file = python_root.join("python314.dll");
    fs::write(&runtime_file, b"tampered-runtime-bytes").expect("runtime file");
    let expected_digest = gamel10n_translation::files::hash_bytes(b"original-runtime-bytes");
    let stamp = file_stamp(&runtime_file).expect("stamp");
    file_hash_cache()
        .lock()
        .expect("cache")
        .insert(runtime_file.clone(), (stamp, expected_digest.clone()));

    // Normal cached lookup still trusts matching metadata, simulating preserved mtime/len.
    assert_eq!(
        verified_file_hash(&runtime_file, false).expect("cached"),
        expected_digest
    );

    let revision = "0123456789abcdef0123456789abcdef01234567";
    let library = tools_root
        .join("engine-tools/references")
        .join(revision)
        .join("library.zip");
    fs::create_dir_all(library.parent().expect("lib dir")).expect("create lib dir");
    fs::write(&library, b"zip-content").expect("library");
    let library_sha = hash_file(&library).expect("library sha");
    write_json(
        &tools_root.join("engine-tools/current.json"),
        &json!({"revision":revision,"librarySha256":library_sha}),
    )
    .unwrap();

    write_json(
        &python_root.join("runtime.json"),
        &json!({
            "archiveSha256": "archive-sha",
            "files": { "python314.dll": expected_digest },
        }),
    )
    .expect("runtime.json");
    write_json(
        &package.join("tools/engine-reference.json"),
        &json!({
            "pythonSha256": "archive-sha",
            "pythonVersion": "3.14.10",
            "reference": {
                "revision": revision,
                "librarySha256": library_sha,
            },
        }),
    )
    .expect("engine-reference.json");
    fs::create_dir_all(package.join("src")).expect("pkg src");
    let entry = package.join("src/adapter.py");
    fs::write(&entry, "print('ok')\n").expect("adapter");
    let entry_sha = hash_file(&entry).expect("entry sha");
    write_json(
        &package.join("package.json"),
        &json!({
            "manifestVersion": 4,
            "protocolVersion": 1,
            "id": "test.pkg",
            "version": "1.0.0",
            "packageFiles": { "src/adapter.py": entry_sha },
        }),
    )
    .expect("package.json");

    let service = EngineService::new(root.path(), ToolPaths::new(tools_root));
    let error = service
        .verify_package(&package, &CancellationToken::new())
        .await
        .expect_err("explicit verify_package must rehash instead of trusting stale cache");
    assert!(
        matches!(error, EngineError::Rejected(ref message) if message.contains("共享 Python 文件已变化")),
        "unexpected error: {error}"
    );
    // Rehash also refreshed the cache with the actual on-disk digest.
    let actual_runtime_sha = gamel10n_translation::files::hash_bytes(b"tampered-runtime-bytes");
    assert_eq!(
        verified_file_hash(&runtime_file, false).expect("refreshed"),
        actual_runtime_sha
    );

    // Also verify library.zip bypasses a stale cache entry during verify_package.
    write_json(
        &python_root.join("runtime.json"),
        &json!({
            "archiveSha256": "archive-sha",
            "files": { "python314.dll": actual_runtime_sha },
        }),
    )
    .expect("updated runtime.json");
    fs::write(&library, b"tampered-zip").expect("tampered library");
    let lib_stamp = file_stamp(&library).expect("lib stamp");
    file_hash_cache()
        .lock()
        .expect("cache")
        .insert(library.clone(), (lib_stamp, library_sha));
    let lib_error = service
        .verify_package(&package, &CancellationToken::new())
        .await
        .expect_err("explicit verify_package must rehash library.zip");
    assert!(
        matches!(lib_error, EngineError::Rejected(ref message) if message.contains("共享引擎工具库内容已变化")),
        "unexpected library error: {lib_error}"
    );
}

#[test]
fn shared_helper_dir_reuses_directory_and_cleans_up_on_drop() {
    let dir_path = {
        let shared = SharedHelperDir::new();
        let cloned = shared.clone();
        let (first_dir, first_helper) = shared.ensure_scripts("a", "b").expect("init");
        let (second_dir, second_helper) = cloned.ensure_scripts("a", "b").expect("reuse");
        assert_eq!(first_dir, second_dir);
        assert_eq!(first_helper, second_helper);
        assert!(first_helper.is_file());
        assert!(first_dir.join("readonly_inputs.py").is_file());
        first_dir
    };
    assert!(
        !dir_path.exists(),
        "shared helper temp directory should be deleted when its last owner drops"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn smil_probe_rejection_falls_through_to_other_packages() {
    let root = tempfile::tempdir().expect("fixture");
    let game = root.path().join("game");
    let package = root.path().join("package");
    let tools_root = root.path().join("tools");
    fs::create_dir_all(&game).expect("game");
    fs::create_dir_all(package.join("src")).expect("package");
    let tools = ToolPaths::new(tools_root);
    fs::create_dir_all(tools.python().parent().expect("python dir")).expect("python dir");
    std::os::unix::fs::symlink("/usr/bin/python3", tools.python()).expect("symlink python");
    fs::write(game.join("data.xp3"), b"XP3\r\n \n\x1a\x8bg\x01corrupt").expect("xp3");
    fs::write(game.join("text.json"), "[\"one\"]").expect("json");
    let entry = package.join("src/adapter.py");
    fs::write(&entry, include_str!("../../tests/fixtures/json_adapter.py")).expect("adapter");
    write_json(
        &package.join("package.json"),
        &json!({
            "id": "engine.fixture", "version": "1", "manifestVersion": 4,
            "protocolVersion": 1, "resourcePatterns": ["*.json"],
            "packageFiles": {"src/adapter.py": hash_file(&entry).expect("hash")}
        }),
    )
    .expect("manifest");
    // Omit the shared reference library so BuiltinKirikiriSmil probe returns Rejected;
    // discovery must record a diagnostic and continue to the matching package.
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let service =
        EngineService::new(&repo, tools).with_shared_directory(root.path().join("shared"));
    let discovered = service
        .discover(&game, &[package], &CancellationToken::new(), None)
        .await
        .expect("smil failure must not abort discovery");
    assert_eq!(discovered.adapter.expect("fallback").id(), "engine.fixture");
    assert!(
        discovered
            .diagnostics
            .iter()
            .any(|message| message.contains("engine.kirikiri-smil-smile")),
        "{:?}",
        discovered.diagnostics
    );
}

#[tokio::test]
async fn incomplete_inventory_skips_implicit_native_discovery_with_diagnostic() {
    let root = tempfile::tempdir().expect("fixture");
    let game = root.path().join("game");
    fs::create_dir_all(&game).expect("game");
    fs::write(game.join("story.txt"), "hello").expect("story");
    let mut inventory = Inventory::scan(&game).expect("scan");
    inventory.complete = false;
    let service = EngineService::new(root.path(), ToolPaths::new(root.path().join("tools")));
    let discovered = service
        .discover_with_inventory(&game, &[], &inventory, &CancellationToken::new(), None)
        .await
        .expect("incomplete inventory must degrade instead of aborting discovery");
    assert!(discovered.adapter.is_none());
    assert_eq!(discovered.diagnostics.len(), 1);
    assert!(
        discovered.diagnostics[0].contains("资源目录扫描不完整"),
        "{:?}",
        discovered.diagnostics
    );
}
