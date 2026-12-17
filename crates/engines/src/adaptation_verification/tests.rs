use super::inputs::{discover_inputs, file_identities, fingerprint};
use super::*;
use crate::adaptation::workspace::register_python;

fn fixture(root: &Path) -> (EngineService, AdaptationRequest<'static>, PathBuf, Session) {
    let assets = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let service = EngineService::new(&assets, crate::ToolPaths::development())
        .with_shared_directory(root.join("shared"));
    let game = root.join("game");
    let workspace = root.join("project/adaptation/current");
    fs::create_dir_all(&game).expect("game");
    fs::create_dir_all(workspace.join("resources")).expect("resources");
    fs::create_dir_all(workspace.join("src/tools")).expect("source");
    fs::write(game.join("text.json"), "[\"原文\",\"second\"]\n").expect("resource");
    fs::copy(
        game.join("text.json"),
        workspace.join("resources/text.json"),
    )
    .expect("staged resource");
    let adapter = include_str!("../../tests/fixtures/json_adapter.py").replace(
        "requiredFiles=['text.json']",
        "requiredFiles=[p for p in r['resourceFiles'] if p.endswith('.json')]",
    );
    fs::write(workspace.join("src/adapter.py"), adapter).expect("adapter");
    let mut state = Session::default();
    state.extra.insert(
        "resourceHashes".into(),
        json!({"text.json":hash_file(&game.join("text.json")).expect("hash")}),
    );
    register_python(&mut state, "src/adapter.py").expect("selection");
    let request = AdaptationRequest {
        game_id: "fixture".into(),
        game_directory: game,
        inputs: AdaptationInputs::default(),
        project_directory: root.join("project"),
        package_directory: root.join("extensions"),
        package_directories: vec![],
        reference_package_directories: vec![],
        indexed_packages: Default::default(),
        user_instruction: String::new(),
        objective: "Develop".into(),
        improve_existing: false,
        require_model_analysis: false,
        resume_session: false,
        reuse_failures: vec![],
        builtin_probes: vec![],
        discovery_inventory: None,
        limits: AdaptationLimits::default(),
        baseline_units: &[],
    };
    (service, request, workspace, state)
}

fn arguments() -> Value {
    json!({"kind":"engine","key":"fixture","name":"Fixture","resourcePatterns":["*.json","*.bin"]})
}

#[tokio::test]
async fn bitmap_font_advice_is_optional_and_only_accompanies_fresh_full_verification() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path());
    if !service.tools.python().is_file() {
        return;
    }
    let token = CancellationToken::new();
    let sampler = "src/bitmap_font_samples.py";
    fs::write(
        workspace.join(sampler),
        r#"
def sample_cells(request):
    assert set(request["resourcePaths"]) == {"text.json"}
    assert "原文" in request["resourcePaths"]["text.json"].read_text(encoding="utf8")
    assert (request["adapterDirectory"] / "src/adapter.py").is_file()
    print("incidental adapter output")
    def cell(x, width):
        row = bytearray(12)
        row[x:x+width] = bytes([255]) * width
        return row * 10
    yield "body", 12, 10, {ch: (cell(x, 1), cell(x, 2)) for x, ch in enumerate("abcd")}
"#,
    )
    .unwrap();
    register_python(&mut state, sampler).unwrap();
    let mut args = arguments();
    args["coverageSamples"] = json!([
        {"resourcePath":"text.json","locator":"0","sourceText":"原文"}
    ]);
    for (key, value) in [
        ("discoveryOnly", json!(true)),
        ("trialFiles", json!(["text.json"])),
        ("fullBuildOnly", json!(true)),
    ] {
        let mut partial = args.clone();
        partial[key] = value;
        let result = service
            .test_adapter(&request, &workspace, &mut state, &partial, &token, None)
            .await
            .unwrap();
        assert_eq!(result["passed"], true, "{result}");
        assert!(result.get("bitmapFontStyle").is_none());
    }
    let full = service
        .test_adapter(&request, &workspace, &mut state, &args, &token, None)
        .await
        .unwrap();
    assert_eq!(full["stage"], "finish-ready", "{full}");
    assert_eq!(full["issues"], json!([]));
    let style = &full["bitmapFontStyle"];
    assert_eq!(style["styles"][0]["inkRatio"], 2.0, "{full}");
    assert_eq!(style["styles"][0]["sampleCount"], 4);
    assert!(style["advice"].is_string());
    assert!(style["elapsedMs"].is_number());
    assert_eq!(full["runtimeTested"], false);
    let dir = build_directory(&workspace, state.verified_fingerprint.as_deref().unwrap());
    assert!(!dir.join("work").exists());
    assert!(state.verified_package.is_some());
    assert!(
        state.extra[VERIFICATION_CACHE_KEY]["result"]
            .get("bitmapFontStyle")
            .is_none()
    );
    let cached = service
        .test_adapter(&request, &workspace, &mut state, &args, &token, None)
        .await
        .unwrap();
    assert_eq!(cached["reused"], true);
    assert!(cached.get("bitmapFontStyle").is_none());
    let published = service
        .finish_adapter(
            &request,
            &workspace,
            &mut state,
            &json!({"summary":"Fixture", "smallGameEvidence":"Complete fixture data"}),
            &token,
        )
        .await
        .unwrap();
    assert_eq!(published["success"], true);
}

#[tokio::test]
async fn failed_bitmap_font_sampler_preserves_verification_and_coverage_review() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path());
    if !service.tools.python().is_file() {
        return;
    }
    let sampler = "src/bitmap_font_samples.py";
    fs::write(
        workspace.join(sampler),
        "def sample_cells(request):\n    raise ValueError('unsupported layout')\n",
    )
    .unwrap();
    register_python(&mut state, sampler).unwrap();
    let result = service
        .test_adapter(
            &request,
            &workspace,
            &mut state,
            &arguments(),
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(result["stage"], "finish-ready", "{result}");
    assert_eq!(result["passed"], true);
    assert_eq!(result["issues"], json!([]));
    assert_eq!(result["coveragePending"], true);
    assert!(result.get("bitmapFontStyle").is_none());
    assert!(state.verified_package.is_some());
}

#[tokio::test]
async fn slow_bitmap_font_sampling_respects_both_its_budget_and_user_cancellation() {
    for cancel in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) = fixture(root.path());
        if !service.tools.python().is_file() {
            return;
        }
        let sampler = "src/bitmap_font_samples.py";
        fs::write(
            workspace.join(sampler),
            r#"
def sample_cells(request):
    import time
    (request["adapterDirectory"].parent / "work/started").touch()
    time.sleep(30)
"#,
        )
        .unwrap();
        register_python(&mut state, sampler).unwrap();
        let token = CancellationToken::new();
        let args = arguments();
        let mut test = std::pin::pin!(
            service.test_adapter(&request, &workspace, &mut state, &args, &token, None,)
        );
        let builds = workspace.join("builds");
        let started = async {
            loop {
                if let Ok(mut entries) = fs::read_dir(&builds)
                    && let Some(Ok(build)) = entries.next()
                    && build.path().join("work/started").exists()
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        };
        tokio::select! {
            () = started => (),
            result = &mut test => panic!("sampler never started: {result:?}"),
        }
        if cancel {
            token.cancel();
        }
        let result = tokio::time::timeout(std::time::Duration::from_secs(15), test)
            .await
            .expect("sampling must stop well before the script finishes");
        if cancel {
            assert!(matches!(result, Err(EngineError::Cancelled)));
        } else {
            let result = result.unwrap();
            assert_eq!(result["passed"], true, "{result}");
            assert!(result.get("bitmapFontStyle").is_none());
        }
        let build = fs::read_dir(&builds).unwrap().next().unwrap().unwrap();
        assert!(!build.path().join("work").exists());
    }
}

