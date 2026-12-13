use super::*;

#[test]
fn declared_component_discovery_distinguishes_paired_and_signature_samples() {
    let root = tempfile::tempdir().unwrap();
    for directory in ["paired", "missing-index", "embedded"] {
        fs::create_dir(root.path().join(directory)).unwrap();
    }
    fs::write(root.path().join("paired/tblstr.arc"), b"table header").unwrap();
    fs::write(root.path().join("paired/TBLSTR.ARI"), b"index header").unwrap();
    fs::write(
        root.path().join("missing-index/TBLSTR.ARC"),
        b"table header",
    )
    .unwrap();
    fs::write(root.path().join("embedded/TBLSTR.ARC"), b"UF01").unwrap();
    let result = inspect_builtin_discovery(root.path(), &CancellationToken::new()).unwrap();
    let components = result["components"].as_array().unwrap();
    let paired = components
        .iter()
        .find(|item| item["id"] == "kaguya-tblstr")
        .unwrap();
    assert_eq!(paired["sampleFiles"], json!(["paired/tblstr.arc"]));
    let embedded = components
        .iter()
        .find(|item| item["id"] == "kaguya-uf01")
        .unwrap();
    assert_eq!(embedded["sampleFiles"], json!(["embedded/TBLSTR.ARC"]));
}

#[test]
fn registered_component_headers_reject_unrelated_files_and_capture_new_suffixes() {
    let root = tempfile::tempdir().unwrap();
    for (name, bytes) in [
        ("good.AIN", b"AI2\0payload".as_slice()),
        ("bad.ain", b"unrelated"),
        ("wrong.bin", b"AI2\0payload"),
        ("scene.WSC", b"member"),
        ("scene.bin", b"PSB\0payload"),
        ("other.dat", b"not an EAGLS sample"),
        ("script.txt", b"NEKOSDK_ADVSCRIPT2\0payload"),
        ("other.mes", b"unrelated"),
        ("xyz.script", b"unrelated"),
    ] {
        fs::write(root.path().join(name), bytes).unwrap();
    }
    let report = inspect_builtin_discovery(root.path(), &CancellationToken::new()).unwrap();
    let components: BTreeMap<_, _> = report["components"]
        .as_array()
        .unwrap()
        .iter()
        .map(|component| (component["id"].as_str().unwrap(), &component["sampleFiles"]))
        .collect();
    assert_eq!(components["system4-ain"], &json!(["good.AIN"]));
    assert_eq!(report["ainScripts"], json!(["good.AIN"]));
    assert_eq!(components["willplus-wsc"], &json!(["scene.WSC"]));
    assert_eq!(components["kirikiri-scn-text"], &json!(["scene.bin"]));
    assert_eq!(components["nekosdk-script"], &json!(["script.txt"]));
    assert!(!components.contains_key("eagls-script"));
    assert!(!components.contains_key("ai5v-mes"));
    assert!(!components.contains_key("whale-script"));
    let patterns = sample_output_patterns().unwrap();
    assert!(patterns.extensions.contains(".ain"));
    assert!(patterns.extensions.contains(".wsc"));
    assert!(patterns.file_names.contains("cメッセージ.tjs"));
}

#[test]
fn ypf_script_volume_precedes_media_in_bounded_discovery() {
    let dir = tempfile::tempdir().unwrap();
    for version in [466_u32, 474, 481, 482, 487] {
        let scenario = "zz.ypf";
        let mut header = [0; 32];
        header[..4].copy_from_slice(b"YPF\0");
        header[4..8].copy_from_slice(&version.to_le_bytes());
        for name in ["bgm.ypf", "cg.ypf", "cgsys.ypf", "se.ypf", scenario] {
            let suffix = if name == scenario { b".YBN" } else { b".ogg" };
            let mut sample = header.to_vec();
            sample.extend(suffix.map(|byte| !byte));
            fs::write(dir.path().join(name), sample).unwrap();
        }
        let report = inspect_builtin_discovery(dir.path(), &CancellationToken::new()).unwrap();
        assert_eq!(report["scriptArchives"][0]["archive"], scenario);
    }
}

