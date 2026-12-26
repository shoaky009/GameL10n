use super::*;
use super::{
    archives::inspect_archive_samples, samples::deterministic, templates::template_skip_reason,
};

fn fixture(
    root: &Path,
    format: &str,
    resource: &str,
) -> (EngineService, AdaptationRequest<'static>, PathBuf, Session) {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let workspace = root.join("adaptation/current");
    fs::create_dir_all(workspace.join("work")).unwrap();
    fs::create_dir_all(root.join("game")).unwrap();
    let request = AdaptationRequest {
        game_id: "automatic-fixture".into(),
        game_directory: root.join("game"),
        inputs: AdaptationInputs::default(),
        project_directory: root.into(),
        package_directory: root.join("extensions"),
        package_directories: vec![],
        reference_package_directories: vec![],
        indexed_packages: Default::default(),
        user_instruction: String::new(),
        objective: "Develop".into(),
        improve_existing: false,
        require_model_analysis: false,
        resume_session: false,
        limits: AdaptationLimits::default(),
        baseline_units: &[],
        reuse_failures: vec![],
        builtin_probes: vec![],
        discovery_inventory: None,
    };
    let mut state = Session::from(SessionRecord {
        game_id: request.game_id.clone(),
        game_directory: request.game_directory.clone(),
        objective: "Develop".into(),
        ..Default::default()
    });
    state.extra.insert("builtinDiscovery".into(),json!({"revision":6,"candidates":[{"format":format,"evidenceKind":"script-signature","sampleFiles":[resource]}]}));
    state.extra.insert(
        "launchInspection".into(),
        json!({"partial":false,"localeProfiles":[],"launchScripts":[],"errorLogs":[]}),
    );
    (
        EngineService::new(&repo, crate::ToolPaths::development()),
        request,
        workspace,
        state,
    )
}

fn paired_table() -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend(16_u32.to_le_bytes());
    bytes.extend(0_u32.to_le_bytes());
    bytes.extend(4_u32.to_le_bytes());
    bytes.extend([b'A' ^ 255, b'B' ^ 255, b'C' ^ 255, 0]);
    bytes
}

#[tokio::test]
async fn automatic_component_trials_are_opt_in_and_leave_a_native_trial_slot() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path(), "Renpy", "scene.rpy");
    if !service.tools.vntextpatch().is_file() {
        return;
    }
    let game = &request.game_directory;
    fs::write(game.join("scene.rpy"), "label start:\n    \"こんにちは\"\n").unwrap();
    for i in 0..4 {
        fs::write(game.join(format!("neko{i}.txt")), b"NEKOSDK_ADVSCRIPT2\0").unwrap();
        fs::write(game.join(format!("script{i}.ain")), b"AI2\0payload").unwrap();
    }
    fs::write(game.join("scene.wsc"), b"unrelated").unwrap();
    fs::write(game.join("scene.scn"), b"PSB\0payload").unwrap();
    fs::create_dir_all(game.join("paired")).unwrap();
    fs::write(game.join("paired/TBLSTR.ARC"), paired_table()).unwrap();
    fs::write(game.join("paired/TBLSTR.ARI"), [2, 0, 0, 0, 4, 0, 0, 0]).unwrap();
    fs::create_dir_all(game.join("embedded")).unwrap();
    fs::write(game.join("embedded/TBLSTR.ARC"), b"UF01payload").unwrap();
    let token = CancellationToken::new();
    let discovery = crate::adaptation_context::inspect_builtin_discovery(game, &token).unwrap();
    let discovered = discovery["components"].as_array().unwrap();
    for id in [
        "system4-ain",
        "nekosdk-script",
        "willplus-wsc",
        "kirikiri-scn-text",
        "kaguya-tblstr",
        "kaguya-uf01",
    ] {
        assert!(
            discovered.iter().any(|component| component["id"] == id),
            "{id}: {discovery}"
        );
    }
    assert_eq!(
        discovered
            .iter()
            .find(|component| component["id"] == "nekosdk-script")
            .unwrap()["sampleFiles"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    state.extra.insert("builtinDiscovery".into(), discovery);
    run_trials(
        &service,
        &request,
        &workspace,
        &mut state,
        &workspace.join("session.json"),
        &token,
        None,
    )
    .await
    .unwrap();
    let trials = state.extra["builtinTrials"].as_array().unwrap();
    let formats: Vec<_> = trials
        .iter()
        .map(|trial| trial["format"].as_str().unwrap())
        .collect();
    assert_eq!(formats, ["nekosdk-script", "kaguya-tblstr", "Renpy"]);
    assert_eq!(state.sample_checks.checks, 3);
}

#[tokio::test]
async fn automatic_paired_component_uses_bound_originals_and_hashes_both_files() {
    let root = tempfile::tempdir().unwrap();
    let (service, mut request, workspace, mut state) =
        fixture(root.path(), "unused", "ARC/TBLSTR.ARC");
    let game = &request.game_directory;
    fs::create_dir_all(game.join("ARC")).unwrap();
    fs::write(game.join("ARC/TBLSTR.ARC"), b"installed patch").unwrap();
    fs::write(game.join("ARC/TBLSTR.ARI"), b"installed index").unwrap();
    let arc = game.join("ARC/TBLSTR.ARC.bak");
    let ari = game.join("ARC/TBLSTR.ARI.bak");
    fs::write(&arc, paired_table()).unwrap();
    fs::write(&ari, [2, 0, 0, 0, 4, 0, 0, 0]).unwrap();
    request.inputs.files.insert("ARC/TBLSTR.ARC".into(), arc);
    request
        .inputs
        .files
        .insert("ARC/TBLSTR.ARI".into(), ari.clone());
    let token = CancellationToken::new();
    let report = crate::adaptation_context::inspect_builtin_discovery(game, &token).unwrap();
    assert_eq!(report["components"][0]["id"], "kaguya-tblstr");
    state.extra.insert("builtinDiscovery".into(), report);
    let path = workspace.join("session.json");
    run_trials(
        &service, &request, &workspace, &mut state, &path, &token, None,
    )
    .await
    .unwrap();
    let trial = &state.extra["builtinTrials"][0];
    assert_eq!(trial["status"], "passed", "{trial}");
    assert_eq!(trial["unitCount"], 1);
    assert_eq!(trial["roundtripStatus"], "passed");
    assert_eq!(trial["translationStatus"], "inconclusive");
    assert_eq!(trial["representableEditStatus"], "passed");
    assert_eq!(trial["files"], json!(["ARC/TBLSTR.ARC", "ARC/TBLSTR.ARI"]));
    assert_eq!(trial["sourceHashes"].as_object().unwrap().len(), 2);
    let recommendations = trial["recommendedComponents"].as_array().unwrap();
    assert!(
        recommendations
            .iter()
            .any(|component| component["id"] == "kaguya-tblstr")
    );
    assert!(
        recommendations
            .iter()
            .any(|component| component["id"] == "kaguya-wfl1")
    );
    let context = crate::adaptation_context::builtin_context(&state, &BTreeSet::new()).unwrap();
    assert!(context.contains("copy_adapter_components"));
    assert!(context.contains("representableEditStatus"));
    assert!(context.contains("kaguya-tblstr"));
    assert_eq!(state.sample_checks.sample_count, 2);
    assert_eq!(state.sample_checks.sample_bytes, 24);
    run_trials(
        &service, &request, &workspace, &mut state, &path, &token, None,
    )
    .await
    .unwrap();
    assert_eq!(state.sample_checks.cache_hits, 1);
    fs::write(ari, [2, 0, 0, 0, 5, 0, 0, 0]).unwrap();
    run_trials(
        &service, &request, &workspace, &mut state, &path, &token, None,
    )
    .await
    .unwrap();
    assert_eq!(state.sample_checks.cache_hits, 1);
    assert_eq!(state.sample_checks.sample_count, 6);
    assert_eq!(state.extra["builtinTrials"][0]["status"], "failed");
    assert_eq!(
        fs::read(game.join("ARC/TBLSTR.ARC")).unwrap(),
        b"installed patch"
    );
}

#[tokio::test]
async fn manual_pair_trial_discovers_companion_and_does_not_retry_it_as_a_script() {
    let root = tempfile::tempdir().unwrap();
    let (service, _, workspace, mut state) = fixture(root.path(), "unused", "test.arc");
    fs::write(workspace.join("work/sample.arc"), paired_table()).unwrap();
    fs::write(workspace.join("work/sample.ARI"), [2, 0, 0, 0, 4, 0, 0, 0]).unwrap();
    let token = CancellationToken::new();
    let args = json!({"format":"kaguya-tblstr","directory":"work","files":["sample.arc"]});
    let result = component_trials(&service, &workspace, &mut state, &args, &token)
        .await
        .unwrap();
    assert_eq!(result["status"], "passed", "{result}");
    assert!(result["sourceHashes"].get("sample.ARI").is_some());
    let args =
        json!({"format":"kaguya-tblstr","directory":"work","files":["sample.arc","sample.ARI"]});
    let repeated = component_trials(&service, &workspace, &mut state, &args, &token)
        .await
        .unwrap();
    assert_eq!(repeated["cached"], true);
    assert_eq!(state.sample_checks.checks, 2);
    assert_eq!(state.sample_checks.sample_count, 4);
}

#[tokio::test]
async fn existing_implementation_preserves_source_during_local_trials() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path(), "Renpy", "script.rpy");
    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::write(workspace.join("src/adapter.py"), "existing code").unwrap();
    assert!(
        run(
            &service,
            &request,
            &workspace,
            &mut state,
            &workspace.join("session.json"),
            &CancellationToken::new(),
            None
        )
        .await
        .unwrap()
        .is_none()
    );
    assert_eq!(state.extra["automaticTrials"]["status"], "completed");
    assert!(!state.extra.contains_key("automaticTemplate"));
    assert_eq!(
        fs::read_to_string(workspace.join("src/adapter.py")).unwrap(),
        "existing code"
    );
}