#[test]
fn full_build_timeouts_offer_a_callable_retest_with_the_current_scope() {
    let mut state = Session::default();
    let workspace = Path::new("unused");
    TestScope::configure(workspace, &mut state, &arguments()).unwrap();
    for stage in ["verification", "full-build-retest"] {
        let failure = json!({"passed":false,"stage":stage,"issues":[
            {"code":"timeout","stage":"full-translation-build"}
        ]});
        let result = refresh_result(failure, &state, false);
        let call = &result["retestCall"];
        assert_eq!(call["tool"], "test_adapter");
        let scope = TestScope::configure(workspace, &mut state, &call["arguments"]).unwrap();
        assert!(scope.full_build_only);
        assert_eq!(current_test_arguments(&state), arguments());
    }
}

#[test]
fn failed_build_retest_keeps_its_call_while_full_verification_is_deferred() {
    let mut state = Session::default();
    let workspace = Path::new("unused");
    TestScope::configure(workspace, &mut state, &arguments()).unwrap();
    let failure = json!({"passed":false,"stage":"full-build-retest","issues":[
        {"code":"adapter-operation","stage":"full-translation-build"}
    ]});
    let standalone = refresh_result(failure.clone(), &state, false);
    assert!(standalone.get("retestCall").is_none());

    workflow::observe(
        &mut state,
        workspace,
        "test_adapter",
        &arguments(),
        &json!({"passed":false,"stage":"verification","issues":[
            {"code":"timeout","stage":"full-translation-build"}
        ]}),
    );
    let result = refresh_result(failure, &state, false);
    let mut retest = arguments();
    retest["fullBuildOnly"] = json!(true);
    assert_eq!(
        result["retestCall"],
        json!({"tool":"test_adapter","arguments":retest})
    );
}

#[test]
fn trial_build_timeout_does_not_suggest_a_full_build_retest() {
    let result = refresh_result(
        json!({"passed":false,"stage":"trial","issues":[
            {"code":"timeout","stage":"full-translation-build"}
        ]}),
        &Session::default(),
        false,
    );
    assert!(result.get("retestCall").is_none());
}

#[tokio::test]
async fn fixed_output_encoding_blocks_incompatible_target_even_after_cached_verification() {
    let root = tempfile::tempdir().unwrap();
    let (service, mut request, workspace, mut state) = fixture(root.path());
    if !service.tools.python().is_file() {
        return;
    }
    let adapter = workspace.join("src/adapter.py");
    let source = fs::read_to_string(&adapter).unwrap().replace(
        "description='fixture', requiredFiles=",
        "description='fixture', buildHints={'fixedOutputEncoding':'cp932'}, requiredFiles=",
    );
    fs::write(adapter, source).unwrap();
    let mut args = arguments();
    args["coverageSamples"] = json!([
        {"resourcePath":"text.json","locator":"0","sourceText":"原文"}
    ]);
    let token = CancellationToken::new();
    // The test parser writes UTF-8 regardless of its declaration. Its previous complete
    // acceptance must not override newly known target incompatibility.
    let accepted = service
        .test_adapter(&request, &workspace, &mut state, &args, &token, None)
        .await
        .unwrap();
    assert_eq!(accepted["stage"], "finish-ready", "{accepted}");
    request.inputs.target_language = Some("zh-Hans".into());
    let error = service
        .finish_adapter(
            &request,
            &workspace,
            &mut state,
            &json!({"summary":"Fixture", "smallGameEvidence":"Complete fixture data"}),
            &token,
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("CP932"), "{error}");
    let rejected = service
        .test_adapter(&request, &workspace, &mut state, &args, &token, None)
        .await
        .unwrap();
    assert_eq!(rejected["passed"], false, "{rejected}");
    assert!(rejected["diagnostics"].to_string().contains("CP932"));
    assert!(state.verified_package.is_none());
}

#[tokio::test]
async fn failed_patch_translations_are_replayed_in_the_matching_roundtrip_scope() {
    for full in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let (service, mut request, workspace, mut state) = fixture(root.path());
        if !service.tools.python().is_file() {
            return;
        }
        request.objective = "Repair".into();
        let token = CancellationToken::new();
        let path = workspace.join("src/adapter.py");
        let mut actual = BTreeMap::from([("1".into(), "真实译文\r\n".into())]);
        if full {
            actual.insert("0".into(), "第一句".into());
        }
        let exact_map = serde_json::to_string(&actual).unwrap();
        let code = fs::read_to_string(&path).unwrap().replace(
            "    changed = ",
            &format!("    if translations == {exact_map}:\n        raise ValueError('previous actual patch failed')\n    changed = "),
        );
        fs::write(&path, code).unwrap();
        let args = arguments();
        let synthetic = service
            .test_adapter(&request, &workspace, &mut state, &args, &token, None)
            .await
            .unwrap();
        assert_eq!(synthetic["passed"], true, "{synthetic}");
        request.inputs.failed_build_translations = Some(Arc::new(actual));
        let replay = service
            .test_adapter(&request, &workspace, &mut state, &args, &token, None)
            .await
            .unwrap();
        assert_eq!(replay["passed"], false, "{replay}");
        assert_eq!(replay["reused"], false);
        assert_eq!(
            replay["issues"][0]["stage"],
            if full {
                "full-translation-build"
            } else {
                "partial-translation-build"
            }
        );
        assert!(state.verified_package.is_none());
        assert!(
            replay["diagnostics"]
                .to_string()
                .contains("previous actual patch failed")
        );
        let changed = Arc::make_mut(request.inputs.failed_build_translations.as_mut().unwrap());
        changed.insert("1".into(), "真实译文".into());
        let corrected = service
            .test_adapter(&request, &workspace, &mut state, &args, &token, None)
            .await
            .unwrap();
        assert_eq!(corrected["passed"], true, "{corrected}");
        assert_eq!(corrected["reused"], false);
        assert!(
            corrected["diagnostics"]
                .to_string()
                .contains("真实译文回填与回读验收")
        );
    }
}