#[test]
fn packaged_resources_are_routed_by_validated_file_headers() {
    let dir = tempfile::tempdir().unwrap();
    let mut fnl = [0; 36];
    fnl[..3].copy_from_slice(b"FNA");
    fnl[8] = 36;
    fnl[12] = 20;
    fnl[16] = 1;
    fnl[20] = 1;
    fnl[24] = 24;
    fs::write(dir.path().join("font.fnl"), fnl).unwrap();
    fnl[8] = 255;
    fs::write(dir.path().join("broken.fnl"), fnl).unwrap();
    let mut pak = vec![0; 300];
    let magic = pak.len() - 204;
    pak[magic..magic + 4].copy_from_slice(&0x5a6f12e1u32.to_le_bytes());
    pak[magic + 4] = 11;
    pak[magic + 16] = 10;
    fs::write(dir.path().join("valid.pak"), &pak).unwrap();
    pak[magic + 16] = 255;
    fs::write(dir.path().join("broken.pak"), pak).unwrap();
    fs::write(dir.path().join("index.utoc"), b"-==--==--==--==-").unwrap();
    fs::write(
        dir.path().join("text.locres"),
        b"\x0e\x14\x74\x75\x67\x4a\x03\xfc\x4a\x15\x90\x9d\xc3\x37\x7f\x1b\x03",
    )
    .unwrap();
    fs::write(dir.path().join("ui.bundle"), b"UnityFS\0").unwrap();
    let bundle = |prefix: usize, player: &[u8], engine: &[u8]| {
        let mut bytes = vec![0xab; prefix];
        bytes.extend_from_slice(b"UnityFS\0\0\0\0\x08");
        bytes.extend_from_slice(player);
        bytes.push(0);
        bytes.extend_from_slice(engine);
        bytes.push(0);
        bytes.extend_from_slice(&160_u64.to_be_bytes());
        bytes.extend_from_slice(&24_u32.to_be_bytes());
        bytes.extend_from_slice(&24_u32.to_be_bytes());
        bytes.extend_from_slice(&0x40_u32.to_be_bytes());
        bytes.resize(prefix + 160, 0);
        bytes
    };
    let mut wrapped = bundle(4096, &[b'P'; 32], &[b'E'; 64]);
    fs::write(dir.path().join("wrapped.bundle"), &wrapped).unwrap();
    fs::write(dir.path().join("a-other.assets"), &wrapped).unwrap();
    fs::write(
        dir.path().join("a-truncated.bundle"),
        &wrapped[..wrapped.len() - 1],
    )
    .unwrap();
    fs::write(
        dir.path().join("a-outside.bundle"),
        bundle(4097, b"5.x.x", b"2022.3.1f1"),
    )
    .unwrap();
    wrapped[4096 + 11] = 9;
    fs::write(dir.path().join("a-unknown.bundle"), wrapped).unwrap();
    let mut asset = [0; 128];
    asset[11] = 22;
    asset[23] = 16;
    asset[31] = 128;
    asset[39] = 64;
    fs::write(dir.path().join("main.assets"), asset).unwrap();
    asset[31] = 127;
    fs::write(dir.path().join("broken.assets"), asset).unwrap();
    let mut old = [0; 64];
    old[3] = 16;
    old[7] = 64;
    old[11] = 20;
    old[15] = 48;
    fs::write(dir.path().join("level0"), old).unwrap();
    let report = inspect_builtin_discovery(dir.path(), &CancellationToken::new()).unwrap();
    let entries = report["candidates"].as_array().unwrap();
    let named = |name: &str| entries.iter().find(|row| row["name"] == name).unwrap();
    assert_eq!(named("Pak")["sampleFiles"], json!(["valid.pak"]));
    assert_eq!(named("IoStore")["sampleFiles"], json!(["index.utoc"]));
    assert_eq!(
        named("LocRes")["inspectCall"]["arguments"]["id"],
        "unreal-locres"
    );
    assert_eq!(
        named("UnityFS")["sampleFiles"],
        json!(["ui.bundle", "wrapped.bundle"])
    );
    assert_eq!(
        named("UnityFS")["inspectCall"]["arguments"]["id"],
        "unityfs-bundle"
    );
    assert_eq!(
        named("SerializedFile v22")["sampleFiles"],
        json!(["main.assets"])
    );
    assert_eq!(
        named("SerializedFile v20")["sampleFiles"],
        json!(["level0"])
    );
    assert_eq!(named("FNL 点阵字库")["sampleFiles"], json!(["font.fnl"]));
    assert_eq!(
        named("FNL 点阵字库")["inspectCall"]["arguments"]["id"],
        "system4-fnl-glyph"
    );
}