#[tokio::test]
async fn saved_messages_prevent_template_creation_before_first_turn() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path(), "Renpy", "script.rpy");
    state
        .messages
        .push(json!({"role":"user","content":"saved context"}));
    assert_eq!(
        template_skip_reason(&request, &workspace, &state, false).unwrap(),
        Some("existing-conversation")
    );
    assert!(
        run_template(
            &service,
            &request,
            &workspace,
            &mut state,
            &workspace.join("session.json"),
            &CancellationToken::new(),
            None
        )
        .await
        .unwrap()
        .is_none()
    );
    assert!(!state.extra.contains_key("automaticTemplate"));
    assert!(!workspace.join("src").exists());
}

#[tokio::test]
async fn required_model_analysis_prevents_local_template_publication() {
    let root = tempfile::tempdir().unwrap();
    let (service, mut request, workspace, mut state) = fixture(root.path(), "Renpy", "script.rpy");
    request.require_model_analysis = true;
    assert!(
        run(
            &service,
            &request,
            &workspace,
            &mut state,
            &workspace.join("session.json"),
            &CancellationToken::new(),
            None
        )
        .await
        .unwrap()
        .is_none()
    );
    assert!(!state.extra.contains_key("automaticTemplate"));
    assert_eq!(state.extra["automaticTrials"]["status"], "completed");
    assert!(!workspace.join("src").exists());
}

#[tokio::test]
async fn template_checks_complete_scope_and_launch_before_writing_source() {
    for resource in ["archive.xp3", "other.ybn", "locale.config"] {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) = fixture(root.path(), "Renpy", "script.rpy");
        fs::write(
            request.game_directory.join("script.rpy"),
            "label start:\n    \"こんにちは\"\n",
        )
        .unwrap();
        fs::write(
            request.game_directory.join(resource),
            b"additional resource",
        )
        .unwrap();
        if resource == "locale.config" {
            state.extra.get_mut("launchInspection").unwrap()["localeProfiles"] =
                json!([{"path":resource}]);
        }
        assert!(
            run_template(
                &service,
                &request,
                &workspace,
                &mut state,
                &workspace.join("session.json"),
                &CancellationToken::new(),
                None
            )
            .await
            .unwrap()
            .is_none()
        );
        assert_eq!(state.extra["automaticTemplate"]["status"], "incomplete");
        assert!(!workspace.join("src").exists());
        assert!(state.verified_package.is_none());
    }
}

#[tokio::test]
async fn deterministic_native_failure_keeps_diagnostics_and_reuses_fingerprint() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path(), "Majiro", "bad.mjo");
    if !service.tools.vntextpatch().is_file() {
        return;
    }
    state.total_turns = 42;
    state.extra.insert(
        "reuseFailures".into(),
        json!([{"id":"engine.old","failedStage":"extraction"}]),
    );
    fs::write(
        request.game_directory.join("bad.mjo"),
        b"invalid format bytes",
    )
    .unwrap();
    let path = workspace.join("session.json");
    let token = CancellationToken::new();
    run_trials(
        &service, &request, &workspace, &mut state, &path, &token, None,
    )
    .await
    .unwrap();
    assert_eq!(state.extra["automaticTrials"]["status"], "completed");
    let first = &state.extra["builtinTrials"][0];
    assert_eq!(first["status"], "failed");
    assert!(deterministic(&first["diagnostic"]));
    assert!(first["fingerprint"].as_str().is_some());
    let fingerprint = first["fingerprint"].clone();
    assert_eq!(state.sample_checks.checks, 1);
    assert_eq!(state.sample_checks.sample_count, 1);
    assert_eq!(state.sample_checks.sample_bytes, 20);
    assert_eq!(state.sample_checks.cache_hits, 0);
    run_trials(
        &service, &request, &workspace, &mut state, &path, &token, None,
    )
    .await
    .unwrap();
    assert_eq!(state.extra["automaticTrials"]["reused"], 1);
    assert_eq!(state.sample_checks.checks, 2);
    assert_eq!(state.sample_checks.sample_bytes, 40);
    assert_eq!(state.sample_checks.cache_hits, 1);
    assert_eq!(state.extra["builtinTrials"].as_array().unwrap().len(), 1);
    assert_eq!(state.extra["builtinTrials"][0]["fingerprint"], fingerprint);
    assert_eq!(
        fs::read(request.game_directory.join("bad.mjo")).unwrap(),
        b"invalid format bytes"
    );
}

#[tokio::test]
async fn resumed_trials_do_not_replace_existing_working_resources() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path(), "KirikiriKs", "scene.ks");
    state.total_turns = 118;
    fs::write(request.game_directory.join("scene.ks"), b"installed patch").unwrap();
    fs::create_dir_all(workspace.join("resources")).unwrap();
    fs::write(workspace.join("resources/scene.ks"), b"original snapshot").unwrap();
    run_trials(
        &service,
        &request,
        &workspace,
        &mut state,
        &workspace.join("session.json"),
        &CancellationToken::new(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        fs::read(workspace.join("resources/scene.ks")).unwrap(),
        b"original snapshot"
    );
    assert!(
        state.extra["automaticTrials"]["skipped"][0]
            .as_str()
            .unwrap()
            .contains("未替换")
    );
    assert!(!state.extra.contains_key("builtinTrials"));
}