#[tokio::test]
async fn coverage_samples_reuse_the_verified_extraction_and_reject_mismatches() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path());
    if !service.tools.python().is_file() {
        return;
    }
    let token = CancellationToken::new();
    let mut args = arguments();
    let initial = service
        .test_adapter(&request, &workspace, &mut state, &args, &token, None)
        .await
        .unwrap();
    assert_eq!(initial["stage"], "finish-ready", "{initial}");

    let mut restored: Session =
        Session::from_snapshot(serde_json::to_value(&state.record).unwrap()).unwrap();
    args["coverageSamples"] = json!([
        {"resourcePath":"text.json","locator":"0","sourceText":"原文"}
    ]);
    let rechecked = service
        .test_adapter(&request, &workspace, &mut state, &args, &token, None)
        .await
        .unwrap();
    assert_eq!(rechecked["stage"], "finish-ready", "{rechecked}");
    assert_eq!(rechecked["reused"], true);
    assert_eq!(rechecked["verificationMs"], 0);
    assert!(rechecked["verificationStagesMs"].is_null());
    assert!(state.verified_package.is_some());

    let after_restart = service
        .test_adapter(&request, &workspace, &mut restored, &args, &token, None)
        .await
        .unwrap();
    assert_eq!(after_restart["stage"], "finish-ready", "{after_restart}");
    assert_eq!(after_restart["reused"], false);

    let mut wrong = args.clone();
    wrong["coverageSamples"] = json!([
        {"resourcePath":"text.json","locator":"1","sourceText":"wrong anchor"}
    ]);
    let rejected = service
        .test_adapter(&request, &workspace, &mut state, &wrong, &token, None)
        .await
        .unwrap();
    assert_eq!(rejected["passed"], false);
    assert_eq!(rejected["reused"], true);
    assert!(
        rejected["diagnostics"]
            .to_string()
            .contains("独立覆盖锚点不匹配")
    );
    assert!(state.verified_package.is_none());
    assert!(state.verified_fingerprint.is_none());
    assert_eq!(
        state.extra[VERIFICATION_CACHE_KEY]["result"]["passed"],
        true
    );

    args["coverageSamples"][0] = json!(
        {"resourcePath":"text.json","locator":"1","sourceText":"second"}
    );
    let recovered = service
        .test_adapter(&request, &workspace, &mut state, &args, &token, None)
        .await
        .unwrap();
    assert_eq!(recovered["stage"], "finish-ready", "{recovered}");
    assert_eq!(recovered["reused"], true);
    assert_eq!(recovered["verificationMs"], 0);
    assert!(state.verified_package.is_some());
}

#[tokio::test]
async fn coverage_changes_cannot_reuse_verification_after_the_baseline_changes() {
    let root = tempfile::tempdir().unwrap();
    let (service, mut request, workspace, mut state) = fixture(root.path());
    if !service.tools.python().is_file() {
        return;
    }
    request.objective = "Repair".into();
    let token = CancellationToken::new();
    let mut args = arguments();
    let initial = service
        .test_adapter(&request, &workspace, &mut state, &args, &token, None)
        .await
        .unwrap();
    assert_eq!(initial["stage"], "finish-ready", "{initial}");

    let baseline = [TranslationUnit {
        id: "0".into(),
        resource_path: "text.json".into(),
        locator: "0".into(),
        source_text: "原文".into(),
        context: "different context".into(),
        speaker: None,
        kind: "dialogue".into(),
        protected_tokens: None,
        shared_text_group: None,
    }];
    let request = AdaptationRequest {
        baseline_units: &baseline,
        ..request
    };
    args["coverageSamples"] = json!([
        {"resourcePath":"text.json","locator":"0","sourceText":"原文"}
    ]);
    let changed = service
        .test_adapter(&request, &workspace, &mut state, &args, &token, None)
        .await
        .unwrap();
    assert_eq!(changed["passed"], false, "{changed}");
    assert_eq!(changed["reused"], false);
    assert_eq!(changed["issues"][0]["code"], "identity-mismatch");
}

#[tokio::test]
async fn full_build_retest_runs_only_extraction_and_build_before_full_verification() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path());
    if !service.tools.python().is_file() {
        return;
    }
    let cancellation = CancellationToken::new();
    let mut retest = arguments();
    retest["fullBuildOnly"] = json!(true);
    let result = service
        .test_adapter(
            &request,
            &workspace,
            &mut state,
            &retest,
            &cancellation,
            None,
        )
        .await
        .unwrap();
    assert_eq!(result["passed"], true, "{result}");
    assert_eq!(result["stage"], "full-build-retest");
    let stages = result["verificationStagesMs"].as_object().unwrap();
    assert!(stages.contains_key("initial-extraction"));
    assert!(stages.contains_key("full-translation-build"));
    for phase in [
        "repeated-extraction",
        "original-byte-roundtrip",
        "partial-translation-build",
        "full-translation-re-extraction",
    ] {
        assert!(!stages.contains_key(phase), "{result}");
    }
    assert!(state.verified_package.is_none());

    let result = service
        .test_adapter(
            &request,
            &workspace,
            &mut state,
            &arguments(),
            &cancellation,
            None,
        )
        .await
        .unwrap();
    assert_eq!(result["stage"], "finish-ready", "{result}");
    assert_eq!(result["reused"], false);
    assert!(state.verified_package.is_some());
}

#[tokio::test]
async fn verification_refreshes_cached_exit_code_with_the_adapter_failure_response() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path());
    if !service.tools.python().is_file() {
        return;
    }
    let entry = workspace.join("src/adapter.py");
    let source = fs::read_to_string(&entry).unwrap().replace(
        "    (output / 'text.json').write_bytes",
        concat!(
            "    try:\n",
            "        for value in changed:\n",
            "            value.encode('cp932')\n",
            "    except UnicodeEncodeError as error:\n",
            "        failure = dict(protocolVersion=1, success=False, errorKind='incompatible', error=str(error))\n",
            "        Path(r['responseFile']).write_text(json.dumps(failure), encoding='utf8')\n",
            "        sys.exit(1)\n",
            "    (output / 'text.json').write_bytes",
        ),
    );
    fs::write(&entry, source).unwrap();
    let args = arguments();
    let cancellation = CancellationToken::new();
    let mut first = service
        .test_adapter(&request, &workspace, &mut state, &args, &cancellation, None)
        .await
        .unwrap();
    assert_eq!(first["passed"], false);
    assert_eq!(first["issues"][0]["stage"], "partial-translation-build");
    assert!(
        first["issues"][0]["actual"]
            .as_str()
            .unwrap()
            .contains("'cp932' codec can't encode")
    );

    let cache = state.extra.get_mut("verificationCache").unwrap();
    cache
        .as_object_mut()
        .unwrap()
        .remove("readsAdapterFailureResponse");
    let generic = "适配器处理失败：工具退出：exit code: 1";
    first["issues"][0]["actual"] = json!(generic);
    first["diagnostics"] = json!([format!("[partial-translation-build] {generic}")]);
    cache["verification"]["issues"] = first["issues"].clone();
    cache["verification"]["diagnostics"] = first["diagnostics"].clone();
    cache["result"] = first;

    for reused in [false, true] {
        let checked = service
            .test_adapter(&request, &workspace, &mut state, &args, &cancellation, None)
            .await
            .unwrap();
        assert_eq!(checked["reused"], reused);
        assert_eq!(checked["passed"], false);
        assert!(
            checked["diagnostics"][0]
                .as_str()
                .unwrap()
                .contains("'cp932' codec can't encode")
        );
        assert!(
            repair::packet(&state)
                .to_string()
                .contains("'cp932' codec can't encode")
        );
    }
}