#[test]
fn sample_summary_preserves_parser_identity_and_failure_before_large_diagnostics() {
    let trial = json!({"diagnostic":{"details":"trace".repeat(20_000),"errorType":"UnicodeEncodeError"},
        "format":"eagls-script","status":"failed","stage":"translation-readback",
        "parseStatus":"passed","roundtripStatus":"passed","translationStatus":"failed","runtimeStatus":"not-tested",
        "directory":"work","files":["sample.dat"],"sourceHashes":{"sample.dat":"a".repeat(64)},
        "profile":{"version":2,"text_offset":3600,"key":"EAGLS_SYSTEM"},
        "fingerprint":"b".repeat(64),"unitCount":2,"nextAction":"Reuse the component parser; repair encoding.",
        "reuseCall":{"tool":"run_engine_component","arguments":{"component":"eagls-script"}},
        "error":"UnicodeEncodeError: cp932 cannot encode the translation","samples":[{"path":"text/1","kind":"dialogue","text":"本文"}]});
    let mut state = Session::default();
    state.extra.insert("builtinTrials".into(), json!([trial]));
    let summary = builtin_trial_summaries(&state).remove(0);
    for field in [
        "format",
        "status",
        "stage",
        "parseStatus",
        "roundtripStatus",
        "translationStatus",
        "runtimeStatus",
        "directory",
        "files",
        "sourceHashes",
        "profile",
        "fingerprint",
        "unitCount",
        "nextAction",
        "reuseCall",
        "error",
        "samples",
    ] {
        assert_eq!(summary[field], trial[field], "{field}");
    }
    assert_eq!(summary["diagnostic"]["errorType"], "UnicodeEncodeError");
    assert_eq!(summary["truncated"], true);
    assert_eq!(summary["readBack"]["jsonPointer"], "/builtinTrials/0");
    assert!(summary.to_string().chars().count() < 2000);
    let context = builtin_context(&state, &BTreeSet::new()).unwrap();
    assert!(context.contains("text_offset"));
    assert!(context.contains("仅适用于列出的样本及哈希"));
    assert!(!context.contains("tracetrace"));
}

#[test]
fn sample_summary_keeps_the_parser_cause_and_its_resource_location() {
    let trial = json!({"format":"Majiro","stage":"parse","diagnostic":{
        "errorType":"ScriptException","resourcePath":"console.mjo",
        "inner":{"errorType":"System.InvalidOperationException","message":"Stack empty.","offset":17,
                 "stackTrace":"   at System.Collections.Generic.Stack.Pop() + 0x70\n   at VNTextPatch.Shared.Scripts.Majiro.MajiroScript.ReadSyscall(Int32) + 0x142"}}});
    let mut state = Session::default();
    state.extra.insert("builtinTrials".into(), json!([trial]));
    let summary = builtin_trial_summaries(&state).remove(0);
    assert_eq!(
        summary["diagnostic"],
        json!({
            "errorType":"System.InvalidOperationException","message":"Stack empty.",
            "method":"VNTextPatch.Shared.Scripts.Majiro.MajiroScript.ReadSyscall",
            "resourcePath":"console.mjo","offset":17
        })
    );
    assert_eq!(summary["readBack"]["jsonPointer"], "/builtinTrials/0");
}

