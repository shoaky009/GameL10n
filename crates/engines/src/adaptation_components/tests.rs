use super::*;
use crate::ToolPaths;

fn service(root: &Path) -> EngineService {
    EngineService::new(root, ToolPaths::new(root.join("tools")))
}

fn registered_partial_writer() -> (String, ComponentFile) {
    catalog()
        .unwrap()
        .into_iter()
        .find_map(|component| {
            let writer = component
                .files
                .into_iter()
                .find(|file| file.partial_build_call.is_some())?;
            Some((component.id, writer))
        })
        .expect("registered partial writer")
}

#[test]
fn slow_failed_extraction_offers_validation_units_once_for_an_unwired_adapter() {
    let mut state = Session::default();
    for (elapsed, units, passed, accepts_context, expected) in [
        (9_999, 20, false, false, false),
        (10_000, 0, false, false, false),
        (10_000, 20, true, false, false),
        (10_000, 20, false, true, false),
        (10_000, 20, false, false, true),
        (10_000, 20, false, false, false),
    ] {
        let verification = crate::VerificationResult {
            passed,
            units,
            accepts_validation_context: accepts_context,
            stage_timings_ms: BTreeMap::from([("initial-extraction".into(), elapsed)]),
            ..Default::default()
        };
        let mut result = json!({});
        offer_validation_units(&mut state, &verification, &mut result);
        assert_eq!(
            result["validationUnitsOpportunity"]["component"].as_str(),
            expected.then_some("validation-units")
        );
    }
}

#[test]
fn performance_advice_uses_observed_stages_and_registered_companion_paths_once() {
    let component_id = "kirikiri-scn-parallel";
    let companion_name = "kirikiri_scn_text.py";
    let companion_path = format!("tools/{companion_name}");
    let companion_hash = hash_bytes(source(companion_name).unwrap());
    let companion = BTreeMap::from([(companion_path.clone(), companion_hash)]);
    let custom = BTreeMap::from([(companion_path, "custom".into())]);
    let mut installed = companion.clone();
    installed.insert("tools/kirikiri_scn_parallel.py".into(), "custom".into());
    let mut state = Session::default();
    let mut verification = crate::VerificationResult {
        stage_timings_ms: BTreeMap::from([
            ("initial-extraction".into(), SLOW_STAGE_MS - 1),
            ("resource-preparation".into(), SLOW_STAGE_MS * 100),
        ]),
        ..Default::default()
    };
    let mut result = json!({});
    verification.issues.push(crate::VerificationIssue::new(
        crate::VerificationIssueCode::AdapterOperation,
        "initial-extraction",
    ));
    offer_performance_components(&mut state, &companion, &verification, &mut result);
    assert_eq!(result, json!({}));

    verification
        .stage_timings_ms
        .insert("initial-extraction".into(), SLOW_STAGE_MS);
    verification.passed = true;
    offer_performance_components(&mut state, &companion, &verification, &mut result);
    assert_eq!(result, json!({}));

    verification.passed = false;
    verification.issues[0].stage = "resource-preparation".into();
    for files in [&BTreeMap::new(), &installed] {
        offer_performance_components(&mut state, files, &verification, &mut result);
        assert_eq!(result, json!({}));
    }
    offer_performance_components(&mut state, &custom, &verification, &mut result);
    let advice = &result["performanceOpportunities"][0];
    assert_eq!(advice["id"], component_id);
    assert_eq!(advice["stage"], "initial-extraction");
    assert_eq!(advice["elapsedMs"], SLOW_STAGE_MS);
    assert_eq!(advice["timedOut"], false);
    assert_eq!(advice["inspectCall"]["arguments"]["id"], component_id);
    assert_eq!(
        advice["copyCall"]["arguments"]["ids"],
        json!([component_id])
    );

    let mut result = json!({});
    offer_performance_components(&mut state, &companion, &verification, &mut result);
    assert_eq!(result, json!({}));

    let mut state = Session::default();
    verification.issues.push(crate::VerificationIssue::new(
        crate::VerificationIssueCode::Timeout,
        "full-translation-build",
    ));
    offer_performance_components(&mut state, &companion, &verification, &mut result);
    let advice = &result["performanceOpportunities"][0];
    assert_eq!(advice["stage"], "full-translation-build");
    assert_eq!(advice["timedOut"], true);
}