#[tokio::test]
async fn psb_samples_keep_component_failures_without_accepting_adapters() {
    let root = tempfile::tempdir().unwrap();
    let (service, _, workspace, mut state) = fixture(root.path(), "KirikiriKs", "archive.xp3");
    fs::write(
        workspace.join("work/scene.ks"),
        b"PSB\0\x03\0\0\0partial header",
    )
    .unwrap();
    fs::write(
        workspace.join("work/unrelated.rpy"),
        "label start:\n    \"無関係\"\n",
    )
    .unwrap();
    let result = inspect_samples(
        &service,
        &workspace,
        &mut state,
        &["work/scene.ks".into()],
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(result["components"][0]["id"], "kirikiri-scn-text");
    assert_eq!(
        result["components"][0]["sampleFiles"],
        json!(["work/scene.ks"])
    );
    assert_eq!(result["candidates"], json!([]));
    assert_eq!(result["status"], "completed", "{result}");
    assert_eq!(result["trials"][0]["parseStatus"], "failed", "{result}");
    assert_eq!(result["trials"][0]["roundtripStatus"], "not-run");
    assert_eq!(result["trials"][0]["translationStatus"], "not-run");
    let repeated = inspect_samples(
        &service,
        &workspace,
        &mut state,
        &["work/scene.ks".into()],
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(repeated["trials"][0]["cached"], true, "{repeated}");
    assert_eq!(repeated["trials"][0]["parseStatus"], "failed");
    assert!(state.verified_package.is_none());
    assert!(!workspace.join("src").exists());
}

#[test]
fn sample_paths_are_optional_bounded_and_confined_to_working_copies() {
    let root = tempfile::tempdir().unwrap();
    assert!(sample_files(root.path(), &json!({})).unwrap().is_empty());
    for files in [
        json!(["src/adapter.py"]),
        json!(["work/../../outside.ks"]),
        json!(["work/a.ks", "work/A.ks"]),
        json!(vec!["work/a.ks"; 13]),
    ] {
        assert!(sample_files(root.path(), &json!({"sampleFiles":files})).is_err());
    }
    assert_eq!(
        sample_files(
            root.path(),
            &json!({"sampleFiles":["work/unpacked/scene.ks"]})
        )
        .unwrap(),
        ["work/unpacked/scene.ks"]
    );
}

#[test]
fn trial_cache_refreshes_matching_samples_and_evicts_the_oldest_observation() {
    let mut state = Session::default();
    state.extra.insert("builtinTrials".into(), Value::Null);
    let files = ["scene.ks".to_owned()];
    let result = json!({"format":"KirikiriKs","status":"failed"});
    for index in 0..MAX_RETAINED_TRIALS {
        remember_trial(&mut state, &format!("work/{index}"), &files, &result);
    }
    let passed = json!({"format":"KirikiriKs","status":"passed"});
    remember_trial(&mut state, "work/0", &files, &passed);
    remember_trial(&mut state, "work/0", &["other.ks".into()], &result);

    let trials = state.extra["builtinTrials"].as_array().unwrap();
    assert_eq!(trials.len(), MAX_RETAINED_TRIALS);
    assert_eq!(trials[0]["directory"], "work/2");
    let updated = &trials[trials.len() - 2];
    assert_eq!(updated["directory"], "work/0");
    assert_eq!(updated["files"], json!(files));
    assert_eq!(updated["status"], "passed");
    assert_eq!(trials.last().unwrap()["files"], json!(["other.ks"]));
    assert!(passed.get("observedAt").is_none());
}

#[test]
fn builtin_trial_preserves_warning_order_and_limits_previews() {
    let warnings: Vec<_> = (0..14)
        .map(|i| format!("{i}{}", "警告😀".repeat(200)))
        .collect();
    let extraction = crate::protocol::ExtractionResult {
        units: Vec::new(),
        warnings: warnings.clone(),
    };
    let mut result = json!({});
    record_trial_extraction(extraction, &BTreeSet::new(), &mut result).unwrap();
    let expected: Vec<_> = warnings
        .iter()
        .take(12)
        .map(|warning| warning.chars().take(500).collect::<String>())
        .collect();
    assert_eq!(result["warnings"], json!(expected));
}

#[tokio::test]
async fn builtin_trial_rejects_duplicate_inputs_and_does_not_record_cancelled_results() {
    let root = tempfile::tempdir().unwrap();
    let (service, _, workspace, mut state) = fixture(root.path(), "KirikiriKs", "scene.ks");
    let mut args = json!({
        "format":"KirikiriKs","directory":"work","files":["scene.ks","SCENE.ks"],
        "checkRoundtrip":false,
    });
    let token = CancellationToken::new();
    let rejected = service
        .try_builtin_sample(&workspace, &mut state, &args, &token)
        .await
        .unwrap();
    assert_eq!(rejected["status"], "rejected");
    assert_eq!(rejected["stage"], "inputs");
    assert_eq!(rejected["parseStatus"], "not-run");
    assert_eq!(rejected["roundtripStatus"], "skipped");
    assert_eq!(rejected["translationStatus"], "not-run");
    assert!(rejected["error"].as_str().unwrap().contains("重复路径"));

    let saved = state.extra["builtinTrials"].clone();
    token.cancel();
    args["files"] = json!(["scene.ks"]);
    assert!(matches!(
        service
            .try_builtin_sample(&workspace, &mut state, &args, &token)
            .await,
        Err(EngineError::Cancelled)
    ));
    assert_eq!(state.extra["builtinTrials"], saved);
    assert_eq!(state.sample_checks.checks, 2);
}

#[tokio::test]
async fn builtin_trial_can_preview_extracted_text_without_running_builds() {
    let root = tempfile::tempdir().unwrap();
    let (service, _, workspace, mut state) = fixture(root.path(), "KirikiriKs", "scene.ks");
    if !service.tools.vntextpatch().is_file() {
        return;
    }
    let text = "試験".repeat(200);
    fs::write(
        workspace.join("work/scene.ks"),
        format!("\u{feff}[cm]\n{text}[p]\n"),
    )
    .unwrap();
    let args = json!({
        "format":"KirikiriKs","directory":"work","files":["scene.ks"],
        "checkRoundtrip":false,"checkTranslation":false,
    });
    let result = service
        .try_builtin_sample(&workspace, &mut state, &args, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result["status"], "passed", "{result}");
    assert_eq!(result["stage"], "complete");
    assert_eq!(result["parseStatus"], "passed");
    assert_eq!(result["roundtripStatus"], "skipped");
    assert_eq!(result["translationStatus"], "skipped");
    assert_eq!(
        result["samples"][0]["text"],
        text.chars().take(300).collect::<String>()
    );
    let warnings = result["warnings"].as_array().unwrap();
    assert!(
        warnings
            .last()
            .unwrap()
            .as_str()
            .unwrap()
            .contains("仅检查所选样本")
    );
    assert_eq!(
        state.extra["builtinTrials"][0]["samples"],
        result["samples"]
    );
    assert_eq!(state.api_requests(), 0);
}

#[tokio::test]
async fn workspace_trials_reuse_content_hashes_and_preserve_existing_adapter() {
    let root = tempfile::tempdir().unwrap();
    let (service, _, workspace, mut state) = fixture(root.path(), "KirikiriKs", "archive.xp3");
    if !service.tools.vntextpatch().is_file() {
        return;
    }
    fs::write(
        workspace.join("work/scene.ks"),
        "\u{feff}[cm]\nこんにちは[p]\n",
    )
    .unwrap();
    state.total_turns = 118;
    state.resource_patterns = vec!["**/*.xp3".into()];
    let verified = json!({"id":"engine.existing","version":"1.0.0"});
    state.verified_package = Some(verified.clone());
    let files = ["work/scene.ks".into()];
    let token = CancellationToken::new();
    let requests_before = state.api_requests();
    let first = inspect_samples(&service, &workspace, &mut state, &files, &token)
        .await
        .unwrap();
    assert_eq!(first["trials"][0]["status"], "passed", "{first}");
    assert_eq!(first["trials"][0]["roundtripStatus"], "passed");
    assert_eq!(first["trials"][0]["cached"], false);
    assert_eq!(first["trials"][0]["reuseCall"]["tool"], "copy_adapter");
    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::write(workspace.join("src/adapter.py"), "existing adapter").unwrap();
    let second = inspect_samples(&service, &workspace, &mut state, &files, &token)
        .await
        .unwrap();
    assert_eq!(second["trials"][0]["cached"], true);
    assert!(second["trials"][0]["reuseCall"].is_null());
    assert!(
        second["trials"][0]["nextAction"]
            .as_str()
            .unwrap()
            .contains("保留当前适配器入口")
    );
    fs::write(
        workspace.join("work/scene.ks"),
        "\u{feff}[cm]\nこんにちは[p]\n[cm]\n次の台詞[p]\n",
    )
    .unwrap();
    let changed = inspect_samples(&service, &workspace, &mut state, &files, &token)
        .await
        .unwrap();
    assert_eq!(changed["trials"][0]["cached"], false);
    assert!(
        changed["trials"][0]["unitCount"].as_u64().unwrap()
            > first["trials"][0]["unitCount"].as_u64().unwrap()
    );
    assert_eq!(
        fs::read_to_string(workspace.join("src/adapter.py")).unwrap(),
        "existing adapter"
    );
    assert_eq!(state.resource_patterns, ["**/*.xp3"]);
    assert_eq!(state.verified_package, Some(verified));
    assert_eq!(state.api_requests(), requests_before);
}

#[tokio::test]
#[cfg(windows)]
async fn oversized_backup_samples_are_rejected_before_opening_or_copying() {
    use std::os::windows::fs::OpenOptionsExt;
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path(), "KirikiriKs", "scene.ks");
    let backup = request.game_directory.join("scene.ks.bak");
    let exclusive = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(&backup)
        .unwrap();
    exclusive.set_len(MAX_TRIAL_SAMPLE_BYTES + 1).unwrap();
    state.bindings.root = Some(request.game_directory.clone());
    state
        .bindings
        .files
        .insert("scene.ks".into(), backup.clone());
    state
        .extra
        .insert("resourceHashes".into(), json!({"scene.ks":"unused"}));
    let args = json!({"format":"KirikiriKs","directory":"resources","files":["scene.ks"]});
    let result = service
        .try_builtin_sample(&workspace, &mut state, &args, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result["status"], "limit-exceeded", "{result}");
    let error = try_cached_sample(
        &service,
        &workspace,
        &mut state,
        "KirikiriKs",
        "resources",
        &["scene.ks".into()],
        &CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("64 MiB"), "{error}");
    assert!(!workspace.join("resources/scene.ks").exists());
}

#[tokio::test]
async fn analysis_reads_original_backup_paths_without_materializing_resources() {
    let root = tempfile::tempdir().unwrap();
    let (service, mut request, workspace, mut state) =
        fixture(root.path(), "KirikiriKs", "scene.bin");
    if !service.tools.python().is_file() {
        return;
    }
    let backup = request.game_directory.join("scene.bin.bak");
    fs::write(&backup, b"original").unwrap();
    fs::write(request.game_directory.join("scene.bin"), b"installed patch").unwrap();
    request
        .inputs
        .files
        .insert("scene.bin".into(), backup.clone());
    request
        .inputs
        .hashes
        .insert("scene.bin".into(), hash_file(&backup).unwrap());
    let token = CancellationToken::new();
    resources::stage(
        &request,
        &workspace,
        &mut state,
        &["scene.bin".into()],
        false,
        &token,
        None,
    )
    .unwrap();
    let result = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "run_engine_python",
            &json!({
        "script":"work/inspect.py", "content":r#"from pathlib import Path
assert resource_paths['scene.bin'].name == 'scene.bin.bak'
assert resource_paths['scene.bin'].read_bytes() == b'original'
for path in [resource_paths['scene.bin'], resource_directory / 'new.bin']:
    try:
        path.write_bytes(b'changed')
    except PermissionError:
        pass
    else:
        raise AssertionError('input write succeeded')
Path('work/result.json').write_text('{}', encoding='utf8')
"#}),
            &token,
            None,
        )
        .await
        .unwrap();
    assert_eq!(result["success"], true, "{result}");
    assert!(
        fs::read_dir(workspace.join("resources"))
            .unwrap()
            .next()
            .is_none()
    );
    assert!(!request.game_directory.join("new.bin").exists());
    assert_eq!(fs::read(&backup).unwrap(), b"original");
    assert_eq!(
        fs::read(request.game_directory.join("scene.bin")).unwrap(),
        b"installed patch"
    );
    fs::write(&backup, b"unlocked after analysis").unwrap();
}

#[tokio::test]
async fn python_output_samples_are_tried_in_the_same_tool_call() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) =
        fixture(root.path(), "KirikiriKs", "archive.xp3");
    if !service.tools.vntextpatch().is_file() || !service.tools.python().is_file() {
        return;
    }
    let args = json!({"script":"work/decode.py","content":"from pathlib import Path\nPath('work/scene.ks').write_text('[cm]\\nこんにちは[p]\\n', encoding='utf-8-sig')\n"});
    let result = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "run_engine_python",
            &args,
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        result["builtinSamples"]["trials"][0]["status"], "passed",
        "{result}"
    );
    assert_eq!(state.api_requests(), 0);
    assert!(!workspace.join("src").exists());
}

#[tokio::test]
async fn declared_ain_and_wsc_outputs_are_trialed_after_python() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path(), "unused", "game.arc");
    if !service.tools.python().is_file() || service.current_reference().is_err() {
        return;
    }
    let result = service.adaptation_tool(
        &request, &workspace, &mut state, "run_engine_python",
        &json!({"script":"work/decode.py", "content":r#"from pathlib import Path
import struct, zlib
from python.engines.alicesoft import cipher
message = cipher(b'Hello', decrypt=False)
raw = b'VERS' + struct.pack('<I', 6) + b'CODE' + bytes(4) + b'FUNC'
raw += b'MSG1' + struct.pack('<III', 1, 0, len(message)) + message + b'MAIN'
compressed = zlib.compress(raw)
Path('work/Scenario.AIN').write_bytes(b'AI2\0' + bytes(4) + struct.pack('<II', len(raw), len(compressed)) + compressed)
wsc = b'\x41\0\0\0\0Hello\0\xff' + bytes(range(8))
Path('work/Scenario.WSC').write_bytes(bytes(((b << 2) & 255) | (b >> 6) for b in wsc))
"#}),
        &CancellationToken::new(), None,
    ).await.unwrap();
    let trials = result["builtinSamples"]["trials"]
        .as_array()
        .expect("automatic sample trials");
    for (format, file) in [
        ("system4-ain", "Scenario.AIN"),
        ("willplus-wsc", "Scenario.WSC"),
    ] {
        let trial = trials
            .iter()
            .find(|trial| trial["format"] == format)
            .unwrap_or_else(|| panic!("missing {format}: {result}"));
        assert_eq!(trial["parseStatus"], "passed", "{result}");
        assert_eq!(trial["roundtripStatus"], "passed", "{result}");
        assert!(trial["sourceHashes"][file].is_string(), "{result}");
    }
}

#[tokio::test]
async fn named_python_output_sample_is_checked_with_its_companion() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path(), "unused", "game.arc");
    if !service.tools.python().is_file() || service.current_reference().is_err() {
        return;
    }
    let result = service.adaptation_tool(
        &request, &workspace, &mut state, "run_engine_python",
        &json!({
            "script":"work/decode.py",
            "content":format!("from pathlib import Path\nPath('work/TbLsTr.ArC').write_bytes(bytes({:?}))\nPath('work/TBLSTR.ARI').write_bytes(bytes([2, 0, 0, 0, 4, 0, 0, 0]))", paired_table())
        }),
        &CancellationToken::new(), None,
    ).await.unwrap();
    assert_eq!(
        result["builtinSamples"]["components"][0]["id"], "kaguya-tblstr",
        "{result}"
    );
    let trial = &result["builtinSamples"]["trials"][0];
    assert_eq!(trial["status"], "passed", "{result}");
    assert_eq!(trial["sourceHashes"].as_object().unwrap().len(), 2);
    assert_eq!(state.sample_checks.sample_count, 2);
}