#[test]
fn sample_summary_keeps_escaped_paths_and_pairs_offsets_with_their_resource() {
    let trial = json!({"format":"Majiro","diagnostic":{
        "resourcePath":"outer.arc","offset":33,
        "inner":{"resourcePath":"dir\\sub\\".repeat(20),"errorType":"ParseError",
                 "message":"\u{0001}".repeat(200),"stackTrace":"   at long.unknown.method() + 0xff"}}});
    let mut state = Session::default();
    state.extra.insert("builtinTrials".into(), json!([trial]));
    let summary = builtin_trial_summaries(&state).remove(0);
    let diagnostic = &summary["diagnostic"];
    assert!(
        diagnostic["resourcePath"]
            .as_str()
            .unwrap()
            .starts_with("dir\\sub\\")
    );
    assert!(diagnostic["message"].as_str().unwrap().ends_with('…'));
    assert_eq!(diagnostic["errorType"], "ParseError");
    assert!(diagnostic.get("offset").is_none());
    assert!(diagnostic.get("method").is_none());
    assert!(diagnostic.to_string().chars().count() <= 512);
}

#[test]
fn sample_summary_has_a_fixed_bound_and_omits_incomplete_parameters() {
    let oversized = "x".repeat(20_000);
    let trial = json!({"format":"eagls-script","status":"failed","stage":"translation-readback",
        "parseStatus":"passed","roundtripStatus":"passed","translationStatus":"failed",
        "profile":{"key":oversized},"directory":oversized,"files":[oversized],"sourceHashes":{"sample":oversized},
        "diagnostic":{"details":oversized,"errorType":"UnicodeEncodeError"},"issues":[oversized],"error":oversized,
        "reuseCall":{"tool":"copy_adapter","arguments":{"id":oversized}},"nextAction":oversized,"samples":[oversized]});
    let mut state = Session::default();
    state
        .extra
        .insert("builtinTrials".into(), json!(vec![trial; 6]));
    let summaries = builtin_trial_summaries(&state);
    assert_eq!(summaries.len(), 3);
    for (index, summary) in summaries.iter().enumerate() {
        assert!(summary.to_string().chars().count() <= TRIAL_SUMMARY_CHARACTERS);
        assert_eq!(summary["truncated"], true);
        assert!(summary.get("profile").is_none());
        assert!(summary.get("sourceHashes").is_none());
        assert_eq!(
            summary["readBack"]["jsonPointer"],
            format!("/builtinTrials/{}", 5 - index)
        );
        assert_eq!(summary["diagnostic"]["errorType"], "UnicodeEncodeError");
    }
    assert_eq!(summaries, builtin_trial_summaries(&state));
}

#[test]
fn gdiplus_guidance_requires_rendering_imports_and_keeps_observed_evidence() {
    let mut result = json!({"imports":[
        {"library":"GDI32.dll","name":"CreateFontIndirectW"},
        {"library":"gdiplus.dll","name":"GdiplusStartup"}
    ]});
    annotate_font_imports(&mut result);
    assert!(result.get("fontRendering").is_none());

    result["imports"][1] =
        json!({"library":"GDIPLUS.DLL","name":"GdipCreateFontFromDC","iatRva":42});
    let imports = result["imports"].clone();
    annotate_font_imports(&mut result);
    assert_eq!(result["imports"], imports);
    assert_eq!(
        result["fontRendering"]["observedImports"],
        json!(["GdipCreateFontFromDC"])
    );
    assert_eq!(result["fontRendering"]["renderer"], "GDI+");
}

