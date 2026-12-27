use super::*;
use super::{adaptation::resolve_adaptation_objective, sources::adaptation_inputs};
use crate::{
    application::CachedAnalysis,
    patching::{PATCHES_DIR, PAYLOAD_DIRECTORY, PatchInstaller, build_manifest},
};
use gamel10n_engines::protocol::{AdapterRequest, OP_BUILD, OP_VALIDATE};
use gamel10n_translation::files::{hash_file, hash_json, hash_text, write_json};

#[test]
fn patch_fingerprint_preserves_v4_json_with_and_without_optional_fields() {
    let sources = BTreeMap::from([("a".into(), "1".into()), ("b".into(), "2".into())]);
    let texts = BTreeMap::from([
        ("z".into(), "長い訳文".repeat(4096)),
        ("a\"\\\n".into(), "对白\t🎲\u{0}".into()),
    ]);
    let mut input = PatchFingerprint {
        adapter: json!({"id":"adapter","version":"2"}),
        sources: &sources,
        texts: &texts,
        version: PATCH_FINGERPRINT_VERSION,
        builder: None,
        additional_text_copies: None,
        shared_text_aliases: None,
        target_language: None,
        resource_order: None,
        context: BTreeMap::new(),
    };
    let mut legacy = json!({
        "adapter": input.adapter, "sources": sources, "texts": texts, "version": 4
    });
    assert_eq!(hash_json(&input).unwrap(), hash_text(&legacy.to_string()));

    let aliases = ["alias".into()];
    let order = ["b".into(), "a".into()];
    input.builder = Some("builder".into());
    input.additional_text_copies = Some(2);
    input.shared_text_aliases = Some(&aliases);
    input.target_language = Some("zh-CN");
    input.resource_order = Some(&order);
    input.context = BTreeMap::from([
        ("originalExecutable".into(), json!("game.exe")),
        ("buildHints".into(), json!({"usesTargetLanguage":true})),
    ]);
    legacy["builder"] = json!("builder");
    legacy["additionalTextCopies"] = json!(2);
    legacy["sharedTextAliases"] = json!(aliases);
    legacy["targetLanguage"] = json!("zh-CN");
    legacy["resourceOrder"] = json!(order);
    legacy["buildHints"] = json!({"usesTargetLanguage":true});
    legacy["originalExecutable"] = json!("game.exe");
    assert_eq!(hash_json(&input).unwrap(), hash_text(&legacy.to_string()));
}

#[tokio::test]
async fn repair_request_compares_the_last_tested_patch_after_reinstallation() {
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    fs::write(game.join("dialogue"), b"original").unwrap();
    let app = Application::open(root.path().join("data"), &crate::ToolPaths::development())
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    let dir = app.project_directory(&project.id).unwrap();
    let installer = PatchInstaller::new(&dir);
    for build in ["before", "current", "untested"] {
        let patch = dir.join(PATCHES_DIR).join(build);
        let files = patch.join(PAYLOAD_DIRECTORY);
        fs::create_dir_all(&files).unwrap();
        fs::write(files.join("dialogue"), b"translated").unwrap();
        if build == "current" {
            fs::write(files.join("face.ttf"), b"font").unwrap();
        }
        build_manifest(&patch, &BTreeMap::new()).unwrap();
        if build == "before" {
            installer
                .record_runtime_test(&patch, TEST_STATUS_FAILED, "Launches with missing glyphs")
                .unwrap();
        } else if build == "current" {
            write_json(
                &dir.join(LATEST_PATCH_RESULT_FILE),
                &json!({"patchDirectory":patch}),
            )
            .unwrap();
            installer.install(&game, &patch).unwrap();
        }
    }
    let current = dir.join(PATCHES_DIR).join("current");
    let earlier = installer
        .read_journal(&game)
        .unwrap()
        .installation_evidence(&current);
    let session = dir.join(ADAPTATION_SESSION_PATH);
    write_json(&session, &json!({"gameId":project.id,"gameDirectory":game,"objective":"Repair",
        "userInstruction":"Crash on launch","repairPatch":{"patchId":"current","installation":earlier}})).unwrap();
    installer.install(&game, &current).unwrap();
    let (endpoint, server) =
        local_analysis_responses(vec![(401, json!({"error":{"message":"unauthorized"}}))]).await;
    use_local_analysis(&app, endpoint).await;
    let _ = app
        .adapt_with_issue(
            &project.id,
            "Crash on launch".into(),
            Some(AdaptationObjective::Repair),
            Some(RepairIssue::Crash),
        )
        .await;
    let requests = server.await;
    assert_eq!(requests.len(), 1);
    let saved: Value = read_json(&session).unwrap();
    let comparison = &saved["repairPatch"]["comparison"];
    assert_eq!(comparison["previousReport"]["patchId"], "before");
    assert_eq!(
        comparison["previousReport"]["feedback"],
        "Launches with missing glyphs"
    );
    assert_eq!(
        comparison["earlierInstallationOfSamePatch"],
        earlier["installedAt"]
    );
    assert_eq!(
        comparison["fileChangesSincePreviousReport"]["paths"],
        json!([{"path":"face.ttf","change":"added"}])
    );
    assert!(
        requests[0]
            .to_string()
            .contains("fileChangesSincePreviousReport")
    );
    installer.install(&game, &current).unwrap();
    let latest = installer
        .read_journal(&game)
        .unwrap()
        .installed_patch
        .unwrap();
    let resumed =
        crate::repair_history::comparison(&dir, &game, &project.id, &saved["repairPatch"]).unwrap();
    assert_eq!(
        resumed["earlierInstallationOfSamePatch"],
        earlier["installedAt"]
    );
    assert_eq!(
        resumed["laterInstallationOfSamePatch"],
        json!(latest.installed_at)
    );
    assert_eq!(resumed["previousReport"], comparison["previousReport"]);
}

#[tokio::test]
async fn repair_feedback_keeps_the_tested_build_and_its_installation() {
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    let app = Application::open(root.path().join("data"), &crate::ToolPaths::new("missing"))
        .await
        .unwrap();
    let mut project = app.add_project(&game).await.unwrap();
    let id = &project.id;
    let adapter = json!({"adapterId":"engine.fixture","version":"1"});
    project.extra.insert(
        "analysis".into(),
        json!({"adapterId":"engine.fixture","adapterVersion":"1"}),
    );
    app.store.save(&project).await.unwrap();
    let directory = app.project_directory(id).unwrap();
    let installer = PatchInstaller::new(&directory);
    for build in ["installed", "latest"] {
        let patch = directory.join(PATCHES_DIR).join(build);
        fs::create_dir_all(patch.join(PAYLOAD_DIRECTORY)).unwrap();
        fs::write(patch.join(PAYLOAD_DIRECTORY).join("dialogue"), build).unwrap();
        build_manifest(&patch, &BTreeMap::new()).unwrap();
        let result = json!({"patchDirectory":patch,"adapterVersionRef":adapter});
        write_json(&directory.join(LATEST_PATCH_RESULT_FILE), &result).unwrap();
        write_json(
            &patch.with_file_name(format!("{build}{PATCH_RESULT_SUFFIX}")),
            &result,
        )
        .unwrap();
        write_json(
            &patch.with_file_name(format!("{build}{PATCH_TEXTS_SUFFIX}")),
            &json!({"line":build}),
        )
        .unwrap();
        if build == "installed" {
            installer.install(&game, &patch).unwrap();
        }
    }
    let installed = app.installed_feedback_patch(id).await.unwrap().unwrap();
    let mut legacy = installer.read_journal(&game).unwrap();
    legacy.installed_patch = None;
    assert_eq!(
        legacy.installation_evidence(&installed.patch_directory),
        json!({"status":"journalMatchesPatchFiles"})
    );
    assert_eq!(
        legacy.installation_evidence(&directory.join(PATCHES_DIR).join("latest"))["status"],
        "unconfirmed"
    );
    legacy.extra.insert("launchPending".into(), json!(true));
    assert_eq!(
        legacy.installation_evidence(&installed.patch_directory)["status"],
        "incomplete"
    );
    let notes = "游戏崩溃（进入剧情或显示对白时）";
    assert!(
        app.record_patch_feedback(id, &installed.patch_directory, TEST_STATUS_FAILED, notes)
            .await
            .unwrap()
            .can_repair_current
    );
    let receipt = installer
        .read_journal(&game)
        .unwrap()
        .installed_patch
        .unwrap();
    installer.restore(&game).unwrap();
    assert!(app.installed_feedback_patch(id).await.unwrap().is_none());
    let reported = app.store.get(id).await.unwrap();
    let mut translations = None;
    let evidence = app
        .repair_patch_evidence(&reported, None, &mut translations)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reported.extra["adapterRepairNotes"], notes);
    assert_eq!(evidence["patchId"], "installed");
    let originals = BTreeMap::from([
        ("Dialogue".into(), game.join("original-dialogue")),
        ("game.exe".into(), game.join("game.exe")),
    ]);
    let files = app.reported_patch_files(id, &evidence, &originals).unwrap();
    assert_eq!(fs::read_to_string(&files["Dialogue"]).unwrap(), "installed");
    assert_eq!(files["game.exe"], originals["game.exe"]);
    assert_eq!(evidence["runtimeStatus"], TEST_STATUS_FAILED);
    assert_eq!(
        evidence["installation"]["installedAt"],
        json!(receipt.installed_at)
    );
    assert_eq!(
        translations.unwrap().0,
        installed
            .patch_directory
            .with_file_name(format!("installed{PATCH_TEXTS_SUFFIX}"))
    );
}

fn baseline_analysis(project: &Path) -> crate::application::ResidentAnalysis {
    let source = project.join("sources/baseline");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("data.bin"), b"original").unwrap();
    StoredAnalysis {
        schema_version: 1,
        coverage_pending: false,
        fixed_output_encoding: None,
        format: "fixture".into(),
        source_directory: source,
        resource_files: vec!["data.bin".into()],
        source_hashes: BTreeMap::from([("data.bin".into(), hash_text("original"))]),
        extraction: Arc::new(gamel10n_engines::protocol::ExtractionResult {
            units: vec![],
            warnings: vec![],
        }),
        adapter: None,
        probe: None,
    }
}

#[tokio::test]
async fn explicit_native_extraction_recovers_a_damaged_extraction_cache() {
    let tools = crate::ToolPaths::development();
    if !tools.vntextpatch().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    fs::write(game.join("script.rpy"), "label start:\n    \"Hello\"\n").unwrap();
    let app = Application::open(root.path().join("data"), &tools)
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    let path = app
        .project_directory(&project.id)
        .unwrap()
        .join(NATIVE_EXTRACTION_FILE);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"invalid JSON").unwrap();
    assert_eq!(app.extract_native(&project.id, "Renpy").await.unwrap(), 1);
    let restored: StoredAnalysis = read_json(&path).unwrap();
    assert_eq!(restored.extraction.units[0].source_text, "Hello");
}

#[tokio::test]
async fn legacy_snapshot_restores_the_native_worker_adapter_id() {
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    let app = Application::open(root.path().join("data"), &crate::ToolPaths::development())
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    let directory = app.project_directory(&project.id).unwrap();
    let saved = baseline_analysis(&directory);
    write_json(
        &directory.join("source.json"),
        &json!({
            "directory":"sources/baseline",
            "probe":{"engineId":"Renpy","adapterId":"vntextpatch-renpy","adapterVersion":"1.0.1",
                "description":"Ren'Py","requiredFiles":["data.bin"]},
            "files":[{"relativePath":"data.bin","sha256":saved.source_hashes["data.bin"]}],
        }),
    )
    .unwrap();
    let cache = Arc::new(CachedAnalysis::Legacy(Arc::unwrap_or_clone(
        saved.extraction,
    )));
    let (adapter, _, files, hashes, probe) = app
        .build_source(&project.id, &cache, &CancellationToken::new())
        .await
        .unwrap();
    assert!(matches!(adapter, AdapterHandle::Native { format } if format == "Renpy"));
    assert_eq!(files, ["data.bin"]);
    assert_eq!(hashes, saved.source_hashes);
    assert_eq!(probe.unwrap().adapter_id, "vntextpatch-renpy");
}

#[test]
fn adaptation_inputs_prefer_baseline_and_exclude_installed_additions_and_backups() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    fs::write(game.join("data.bin"), b"original").unwrap();
    fs::write(game.join("other.bin"), b"other original").unwrap();
    let baseline = baseline_analysis(&project);
    let patch = project.join("patch");
    fs::create_dir_all(patch.join(PAYLOAD_DIRECTORY)).unwrap();
    for name in ["data.bin", "other.bin", "addon.bin"] {
        fs::write(patch.join(PAYLOAD_DIRECTORY).join(name), b"translated").unwrap();
    }
    build_manifest(&patch, &BTreeMap::new()).unwrap();
    let installer = PatchInstaller::new(&project);
    installer.install(&game, &patch).unwrap();
    fs::remove_file(game.join("data.bin.bak")).unwrap();
    let journal = fs::read(installer.journal_path()).unwrap();

    let inputs = adaptation_inputs(
        &project,
        &game,
        Some(&baseline),
        &CancellationToken::new(),
        None,
    )
    .unwrap();
    assert_eq!(
        inputs.file(&game, "data.bin").unwrap(),
        baseline.source_directory.join("data.bin")
    );
    assert_eq!(inputs.hashes["data.bin"], hash_text("original"));
    assert!(Arc::ptr_eq(
        &inputs.baseline_extraction.upgrade().unwrap(),
        &baseline.extraction
    ));
    assert_eq!(
        inputs.file(&game, "other.bin").unwrap(),
        game.join("other.bin.bak")
    );
    assert!(inputs.excludes("addon.bin"));
    assert!(inputs.excludes("data.bin.bak"));
    assert!(inputs.excludes("other.bin.bak"));
    let inventory = inputs.inventory(Inventory::scan(&game).unwrap()).unwrap();
    assert_eq!(
        inventory
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>(),
        ["data.bin", "other.bin"]
    );
    assert_eq!(fs::read(game.join("data.bin")).unwrap(), b"translated");
    assert_eq!(
        fs::read(game.join("other.bin.bak")).unwrap(),
        b"other original"
    );
    assert!(!game.join("data.bin.bak").exists());
    assert_eq!(fs::read(installer.journal_path()).unwrap(), journal);
}