#[test]
fn partial_build_offer_requires_observed_cost_and_a_matching_registered_writer() {
    let mut probe: crate::protocol::ProbeResult = serde_json::from_value(json!({
        "engineId":"fixture", "adapterId":"fixture", "adapterVersion":"1",
        "description":"fixture", "requiredFiles":["volume"]
    }))
    .unwrap();
    let mut verification = crate::VerificationResult {
        units: 100,
        stage_timings_ms: BTreeMap::from([
            ("initial-extraction".into(), 10_000),
            ("partial-translation-build".into(), 10_000),
        ]),
        ..Default::default()
    };
    let (id, writer) = registered_partial_writer();
    let path = writer.path.strip_prefix("src/").unwrap().to_owned();
    let mut files = BTreeMap::from([(path.clone(), "custom".into())]);
    assert!(partial_build_opportunity(&files, "fixture", &probe, &verification).is_none());
    let scene_reader = BTreeMap::from([(
        "tools/kirikiri_scn_text.py".into(),
        hash_bytes(source("kirikiri_scn_text.py").unwrap()),
    )]);
    assert!(partial_build_opportunity(&scene_reader, "fixture", &probe, &verification).is_none());
    assert_eq!(
        partial_build_opportunity(&scene_reader, "kirikiri-hxv4-scn", &probe, &verification)
            .unwrap()["component"],
        "xp3-hxv4-scn"
    );
    files.insert(path, hash_bytes(source(&writer.name).unwrap()));
    assert_eq!(
        partial_build_opportunity(&files, "fixture", &probe, &verification).unwrap()["component"],
        id
    );
    probe.build_hints.insert(
        crate::protocol::PATCH_LOCATIONS_VERSION_HINT.into(),
        json!(1),
    );
    assert!(partial_build_opportunity(&files, "fixture", &probe, &verification).is_none());
    probe.build_hints.clear();
    for phase in ["initial-extraction", "partial-translation-build"] {
        verification.stage_timings_ms.insert(phase.into(), 9_999);
        assert!(partial_build_opportunity(&files, "fixture", &probe, &verification).is_none());
        verification.stage_timings_ms.insert(phase.into(), 10_000);
    }
    verification.units = 1;
    assert!(partial_build_opportunity(&files, "fixture", &probe, &verification).is_none());
}

#[tokio::test]
async fn cached_full_verification_offers_a_registered_writer_once() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = crate::adaptation::tests::fixture(root.path());
    if !service.tools.python().is_file() {
        return;
    }
    let (id, _) = registered_partial_writer();
    copy(&service, &workspace, &mut state, &json!({"ids":[id]})).unwrap();
    let args =
        json!({"kind":"engine","key":"fixture","name":"Fixture","resourcePatterns":["*.json"]});
    let token = CancellationToken::new();
    let first = service
        .test_adapter(&request, &workspace, &mut state, &args, &token, None)
        .await
        .unwrap();
    assert_eq!(first["passed"], true, "{first}");
    state.extra.remove("partialBuildAdviceShown");
    let cache = state
        .extra
        .get_mut(crate::adaptation::VERIFICATION_CACHE_KEY)
        .unwrap();
    let timings = &mut cache["verification"]["stageTimingsMs"];
    timings["initial-extraction"] = json!(20_000);
    timings["partial-translation-build"] = json!(15_000);
    for expected in [Some(id.as_str()), None] {
        let result = service
            .test_adapter(&request, &workspace, &mut state, &args, &token, None)
            .await
            .unwrap();
        assert_eq!(result["reused"], true, "{result}");
        assert_eq!(result["passed"], true);
        assert_eq!(
            result["partialBuildOpportunity"]["component"].as_str(),
            expected
        );
    }
}