#[tokio::test]
async fn memory_samples_receive_native_stage_checks_without_model_requests() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path(), "KirikiriKs", "game.xp3");
    if !service.tools.vntextpatch().is_file() || !service.tools.python().is_file() {
        return;
    }
    let result = service.adaptation_tool(&request, &workspace, &mut state, "run_engine_python",
        &json!({"script":"work/decode.py","workingDirectory":"work","content":"save_sample('work/scene.ks', '[cm]\\nこんにちは[p]\\n[cm]\\n保持原文[p]\\n'.encode('utf-8-sig'))"}),
        &CancellationToken::new(), None).await.unwrap();
    let trial = &result["builtinSamples"]["trials"][0];
    assert_eq!(result["success"], true, "{result}");
    assert_eq!(trial["parseStatus"], "passed", "{result}");
    assert_eq!(trial["roundtripStatus"], "passed");
    assert_eq!(trial["translationStatus"], "passed");
    assert_eq!(trial["runtimeStatus"], "not-tested");
    assert_eq!(state.api_requests(), 0);
    assert!(state.verified_package.is_none());
    assert!(!workspace.join("src").exists());
}

#[tokio::test]
async fn saved_puppet_dialogue_sample_offers_the_build_component() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path(), "KirikiriKs", "game.xp3");
    if !service.tools.python().is_file() {
        return;
    }
    let result = service.adaptation_tool(&request, &workspace, &mut state, "run_engine_python",
        &json!({"script":"work/sample.py","content":"save_sample('work/cメッセージ.tjs', b'/* PuppetEngine */')\nsave_sample('work/menu.tjs', b'/* PuppetEngine */')"}),
        &CancellationToken::new(), None).await.unwrap();
    let components = result["builtinSamples"]["components"].as_array().unwrap();
    assert_eq!(components.len(), 1, "{result}");
    assert_eq!(
        components[0]["sampleFiles"],
        json!(["work/cメッセージ.tjs"])
    );
    let call = &components[0]["copyCall"];
    service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            call["tool"].as_str().unwrap(),
            &call["arguments"],
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    for module in ["kirikiri_puppet_font", "patch_font", "sfnt"] {
        assert!(workspace.join(format!("src/tools/{module}.py")).is_file());
    }
    assert_eq!(state.api_requests(), 0);
}

#[tokio::test]
async fn decoded_layout_samples_reveal_an_unfamiliar_root_in_the_same_probe() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path(), "KirikiriKs", "game.xp3");
    if !service.tools.python().is_file() || service.current_reference().is_err() {
        return;
    }
    fs::write(
        workspace.join("work/tree.py"),
        include_str!("../../tests/fixtures/kirikiri_scn_fixture.py"),
    )
    .unwrap();
    let script = r#"import runpy
psb = runpy.run_path('work/tree.py')['psb']
scene = {'scenes': [{'texts': [['id', [[None, 'Hello', 5, 'Hello', 'Hello']], None, None, None]]}]}
trees = {'a': scene, 'b': scene, 'c': {'config': 'other'}}
for name in select_script_samples({key: tree.keys() for key, tree in trees.items()}):
    save_sample('work/' + name + '.scn', psb(trees[name]))
"#;
    let result = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "run_engine_python",
            &json!({"script":"work/sample.py","content":script}),
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    let trials = result["builtinSamples"]["trials"].as_array().unwrap();
    assert_eq!(trials.len(), 2, "{result}");
    for (path, status) in [("a.scn", "passed"), ("c.scn", "failed")] {
        assert!(
            trials.iter().any(|trial| {
                trial["sourceHashes"].get(path).is_some() && trial["parseStatus"] == status
            }),
            "{result}"
        );
    }
    assert_eq!(state.api_requests(), 0);
}

#[tokio::test]
async fn component_samples_preserve_checks_across_recovery_and_invalidate_changed_bytes() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path(), "KirikiriKs", "game.xp3");
    if !service.tools.python().is_file() || service.current_reference().is_err() {
        return;
    }
    fs::write(
        workspace.join("work/scn_fixture.py"),
        include_str!("../../tests/fixtures/kirikiri_scn_fixture.py"),
    )
    .unwrap();
    let script = "import runpy\npsb=runpy.run_path('work/scn_fixture.py')['psb']\ntree={'scenes':[{'title':'Opening','texts':[['actor',[[None,'Original',8,'Original','Original']],None,None,None]]}]}\nsave_sample('work/scene.scn', psb(tree))\n";
    let token = CancellationToken::new();
    let result = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "run_engine_python",
            &json!({"script":"work/decode.py","content":script}),
            &token,
            None,
        )
        .await
        .unwrap();
    let trial = &result["builtinSamples"]["trials"][0];
    assert_eq!(trial["format"], "kirikiri-scn-text", "{result}");
    assert_eq!(
        trial["recommendedComponents"][0]["id"], "kirikiri-scn-parallel",
        "{result}"
    );
    for field in ["parseStatus", "roundtripStatus", "translationStatus"] {
        assert_eq!(trial[field], "passed", "{field}: {result}");
    }
    let path = workspace.join("session.json");
    save_session(&path, &mut state).await.unwrap();
    let mut restored = load_session(&path).unwrap();
    let result = inspect_samples(
        &service,
        &workspace,
        &mut restored,
        &["work/scene.scn".into()],
        &token,
    )
    .await
    .unwrap();
    assert_eq!(result["trials"][0]["cached"], true, "{result}");
    assert_eq!(
        result["trials"][0]["recommendedComponents"], trial["recommendedComponents"],
        "{result}"
    );
    let result = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut restored,
            "run_engine_python",
            &json!({"script":"work/decode.py","content":script.replace("Opening", "Changed")}),
            &token,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        result["builtinSamples"]["trials"][0]["cached"], false,
        "{result}"
    );
    assert!(restored.verified_package.is_none());
    assert!(restored.workflow.verification_args.is_none());
    assert_eq!(restored.api_requests(), 0);
    assert!(!workspace.join("src").exists());
}

#[tokio::test]
async fn translated_sample_readback_rejects_changes_to_untouched_metadata() {
    let root = tempfile::tempdir().unwrap();
    let (service, _, workspace, _) = fixture(root.path(), "KirikiriKs", "game.xp3");
    if !service.tools.vntextpatch().is_file() {
        return;
    }
    let source = workspace.join("work");
    fs::write(
        source.join("scene.ks"),
        "\u{feff}[cm]\nこんにちは[p]\n[cm]\n保持原文[p]\n",
    )
    .unwrap();
    let token = CancellationToken::new();
    let mut response = json!({});
    let mut request = AdapterRequest::new("extract", &source);
    request.resource_files = Some(vec!["scene.ks".into()]);
    let mut units = trial_response(&service, request, "KirikiriKs", &mut response, &token)
        .await
        .unwrap()
        .extraction
        .unwrap()
        .units;
    assert!(units.len() >= 2);
    units[1].speaker = Some("unexpected speaker".into());
    let result = check_translation(
        &service,
        &source,
        "KirikiriKs",
        &["scene.ks".into()],
        &units,
        &mut response,
        &token,
    )
    .await;
    assert!(result.is_err(), "{response}");
    assert_eq!(response["stage"], "translation-readback");
    assert_eq!(response["translationStatus"], "failed");
    assert_eq!(
        response["issues"][0]["fieldDifferences"][0]["field"],
        "speaker"
    );
}

#[tokio::test]
async fn eagls_component_reuses_parse_and_roundtrip_when_encoding_is_not_ready() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path(), "Eagls", "game.pak");
    if !service.tools.python().is_file() || service.current_reference().is_err() {
        return;
    }
    let script = "from python.engines.eagls import crypt_script\nheader=b'START'.ljust(32,b'\\0')+bytes(3600-32)\nplain=header+'$START\\r\\n#太郎&1\"本文\"\\r\\n'.encode('cp932')+b'\\x83\\x83'\nsave_sample('work/sample.dat',crypt_script(plain,text_offset=3600,key=b'EAGLS_SYSTEM',version=2))\n";
    let token = CancellationToken::new();
    let result = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "run_engine_python",
            &json!({"script":"work/sample.py","content":script}),
            &token,
            None,
        )
        .await
        .unwrap();
    assert_eq!(result["success"], true, "{result}");
    let args = json!({"format":"eagls-script","directory":"work","files":["sample.dat"]});
    let result = service
        .try_builtin_sample(&workspace, &mut state, &args, &token)
        .await
        .unwrap();
    assert_eq!(result["parseStatus"], "passed", "{result}");
    assert_eq!(result["roundtripStatus"], "passed");
    assert_eq!(result["translationStatus"], "failed");
    assert_eq!(result["diagnostic"]["errorType"], "UnicodeEncodeError");
    assert_eq!(result["profile"]["version"], 2);
    assert_eq!(result["profile"]["text_offset"], 3600);
    let before = state.sample_checks.clone();
    let repeated = service
        .try_builtin_sample(&workspace, &mut state, &args, &token)
        .await
        .unwrap();
    assert_eq!(repeated["cached"], true);
    let cached_metrics = state.sample_checks.since(&before);
    assert_eq!(cached_metrics.checks, 1);
    assert_eq!(cached_metrics.sample_count, 1);
    assert_eq!(
        cached_metrics.sample_bytes,
        fs::metadata(workspace.join("work/sample.dat"))
            .unwrap()
            .len()
    );
    assert_eq!(cached_metrics.cache_hits, 1);
    fs::write(workspace.join("work/sample.dat"), b"changed sample").unwrap();
    let changed = service
        .try_builtin_sample(&workspace, &mut state, &args, &token)
        .await
        .unwrap();
    assert_eq!(changed["cached"], false);
    assert_ne!(changed["sourceHashes"], repeated["sourceHashes"]);
    assert_eq!(state.api_requests(), 0);
    assert!(state.verified_package.is_none());
    assert!(!workspace.join("src").exists());
}