#[test]
fn missing_baseline_file_binds_only_matching_original_without_restoring_snapshot() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    fs::write(game.join("data.bin"), b"original").unwrap();
    let mut baseline = baseline_analysis(&project);
    baseline.source_hashes = BTreeMap::from([(
        "DATA.BIN".into(),
        hash_text("original").to_ascii_uppercase(),
    )]);
    let snapshot = baseline.source_directory.join("data.bin");
    fs::remove_file(&snapshot).unwrap();
    let token = CancellationToken::new();

    let inputs = adaptation_inputs(&project, &game, Some(&baseline), &token, None).unwrap();
    assert_eq!(
        inputs.file(&game, "data.bin").unwrap(),
        game.join("data.bin")
    );
    assert!(!snapshot.exists());
    fs::write(game.join("data.bin"), b"different bytes").unwrap();
    assert!(adaptation_inputs(&project, &game, Some(&baseline), &token, None).is_err());
    assert!(!snapshot.exists());
    assert_eq!(fs::read(game.join("data.bin")).unwrap(), b"different bytes");
}

#[test]
fn adaptation_inputs_reject_changed_snapshots_and_inconsistent_metadata() {
    for case in 0..8 {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let game = root.path().join("game");
        fs::create_dir(&game).unwrap();
        fs::write(game.join("data.bin"), b"original").unwrap();
        let mut baseline = baseline_analysis(&project);
        match case {
            0 => baseline.source_hashes.clear(),
            1 => baseline.resource_files.push("DATA.BIN".into()),
            2 => {
                baseline
                    .source_hashes
                    .insert("DATA.BIN".into(), hash_text("original"));
            }
            3 => baseline.resource_files = vec!["../data.bin".into()],
            4 => {
                baseline
                    .source_hashes
                    .insert("data.bin".into(), "invalid".into());
            }
            5 => baseline.source_directory = game.clone(),
            6 => baseline.source_directory = project.join("sources/../sources/baseline"),
            7 => fs::write(baseline.source_directory.join("data.bin"), b"changed").unwrap(),
            _ => unreachable!(),
        }
        assert!(
            adaptation_inputs(
                &project,
                &game,
                Some(&baseline),
                &CancellationToken::new(),
                None
            )
            .is_err(),
            "case {case}"
        );
        assert_eq!(fs::read(game.join("data.bin")).unwrap(), b"original");
    }
}

#[test]
fn referenced_sources_reject_changed_baselines_without_creating_snapshots() {
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    let project = root.path().join("project");
    fs::create_dir(&game).unwrap();
    fs::write(game.join("data.bin"), b"original").unwrap();
    let mut baseline = baseline_analysis(&project);
    baseline.schema_version = 2;
    baseline.source_directory = game.clone();
    fs::remove_dir_all(project.join("sources")).unwrap();
    let token = CancellationToken::new();
    let inputs = adaptation_inputs(&project, &game, Some(&baseline), &token, None).unwrap();
    let (source, hashes) = prepare_source(
        &project,
        &game,
        &baseline.resource_files,
        Some(&inputs),
        &token,
        None,
    )
    .unwrap();
    assert_eq!(hashes, baseline.source_hashes);
    assert!(!project.join("sources").exists());
    drop(source);
    fs::write(game.join("data.bin"), b"changed").unwrap();
    assert!(adaptation_inputs(&project, &game, Some(&baseline), &token, None).is_err());
    assert!(!project.join("sources").exists());
}

fn register_json_adapter(app: &Application, key: &str, script: &str) -> PathBuf {
    let package = app
        .data_directory()
        .join("extensions/packages")
        .join(format!("engine.{key}"))
        .join("1");
    fs::create_dir_all(package.join("src")).unwrap();
    let entry = package.join("src/adapter.py");
    fs::write(&entry, script).unwrap();
    write_json(&package.join("package.json"), &json!({
        "id":format!("engine.{key}"), "version":"1", "manifestVersion":4, "protocolVersion":1,
        "family":{"kind":"engine","key":key,"name":key},
        "resourcePatterns":["*.json"], "packageFiles":{"src/adapter.py":hash_file(&entry).unwrap()}
    })).unwrap();
    EngineCatalog::open(app.data_directory())
        .unwrap()
        .register_package(&package, None)
        .unwrap();
    package
}

async fn local_analysis_responses(
    responses: Vec<(u16, Value)>,
) -> (String, impl Future<Output = Vec<Value>>) {
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
        sync::oneshot,
    };

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(async move {
        let mut requests = Vec::new();
        let serve = async {
            for (status, response) in responses {
                let (connection, _) = listener.accept().await.unwrap();
                let mut connection = BufReader::new(connection);
                let mut header = String::new();
                let mut length = None;
                loop {
                    header.clear();
                    assert!(connection.read_line(&mut header).await.unwrap() > 0);
                    if header == "\r\n" {
                        break;
                    }
                    if let Some((name, value)) = header.split_once(':')
                        && name.eq_ignore_ascii_case("content-length")
                    {
                        length = Some(value.trim().parse().unwrap());
                    }
                }
                let mut bytes = vec![0; length.expect("request body length")];
                connection.read_exact(&mut bytes).await.unwrap();
                let request: Value = serde_json::from_slice(&bytes).unwrap();
                let streaming = request["stream"] == true;
                requests.push(request);
                let (content_type, body) = if status == 200 && streaming {
                    (
                        "text/event-stream",
                        format!("data: {response}\n\ndata: [DONE]\n\n"),
                    )
                } else {
                    ("application/json", response.to_string())
                };
                let response = format!(
                    "HTTP/1.1 {status} Test\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                connection
                    .get_mut()
                    .write_all(response.as_bytes())
                    .await
                    .unwrap();
            }
        };
        tokio::select! {
            () = serve => {}
            _ = stopped => {}
        }
        requests
    });
    (endpoint, async move {
        let _ = stop.send(());
        server.await.unwrap()
    })
}

fn analysis_tool(name: &str, args: Value) -> (u16, Value) {
    (
        200,
        json!({
            "id": name,
            "choices": [{"index":0,"finish_reason":"tool_calls","delta":{
                "role":"assistant","tool_calls":[{"index":0,"id":name,"type":"function",
                    "function":{"name":name,"arguments":args.to_string()}}]
            }}],
            "usage":{"prompt_tokens":100,"completion_tokens":20}
        }),
    )
}

async fn use_local_analysis(app: &Application, endpoint: String) {
    app.save_api_profile(
        crate::settings::ApiProfile {
            id: "local".into(),
            name: "Local fixture".into(),
            endpoint,
            model: "fixture".into(),
            protocol: "ChatCompletions".into(),
            ..Default::default()
        },
        Some(String::new()),
        false,
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn engine_review_estimates_zero_usage_and_rejects_an_over_budget_finish() {
    const BUDGET: u64 = 100_000;
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    let app = Application::open(root.path().join("data"), &crate::ToolPaths::new("missing"))
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    let directory = app.project_directory(&project.id).unwrap();
    // Unadapted or unfinished adaptation must not allow engine review.
    let unadapted_err = app.review_engine(&project.id).await.unwrap_err();
    assert!(
        unadapted_err
            .to_string()
            .contains("没有可用于总结的适配记录")
    );
    write_json(
        &directory.join("adaptation/current/session.json"),
        &json!({"lastStatus":"Incomplete"}),
    )
    .unwrap();
    let unfinished_err = app.review_engine(&project.id).await.unwrap_err();
    assert!(unfinished_err.to_string().contains("尚未完成适配"));

    let mut saved_project = app.open_project(&project.id).await.unwrap();
    saved_project
        .extra
        .insert("analysis".into(), json!({"unitCount": 1}));
    app.store.save(&saved_project).await.unwrap();
    let still_unfinished = app.review_engine(&project.id).await.unwrap_err();
    assert!(still_unfinished.to_string().contains("尚未完成适配"));

    write_json(
        &directory.join("adaptation/current/session.json"),
        &json!({"lastStatus":"Activated"}),
    )
    .unwrap();

    let response = |name: &str, arguments: Value, input_tokens: u64, output_tokens: u64| {
        let mut response = analysis_tool(name, arguments);
        response.1["usage"] =
            json!({"prompt_tokens":input_tokens,"completion_tokens":output_tokens});
        response
    };
    let (endpoint, server) = local_analysis_responses(vec![
        response("read_evidence", json!({"path":"overview"}), 0, 0),
        (408, json!({})),
        response(
            "finish_review",
            json!({"summary":"Review summary","improvement":null,"mainProgramSuggestions":[]}),
            BUDGET - 20,
            20,
        ),
    ])
    .await;
    use_local_analysis(&app, endpoint).await;
    app.save_defaults(Some("local".into()), vec![], BUDGET)
        .await
        .unwrap();

    let translation = app
        .begin(&project.id, "translate", "正在翻译。")
        .await
        .unwrap();
    let error = app.review_engine(&project.id).await.unwrap_err();
    let task = app.task_state(&project.id).await.unwrap();
    assert!(task.running && task.operation == "translate");
    assert!(!translation.is_cancelled());
    assert_eq!(
        app.review_state(&project.id).unwrap().succeeded,
        Some(false)
    );
    assert!(!directory.join("adaptation-progress.json").exists());
    assert!(error.to_string().contains("Token 预算不足"), "{error}");
    let requests = server.await;
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[1], requests[2]);
    let draft: Value = read_json(&directory.join("logs/engine-review-session.json")).unwrap();
    assert_eq!(draft["usage"]["estimated"], true);
    assert!(draft["usage"]["inputTokens"].as_u64().unwrap() > 0);
    assert!(draft["usage"]["outputTokens"].as_u64().unwrap() > 0);
    assert!(!directory.join("engine-review.json").exists());
}

#[tokio::test]
async fn moved_project_builds_with_its_exact_package_and_preserves_reviewed_edits() {
    // The child uses an isolated data-directory preference during the public relocation.
    const CHILD: &str = "GAMEL10N_TEST_RELOCATE_PROJECT";
    if std::env::var_os(CHILD).is_none() {
        let root = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "engine_tasks::tests::moved_project_builds_with_its_exact_package_and_preserves_reviewed_edits", "--nocapture"])
            .env(CHILD, root.path())
            .env(crate::projects::ENV_DATA_DIR, root.path().join("before"))
            .output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let root = PathBuf::from(std::env::var_os(CHILD).unwrap());
    let tools = crate::ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let old = root.join("before");
    let new = root.join("after");
    let game = root.join("game");
    fs::create_dir(&game).unwrap();
    fs::write(
        game.join("text.json"),
        serde_json::to_vec(&vec!["line"; SMALL_EXTRACTION_THRESHOLD]).unwrap(),
    )
    .unwrap();
    let app = Application::open(old.clone(), &tools).await.unwrap();
    app.save_execution_isolation(false).await.unwrap();
    let id = app.add_project(&game).await.unwrap().id;
    let script = include_str!("../../../engines/tests/fixtures/json_adapter.py");
    let package = register_json_adapter(&app, "fixture", script);
    app.recognize(&id).await.unwrap();
    app.save_translation_edit(&id, "0", "已校对译文".into(), true)
        .await
        .unwrap();
    let original = read_json::<Value>(
        &app.project_directory(&id)
            .unwrap()
            .join(NATIVE_EXTRACTION_FILE),
    )
    .unwrap();
    assert_eq!(
        original["adapter"],
        json!({"source":"package", "id":"engine.fixture", "version":"1",
        "manifestSha256": hash_file(&package.join("package.json")).unwrap()})
    );

    let first_build = app.generate_patch(&id, None, false).await.unwrap();
    let moved = app.relocate(&new, true, &tools).await.unwrap();
    drop(app);
    fs::rename(&old, root.join("archived-old-root")).unwrap();
    let built = moved.generate_patch(&id, None, false).await.unwrap();
    assert_eq!(built.file_name(), first_build.file_name());
    moved
        .save_translation_edit(&id, "1", "迁移后的译文".into(), true)
        .await
        .unwrap();
    let rebuilt = moved.generate_patch(&id, None, false).await.unwrap();
    assert_ne!(rebuilt.file_name(), first_build.file_name());
    let output: Vec<String> =
        read_json(&rebuilt.join(PAYLOAD_DIRECTORY).join("text.json")).unwrap();
    assert_eq!(&output[..2], &["已校对译文", "迁移后的译文"]);
    let dir = moved.project_directory(&id).unwrap();
    let local = new.join(package.strip_prefix(&old).unwrap());
    let manifest_path = local.join("package.json");
    let manifest = fs::read(&manifest_path).unwrap();
    let mut replaced: Value = serde_json::from_slice(&manifest).unwrap();
    replaced["description"] = json!("different publication with the same id and version");
    write_json(&manifest_path, &replaced).unwrap();
    assert!(
        moved
            .generate_patch(&id, None, false)
            .await
            .unwrap_err()
            .to_string()
            .contains("与提取时记录的清单不同")
    );
    fs::write(&manifest_path, &manifest).unwrap();
    fs::write(local.join("src/adapter.py"), "# replaced payload").unwrap();
    assert!(
        moved
            .generate_patch(&id, None, false)
            .await
            .unwrap_err()
            .to_string()
            .contains("适配器文件已变化")
    );
    fs::write(local.join("src/adapter.py"), script).unwrap();
    drop(moved);

    // Pre-reference snapshots may carry an absolute handle for a data root that is gone.
    let mut legacy = original;
    legacy["adapter"] = json!({"runtime":"python","package_directory":package,
        "entry":package.join("src/adapter.py"),"id":"engine.fixture","version":"1"});
    write_json(&dir.join(NATIVE_EXTRACTION_FILE), &legacy).unwrap();
    let reopened = Application::open(new, &tools).await.unwrap();
    let patch = reopened.generate_patch(&id, None, false).await.unwrap();
    let rebuilt: Vec<String> = read_json(&patch.join(PAYLOAD_DIRECTORY).join("text.json")).unwrap();
    assert_eq!(rebuilt, output);
    replaced["version"] = json!("2");
    write_json(&manifest_path, &replaced).unwrap();
    assert!(
        reopened
            .generate_patch(&id, None, false)
            .await
            .unwrap_err()
            .to_string()
            .contains("与提取时的适配器")
    );
    let row = reopened.workbench_row(&id, "0").await.unwrap();
    assert_eq!(row.text.as_deref(), Some("已校对译文"));
    assert!(row.reviewed);
}