#[tokio::test]
async fn trial_discovery_reads_backup_headers_without_opening_unselected_resources() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path());
    if !service.tools.python().is_file() {
        return;
    }
    let backup = request.game_directory.join("text.json.bak");
    fs::rename(request.game_directory.join("text.json"), &backup).unwrap();
    fs::remove_file(workspace.join("resources/text.json")).unwrap();
    state.bindings.root = Some(request.game_directory.clone());
    state.extra.insert(
        "resourceHashes".into(),
        json!({"text.json":hash_file(&backup).unwrap(), "unselected.bin":"unused"}),
    );
    state.bindings.files = BTreeMap::from([
        ("text.json".into(), backup),
        (
            "unselected.bin".into(),
            request.game_directory.join("absent.bin"),
        ),
    ]);
    let package: PackageManifest =
        serde_json::from_value(json!({"id":"engine.fixture","version":"1"})).unwrap();
    let adapter = AdapterHandle::Python {
        entry: workspace.join("src/adapter.py"),
        package_directory: None,
        id: "engine.fixture".into(),
        version: "1".into(),
    };
    let mut stats = FingerprintStats::default();
    let discovered = discover_inputs(
        &service,
        &request,
        &workspace,
        &state,
        &package,
        &adapter,
        Some(&["text.json".into()]),
        &CancellationToken::new(),
        &mut stats,
    )
    .await
    .unwrap();
    assert_eq!(discovered.resources, ["text.json"]);
    assert_eq!(stats.discovery_read_files, 1);
    assert!(stats.discovery_read_bytes <= 65_536);
    assert!(
        fs::read_dir(workspace.join("resources"))
            .unwrap()
            .next()
            .is_none()
    );
}

#[tokio::test]
async fn only_full_resource_verification_exposes_original_text_for_translation() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path());
    if !service.tools.python().is_file() {
        return;
    }
    let token = CancellationToken::new();
    resources::stage(
        &request,
        &workspace,
        &mut state,
        &["text.json".into()],
        false,
        &token,
        None,
    )
    .unwrap();
    for (extra, expected) in [
        (json!({"discoveryOnly":true}), false),
        (json!({"trialFiles":["text.json"]}), false),
        (json!({}), true),
    ] {
        let mut args = arguments();
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let preview = std::sync::OnceLock::new();
        let observe = |event: EngineProgress| {
            if let Some(input) = event.translation_preview {
                preview.set(input).unwrap();
            }
        };
        let report = test_adapter(
            &service,
            &request,
            &workspace,
            &mut state,
            &args,
            &token,
            Some(&observe),
        )
        .await
        .unwrap();
        assert_eq!(report["passed"], true, "{report}");
        assert_eq!(preview.get().is_some(), expected, "{args}");
        if let Some(input) = preview.get() {
            assert_eq!(
                input
                    .units
                    .iter()
                    .map(|unit| unit.source_text.as_str())
                    .collect::<Vec<_>>(),
                ["原文", "second"]
            );
        }
    }
}

#[tokio::test]
async fn revalidation_shares_only_identical_live_previews_and_still_checks_the_writer() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path());
    if !service.tools.python().is_file() {
        return;
    }
    let token = CancellationToken::new();
    let entry = workspace.join("src/adapter.py");
    let original = fs::read_to_string(&entry).unwrap();
    let failed = original.replace("passed=True", "passed=False");
    let edited = original.replace("context='stable'", "context='edited'");
    let warning = edited.replace(
        "enumerate(data)], warnings=[]",
        "enumerate(data)], warnings=['updated']",
    );
    let mut previews = Vec::new();
    for (code, passed) in [
        (original, true),
        (failed, false),
        (edited, true),
        (warning, true),
    ] {
        fs::write(&entry, code).unwrap();
        resources::invalidate(&mut state);
        let preview = std::sync::OnceLock::new();
        let observe = |event: EngineProgress| {
            if let Some(input) = event.translation_preview {
                preview.set(input).unwrap();
            }
        };
        let report = test_adapter(
            &service,
            &request,
            &workspace,
            &mut state,
            &arguments(),
            &token,
            Some(&observe),
        )
        .await
        .unwrap();
        assert_eq!(report["passed"], passed, "{report}");
        assert_eq!(report["reused"], false, "{report}");
        previews.push(preview.into_inner().unwrap());
    }
    assert!(Arc::ptr_eq(&previews[0], &previews[1]));
    assert!(!Arc::ptr_eq(&previews[1], &previews[2]));
    assert_eq!(previews[2].units[0].context, "edited");
    assert!(!Arc::ptr_eq(&previews[2], &previews[3]));
    assert_eq!(previews[3].warnings, ["updated"]);
    resources::invalidate(&mut state);
    drop(previews);
    assert!(state.last_preview.upgrade().is_none());
}

#[tokio::test]
async fn verification_retains_only_reports_after_success_failure_and_cancellation() {
    for case in 0..4 {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) = fixture(root.path());
        if !service.tools.python().is_file() || !service.tools.vntextpatch().is_file() {
            return;
        }
        let token = CancellationToken::new();
        resources::stage(
            &request,
            &workspace,
            &mut state,
            &["text.json".into()],
            false,
            &token,
            None,
        )
        .unwrap();
        let original = fs::read(request.game_directory.join("text.json")).unwrap();
        if case == 1 {
            let entry = workspace.join("src/adapter.py");
            let code = fs::read_to_string(&entry).unwrap().replace("elif r['operation'] == 'extract':", "elif r['operation'] == 'extract':\n    raise ValueError('invalid resource layout')");
            fs::write(entry, code).unwrap();
        } else if case == 3 {
            let entry = workspace.join("src/adapter.py");
            let code = fs::read_to_string(&entry).unwrap().replace(
                "out['validation'] = dict(passed=True, issues=[], runtimeStatus='not-tested')",
                "out['validation'] = dict(passed=False, issues=[dict(code='invalid-structure',message='结构错误 %d'%i,unitId=str(i)) for i in range(1024)], runtimeStatus='not-tested')",
            );
            fs::write(entry, code).unwrap();
        }
        let callback = |event: EngineProgress| {
            if case == 2 && event.stage == "验收文本提取" {
                token.cancel();
            }
        };
        let outcome = test_adapter(
            &service,
            &request,
            &workspace,
            &mut state,
            &arguments(),
            &token,
            Some(&callback),
        )
        .await;
        if case == 2 {
            assert!(matches!(outcome, Err(EngineError::Cancelled)));
        } else {
            let result = outcome.unwrap();
            assert_eq!(result["passed"], case == 0, "{result}");
            let report =
                resolve_relative(&workspace, result["evidenceFile"].as_str().unwrap()).unwrap();
            assert!(report.is_file());
            let report = read_json::<Value>(&report).unwrap();
            assert_eq!(report["passed"], case == 0);
            if case == 3 {
                assert_eq!(report["adapterIssues"].as_array().unwrap().len(), 1024);
                assert!(
                    state
                        .verification
                        .as_ref()
                        .unwrap()
                        .adapter_issues
                        .is_empty()
                );
                assert!(
                    state.extra["verificationCache"]["verification"]["adapterIssues"].is_null()
                );
            }
        }
        assert_eq!(
            fs::read(request.game_directory.join("text.json")).unwrap(),
            original
        );
        assert!(
            fs::read_dir(workspace.join("resources"))
                .unwrap()
                .next()
                .is_none()
        );
        for build in fs::read_dir(workspace.join("builds")).unwrap() {
            for output in fs::read_dir(build.unwrap().path()).unwrap() {
                let path = output.unwrap().path();
                assert!(
                    path.is_file() || path.file_name().unwrap() == "package",
                    "unexpected retained resource tree: {}",
                    path.display()
                );
            }
        }
    }
}