#[tokio::test]
async fn continuation_discovers_existing_samples_without_a_declared_file_list() {
    let root = tempfile::tempdir().unwrap();
    let (service, _, workspace, mut state) = fixture(root.path(), "Renpy", "game.rpa");
    if !service.tools.vntextpatch().is_file() {
        return;
    }
    fs::create_dir_all(workspace.join("work/decoded")).unwrap();
    fs::write(workspace.join("work/decoded/ReAdMe.TxT"), b"YSTBpayload").unwrap();
    for (file, text) in [
        ("a.rpy", "label a:\n    return\n"),
        ("b.rpy", "label b:\n    return\n"),
        ("c.rpy", "label c:\n    \"こんにちは\"\n"),
    ] {
        fs::write(workspace.join("work/decoded").join(file), text).unwrap();
    }
    fs::write(
        workspace.join("work/decoded/scene.scn"),
        b"PSB\0\x03\0\0\0partial header",
    )
    .unwrap();
    state.total_turns = 118;
    let requests = state.api_requests();
    inspect_workspace(&service, &workspace, &mut state, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(state.extra["workspaceSamples"]["trialCount"], 2);
    assert_eq!(state.sample_checks.checks, 2);
    let expected_samples = state.extra["builtinTrials"]
        .as_array()
        .unwrap()
        .iter()
        .map(|trial| trial["files"].as_array().unwrap().len() as u64)
        .sum::<u64>();
    assert_eq!(state.sample_checks.sample_count, expected_samples);
    let before = state.sample_checks.clone();
    inspect_workspace(&service, &workspace, &mut state, &CancellationToken::new())
        .await
        .unwrap();
    let cached_metrics = state.sample_checks.since(&before);
    assert_eq!(cached_metrics.checks, 2);
    assert_eq!(cached_metrics.cache_hits, 2);
    assert_eq!(cached_metrics.sample_count, before.sample_count);
    assert_eq!(cached_metrics.sample_bytes, before.sample_bytes);
    assert_eq!(state.extra["builtinTrials"][0]["status"], "passed");
    assert_eq!(state.extra["builtinTrials"][0]["unitCount"], 1);
    assert_eq!(state.api_requests(), requests);
    assert!(!workspace.join("src").exists());
    assert!(state.verified_package.is_none());
    let context = decision::build(&mut state, &workspace, &BTreeSet::new()).unwrap();
    let visible = context
        .replay
        .messages
        .iter()
        .filter_map(|message| message["content"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(visible.contains("workspaceSamples"));
    assert!(visible.contains("kirikiri-scn-text"));
    assert!(visible.contains("builtinTrials"));
}

#[tokio::test]
async fn python_automatic_samples_skip_documents_but_explicit_samples_remain_available() {
    for registered in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) = fixture(root.path(), "Yuris", "game.ypf");
        if !service.tools.python().is_file() || service.current_reference().is_err() {
            return;
        }
        let script = if registered {
            "save_sample('work/ReAdMe.TxT', b'YSTBpayload')"
        } else {
            "from pathlib import Path\nPath('work/ReAdMe.TxT').write_bytes(b'YSTBpayload')"
        };
        let token = CancellationToken::new();
        let result = service
            .adaptation_tool(
                &request,
                &workspace,
                &mut state,
                "run_engine_python",
                &json!({"script":"work/docs.py","content":script}),
                &token,
                None,
            )
            .await
            .unwrap();
        assert_eq!(result["success"], true, "{result}");
        assert!(result.get("builtinSamples").is_none(), "{result}");
        assert_eq!(
            fs::read(workspace.join("work/ReAdMe.TxT")).unwrap(),
            b"YSTBpayload"
        );
        let result = service.adaptation_tool(&request,&workspace,&mut state,"run_engine_python",
            &json!({"script":"work/inspect.py","content":"print('sample selected')","sampleFiles":["work/ReAdMe.TxT"]}),&token,None).await.unwrap();
        assert_eq!(
            result["builtinSamples"]["candidates"][0]["sampleFiles"],
            json!(["work/ReAdMe.TxT"]),
            "{result}"
        );
    }
}

#[tokio::test]
async fn failed_experiment_retains_automatic_sample_checks_without_becoming_successful() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path(), "KirikiriKs", "game.xp3");
    if !service.tools.vntextpatch().is_file() || !service.tools.python().is_file() {
        return;
    }
    let result = service.adaptation_tool(&request, &workspace, &mut state, "run_engine_python",
        &json!({"script":"work/decode.py","content":"from pathlib import Path\nPath('work/scene.ks').write_text('[cm]\\nこんにちは[p]\\n', encoding='utf-8-sig')\nraise ValueError('later probe failed')\n"}),
        &CancellationToken::new(), None).await.unwrap();
    assert_eq!(result["success"], false, "{result}");
    assert_eq!(result["executionSucceeded"], false);
    assert_eq!(result["builtinSamples"]["trials"][0]["status"], "passed");
    assert_eq!(state.sample_checks.checks, 1);
    assert_eq!(state.sample_checks.sample_count, 1);
    assert_eq!(
        state.sample_checks.sample_bytes,
        fs::metadata(workspace.join("work/scene.ks")).unwrap().len()
    );
    assert!(!result.as_object().unwrap().contains_key("writtenFiles"));
    assert!(state.verified_package.is_none());
}

#[tokio::test]
#[ignore = "Requires GAMEL10N_PARSER_SAMPLE_DIRECTORY with existing script samples and native runtime tools."]
async fn stored_scripts_are_discovered_and_parsed_with_pinned_native_tools() {
    let samples = PathBuf::from(
        std::env::var_os("GAMEL10N_PARSER_SAMPLE_DIRECTORY").expect("sample directory"),
    );
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let root = tempfile::Builder::new()
        .prefix("parser-samples-")
        .tempdir_in(repo.join("target"))
        .unwrap();
    let (service, _, workspace, mut state) = fixture(root.path(), "KirikiriKs", "game.xp3");
    assert!(service.tools.vntextpatch().is_file());
    let inventory = Inventory::scan(&samples).unwrap();
    let mut hashes = BTreeMap::new();
    let mut bytes = 0;
    for file in inventory
        .files
        .iter()
        .filter(|file| extension(&file.path) == "ks")
        .take(12)
    {
        bytes += file.length;
        assert!(bytes <= 8 * 1024 * 1024);
        let source = resolve_relative(&samples, &file.path).unwrap();
        hashes.insert(file.path.clone(), hash_file(&source).unwrap());
        let destination = resolve_relative(&workspace.join("work/samples"), &file.path).unwrap();
        fs::create_dir_all(destination.parent().unwrap()).unwrap();
        fs::copy(source, destination).unwrap();
    }
    assert!(!hashes.is_empty());
    state.total_turns = 118;
    let requests = state.api_requests();
    inspect_workspace(&service, &workspace, &mut state, &CancellationToken::new())
        .await
        .unwrap();
    let trials = state.extra["builtinTrials"]
        .as_array()
        .expect("local parser trials");
    assert!(
        trials.iter().any(|trial| trial["status"] == "passed"
            && trial["unitCount"].as_u64().is_some_and(|count| count > 0)),
        "{trials:?}"
    );
    for (file, hash) in &hashes {
        assert_eq!(
            hash_file(&resolve_relative(&samples, file).unwrap()).unwrap(),
            *hash
        );
    }
    assert_eq!(state.api_requests(), requests);
    assert!(state.verified_package.is_none());
    println!(
        "{} source files preserved; local trial units: {:?}",
        hashes.len(),
        trials
            .iter()
            .map(|trial| &trial["unitCount"])
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn unavailable_parser_assets_do_not_reject_the_sample_format() {
    let root = tempfile::tempdir().unwrap();
    let (mut service, _, workspace, mut state) = fixture(root.path(), "KirikiriKs", "archive.xp3");
    service.tools.root = root.path().join("missing-runtime");
    fs::write(
        workspace.join("work/scene.ks"),
        "\u{feff}[cm]\nこんにちは[p]\n",
    )
    .unwrap();
    let files = ["work/scene.ks".into()];
    let result = inspect_samples(
        &service,
        &workspace,
        &mut state,
        &files,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(result["status"], "unavailable", "{result}");
    assert!(!state.extra.contains_key("builtinTrials"));
    let stopped = CancellationToken::new();
    stopped.cancel();
    assert!(matches!(
        inspect_samples(&service, &workspace, &mut state, &files, &stopped).await,
        Err(EngineError::Cancelled)
    ));
}

#[tokio::test]
async fn small_template_retains_verification_for_model_coverage_review() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path(), "Renpy", "script.rpy");
    let service = service.with_execution_isolation(false);
    if !service.tools.vntextpatch().is_file() || !service.tools.python().is_file() {
        return;
    }
    fs::write(
        request.game_directory.join("script.rpy"),
        "label start:\n    \"こんにちは世界。\"\n",
    )
    .unwrap();
    let adapter = run(
        &service,
        &request,
        &workspace,
        &mut state,
        &workspace.join("session.json"),
        &CancellationToken::new(),
        None,
    )
    .await
    .unwrap();
    assert!(adapter.is_none());
    assert_eq!(state.extra["automaticTemplate"]["status"], "incomplete");
    let verification = state.verification.as_ref().unwrap();
    assert!(verification.passed);
    assert_eq!(verification.units, 1);
    assert!(state.verified_package.is_some());
    assert!(!request.package_directory.join("packages").exists());
}

#[tokio::test]
async fn complete_loose_template_verifies_and_publishes_without_model() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path(), "Renpy", "script.rpy");
    let service = service.with_execution_isolation(false);
    if !service.tools.vntextpatch().is_file() || !service.tools.python().is_file() {
        return;
    }
    fs::write(
        request.game_directory.join("script.rpy"),
        format!(
            "label start:\n{}",
            "    \"こんにちは世界。\"\n".repeat(SMALL_EXTRACTION_THRESHOLD)
        ),
    )
    .unwrap();
    let original = fs::read(request.game_directory.join("script.rpy")).unwrap();
    let adapter = run(
        &service,
        &request,
        &workspace,
        &mut state,
        &workspace.join("session.json"),
        &CancellationToken::new(),
        None,
    )
    .await
    .unwrap();
    assert!(adapter.is_some(), "{}", state.extra["automaticTemplate"]);
    assert_eq!(state.extra["automaticTemplate"]["status"], "activated");
    assert_eq!(
        state.extra["automaticTemplate"]["templateId"],
        "loose-renpy"
    );
    let verification = state.verification.as_ref().unwrap();
    assert!(verification.passed);
    assert_eq!(verification.units, SMALL_EXTRACTION_THRESHOLD);
    assert_eq!(state.usage.input_tokens, 0);
    assert_eq!(state.usage.output_tokens, 0);
    assert_eq!(
        fs::read(request.game_directory.join("script.rpy")).unwrap(),
        original
    );
    assert_eq!(coverage_list(&state, "runtimeChecks"), vec![RUNTIME_CHECK]);
}