#[test]
fn gdi_text_guidance_triggers_on_ansi_text_draw_imports_only() {
    let mut result = json!({"imports":[
        {"library":"GDI32.dll","name":"CreateFontIndirectA"},
        {"library":"GDI32.dll","name":"SelectObject"}
    ]});
    annotate_font_imports(&mut result);
    assert!(result.get("gdiTextRendering").is_none());

    result["imports"].as_array_mut().unwrap().push(json!({
        "library":"GDI32.dll",
        "name":"TextOutA",
        "iatRva":100
    }));
    result["imports"].as_array_mut().unwrap().push(json!({
        "library":"GDI32.dll",
        "name":"GetGlyphOutlineA",
        "iatRva":104
    }));
    annotate_font_imports(&mut result);
    assert_eq!(result["gdiTextRendering"]["renderer"], "GDI");
    assert_eq!(
        result["gdiTextRendering"]["observedImports"],
        json!(["TextOutA", "GetGlyphOutlineA"])
    );
    assert!(
        result["gdiTextRendering"]["runtime"]
            .as_str()
            .unwrap()
            .contains("gdi-text-bridge")
    );
}

#[test]
fn pe_import_annotation_adds_hex_addresses_and_conditional_dynamic_loading_clue() {
    let mut result = json!({
        "imageBase": 4194304,
        "imports": [
            {
                "library": "KERNEL32.dll",
                "name": "VirtualAlloc",
                "iatRva": 2883848,
                "candidateReferenceCount": 1,
                "candidateReferences": [{"rva": 239801, "fileOffset": 236729}]
            },
            {
                "library": "KERNEL32.dll",
                "name": "LoadLibraryA",
                "iatRva": 2883852,
                "candidateReferenceCount": 1,
                "candidateReferences": [{"rva": 239478, "fileOffset": 236406}]
            }
        ]
    });
    annotate_pe_imports(&mut result);
    assert_eq!(result["imageBaseHex"], "0x400000");
    assert_eq!(result["imports"][0]["iatRvaHex"], "0x2c0108");
    assert_eq!(result["imports"][0]["iatVaHex"], "0x6c0108");
    assert_eq!(
        result["imports"][0]["candidateReferences"][0]["rvaHex"],
        "0x3a8b9"
    );
    assert_eq!(
        result["imports"][0]["candidateReferences"][0]["vaHex"],
        "0x43a8b9"
    );
    assert_eq!(
        result["dynamicLoading"]["observedImports"],
        json!(["VirtualAlloc", "LoadLibraryA"])
    );

    let mut ordinary = json!({
        "imageBase": 4194304,
        "imports": [{"library": "KERNEL32.dll", "name": "CreateFileW", "iatRva": 16}]
    });
    annotate_pe_imports(&mut ordinary);
    assert_eq!(ordinary["imports"][0]["iatVaHex"], "0x400010");
    assert!(ordinary.get("dynamicLoading").is_none());
}

#[test]
fn generic_files_do_not_inject_unrelated_engine_candidates() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("data.dat"), b"unidentified data").unwrap();
    fs::write(
        directory.path().join("script.bin"),
        b"AINI AliceSoft format",
    )
    .unwrap();
    fs::write(directory.path().join("message.txt"), "表示される日本語").unwrap();
    let report = inspect_builtin_discovery(directory.path(), &CancellationToken::new()).unwrap();
    assert_eq!(report["candidates"], json!([]));
    assert_eq!(report["filesScanned"], 3);
    assert_eq!(report["partial"], false);
}

#[test]
fn automatic_samples_ignore_documentation_and_refresh_older_candidate_reports() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("ReAdMe.TxT"), b"YSTBpayload").unwrap();
    fs::write(directory.path().join("LICENSE"), b"YSTBpayload").unwrap();
    let token = CancellationToken::new();
    let mut state = Session::default();
    state.extra.insert(
        "builtinDiscovery".into(),
        json!({"revision":25,"candidates":[{"format":"Yuris","sampleFiles":["ReAdMe.TxT"]}]}),
    );
    assert!(ensure_builtin_discovery(directory.path(), &mut state, &token).unwrap());
    assert_eq!(state.extra["builtinDiscovery"]["candidates"], json!([]));
    assert_eq!(state.extra["builtinDiscovery"]["filesScanned"], 2);
    fs::write(directory.path().join("story.txt"), b"YSTBpayload").unwrap();
    let report = inspect_builtin_discovery(directory.path(), &token).unwrap();
    assert_eq!(report["candidates"][0]["sampleFiles"], json!(["story.txt"]));
    let explicit = inspect_builtin_samples(
        directory.path(),
        &["ReAdMe.TxT".into()],
        &crate::adaptation::AdaptationInputs::default(),
        &token,
    )
    .unwrap();
    assert_eq!(
        explicit["candidates"][0]["sampleFiles"],
        json!(["ReAdMe.TxT"])
    );
}