#[test]
fn component_catalog_returns_unique_ids_and_preserves_search_fields() {
    let root = tempfile::tempdir().expect("fixture");
    let service = service(root.path());
    let components = list("").expect("catalog");
    let mut ids = BTreeSet::new();
    assert!(components.iter().all(|component| {
        component.as_object().expect("metadata").len() == 4
            && component["version"] == VERSION
            && component["id"]
                .as_str()
                .is_some_and(|id| !id.is_empty() && ids.insert(id))
            && component["name"]
                .as_str()
                .is_some_and(|name| !name.is_empty())
            && component["scope"]
                .as_str()
                .is_some_and(|scope| !scope.is_empty())
    }));
    assert_eq!(
        list("ARCUSMAXIMUS").expect("origin search")[0]["id"],
        "sjis-tunnel"
    );
    assert!(
        list("mappingInput")
            .expect("API is not a list search field")
            .is_empty()
    );
    let result = inspect(
        &service,
        &json!({"id":"XP3-ADLER"}),
        &CancellationToken::new(),
    )
    .expect("description");
    assert_eq!(result["id"], "xp3-adler");
    assert_eq!(result["name"], "XP3 Adler 派生过滤器检测");
    assert!(
        result["api"]
            .as_str()
            .expect("API")
            .contains("member_offset=...")
    );
    assert!(
        result["example"]
            .as_str()
            .expect("example")
            .starts_with("copy_adapter_components(ids=[\"xp3-adler\"])\n")
    );
    assert_eq!(
        result["files"],
        json!([{"path":"src/tools/xp3_adler.py","binary":false,"available":true}])
    );
    assert_eq!(result["usage"], USAGE);
    let related = related(Some("kirikiri")).expect("related components");
    assert_eq!(
        related
            .iter()
            .map(|item| item["id"].as_str().expect("id"))
            .collect::<Vec<_>>(),
        [
            "windows-font-metrics",
            "sfnt-patch-font",
            "xp3-adler",
            "xp3-member-index",
            "xp3-smil",
            "xp3-hnfn",
            "xp3-cx",
            "xp3-hnfn-scn",
            "xp3-yuz-cx",
            "xp3-sen-readback",
            "xp3-hxv4-scn",
            "kirikiri-scn-text",
            "kirikiri-scn-parallel",
            "kirikiri-kag-fields",
            "kirikiri-puppet-dialogue-font",
            "kirikiri-addfont",
            "kirikiri-tft",
            "bitmap-font",
        ]
    );
    assert_eq!(
        related[2]["inspectCall"],
        json!({"tool":"inspect_adapter_component","arguments":{"id":"xp3-adler"}})
    );
    let hnfn_desc = inspect(&service, &json!({"id":"xp3-hnfn"}), &CancellationToken::new())
        .expect("xp3-hnfn");
    assert!(
        hnfn_desc["recommendedComponents"]
            .as_array()
            .expect("recommendations")
            .iter()
            .any(|item| item["id"] == "xp3-hnfn-scn")
    );
    let scn_runtime = inspect(
        &service,
        &json!({"id":"xp3-hnfn-scn"}),
        &CancellationToken::new(),
    )
    .expect("xp3-hnfn-scn");
    assert_eq!(scn_runtime["files"].as_array().expect("files").len(), 8);
    assert!(
        scn_runtime["api"]
            .as_str()
            .expect("api")
            .contains("HnfnScnAdapter")
    );
}

#[test]
fn addfont_registration_copies_offline_runtime_with_upstream_notices() {
    let root = tempfile::tempdir().unwrap();
    let service = service(root.path());
    let query = json!({"id":"kirikiri-addfont"});
    for term in ["addFont", "TVPGetPlacedPath"] {
        assert!(
            list(term)
                .unwrap()
                .iter()
                .any(|item| item["id"] == query["id"])
        );
    }
    let source_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../third_party/krkr2-addfont");
    let binaries = service.tools.root.join("adapter-components");
    fs::create_dir_all(&binaries).unwrap();
    fs::copy(source_dir.join("addFont.dll"), binaries.join("addFont.dll")).unwrap();
    let details = inspect(&service, &query, &CancellationToken::new()).unwrap();
    assert!(
        details["api"]
            .as_str()
            .unwrap()
            .contains("register_expression")
    );
    let workspace = tempfile::tempdir().unwrap();
    let mut state = Session::default();
    copy(
        &service,
        workspace.path(),
        &mut state,
        &json!({"ids":["kirikiri-addfont"]}),
    )
    .unwrap();
    for name in ["addFont.dll", "addFont-readme.txt", "KiriKiri-LICENSE.txt"] {
        let path = format!("src/tools/{name}");
        let content = fs::read(workspace.path().join(&path)).unwrap();
        assert_eq!(content, fs::read(source_dir.join(name)).unwrap());
        assert!(matches_shipped_dependency(&service, &path, &hash_bytes(&content)).unwrap());
    }
    assert!(
        state
            .release_files
            .iter()
            .any(|file| file.path == "tools/KiriKiri-LICENSE.txt" && file.role == "license")
    );
}

#[test]
fn inspect_suggests_the_full_component_id_for_a_short_name() {
    let root = tempfile::tempdir().expect("fixture");
    let service = service(root.path());
    let cancellation = CancellationToken::new();
    let error = inspect(&service, &json!({"id":"vntextproxy"}), &cancellation)
        .expect_err("short name requires a full ID");
    assert!(error.to_string().contains("vntextproxy-runtime"));
    let description = inspect(
        &service,
        &json!({"id":"vntextproxy-runtime"}),
        &cancellation,
    )
    .expect("suggested component");
    assert_eq!(description["id"], "vntextproxy-runtime");
}

#[test]
fn scn_reader_recommends_parallel_processing_before_build() {
    let root = tempfile::tempdir().unwrap();
    let service = service(root.path());
    let reader = "kirikiri-scn-text";
    let inspected = inspect(&service, &json!({"id": reader}), &CancellationToken::new()).unwrap();
    let mut state = Session::default();
    let copied = copy(&service, root.path(), &mut state, &json!({"ids":[reader]})).unwrap();
    let advice = &inspected["recommendedComponents"];
    assert_eq!(copied["recommendedComponents"], *advice);
    let call = &advice[0]["copyCall"];
    assert_eq!(call["tool"], "copy_adapter_components");
    let parallel = copy(&service, root.path(), &mut state, &call["arguments"]).unwrap();
    assert_eq!(parallel["components"][0]["id"], "kirikiri-scn-parallel");
    let pair = copy(
        &service,
        root.path(),
        &mut state,
        &json!({"ids":[reader, "kirikiri-scn-parallel"]}),
    )
    .unwrap();
    assert!(pair.get("recommendedComponents").is_none());
    assert!(!root.path().join("src/tools/xp3_sen_readback.py").exists());
}