#[tokio::test]
async fn disabled_template_families_skip_component_trials() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path(), "NekoSDK", "scene.txt");
    let service = service.with_disabled_families([
        "template.nekopack4a-advscript2".into(),
        "template.system4-ain-msg1".into(),
    ]);
    assert!(template_trials_disabled(&service, |template| {
        template.uses_sample_component("system4-ain")
    }));
    assert!(!template_trials_disabled(&service, |template| {
        template.uses_sample_component("kaguya-tblstr")
    }));
    fs::write(
        request.game_directory.join("scene.txt"),
        b"NEKOSDK_ADVSCRIPT2\0",
    )
    .unwrap();
    state.extra.insert(
        "builtinDiscovery".into(),
        json!({
            "components":[{"id":"nekosdk-script","sampleFiles":["scene.txt"]}]
        }),
    );
    run_trials(
        &service,
        &request,
        &workspace,
        &mut state,
        &workspace.join("session.json"),
        &CancellationToken::new(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(state.sample_checks.checks, 0);
    assert!(!state.extra.contains_key("builtinTrials"));
    assert!(state.preparation_skips.iter().any(|skip| {
        skip["code"] == "family-disabled" && skip["details"]["componentId"] == "nekosdk-script"
    }));
}

#[tokio::test]
async fn disabled_template_family_skips_archive_trials_and_discards_saved_reports() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path(), "NekoSDK", "scr.pak");
    let service = service.with_disabled_families(["template.nekopack4a-advscript2".into()]);
    state.total_turns = 1;
    state.extra.insert(
        "builtinDiscovery".into(),
        json!({"scriptArchives":[{"format":"NekoSDK","archive":"scr.pak"}]}),
    );
    state.extra.insert(
        "automaticArchiveTrials".into(),
        json!([{"format":"NekoSDK","archive":"scr.pak","templateId":"nekopack4a-advscript2"}]),
    );
    let inventory = Inventory::scan(&request.game_directory).unwrap();
    let cancellation = CancellationToken::new();
    assert!(
        inspect_archive_samples(
            &service,
            &request,
            &inventory,
            &workspace,
            &mut state,
            &cancellation
        )
        .await
        .unwrap()
        .is_empty()
    );
    state.total_turns = 0;
    assert!(
        inspect_archive_samples(
            &service,
            &request,
            &inventory,
            &workspace,
            &mut state,
            &cancellation
        )
        .await
        .unwrap()
        .is_empty()
    );
    assert!(
        state
            .preparation_skips
            .iter()
            .any(|skip| skip["code"] == "family-disabled")
    );
}

#[tokio::test]
async fn nekopack_recognition_prepares_a_verified_dialogue_member() {
    let root = tempfile::tempdir().unwrap();
    let (service, mut request, workspace, mut state) = fixture(root.path(), "NekoSDK", "scr.pak");
    let service = service.with_execution_isolation(false);
    if !service.tools.python().is_file() {
        return;
    }
    let reference = service.adaptation_reference(&workspace, &state).unwrap();
    let library = service.reference_library(&reference).unwrap();
    let original = request.game_directory.join("scr.pak");
    let fixture = r#"
import pathlib, struct, sys
sys.path.insert(0, sys.argv[1])
from python.archives.nekopack import build_pak
header = bytearray(212)
struct.pack_into('<I', header, 12, 5)
fields = ['[テキスト表示] speed:1', '花子', 'こんにちは'] + [''] * 30
encoded = [field.encode('cp932') + b'\0' for field in fields]
script = b'NEKOSDK_ADVSCRIPT2\0' + struct.pack('<I', 1) + header
script += b''.join(struct.pack('<I', len(value)) + value for value in encoded)
pathlib.Path(sys.argv[2]).write_bytes(build_pak({'scene.txt': script, 'image.bin': b'fixture-media'}))
"#;
    assert!(
        std::process::Command::new(service.tools.python())
            .args(["-I", "-X", "utf8", "-c", fixture])
            .arg(library)
            .arg(&original)
            .status()
            .unwrap()
            .success()
    );
    fs::create_dir_all(request.game_directory.join("update")).unwrap();
    fs::copy(&original, request.game_directory.join("update/scr.pak")).unwrap();
    let cancellation = CancellationToken::new();
    state.extra.insert(
        "builtinDiscovery".into(),
        crate::adaptation_context::inspect_builtin_discovery(
            &request.game_directory,
            &cancellation,
        )
        .unwrap(),
    );
    let inventory = Inventory::scan(&request.game_directory).unwrap();
    inspect_archives(
        &service,
        &request,
        &inventory,
        &workspace,
        &mut state,
        &cancellation,
    )
    .await
    .unwrap();
    let result = &state.extra["automaticArchiveTrials"][0];
    assert_eq!(result["templateId"], "nekopack4a-advscript2", "{result}");
    assert_eq!(result["archive"], "scr.pak");
    assert_eq!(
        state.extra["automaticArchiveTrials"][1]["archive"],
        "update/scr.pak"
    );
    let trial = &result["trials"][0];
    assert_eq!(trial["unitCount"], 2, "{trial}");
    assert_eq!(trial["roundtripStatus"], "passed", "{trial}");
    assert_eq!(trial["errorType"], "UnicodeEncodeError", "{trial}");
    assert!(can_prepare_for_model(&state));
    assert!(
        run_template(
            &service,
            &request,
            &workspace,
            &mut state,
            &workspace.join("session.json"),
            &cancellation,
            None,
        )
        .await
        .unwrap()
        .is_none()
    );
    assert_eq!(
        state.extra["automaticTemplate"]["stage"],
        "archive-inspection"
    );
    assert!(!workspace.join("src").exists());

    let package = root.path().join("published");
    fs::create_dir_all(&package).unwrap();
    let manifest: PackageManifest = serde_json::from_value(json!({
        "id":"template.nekopack4a-advscript2","version":"1","manifestVersion":4,"protocolVersion":1,
        "family":{"kind":"template","key":"nekopack4a-advscript2","name":"NekoSDK"},
        "resourcePatterns":["**/*.pak"],"packageFiles":{"src/adapter.py":"fixture"}
    }))
    .unwrap();
    write_json(&package.join("package.json"), &manifest).unwrap();
    request.reference_package_directories.push(package.clone());
    assert!(super::super::published_reuse::sampled_recipes(&request, &state).is_empty());
    super::super::capability::publish(
        &package,
        &manifest,
        &crate::VerificationResult {
            passed: true,
            original_roundtrip_passed: true,
            stage_timings_ms: BTreeMap::from([
                ("partial-translation-re-extraction".into(), 0),
                ("full-translation-re-extraction".into(), 0),
                ("original-resource-check".into(), 0),
            ]),
            ..crate::VerificationResult::default()
        },
    )
    .unwrap();
    let reuse = super::super::published_reuse::sampled_recipes(&request, &state);
    assert_eq!(reuse[0]["id"], "template.nekopack4a-advscript2");
    assert_eq!(
        reuse[0]["sampledArchives"],
        json!(["scr.pak", "update/scr.pak"])
    );
    state.extra.insert("publishedReuse".into(), json!(reuse));
    assert!(!can_prepare_for_model(&state));
}

#[tokio::test]
async fn whale_archive_tool_reuses_generated_names_for_selective_asset_extraction() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path(), "Whale", "script.dat");
    let service = service.with_execution_isolation(false);
    if !service.tools.python().is_file() {
        return;
    }
    let script = r#"
import pathlib, sys
sys.path.insert(0, sys.argv[1])
from test_whale_dat import dat
work = pathlib.Path(sys.argv[2])
text = 'BG school\n【花子】「こんにちは」\n'.encode('cp932')
(work / 'script.dat').write_bytes(dat([('scene', 2, text)]))
(work / 'images.dat').write_bytes(dat([('bg/school.tlg', 0, b'expected asset')]))
"#;
    assert!(
        std::process::Command::new(service.tools.python())
            .args(["-I", "-B", "-X", "utf8", "-c", script])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("python"))
            .arg(workspace.join("work"))
            .status()
            .unwrap()
            .success()
    );
    let cancellation = CancellationToken::new();
    let result = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "run_engine_component",
            &json!({"id":"archive.whale-dat","operation":"extract","archive":"work/script.dat",
                "output":"work/whale-scripts","gameTitle":"Fixture"}),
            &cancellation,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        result["filenameManifest"], "work/whale-scripts/filenames.json",
        "{result}"
    );
    assert_eq!(
        result["builtinSamples"]["trials"][0]["unitCount"], 2,
        "{result}"
    );
    let assets = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "run_engine_component",
            &json!({"id":"archive.whale-dat","operation":"extract","archive":"work/images.dat",
                "output":"work/whale-media","filenameManifest":result["filenameManifest"]}),
            &cancellation,
            None,
        )
        .await
        .unwrap();
    assert_eq!(assets["resolvedCount"], 1, "{assets}");
    assert_eq!(
        fs::read(workspace.join("work/whale-media/files/bg/school.tlg")).unwrap(),
        b"expected asset"
    );
}