#[test]
fn signatures_distinguish_arcgameengine_and_reference_only_bsscript() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(
        directory.path().join("message.dat"),
        b"BSScript Rev.6\0payload",
    )
    .unwrap();
    fs::write(directory.path().join("script.bin"), b"SYS4payload").unwrap();
    fs::write(directory.path().join("game.pak"), b"NEKOPACK4Apayload").unwrap();
    let report = inspect_builtin_discovery(directory.path(), &CancellationToken::new()).unwrap();
    let candidates = report["candidates"].as_array().unwrap();
    assert_eq!(
        candidates
            .iter()
            .map(|item| item["format"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["BSScriptRev6", "NekoSDK", "Age"]
    );
    assert_eq!(candidates[0]["adapterId"], "reference.bsscript-rev6");
    assert_eq!(candidates[2]["evidenceKind"], "script-signature");
    assert!(
        candidates[2]["evidence"][0]
            .as_str()
            .unwrap()
            .contains("不是 System4 AIN")
    );
}

#[test]
fn eagls_pairs_are_scoped_to_one_directory_and_remain_unverified_candidates() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("Script")).unwrap();
    fs::create_dir_all(root.path().join("Other")).unwrap();
    fs::write(root.path().join("Script/SCPACK.IDX"), b"unverified index").unwrap();
    fs::write(root.path().join("Other/SCPACK.PAK"), b"unrelated archive").unwrap();
    let token = CancellationToken::new();
    let report = inspect_builtin_discovery(root.path(), &token).unwrap();
    assert!(
        !report["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|candidate| candidate["format"] == "Eagls")
    );
    fs::write(root.path().join("Script/SCPACK.PAK"), b"unverified archive").unwrap();
    let report = inspect_builtin_discovery(root.path(), &token).unwrap();
    let candidate = &report["candidates"][0];
    assert_eq!(candidate["format"], "Eagls");
    assert_eq!(candidate["evidenceKind"], "container-pair");
    assert_eq!(candidate["scriptComponent"], "eagls-script");
    assert_eq!(
        candidate["archivePairs"],
        json!([{"index":"Script/SCPACK.IDX","archive":"Script/SCPACK.PAK"}])
    );
    assert!(candidate["sampleFiles"].is_null());
}

#[test]
fn round_robin_samples_find_other_formats_among_many_scripts() {
    let directory = tempfile::tempdir().unwrap();
    for index in 0..130 {
        fs::write(
            directory.path().join(format!("{index:03}.ks")),
            b"plain script",
        )
        .unwrap();
    }
    fs::write(
        directory.path().join("last.pak"),
        b"BSScript Rev.6\0payload",
    )
    .unwrap();
    let report = inspect_builtin_discovery(directory.path(), &CancellationToken::new()).unwrap();
    assert_eq!(report["partial"], true);
    assert_eq!(report["candidates"][0]["format"], "BSScriptRev6");
    assert_eq!(report["candidates"][1]["format"], "KirikiriKs");
    assert!(
        report["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning.as_str().unwrap().contains("128"))
    );
}

#[test]
fn same_revision_resumes_saved_discovery_until_explicit_refresh() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("script.rpy"), b"label start:\n").unwrap();
    let mut state = Session::default();
    let cancellation = CancellationToken::new();
    assert!(ensure_builtin_discovery(directory.path(), &mut state, &cancellation).unwrap());
    let saved = state.extra["builtinDiscovery"].clone();
    fs::write(directory.path().join("new.ws2"), b"resource").unwrap();
    assert!(!ensure_builtin_discovery(directory.path(), &mut state, &cancellation).unwrap());
    assert_eq!(state.extra["builtinDiscovery"], saved);
    let refreshed = inspect_builtin_discovery(directory.path(), &cancellation).unwrap();
    assert!(
        refreshed["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|candidate| candidate["format"] == "AdvHd")
    );
}