#[test]
fn launch_validation_distinguishes_original_profiles_from_patch_added_profiles() {
    let mut state = Session::default();
    state
        .extra
        .insert("resourceHashes".into(), json!({"game.exe":"selected"}));
    state.extra.insert(
        "launchInspection".into(),
        json!({"localeProfiles":[
            {"path":"game.exe.le.config","executable":"game.exe","executableExists":false}
        ]}),
    );
    let mut inputs = AdaptationInputs::default();
    assert!(require_launch_resources(&state, &inputs).is_err());
    inputs.excluded.insert("game.exe.le.config".into());
    require_launch_resources(&state, &inputs).expect("patch-added profile is not original input");
    inputs.files.insert(
        "game.exe.le.config".into(),
        PathBuf::from("original-profile"),
    );
    assert!(require_launch_resources(&state, &inputs).is_err());
    state.extra.get_mut("resourceHashes").expect("hashes")["game.exe.le.config"] =
        json!("selected original");
    require_launch_resources(&state, &inputs).expect("original profile is staged");
}

#[tokio::test]
async fn repair_rebinds_staged_inputs_and_publishes_against_the_same_baseline() {
    let root = tempfile::tempdir().expect("fixture");
    let (service, mut request, workspace, mut state) = fixture(root.path());
    if !service.tools.python().is_file() || !service.tools.vntextpatch().is_file() {
        return;
    }
    let source = request.project_directory.join("sources/baseline");
    fs::create_dir_all(&source).expect("source");
    fs::copy(
        request.game_directory.join("text.json"),
        source.join("text.json"),
    )
    .expect("baseline");
    let original_hash = hash_file(&source.join("text.json")).expect("hash");
    request
        .inputs
        .files
        .insert("text.json".into(), source.join("text.json"));
    request
        .inputs
        .hashes
        .insert("text.json".into(), original_hash.clone());
    request.inputs.excluded.insert("runtime.json".into());
    request.objective = "Repair".into();
    request.improve_existing = true;
    let baseline_units: Vec<_> = ["原文", "second"]
        .into_iter()
        .enumerate()
        .map(|(index, text)| TranslationUnit {
            id: index.to_string(),
            resource_path: "text.json".into(),
            locator: index.to_string(),
            source_text: text.into(),
            context: "stable".into(),
            speaker: None,
            kind: "dialogue".into(),
            protected_tokens: None,
            shared_text_group: None,
        })
        .collect();
    let request = AdaptationRequest {
        baseline_units: &baseline_units,
        ..request
    };
    for directory in [&request.game_directory, &workspace.join("resources")] {
        fs::write(
            directory.join("text.json"),
            b"installed patch is not the original JSON",
        )
        .expect("installed data");
        fs::write(directory.join("runtime.json"), b"patch-only dependency").expect("sidecar");
    }
    state.extra.insert("resourceHashes".into(), json!({
        "text.json":hash_file(&request.game_directory.join("text.json")).expect("installed hash"),
        "runtime.json":hash_file(&request.game_directory.join("runtime.json")).expect("sidecar hash"),
    }));
    let token = CancellationToken::new();
    let read = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "read_file",
            &json!({"root":"game","path":"text.json","encoding":"utf8"}),
            &token,
            None,
        )
        .await
        .expect("read original input");
    assert_eq!(
        serde_json::from_str::<Vec<String>>(read["content"].as_str().expect("content"))
            .expect("original JSON"),
        ["原文", "second"]
    );
    let installed = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "read_file",
            &json!({"root":"installed","path":"text.json","encoding":"utf8"}),
            &token,
            None,
        )
        .await
        .expect("read installed bytes for diagnosis");
    assert_eq!(
        installed["content"],
        "installed patch is not the original JSON"
    );
    let tested = service
        .test_adapter(&request, &workspace, &mut state, &arguments(), &token, None)
        .await
        .expect("repair verification");
    assert_eq!(tested["stage"], "finish-ready", "{tested}");
    assert_eq!(
        state.extra["resourceHashes"],
        json!({"text.json":original_hash})
    );
    assert!(!workspace.join("resources/runtime.json").exists());
    let published = service
        .finish_adapter(
            &request,
            &workspace,
            &mut state,
            &json!({"summary":"Repair verified against the saved text baseline."}),
            &token,
        )
        .await
        .expect("publish using bound inputs");
    assert_eq!(published["success"], true);
    assert_eq!(
        fs::read(request.game_directory.join("text.json")).expect("installed data"),
        b"installed patch is not the original JSON"
    );
    assert!(request.game_directory.join("runtime.json").is_file());
    fs::write(source.join("text.json"), "[\"原文\", \"second\"]")
        .expect("changed input with identical text");
    let error = resources::stage(
        &request,
        &workspace,
        &mut state,
        &["text.json".into()],
        false,
        &token,
        None,
    )
    .expect_err("bound bytes cannot change even when the text is unchanged");
    assert!(error.to_string().contains("已绑定的制作输入发生变化"));
    assert_eq!(
        state.extra["resourceHashes"]["text.json"],
        request.inputs.hashes["text.json"]
    );
    assert!(!workspace.join("resources/text.json").exists());
}