#[tokio::test]
async fn repaired_legacy_extraction_keeps_its_source_and_translations_after_restart() {
    let tools = crate::ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    fs::write(game.join("text.json"), br#"["changed game"]"#).unwrap();
    let app = Application::open(root.path().join("data"), &tools)
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    let directory = app.project_directory(&project.id).unwrap();
    let source = directory.join("sources/original");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("text.json"), br#"["one","two"]"#).unwrap();
    let package = register_json_adapter(
        &app,
        "fixture",
        include_str!("../../../engines/tests/fixtures/json_adapter.py"),
    );
    let adapter = PackageManifest::load(&package)
        .unwrap()
        .handle(&package)
        .unwrap();
    let token = CancellationToken::new();
    let service = app.engine_service().unwrap();
    let probe = service
        .execute(&adapter, &AdapterRequest::new("probe", &source), &token)
        .await
        .unwrap()
        .probe
        .unwrap();
    let mut extract = AdapterRequest::new("extract", &source);
    extract.resource_files = Some(probe.required_files.clone());
    let extraction = service
        .execute(&adapter, &extract, &token)
        .await
        .unwrap()
        .extraction
        .unwrap();
    app.commit_analysis(
        &project.id,
        StoredAnalysis {
            schema_version: 1,
            coverage_pending: false,
            fixed_output_encoding: None,
            format: adapter.id().into(),
            source_directory: source.clone(),
            resource_files: probe.required_files.clone(),
            source_hashes: BTreeMap::from([(
                "text.json".into(),
                hash_file(&source.join("text.json")).unwrap(),
            )]),
            extraction: Arc::new(extraction),
            adapter: Some(crate::ExtractionAdapter::capture(&adapter).unwrap()),
            probe: Some(probe.clone()),
        },
    )
    .await
    .unwrap();
    app.save_translation_edit(&project.id, "0", "译文".into(), true)
        .await
        .unwrap();
    let baseline = app.cached_analysis(&project.id).await.unwrap().unwrap();
    let inputs = adaptation_inputs(
        &directory,
        &game,
        Some(baseline.native().unwrap()),
        &token,
        None,
    )
    .unwrap();
    app.extract_adapter(
        &project.id,
        adapter,
        probe,
        &token,
        ExtractionCoverage::Confirmed,
        PackageRegistration::Existing,
        None,
        Some(&inputs),
    )
    .await
    .unwrap();
    drop(app);

    let reopened = Application::open(root.path().join("data"), &tools)
        .await
        .unwrap();
    let stored = reopened
        .cached_analysis(&project.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.native().unwrap().source_directory, source);
    assert_eq!(
        reopened.open_project(&project.id).await.unwrap().extra["analysis"]["sourceMode"],
        "snapshot"
    );
    let patch = reopened
        .generate_patch(&project.id, None, false)
        .await
        .unwrap();
    let texts: Vec<String> = read_json(&patch.join(PAYLOAD_DIRECTORY).join("text.json")).unwrap();
    assert_eq!(texts, ["译文", "two"]);
    assert_eq!(
        fs::read(game.join("text.json")).unwrap(),
        br#"["changed game"]"#
    );
    assert_eq!(fs::read_dir(directory.join("sources")).unwrap().count(), 1);
}

#[tokio::test]
async fn language_sensitive_patches_use_the_selected_translations_language() {
    let tools = crate::ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    let lines = vec!["original"; SMALL_EXTRACTION_THRESHOLD];
    fs::write(game.join("text.json"), serde_json::to_vec(&lines).unwrap()).unwrap();
    let app = Application::open(root.path().join("data"), &tools)
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    let script = include_str!("../../../engines/tests/fixtures/json_adapter.py")
        .replace("requiredFiles=['text.json']", "requiredFiles=['text.json'], buildHints={'usesTargetLanguage': True}")
        .replace("out['build'] = dict(files=['text.json'], warnings=[])",
                 "out['build'] = dict(files=['text.json'], warnings=[r['targetLanguage']] if changed != data else [])");
    register_json_adapter(&app, "fixture", &script);
    assert!(matches!(
        app.recognize(&project.id).await.unwrap(),
        RecognitionResult::Extracted(_)
    ));
    let mut patches = Vec::new();
    for language in ["zh-Hans", "en"] {
        app.save_project_settings(&project.id, json!({"targetLanguage":language}))
            .await
            .unwrap();
        app.save_translation_edit(&project.id, "0", "ABC".into(), true)
            .await
            .unwrap();
        patches.push(app.generate_patch(&project.id, None, false).await.unwrap());
        let patch = app.latest_patch(&project.id).await.unwrap().unwrap();
        assert!(patch.warnings.iter().any(|warning| warning == language));
    }
    assert_ne!(patches[0], patches[1]);
}

#[tokio::test]
async fn patches_expand_shared_text_fields_and_reject_conflicting_selections() {
    let tools = crate::ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    let lines = vec!["original"; SMALL_EXTRACTION_THRESHOLD];
    let original = serde_json::to_vec(&lines).unwrap();
    fs::write(game.join("text.json"), &original).unwrap();
    let app = Application::open(root.path().join("data"), &tools)
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    let script = include_str!("../../../engines/tests/fixtures/json_adapter.py")
        .replace(
            "sourceText=value,context='stable',kind='dialogue')",
            "sourceText=value,context='stable',kind='dialogue',sharedTextGroup='message:1' if i<2 else None)",
        )
        .replace(
            "    changed = [",
            "    assert translations.get('0') == translations.get('1')\n    changed = [",
        );
    register_json_adapter(&app, "fixture", &script);
    assert!(matches!(
        app.recognize(&project.id).await.unwrap(),
        RecognitionResult::Extracted(SMALL_EXTRACTION_THRESHOLD)
    ));
    app.save_translation_edit(&project.id, "0", "甲".into(), true)
        .await
        .unwrap();
    app.save_translation_edit(&project.id, "1", "乙".into(), true)
        .await
        .unwrap();
    let trial = app
        .generate_patch(&project.id, Some(vec!["0".into()]), false)
        .await
        .unwrap();
    let patch = app.latest_patch(&project.id).await.unwrap().unwrap();
    assert_eq!(patch.translated_units, 2);
    assert!(patch.is_trial);
    assert_eq!(patch.extra["copiedUnitIds"], json!(["1"]));
    let texts = Application::read_patch_text_map(&trial, false)
        .unwrap()
        .unwrap();
    assert_eq!(texts["0"], "甲");
    assert_eq!(texts["1"], "甲");
    let patched: Vec<String> = read_json(&trial.join(PAYLOAD_DIRECTORY).join("text.json")).unwrap();
    assert_eq!(&patched[..2], ["甲", "甲"]);
    assert_eq!(
        app.workbench_row(&project.id, "1")
            .await
            .unwrap()
            .text
            .as_deref(),
        Some("乙")
    );
    let error = app
        .generate_patch(&project.id, None, false)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, CoreError::PatchTextLocation { unit_ids, .. } if unit_ids == &["0", "1"])
    );
    assert_eq!(
        app.task_state(&project.id)
            .await
            .unwrap()
            .patch_failure_unit_ids,
        ["0", "1"]
    );
    assert!(error.to_string().contains("text.json"));
    assert_eq!(
        app.latest_patch(&project.id)
            .await
            .unwrap()
            .unwrap()
            .patch_directory,
        trial
    );
    assert_eq!(fs::read(game.join("text.json")).unwrap(), original);
    app.save_translation_edit(&project.id, "1", "甲".into(), true)
        .await
        .unwrap();
    let full = app.generate_patch(&project.id, None, false).await.unwrap();
    assert_ne!(trial, full);
    let patch = app.latest_patch(&project.id).await.unwrap().unwrap();
    assert!(!patch.is_trial);
    assert_eq!(patch.translated_units, 2);
    assert!(!patch.extra.contains_key("copiedUnitIds"));
}