#[test]
fn copy_reports_ambiguous_ids_before_writing_any_components() {
    let root = tempfile::tempdir().expect("workspace");
    let mut state = Session::default();
    let error = copy(
        &service(root.path()),
        root.path(),
        &mut state,
        &json!({"ids":["eagls-script","XP3"]}),
    )
    .expect_err("ambiguous component");
    let message = error.to_string();
    assert!(message.contains("xp3-adler") && message.contains("xp3-smil"));
    assert!(!root.path().join("src").exists());
    assert!(state.release_files.is_empty());
}

#[test]
fn locres_probe_call_uses_the_same_component_copied_for_release() {
    let root = tempfile::tempdir().unwrap();
    let service = service(root.path());
    let mut state = Session::default();
    let copied = copy(
        &service,
        root.path(),
        &mut state,
        &json!({"ids":["unreal-locres"]}),
    )
    .unwrap();
    let entry = copied["components"][0]["probeCall"]["arguments"]["script"]
        .as_str()
        .unwrap();
    assert_eq!(
        fs::read(root.path().join(entry)).unwrap(),
        include_bytes!("../../../../adapters/unreal/unreal_locres.py")
    );
    assert_eq!(state.release_files[0].path, "tools/unreal_locres.py");
}

#[test]
fn unity_components_copy_the_serialized_reader_and_licensed_bundle_reader() {
    let root = tempfile::tempdir().expect("fixture");
    let service = service(root.path());
    assert!(
        list("Unity")
            .expect("search")
            .iter()
            .any(|item| item["id"] == "unity-serialized-file")
    );
    assert!(
        related(Some("unity"))
            .expect("related")
            .iter()
            .any(|item| item["id"] == "unity-serialized-file")
    );
    let workspace = root.path().join("workspace");
    fs::create_dir_all(&workspace).expect("workspace");
    let mut state = Session::default();
    let copied = copy(
        &service,
        &workspace,
        &mut state,
        &json!({"ids":["unity-serialized-file","unityfs-bundle"]}),
    )
    .expect("copy");
    let path = "src/tools/unity_serialized_file.py";
    let content = fs::read(workspace.join(path)).expect("copied component");
    assert_eq!(
        content,
        include_bytes!("../../../../adapters/unity/serialized_file.py")
    );
    assert!(
        matches_shipped_dependency(&service, path, &hash_bytes(&content))
            .expect("fixed dependency")
    );
    assert_eq!(
        state.release_files[0].path,
        "tools/unity_serialized_file.py"
    );
    let entry = copied["components"][1]["probeCall"]["arguments"]["script"]
        .as_str()
        .unwrap();
    assert!(workspace.join(entry).is_file());
    assert!(workspace.join("src/tools/unityfs.py").is_file());
    assert!(
        state
            .release_files
            .iter()
            .any(|file| file.role == "license" && file.path == "tools/unityfs-LICENSE.txt")
    );
}

#[test]
fn component_source_reads_require_the_selected_components_exact_nonbinary_path() {
    let root = tempfile::tempdir().expect("fixture");
    let service = service(root.path());
    let cancellation = CancellationToken::new();
    for args in [
        json!({"id":"xp3-adler","path":"src/tools/sjis_tunnel.py"}),
        json!({"id":"xp3-adler","path":"xp3_adler.py"}),
        json!({"id":"xp3-adler","path":"src/tools/XP3_ADLER.py"}),
        json!({"id":"xp3-adler","path":"src/tools/../tools/xp3_adler.py"}),
        json!({"id":"qlie-japanese-font-launcher","path":"src/tools/QlieLauncher.exe"}),
        json!({"path":"src/tools/xp3_adler.py"}),
        json!({"id":"missing","path":"src/tools/xp3_adler.py"}),
    ] {
        assert!(
            inspect(&service, &args, &cancellation).is_err(),
            "accepted invalid source request: {args}"
        );
    }
    let result = inspect(
        &service,
        &json!({"id":"xp3-adler","path":"src\\tools\\xp3_adler.py","length":90}),
        &cancellation,
    )
    .expect("source read");
    assert_eq!(result["path"], "src/tools/xp3_adler.py");
    assert_eq!(result["nextOffset"], 90);
    assert_eq!(
        result["content"],
        String::from_utf8_lossy(source("xp3_adler.py").expect("embedded source"))
            .chars()
            .take(90)
            .collect::<String>()
    );
    cancellation.cancel();
    assert!(matches!(
        inspect(&service, &json!({"id":"xp3-adler"}), &cancellation),
        Err(EngineError::Cancelled)
    ));
}