#[tokio::test]
async fn staged_public_dependencies_require_host_verified_provenance() {
    let root = tempfile::tempdir().expect("fixture");
    let (service, request, workspace, mut state) = fixture(root.path());
    if !service.tools.python().is_file() || !service.tools.vntextpatch().is_file() {
        return;
    }
    let content = b"public font fixture";
    let digest = gamel10n_translation::files::hash_bytes(content);
    let url = "https://example.com/font.otf";
    for path in [
        request.game_directory.join("font.otf"),
        workspace.join("resources/font.otf"),
        workspace.join("src/tools/font.otf"),
    ] {
        fs::write(path, content).expect("font");
    }
    state.extra.get_mut("resourceHashes").expect("hashes")["font.otf"] = json!(digest);
    state.extra.insert(
        "toolSources".into(),
        json!({"src/tools/font.otf":{"url":url,"sha256":digest}}),
    );
    select_release(
        &mut state.release_files,
        ReleaseFile {
            path: "tools/font.otf".into(),
            role: "asset".into(),
            purpose: "runtime font".into(),
        },
    )
    .expect("font selection");
    let cancellation = CancellationToken::new();
    let error = service
        .test_adapter(
            &request,
            &workspace,
            &mut state,
            &arguments(),
            &cancellation,
            None,
        )
        .await
        .expect_err("model-authored provenance alone is insufficient");
    assert!(error.to_string().contains("游戏原始资源"));

    let directory = service.shared_directory.join("downloads").join(
        crate::research::public_download_cache_key(&reqwest::Url::parse(url).expect("URL")),
    );
    fs::create_dir_all(&directory).expect("download directory");
    fs::write(directory.join(format!("{digest}.bin")), content).expect("download content");
    write_json(
        &directory.join(format!("{digest}.json")),
        &crate::research::DownloadReceipt {
            url: url.into(),
            sha256: digest,
            bytes: content.len() as u64,
            retrieved_at: chrono::Utc::now(),
            media_type: None,
        },
    )
    .expect("host receipt");
    let tested = service
        .test_adapter(
            &request,
            &workspace,
            &mut state,
            &arguments(),
            &cancellation,
            None,
        )
        .await
        .expect("verified public font can be packaged");
    assert_eq!(tested["stage"], "finish-ready");
}

#[test]
fn missing_verification_inputs_identify_the_path_and_keep_io_error_kind() {
    let root = tempfile::tempdir().expect("fixture");
    let path = "missing.dat";
    let error = file_identities(
        root.path(),
        &BTreeSet::from([path.into()]),
        &AdaptationInputs::default(),
    )
    .expect_err("missing input");
    assert!(
        matches!(&error, EngineError::Io(error) if error.kind() == std::io::ErrorKind::NotFound)
    );
    assert!(error.to_string().contains(path));
}

fn archive_fixture(
    root: &Path,
) -> (
    AdaptationRequest<'static>,
    PathBuf,
    Session,
    DiscoveryInputs,
) {
    let (_, request, workspace, mut state) = fixture(root);
    let archive = request.game_directory.join("archive.bin");
    fs::File::create(&archive)
        .expect("archive")
        .set_len(256 * 1024)
        .expect("archive length");
    fs::copy(&archive, workspace.join("resources/archive.bin")).expect("staged archive");
    state.extra.insert(
        "resourceHashes".into(),
        json!({"archive.bin":hash_file(&archive).expect("archive hash")}),
    );
    let discovery = DiscoveryInputs {
        fixed_encoding_target: None,
        display_dependencies: Ok(None),
        evidence: json!({"actualReads":{"ranges":[{"path":"archive.bin","offset":0,"length":65536,"sha256":"header"}]}}),
        probe: serde_json::from_value(json!({
            "engineId":"fixture","adapterId":"engine.fixture","adapterVersion":"1",
            "description":"fixture","requiredFiles":["archive.bin"],
        }))
        .expect("probe"),
        resources: vec!["archive.bin".into()],
        game_launch_files: vec![],
        staged_launch_files: vec![],
        complete: true,
    };
    (request, workspace, state, discovery)
}

#[test]
fn display_dependency_changes_invalidate_full_and_coverage_reuse() {
    let root = tempfile::tempdir().unwrap();
    let (request, workspace, state, mut discovery) = archive_fixture(root.path());
    let fingerprint_for = |discovery: &DiscoveryInputs| {
        fingerprint(
            &request,
            &workspace,
            &state,
            false,
            None,
            discovery,
            &mut FingerprintStats::default(),
        )
        .unwrap()
    };
    let old = fingerprint_for(&discovery);
    discovery.display_dependencies = Ok(Some("display-v1".into()));
    let first = fingerprint_for(&discovery);
    discovery.display_dependencies = Ok(Some("display-v2".into()));
    let second = fingerprint_for(&discovery);
    assert_ne!(old.digest, first.digest);
    assert_ne!(old.base_digest, first.base_digest);
    assert_ne!(first.digest, second.digest);
    assert_ne!(first.base_digest, second.base_digest);
}

#[test]
fn full_fingerprint_hashes_shared_original_once_and_distinct_copies_separately() {
    let root = tempfile::tempdir().unwrap();
    let (request, workspace, mut state, discovery) = archive_fixture(root.path());
    let mut stats = FingerprintStats::default();
    let copied = fingerprint(
        &request, &workspace, &state, false, None, &discovery, &mut stats,
    )
    .unwrap();
    assert_eq!(stats.hashed_files, 2);
    fs::remove_file(workspace.join("resources/archive.bin")).unwrap();
    state.bindings.files.insert(
        "archive.bin".into(),
        request.game_directory.join("archive.bin"),
    );
    let mut stats = FingerprintStats::default();
    let referenced = fingerprint(
        &request, &workspace, &state, false, None, &discovery, &mut stats,
    )
    .unwrap();
    assert_eq!(stats.hashed_files, 1);
    assert_eq!(stats.hashed_bytes, 256 * 1024);
    assert_eq!(referenced.digest, copied.digest);
}

#[test]
fn discovery_fingerprint_tracks_metadata_without_hashing_archive_bodies() {
    let root = tempfile::tempdir().expect("fixture");
    let (request, workspace, state, discovery) = archive_fixture(root.path());
    let mut stats = FingerprintStats::default();
    let first = fingerprint(
        &request, &workspace, &state, true, None, &discovery, &mut stats,
    )
    .expect("first fingerprint");
    assert_eq!((stats.hashed_files, stats.hashed_bytes), (0, 0));
    assert_eq!(stats.identity_files, 2);
    assert!(first.staged_hashes.is_empty());
    let file = OpenOptions::new()
        .write(true)
        .open(request.game_directory.join("archive.bin"))
        .expect("archive");
    let modified = file
        .metadata()
        .expect("metadata")
        .modified()
        .expect("mtime");
    file.set_times(fs::FileTimes::new().set_modified(modified + std::time::Duration::from_secs(2)))
        .expect("change metadata");
    let changed = fingerprint(
        &request,
        &workspace,
        &state,
        true,
        None,
        &discovery,
        &mut FingerprintStats::default(),
    )
    .expect("changed fingerprint");
    assert_ne!(first.digest, changed.digest);
}