#[tokio::test]
async fn complete_archive_template_inspects_all_members_before_publication() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path(), "Renpy", "scripts.rpa");
    let service = service.with_execution_isolation(false);
    if !service.tools.vntextpatch().is_file() || !service.tools.python().is_file() {
        return;
    }
    let archive = request.game_directory.join("scripts.rpa");
    let script = r#"import pathlib, pickle, sys, zlib
key = 0x12345678
body = bytearray(b'RPA-3.0 ' + b'0' * 16 + b' 12345678\n')
index = {}
for name, data in {'script.rpy': ('label start:\n' + '    "こんにちは世界。"\n' * 1000).encode(), 'image.png': b'fixture-media'}.items():
    index[name] = [(len(body) ^ key, len(data) ^ key, b'')]
    body.extend(data)
body[8:24] = f'{len(body):016x}'.encode()
body.extend(zlib.compress(pickle.dumps(index, protocol=3)))
pathlib.Path(sys.argv[1]).write_bytes(body)
"#;
    assert!(
        std::process::Command::new(service.tools.python())
            .args(["-I", "-X", "utf8", "-c", script])
            .arg(&archive)
            .status()
            .unwrap()
            .success()
    );
    let original = fs::read(&archive).unwrap();
    fs::create_dir_all(workspace.join("resources")).unwrap();
    fs::copy(&archive, workspace.join("resources/game.rpa")).unwrap();
    let extracted = service.adaptation_tool(&request, &workspace, &mut state, "run_engine_component",
        &json!({"id":"archive.rpa3","operation":"extract","archive":"resources/game.rpa","output":"work/unpacked","extensions":[".rpy"]}),
        &CancellationToken::new(), None).await.unwrap();
    assert_eq!(
        extracted["builtinSamples"]["trials"][0]["status"], "passed",
        "{extracted}"
    );
    assert!(state.verified_package.is_none());
    let adapter = run(
        &service,
        &request,
        &workspace,
        &mut state,
        &workspace.join("session.json"),
        &CancellationToken::new(),
        None,
    )
    .await
    .unwrap();
    let report = &state.extra["automaticTemplate"];
    assert!(adapter.is_some(), "{report}");
    assert_eq!(report["templateId"], "rpa3-renpy");
    assert_eq!(report["archivedScripts"], 1);
    let evidence = report["evidenceFiles"][0].as_str().unwrap();
    let manifest: Value =
        serde_json::from_slice(&fs::read(workspace.join(evidence)).unwrap()).unwrap();
    assert_eq!(manifest["entries"].as_array().unwrap().len(), 2);
    assert_eq!(fs::read(&archive).unwrap(), original);
    assert_eq!(state.usage.input_tokens, 0);
    assert_eq!(state.usage.output_tokens, 0);
}

#[tokio::test]
async fn protected_hnfn_xp3_preparation_enriches_scripts_fonts_and_embedded_cx_pe() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path(), "KirikiriKs", "data.xp3");
    if !service.tools.python().is_file() {
        return;
    }
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let builder = r#"import pathlib, struct, sys, zlib
sys.path.insert(0, str(pathlib.Path(sys.argv[1]) / "crates/engines/python"))
import test_xp3_cx_hnfn as helper

game = pathlib.Path(sys.argv[2])
data_xp3 = helper.build_hnfn_xp3([
    ("md5_a", ["scn/ch01.txt.scn"], b"short-encrypted", 0x80000000, None),
    ("md5_b", ["scn/ch02.txt.scn"], b"longer-encrypted-scene-body", 0x80000000, None),
    ("md5_e", ["font/embfontlist.tjs"], b"embfontlist", 0x80000000, None),
    ("md5_f", ["font/main.otf"], b"OTTOfont", 0x80000000, None),
])
adult_xp3 = helper.build_hnfn_xp3([
    ("md5_ad", ["scn/bonus.txt.scn"], b"adult-scene-body", 0x80000000, None),
])
bgm_xp3 = helper.build_hnfn_xp3([
    ("md5_bgm", ["bgm/track01.ogg"], b"OggS0000", 0x80000000, None),
])
cg_xp3 = helper.build_hnfn_xp3([
    ("md5_cg", ["cg/ev01.png"], b"\x89PNG0000", 0x80000000, None),
])
(game / "data.xp3").write_bytes(data_xp3)
(game / "adult.xp3").write_bytes(adult_xp3)
(game / "bgm.xp3").write_bytes(bgm_xp3)
(game / "cg.xp3").write_bytes(cg_xp3)