#[test]
fn component_source_paging_counts_utf16_units_and_clamps_at_end() {
    let result = page("id", "path", "a😀b中", &json!({"offset":1,"length":2})).expect("page");
    assert_eq!(
        result,
        json!({"id":"id","version":VERSION,"path":"path","offset":1,"nextOffset":3,"totalLength":5,"more":true,"content":"😀"})
    );
    let result =
        page("id", "path", "a😀b中", &json!({"offset":200,"length":1})).expect("clamped page");
    assert_eq!(
        result,
        json!({"id":"id","version":VERSION,"path":"path","offset":5,"nextOffset":5,"totalLength":5,"more":false,"content":""})
    );
    assert_eq!(
        page("id", "path", &"a".repeat(13000), &json!({})).expect("default page")["nextOffset"],
        12000
    );
    for args in [
        json!({"offset":-1}),
        json!({"offset":2147483648_i64}),
        json!({"offset":1.5}),
        json!({"length":0}),
        json!({"length":24001}),
        json!({"length":"2"}),
    ] {
        assert!(
            page("id", "path", "sample", &args).is_err(),
            "invalid page: {args}"
        );
    }
    assert!(page("id", "path", "sample", &json!({"length":24000})).is_ok());
}

#[test]
fn component_copy_preflights_the_whole_selection_and_returns_hashes_for_reused_files() {
    let root = tempfile::tempdir().expect("fixture");
    let service = service(root.path());
    let workspace = root.path().join("workspace");
    fs::create_dir_all(workspace.join("src/tools")).expect("workspace");
    let target = workspace.join("src/tools/xp3_adler.py");
    fs::write(&target, "local edits").expect("local source");
    let mut state = Session::default();
    assert!(
        copy(
            &service,
            &workspace,
            &mut state,
            &json!({"ids":["windows-font-metrics","xp3-adler"]})
        )
        .is_err()
    );
    assert!(!workspace.join("work/windows_font_metrics.py").exists());
    assert!(state.release_files.is_empty());
    fs::write(&target, source("xp3_adler.py").expect("source")).expect("matching source");
    let result = copy(
        &service,
        &workspace,
        &mut state,
        &json!({"ids":["windows-font-metrics","xp3-adler","XP3-ADLER"]}),
    )
    .expect("copy");
    assert_eq!(
        result["components"].as_array().expect("components").len(),
        2
    );
    assert_eq!(result["files"][0]["reused"], false);
    assert_eq!(
        result["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|file| file["path"] == "src/tools/xp3_adler.py")
            .unwrap()
            .clone(),
        json!({"path":"src/tools/xp3_adler.py","reused":true,"sha256":hash_bytes(source("xp3_adler.py").expect("source"))})
    );
    let files: BTreeSet<_> = state
        .release_files
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    assert_eq!(
        files,
        BTreeSet::from(["tools/glyph_rasterizer.py", "tools/xp3_adler.py"])
    );
}

#[test]
fn patch_font_copies_the_probe_and_only_registers_build_dependencies_for_release() {
    let root = tempfile::tempdir().unwrap();
    let service = service(root.path());
    let description = inspect(
        &service,
        &json!({"id":"sfnt-patch-font"}),
        &CancellationToken::new(),
    )
    .unwrap();
    assert!(description["sources"]["NotoSerifSC-OFL.txt"]["sha256"].is_string());
    for bundle in description["sourceBundles"].as_object().unwrap().values() {
        for key in ["asset", "license"] {
            let name = bundle[key].as_str().unwrap();
            let path = format!("src/tools/{name}");
            let hash = description["sources"][name]["sha256"].as_str().unwrap();
            assert!(matches_shipped_dependency(&service, &path, hash).unwrap());
            assert!(!matches_shipped_dependency(&service, &path, "different").unwrap());
        }
    }
    let mut state = Session::default();
    copy(
        &service,
        root.path(),
        &mut state,
        &json!({"ids":["sfnt-patch-font","windows-font-metrics"]}),
    )
    .unwrap();
    let probe = description["probeCall"]["arguments"]["script"]
        .as_str()
        .unwrap();
    assert!(root.path().join(probe).is_file());
    assert!(root.path().join("work/windows_font_metrics.py").is_file());
    let files: BTreeSet<_> = state
        .release_files
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    assert_eq!(
        files,
        BTreeSet::from([
            "tools/glyph_rasterizer.py",
            "tools/patch_font.py",
            "tools/sfnt.py",
            "tools/zh-hans-probe.txt"
        ])
    );
}

#[test]
fn bitmap_font_is_searchable_and_shares_its_build_renderer_with_tft() {
    for query in [
        "bitmap-font",
        "位图字形",
        "位图字体",
        "图集",
        "偏粗",
        "补字校准",
        "calibrate",
        "raster",
        "font atlas",
    ] {
        let matches = list(query).unwrap();
        assert!(matches.iter().any(|entry| entry["id"] == "bitmap-font"));
    }
    let workspace = tempfile::tempdir().unwrap();
    let service = service(workspace.path());
    let mut state = Session::default();
    let bitmap_args = json!({"ids":["bitmap-font"]});
    let description = inspect(
        &service,
        &json!({"id":"bitmap-font"}),
        &CancellationToken::new(),
    )
    .unwrap();
    let bundles = &description["sourceBundles"];
    for name in ["NotoSerifSC", "NotoSansSC"] {
        for key in ["asset", "license"] {
            let file = bundles[name][key].as_str().unwrap();
            assert!(description["sources"][file]["sha256"].is_string());
        }
    }
    let result = copy(&service, workspace.path(), &mut state, &bitmap_args).unwrap();
    let probe = result["components"][0]["probeCall"]["arguments"]["script"]
        .as_str()
        .unwrap();
    assert!(workspace.path().join(probe).is_file());
    assert!(
        workspace
            .path()
            .join("work/bitmap_font_calibration.py")
            .is_file()
    );
    let path = "src/tools/bitmap_font.py";
    let hash = hash_bytes(&fs::read(workspace.path().join(path)).unwrap());
    assert!(matches_shipped_dependency(&service, path, &hash).unwrap());
    assert!(!workspace.path().join("src/tools/kirikiri_tft.py").exists());
    let tft_args = json!({"ids":["kirikiri-tft"]});
    let tft = copy(&service, workspace.path(), &mut state, &tft_args).unwrap();
    assert_eq!(tft["files"][0]["reused"], true);
    let paths: BTreeSet<_> = state
        .release_files
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    assert_eq!(
        paths,
        BTreeSet::from([
            "tools/bitmap_font.py",
            "tools/bitmap_renderer.py",
            "tools/glyph_rasterizer.py",
            "tools/kirikiri_tft.py"
        ])
    );
}

#[test]
fn native_component_copy_registers_the_runtime_pin() {
    let root = tempfile::tempdir().unwrap();
    let service = service(root.path());
    let workspace = root.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let mut state = Session::default();
    let args = json!({"ids":["cp932-glyph-map"]});
    assert!(matches!(
        copy(&service, &workspace, &mut state, &args),
        Err(EngineError::ToolMissing(_))
    ));
    assert!(!workspace.join("src").exists());
    assert!(state.release_files.is_empty());

    let executable = service.tools.vntextpatch();
    let runtime = executable.parent().unwrap();
    fs::create_dir_all(runtime).unwrap();
    fs::write(&executable, b"native host").unwrap();
    fs::write(
        runtime.join(crate::native_tools::CAPSTONE_LIBRARY),
        b"native companion",
    )
    .unwrap();
    copy(&service, &workspace, &mut state, &args).unwrap();
    let pin =
        read_json(&workspace.join(super::super::workspace_file(native_tools::PIN_PATH))).unwrap();
    assert_eq!(service.resolve_native_tools(&pin).unwrap(), executable);
    assert!(
        state
            .release_files
            .iter()
            .any(|file| { file.path == native_tools::PIN_PATH && file.role == "runtime" })
    );
}

#[test]
fn proxy_runtime_component_is_inspectable_and_copies_helper_with_required_licenses() {
    let root = tempfile::tempdir().expect("fixture");
    let service = service(root.path());
    let cancellation = CancellationToken::new();
    let args = json!({"id":"vntextproxy-runtime","path":"src/tools/vntextproxy_runtime.py"});
    let inspected = inspect(&service, &args, &cancellation).expect("helper source");
    assert!(
        inspected["content"]
            .as_str()
            .expect("content")
            .contains("ARCHIVE_SHA256")
    );
    assert!(
        related(Some("yuris"))
            .expect("related")
            .iter()
            .any(|item| item["id"] == "vntextproxy-runtime")
    );
    assert!(
        related(Some("yuris"))
            .expect("related")
            .iter()
            .any(|item| item["id"] == "sjis-tunnel")
    );
    assert!(
        related(Some("system4"))
            .expect("related")
            .iter()
            .any(|item| item["id"] == "system4-fnl-glyph")
    );
    assert!(
        related(Some("system4"))
            .expect("related")
            .iter()
            .any(|item| item["id"] == "cp932-glyph-map")
    );
    let workspace = root.path().join("workspace");
    fs::create_dir_all(&workspace).expect("workspace");
    let mut state = Session::default();
    let copied = copy(
        &service,
        &workspace,
        &mut state,
        &json!({"ids":["vntextproxy-runtime"],"preparedAsset":null}),
    )
    .expect("copy");
    let probe = copied["components"][0]["probeCall"]["arguments"]["script"]
        .as_str()
        .unwrap();
    assert_eq!(
        fs::read(workspace.join(probe)).unwrap(),
        include_bytes!("../../../../adapters/components/windows_font_metrics.py")
    );
    assert!(workspace.join("src/tools/vntextproxy_runtime.py").is_file());
    let notice =
        fs::read_to_string(workspace.join("src/tools/VNTextProxy-LICENSE.txt")).expect("licenses");
    assert!(notice.contains("Copyright (c) 2021 arcusmaximus"));
    assert!(notice.contains("Copyright (c) Microsoft Corporation"));
    assert!(
        state
            .release_files
            .iter()
            .any(|file| file.path == "tools/VNTextProxy-LICENSE.txt" && file.role == "license")
    );
    assert!(
        state
            .release_files
            .iter()
            .all(|file| !file.path.ends_with(".dll"))
    );
}

#[test]
fn untrusted_prepared_assets_cannot_change_the_release_selection() {
    let root = tempfile::tempdir().unwrap();
    let service = service(root.path());
    fs::create_dir(root.path().join("work")).unwrap();
    fs::write(root.path().join("work/winmm.dll"), vec![0; 110_592]).unwrap();
    fs::write(root.path().join("work/unlisted.dll"), b"unlisted").unwrap();
    let mut state = Session::default();
    for (id, path) in [
        ("vntextproxy-runtime", "work/winmm.dll"),
        ("vntextproxy-runtime", "work/unlisted.dll"),
        ("vntextproxy-runtime", "work/../src/tools/winmm.dll"),
        ("vntextproxy-runtime", "src/tools/winmm.dll"),
        ("sjis-tunnel", "work/winmm.dll"),
    ] {
        let args = json!({"ids":[id],"preparedAsset":path});
        assert!(copy(&service, root.path(), &mut state, &args).is_err());
    }
    assert!(state.release_files.is_empty());
    assert!(!root.path().join("src").exists());
}

#[cfg(windows)]
#[tokio::test]
#[ignore = "Requires the official v0.0.41 ZIP at GAMEL10N_VNTEXTPROXY_ARCHIVE and the development runtime"]
async fn isolated_proxy_preparation_registers_the_pinned_dll_and_license() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let service = EngineService::new(repo, ToolPaths::development()).with_execution_isolation(true);
    let mut state = Session::default();
    let mut args = json!({"ids":["vntextproxy-runtime"]});
    copy(&service, workspace, &mut state, &args).unwrap();
    fs::create_dir_all(workspace.join("work")).unwrap();
    fs::copy(
        std::env::var_os("GAMEL10N_VNTEXTPROXY_ARCHIVE").unwrap(),
        workspace.join("work/official.zip"),
    )
    .unwrap();
    for (output, allowed) in [("src/tools/proxy", false), ("work/proxy", true)] {
        let input = json!({"operation":"prepare","archive":"work/official.zip","proxy":"winmm.dll","output":output});
        let request = json!({"operation":"run","workspace":workspace,"script":"src/tools/vntextproxy_runtime.py","stdin":input.to_string()});
        let result = service
            .helper(&request, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(result["success"], allowed, "{result}");
    }
    assert!(!workspace.join("src/tools/proxy").exists());
    args["preparedAsset"] = json!("work/proxy/winmm.dll");
    for reused in [false, true] {
        let result = copy(&service, workspace, &mut state, &args).unwrap();
        let file = result["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["path"] == "src/tools/winmm.dll")
            .unwrap();
        assert_eq!(file["reused"], reused);
    }
    let published = fs::read(workspace.join("src/tools/winmm.dll")).unwrap();
    assert!(
        matches_shipped_dependency(&service, "src/tools/winmm.dll", &hash_bytes(&published))
            .unwrap()
    );
    for path in ["tools/winmm.dll", "tools/VNTextProxy-LICENSE.txt"] {
        assert_eq!(
            state
                .release_files
                .iter()
                .filter(|entry| entry.path == path)
                .count(),
            1
        );
    }
}

#[test]
fn launcher_metadata_and_copy_preserve_the_native_binary_and_its_source_provenance() {
    let root = tempfile::tempdir().expect("fixture");
    let service = service(root.path());
    let args = json!({"id":"qlie-japanese-font-launcher"});
    let description = inspect(&service, &args, &CancellationToken::new()).expect("description");
    assert_eq!(
        description["files"],
        json!([{"path":"src/tools/QlieLauncher.exe","binary":true,"available":false}])
    );
    assert!(
        description["scope"]
            .as_str()
            .expect("scope")
            .contains("x64 Rust")
    );
    let workspace = root.path().join("workspace");
    fs::create_dir_all(&workspace).expect("workspace");
    let mut state = Session::default();
    assert!(
        copy(
            &service,
            &workspace,
            &mut state,
            &json!({"ids":["qlie-japanese-font-launcher"]})
        )
        .is_err()
    );
    assert!(!workspace.join("src").exists());
    fs::create_dir_all(service.tools.root.join("adapter-components")).expect("tools");
    fs::write(
        service
            .tools
            .root
            .join("adapter-components/QlieLauncher.exe"),
        b"native launcher fixture",
    )
    .expect("binary");
    let result = copy(
        &service,
        &workspace,
        &mut state,
        &json!({"ids":["qlie-japanese-font-launcher"]}),
    )
    .expect("copy");
    assert_eq!(result["components"][0]["files"][0]["available"], true);
    assert_eq!(result["files"].as_array().unwrap().len(), 1);
    assert_eq!(result["files"][0]["path"], "src/tools/QlieLauncher.exe");
    assert_eq!(
        result["components"][0]["probeCall"]["arguments"]["arguments"],
        json!(["--self-test"])
    );
    assert!(
        workspace
            .join("src/tools/launcher-source/Cargo.toml")
            .is_file()
    );
    assert!(
        workspace
            .join("src/tools/launcher-source/src/windows.rs")
            .is_file()
    );
    assert!(
        state
            .release_files
            .iter()
            .any(|file| file.path == "tools/QlieLauncher.exe" && file.role == "asset")
    );
    assert_eq!(
        state
            .release_files
            .iter()
            .filter(|file| file.role == "license")
            .count(),
        8
    );
    let mut selection: Vec<ReleaseFile> = state
        .release_files
        .iter()
        .filter(|file| file.role == "asset")
        .cloned()
        .collect();
    retain_release_sources(&state.release_files, &mut selection).unwrap();
    assert_eq!(selection.len(), state.release_files.len());
    let source = inspect(
        &service,
        &json!({"id":"qlie-japanese-font-launcher","path":"src/tools/launcher-source/src/config.rs","length":80}),
        &CancellationToken::new(),
    )
    .expect("targeted source inspection");
    assert_eq!(source["nextOffset"], 80);
    assert_eq!(source["more"], true);
    assert!(
        !state
            .release_files
            .iter()
            .any(|file| file.path.ends_with(".cs"))
    );
}

#[test]
fn declared_sample_paths_match_names_or_extensions_before_checking_magic() {
    let discovery: SampleDiscovery = serde_json::from_value(json!({
        "fileNames":["STORY"],
        "extensions":["storydata"],
        "magicHex":"55463031",
    }))
    .unwrap();
    assert!(discovery.wants_file("story", ""));
    assert!(discovery.wants_file("part.StoryData", "StoryData"));
    assert!(discovery.matches("nested/STORY", b"UF01payload"));
    assert!(discovery.matches("nested/part.StoryData", b"UF01payload"));
    assert!(!discovery.matches("nested/part.StoryData", b"other"));
    assert!(!discovery.matches("nested/other", b"UF01payload"));
}

#[test]
fn component_catalog_references_bundled_sources() {
    let components = catalog().expect("valid adapter-components.json");
    for component in &components {
        for file in &component.files {
            if !file.binary {
                source(&file.name).unwrap_or_else(|err| {
                    panic!(
                        "component {} references unbundled file {}: {err}",
                        component.id, file.name
                    )
                });
            }
        }
        if let Some(sample) = &component.sample_check {
            let sample_bytes = sample_source(&component.id).unwrap_or_else(|err| {
                panic!(
                    "component {} sampleCheck {sample} is invalid: {err}",
                    component.id
                )
            });
            assert!(
                sample_bytes.is_some(),
                "missing sample source for {}",
                component.id
            );
        }
    }
}

#[test]
fn gdi_text_bridge_registers_runtime_asset_and_license() {
    let root = tempfile::tempdir().unwrap();
    let tools_dir = root.path().join("tools/adapter-components");
    fs::create_dir_all(&tools_dir).unwrap();
    fs::write(tools_dir.join("GameL10n.GdiBridge.dll"), b"MZstub").unwrap();
    let service = EngineService::new(root.path(), ToolPaths::new(root.path().join("tools")));
    let workspace = root.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let mut state = Session::default();
    copy(
        &service,
        &workspace,
        &mut state,
        &json!({"ids": ["gdi-text-bridge"]}),
    )
    .unwrap();
    assert!(workspace.join("src/tools/gdi_text_bridge.py").is_file());
    assert!(workspace.join("src/tools/GameL10n.GdiBridge.dll").is_file());
    assert!(
        workspace
            .join("src/tools/GameL10n.GdiBridge.LICENSE")
            .is_file()
    );
    let roles: BTreeMap<_, _> = state
        .release_files
        .iter()
        .map(|f| (f.path.as_str(), f.role.as_str()))
        .collect();
    assert_eq!(roles.get("tools/gdi_text_bridge.py"), Some(&"runtime"));
    assert_eq!(roles.get("tools/GameL10n.GdiBridge.dll"), Some(&"asset"));
    assert_eq!(
        roles.get("tools/GameL10n.GdiBridge.LICENSE"),
        Some(&"license")
    );
}