#[test]
fn full_and_trial_fingerprints_detect_body_changes_with_unchanged_metadata() {
    let root = tempfile::tempdir().expect("fixture");
    let (request, workspace, state, discovery) = archive_fixture(root.path());
    let files = ["archive.bin".into()];
    for root in [&request.game_directory, &workspace.join("resources")] {
        let path = root.join("archive.bin");
        let mut file = OpenOptions::new().write(true).open(path).expect("archive");
        let modified = file
            .metadata()
            .expect("metadata")
            .modified()
            .expect("mtime");
        std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(128 * 1024)).expect("body offset");
        file.write_all(b"changed body").expect("change body");
        file.set_times(fs::FileTimes::new().set_modified(modified))
            .expect("restore metadata");
    }
    for trial in [None, Some(files.as_slice())] {
        let result = fingerprint(
            &request,
            &workspace,
            &state,
            false,
            trial,
            &discovery,
            &mut FingerprintStats::default(),
        );
        assert!(
            matches!(result, Err(EngineError::Rejected(message)) if message.contains("stage_resources"))
        );
    }
}

#[test]
fn full_fingerprint_rejects_required_source_mismatch_outside_approved_resources() {
    let root = tempfile::tempdir().expect("fixture");
    let (request, workspace, mut state, discovery) = archive_fixture(root.path());
    state.extra.insert(
        "resourceHashes".into(),
        json!({"text.json":hash_file(&request.game_directory.join("text.json")).expect("hash")}),
    );
    let mut file = OpenOptions::new()
        .write(true)
        .open(workspace.join("resources/archive.bin"))
        .expect("staged archive");
    std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(128 * 1024)).expect("body offset");
    file.write_all(b"changed staged body").expect("change body");
    drop(file);
    let result = fingerprint(
        &request,
        &workspace,
        &state,
        false,
        None,
        &discovery,
        &mut FingerprintStats::default(),
    );
    assert!(
        matches!(result, Err(EngineError::Rejected(message)) if message.contains("必需资源内容不一致"))
    );
}

#[test]
fn incomplete_discovery_still_fingerprints_observed_changes() {
    let root = tempfile::tempdir().expect("fixture");
    let (_, request, workspace, state) = fixture(root.path());
    let probe = serde_json::from_value(json!({
        "engineId":"fixture","adapterId":"engine.fixture","adapterVersion":"1",
        "description":"fixture","requiredFiles":["text.json"],
    }))
    .expect("probe");
    let mut discovery = DiscoveryInputs {
        fixed_encoding_target: None,
        display_dependencies: Ok(None),
        evidence: json!({"gameComplete":false,"gameCandidates":{"text.json":21}}),
        probe,
        resources: vec!["text.json".into()],
        game_launch_files: vec![],
        staged_launch_files: vec![],
        complete: false,
    };
    let first = fingerprint(
        &request,
        &workspace,
        &state,
        true,
        None,
        &discovery,
        &mut FingerprintStats::default(),
    )
    .expect("fingerprint");
    discovery.evidence["gameCandidates"]["new.bin"] = json!(128);
    let changed = fingerprint(
        &request,
        &workspace,
        &state,
        true,
        None,
        &discovery,
        &mut FingerprintStats::default(),
    )
    .expect("changed fingerprint");
    assert_ne!(first.digest, changed.digest);
}

#[tokio::test]
async fn discovery_cache_uses_bounded_candidates_and_detects_new_required_resources() {
    let root = tempfile::tempdir().expect("fixture");
    let (service, request, workspace, mut state) = fixture(root.path());
    if !service.tools.python().is_file() || !service.tools.vntextpatch().is_file() {
        return;
    }
    let media = request.game_directory.join("media.bin");
    fs::File::create(&media)
        .expect("media")
        .set_len(256 * 1024)
        .expect("length");
    let full_cache = json!({"result":{"passed":true,"stage":"finish-ready"}});
    state
        .extra
        .insert("verificationCache".into(), full_cache.clone());
    let trial_cache = json!({"result":{"passed":true,"stage":"trial"}});
    state
        .extra
        .insert("trialVerificationCache".into(), trial_cache.clone());
    let mut args = arguments();
    args["discoveryOnly"] = json!(true);
    let cancellation = CancellationToken::new();
    let first = test_adapter(
        &service,
        &request,
        &workspace,
        &mut state,
        &args,
        &cancellation,
        None,
    )
    .await
    .expect("discovery");
    assert_eq!(first["passed"], true);
    assert_eq!(first["stage"], "discovery");
    assert_eq!(first["fingerprintStats"]["hashedBytes"], 0);
    assert_eq!(state.extra["verificationCache"], full_cache);
    assert_eq!(state.extra["trialVerificationCache"], trial_cache);
    assert!(state.extra.contains_key("discoveryVerificationCache"));
    assert!(state.verified_package.is_none());
    assert!(state.verification.is_none());
    assert!(
        first["fingerprintStats"]["discoveryReadBytes"]
            .as_u64()
            .expect("reads")
            < 256 * 1024
    );
    let cached = test_adapter(
        &service,
        &request,
        &workspace,
        &mut state,
        &args,
        &cancellation,
        None,
    )
    .await
    .expect("cached discovery");
    assert_eq!(cached["reused"], true);
    assert_eq!(cached["fingerprintStats"]["passes"], 1);
    assert_eq!(cached["stage"], "discovery");
    assert_eq!(cached["fingerprintStats"]["hashedBytes"], 0);
    assert!(state.verified_package.is_none());
    let mut file = OpenOptions::new().write(true).open(&media).expect("media");
    file.write_all(b"changed header").expect("change header");
    drop(file);
    let changed = test_adapter(
        &service,
        &request,
        &workspace,
        &mut state,
        &args,
        &cancellation,
        None,
    )
    .await
    .expect("changed candidate");
    assert_eq!(changed["reused"], false);
    fs::remove_file(media).expect("remove media");
    let removed = test_adapter(
        &service,
        &request,
        &workspace,
        &mut state,
        &args,
        &cancellation,
        None,
    )
    .await
    .expect("removed candidate");
    assert_eq!(removed["reused"], false);
    fs::write(request.game_directory.join("new.json"), "[]").expect("new script");
    let added = test_adapter(
        &service,
        &request,
        &workspace,
        &mut state,
        &args,
        &cancellation,
        None,
    )
    .await
    .expect("new required resource");
    assert_eq!(added["passed"], false);
    assert!(
        added["diagnostics"]
            .to_string()
            .contains("仅真实游戏选择 [new.json]")
    );
    assert!(state.verified_package.is_none());
}