pe = helper.synthetic_pe_with_export("cxdec_tpm.dll", ["V2Link"], b"TVPSetXP3ArchiveExtractionFilter\0")
packed = zlib.compress(pe)
(game / "game.exe").write_bytes(b"MZ" + b"\0" * 1022 + struct.pack("<II", len(pe), len(packed)) + packed)
(game / "unins000.exe").write_bytes(b"MZ" + b"\0" * 256)
"#;
    assert!(
        std::process::Command::new(service.tools.python())
            .args(["-I", "-X", "utf8", "-c", builder])
            .arg(&repo)
            .arg(&request.game_directory)
            .status()
            .unwrap()
            .success()
    );

    let cancellation = CancellationToken::new();
    state.extra.insert(
        "builtinDiscovery".into(),
        crate::adaptation_context::inspect_builtin_discovery(
            &request.game_directory,
            &cancellation,
        )
        .unwrap(),
    );
    let inventory = Inventory::scan(&request.game_directory).unwrap();
    inspect_archives(
        &service,
        &request,
        &inventory,
        &workspace,
        &mut state,
        &cancellation,
    )
    .await
    .unwrap();

    let trials = state.extra["automaticArchiveTrials"].as_array().unwrap();
    // 4 XP3 index inspections + 1 cx-binary-scan followup (all 4 XP3s inspected, > 3 old cap).
    assert_eq!(trials.len(), 5, "{trials:?}");

    // Script-bearing archives (adult.xp3, data.xp3) and cx-binary-scan precede media-only archives.
    let cx_pos = trials
        .iter()
        .position(|item| item["status"] == "cx-binary-scan")
        .expect("cx-binary-scan report");
    let bgm_pos = trials
        .iter()
        .position(|item| item["archive"] == "bgm.xp3")
        .expect("bgm.xp3 report");
    let data_pos = trials
        .iter()
        .position(|item| item["archive"] == "data.xp3")
        .expect("data.xp3 report");
    assert!(data_pos < cx_pos && cx_pos < bgm_pos, "{trials:?}");

    let data_report = &trials[data_pos];
    assert_eq!(data_report["hnfnInspection"]["hasScn"], true);
    assert_eq!(data_report["hnfnInspection"]["hasFonts"], true);
    assert_eq!(
        data_report["hnfnInspection"]["fontMembers"],
        json!(["font/embfontlist.tjs", "font/main.otf"])
    );
    assert_eq!(
        data_report["hnfnInspection"]["scriptSamples"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let cx = &trials[cx_pos];
    assert_eq!(cx["followup"], true);
    assert_eq!(
        cx["recommendedComponents"],
        json!(["xp3-hnfn-scn", "sfnt-patch-font"])
    );
    let scanned_exes = cx["executables"].as_array().unwrap();
    assert_eq!(scanned_exes.len(), 1);
    assert_eq!(scanned_exes[0]["executable"], "game.exe");
    assert_eq!(scanned_exes[0]["embeddedPeCount"], 1);
    assert_eq!(scanned_exes[0]["embeddedPe"][0]["dllName"], "cxdec_tpm.dll");
    assert_eq!(scanned_exes[0]["embeddedPe"][0]["hasV2Link"], true);

    // Unchanged resume reuses cached hnfnInspection and cx-binary-scan without invoking Python.
    let saved_snapshot = state.extra["automaticArchiveTrials"].clone();
    let without_python = EngineService::new(
        &repo,
        crate::ToolPaths::new(root.path().join("missing-tools")),
    );
    inspect_archives(
        &without_python,
        &request,
        &inventory,
        &workspace,
        &mut state,
        &cancellation,
    )
    .await
    .unwrap();
    assert_eq!(state.extra["automaticArchiveTrials"], saved_snapshot);

    // Replacing game.exe with a plain binary lacking embedded PE yields a negative cx-binary-scan
    // pointing straight to inspect_pe_imports instead of repeating plaintext scans.
    fs::write(request.game_directory.join("game.exe"), b"MZplain-exe-no-cx").unwrap();
    let inventory = Inventory::scan(&request.game_directory).unwrap();
    inspect_archives(
        &service,
        &request,
        &inventory,
        &workspace,
        &mut state,
        &cancellation,
    )
    .await
    .unwrap();
    let cx_neg = state.extra["automaticArchiveTrials"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["status"] == "cx-binary-scan")
        .expect("negative cx-binary-scan");
    assert_eq!(cx_neg["executables"][0]["embeddedPeCount"], 0);
    assert!(
        cx_neg["nextAction"]
            .as_str()
            .unwrap()
            .contains("inspect_pe_imports")
    );
}

#[tokio::test]
async fn inspect_archives_enriches_standard_protected_xp3_and_cxdec_tpm_data_without_hnfn() {
    let root = tempfile::tempdir().unwrap();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let service = EngineService::new(&repo, crate::ToolPaths::development())
        .with_shared_directory(root.path().join("shared"))
        .with_execution_isolation(false);
    if !service.tools.python().is_file() {
        return;
    }
    let game = root.path().join("game");
    let workspace = root.path().join("workspace");
    fs::create_dir_all(&game).unwrap();
    fs::create_dir_all(&workspace).unwrap();
    let request = AdaptationRequest {
        game_id: "kirikiri-plain-cx-test".into(),
        game_directory: game.clone(),
        inputs: AdaptationInputs::default(),
        project_directory: root.path().join("project"),
        package_directory: root.path().join("packages"),
        package_directories: vec![],
        reference_package_directories: vec![],
        indexed_packages: Default::default(),
        user_instruction: String::new(),
        objective: "Develop".into(),
        improve_existing: false,
        require_model_analysis: true,
        resume_session: false,
        reuse_failures: vec![],
        builtin_probes: vec![],
        discovery_inventory: None,
        limits: AdaptationLimits::default(),
        baseline_units: &[],
    };
    let mut state = Session::default();

    let builder = r#"import pathlib, struct, sys, zlib
repo = pathlib.Path(sys.argv[1])
game = pathlib.Path(sys.argv[2])
sys.path.insert(0, str(repo / "crates/engines/python"))
import test_xp3_cx_hnfn as helper

# Protected XP3 with NO hnfn records (hnfn_names=()), containing .scn and font files.
data_xp3 = helper.build_hnfn_xp3([
    ("scn/chap01.scn", (), b"encrypted-scn-a" * 20, 0x80000000, None),
    ("scn/chap02.scn", (), b"encrypted-scn-b" * 35, 0x80000000, None),
    ("font/embfontlist.tjs", (), b"fontlist", 0x80000000, None),
    ("font/main.otf", (), b"OTTOfontdata", 0x80000000, None),
])
(game / "data.xp3").write_bytes(data_xp3)

params = (
    bytes((6, 1, 4, 7, 2, 5, 0, 3))
    + bytes((2, 3, 4, 1, 0, 5))
    + bytes((2, 1, 0))
    + bytes((0x00,))
    + struct.pack("<HH", 0x19F, 0x113)
)
table = bytes(range(256)) * 16
kv = b"--data--PARAMS\0" + struct.pack("<H", len(params)) + params + b"TABLE\0" + struct.pack("<H", len(table)) + table + b"\0"
pe = helper.synthetic_pe_with_export("cxdec.tpm.dll", ["V2Link"], b"TVPSetXP3ArchiveExtractionFilter\0" + kv)
packed = zlib.compress(pe)
(game / "game.exe").write_bytes(b"MZ" + b"\0" * 1022 + struct.pack("<II", len(pe), len(packed)) + packed)
"#;
    assert!(
        std::process::Command::new(service.tools.python())
            .args(["-I", "-X", "utf8", "-c", builder])
            .arg(&repo)
            .arg(&request.game_directory)
            .status()
            .unwrap()
            .success()
    );

    let cancellation = CancellationToken::new();
    state.extra.insert(
        "builtinDiscovery".into(),
        crate::adaptation_context::inspect_builtin_discovery(
            &request.game_directory,
            &cancellation,
        )
        .unwrap(),
    );
    let inventory = Inventory::scan(&request.game_directory).unwrap();
    inspect_archives(
        &service,
        &request,
        &inventory,
        &workspace,
        &mut state,
        &cancellation,
    )
    .await
    .unwrap();

    let trials = state.extra["automaticArchiveTrials"].as_array().unwrap();
    assert_eq!(trials.len(), 2, "{trials:?}");

    let data_report = trials
        .iter()
        .find(|item| item["archive"] == "data.xp3")
        .expect("data.xp3 report");
    assert_eq!(data_report["hnfnInspection"]["hnfnCount"], 0);
    assert_eq!(data_report["hnfnInspection"]["hasScn"], true);
    assert_eq!(data_report["hnfnInspection"]["hasFonts"], true);

    let cx = trials
        .iter()
        .find(|item| item["status"] == "cx-binary-scan")
        .expect("cx-binary-scan report");
    assert_eq!(
        cx["recommendedComponents"],
        json!(["xp3-hnfn-scn", "sfnt-patch-font"])
    );
    let next_action = cx["nextAction"].as_str().unwrap();
    assert!(next_action.contains("require_hnfn=False"), "{next_action}");
    assert!(
        next_action.contains("scheme_from_cxdec_tpm_pe"),
        "{next_action}"
    );
    let tpm = &cx["executables"][0]["embeddedPe"][0]["cxdecTpmData"];
    assert_eq!(tpm["hasValidParams"], true);
    assert_eq!(tpm["hasControlTable"], true);
    assert_eq!(tpm["mask"], "0x19f");
    assert_eq!(tpm["offset"], "0x113");
}

#[tokio::test]
async fn inspect_archives_enriches_hxv4_xp3_and_skips_hnfn_and_cx_scan() {
    let root = tempfile::tempdir().unwrap();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let service = EngineService::new(&repo, crate::ToolPaths::development())
        .with_shared_directory(root.path().join("shared"))
        .with_execution_isolation(false);
    if !service.tools.python().is_file() {
        return;
    }
    let Ok(reference) = service.current_reference() else {
        return;
    };
    let Ok(library) = service.reference_library(&reference) else {
        return;
    };
    let game = root.path().join("game");
    let workspace = root.path().join("workspace");
    fs::create_dir_all(&game).unwrap();
    fs::create_dir_all(&workspace).unwrap();
    let request = AdaptationRequest {
        game_id: "kirikiri-hxv4-test".into(),
        game_directory: game.clone(),
        inputs: AdaptationInputs::default(),
        project_directory: root.path().join("project"),
        package_directory: root.path().join("packages"),
        package_directories: vec![],
        reference_package_directories: vec![],
        indexed_packages: Default::default(),
        user_instruction: String::new(),
        objective: "Develop".into(),
        improve_existing: false,
        require_model_analysis: true,
        resume_session: false,
        reuse_failures: vec![],
        builtin_probes: vec![],
        discovery_inventory: None,
        limits: AdaptationLimits::default(),
        baseline_units: &[],
    };
    let mut state = Session::default();

    let builder = r#"import pathlib, sys
repo = pathlib.Path(sys.argv[1])
lib = pathlib.Path(sys.argv[2])
game = pathlib.Path(sys.argv[3])
sys.path[:0] = [str(repo), str(lib)]
from python.archives.kirikiri_hxv4 import derive, name_hash, path_hash
from python.archives.kirikiri_hxv4_payload import build

params = bytes(range(8)) + bytes(range(6)) + bytes(range(3)) + bytes(5)
keys = derive(dict(bootStrap="test", warning="", params=params.hex(), archiveUniqueKey="test"))
(game / "data.xp3").write_bytes(
    build([
        (dict(id=1, key=1, name_hash=name_hash("s00.txt.scn"), path_hash=path_hash("scn/")), b"PSB\0stub"),
    ], keys)
)
(game / "bgimage.xp3").write_bytes(
    build([
        (dict(id=2, key=2, name_hash=name_hash("bg01.tlg"), path_hash=path_hash("bgimage/")), b"TLG"),
    ], keys)
)
(game / "game.exe").write_bytes(b"MZ" + b"\0" * 128)
(game / "data.xp3.sig").write_bytes(b"-- SIGNATURE - SHA256/PSS/RSA --\r\n")
(game / "game.exe.sig").write_bytes(b"-- SIGNATURE - SHA256/PSS/RSA --\r\n")
"#;
    assert!(
        std::process::Command::new(service.tools.python())
            .args(["-I", "-X", "utf8", "-c", builder])
            .arg(&repo)
            .arg(&library)
            .arg(&request.game_directory)
            .status()
            .unwrap()
            .success()
    );

    let cancellation = CancellationToken::new();
    state.extra.insert(
        "builtinDiscovery".into(),
        crate::adaptation_context::inspect_builtin_discovery(
            &request.game_directory,
            &cancellation,
        )
        .unwrap(),
    );
    let inventory = Inventory::scan(&request.game_directory).unwrap();
    inspect_archives(
        &service,
        &request,
        &inventory,
        &workspace,
        &mut state,
        &cancellation,
    )
    .await
    .unwrap();

    let trials = state.extra["automaticArchiveTrials"].as_array().unwrap();
    // 2 Hxv4 XP3 index inspections + 1 hxv4-inspect followup; NO hnfnInspection, NO cx-binary-scan.
    assert_eq!(trials.len(), 3, "{trials:?}");
    assert!(
        trials.iter().all(|item| item["status"] != "cx-binary-scan"),
        "Hxv4 archives must not trigger cx-binary-scan: {trials:?}"
    );
    assert!(
        trials
            .iter()
            .all(|item| item.get("hnfnInspection").is_none()),
        "Hxv4 archives must not run xp3-hnfn: {trials:?}"
    );
    let hxv4 = trials
        .iter()
        .find(|item| item["status"] == "hxv4-inspect")
        .expect("hxv4-inspect followup report");
    assert_eq!(hxv4["followup"], true);
    assert_eq!(hxv4["hasSigCompanions"], true);
    assert_eq!(hxv4["sigCount"], 2);
    assert_eq!(hxv4["recommendedComponents"], json!(["xp3-hxv4-scn"]));

    // Unchanged resume reuses cached hxv4-inspect without invoking Python or re-reading library.zip.
    let saved_snapshot = state.extra["automaticArchiveTrials"].clone();
    let missing_tools = root.path().join("missing-tools");
    fs::create_dir_all(missing_tools.join("engine-tools")).unwrap();
    fs::copy(
        service.tools.root.join("engine-tools/current.json"),
        missing_tools.join("engine-tools/current.json"),
    )
    .unwrap();
    let without_python = EngineService::new(&repo, crate::ToolPaths::new(missing_tools))
        .with_shared_directory(root.path().join("shared"));
    inspect_archives(
        &without_python,
        &request,
        &inventory,
        &workspace,
        &mut state,
        &cancellation,
    )
    .await
    .unwrap();
    assert_eq!(state.extra["automaticArchiveTrials"], saved_snapshot);
}