#[tokio::test]
async fn replacement_patches_omit_unchanged_files_and_install_selected_originals() {
    let tools = crate::ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir_all(game.join("Data")).unwrap();
    fs::write(game.join("text.json"), br#"["one","two"]"#).unwrap();
    fs::write(game.join("Data/unchanged.bin"), b"original resource").unwrap();
    let app = Application::open(root.path().join("data"), &tools)
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    let script = include_str!("../../../engines/tests/fixtures/json_adapter.py")
        .replace("    changed = [", "    translations.pop('1', None)\n    changed = [")
        .replace(
            "requiredFiles=['text.json']",
            "requiredFiles=['text.json', 'Data/unchanged.bin']",
        )
        .replace(
            "    out['build'] = dict(files=['text.json'], warnings=[])",
            "    (output / 'Data').mkdir(exist_ok=True)\n    (output / 'Data/unchanged.bin').write_bytes((root / 'Data/unchanged.bin').read_bytes())\n    out['build'] = dict(files=['text.json', 'Data/unchanged.bin'], warnings=[])",
        );
    let package = register_json_adapter(&app, "fixture", &script);
    let adapter = PackageManifest::load(&package)
        .unwrap()
        .handle(&package)
        .unwrap();
    let token = CancellationToken::new();
    let probe = app
        .engine_service()
        .unwrap()
        .execute(&adapter, &AdapterRequest::new("probe", &game), &token)
        .await
        .unwrap()
        .probe
        .unwrap();
    app.extract_adapter(
        &project.id,
        adapter,
        probe,
        &token,
        ExtractionCoverage::Confirmed,
        PackageRegistration::Existing,
        None,
        None,
    )
    .await
    .unwrap();
    app.save_translation_edit(&project.id, "0", "译文".into(), true)
        .await
        .unwrap();
    app.save_translation_edit(&project.id, "1", "two".into(), true)
        .await
        .unwrap();

    let patch = app.generate_patch(&project.id, None, false).await.unwrap();
    let manifest = crate::patching::read_manifest(&patch).unwrap();
    assert_eq!(manifest.files.len(), 1);
    assert_eq!(manifest.files[0].relative_path, "text.json");
    assert!(
        !patch
            .join(PAYLOAD_DIRECTORY)
            .join("Data/unchanged.bin")
            .exists()
    );
    assert_eq!(
        app.generate_patch(&project.id, None, false).await.unwrap(),
        patch
    );
    app.install_patch(&project.id).await.unwrap();
    let installed = app
        .project_patch_status(&project.id)
        .await
        .unwrap()
        .installed;
    let selected = app
        .generate_patch(&project.id, Some(vec!["0".into(), "1".into()]), false)
        .await
        .unwrap();
    assert_eq!(patch, selected);
    let status = app.project_patch_status(&project.id).await.unwrap();
    assert!(status.latest.unwrap().is_trial);
    assert_eq!(status.installed.installed_at, installed.installed_at);
    assert_eq!(status.installed.is_trial, Some(false));
    let id = patch.file_name().unwrap().to_str().unwrap();
    assert!(!app.patch_by_id(&project.id, id).unwrap().unwrap().is_trial);
    app.install_patch(&project.id).await.unwrap();
    assert_eq!(
        app.project_patch_status(&project.id)
            .await
            .unwrap()
            .installed
            .is_trial,
        Some(true)
    );
    assert!(
        app.installed_feedback_patch(&project.id)
            .await
            .unwrap()
            .unwrap()
            .is_trial
    );

    assert_eq!(
        fs::read(game.join("Data/unchanged.bin")).unwrap(),
        b"original resource"
    );
    assert!(!game.join("Data/unchanged.bin.bak").exists());

    app.save_translation_edit(&project.id, "0", "one".into(), true)
        .await
        .unwrap();
    app.save_api_profile(
        crate::settings::ApiProfile {
            id: "unused".into(),
            name: "Unused provider".into(),
            endpoint: "http://127.0.0.1:9/v1".into(),
            model: "unused".into(),
            protocol: "ChatCompletions".into(),
            ..Default::default()
        },
        None,
        false,
    )
    .await
    .unwrap();
    let result = app
        .translate_project(
            &project.id,
            gamel10n_translation::execution::TranslationOptions {
                install_patch_after: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(result.cache_hits, 2);
    assert!(
        app.translation_scope(&project.id)
            .await
            .unwrap()
            .unwrap()
            .completed
    );
    let original_patch = app.latest_patch(&project.id).await.unwrap().unwrap();
    assert_eq!(original_patch.translated_units, 2);
    let manifest = crate::patching::read_manifest(&original_patch.patch_directory).unwrap();
    assert!(manifest.files.is_empty());
    assert!(
        !original_patch
            .patch_directory
            .join(PAYLOAD_DIRECTORY)
            .join("text.json")
            .exists()
    );
    assert_eq!(
        fs::read(game.join("text.json")).unwrap(),
        br#"["one","two"]"#
    );
    assert!(!game.join("text.json.bak").exists());

    app.save_translation_edit(&project.id, "1", "漏写".into(), true)
        .await
        .unwrap();
    let error = app
        .generate_patch(&project.id, None, false)
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("所选译文与原文有差异"),
        "{error}"
    );
    assert_eq!(
        app.latest_patch(&project.id)
            .await
            .unwrap()
            .unwrap()
            .patch_directory,
        original_patch.patch_directory
    );
}

#[tokio::test]
async fn failed_patch_validation_retains_complete_report_after_temporary_output_cleanup() {
    let tools = crate::ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    for issue_count in [0, 1024] {
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        fs::create_dir(&game).unwrap();
        let original = br#"["one","two"]"#;
        fs::write(game.join("text.json"), original).unwrap();
        let app = Application::open(root.path().join("data"), &tools)
            .await
            .unwrap();
        let project = app.add_project(&game).await.unwrap();
        let script = include_str!("../../../engines/tests/fixtures/json_adapter.py").replace(
            "out['validation'] = dict(passed=True, issues=[], runtimeStatus='not-tested')",
            &format!("out['validation'] = dict(passed=False, issues=[dict(code='invalid-structure',message='structure error %d'%i,unitId=str(i)) for i in range({issue_count})], runtimeStatus='not-tested')"),
        );
        let package = register_json_adapter(&app, "fixture", &script);
        let adapter = PackageManifest::load(&package)
            .unwrap()
            .handle(&package)
            .unwrap();
        let token = CancellationToken::new();
        let probe = app
            .engine_service()
            .unwrap()
            .execute(&adapter, &AdapterRequest::new("probe", &game), &token)
            .await
            .unwrap()
            .probe
            .unwrap();
        app.extract_adapter(
            &project.id,
            adapter,
            probe,
            &token,
            ExtractionCoverage::Confirmed,
            PackageRegistration::Existing,
            None,
            None,
        )
        .await
        .unwrap();
        app.save_translation_edit(&project.id, "0", "译文".into(), true)
            .await
            .unwrap();

        let error = app
            .generate_patch(&project.id, None, false)
            .await
            .unwrap_err()
            .to_string();
        let failed: FailedPatchBuild = read_json(
            &app.project_directory(&project.id)
                .unwrap()
                .join(FAILED_BUILD_FILE),
        )
        .unwrap();
        assert_eq!(failed.stage, OP_VALIDATE);
        let state = app.task_state(&project.id).await.unwrap();
        if issue_count == 0 {
            assert!(state.patch_failure_unit_ids.is_empty());
        } else {
            assert_eq!(state.patch_failure_unit_ids, ["0"]);
            assert!(state.message.contains("原文「one」"));
        }
        assert_eq!(
            failed.translations.as_ref(),
            &BTreeMap::from([("0".into(), "译文".into())])
        );
        let files = fs::read_dir(app.project_directory(&project.id).unwrap().join("patches"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect::<Vec<_>>();
        assert_eq!(files.len(), 1, "{files:?}");
        let report = &files[0];
        assert!(report.is_file());
        assert!(report.to_string_lossy().ends_with(".validation.json"));
        assert!(error.contains(report.file_name().unwrap().to_str().unwrap()));
        assert!(error.chars().count() < 1000, "{error}");
        let validation: gamel10n_translation::ValidationResult = read_json(report).unwrap();
        assert!(!validation.passed);
        assert_eq!(validation.issues.len(), issue_count);
        if let Some(issue) = validation.issues.last() {
            assert_eq!(issue.unit_id.as_deref(), Some("1023"));
            assert_eq!(issue.code, "invalid-structure");
            assert_eq!(issue.message, "structure error 1023");
        }
        assert!(app.latest_patch(&project.id).await.unwrap().is_none());
        assert_eq!(fs::read(game.join("text.json")).unwrap(), original);
    }
}

#[tokio::test]
async fn failed_patch_build_keeps_retry_texts_until_a_covering_build_succeeds() {
    let tools = crate::ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    fs::write(game.join("text.json"), br#"["one","two"]"#).unwrap();
    let app = Application::open(root.path().join("data"), &tools)
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    let script = include_str!("../../../engines/tests/fixtures/json_adapter.py").replace(
        "    changed = [translations.get",
        "    if '직' in translations.get('0', ''):\n        out.update(success=False, error='resource writer failed: missing glyph U+C9C1')\n    changed = [translations.get",
    );
    let package = register_json_adapter(&app, "fixture", &script);
    let adapter = PackageManifest::load(&package)
        .unwrap()
        .handle(&package)
        .unwrap();
    let token = CancellationToken::new();
    let probe = app
        .engine_service()
        .unwrap()
        .execute(&adapter, &AdapterRequest::new("probe", &game), &token)
        .await
        .unwrap()
        .probe
        .unwrap();
    app.extract_adapter(
        &project.id,
        adapter,
        probe,
        &token,
        ExtractionCoverage::Confirmed,
        PackageRegistration::Existing,
        None,
        None,
    )
    .await
    .unwrap();
    app.save_translation_edit(&project.id, "0", "含有직的译文".into(), true)
        .await
        .unwrap();
    app.save_translation_edit(&project.id, "1", "第二条译文".into(), true)
        .await
        .unwrap();
    let saved = app
        .saved_translations_with_language(&project.id, None, false)
        .await
        .unwrap();
    let directory = app.project_directory(&project.id).unwrap();
    let path = directory.join(FAILED_BUILD_FILE);
    let failure = app
        .generate_patch(&project.id, None, false)
        .await
        .unwrap_err();
    assert!(failure.to_string().contains("resource writer failed"));
    let stored: crate::TaskState = read_json(&directory.join("rust-task.json")).unwrap();
    assert_eq!(stored.patch_failure_unit_ids, ["0"]);
    assert!(stored.message.contains("含有직的译文"));
    let baseline = app.cached_analysis(&project.id).await.unwrap().unwrap();
    let captured = app
        .failed_patch_translations(&project.id, &directory, &baseline, &saved.0, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(captured.stage, OP_BUILD);
    assert_eq!(captured.translations.as_ref(), &saved.1);
    assert!(
        app.failed_patch_translations(
            &project.id,
            &directory,
            &baseline,
            "unrelated-language",
            None
        )
        .await
        .unwrap()
        .is_none()
    );
    fs::remove_file(&path).unwrap();
    let adaptation = app
        .begin(&project.id, task_op::ADAPT, "复测失败构建")
        .await
        .unwrap();
    let missing = root.path().join("missing-package");
    fs::rename(&package, &missing).unwrap();
    let recovered = app
        .failed_patch_translations(
            &project.id,
            &directory,
            &baseline,
            &saved.0,
            adaptation.previous_build_failure.as_deref(),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(recovered.translations.as_ref(), &saved.1);
    assert!(path.is_file());
    fs::rename(&missing, &package).unwrap();
    app.finish(&project.id, task_op::ADAPT, Ok("复测记录已恢复".into()))
        .await
        .unwrap();
    drop(adaptation);
    app.generate_patch(&project.id, Some(vec!["1".into()]), false)
        .await
        .unwrap();
    assert!(path.is_file());
    app.save_translation_edit(&project.id, "0", "第一条译文".into(), true)
        .await
        .unwrap();
    app.generate_patch(&project.id, None, false).await.unwrap();
    assert!(!path.exists());
    assert!(
        app.task_state(&project.id)
            .await
            .unwrap()
            .patch_failure_unit_ids
            .is_empty()
    );
}

#[tokio::test]
async fn saved_overlay_names_survive_build_install_update_and_restore() {
    let tools = crate::ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    let original = br#"["one","two","three","four"]"#;
    fs::write(game.join("text.json"), original).unwrap();
    fs::write(game.join("text.json.000"), b"unrelated media").unwrap();
    let app = Application::open(root.path().join("data"), &tools)
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    let script = include_str!("../../../engines/tests/fixtures/overlay_adapter.py").replace(
        "changed or CASE == 'nonempty-original'",
        "changed or not translations",
    );
    let package = register_json_adapter(&app, "fixture", &script);
    let adapter = PackageManifest::load(&package)
        .unwrap()
        .handle(&package)
        .unwrap();
    let replacement = root.path().join("replacement-patch");
    fs::create_dir_all(replacement.join(PAYLOAD_DIRECTORY)).unwrap();
    let previous_text = br#"["previous translation","two","three","four"]"#;
    fs::write(
        replacement.join(PAYLOAD_DIRECTORY).join("text.json"),
        previous_text,
    )
    .unwrap();
    build_manifest(
        &replacement,
        &BTreeMap::from([(
            "text.json".into(),
            hash_file(&game.join("text.json")).unwrap(),
        )]),
    )
    .unwrap();
    PatchInstaller::new(app.project_directory(&project.id).unwrap())
        .install(&game, &replacement)
        .unwrap();
    let token = CancellationToken::new();
    let mut request = AdapterRequest::new("probe", &game);
    request.resource_files = Some(vec!["text.json".into(), "text.json.000".into()]);
    let probe = app
        .engine_service()
        .unwrap()
        .execute(&adapter, &request, &token)
        .await
        .unwrap()
        .probe
        .unwrap();
    app.extract_adapter(
        &project.id,
        adapter,
        probe,
        &token,
        ExtractionCoverage::Confirmed,
        PackageRegistration::Existing,
        None,
        None,
    )
    .await
    .unwrap();

    // Reopen to exercise persisted probe hints, not an in-memory request.
    drop(app);
    let app = Application::open(root.path().join("data"), &tools)
        .await
        .unwrap();
    for translated in ["第一条译文", "校对后的译文"] {
        app.save_translation_edit(&project.id, "0", translated.into(), true)
            .await
            .unwrap();
        let patch = app.generate_patch(&project.id, None, false).await.unwrap();
        assert!(!patch.join("text.json").exists());
        let payload = patch.join(PAYLOAD_DIRECTORY);
        assert!(!payload.join("text.json").exists());
        let contents: Value = read_json(&payload.join("text.json.001")).unwrap();
        assert_eq!(contents, json!({"0":translated}));
        assert_eq!(
            app.generate_patch(&project.id, None, false).await.unwrap(),
            patch
        );
        let wrong_game = root.path().join(format!("wrong-game-{translated}"));
        fs::create_dir(&wrong_game).unwrap();
        fs::write(wrong_game.join("text.json"), b"different version").unwrap();
        let error = PatchInstaller::new(root.path().join(format!("wrong-project-{translated}")))
            .install(&wrong_game, &patch)
            .unwrap_err();
        assert!(
            error.to_string().contains("原资源与当前游戏不一致"),
            "{error}"
        );
        assert!(!wrong_game.join("text.json.001").exists());
        app.install_patch(&project.id).await.unwrap();
        assert_eq!(fs::read(game.join("text.json")).unwrap(), original);
        assert!(!game.join("text.json.bak").exists());
        assert_eq!(
            fs::read(game.join("text.json.001")).unwrap(),
            fs::read(payload.join("text.json.001")).unwrap()
        );
        assert!(!game.join("text.json.002").exists());
    }
    // Switching back must remove an older overlay that would override the replacement.
    PatchInstaller::new(app.project_directory(&project.id).unwrap())
        .install(&game, &replacement)
        .unwrap();
    assert_eq!(fs::read(game.join("text.json")).unwrap(), previous_text);
    assert!(!game.join("text.json.001").exists());
    app.restore_game(&project.id).await.unwrap();
    assert_eq!(fs::read(game.join("text.json")).unwrap(), original);
    assert_eq!(
        fs::read(game.join("text.json.000")).unwrap(),
        b"unrelated media"
    );
    assert!(!game.join("text.json.001").exists());
    assert!(!game.join("text.json.bak").exists());
    app.install_patch(&project.id).await.unwrap();
    assert!(game.join("text.json.001").is_file());
    app.save_translation_edit(&project.id, "0", "one".into(), true)
        .await
        .unwrap();
    let patch = app
        .generate_patch(&project.id, Some(vec!["0".into()]), false)
        .await
        .unwrap();
    assert!(
        crate::patching::read_manifest(&patch)
            .unwrap()
            .files
            .is_empty()
    );
    app.install_patch(&project.id).await.unwrap();
    assert_eq!(fs::read(game.join("text.json")).unwrap(), original);
    assert!(!game.join("text.json.001").exists());
}

#[tokio::test]
async fn readding_known_game_defers_local_recovery_until_recognition() {
    let tools = crate::ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    let original = serde_json::to_vec(&vec!["line"; SMALL_EXTRACTION_THRESHOLD]).unwrap();
    fs::write(game.join("text.json"), &original).unwrap();
    let app = Application::open(root.path().join("data"), &tools)
        .await
        .unwrap();
    app.save_execution_isolation(false).await.unwrap();
    let project = app.add_project(&game).await.unwrap();
    let script = include_str!("../../../engines/tests/fixtures/json_adapter.py").replace(
        "r = json.load(sys.stdin)",
        "r = json.load(sys.stdin)\nwith Path(__file__).with_name('calls.log').open('a', encoding='utf8') as log:\n    log.write(r['operation'] + '\\n')",
    );
    let package = register_json_adapter(&app, "fixture", &script);
    assert!(matches!(
        app.recognize(&project.id).await.unwrap(),
        RecognitionResult::Extracted(SMALL_EXTRACTION_THRESHOLD)
    ));
    app.remove_projects(std::slice::from_ref(&project.id), true)
        .await
        .unwrap();
    let reimported = app.add_project(&game).await.unwrap();
    assert!(!reimported.extra.contains_key("analysis"));
    assert!(app.task_state(&reimported.id).await.is_none());
    assert_eq!(app.consumption_history().await.unwrap().records.len(), 1);
    assert_eq!(
        fs::read_to_string(package.join("src/calls.log"))
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        ["probe", "extract", "build"]
    );
    assert!(matches!(
        app.recognize(&reimported.id).await.unwrap(),
        RecognitionResult::Extracted(SMALL_EXTRACTION_THRESHOLD)
    ));
    let reimported = app.open_project(&reimported.id).await.unwrap();
    assert_eq!(
        reimported.extra["analysis"]["unitCount"],
        SMALL_EXTRACTION_THRESHOLD
    );
    assert_eq!(
        app.task_state(&reimported.id).await.unwrap().succeeded,
        Some(true)
    );
    assert_eq!(
        fs::read_to_string(package.join("src/calls.log"))
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        ["probe", "extract", "build", "probe", "extract", "build"]
    );
    assert!(
        !app.project_directory(&reimported.id)
            .unwrap()
            .join("adaptation")
            .exists()
    );
    assert_eq!(fs::read(game.join("text.json")).unwrap(), original);
}

#[tokio::test]
async fn regular_recognition_skips_incompatible_candidates_and_records_each_failure() {
    let tools = crate::ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    let original = serde_json::to_vec(&vec!["line"; SMALL_EXTRACTION_THRESHOLD]).unwrap();
    fs::write(game.join("text.json"), &original).unwrap();
    let app = Application::open(root.path().join("data"), &tools)
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    let fixture = include_str!("../../../engines/tests/fixtures/json_adapter.py");
    let broken = fixture.replace(
        "(root / 'text.json').read_bytes() if changed == data else json.dumps(changed, ensure_ascii=False).encode('utf8')",
        "b'[]'",
    );
    let rejected = fixture.replace(
        "elif r['operation'] == 'extract':",
        "elif r['operation'] == 'extract':\n    out.update(success=False, error='unsupported XP3 info/name layout')",
    );
    register_json_adapter(&app, "fixture-a-extract", &rejected);
    register_json_adapter(&app, "fixture-b-roundtrip", &broken);
    register_json_adapter(&app, "fixture-z-valid", fixture);
    assert!(matches!(
        app.recognize(&project.id).await.unwrap(),
        RecognitionResult::Extracted(SMALL_EXTRACTION_THRESHOLD)
    ));
    let saved = app.store.get(&project.id).await.unwrap();
    assert_eq!(
        saved.extra["analysis"]["adapterId"],
        "engine.fixture-z-valid"
    );
    let failures = saved.extra["discovery"]["reuseFailures"]
        .as_array()
        .unwrap();
    assert_eq!(failures.len(), 2, "{failures:?}");
    assert_eq!(failures[0]["id"], "engine.fixture-a-extract");
    assert_eq!(failures[0]["failedStage"], "extraction");
    assert_eq!(
        failures[0]["evidence"][0],
        "unsupported XP3 info/name layout"
    );
    assert_eq!(failures[1]["id"], "engine.fixture-b-roundtrip");
    assert_eq!(failures[1]["failedStage"], "original-roundtrip");
    assert!(
        !app.project_directory(&project.id)
            .unwrap()
            .join("adaptation")
            .exists()
    );
    assert_eq!(fs::read(game.join("text.json")).unwrap(), original);
}

#[tokio::test]
async fn rejected_extraction_without_other_candidates_enters_automatic_adaptation() {
    let tools = crate::ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    let original = br#"["one","two"]"#;
    fs::write(game.join("text.json"), original).unwrap();
    let app = Application::open(root.path().join("data"), &tools)
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    let rejected = include_str!("../../../engines/tests/fixtures/json_adapter.py").replace(
        "elif r['operation'] == 'extract':",
        "elif r['operation'] == 'extract':\n    out.update(success=False, error='unsupported XP3 info/name layout')",
    );
    register_json_adapter(&app, "fixture", &rejected);
    let error = app.recognize(&project.id).await.unwrap_err();
    assert!(error.to_string().contains("API"), "{error}");
    assert_eq!(
        app.task_state(&project.id).await.unwrap().operation,
        "adapt"
    );
    let saved = app.store.get(&project.id).await.unwrap();
    assert_eq!(
        saved.extra["discovery"]["reuseFailures"][0]["failedStage"],
        "extraction"
    );
    assert_eq!(fs::read(game.join("text.json")).unwrap(), original);
}

#[tokio::test]
async fn unclassified_roundtrip_build_failure_enters_automatic_adaptation() {
    let tools = crate::ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    let original = br#"["one","two"]"#;
    fs::write(game.join("text.json"), original).unwrap();
    let app = Application::open(root.path().join("data"), &tools)
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    let broken = include_str!("../../../engines/tests/fixtures/json_adapter.py").replace(
        "elif r['operation'] == 'build':",
        "elif r['operation'] == 'build':\n    out.update(success=False, error='resource writer failed')",
    );
    register_json_adapter(&app, "fixture", &broken);
    let error = app.recognize(&project.id).await.unwrap_err();
    assert!(error.to_string().contains("API"), "{error}");
    assert_eq!(
        app.task_state(&project.id).await.unwrap().operation,
        "adapt"
    );
    let saved = app.store.get(&project.id).await.unwrap();
    let failure = &saved.extra["discovery"]["reuseFailures"][0];
    assert_eq!(failure["failedStage"], "build");
    assert_eq!(failure["evidence"][0], "resource writer failed");
    assert!(!saved.extra.contains_key("analysis"));
    assert_eq!(fs::read(game.join("text.json")).unwrap(), original);
    assert!(
        app.consumption_history()
            .await
            .unwrap()
            .records
            .iter()
            .all(|r| r.api.requests == 0)
    );
}

#[tokio::test]
async fn explicit_dependency_failure_stops_without_model_fallback() {
    let tools = crate::ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    fs::write(game.join("text.json"), br#"["one","two"]"#).unwrap();
    let app = Application::open(root.path().join("data"), &tools)
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    let broken = include_str!("../../../engines/tests/fixtures/json_adapter.py").replace(
        "elif r['operation'] == 'extract':",
        "elif r['operation'] == 'extract':\n    out.update(success=False, errorKind='dependency', error='dependency unavailable')",
    );
    register_json_adapter(&app, "fixture", &broken);
    let error = app.recognize(&project.id).await.unwrap_err();
    assert!(
        error.to_string().contains("dependency unavailable"),
        "{error}"
    );
    assert_eq!(
        app.task_state(&project.id).await.unwrap().operation,
        "recognize"
    );
    assert!(
        !app.project_directory(&project.id)
            .unwrap()
            .join("adaptation")
            .exists()
    );
}

#[tokio::test]
async fn recognition_recovers_deleted_texts_with_trial_adapters_without_promoting_other_games() {
    let tools = crate::ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    let original = br#"["one","two","three","four"]"#;
    fs::write(game.join("text.json"), original).unwrap();
    let app = Application::open(root.path().join("data"), &tools)
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    let package = register_json_adapter(
        &app,
        "fixture",
        include_str!("../../../engines/tests/fixtures/json_adapter.py"),
    );
    let adapter = PackageManifest::load(&package)
        .unwrap()
        .handle(&package)
        .unwrap();
    let token = CancellationToken::new();
    let probe = app
        .engine_service()
        .unwrap()
        .execute(&adapter, &AdapterRequest::new("probe", &game), &token)
        .await
        .unwrap()
        .probe
        .unwrap();
    app.extract_adapter(
        &project.id,
        adapter,
        probe,
        &token,
        ExtractionCoverage::Confirmed,
        PackageRegistration::Trial(None),
        None,
        None,
    )
    .await
    .unwrap();
    let original_ids = app
        .text_page(&project.id, "", 0, 100)
        .await
        .unwrap()
        .units
        .into_iter()
        .map(|unit| unit.id)
        .collect::<Vec<_>>();
    app.save_translation_edit(&project.id, "0", "已校对译文".into(), true)
        .await
        .unwrap();
    app.remove_projects(std::slice::from_ref(&project.id), false)
        .await
        .unwrap();
    app.add_project(&game).await.unwrap();
    let saved = app.workbench_row(&project.id, "0").await.unwrap();
    assert!(saved.reviewed);
    assert_eq!(saved.text.as_deref(), Some("已校对译文"));

    app.remove_projects(std::slice::from_ref(&project.id), true)
        .await
        .unwrap();
    let restored = app.add_project(&game).await.unwrap();
    assert_eq!(restored.id, project.id);
    assert!(!restored.extra.contains_key("analysis"));
    assert!(app.task_state(&project.id).await.is_none());
    assert!(app.consumption_history().await.unwrap().records.is_empty());
    let session = app
        .project_directory(&project.id)
        .unwrap()
        .join("adaptation/current/session.json");
    write_json(&session, &json!({"lastStatus":"Incomplete"})).unwrap();
    assert!(matches!(
        app.recognize(&project.id).await.unwrap(),
        RecognitionResult::Extracted(4)
    ));
    let restored = app.open_project(&project.id).await.unwrap();
    assert_eq!(restored.extra["analysis"]["unitCount"], 4);
    assert!(!crate::projects::extraction_coverage_pending(
        &restored.extra
    ));
    assert_eq!(restored.extra["analysis"]["adapterVersion"], "1");
    let restored_ids = app
        .text_page(&project.id, "", 0, 100)
        .await
        .unwrap()
        .units
        .into_iter()
        .map(|unit| unit.id)
        .collect::<Vec<_>>();
    assert_eq!(restored_ids, original_ids);
    let catalog = EngineCatalog::open(app.data_directory()).unwrap();
    let detail = catalog.version_detail("engine.fixture", "1").unwrap();
    assert!(detail.lifecycle.requires_confirmation && detail.lifecycle.feedback.is_empty());
    assert!(!detail.is_candidate);
    assert!(catalog.discovery_candidates(None).unwrap().is_empty());
    assert!(
        catalog
            .discovery_candidates_for_game("another-game", None)
            .unwrap()
            .is_empty()
    );
    assert!(
        catalog
            .discovery_candidates_for_game(&project.id, None)
            .unwrap()[0]
            .is_known_game
    );

    assert!(matches!(
        app.recognize(&project.id).await.unwrap(),
        RecognitionResult::Extracted(4)
    ));
    // Upgrading after successful recognition must preserve its evidence at the next task.
    fs::remove_file(session.with_file_name(REGULAR_EXTRACTION_MARKER)).unwrap();
    let unrelated = app
        .begin(&project.id, task_op::TRANSLATE, "翻译")
        .await
        .unwrap();
    app.finish(&project.id, task_op::TRANSLATE, Ok("完成".into()))
        .await
        .unwrap();
    drop(unrelated);
    assert!(
        !app.project_snapshot(&project.id)
            .await
            .unwrap()
            .can_resume_adaptation
    );
    assert_eq!(
        read_json::<Value>(&session).unwrap()["lastStatus"],
        "Incomplete"
    );
    fs::remove_file(
        app.project_directory(&project.id)
            .unwrap()
            .join("extraction/native.json"),
    )
    .unwrap();
    app.invalidate_project_cache(&project.id).await;
    assert!(matches!(
        app.recognize(&project.id).await.unwrap(),
        RecognitionResult::Extracted(4)
    ));
    let history = app.consumption_history().await.unwrap();
    assert_eq!(history.records.len(), 3);
    assert!(history.records.iter().all(|record| record.api.requests == 0
        && record.mode == "reused"
        && record.model.is_none()));
    let other = root.path().join("other-game");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("text.json"), original).unwrap();
    let other_project = app.add_project(&other).await.unwrap();
    assert!(!other_project.extra.contains_key("analysis"));
    assert!(app.task_state(&other_project.id).await.is_none());
    let error = app.recognize(&other_project.id).await.unwrap_err();
    assert!(error.to_string().contains("API"), "{error}");
    assert!(
        app.cached_analysis(&other_project.id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(fs::read(game.join("text.json")).unwrap(), original);
}

#[tokio::test]
async fn known_game_recovery_checks_latest_history_before_generic_recognition_scores() {
    let tools = crate::ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    fs::write(game.join("text.json"), br#"["one","two","three","four"]"#).unwrap();
    let app = Application::open(root.path().join("data"), &tools)
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    let catalog = EngineCatalog::open(app.data_directory()).unwrap();
    for key in ["older", "newer"] {
        let script = include_str!("../../../engines/tests/fixtures/json_adapter.py")
            .replace("engine.fixture", &format!("engine.{key}"));
        let script = if key == "older" {
            script.replace(
                "enumerate(data)], warnings",
                "enumerate(data[:2])], warnings",
            )
        } else {
            script
        };
        let package = register_json_adapter(&app, key, &script);
        if key == "older" {
            let mut manifest: Value = read_json(&package.join("package.json")).unwrap();
            manifest["recognition"] = json!({"schemaVersion":1,"required":[{"patterns":["text.json"],"minimumSize":1}],"hints":[]});
            write_json(&package.join("package.json"), &manifest).unwrap();
        }
        catalog
            .register_trial_package(
                &package,
                GameCompatibility {
                    game_id: project.id.clone(),
                    title: project.name.clone(),
                    variant: "fixture".into(),
                    adapter_version: "1".into(),
                    structure_status: "passed".into(),
                    coverage_confirmed: true,
                    runtime_status: "not-tested".into(),
                    updated_at: None,
                },
                None,
            )
            .unwrap();
    }
    let restored = app.add_project(&game).await.unwrap();
    assert!(!restored.extra.contains_key("analysis"));
    assert!(app.task_state(&project.id).await.is_none());
    assert!(matches!(
        app.recognize(&project.id).await.unwrap(),
        RecognitionResult::Extracted(4)
    ));
    let restored = app.open_project(&project.id).await.unwrap();
    assert_eq!(restored.extra["analysis"]["adapterId"], "engine.newer");
    assert_eq!(restored.extra["analysis"]["unitCount"], 4);
    assert!(
        app.consumption_history()
            .await
            .unwrap()
            .records
            .iter()
            .all(|record| record.api.requests == 0)
    );
}

#[tokio::test]
async fn adding_known_game_defers_damaged_package_diagnostics_until_recognition() {
    let tools = crate::ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    fs::write(game.join("text.json"), br#"["one","two"]"#).unwrap();
    let app = Application::open(root.path().join("data"), &tools)
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    let package = register_json_adapter(
        &app,
        "fixture",
        include_str!("../../../engines/tests/fixtures/json_adapter.py"),
    );
    EngineCatalog::open(app.data_directory())
        .unwrap()
        .register_trial_package(
            &package,
            GameCompatibility {
                game_id: project.id.clone(),
                title: project.name,
                variant: "fixture".into(),
                adapter_version: "1".into(),
                structure_status: "passed".into(),
                coverage_confirmed: true,
                runtime_status: "not-tested".into(),
                updated_at: None,
            },
            None,
        )
        .unwrap();
    fs::write(package.join("src/adapter.py"), b"damaged payload").unwrap();
    app.remove_projects(std::slice::from_ref(&project.id), true)
        .await
        .unwrap();
    let restored = app.add_project(&game).await.unwrap();
    assert_eq!(restored.id, project.id);
    assert!(!restored.extra.contains_key("analysis"));
    assert!(!restored.extra.contains_key("discovery"));
    assert!(app.task_state(&project.id).await.is_none());
    assert!(app.consumption_history().await.unwrap().records.is_empty());
    let error = app.recognize(&project.id).await.unwrap_err();
    assert!(error.to_string().contains("API"), "{error}");
    let task = app.task_state(&project.id).await.unwrap();
    assert_eq!(task.succeeded, Some(false));
    let restored = app.open_project(&project.id).await.unwrap();
    assert!(
        restored.extra["discovery"]["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|diagnostic| diagnostic.as_str().unwrap().contains("适配器文件已变化"))
    );
    assert!(
        !app.project_directory(&project.id)
            .unwrap()
            .join("adaptation")
            .exists()
    );
    assert!(
        app.consumption_history()
            .await
            .unwrap()
            .records
            .iter()
            .all(|record| record.api.requests == 0)
    );
}

#[tokio::test]
async fn manual_adapter_reextracts_only_the_selected_version_and_retains_reviewed_text() {
    let tools = crate::ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    fs::write(game.join("text.json"), br#"["one","two"]"#).unwrap();
    let app = Application::open(root.path().join("data"), &tools)
        .await
        .unwrap();
    let id = app.add_project(&game).await.unwrap().id;
    let script = include_str!("../../../engines/tests/fixtures/json_adapter.py");
    register_json_adapter(&app, "fixture", script);
    let catalog = EngineCatalog::open(app.data_directory()).unwrap();
    let selected = AdapterVersion {
        adapter_id: "engine.fixture".into(),
        version: "1".into(),
    };
    let project = app.open_project(&id).await.unwrap();
    assert!(
        catalog
            .project_adapters(&project)
            .unwrap()
            .iter()
            .any(|o| o.adapter == selected && !o.current)
    );
    assert_eq!(app.run_project_adapter(&id, &selected).await.unwrap(), 2);
    app.save_translation_edit(&id, "0", "已校对".into(), true)
        .await
        .unwrap();
    fs::write(game.join("text.json"), br#"["one","two","three"]"#).unwrap();
    assert_eq!(app.run_project_adapter(&id, &selected).await.unwrap(), 3);
    let saved = app.open_project(&id).await.unwrap();
    let options = catalog.project_adapters(&saved).unwrap();
    assert!(options[0].current && options[0].adapter == selected);
    assert!(crate::projects::extraction_coverage_pending(&saved.extra));

    // Another available adapter can read this game, so a fallback would wrongly succeed.
    let incompatible = AdapterVersion {
        adapter_id: "engine.siglus".into(),
        version: "1.0.0".into(),
    };
    let error = app
        .run_project_adapter(&id, &incompatible)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("未匹配"), "{error}");
    assert_eq!(app.task_state(&id).await.unwrap().operation, "extract");
    assert_eq!(app.text_page(&id, "", 0, 100).await.unwrap().total, 3);
    let row = app.workbench_row(&id, "0").await.unwrap();
    assert_eq!(row.text.as_deref(), Some("已校对"));
    assert!(row.reviewed);
    assert_eq!(
        crate::catalog::project_adapter(&app.open_project(&id).await.unwrap()),
        Some(selected)
    );
}

#[tokio::test]
async fn regular_recognition_routes_incompatible_output_encoding_to_automatic_repair() {
    let tools = crate::ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    let original = serde_json::to_vec(&vec!["line"; SMALL_EXTRACTION_THRESHOLD]).unwrap();
    fs::write(game.join("text.json"), &original).unwrap();
    let app = Application::open(root.path().join("data"), &tools)
        .await
        .unwrap();
    app.save_execution_isolation(false).await.unwrap();
    let project = app.add_project(&game).await.unwrap();
    let script = include_str!("../../../engines/tests/fixtures/json_adapter.py")
        .replace(
            "requiredFiles=['text.json'], warnings=[]",
            "requiredFiles=['text.json'], warnings=[], buildHints={'fixedOutputEncoding':'cp932'}",
        )
        .replace(
            "r = json.load(sys.stdin)",
            "r = json.load(sys.stdin)\nwith Path(__file__).with_name('calls.log').open('a', encoding='utf8') as log:\n    log.write(r['operation'] + '\\n')",
        );
    let package = register_json_adapter(&app, "fixture", &script);

    let error = app.recognize(&project.id).await.unwrap_err();
    assert!(error.to_string().contains("API"), "{error}");
    assert_eq!(
        app.task_state(&project.id).await.unwrap().operation,
        task_op::ADAPT
    );
    let directory = app.project_directory(&project.id).unwrap();
    let extraction = directory.join(NATIVE_EXTRACTION_FILE);
    assert!(
        extraction.is_file(),
        "{}",
        app.log_tail(&project.id).await.unwrap()
    );
    let stored: StoredAnalysis = read_json(&extraction).unwrap();
    assert_eq!(stored.extraction.units.len(), SMALL_EXTRACTION_THRESHOLD);
    assert!(!stored.coverage_pending);
    assert_eq!(
        stored.fixed_output_encoding,
        Some(gamel10n_translation::text::FixedOutputEncoding::Cp932)
    );
    assert_eq!(
        app.recognition_objective(&project.id).await.unwrap(),
        AdaptationObjective::Repair
    );
    assert_eq!(stored.extraction.units[0].id, "0");
    assert_eq!(stored.extraction.units[0].source_text, "line");
    let calls = package.join("src/calls.log");
    let before_retry = fs::read_to_string(&calls).unwrap();
    app.save_translation_edit(&project.id, "0", "中文".into(), true)
        .await
        .unwrap();

    let (endpoint, server) =
        local_analysis_responses(vec![(401, json!({"error":{"message":"unauthorized"}}))]).await;
    use_local_analysis(&app, endpoint).await;
    let result = app.recognize(&project.id).await;
    let requests = server.await;
    assert_eq!(requests.len(), 1, "{result:?}");
    let messages = requests[0]["messages"].to_string();
    assert!(messages.contains("CP932"));
    assert!(messages.contains("简体中文"));
    assert!(matches!(
        result,
        Ok(RecognitionResult::Adapted(result)) if result.status == gamel10n_engines::AdaptationStatus::Failed
    ));
    assert_eq!(
        app.task_state(&project.id).await.unwrap().succeeded,
        Some(false)
    );
    let session: Value = read_json(&directory.join(ADAPTATION_SESSION_PATH)).unwrap();
    assert_eq!(session["objective"], "Repair");
    assert_eq!(fs::read_to_string(&calls).unwrap(), before_retry);
    let after_retry: StoredAnalysis = read_json(&extraction).unwrap();
    assert_eq!(after_retry.extraction.units, stored.extraction.units);
    let row = app.workbench_row(&project.id, "0").await.unwrap();
    assert_eq!(row.text.as_deref(), Some("中文"));
    assert!(row.reviewed);
    assert_eq!(fs::read(game.join("text.json")).unwrap(), original);
}

#[tokio::test]
async fn regular_recognition_accepts_compatible_or_unknown_output_encoding() {
    let tools = crate::ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    for (fixed_encoding, language) in [(true, "日语"), (false, "简体中文")] {
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        fs::create_dir(&game).unwrap();
        fs::write(
            game.join("text.json"),
            serde_json::to_vec(&vec!["line"; SMALL_EXTRACTION_THRESHOLD]).unwrap(),
        )
        .unwrap();
        let app = Application::open(root.path().join("data"), &tools)
            .await
            .unwrap();
        let mut project = app.add_project(&game).await.unwrap();
        project.settings["targetLanguage"] = json!(language);
        app.store.save(&project).await.unwrap();
        let script = include_str!("../../../engines/tests/fixtures/json_adapter.py");
        let script = if fixed_encoding {
            script.replace(
                "requiredFiles=['text.json'], warnings=[]",
                "requiredFiles=['text.json'], warnings=[], buildHints={'fixedOutputEncoding':'cp932'}",
            )
        } else {
            script.to_owned()
        };
        register_json_adapter(&app, "fixture", &script);
        let (endpoint, server) =
            local_analysis_responses(vec![(401, json!({"error":{"message":"unauthorized"}}))])
                .await;
        use_local_analysis(&app, endpoint).await;

        assert!(matches!(
            app.recognize(&project.id).await.unwrap(),
            RecognitionResult::Extracted(SMALL_EXTRACTION_THRESHOLD)
        ));
        assert!(server.await.is_empty());
        let state = app.task_state(&project.id).await.unwrap();
        assert_eq!(state.operation, task_op::RECOGNIZE);
        assert_eq!(state.succeeded, Some(true));
        assert!(
            !app.project_directory(&project.id)
                .unwrap()
                .join("adaptation")
                .exists()
        );
    }
}

#[tokio::test]
async fn small_extraction_triggers_automatic_coverage_check_and_retains_text_when_api_is_missing() {
    let tools = crate::ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    fs::write(game.join("text.json"), br#"["one","two"]"#).unwrap();
    let app = Application::open(root.path().join("data"), &tools)
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    register_json_adapter(
        &app,
        "fixture",
        include_str!("../../../engines/tests/fixtures/json_adapter.py"),
    );
    let error = app.recognize(&project.id).await.unwrap_err();
    assert!(error.to_string().contains("API"), "{error}");
    assert_eq!(
        app.text_page(&project.id, "", 0, 100).await.unwrap().total,
        2
    );
    let state = app.task_state(&project.id).await.unwrap();
    assert_eq!(state.operation, "adapt");
    assert_eq!(state.succeeded, Some(false));
    let saved = app.open_project(&project.id).await.unwrap();
    assert!(crate::projects::extraction_coverage_pending(&saved.extra));
    let summary = app.list_projects("").await.pop().unwrap();
    assert!(crate::projects::extraction_coverage_pending(&summary.extra));
    assert_eq!(summary.extracted_unit_count(), Some(2));
    assert!(
        EngineCatalog::open(app.data_directory())
            .unwrap()
            .discovery_candidates_for_game(&project.id, None)
            .unwrap()
            .iter()
            .all(|candidate| !candidate.is_known_game)
    );
    let directory = app.project_directory(&project.id).unwrap();
    let extraction = fs::read(directory.join("extraction/native.json")).unwrap();
    let native: StoredAnalysis = serde_json::from_slice(&extraction).unwrap();
    assert!(native.coverage_pending);
    let original_units = serde_json::to_value(&native.extraction.units).unwrap();
    app.save_translation_edit(&project.id, "0", "已校对译文".into(), true)
        .await
        .unwrap();
    drop(app);

    let reopened = Application::open(root.path().join("data"), &crate::ToolPaths::new("missing"))
        .await
        .unwrap();
    assert_eq!(
        reopened.recognition_objective(&project.id).await.unwrap(),
        AdaptationObjective::ExpandCoverage
    );
    let error = reopened.recognize(&project.id).await.unwrap_err();
    assert!(error.to_string().contains("API"), "{error}");
    let saved = reopened.open_project(&project.id).await.unwrap();
    assert!(crate::projects::extraction_coverage_pending(&saved.extra));
    assert_eq!(
        fs::read(directory.join("extraction/native.json")).unwrap(),
        extraction
    );
    assert_eq!(
        serde_json::to_value(
            reopened
                .text_page(&project.id, "", 0, 100)
                .await
                .unwrap()
                .units
        )
        .unwrap(),
        original_units
    );
    let row = reopened.workbench_row(&project.id, "0").await.unwrap();
    assert_eq!(row.text.as_deref(), Some("已校对译文"));
    assert!(row.reviewed);
    assert_eq!(
        fs::read(native.source_directory.join("text.json")).unwrap(),
        br#"["one","two"]"#
    );
}

#[tokio::test]
async fn rejected_small_extraction_continues_until_budget_without_registering_compatibility() {
    let tools = crate::ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    fs::write(
        game.join("text.json"),
        serde_json::to_vec(&vec!["line"; 22]).unwrap(),
    )
    .unwrap();
    let app = Application::open(root.path().join("data"), &tools)
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    register_json_adapter(
        &app,
        "fixture",
        include_str!("../../../engines/tests/fixtures/json_adapter.py"),
    );
    let mut responses = vec![
        analysis_tool("stage_resources", json!({"files":["text.json"]})),
        analysis_tool("copy_adapter", json!({"id":"engine.fixture","version":"1"})),
        analysis_tool(
            "test_adapter",
            json!({"kind":"engine","key":"fixture","name":"Fixture","resourcePatterns":["*.json"],"coverageSamples":[{"resourcePath":"text.json","locator":"0","sourceText":"line"}]}),
        ),
        analysis_tool(
            "finish",
            json!({"summary":"Helper text only","allowPartial":true}),
        ),
        analysis_tool(
            "checkpoint",
            json!({"notes":"Main text sources still require analysis."}),
        ),
    ];
    for (_, response) in &mut responses {
        response["usage"]["prompt_tokens"] = json!(99_980);
    }
    let (endpoint, server) = local_analysis_responses(responses).await;
    use_local_analysis(&app, endpoint).await;
    app.save_defaults(Some("local".into()), vec![], 500_000)
        .await
        .unwrap();
    let mut events = app.subscribe();
    let result = app.recognize(&project.id).await.unwrap();
    let requests = server.await;
    assert_eq!(requests.len(), 5, "{result:?}");
    assert!(
        requests[4]["messages"]
            .to_string()
            .contains("主要文本覆盖尚未确认")
    );
    let RecognitionResult::Adapted(result) = result else {
        panic!("coverage review required")
    };
    assert_eq!(
        result.status,
        gamel10n_engines::AdaptationStatus::BudgetExhausted
    );
    assert_eq!(
        std::iter::from_fn(|| events.try_recv().ok())
            .filter(|event| matches!(event, crate::AppEvent::TaskChanged(state)
                if !state.running && state.operation == task_op::ADAPT))
            .count(),
        1
    );
    assert!(result.adapter.is_none());
    let saved = app.open_project(&project.id).await.unwrap();
    assert!(crate::projects::extraction_coverage_pending(&saved.extra));
    let directory = app.project_directory(&project.id).unwrap();
    assert!(
        directory
            .join("adaptation/current/src/adapter.py")
            .is_file()
    );
    assert_eq!(
        app.text_page(&project.id, "", 0, 100).await.unwrap().total,
        22
    );
    assert!(
        EngineCatalog::open(app.data_directory())
            .unwrap()
            .discovery_candidates_for_game(&project.id, None)
            .unwrap()
            .iter()
            .all(|candidate| !candidate.is_known_game)
    );
}

#[tokio::test]
async fn direct_adaptation_reuse_keeps_small_extraction_incomplete() {
    let tools = crate::ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    fs::write(game.join("text.json"), br#"["one","two"]"#).unwrap();
    let app = Application::open(root.path().join("data"), &tools)
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    register_json_adapter(
        &app,
        "fixture",
        include_str!("../../../engines/tests/fixtures/json_adapter.py"),
    );
    let (endpoint, server) = local_analysis_responses(vec![]).await;
    use_local_analysis(&app, endpoint).await;
    let result = app.adapt_project(&project.id, String::new()).await.unwrap();
    assert!(server.await.is_empty(), "{result:?}");
    assert_eq!(
        result.status,
        gamel10n_engines::AdaptationStatus::Incomplete
    );
    assert!(result.adapter.is_none());
    assert!(crate::projects::extraction_coverage_pending(
        &app.open_project(&project.id).await.unwrap().extra
    ));
    let stored: Value = read_json(
        &app.project_directory(&project.id)
            .unwrap()
            .join("adaptation-result.json"),
    )
    .unwrap();
    assert_eq!(stored["status"], "Incomplete");
}

#[tokio::test]
async fn legacy_publication_does_not_confirm_small_extraction_coverage() {
    let tools = crate::ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    fs::write(game.join("text.json"), br#"["one","two"]"#).unwrap();
    let app = Application::open(root.path().join("data"), &tools)
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    let package = register_json_adapter(
        &app,
        "fixture",
        include_str!("../../../engines/tests/fixtures/json_adapter.py"),
    );
    let compatibility: GameCompatibility = serde_json::from_value(json!({"gameId":project.id,"title":"Fixture","variant":"fixture","adapterVersion":"1","structureStatus":"passed"})).unwrap();
    EngineCatalog::open(app.data_directory())
        .unwrap()
        .register_trial_package(&package, compatibility, None)
        .unwrap();
    assert!(
        app.recognize(&project.id)
            .await
            .unwrap_err()
            .to_string()
            .contains("API")
    );
    assert!(crate::projects::extraction_coverage_pending(
        &app.open_project(&project.id).await.unwrap().extra
    ));
}

#[tokio::test]
async fn pending_coverage_survives_api_failure_and_cancellation_then_small_game_confirmation() {
    let tools = crate::ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    fs::write(game.join("text.json"), br#"["one","two"]"#).unwrap();
    let app = Application::open(root.path().join("data"), &tools)
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    register_json_adapter(
        &app,
        "fixture",
        include_str!("../../../engines/tests/fixtures/json_adapter.py"),
    );
    assert!(app.recognize(&project.id).await.is_err());
    app.save_translation_edit(&project.id, "0", "已校对译文".into(), true)
        .await
        .unwrap();
    let directory = app.project_directory(&project.id).unwrap();
    let extraction = fs::read(directory.join("extraction/native.json")).unwrap();
    let (endpoint, server) = local_analysis_responses(vec![(
        400,
        json!({"error":{"message":"Fixture API failure"}}),
    )])
    .await;
    use_local_analysis(&app, endpoint).await;
    let result = app.recognize(&project.id).await.unwrap();
    let RecognitionResult::Adapted(result) = result else {
        panic!("model analysis required")
    };
    assert_eq!(result.status, gamel10n_engines::AdaptationStatus::Failed);
    assert_eq!(server.await.len(), 1, "{result:?}");
    assert!(crate::projects::extraction_coverage_pending(
        &app.open_project(&project.id).await.unwrap().extra
    ));
    assert_eq!(
        fs::read(directory.join("extraction/native.json")).unwrap(),
        extraction
    );
    let token = app
        .begin(&project.id, "adapt", "正在检查覆盖")
        .await
        .unwrap();
    token.cancel();
    let error = app
        .run_adaptation(
            &project.id,
            String::new(),
            AdaptationStart {
                glyph_feedback: FontGlyphFeedback::default(),
                repair_issue: None,
                launch_choice: crate::launch::RepairLaunchChoice::Unspecified,
                objective: AdaptationObjective::ExpandCoverage,
                inventory: None,
                require_model_analysis: false,
                resume: None,
                previous_build_failure: None,
            },
            &token,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        CoreError::Engine(gamel10n_engines::EngineError::Cancelled)
    ));
    app.finish(&project.id, "adapt", Err(error.to_string()))
        .await
        .unwrap();
    assert!(crate::projects::extraction_coverage_pending(
        &app.open_project(&project.id).await.unwrap().extra
    ));

    let (endpoint, server) = local_analysis_responses(vec![
        analysis_tool("stage_resources", json!({"files":["text.json"]})),
        analysis_tool("copy_adapter", json!({"id":"engine.fixture","version":"1"})),
        analysis_tool(
            "test_adapter",
            json!({"kind":"engine","key":"fixture","name":"Fixture","resourcePatterns":["*.json"],"coverageSamples":[{"resourcePath":"text.json","locator":"0","sourceText":"one"},{"resourcePath":"text.json","locator":"1","sourceText":"two"}]}),
        ),
        analysis_tool(
            "finish",
            json!({"summary":"Small extraction without size evidence","allowPartial":true}),
        ),
        analysis_tool(
            "finish",
            json!({"summary":"Small fixture coverage verified","smallGameEvidence":"text.json is the only game resource, with exactly two original entries; both are independently anchored."}),
        ),
    ])
    .await;
    use_local_analysis(&app, endpoint).await;
    let result = app.recognize(&project.id).await.unwrap();
    let requests = server.await;
    assert_eq!(requests.len(), 5, "{result:?}");
    let RecognitionResult::Adapted(result) = result else {
        panic!("coverage confirmation result")
    };
    assert_eq!(
        result.status,
        gamel10n_engines::AdaptationStatus::Activated,
        "{result:?}\n{}",
        requests.last().unwrap()["messages"]
    );
    assert!(result.adapter.is_some());
    let saved = app.open_project(&project.id).await.unwrap();
    assert!(!crate::projects::extraction_coverage_pending(&saved.extra));
    assert_eq!(saved.extra["analysis"]["unitCount"], 2);
    let native: StoredAnalysis = read_json(&directory.join("extraction/native.json")).unwrap();
    assert!(!native.coverage_pending);
    assert_eq!(
        serde_json::to_value(&native.extraction.units).unwrap(),
        serde_json::from_slice::<Value>(&extraction).unwrap()["extraction"]["units"]
    );
    let row = app.workbench_row(&project.id, "0").await.unwrap();
    assert_eq!(row.text.as_deref(), Some("已校对译文"));
    assert!(row.reviewed);
    assert!(app.resident_analysis(&project.id).await.is_none());
    assert!(!app.workbenches.lock().await.contains_key(&project.id));
    assert!(
        EngineCatalog::open(app.data_directory())
            .unwrap()
            .discovery_candidates_for_game(&project.id, None)
            .unwrap()
            .iter()
            .any(|candidate| candidate.is_known_game)
    );
    assert!(matches!(
        app.recognize(&project.id).await.unwrap(),
        RecognitionResult::Extracted(2)
    ));
}

#[tokio::test]
async fn continued_recognition_skips_regular_extraction_after_reopening() {
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    fs::write(game.join("text.json"), br#"["one","two"]"#).unwrap();
    let data = root.path().join("data");
    let tools = crate::ToolPaths::new("missing");
    let app = Application::open(data.clone(), &tools).await.unwrap();
    let project = app.add_project(&game).await.unwrap();
    register_json_adapter(
        &app,
        "fixture",
        include_str!("../../../engines/tests/fixtures/json_adapter.py"),
    );
    let directory = app.project_directory(&project.id).unwrap();
    let session = directory.join("adaptation/current/session.json");
    write_json(
        &session,
        &json!({"objective":"Develop","lastStatus":"BudgetExhausted","notes":"retained findings"}),
    )
    .unwrap();
    let mut saved = app.open_project(&project.id).await.unwrap();
    saved.extra.insert(
        "discovery".into(),
        json!({"diagnostics":["Retained format evidence"]}),
    );
    app.store.save(&saved).await.unwrap();
    drop(app);

    let app = Application::open(data, &tools).await.unwrap();
    let error = app.recognize(&project.id).await.unwrap_err();
    assert!(error.to_string().contains("API"), "{error}");
    assert_eq!(
        app.task_state(&project.id).await.unwrap().operation,
        "adapt"
    );
    assert!(app.cached_analysis(&project.id).await.unwrap().is_none());
    assert!(!directory.join("sources").exists());
    assert_eq!(
        app.open_project(&project.id).await.unwrap().extra["discovery"]["diagnostics"],
        json!(["Retained format evidence"])
    );
    assert_eq!(
        read_json::<Value>(&session).unwrap()["notes"],
        "retained findings"
    );
}

#[test]
fn unfinished_adaptation_keeps_successful_sessions_on_the_regular_path() {
    let root = tempfile::tempdir().unwrap();
    let session = root.path().join("adaptation/current/session.json");
    assert!(!has_unfinished_adaptation(root.path(), None).unwrap());
    for status in [
        "Cancelled",
        "BudgetExhausted",
        "Failed",
        "Incomplete",
        "WaitingForUser",
        "Unsupported",
    ] {
        write_json(&session, &json!({"lastStatus":status})).unwrap();
        assert!(
            has_unfinished_adaptation(root.path(), None).unwrap(),
            "{status}"
        );
    }
    for status in ["Activated", "Reused"] {
        write_json(&session, &json!({"lastStatus":status})).unwrap();
        assert!(
            !has_unfinished_adaptation(root.path(), None).unwrap(),
            "{status}"
        );
        // A new run can be interrupted before replacing the previous successful session status.
        let interrupted = crate::TaskState {
            project_id: "fixture".into(),
            operation: "adapt".into(),
            running: false,
            message: String::new(),
            succeeded: None,
            patch_failure_unit_ids: Vec::new(),
        };
        assert!(has_unfinished_adaptation(root.path(), Some(&interrupted)).unwrap());
    }
    fs::write(&session, "interrupted JSON").unwrap();
    assert!(has_unfinished_adaptation(root.path(), None).unwrap());
}

#[test]
fn regular_extraction_supersedes_only_the_session_it_recovered() {
    let root = tempfile::tempdir().unwrap();
    let session = root.path().join(ADAPTATION_SESSION_PATH);
    let extraction = root.path().join(NATIVE_EXTRACTION_FILE);
    write_json(&session, &json!({"lastStatus":4})).unwrap();
    assert!(resumable_adaptation(root.path(), None).unwrap().is_some());
    write_json(&extraction, &json!({})).unwrap();
    record_recognized_session(root.path()).unwrap();
    assert!(resumable_adaptation(root.path(), None).unwrap().is_none());
    fs::remove_file(&extraction).unwrap();
    assert!(resumable_adaptation(root.path(), None).unwrap().is_some());
    write_json(&extraction, &json!({})).unwrap();
    fs::remove_file(session.with_file_name(REGULAR_EXTRACTION_MARKER)).unwrap();
    write_json(&session, &json!({"lastStatus":4,"objective":"Repair"})).unwrap();
    assert!(resumable_adaptation(root.path(), None).unwrap().is_some());
    write_json(&session, &json!({"lastStatus":0})).unwrap();
    assert!(adaptation_session_completed(root.path(), None).unwrap());
}

#[tokio::test]
async fn forced_automatic_adaptation_skips_the_regular_parser() {
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    fs::write(game.join("text.json"), br#"["one","two"]"#).unwrap();
    let app = Application::open(root.path().join("data"), &crate::ToolPaths::new("missing"))
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    register_json_adapter(
        &app,
        "fixture",
        include_str!("../../../engines/tests/fixtures/json_adapter.py"),
    );
    let error = app
        .recognize_with_mode(&project.id, String::new(), RecognitionMode::Intelligent)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("API"), "{error}");
    assert!(app.cached_analysis(&project.id).await.unwrap().is_none());
    assert!(
        !app.project_directory(&project.id)
            .unwrap()
            .join("sources")
            .exists()
    );
    assert_eq!(
        app.task_state(&project.id).await.unwrap().operation,
        "adapt"
    );
}

#[test]
fn built_in_parser_identity_is_not_used_as_a_catalog_family_pin() {
    let root = tempfile::tempdir().unwrap();
    let mut project: crate::GameProject = serde_json::from_value(json!({
        "schemaVersion":2,"id":"000000000000000000000001","name":"fixture",
        "gameDirectory":root.path(),"settings":{},
        "analysis":{"adapterId":"vntextpatch-whale","adapterVersion":"1.0.1"}
    }))
    .unwrap();
    assert!(catalog_adapter(&project).is_none());
    let catalog = EngineCatalog::open(root.path()).unwrap();
    assert!(
        catalog
            .discovery_candidates(
                catalog_adapter(&project)
                    .as_ref()
                    .map(|adapter| (adapter.adapter_id.as_str(), adapter.version.as_str()))
            )
            .is_ok()
    );
    project.extra.get_mut("analysis").unwrap()["adapterId"] = json!("engine.fixture");
    assert_eq!(
        catalog_adapter(&project).unwrap().adapter_id,
        "engine.fixture"
    );
}

#[tokio::test]
async fn verified_extraction_skips_reparsing_but_changed_sources_use_normal_checks() {
    let tools = crate::ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    fs::write(game.join("text.json"), br#"["one","two","three","four"]"#).unwrap();
    let app = Application::open(root.path().join("data"), &tools)
        .await
        .unwrap();
    app.save_execution_isolation(false).await.unwrap();
    let project = app.add_project(&game).await.unwrap();
    let package = app
        .data_directory()
        .join("extensions/packages/engine.fixture/1");
    fs::create_dir_all(package.join("src")).unwrap();
    let entry = package.join("src/adapter.py");
    let fixture = include_str!("../../../engines/tests/fixtures/json_adapter.py").replace(
        "r = json.load(sys.stdin)",
        "r = json.load(sys.stdin)\nwith Path(__file__).with_name('calls.log').open('a', encoding='utf8') as log:\n    log.write(r['operation'] + '\\n')",
    );
    fs::write(&entry, fixture).unwrap();
    write_json(&package.join("package.json"), &json!({
        "id":"engine.fixture", "version":"1", "manifestVersion":4, "protocolVersion":1,
            "family":{"kind":"engine","key":"fixture","name":"Fixture"},
        "resourcePatterns":["*.json"], "packageFiles":{"src/adapter.py":hash_file(&entry).unwrap()}
    })).unwrap();
    let manifest = PackageManifest::load(&package).unwrap();
    let adapter = manifest.handle(&package).unwrap();
    let token = CancellationToken::new();
    let probe = ProbeResult {
        engine_id: "fixture".into(),
        adapter_id: "engine.fixture".into(),
        adapter_version: "1".into(),
        description: "fixture".into(),
        required_files: vec!["text.json".into()],
        warnings: vec![],
        original_executable: None,
        launch: None,
        build_hints: BTreeMap::new(),
    };
    let verified = app
        .engine_service()
        .unwrap()
        .verify_probed(
            &adapter,
            &game,
            &probe,
            &root.path().join("verification"),
            &[],
            &token,
            None,
        )
        .await
        .unwrap();
    assert!(verified.passed, "{:?}", verified.diagnostics);
    // A saved/reloaded report cannot supply an in-memory verification proof.
    let saved: VerificationResult = serde_json::from_value(json!(&verified)).unwrap();
    assert!(saved.verified_extraction.is_none());
    let hashes = verified.resource_hashes;
    let proof = verified.verified_extraction.unwrap();
    let live = Arc::clone(&proof)
        .into_matching_shared_extraction(&app.engine_service().unwrap(), &adapter, &hashes, &probe)
        .unwrap()
        .unwrap();
    let calls = entry.with_file_name("calls.log");
    let before = fs::read_to_string(&calls).unwrap();
    app.extract_adapter(
        &project.id,
        adapter.clone(),
        probe.clone(),
        &token,
        ExtractionCoverage::Confirmed,
        PackageRegistration::Existing,
        Some(proof.clone()),
        None,
    )
    .await
    .unwrap();
    assert_eq!(fs::read_to_string(&calls).unwrap(), before);
    let committed = app.cached_analysis(&project.id).await.unwrap().unwrap();
    assert_eq!(committed.extraction().units[0].source_text, "one");
    assert!(Arc::ptr_eq(&live, &committed.native().unwrap().extraction));

    let mut changed_probe = probe.clone();
    changed_probe
        .build_hints
        .insert("layout".into(), json!("alternate"));
    app.extract_adapter(
        &project.id,
        adapter.clone(),
        changed_probe,
        &token,
        ExtractionCoverage::Confirmed,
        PackageRegistration::Existing,
        Some(proof.clone()),
        None,
    )
    .await
    .unwrap();
    let after_context_change = fs::read_to_string(&calls).unwrap();
    assert_eq!(
        after_context_change
            .strip_prefix(&before)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        ["extract", "build"]
    );
    let before = after_context_change;

    fs::write(game.join("text.json"), br#"["ONE","two","three","four"]"#).unwrap();
    let baseline = app.cached_analysis(&project.id).await.unwrap().unwrap();
    let changed = adaptation_inputs(
        &app.project_directory(&project.id).unwrap(),
        &game,
        Some(baseline.native().unwrap()),
        &token,
        None,
    )
    .unwrap_err();
    assert!(changed.to_string().contains("哈希不一致"));
    assert_eq!(fs::read_to_string(&calls).unwrap(), before);
    assert!(
        !app.project_directory(&project.id)
            .unwrap()
            .join("sources")
            .exists()
    );
    app.extract_adapter(
        &project.id,
        adapter,
        probe,
        &token,
        ExtractionCoverage::Confirmed,
        PackageRegistration::Existing,
        Some(proof),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        fs::read_to_string(&calls)
            .unwrap()
            .strip_prefix(&before)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        ["extract", "build"]
    );
    assert_eq!(
        app.cached_analysis(&project.id)
            .await
            .unwrap()
            .unwrap()
            .extraction()
            .units[0]
            .source_text,
        "ONE"
    );
}

#[tokio::test]
async fn resuming_a_repair_only_pairs_a_new_answer_with_the_pending_question() {
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    fs::write(game.join("dialogue"), b"original").unwrap();
    let app = Application::open(root.path().join("data"), &crate::ToolPaths::development())
        .await
        .unwrap();
    let id = app.add_project(&game).await.unwrap().id;
    let session = app
        .project_directory(&id)
        .unwrap()
        .join(ADAPTATION_SESSION_PATH);
    let question = "从旧存档进入场景时，看到了哪句原文？";
    let blocker = json!({
        "kind":"needs_input", "summary":"需确认存档影响。",
        "reason":"无法从文件判断运行结果。", "nextAction":"请回到旧存档。",
        "question":{"type":"text","prompt":question}
    });
    write_json(
        &session,
        &json!({
            "gameId":id, "gameDirectory":game, "objective":"Repair",
            "userInstruction":"对白没有变化", "repairPatch":{"patchId":"trial"},
            "repairIssue":"patchNotApplied", "lastStatus":"WaitingForUser", "blocker":blocker
        }),
    )
    .unwrap();
    let (endpoint, server) =
        local_analysis_responses(vec![analysis_tool("report_blocker", blocker); 5]).await;
    use_local_analysis(&app, endpoint).await;

    app.resume_adaptation(&id).await.unwrap();
    let mut saved: Value = read_json(&session).unwrap();
    assert_eq!(saved["userInstruction"], "对白没有变化");
    assert!(saved.get("repairReplies").is_none());
    saved["decision"]["currentProblem"] =
        json!({"id":"t","layer":"workflow","question":"存档影响？"});
    saved["decision"]["hypotheses"] =
        json!([{"statement":"存档还原了原文","status":"open","evidence":[]}]);
    saved["verifiedPackage"] = json!({"id":"fixture"});
    saved["verifiedFingerprint"] = json!("verified");
    saved["contextVerificationPhases"] = json!(["verified"]);
    write_json(&session, &saved).unwrap();

    let reply = "第二句仍是原文。";
    for response in ["对白没有变化", reply, reply] {
        let result = app
            .resume_adaptation_with_instruction(&id, Some(response.into()))
            .await
            .unwrap();
        assert_eq!(result.status, AdaptationStatus::WaitingForUser);
    }
    let mut answered: Value = read_json(&session).unwrap();
    for field in [
        "userInstruction",
        "verifiedPackage",
        "verifiedFingerprint",
        "contextVerificationPhases",
    ] {
        assert_eq!(answered[field], saved[field], "{field}");
    }
    for field in ["currentProblem", "hypotheses"] {
        assert_eq!(
            answered["decision"][field], saved["decision"][field],
            "{field}"
        );
    }
    assert_eq!(
        answered["repairReplies"]
            .as_array()
            .unwrap()
            .last()
            .unwrap(),
        &json!({"request":question,"reply":reply})
    );

    answered["modelIdentity"] = json!("previous-model");
    write_json(&session, &answered).unwrap();
    app.resume_adaptation(&id).await.unwrap();
    let requests = server.await;
    assert_eq!(requests.len(), 5);
    for (request, response) in requests[1..4].iter().zip(["对白没有变化", reply, reply]) {
        let messages = request["messages"].as_array().unwrap();
        let last_tool = messages.iter().rposition(|m| m["role"] == "tool").unwrap();
        let pair = json!({"request":question,"reply":response}).to_string();
        assert!(
            messages[last_tool + 1..]
                .iter()
                .filter_map(|message| message["content"].as_str())
                .any(|content| content.contains(&pair)),
            "{response}"
        );
    }
    let rebuilt = requests[4]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["content"].as_str())
        .collect::<String>();
    assert!(rebuilt.contains(r#""userInstruction":"对白没有变化""#));
    assert!(rebuilt.contains(reply));
    let resumed: Value = read_json(&session).unwrap();
    assert_eq!(resumed["repairReplies"], answered["repairReplies"]);
}

#[tokio::test]
async fn adaptation_logs_keep_model_progress_and_continuation_punctuation() {
    let tools = crate::ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    fs::write(game.join("text.json"), br#"["one","two"]"#).unwrap();
    let app = Application::open(root.path().join("data"), &tools)
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    let progress = "已确认资源结构。";
    let next_action = "Provide an extracted resource.";
    let (endpoint, server) = local_analysis_responses(vec![
        analysis_tool("report_progress", json!({"kind":"breakthrough","message":progress})),
        analysis_tool(
            "report_blocker",
            json!({"kind":"needs_input","summary":"还需要样本。","reason":"当前资源受保护。","nextAction":next_action}),
        ),
    ])
    .await;
    use_local_analysis(&app, endpoint).await;
    let result = app
        .recognize_with_mode(&project.id, String::new(), RecognitionMode::Intelligent)
        .await
        .unwrap();
    assert_eq!(server.await.len(), 2, "{result:?}");
    let logs = app.log_tail(&project.id).await.unwrap();
    assert!(logs.lines().any(|line| line.ends_with(progress)), "{logs}");
    assert!(
        logs.lines().any(|line| line.ends_with(next_action)),
        "{logs}"
    );
    let snapshot: Value = read_json(
        &app.project_directory(&project.id)
            .unwrap()
            .join(ADAPTATION_PROGRESS_FILE),
    )
    .unwrap();
    assert!(snapshot["stage"].is_string());
    assert!(snapshot.get("statusOnly").is_none());
}

async fn recognition_project() -> (tempfile::TempDir, Application, String) {
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    let app = Application::open(root.path().join("data"), &crate::ToolPaths::new("missing"))
        .await
        .unwrap();
    let id = app.add_project(&game).await.unwrap().id;
    (root, app, id)
}

async fn arm_auto_install(app: &Application, id: &str) {
    let (_preview, _) = app
        .begin_preview_translation(id, true, Some(&["line".into()]))
        .await
        .unwrap()
        .unwrap();
    app.finish_preview_translation(id, Ok("已翻译".into()))
        .await
        .unwrap();
    app.set_auto_install_after_adaptation(id, true)
        .await
        .unwrap();
}

#[tokio::test]
async fn recognition_keeps_auto_install_only_for_resumable_results() {
    let (_root, app, id) = recognition_project().await;
    let mut result: AdaptationResult = serde_json::from_value(json!({
        "status":"WaitingForUser", "usage":{"inputTokens":0,"outputTokens":0,"estimated":false},
        "summary":"需要验证。", "nextAction":"请检查补丁。",
        "diagnostics":[], "pendingCoverage":[], "pendingRuntimeChecks":[]
    }))
    .unwrap();
    result.next_action_from_model = true;
    let task = app.begin(&id, task_op::ADAPT, "正在分析").await.unwrap();
    arm_auto_install(&app, &id).await;
    app.finish_recognition(
        &id,
        task_op::ADAPT,
        &task,
        RecognitionOutcome::Adapted(&result),
    )
    .await
    .unwrap();
    assert!(app.is_auto_install_armed(&id).await);
    assert!(app.log_tail(&id).await.unwrap().ends_with("请检查补丁。"));

    let task = app
        .begin(&id, task_op::RECOGNIZE, "继续识别")
        .await
        .unwrap();
    task.cancel();
    let error = CoreError::Engine(gamel10n_engines::EngineError::Cancelled);
    app.finish_recognition(
        &id,
        task_op::RECOGNIZE,
        &task,
        RecognitionOutcome::Error(&error),
    )
    .await
    .unwrap();
    assert_eq!(app.task_state(&id).await.unwrap().succeeded, None);
    assert!(app.is_auto_install_armed(&id).await);

    let task = app.begin(&id, task_op::ADAPT, "继续分析").await.unwrap();
    result.status = AdaptationStatus::Unsupported;
    app.finish_recognition(
        &id,
        task_op::ADAPT,
        &task,
        RecognitionOutcome::Adapted(&result),
    )
    .await
    .unwrap();
    assert_eq!(app.task_state(&id).await.unwrap().succeeded, Some(true));
    assert!(!app.is_auto_install_armed(&id).await);
}

#[tokio::test]
async fn automatic_build_failure_is_returned_and_saved_as_a_build_task() {
    let (_root, app, id) = recognition_project().await;
    let task = app
        .begin(&id, task_op::RECOGNIZE, "正在识别")
        .await
        .unwrap();
    arm_auto_install(&app, &id).await;
    let error = app
        .finish_recognition(
            &id,
            task_op::RECOGNIZE,
            &task,
            RecognitionOutcome::Extracted(1),
        )
        .await
        .unwrap_err();
    let state = app.task_state(&id).await.unwrap();
    assert_eq!(state.operation, task_op::BUILD);
    assert_eq!(state.succeeded, Some(false));
    assert_eq!(state.message, error.to_string());
    assert!(state.message.contains("找不到已提取的游戏文本"));
    assert!(!app.is_auto_install_armed(&id).await);
}

fn failed_adaptation() -> AdaptationResult {
    serde_json::from_value(json!({
        "status":"Failed", "adapter":null,
        "usage":{"inputTokens":0,"outputTokens":0,"estimated":false},
        "summary":"适配未完成", "nextAction":"服务恢复后继续适配",
        "diagnostics":["诊断一","诊断二"], "pendingCoverage":[], "pendingRuntimeChecks":[],
        "failure":{"category":"api","code":"http-error","httpStatus":502,
            "message":"服务商异常（HTTP 502）", "nextAction":"服务恢复后继续适配"}
    }))
    .unwrap()
}

#[test]
fn unavailable_adaptation_falls_back_to_diagnostics_then_summary() {
    let mut result = failed_adaptation();
    result.status = AdaptationStatus::Unavailable;
    result.failure = None;
    assert_eq!(
        adaptation_task_outcome(&result).unwrap_err(),
        "诊断一\n诊断二\n服务恢复后继续适配"
    );
    result.diagnostics.clear();
    assert_eq!(
        adaptation_task_outcome(&result).unwrap_err(),
        "适配未完成\n服务恢复后继续适配"
    );
}

#[tokio::test]
async fn failed_adaptation_is_saved_as_a_failed_task() {
    let (_root, app, id) = recognition_project().await;
    let result = failed_adaptation();
    let task = app.begin(&id, task_op::ADAPT, "正在分析").await.unwrap();
    arm_auto_install(&app, &id).await;
    app.finish_recognition(
        &id,
        task_op::ADAPT,
        &task,
        RecognitionOutcome::Adapted(&result),
    )
    .await
    .unwrap();
    assert!(!app.is_auto_install_armed(&id).await);
    let state: crate::TaskState =
        read_json(&app.project_directory(&id).unwrap().join("rust-task.json")).unwrap();
    assert_eq!(state.succeeded, Some(false));
    assert_eq!(state.message, "服务商异常（HTTP 502）\n服务恢复后继续适配");
    assert_eq!(
        app.store.get(&id).await.unwrap().extra["taskSummary"]["succeeded"],
        false
    );
}

#[test]
fn explicit_and_saved_adaptation_objectives_take_precedence_over_defaults() {
    use AdaptationObjective::{Develop, ExpandCoverage, Repair};
    assert_eq!(
        resolve_adaptation_objective(Some(ExpandCoverage), Some(Repair), true, "字体错误", true),
        ExpandCoverage
    );
    assert_eq!(
        resolve_adaptation_objective(None, Some(Develop), true, "字体错误", true),
        Develop
    );
    assert_eq!(
        resolve_adaptation_objective(None, None, true, "字体错误", false),
        Repair
    );
    assert_eq!(
        resolve_adaptation_objective(None, None, true, "", true),
        Repair
    );
    assert_eq!(
        resolve_adaptation_objective(None, None, true, "", false),
        ExpandCoverage
    );
    assert_eq!(
        resolve_adaptation_objective(None, None, false, "", false),
        Develop
    );
}

#[tokio::test]
async fn adaptation_defaults_restore_session_objectives_and_recent_explicit_choices() {
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    let data = root.path().join("data");
    let app = Application::open(data.clone(), &crate::ToolPaths::new("missing"))
        .await
        .unwrap();
    let mut project = app.add_project(&game).await.unwrap();
    project
        .extra
        .insert("adapterId".into(), json!("engine.fixture"));
    app.store.save(&project).await.unwrap();
    assert_eq!(
        app.recognition_objective(&project.id).await.unwrap(),
        AdaptationObjective::Develop
    );
    assert_eq!(
        app.adaptation_objective(&project.id, "修复字体")
            .await
            .unwrap(),
        AdaptationObjective::Repair
    );
    assert_eq!(
        app.adaptation_objective(&project.id, "").await.unwrap(),
        AdaptationObjective::ExpandCoverage
    );
    write_json(
        &app.project_directory(&project.id)
            .unwrap()
            .join("adaptation/current/session.json"),
        &json!({"objective":1}),
    )
    .unwrap();
    assert_eq!(
        app.recognition_objective(&project.id).await.unwrap(),
        AdaptationObjective::Repair
    );
    assert_eq!(
        app.adaptation_objective(&project.id, "补全菜单")
            .await
            .unwrap(),
        AdaptationObjective::Repair
    );
    project
        .extra
        .insert("adaptationObjective".into(), json!("ExpandCoverage"));
    app.store.save(&project).await.unwrap();
    let id = project.id;
    drop(app);
    let reopened = Application::open(data, &crate::ToolPaths::new("missing"))
        .await
        .unwrap();
    assert_eq!(
        reopened.recognition_objective(&id).await.unwrap(),
        AdaptationObjective::ExpandCoverage
    );
    assert_eq!(
        reopened
            .adaptation_objective(&id, "补全菜单")
            .await
            .unwrap(),
        AdaptationObjective::ExpandCoverage
    );
}