#[tokio::test]
async fn selected_same_length_changes_reject_cached_verification() {
    let root = tempfile::tempdir().expect("fixture");
    let (service, request, workspace, mut state) = fixture(root.path());
    if !service.tools.python().is_file() || !service.tools.vntextpatch().is_file() {
        return;
    }
    let args = arguments();
    let cancellation = CancellationToken::new();
    let first = test_adapter(
        &service,
        &request,
        &workspace,
        &mut state,
        &args,
        &cancellation,
        None,
    )
    .await
    .expect("full verification");
    assert_eq!(first["passed"], true);
    let extraction = state
        .verification
        .as_ref()
        .and_then(|verification| verification.verified_extraction.clone())
        .expect("in-memory extraction");
    let cached = test_adapter(
        &service,
        &request,
        &workspace,
        &mut state,
        &args,
        &cancellation,
        None,
    )
    .await
    .expect("cached full verification");
    assert_eq!(cached["reused"], true);
    assert!(std::sync::Arc::ptr_eq(
        &extraction,
        state
            .verification
            .as_ref()
            .and_then(|verification| verification.verified_extraction.as_ref())
            .expect("preserved extraction"),
    ));
    let mut restored: Session =
        Session::from_snapshot(serde_json::to_value(&state.record).expect("saved session"))
            .expect("restored session");
    let restarted = test_adapter(
        &service,
        &request,
        &workspace,
        &mut restored,
        &args,
        &cancellation,
        None,
    )
    .await
    .expect("cached verification after restart");
    assert_eq!(restarted["reused"], true);
    assert!(
        restored
            .verification
            .as_ref()
            .expect("restored verification")
            .verified_extraction
            .is_none()
    );
    fs::write(
        request.game_directory.join("text.json"),
        "[\"原文\",\"SECOND\"]\n",
    )
    .expect("same length change");
    let changed = test_adapter(
        &service,
        &request,
        &workspace,
        &mut state,
        &args,
        &cancellation,
        None,
    )
    .await
    .expect("changed input");
    assert_eq!(changed["passed"], false);
    assert!(
        changed["diagnostics"]
            .to_string()
            .contains("stage_resources")
    );
    assert!(state.verified_package.is_none());
    assert!(state.verification.is_none());
}

#[tokio::test]
async fn final_input_changes_revoke_success_and_the_persisted_report() {
    let root = tempfile::tempdir().expect("fixture");
    let (service, request, workspace, mut state) = fixture(root.path());
    if !service.tools.python().is_file() || !service.tools.vntextpatch().is_file() {
        return;
    }
    let changed = std::sync::atomic::AtomicBool::new(false);
    let callback = |event: EngineProgress| {
        if event.stage == "验收资源回填" && !changed.swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            fs::write(
                request.game_directory.join("text.json"),
                "[\"原文\",\"SECOND\"]\n",
            )
            .expect("change during verification");
        }
    };
    let result = test_adapter(
        &service,
        &request,
        &workspace,
        &mut state,
        &arguments(),
        &CancellationToken::new(),
        Some(&callback),
    )
    .await
    .expect("verification");
    assert!(changed.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(result["passed"], false);
    assert_eq!(result["stage"], "verification");
    assert!(state.verified_package.is_none());
    assert!(!state.verification.as_ref().expect("verification").passed);
    assert!(!state.extra.contains_key("verificationCache"));
    let build = fs::read_dir(workspace.join("builds"))
        .expect("builds")
        .next()
        .expect("build")
        .expect("entry")
        .path();
    let report = fs::read_dir(build)
        .expect("build outputs")
        .map(|entry| entry.expect("entry").path())
        .find(|path| path.is_file() && path.extension().is_some_and(|ext| ext == "json"))
        .expect("report");
    assert_eq!(
        read_json::<Value>(&report).expect("report JSON")["passed"],
        false
    );
}

#[test]
fn fresh_complete_verification_refreshes_progress_but_repeated_partial_stages_do_not() {
    let mut state = Session::from(SessionRecord {
        total_turns: 4,
        ..Default::default()
    });
    progress(&mut state, 4);
    state.total_turns = 12;
    progress(&mut state, 3);
    assert_eq!(state.extra["lastVerificationProgressTurn"], 4);
    progress(&mut state, 4);
    assert_eq!(state.extra["lastVerificationProgressTurn"], 12);
    assert_eq!(state.extra["highestVerificationMilestone"], 4);
}

#[cfg(unix)]
#[tokio::test]
async fn unknown_recognition_from_scan_cap_proceeds_to_probe_while_nomatch_is_rejected() {
    let root = tempfile::tempdir().expect("fixture");
    let (_, request, workspace, mut state) = fixture(root.path());
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let tools = crate::ToolPaths::new(root.path().join("tools"));
    fs::create_dir_all(tools.python().parent().expect("python dir")).expect("python dir");
    std::os::unix::fs::symlink("/usr/bin/python3", tools.python()).expect("symlink python");
    write_json(
        &tools.root.join("python/runtime.json"),
        &json!({"archiveSha256":"fixture"}),
    )
    .expect("runtime");
    let pin: Value = read_json(&repo.join("third_party/engine-tools/current.json")).expect("pin");
    let relative = format!(
        "references/{}/library.zip",
        pin["revision"].as_str().expect("rev")
    );
    let target = tools.root.join("engine-tools").join(&relative);
    fs::create_dir_all(target.parent().expect("ref dir")).expect("ref dir");
    fs::copy(repo.join("third_party/engine-tools").join(relative), target).expect("ref");
    write_json(&tools.root.join("engine-tools/current.json"), &pin).expect("pin copy");
    let service =
        EngineService::new(&repo, tools).with_shared_directory(root.path().join("shared"));

    // Place 130 non-matching *.json files sorting before z_target.json so recognition hits
    // RULE_FILE_LIMIT (128) and returns RecognitionStatus::Unknown rather than Match.
    for index in 0..130 {
        fs::write(
            request.game_directory.join(format!("a_{index:03}.json")),
            "{}",
        )
        .expect("filler");
    }
    fs::write(
        request.game_directory.join("text.json"),
        "[\"原文\",\"二\"]",
    )
    .expect("target");
    fs::copy(
        request.game_directory.join("text.json"),
        workspace.join("resources/text.json"),
    )
    .expect("staged");
    state.extra.insert(
        "resourceHashes".into(),
        json!({"text.json": hash_file(&request.game_directory.join("text.json")).expect("hash")}),
    );

    let mut args = arguments();
    args["resourcePatterns"] = json!(["text.json"]);
    args["discoveryOnly"] = json!(true);
    args["recognition"] = json!({
        "schemaVersion": 1,
        "required": [{
            "patterns": ["*.json"],
            "signatures": [{"offset": 0, "hex": "5b22", "origin": "start"}]
        }],
        "hints": []
    });
    let unknown_result = test_adapter(
        &service,
        &request,
        &workspace,
        &mut state,
        &args,
        &CancellationToken::new(),
        None,
    )
    .await
    .expect("unknown recognition proceeds to bounded probe");
    assert_eq!(unknown_result["passed"], true, "{unknown_result}");

    // A genuinely missing signature (NoMatch) must still be rejected.
    args["recognition"] = json!({
        "schemaVersion": 1,
        "required": [{
            "patterns": ["text.json"],
            "signatures": [{"offset": 0, "hex": "deadbeef", "origin": "start"}]
        }],
        "hints": []
    });
    let nomatch_result = test_adapter(
        &service,
        &request,
        &workspace,
        &mut state,
        &args,
        &CancellationToken::new(),
        None,
    )
    .await
    .expect("nomatch result");
    assert_eq!(nomatch_result["passed"], false, "{nomatch_result}");
    assert!(
        nomatch_result["diagnostics"]
            .to_string()
            .contains("声明的必要识别条件不符合实际游戏"),
        "{nomatch_result}"
    );
}