#[test]
fn knowledge_family_rules_expand_format_aliases_without_prefix_collisions() {
    let age = json!({"family":{"kind":"engine","key":"arcgameengine","name":"ArcGameEngine / BIN"},"aliases":[]});
    assert_eq!(knowledge_match_score(&age, &["Age".into()]), 2);
    let kirikiri = json!({"family":{"kind":"engine","key":"kirikiri-hxv4","name":"Kirikiri / Hxv4"},"aliases":[]});
    assert_eq!(knowledge_match_score(&kirikiri, &["KirikiriKs".into()]), 1);
    let unrelated = json!({"family":{"kind":"engine","key":"kirikirifake","name":"Another engine"},"aliases":[]});
    assert_eq!(knowledge_match_score(&unrelated, &["KirikiriKs".into()]), 0);
    assert_eq!(
        engine_root("engine.vntextpatch-kirikiritjs").as_deref(),
        Some("kirikiri")
    );
    assert_eq!(engine_root("template.loose-kirikiri-ks"), None);
}

#[test]
fn knowledge_keys_come_from_saved_candidates_and_verified_package() {
    let mut state: Session =
        Session::from_snapshot(json!({"family":{"key":"unverified-family"}})).unwrap();
    state.extra.insert("builtinDiscovery".into(),json!({"candidates":[{"format":"KirikiriKs","adapterId":"engine.vntextpatch-kirikiri-ks","name":"Kirikiri / KS"}]}));
    state.verified_package =
        Some(json!({"family":{"kind":"engine","key":"verified","name":"Verified"}}));
    let keys = knowledge_candidates(&state);
    assert!(keys.contains(&"KirikiriKs".into()));
    assert!(keys.contains(&"engine.verified".into()));
    assert!(!keys.contains(&"unverified-family".into()));
}

#[test]
fn builtin_context_filters_disabled_families_and_keeps_recent_trial_evidence() {
    let mut state = Session::default();
    state.extra.insert("builtinDiscovery".into(),json!({"revision":6,"candidates":[{"format":"KirikiriKs","adapterId":"engine.vntextpatch-kirikiri-ks"},{"format":"Age","adapterId":"engine.vntextpatch-age"}]}));
    state.extra.insert("builtinTrials".into(),json!((0..4).map(|index|json!({"format":"Age","status":"passed","directory":format!("resources/{index}"),"privateDetail":"omit"})).collect::<Vec<_>>()));
    let context =
        builtin_context(&state, &BTreeSet::from(["engine.vntextpatch-age".into()])).unwrap();
    assert!(!context.contains("engine.vntextpatch-age"));
    assert!(!context.contains("resources/0"));
    assert!(context.contains("resources/3"));
    assert!(context.contains("仅修复未通过的阶段"));
    assert!(context.contains(crate::adaptation_assets::builtin_summary("KirikiriKs").unwrap()));
    assert!(!context.contains("privateDetail"));
    assert!(
        builtin_guidance(
            &state,
            &BTreeSet::from(["engine.vntextpatch-kirikiri-ks".into()])
        )
        .is_empty()
    );
}

#[test]
fn catalog_keeps_companion_files_and_cancellation_is_observed() {
    let catalog = builtin_catalog();
    assert_eq!(catalog.len(), 29);
    assert_eq!(
        catalog
            .iter()
            .find(|format| format["format"] == "Softpal")
            .unwrap()["companions"],
        json!(["TEXT.DAT", "POINT.DAT"])
    );
    let cancellation = CancellationToken::new();
    cancellation.cancel();
    assert!(matches!(
        inspect_builtin_discovery(Path::new("unused"), &cancellation),
        Err(EngineError::Cancelled)
    ));
}
