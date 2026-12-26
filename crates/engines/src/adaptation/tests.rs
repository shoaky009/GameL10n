use super::*;
use super::{
    builtins::describe_engine_components,
    catalog::copy_knowledge_sources,
    dispatch::{filter_tools, tool_definitions, validate_batch, validate_tool_arguments},
    publication::apply_coverage,
    readback::{read_session_history, readable_message, safe_call_id},
    workspace::register_python,
};
use crate::service::ENGINE_REFERENCE_PIN;

fn preview(content: &str, maximum: usize, success: bool) -> String {
    if content.chars().count() <= maximum {
        content.into()
    } else {
        let tail: String = content
            .chars()
            .rev()
            .take(512)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        json!({
            "success":success,
            "truncated":true,
            "originalCharacters":content.chars().count(),
            "preview":content.chars().take(maximum.saturating_sub(1536)).collect::<String>(),
            "tail":tail,
            "readBack":"read_tool_result(toolCallId,offset,length,query) retrieves the retained original without rerunning the operation."
        }).to_string()
    }
}

fn replay(state: &Session) -> Vec<Value> {
    let replay = history::for_request(&state.messages[state.history_start..]);
    let mut messages = Vec::new();
    history::append_to_request(&mut messages, replay.messages);
    messages
}

fn historical_reference(kind: Option<&str>) -> Value {
    let mut pin = json!({"revision":"0".repeat(40),"librarySha256":"1".repeat(64)});
    if let Some(kind) = kind {
        pin["kind"] = json!(kind);
    }
    pin
}

#[tokio::test]
async fn resumed_probe_and_binding_use_installed_galtransl_without_old_archive() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path());
    if !service.tools.python().is_file() {
        return;
    }
    let old = historical_reference(None);
    let current = service.current_reference().unwrap();
    let cancel = CancellationToken::new();
    state.extra.insert("engineReference".into(), old.clone());
    let pin = service
        .bind_reference(&workspace, &mut state, None, false, &cancel)
        .unwrap();
    assert_eq!(pin["dependency"]["reference"], current);
    let pin_path = workspace.join(workspace_file(ENGINE_REFERENCE_PIN));
    let mut receipt = pin["dependency"].clone();
    receipt["reference"] = old.clone();
    write_json(&pin_path, &receipt).unwrap();
    let page = tools::query_engine_reference(
        &service,
        &workspace,
        &mut state,
        "inspect_engine_reference",
        &json!({"engine":"artemis","length":32}),
        &cancel,
    )
    .await
    .unwrap();
    assert_eq!(page["revision"], current["revision"]);
    let result = tools::run_engine_python(&service, &request, &workspace, &mut state,
        &json!({"script":"work/version.py","content":"from python.archives import pfs\nprint(pfs.__file__)"}), &cancel).await.unwrap();
    assert_eq!(result["success"], true, "{result}");
    assert_eq!(result["revision"], current["revision"]);
    assert_eq!(state.extra["engineReference"], current);
    assert_eq!(read_json::<Value>(&pin_path).unwrap(), receipt);
}

#[tokio::test]
async fn reference_upgrade_preserves_draft_and_requires_reverification() {
    let root = tempfile::tempdir().unwrap();
    let (service, _, workspace, mut state) = fixture(root.path());
    let old = historical_reference(None);
    let current = service.current_reference().unwrap();
    let original_pin = json!({"reference":old,"pythonVersion":"3.14.10","pythonSha256":"fixture","nativePinRequired":true});
    let pin_path = workspace.join(workspace_file(ENGINE_REFERENCE_PIN));
    write_json(&pin_path, &original_pin).unwrap();
    let source_path = workspace.join("src/adapter.py");
    let source = fs::read(&source_path).unwrap();
    state.notes = "existing evidence".into();
    state.total_turns = 9;
    state.usage.input_tokens = 120;
    state.extra.insert("engineReference".into(), old.clone());
    state.verified_fingerprint = Some("previous verification".into());
    state.workflow.verification_args = Some(json!({"key":"fixture"}));
    state
        .messages
        .push(json!({"role":"user","content":"previous instruction"}));
    let session = workspace.join("session.json");
    save_session(&session, &mut state).await.unwrap();

    assert!(
        service
            .refresh_workspace_reference(&workspace, &session, &mut state)
            .await
            .unwrap()
    );
    let restored = load_session(&session).unwrap();
    let mut expected = original_pin;
    expected["reference"] = current.clone();
    assert_eq!(read_json::<Value>(&pin_path).unwrap(), expected);
    assert_eq!(restored.extra["engineReference"], current);
    assert_eq!(fs::read(source_path).unwrap(), source);
    assert_eq!(restored.notes, "existing evidence");
    assert_eq!(restored.total_turns, 9);
    assert_eq!(restored.usage.input_tokens, 120);
    assert_eq!(restored.messages[0]["content"], "previous instruction");
    assert!(restored.workflow.needs_verification);
    assert!(restored.verified_fingerprint.is_none());
    assert!(
        !service
            .refresh_workspace_reference(&workspace, &session, &mut state)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn reference_refresh_leaves_current_and_custom_protocol_helpers_untouched() {
    let root = tempfile::tempdir().unwrap();
    let (service, _, workspace, mut state) = fixture(root.path());
    let path = workspace.join(workspace_file(components::HOST_HELPER_PATH));
    let session = workspace.join("session.json");
    state.verified_fingerprint = Some("checked".into());
    for bytes in [components::HOST_HELPER, b"# local changes"] {
        fs::write(&path, bytes).unwrap();
        assert!(
            !service
                .refresh_workspace_reference(&workspace, &session, &mut state)
                .await
                .unwrap()
        );
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(state.verified_fingerprint.as_deref(), Some("checked"));
    }
}

#[tokio::test]
async fn reference_upgrade_updates_both_siglus_runtime_and_catalog() {
    let root = tempfile::tempdir().unwrap();
    let (service, _, workspace, mut state) = fixture(root.path());
    let pin_path = workspace.join(workspace_file(ENGINE_REFERENCE_PIN));
    write_json(
        &pin_path,
        &json!({"reference":historical_reference(Some("siglus"))}),
    )
    .unwrap();
    state
        .extra
        .insert("engineReference".into(), historical_reference(None));
    let session = workspace.join("session.json");
    assert!(
        service
            .refresh_workspace_reference(&workspace, &session, &mut state)
            .await
            .unwrap()
    );
    assert_eq!(
        read_json::<Value>(&pin_path).unwrap()["reference"],
        service
            .current_reference_for_kind(ReferenceKind::of(&json!({"kind":"siglus"})).unwrap())
            .unwrap()
    );
    assert_eq!(
        state.extra["engineReference"],
        service.current_reference().unwrap()
    );
    assert!(
        !service
            .refresh_workspace_reference(&workspace, &session, &mut state)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn siglus_reference_aliases_return_the_builtin_adapter_description() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path());
    let cancel = CancellationToken::new();
    let description = crate::adaptation_assets::inspect_builtin(
        &service,
        &request,
        &state,
        &json!({"format":"Siglus"}),
        &cancel,
    )
    .await
    .unwrap();
    assert_eq!(description["id"], "engine.siglus");
    for format in ["siglus", "engine.siglus"] {
        let alias = crate::adaptation_assets::inspect_builtin(
            &service,
            &request,
            &state,
            &json!({"format":format}),
            &cancel,
        )
        .await
        .unwrap();
        assert_eq!(alias, description);
    }
    for query in ["", "Siglus", "FKDS", "scene.pck"] {
        let listed = service
            .adapter_list(&request, &mut state, &json!({"query":query}), &cancel)
            .unwrap();
        assert_eq!(listed["siglus"], description);
    }
    let omitted = service
        .clone()
        .with_disabled_families(["engine.siglus".into()])
        .adapter_list(&request, &mut state, &json!({"query":"Siglus"}), &cancel)
        .unwrap();
    assert!(omitted["siglus"].is_null());
    let search = async |state: &mut Session, query: &str| {
        tools::query_engine_reference(
            &service,
            &workspace,
            state,
            "search_engine_references",
            &json!({"query":query}),
            &cancel,
        )
        .await
        .unwrap()
    };
    service
        .resolve_catalog(service.current_reference().unwrap())
        .unwrap();
    let scene = search(&mut state, "Scene-Pck").await;
    let registrations = scene["registrations"].as_array().unwrap();
    assert!(!registrations.is_empty());
    assert!(
        registrations
            .iter()
            .all(|row| row["status"] == "upstream_release_table")
    );
    for query in ["Scene²Pck", "Scene𐐀Pck"] {
        let alias = search(&mut state, query).await;
        assert_eq!(alias["status"], "bundled");
        assert_eq!(alias["registrations"], scene["registrations"]);
        assert_eq!(alias["totalRegistrations"], scene["totalRegistrations"]);
    }
    // Bundled searches work even when a recorded catalog is unavailable.
    state.extra.insert("engineReference".into(), json!({}));
    for query in ["Siglus", "SiglusEngine", "Scene.pck", "Siglus²", "Siglus𐐀"] {
        let result = search(&mut state, query).await;
        assert_eq!(result["status"], "bundled");
        assert_eq!(result["capability"], description);
    }
}

#[tokio::test]
async fn registered_siglus_copy_binds_runtime_and_registers_release_files() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path());
    if !service.tools.python().is_file() {
        return;
    }
    fs::remove_file(workspace.join("src/adapter.py")).unwrap();
    state.release_files.clear();
    let args = json!({"id":"engine.siglus","version":"1.0.0"});
    let cancellation = CancellationToken::new();
    let result = service
        .copy_adapter(&request, &workspace, &mut state, &args, &cancellation)
        .await
        .unwrap();
    assert_eq!(result["id"], "engine.siglus");
    let pin: Value = read_json(&workspace.join("src/tools/engine-reference.json")).unwrap();
    assert_eq!(pin["reference"]["kind"], "siglus");
    for (path, role) in [
        ("src/adapter.py", "source"),
        ("tools/adapter.py", "runtime"),
        ("tools/siglus-rules.json", "runtime"),
        ("tools/engine-reference.json", "runtime"),
    ] {
        assert!(workspace.join(workspace_file(path)).is_file(), "{path}");
        assert!(
            state
                .release_files
                .iter()
                .any(|file| file.path == path && file.role == role),
            "{path}"
        );
    }
    let repeat = service
        .copy_adapter(&request, &workspace, &mut state, &args, &cancellation)
        .await
        .unwrap();
    assert_eq!(result, repeat);
}

#[tokio::test]
async fn siglus_probes_preserve_the_sessions_galtransl_catalog() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path());
    if !service.tools.python().is_file() {
        return;
    }
    let old = historical_reference(Some("siglus"));
    let catalog = service.current_reference().unwrap();
    let current = catalog.clone();
    let siglus = service
        .current_reference_for_kind(ReferenceKind::of(&json!({"kind":"siglus"})).unwrap())
        .unwrap();
    let cancel = CancellationToken::new();
    service
        .bind_reference(&workspace, &mut state, Some(old.clone()), false, &cancel)
        .unwrap();
    // A historical Siglus-only session has no recorded GalTransl revision.
    state.extra.insert("engineReference".into(), old.clone());
    assert_eq!(
        service.adaptation_reference(&workspace, &state).unwrap(),
        current
    );
    state
        .extra
        .insert("engineReference".into(), catalog.clone());
    let failed = tools::run_engine_python(
        &service,
        &request,
        &workspace,
        &mut state,
        &json!({"script":"work/fail.py","content":"raise ValueError('bad sample')"}),
        &cancel,
    )
    .await
    .unwrap();
    assert_eq!(failed["success"], false);
    assert_eq!(state.extra["engineReference"], catalog);
    let probe = json!({"script":"work/version.py","content":"import siglus_ssu\nprint(siglus_ssu.__file__)"});
    let result =
        tools::run_engine_python(&service, &request, &workspace, &mut state, &probe, &cancel)
            .await
            .unwrap();
    assert_eq!(result["success"], true, "{result}");
    assert!(
        result["stdout"]
            .as_str()
            .unwrap()
            .contains(siglus["revision"].as_str().unwrap())
    );
    assert_eq!(result["revision"], siglus["revision"]);
    assert_eq!(state.extra["engineReference"], catalog);
    let page = tools::query_engine_reference(
        &service,
        &workspace,
        &mut state,
        "inspect_engine_reference",
        &json!({"engine":"artemis","length":32}),
        &cancel,
    )
    .await
    .unwrap();
    assert_eq!(page["revision"], catalog["revision"]);
}

#[test]
fn invalid_dependency_receipt_cannot_be_used_as_current_reference() {
    let root = tempfile::tempdir().unwrap();
    let (service, _, workspace, mut state) = fixture(root.path());
    let path = workspace.join(workspace_file(ENGINE_REFERENCE_PIN));
    for invalid in [
        json!({}),
        json!({"reference":{"kind":"unknown","revision":"0".repeat(40),"librarySha256":"1".repeat(64)}}),
        json!({"reference":{"revision":"bad","librarySha256":"1".repeat(64)}}),
    ] {
        write_json(&path, &invalid).unwrap();
        assert!(
            service
                .bind_reference(
                    &workspace,
                    &mut state,
                    None,
                    false,
                    &CancellationToken::new()
                )
                .is_err()
        );
        assert!(service.adaptation_reference(&workspace, &state).is_err());
    }
}

fn cache_reference(
    service: &EngineService,
    url: &str,
    content: &[u8],
    media_type: &str,
) -> chrono::DateTime<chrono::Utc> {
    let directory = service.shared_directory.join("downloads").join(
        crate::research::public_download_cache_key(
            &reqwest::Url::parse(url).expect("reference URL"),
        ),
    );
    fs::create_dir_all(&directory).expect("cache");
    let sha256 = gamel10n_translation::files::hash_bytes(content);
    fs::write(directory.join(format!("{sha256}.bin")), content).expect("cached content");
    let retrieved_at = chrono::Utc::now() - chrono::Duration::hours(1);
    let receipt = crate::research::DownloadReceipt {
        url: url.into(),
        sha256,
        bytes: content.len() as u64,
        retrieved_at,
        media_type: Some(media_type.into()),
    };
    write_json(&directory.join("source.json"), &receipt).expect("receipt");
    retrieved_at
}

#[tokio::test]
async fn fetch_url_preserves_utf16_paging_search_and_upstream_metadata() {
    let root = tempfile::tempdir().expect("fixture");
    let (service, _, _, _) = fixture(root.path());
    let cancellation = CancellationToken::new();
    let url = "https://example.com/reference.txt";
    let retrieved = cache_reference(&service, url, "A😀B".as_bytes(), "text/plain");
    let page = service
        .fetch_url(&json!({"url":url,"offset":3,"length":1}), &cancellation)
        .await
        .expect("UTF16 page");
    assert_eq!(page["content"], "B");
    assert_eq!(page["totalCharacters"], 4);
    assert_eq!(page["retrievedAt"], json!(retrieved));
    assert_eq!(page["contentSha256"], hash_text("A😀B"));
    assert_eq!(page["reused"], true);
    for args in [
        json!({"offset":5}),
        json!({"length":24001}),
        json!({"query":"x".repeat(257)}),
        json!({"query":"long","length":3}),
    ] {
        let mut args = args;
        args["url"] = json!(url);
        assert!(service.fetch_url(&args, &cancellation).await.is_err());
    }
    cache_reference(&service, url, "a".repeat(30000).as_bytes(), "text/plain");
    let default_page = service
        .fetch_url(&json!({"url":url}), &cancellation)
        .await
        .expect("default page");
    assert_eq!(default_page["nextOffset"], 12000);
    let maximum_page = service
        .fetch_url(&json!({"url":url,"length":24000}), &cancellation)
        .await
        .expect("maximum page");
    assert_eq!(maximum_page["nextOffset"], 24000);
    let content = format!("😀{}", format!("Needle{}", "x".repeat(1000)).repeat(10));
    cache_reference(&service, url, content.as_bytes(), "text/plain");
    let matches = service
        .fetch_url(&json!({"url":url,"query":"needle"}), &cancellation)
        .await
        .expect("matches");
    assert_eq!(matches["matches"].as_array().expect("matches").len(), 8);
    assert_eq!(matches["matches"][0]["matchOffset"], 2);
    assert_eq!(matches["more"], true);
    let total: usize = matches["matches"]
        .as_array()
        .expect("matches")
        .iter()
        .map(|item| {
            item["content"]
                .as_str()
                .expect("excerpt")
                .encode_utf16()
                .count()
        })
        .sum();
    assert!(total <= 12000);
    let github = "https://api.github.com/repos/example/repo/git/trees/main";
    cache_reference(
        &service,
        github,
        br#"{"truncated":true,"tree":[]}"#,
        "application/json",
    );
    let page = service
        .fetch_url(&json!({"url":github}), &cancellation)
        .await
        .expect("GitHub page");
    assert_eq!(page["upstreamTruncated"], true);
    cache_reference(&service, github, b"invalid JSON", "application/json");
    assert!(
        service
            .fetch_url(&json!({"url":github}), &cancellation)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn fetch_url_tree_filters_paths_before_paging_and_returns_fixed_object_urls() {
    let root = tempfile::tempdir().expect("fixture");
    let (service, _, _, _) = fixture(root.path());
    let url = "https://api.github.com/repos/example/repo/git/trees/feature/source?recursive=1";
    let blob_sha = "a".repeat(40);
    let subtree_sha = "b".repeat(40);
    let tree = json!({"sha":"c".repeat(40),"truncated":false,"tree":[
        {"path":"other.txt","type":"blob","size":5,"sha":blob_sha,"description":"Yuris"},
        {"path":"src/Yuris.cs","type":"blob","size":12,"sha":blob_sha},
        {"path":"src/YURIS/Reader.cs","type":"blob","size":13,"sha":blob_sha},
        {"path":"src/Yuris","type":"tree","sha":subtree_sha}
    ]});
    let retrieved = cache_reference(
        &service,
        url,
        tree.to_string().as_bytes(),
        "application/json",
    );
    let cancellation = CancellationToken::new();
    let first = service
        .fetch_url(
            &json!({"url":url,"mode":"github_tree","query":"yuris","length":1}),
            &cancellation,
        )
        .await
        .expect("first matching path");
    assert_eq!(
        first["entries"],
        json!([{"path":"src/Yuris.cs","type":"blob","size":12,"rawUrl":format!("https://api.github.com/repos/example/repo/git/blobs/{blob_sha}")}])
    );
    assert_eq!(first["paginationUnit"], "entries");
    assert_eq!(first["matchedEntries"], 3);
    assert_eq!(first["totalEntries"], 4);
    assert_eq!(first["nextOffset"], 1);
    assert_eq!(first["more"], true);
    assert_eq!(first["retrievedAt"], json!(retrieved));
    assert_eq!(first["reused"], true);
    let last = service
        .fetch_url(
            &json!({"url":url,"mode":"github_tree","query":"yuris","offset":1,"length":2}),
            &cancellation,
        )
        .await
        .expect("last matching paths");
    assert_eq!(last["entries"][0]["path"], "src/YURIS/Reader.cs");
    assert_eq!(
        last["entries"][1]["treeUrl"],
        format!("https://api.github.com/repos/example/repo/git/trees/{subtree_sha}")
    );
    assert_eq!(last["nextOffset"], 3);
    assert_eq!(last["more"], false);
    assert_eq!(last["complete"], true);

    let raw_url = first["entries"][0]["rawUrl"].as_str().expect("raw URL");
    cache_reference(&service, raw_url, b"// raw source, not JSON", "text/plain");
    let source = service
        .fetch_url(&json!({"url":raw_url}), &cancellation)
        .await
        .expect("raw blob");
    assert_eq!(source["content"], "// raw source, not JSON");
    assert_eq!(source["upstreamTruncated"], false);
}

#[tokio::test]
async fn fetch_url_tree_keeps_upstream_truncation_on_empty_last_page_and_rejects_wrong_urls() {
    let root = tempfile::tempdir().expect("fixture");
    let (service, _, _, _) = fixture(root.path());
    let url = "https://api.github.com/repos/example/repo/git/trees/main?recursive=1";
    cache_reference(
        &service,
        url,
        br#"{"truncated":true,"tree":[]}"#,
        "application/json",
    );
    let cancellation = CancellationToken::new();
    let result = service
        .fetch_url(
            &json!({"url":url,"mode":"github_tree","query":"missing"}),
            &cancellation,
        )
        .await
        .expect("truncated tree");
    assert_eq!(result["entries"], json!([]));
    assert_eq!(result["more"], false);
    assert_eq!(result["upstreamTruncated"], true);
    assert_eq!(result["complete"], false);
    assert!(
        result["guidance"]
            .as_str()
            .expect("guidance")
            .contains("subtree")
    );
    for wrong_url in [
        "https://example.com/repos/example/repo/git/trees/main",
        "https://api.github.com/repos/example/repo/contents/main",
        "https://api.github.com/repos/example/repo/git/trees/",
    ] {
        let error = service
            .fetch_url(
                &json!({"url":wrong_url,"mode":"github_tree"}),
                &cancellation,
            )
            .await
            .expect_err("tree URL required");
        assert!(error.to_string().contains("github_tree 仅支持"));
    }
}

#[tokio::test]
async fn fetch_url_decodes_html_before_hashing_and_paging() {
    let root = tempfile::tempdir().expect("fixture");
    let (service, _, _, _) = fixture(root.path());
    let url = "https://example.com/reference.html";
    cache_reference(&service, url, "<style>discard</style><p>A&amp;😀 &#x4E2D;</p><script>ignore</script>\n<p>&unknown; &#x110000;</p>".as_bytes(), "text/html");
    let page = service
        .fetch_url(&json!({"url":url}), &CancellationToken::new())
        .await
        .expect("decoded HTML");
    let expected = " A&😀 中 \n &unknown; &#x110000; ";
    assert_eq!(page["content"], expected);
    assert_eq!(page["contentSha256"], hash_text(expected));
    assert_eq!(page["totalCharacters"], expected.encode_utf16().count());
}

#[tokio::test]
async fn editor_tools_normalize_backslashes_and_remove_case_insensitive_release_entries() {
    let root = tempfile::tempdir().expect("fixture");
    let (service, request, workspace, mut state) = fixture(root.path());
    let cancellation = CancellationToken::new();
    state.total_turns = 7;
    service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "write_file",
            &json!({"path":"src\\nested\\file.py","content":"old"}),
            &cancellation,
            None,
        )
        .await
        .expect("write");
    assert!(
        state
            .release_files
            .iter()
            .any(|file| file.path == "src/nested/file.py")
    );
    assert_eq!(state.extra["lastImplementationTurn"], 7);
    service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "replace_text",
            &json!({"path":"src\\NESTED\\FILE.py","oldText":"old","newText":"new"}),
            &cancellation,
            None,
        )
        .await
        .expect("replace");
    assert_eq!(
        fs::read_to_string(workspace.join("src/nested/file.py")).expect("content"),
        "new"
    );
    service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "remove_file",
            &json!({"path":"src\\NESTED\\FILE.py"}),
            &cancellation,
            None,
        )
        .await
        .expect("remove");
    assert!(!workspace.join("src/nested/file.py").exists());
    assert!(
        !state
            .release_files
            .iter()
            .any(|file| file.path.eq_ignore_ascii_case("src/nested/file.py"))
    );
    assert!(write_path(&workspace, "src\\..\\escape.py").is_err());
}

#[tokio::test]
async fn native_upgrade_preserves_the_workspace_and_queues_reverification() {
    let root = tempfile::tempdir().expect("fixture");
    let assets = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let paths = crate::ToolPaths::new(root.path().join("tools"));
    fs::create_dir_all(paths.root.join("python")).expect("runtime dir");
    let native = paths.root.join("vntextpatch");
    fs::create_dir_all(&native).expect("native dir");
    fs::write(paths.vntextpatch(), b"old native").expect("old native");
    fs::write(
        native.join(crate::native_tools::CAPSTONE_LIBRARY),
        b"decoder",
    )
    .expect("decoder");
    write_json(
        &paths.root.join("python/runtime.json"),
        &json!({"archiveSha256":"fixture"}),
    )
    .expect("runtime");
    let revision = "0123456789abcdef0123456789abcdef01234567";
    let library = paths
        .root
        .join("engine-tools/references")
        .join(revision)
        .join("library.zip");
    fs::create_dir_all(library.parent().unwrap()).unwrap();
    fs::write(&library, b"fixture library").unwrap();
    let reference =
        json!({"kind":"siglus","revision":revision,"librarySha256":hash_file(&library).unwrap()});
    write_json(&paths.root.join("engine-tools/siglus.json"), &reference).unwrap();
    let service = EngineService::new(assets, paths);
    let pin = json!({"schemaVersion":2,"runtime":"native","files":{"GameL10n.VnTextPatch.exe":hash_file(&service.tools.vntextpatch()).expect("old hash")}});
    fs::write(service.tools.vntextpatch(), b"new native").expect("upgrade");
    let project = root.path().join("project");
    let workspace = project.join("adaptation/current");
    let pin_path = workspace.join("src/tools/vntextpatch-reference.json");
    write_json(&pin_path, &pin).expect("old workspace pin");
    for relative in [
        "game.json",
        "extraction/native.json",
        "translation-edits.json",
        "translation-edits.jsonl",
    ] {
        let path = project.join(relative);
        fs::create_dir_all(path.parent().expect("parent")).expect("data directory");
        fs::write(path, relative).expect("project data");
    }
    fs::write(workspace.join("src/adapter.py"), b"old source").expect("source");
    let mut state = Session::from(SessionRecord {
        notes: "existing evidence".into(),
        verified_package: Some(json!({"id":"engine.fixture"})),
        verified_fingerprint: Some("old implementation".into()),
        progress_note: json!({"kind":"verified","message":"Previous verification passed"}),
        ..Default::default()
    });
    state
        .extra
        .insert("verificationCache".into(), json!({"passed":true}));
    state.record.extra.insert(
        "lastBreakthrough".into(),
        state.record.progress_note.clone(),
    );
    state.workflow.verification_args = Some(
        json!({"kind":"engine","key":"fixture","name":"Fixture","resourcePatterns":["*.dat"]}),
    );
    let session = workspace.join("session.json");
    assert!(
        service
            .refresh_workspace_native_pin(&workspace, &session, &mut state)
            .await
            .expect("refresh")
    );
    assert_eq!(
        fs::read(workspace.join("src/adapter.py")).expect("preserved source"),
        b"old source"
    );
    let restored = load_session(&session).expect("preserved session");
    assert_eq!(restored.notes, "existing evidence");
    assert_eq!(
        restored.workflow.verification_args,
        state.workflow.verification_args
    );
    assert!(restored.workflow.needs_verification);
    assert!(restored.verified_package.is_none() && restored.verified_fingerprint.is_none());
    assert!(restored.progress_note.is_null());
    assert!(!restored.extra.contains_key("lastBreakthrough"));
    assert!(!restored.extra.contains_key("verificationCache"));
    let (_, mut request, _, _) = fixture(&root.path().join("reuse"));
    let package = published_reuse_fixture(root.path());
    fs::remove_file(package.join("src/text.py")).expect("unused source");
    write_json(&package.join("tools/vntextpatch-reference.json"), &pin).expect("published pin");
    write_json(&package.join("package.json"), &json!({
        "id":"engine.reuse-fixture", "version":"1", "manifestVersion":4, "protocolVersion":1,
        "packageFiles":{
            "src/adapter.py":hash_file(&package.join("src/adapter.py")).expect("entry hash"),
            "tools/vntextpatch-reference.json":hash_file(&package.join("tools/vntextpatch-reference.json")).expect("pin hash")
        }
    })).expect("published manifest");
    request.package_directories.push(package);
    let new_workspace = root.path().join("reuse-workspace");
    let mut copied_state = Session::default();
    service
        .copy_adapter(
            &request,
            &new_workspace,
            &mut copied_state,
            &json!({"id":"engine.reuse-fixture","version":"1"}),
            &CancellationToken::new(),
        )
        .await
        .expect("copy published adapter");
    service
        .bind_reference(
            &new_workspace,
            &mut copied_state,
            Some(reference.clone()),
            false,
            &CancellationToken::new(),
        )
        .expect("prepare copied adapter for verification");
    assert_eq!(
        read_json::<Value>(&new_workspace.join("src/tools/vntextpatch-reference.json")).unwrap(),
        service.create_native_pin().unwrap()
    );
    for relative in [
        "game.json",
        "extraction/native.json",
        "translation-edits.json",
        "translation-edits.jsonl",
    ] {
        assert_eq!(
            fs::read(project.join(relative)).expect("unchanged data"),
            relative.as_bytes()
        );
    }
    service
        .bind_reference(
            &workspace,
            &mut state,
            Some(reference.clone()),
            false,
            &CancellationToken::new(),
        )
        .expect("bind current runtime");
    let new_pin: Value = read_json(&pin_path).expect("new pin");
    assert_ne!(new_pin, pin);
    service
        .resolve_native_tools(&new_pin)
        .expect("supported runtime");
    assert!(
        !service
            .refresh_workspace_native_pin(&workspace, &session, &mut state)
            .await
            .expect("unchanged dependency")
    );
    fs::remove_file(service.tools.vntextpatch()).expect("missing tool");
    assert!(matches!(
        service
            .refresh_workspace_native_pin(&workspace, &session, &mut state)
            .await,
        Err(EngineError::ToolMissing(_))
    ));
    assert_eq!(
        read_json::<Value>(&pin_path).expect("current pin preserved"),
        new_pin
    );
}

#[test]
fn dependency_binding_preflights_every_file_and_preserves_release_selection_on_conflict() {
    let root = tempfile::tempdir().expect("fixture");
    let assets = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let paths = crate::ToolPaths::new(root.path().join("tools"));
    fs::create_dir_all(paths.root.join("python")).expect("runtime dir");
    fs::create_dir_all(paths.vntextpatch().parent().expect("native dir")).expect("native dir");
    write_json(
        &paths.root.join("python/runtime.json"),
        &json!({"archiveSha256":"fixture"}),
    )
    .expect("runtime");
    fs::write(paths.vntextpatch(), b"fixture native bytes").expect("native pin input");
    fs::write(
        paths
            .root
            .join("vntextpatch")
            .join(crate::native_tools::CAPSTONE_LIBRARY),
        b"fixture decoder",
    )
    .expect("native companion");
    let service = EngineService::new(assets, paths);
    let workspace = root.path().join("workspace");
    fs::create_dir_all(workspace.join("src/tools")).expect("workspace");
    let conflicting = workspace.join("src/tools/vntextpatch-reference.json");
    write_json(&conflicting, &json!({"different":true})).expect("conflict");
    let mut state = Session::default();
    let revision = "0123456789abcdef0123456789abcdef01234567";
    let library = service
        .tools
        .root
        .join("engine-tools/references")
        .join(revision)
        .join("library.zip");
    fs::create_dir_all(library.parent().unwrap()).unwrap();
    fs::write(&library, b"fixture library").unwrap();
    let reference =
        json!({"kind":"siglus","revision":revision,"librarySha256":hash_file(&library).unwrap()});
    write_json(
        &service.tools.root.join("engine-tools/siglus.json"),
        &reference,
    )
    .unwrap();
    assert!(
        service
            .bind_reference(
                &workspace,
                &mut state,
                Some(reference.clone()),
                false,
                &CancellationToken::new()
            )
            .is_err()
    );
    assert!(!workspace.join("src/tools/engine-reference.json").exists());
    assert!(!workspace.join("src/tools/gamel10n_host.py").exists());
    assert!(state.release_files.is_empty());
    fs::remove_file(conflicting).expect("clear conflict");
    fs::write(
        workspace.join("src/tools/gamel10n_host.py"),
        "custom bridge",
    )
    .expect("bridge conflict");
    assert!(
        service
            .bind_reference(
                &workspace,
                &mut state,
                Some(reference),
                true,
                &CancellationToken::new()
            )
            .is_err()
    );
    assert!(!workspace.join("src/tools/engine-reference.json").exists());
    assert!(
        !workspace
            .join("src/tools/vntextpatch-reference.json")
            .exists()
    );
    assert!(state.release_files.is_empty());
}
use crate::ToolPaths;

#[test]
fn knowledge_helpers_use_revision_paths_and_check_every_conflict_before_copying() {
    let root = tempfile::tempdir().expect("fixture");
    let files = json!({"a.py":"first","b.py":"second"});
    let revision = "0123456789abcdef";
    let target = root
        .path()
        .join("work/engine-knowledge/engine.fixture.variant/0123456789ab");
    fs::create_dir_all(&target).expect("fixture");
    fs::write(target.join("b.py"), "custom").expect("local source");
    assert!(
        copy_knowledge_sources(
            root.path(),
            "engine.fixture.variant",
            revision,
            files.as_object().expect("sources")
        )
        .is_err()
    );
    assert!(!target.join("a.py").exists());
    assert_eq!(
        fs::read_to_string(target.join("b.py")).expect("source"),
        "custom"
    );
    fs::write(target.join("b.py"), "second").expect("matching source");
    let copied = copy_knowledge_sources(
        root.path(),
        "engine.fixture.variant",
        revision,
        files.as_object().expect("sources"),
    )
    .expect("copy");
    assert_eq!(
        copied[0],
        "work/engine-knowledge/engine.fixture.variant/0123456789ab/a.py"
    );
}

#[test]
fn archive_component_inspection_selects_one_component_and_keeps_the_budget_contract() {
    let description = describe_engine_components(&json!({"id":"archive.xp3"})).expect("component");
    assert_eq!(
        description["components"]
            .as_array()
            .expect("components")
            .len(),
        1
    );
    assert_eq!(
        description["components"][0]["module"],
        "python.archives.xp3"
    );
    assert!(
        description["components"][0]["limitations"]
            .as_array()
            .expect("limitations")
            .iter()
            .any(|item| item
                .as_str()
                .is_some_and(|text| text.contains("zero flags")))
    );
    assert!(description["limits"].get("rpaArchiveMiB").is_none());
    assert_eq!(description["limits"]["xp3ArchiveMiB"], 512);
    assert!(describe_engine_components(&json!({"id":"unknown"})).is_err());
}

#[tokio::test]
async fn published_source_reuse_preserves_existing_code_identity_and_pins() {
    let root = tempfile::tempdir().expect("fixture");
    let (service, mut request, workspace, mut state) = fixture(root.path());
    let package = published_reuse_fixture(root.path());
    request.package_directories.push(package.clone());
    state.family = json!({"kind":"engine","key":"current-variant"});
    state
        .extra
        .insert("dependencyPins".into(), json!({"parser":"current"}));
    let before = serde_json::to_value(&state.record).expect("state");
    let entry = fs::read(workspace.join("src/adapter.py")).expect("current entry");
    let cancellation = CancellationToken::new();
    let base = json!({"id":"engine.reuse-fixture","version":"1"});
    let mut page_args = base.clone();
    page_args["query"] = json!("src/");
    page_args["length"] = json!(1);
    let index = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "inspect_adapter_source",
            &page_args,
            &cancellation,
            None,
        )
        .await
        .expect("index");
    assert_eq!(index["fileCount"], 2);
    assert_eq!(index["more"], true);
    assert!(index.get("content").is_none());
    page_args["offset"] = index["nextOffset"].clone();
    let next = published_reuse::inspect(&request, &page_args).expect("next index page");
    assert_eq!(next["files"][0]["path"], "src/text.py");
    let mut source_args = base.clone();
    source_args["path"] = json!("src/text.py");
    source_args["query"] = json!("def decode");
    source_args["length"] = json!(256);
    let source = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "inspect_adapter_source",
            &source_args,
            &cancellation,
            None,
        )
        .await
        .expect("source slice");
    assert!(source["offset"].as_u64().expect("offset") > 1000);
    assert!(
        source["content"]
            .as_str()
            .expect("source")
            .contains("def decode")
    );
    assert!(source["length"].as_u64().expect("length") <= 256);
    let mut copy_args = base;
    copy_args["files"] = json!(["src/text.py"]);
    let copied = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "copy_adapter",
            &copy_args,
            &cancellation,
            None,
        )
        .await
        .expect("selected source");
    let relative = copied["files"][0]["path"].as_str().expect("reference path");
    assert!(relative.starts_with("work/adapter-references/"));
    assert_eq!(
        fs::read(workspace.join(relative)).expect("copy"),
        fs::read(package.join("src/text.py")).expect("source")
    );
    assert_eq!(copied["referenceOnly"], true);
    service
        .copy_adapter(&request, &workspace, &mut state, &copy_args, &cancellation)
        .await
        .expect("repeat copy");
    assert_eq!(serde_json::to_value(&state.record).expect("state"), before);
    assert_eq!(
        fs::read(workspace.join("src/adapter.py")).expect("entry"),
        entry
    );
    assert!(!workspace.join("src/text.py").exists());
    let options = service
        .knowledge_reuse_options(
            &request,
            &json!({"family":{"kind":"engine","key":"reuse-fixture"}}),
        )
        .expect("reuse options");
    assert_eq!(
        options["publishedAdapters"][0]["inspectCall"]["tool"],
        "inspect_adapter_source"
    );
}

fn published_reuse_fixture(root: &Path) -> PathBuf {
    let package = root.join("published");
    fs::create_dir_all(package.join("src")).expect("package");
    fs::write(package.join("src/adapter.py"), "# published entry\n").expect("entry");
    fs::write(
        package.join("src/text.py"),
        format!(
            "{}def decode(data):\n    return data # 中文😀\n",
            "# context\n".repeat(2048)
        ),
    )
    .expect("module");
    write_json(&package.join("package.json"), &json!({
        "id":"engine.reuse-fixture","version":"1","manifestVersion":4,"protocolVersion":1,
        "family":{"kind":"engine","key":"reuse-fixture"},
        "packageFiles":{
            "src/adapter.py":hash_file(&package.join("src/adapter.py")).expect("hash"),
            "src/text.py":hash_file(&package.join("src/text.py")).expect("hash"),
            "tools/unselected-font.otf":hash_text("not needed to inspect or reference this module")
        }
    })).expect("manifest");
    package
}

#[tokio::test]
async fn large_reference_files_keep_the_batch_limit_and_preflight_all_destinations() {
    let root = tempfile::tempdir().unwrap();
    let (service, mut request, workspace, mut state) = fixture(root.path());
    let package = published_reuse_fixture(root.path());
    request.package_directories.push(package.clone());
    fs::create_dir(package.join("tools")).unwrap();
    let font = "tools/unselected-font.otf";
    let bytes = vec![7; 1024 * 1024 + 3];
    fs::write(package.join(font), &bytes).unwrap();
    let path = package.join("package.json");
    let mut manifest: Value = read_json(&path).unwrap();
    manifest["packageFiles"][font] = json!(hash_file(&package.join(font)).unwrap());
    write_json(&path, &manifest).unwrap();
    let cancellation = CancellationToken::new();
    let mut args = json!({"id":"engine.reuse-fixture","version":"1","files":[font, "src/text.py"]});
    let module = package.join("src/text.py");
    let original = fs::read(&module).unwrap();
    fs::File::create(&module)
        .unwrap()
        .set_len(31 * 1024 * 1024)
        .unwrap();
    let error = service
        .copy_adapter(&request, &workspace, &mut state, &args, &cancellation)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("大小限制"));
    assert!(!workspace.join("work/adapter-references").exists());
    fs::write(&module, original).unwrap();
    let result = service
        .copy_adapter(&request, &workspace, &mut state, &args, &cancellation)
        .await
        .unwrap();
    assert_eq!(result["files"][0]["bytes"], bytes.len());
    let target = workspace.join(result["files"][0]["path"].as_str().unwrap());
    assert_eq!(fs::read(&target).unwrap(), bytes);
    args["files"] = json!([font]);
    service
        .copy_adapter(&request, &workspace, &mut state, &args, &cancellation)
        .await
        .unwrap();
    assert_eq!(state.release_files.len(), 1);
    assert_eq!(state.release_files[0].path, "src/adapter.py");
}

#[tokio::test]
async fn published_reference_copy_checks_selection_before_writing_and_preserves_edits() {
    let root = tempfile::tempdir().expect("fixture");
    let (service, mut request, workspace, mut state) = fixture(root.path());
    let package = published_reuse_fixture(root.path());
    request.package_directories.push(package.clone());
    let cancellation = CancellationToken::new();
    let base = json!({"id":"engine.reuse-fixture","version":"1"});
    for path in ["../outside.py", "src/not-registered.py"] {
        let mut args = base.clone();
        args["files"] = json!(["src/adapter.py", path]);
        assert!(
            service
                .copy_adapter(&request, &workspace, &mut state, &args, &cancellation)
                .await
                .is_err()
        );
        assert!(!workspace.join("work/adapter-references").exists());
    }
    let original = fs::read(package.join("src/text.py")).expect("source");
    fs::write(package.join("src/text.py"), "changed published source").expect("change");
    let mut args = base.clone();
    args["files"] = json!(["src/adapter.py", "src/text.py"]);
    let error = service
        .copy_adapter(&request, &workspace, &mut state, &args, &cancellation)
        .await
        .expect_err("changed source");
    assert!(error.to_string().contains("适配器文件已变化"));
    assert!(!workspace.join("work/adapter-references").exists());
    let mut read_args = base.clone();
    read_args["path"] = json!("src/text.py");
    assert!(published_reuse::inspect(&request, &read_args).is_err());
    fs::write(package.join("src/text.py"), original).expect("restore fixture");
    args["files"] = json!(["src/text.py"]);
    let first = service
        .copy_adapter(&request, &workspace, &mut state, &args, &cancellation)
        .await
        .expect("initial copy");
    let path = workspace.join(first["files"][0]["path"].as_str().expect("path"));
    fs::write(&path, "local reference edits").expect("local edit");
    args["files"] = json!(["src/adapter.py", "src/text.py"]);
    assert!(
        service
            .copy_adapter(&request, &workspace, &mut state, &args, &cancellation)
            .await
            .is_err()
    );
    assert_eq!(
        fs::read_to_string(&path).expect("reference"),
        "local reference edits"
    );
    assert!(!path.with_file_name("adapter.py").exists());
}

#[tokio::test]
async fn adapter_copy_rejects_existing_source_and_tampered_dependencies_before_writing() {
    let root = tempfile::tempdir().expect("fixture");
    let (service, mut request, workspace, mut state) = fixture(root.path());
    fs::remove_dir(workspace.join("src/tools")).expect("empty fixture tools");
    let cancellation = CancellationToken::new();
    for (id, version) in [
        ("engine.siglus", "1.0.0"),
        ("engine.vntextpatch-renpy", "1.0.1"),
    ] {
        let error = service
            .copy_adapter(
                &request,
                &workspace,
                &mut state,
                &json!({"id":id,"version":version}),
                &cancellation,
            )
            .await
            .expect_err("existing source");
        assert!(error.to_string().contains("已有不同内容"));
        assert!(!workspace.join("src/tools").exists());
    }
    let package = root.path().join("published");
    fs::create_dir_all(package.join("src")).expect("package source");
    fs::create_dir_all(package.join("tools")).expect("package tools");
    fs::write(package.join("src/adapter.py"), "print('{}')").expect("entry");
    fs::write(package.join("tools/runtime.py"), "tampered").expect("dependency");
    write_json(&package.join("package.json"), &json!({"id":"engine.copy-fixture","version":"1","manifestVersion":4,"protocolVersion":1,"packageFiles":{"src/adapter.py":hash_file(&package.join("src/adapter.py")).expect("hash"),"tools/runtime.py":hash_text("expected")}})).expect("manifest");
    request.package_directories = vec![package];
    let args = json!({"id":"engine.copy-fixture","version":"1"});
    assert!(
        service
            .copy_adapter(&request, &workspace, &mut state, &args, &cancellation)
            .await
            .expect_err("nonempty src")
            .to_string()
            .contains("src 已包含代码")
    );
    fs::remove_file(workspace.join("src/adapter.py")).expect("clear fixture source");
    assert!(
        service
            .copy_adapter(&request, &workspace, &mut state, &args, &cancellation)
            .await
            .expect_err("tamper")
            .to_string()
            .contains("适配器文件已变化")
    );
    assert!(!workspace.join("src/adapter.py").exists());
    assert!(!workspace.join("src/tools").exists());
}

#[tokio::test]
async fn repository_search_returns_new_guides_for_a_previously_seen_engine() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path());
    let cancellation = CancellationToken::new();
    let url = "https://api.github.com/search/repositories?per_page=8&q=unity";
    cache_reference(&service, url, br#"{"items":[]}"#, "application/json");
    let first = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "search_engine_references",
            &json!({"query":"unityfs"}),
            &cancellation,
            None,
        )
        .await
        .unwrap();
    assert_eq!(first["matches"][0]["id"], "unity");
    assert!(first["referenceFiles"].is_null());

    let args = json!({"query":"unity","localGap":"Locate text inside this bundle variant."});
    let local = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "search_repositories",
            &args,
            &cancellation,
            None,
        )
        .await
        .unwrap();
    assert_eq!(local["networkUsed"], false);
    assert!(
        local["referenceFiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|file| file["path"] == "engines/unity/locating-text.md")
    );
}

#[tokio::test]
async fn repository_search_uses_topic_guides_before_external_research() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path());
    let cancellation = CancellationToken::new();
    let url = "https://api.github.com/search/repositories?per_page=8&q=line+layout";
    cache_reference(&service, url, br#"{"items":[]}"#, "application/json");

    let args = json!({"query":"line layout","localGap":"Check a layout variant"});
    let local = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "search_repositories",
            &args,
            &cancellation,
            None,
        )
        .await
        .unwrap();
    assert_eq!(local["networkUsed"], false);
    let path = &local["referenceFiles"][0]["path"];
    assert_eq!(path, "python/common/line_layout.py");
    let page = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "inspect_engine_reference",
            &json!({"path":path,"length":120}),
            &cancellation,
            None,
        )
        .await
        .unwrap();
    assert!(!page["content"].as_str().unwrap().is_empty());
    let external = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "search_repositories",
            &args,
            &cancellation,
            None,
        )
        .await
        .unwrap();
    assert_eq!(external["repositories"], json!([]));
}

#[tokio::test]
async fn research_routes_known_formats_to_local_sources_and_preserves_external_gaps() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path());
    let cancellation = CancellationToken::new();
    for (tool, args, component) in [
        (
            "search_repositories",
            json!({"query":"Riddle Joker xp3 extract", "localGap":"unknown variant"}),
            "xp3-yuz-cx",
        ),
        (
            "search_repositories",
            json!({"query":"RiddleJoker extraction"}),
            "xp3-yuz-cx",
        ),
        (
            "list_adapters",
            json!({"query":"yuzusoft xp3 extractor"}),
            "xp3-yuz-cx",
        ),
        ("list_adapters", json!({"query":"Hxv4"}), "xp3-hxv4-scn"),
    ] {
        let result = service
            .adaptation_tool(
                &request,
                &workspace,
                &mut state,
                tool,
                &args,
                &cancellation,
                None,
            )
            .await
            .unwrap();
        assert_eq!(result["components"][0]["id"], component);
        if tool == "search_repositories" {
            assert_eq!(result["networkUsed"], false);
        }
    }
    let url = "https://raw.githubusercontent.com/lifegpc/msg-tool/example/src/types.rs";
    cache_reference(&service, url, b"additional variant", "text/plain");
    let args = json!({"url":url});
    let local = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "fetch_url",
            &args,
            &cancellation,
            None,
        )
        .await
        .unwrap();
    assert_eq!(local["projects"][0]["id"], "msg-tool");
    let doc =
        json!({"path":local["projects"][0]["manual"],"query":"cat-system-cstl","length":1000});
    let result = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "inspect_engine_reference",
            &doc,
            &cancellation,
            None,
        )
        .await
        .unwrap();
    assert!(
        result["content"]
            .as_str()
            .unwrap()
            .contains("cat-system-cstl")
    );
    let gap = json!({"url":url,"localGap":"Compare an additional format version against the pinned release."});
    let external = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "fetch_url",
            &gap,
            &cancellation,
            None,
        )
        .await
        .unwrap();
    assert_eq!(external["content"], "additional variant");

    let unknown = "https://api.github.com/search/repositories?per_page=8&q=zzzunlistedformat";
    cache_reference(&service, unknown, br#"{"items":[]}"#, "application/json");
    let miss = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "search_repositories",
            &json!({"query":"zzzunlistedformat"}),
            &cancellation,
            None,
        )
        .await
        .unwrap();
    assert_eq!(miss["repositories"], json!([]));
}

#[tokio::test]
async fn kirikiri_upstream_urls_resolve_to_searchable_local_guides() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path());
    let cancellation = CancellationToken::new();
    for (repo, id, keyword) in [
        ("krkrz/krkr2", "krkr2", "System.exePath"),
        (
            "pantsudev/krkrz_ecosystem_guide",
            "krkrz-ecosystem",
            "KAGParserEx",
        ),
        ("xmoezzz/KrkrzExtract", "krkrzextract", "list_members"),
    ] {
        let hit = service
            .adaptation_tool(
                &request,
                &workspace,
                &mut state,
                "fetch_url",
                &json!({"url":format!("https://github.com/{repo}")}),
                &cancellation,
                None,
            )
            .await
            .unwrap();
        assert_eq!(hit["networkUsed"], false, "{repo}");
        let project = hit["projects"]
            .as_array()
            .unwrap()
            .iter()
            .find(|project| project["id"] == id)
            .unwrap();
        let page = service
            .adaptation_tool(
                &request,
                &workspace,
                &mut state,
                "inspect_engine_reference",
                &json!({"path":project["manual"], "query":keyword}),
                &cancellation,
                None,
            )
            .await
            .unwrap();
        assert!(
            page["content"].as_str().unwrap().contains(keyword),
            "{repo}"
        );
    }
}

#[tokio::test]
async fn copied_yuz_component_verifies_the_cx_prefix_with_its_pinned_library() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path());
    let cancellation = CancellationToken::new();
    components::copy(
        &service,
        &workspace,
        &mut state,
        &json!({"ids":["xp3-yuz-cx"]}),
    )
    .unwrap();
    assert!(
        state
            .release_files
            .iter()
            .any(|f| f.path == "tools/msg-tool-LICENSE.txt" && f.role == "license")
    );
    let content = r#"
from io import BytesIO
from tools.xp3_yuz import Cipher, scene_index
from tools.xp3_yuz_patch import patch_scene_volumes
assert not patch_scene_volumes({'operation':'build'}, [], {}, None)
cipher = Cipher()
expected = bytes.fromhex("72135a228195af357e7f7c7d7a7b787966676465626360616e6f6c6d6a6b6869")
assert cipher.transform(bytes(range(32)), 0x027b3151) == expected
try:
    scene_index(BytesIO(bytes(32)), cipher)
except ValueError:
    pass
else:
    raise AssertionError("unrecognized archive accepted")
"#;
    let result = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "run_engine_python",
            &json!({"script":"work/probe.py","content":content}),
            &cancellation,
            None,
        )
        .await
        .unwrap();
    assert_eq!(result["success"], true, "{result}");
}

#[tokio::test]
async fn copied_xp3_hnfn_scn_component_passes_full_host_test_adapter() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path());
    let service = service.with_execution_isolation(false);
    if !service.tools.python().is_file() || service.current_reference().is_err() {
        return;
    }
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let builder = r#"import hashlib, json, pathlib, runpy, struct, sys, zlib
repo = pathlib.Path(sys.argv[1])
game = pathlib.Path(sys.argv[2])
sys.path.insert(0, str(repo / "crates/engines/python"))
sys.path.insert(0, str(repo / "adapters/kirikiri"))
import test_xp3_cx_hnfn as helper
import xp3_cx

psb_fn = runpy.run_path(str(repo / "crates/engines/tests/fixtures/kirikiri_scn_fixture.py"))["psb"]
control = tuple(((i * 2654435761) ^ 0x336699CC) & 0xFFFFFFFF for i in range(1024))
control_bytes = struct.pack("<1024I", *control)
embedded_dll = helper.synthetic_pe_with_export(
    "cxdec_tpm.dll", ["V2Link"], extra_bytes=b" Encryption control block" + control_bytes
)
packed_dll = zlib.compress(embedded_dll)
plugin_sha = hashlib.sha256(embedded_dll).hexdigest()

# Build a minimal valid PE32 image with an executable .text section, then place the
# compressed embedded plugin past the 64 KiB initial probe header window.
dos = bytearray(0x80)
dos[:2] = b"MZ"
struct.pack_into("<I", dos, 0x3C, 0x80)
pe_hdr = b"PE\0\0" + struct.pack("<HHIIIHH", 0x014C, 1, 0, 0, 0, 224, 0x0102)
opt = bytearray(224)
struct.pack_into("<H", opt, 0, 0x10B)       # PE32
struct.pack_into("<I", opt, 16, 0x1000)     # AddressOfEntryPoint
struct.pack_into("<I", opt, 28, 0x00400000) # ImageBase
struct.pack_into("<I", opt, 32, 0x1000)     # SectionAlignment
struct.pack_into("<I", opt, 36, 0x200)      # FileAlignment
struct.pack_into("<I", opt, 56, 0x2000)     # SizeOfImage
struct.pack_into("<I", opt, 60, 0x200)      # SizeOfHeaders
struct.pack_into("<H", opt, 68, 2)          # Subsystem (Windows GUI)
struct.pack_into("<I", opt, 92, 16)         # NumberOfRvaAndSizes
sec = bytearray(40)
sec[:5] = b".text"
struct.pack_into("<IIII", sec, 8, 0x200, 0x1000, 0x200, 0x200)
struct.pack_into("<I", sec, 36, 0x60000020) # CODE | EXECUTE | READ
exe_prefix = bytearray(dos + pe_hdr + opt + sec)
exe_prefix.extend(bytes(0x200 - len(exe_prefix)))
exe_prefix.append(0xC3)                     # ret at entry point
exe_prefix.extend(bytes(70000 - len(exe_prefix)))
exe_bytes = bytes(exe_prefix) + packed_dll + b"TAIL"
plugin_offset = len(exe_prefix)
ctrl_off = embedded_dll.index(b" Encryption control block") + len(b" Encryption control block")

scheme = xp3_cx.CxScheme(0x1FF, 0x80, xp3_cx.CxProgram(control))
def enc(plain):
    adler = zlib.adler32(plain) & 0xFFFFFFFF
    return scheme.transform(plain, adler), adler

scn1 = psb_fn({"scenes": [{"title": "第一章", "texts": [["hero", [[None, "おはよう\\n世界", 6, "おはよう世界", "おはよう世界"]], None, None, None]]}]})
scn2 = psb_fn({"scenes": [{"title": "第二章", "texts": [["heroine", [[None, "こんにちは世界。", 8, "こんにちは世界。", "こんにちは世界。"]], None, None, None]]}]})
scn_adult = psb_fn({"scenes": [{"texts": [["heroine", [[None, "追加シーン。", 6, "追加シーン。", "追加シーン。"]], None, None, None]]}]})

s1_c, s1_a = enc(scn1)
s2_c, s2_a = enc(scn2)
sa_c, sa_a = enc(scn_adult)
(game / "game.exe").write_bytes(exe_bytes)
(game / "game.exe.le.config").write_bytes(b"<LEConfig/>")
(game / "data.xp3").write_bytes(helper.build_hnfn_xp3([
    ("md5_1", ["scn/ch01.txt.scn"], s1_c, 0x80000000, s1_a),
    ("md5_2", ["scn/ch02.txt.scn"], s2_c, 0x80000000, s2_a),
]))
(game / "adult.xp3").write_bytes(helper.build_hnfn_xp3([
    ("md5_3", ["scn/bonus.txt.scn"], sa_c, 0x80000000, sa_a),
]))
(game / "bgm.xp3").write_bytes(helper.build_hnfn_xp3([
    ("md5_4", ["bgm/theme.ogg"], b"OggS1234", 0, None),
]))
print(json.dumps({"offset": plugin_offset, "packed": len(packed_dll), "sha": plugin_sha, "ctrlOff": ctrl_off}))
"#;
    let output = std::process::Command::new(service.tools.python())
        .args(["-I", "-X", "utf8", "-c", builder])
        .arg(&repo)
        .arg(&request.game_directory)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let params: Value = serde_json::from_slice(&output.stdout).unwrap();
    let cancellation = CancellationToken::new();

    // 1. Copy xp3-hnfn-scn component and pin shared engine reference.
    components::copy(
        &service,
        &workspace,
        &mut state,
        &json!({"ids": ["xp3-hnfn-scn"]}),
    )
    .unwrap();
    service
        .bind_reference(&workspace, &mut state, None, false, &cancellation)
        .unwrap();

    // 2. Stage candidate game files.
    service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "stage_resources",
            &json!({"files": ["game.exe", "game.exe.le.config", "data.xp3", "adult.xp3", "bgm.xp3"]}),
            &cancellation,
            None,
        )
        .await
        .unwrap();

    // 3. Write thin game-specific adapter.py delegating to tools.xp3_hnfn_scn.
    let adapter_code = format!(
        r#"from pathlib import Path
from tools.xp3_cx import CxProgram, CxScheme, find_embedded_pe
from tools.xp3_hnfn_scn import HnfnScnAdapter, run_cli

PLUGIN_OFFSET = {offset}
PLUGIN_PACKED = {packed}
PLUGIN_SHA256 = {sha:?}
CTRL_OFFSET = {ctrl}


def open_scheme(executable):
    pe, _ = find_embedded_pe(
        Path(executable).read_bytes(),
        expected_sha256=PLUGIN_SHA256,
        offset=PLUGIN_OFFSET,
    )
    return CxScheme(0x1FF, 0x80, CxProgram(pe[CTRL_OFFSET : CTRL_OFFSET + 4096]))


ADAPTER = HnfnScnAdapter(
    engine_id="kirikiri-hnfn-cx-scn-test",
    adapter_id="engine.kirikiri-hnfn-cx-scn-test",
    adapter_version="1",
    description="KiriKiri hnfn CxDec PSB SCN test adapter",
    plugin_offset=PLUGIN_OFFSET,
    plugin_packed_bytes=PLUGIN_PACKED,
    plugin_sha256=PLUGIN_SHA256,
    open_scheme=open_scheme,
)

if __name__ == "__main__":
    raise SystemExit(run_cli(ADAPTER))
"#,
        offset = params["offset"].as_u64().unwrap(),
        packed = params["packed"].as_u64().unwrap(),
        sha = params["sha"].as_str().unwrap(),
        ctrl = params["ctrlOff"].as_u64().unwrap(),
    );
    service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "write_file",
            &json!({"path": "src/adapter.py", "content": adapter_code}),
            &cancellation,
            None,
        )
        .await
        .unwrap();

    // 4. Full host test_adapter verification (probeReads -> extract -> original roundtrip ->
    //    partial Chinese build/re-extract -> full Chinese build/re-extract -> validation_context).
    let tested = service
        .test_adapter(
            &request,
            &workspace,
            &mut state,
            &json!({
                "kind": "engine",
                "key": "kirikiri-hnfn-cx-scn-test",
                "name": "KiriKiri hnfn CxDec PSB SCN",
                "resourcePatterns": ["*.xp3", "*.exe", "*.exe.le.config"],
                "coverageSamples": [
                    {"resourcePath": "data.xp3", "locator": "record:1/scenes/0/texts/0/1/0/1", "sourceText": "おはよう\\n世界"}
                ]
            }),
            &cancellation,
            None,
        )
        .await
        .unwrap();
    assert_eq!(tested["passed"], true, "{tested}");
    assert_eq!(tested["units"], 5, "{tested}");
}

#[tokio::test]
async fn downloaded_tools_preserve_local_changes_and_register_source_provenance() {
    let root = tempfile::tempdir().expect("fixture");
    let (service, request, workspace, mut state) = fixture(root.path());
    let path = workspace.join("src/tools/probe.py");
    fs::write(&path, "print('original')").expect("tool");
    let digest = hash_file(&path).expect("hash");
    write_json(
        &workspace.join("src/tools/sources.json"),
        &json!({"probe.py":{"url":"https://example.com/probe.py","sha256":digest}}),
    )
    .expect("provenance");
    let args = json!({"path":"src/tools/probe.py","url":"https://example.com/probe.py","releaseRole":"runtime","purpose":"test helper"});
    let cancellation = CancellationToken::new();
    let events = std::sync::Mutex::new(Vec::new());
    let report = |event| events.lock().expect("events").push(event);
    let result = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "download_tool",
            &args,
            &cancellation,
            Some(&report),
        )
        .await
        .expect("local reuse");
    assert_eq!(result["reused"], true);
    assert_eq!(result["source"], "project");
    assert_eq!(result["releaseRegistered"], true);
    {
        let events = events.lock().expect("events");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].stage, "复用本地工具");
        assert!(events[0].message.contains("src/tools/probe.py"));
        assert!(events[0].message.contains("https://example.com/probe.py"));
    }
    assert!(
        state
            .release_files
            .iter()
            .any(|file| file.path == "tools/sources.json" && file.role == "license")
    );
    fs::write(&path, "print('local changes')").expect("edit");
    let error = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "download_tool",
            &args,
            &cancellation,
            Some(&report),
        )
        .await
        .expect_err("protect local source");
    assert!(error.to_string().contains("已有本地修改"));
    assert_eq!(events.lock().expect("events").len(), 1);
    assert_eq!(
        fs::read_to_string(path).expect("source"),
        "print('local changes')"
    );
}

#[tokio::test]
async fn downloaded_tools_report_shared_cache_once_and_never_report_cancelled_success() {
    let root = tempfile::tempdir().expect("fixture");
    let (service, request, workspace, mut state) = fixture(root.path());
    let url = "https://example.com/shared-probe.py";
    cache_reference(&service, url, b"print('cached')", "text/plain");
    let args = json!({"url":url,"path":"work/shared-probe.py"});
    let events = std::sync::Mutex::new(Vec::new());
    let report = |event| events.lock().expect("events").push(event);
    let cancellation = CancellationToken::new();
    let result = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "download_tool",
            &args,
            &cancellation,
            Some(&report),
        )
        .await
        .expect("shared cache restore");
    assert_eq!(result["source"], "shared_cache");
    assert_eq!(result["reused"], true);
    assert_eq!(
        fs::read_to_string(workspace.join("work/shared-probe.py")).expect("restored file"),
        "print('cached')"
    );
    {
        let events = events.lock().expect("events");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].stage, "命中下载缓存");
        assert!(events[0].message.contains("work/shared-probe.py"));
        assert!(events[0].message.contains(url));
    }
    cancellation.cancel();
    let error = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "download_tool",
            &args,
            &cancellation,
            Some(&report),
        )
        .await
        .expect_err("cancelled reuse");
    assert!(matches!(error, EngineError::Cancelled));
    assert_eq!(events.lock().expect("events").len(), 1);
}

#[test]
fn validate_tool_arguments_limits_the_encoded_object_size() {
    let mut content = String::from("中文😀\n\"\\");
    let overhead = serde_json::to_vec(&json!({"s":content})).unwrap().len();
    content.push_str(&"a".repeat(512 * 1024 - overhead));
    validate_tool_arguments(&json!({"s":content})).unwrap();
    content.push('a');
    assert!(validate_tool_arguments(&json!({"s":content})).is_err());
    assert!(validate_tool_arguments(&json!([])).is_err());
}

#[test]
fn preview_lengths_count_scalars_while_readback_offsets_count_utf16_units() {
    let text = "字😀e\u{301}⚙";
    let n = text.chars().count();
    for len in 0..=n + 1 {
        assert_eq!(
            first_chars(text, len),
            text.chars().take(len).collect::<String>()
        );
        assert_eq!(
            last_chars(text, len),
            text.chars().skip(n.saturating_sub(len)).collect::<String>()
        );
    }
    let args = json!({"offset":2,"length":1});
    let page = page_text(text, &args);
    assert_eq!(page["content"], "e");
    assert_eq!(page["nextOffset"], 3);
    let readback = readback_page(text, &args, 0, true).unwrap();
    assert_eq!(readback["content"], "😀");
    assert_eq!(readback["offset"], 1);
    assert_eq!(readback["length"], 2);
    assert_eq!(readback["totalCharacters"], 6);
}

#[test]
fn history_search_borrows_plain_content_and_keeps_visible_metadata_in_order() {
    for message in [
        json!({"role":"tool","content":"诊断"}),
        json!({"type":"function_call_output","output":"诊断"}),
    ] {
        assert!(matches!(readable_message(&message), Cow::Borrowed("诊断")));
    }
    let message = json!({
        "content":[{"text":"ab"},{"text":"中"}],
        "toolCalls":[{"name":"test","encrypted_content":"hidden"}],
        "providerData":{"tokens":2,"nested":[{"ok":true,"encrypted_content":"private"}]},
    });
    assert_eq!(
        readable_message(&message),
        "ab中\n[{\"name\":\"test\"}]\ntokens:2\nnested:\nok:true"
    );
}

#[test]
fn readback_uses_utf16_offsets_and_keeps_original_function_arguments() {
    let state = Session {
        messages: vec![
            json!({"role":"assistant","content":"earlier"}),
            json!({"type":"function_call","name":"run_engine_python","call_id":"call-original","arguments":"{\"script\":\"work/inspect.py\"}","encrypted_content":"private"}),
        ],
        ..Session::default()
    };
    let page =
        read_session_history(&state, &json!({"query":"work/inspect.py"})).expect("history read");
    assert_eq!(page["messageIndex"], 1);
    let content = page["content"].as_str().expect("content");
    assert!(
        content.contains("call-original")
            && content.contains("run_engine_python")
            && content.contains("work/inspect.py")
    );
    assert!(!content.contains("private") && !content.contains("encrypted_content"));
    let page = readback_page("a😀b中", &json!({"offset":3,"length":2}), 0, true).expect("page");
    assert_eq!(
        page,
        json!({"offset":3,"length":2,"totalCharacters":5,"more":false,"content":"b中"})
    );
    assert!(readback_page("abc", &json!({"offset":4}), 0, true).is_err());
    assert!(readback_page("abc", &json!({"length":16385}), 0, true).is_err());
}

#[test]
fn coverage_corrections_are_transactional_idempotent_and_update_locations() {
    let mut state = Session::default();
    let original = json!({"resourcePath":"a.bin","locator":"1","sourceText":"old"});
    let replacement = json!({"resourcePath":"a.bin","locator":"2","sourceText":"correct"});
    apply_coverage(&mut state,&json!({"coverageSamples":[original.clone(),{"resourcePath":"a.bin","locator":"2","sourceText":"conflict"}]})).expect("coverage");
    let correction = json!({"original":original,"replacement":replacement,"reason":"wrong anchor","evidence":"independent resource bytes"});
    let before = state.text_coverage.clone();
    assert!(
        apply_coverage(
            &mut state,
            &json!({"coverageSampleCorrections":[correction.clone()]})
        )
        .is_err()
    );
    assert_eq!(state.text_coverage, before);
    apply_coverage(&mut state, &json!({"coverageSamples":[replacement]}))
        .expect("update by location");
    apply_coverage(
        &mut state,
        &json!({"coverageSampleCorrections":[correction.clone()]}),
    )
    .expect("correction");
    let corrected = state.text_coverage.clone();
    apply_coverage(
        &mut state,
        &json!({"coverageSampleCorrections":[correction]}),
    )
    .expect("idempotent");
    assert_eq!(state.text_coverage, corrected);
    assert_eq!(
        state.text_coverage["samples"]
            .as_array()
            .expect("samples")
            .len(),
        1
    );
}

#[tokio::test]
async fn source_registration_errors_preserve_files_and_noop_writes_keep_verification() {
    let root = tempfile::tempdir().expect("fixture");
    let (service, request, workspace, mut state) = fixture(root.path());
    let cancellation = CancellationToken::new();
    let path = workspace.join("src/adapter.py");
    let original = fs::read_to_string(&path).expect("source");
    state.verified_fingerprint = Some("verified".into());
    let result = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "write_file",
            &json!({"path":"src/adapter.py","content":original}),
            &cancellation,
            None,
        )
        .await
        .expect("noop");
    assert_eq!(result["changed"], false);
    assert_eq!(state.verified_fingerprint.as_deref(), Some("verified"));
    let failed=service.adaptation_tool(&request,&workspace,&mut state,"write_file",&json!({"path":"src/adapter.py","content":"changed","releaseRole":"runtime","purpose":"bad source role"}),&cancellation,None).await;
    assert!(failed.is_err());
    assert_eq!(fs::read_to_string(&path).expect("source"), original);
    assert!(write_path(&workspace, "work/probe.CSPROJ").is_err());
}

#[tokio::test]
async fn copied_entry_preserves_utf8_bytes_and_persists_its_verification_recipe() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path());
    fs::create_dir_all(workspace.join("work")).unwrap();
    let source = "\u{feff}# 中文😀\r\nVALUE = 1\r\n";
    fs::write(workspace.join("work/entry.py"), source).unwrap();
    state.verified_fingerprint = Some("old".into());
    state.verified_package = Some(json!({"id":"old"}));
    let recipe = json!({"kind":"engine","key":"copy-fixture","name":"Copy fixture","resourcePatterns":["*.json"]});
    let args = json!({"path":"src\\adapter.py","copyFrom":"work\\entry.py","testArguments":recipe});
    let result = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "write_file",
            &args,
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        fs::read(workspace.join("src/adapter.py")).unwrap(),
        source.as_bytes()
    );
    assert!(result["testArgumentsRegistered"] == true && result["verificationConfigured"] == true);
    assert!(state.verified_fingerprint.is_none() && state.verified_package.is_none());
    assert!(
        state
            .release_files
            .iter()
            .any(|file| file.path == "src/adapter.py" && file.role == "source")
    );
    let path = workspace.join("session.json");
    save_session(&path, &mut state).await.unwrap();
    let mut restored = load_session(&path).unwrap();
    assert_eq!(restored.workflow.verification_args, Some(recipe));
    assert!(restored.workflow.needs_verification);
    restored.workflow.needs_verification = false;
    restored.verified_fingerprint = Some("current".into());
    let result = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut restored,
            "write_file",
            &args,
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(result["changed"], false);
    assert!(!restored.workflow.needs_verification);
    assert_eq!(restored.verified_fingerprint.as_deref(), Some("current"));
}

#[tokio::test]
async fn invalid_copy_or_recipe_preserves_existing_source_selection_and_verification() {
    let root = tempfile::tempdir().unwrap();
    let (service, request, workspace, mut state) = fixture(root.path());
    fs::create_dir_all(workspace.join("work")).unwrap();
    fs::write(workspace.join("work/large.py"), vec![b'x'; 512 * 1024 + 1]).unwrap();
    fs::write(workspace.join("work/binary.py"), [0xff]).unwrap();
    let path = workspace.join("src/adapter.py");
    let source = fs::read(&path).unwrap();
    state.verified_fingerprint = Some("verified".into());
    let selection = serde_json::to_value(&state.release_files).unwrap();
    let recipe =
        json!({"kind":"engine","key":"fixture","name":"Fixture","resourcePatterns":["*.json"]});
    let mut invalid_recipe = recipe.clone();
    invalid_recipe["resourcePatterns"] = json!(["../outside"]);
    for args in [
        json!({"path":"src/adapter.py"}),
        json!({"path":"src/adapter.py","copyFrom":"work/binary.py","content":"new"}),
        json!({"path":"src/adapter.py","copyFrom":"../outside.py"}),
        json!({"path":"src/adapter.py","copyFrom":"resources/text.py"}),
        json!({"path":"src/adapter.py","copyFrom":"work/missing.py"}),
        json!({"path":"src/adapter.py","copyFrom":"work/large.py"}),
        json!({"path":"src/adapter.py","copyFrom":"work/binary.py"}),
        json!({"path":"src/adapter.py","content":"new","testArguments":invalid_recipe}),
        json!({"path":"src/adapter.py","content":"new","testArguments":{"kind":"engine","key":"Invalid","name":"Fixture","resourcePatterns":["*.json"]}}),
        json!({"path":"work/entry.py","content":"new","testArguments":recipe}),
    ] {
        assert!(
            service
                .adaptation_tool(
                    &request,
                    &workspace,
                    &mut state,
                    "write_file",
                    &args,
                    &CancellationToken::new(),
                    None
                )
                .await
                .is_err(),
            "{args}"
        );
        assert_eq!(fs::read(&path).unwrap(), source);
        assert_eq!(
            serde_json::to_value(&state.release_files).unwrap(),
            selection
        );
        assert_eq!(state.verified_fingerprint.as_deref(), Some("verified"));
        assert!(state.workflow.verification_args.is_none());
    }
    assert!(!workspace.join("work/entry.py").exists());
}

fn batch_calls(names: &[&str]) -> Vec<ToolCall> {
    names
        .iter()
        .enumerate()
        .map(|(index, name)| ToolCall {
            id: format!("call-{index}"),
            name: (*name).into(),
            arguments: "{}".into(),
        })
        .collect()
}

#[test]
fn native_inspection_and_reference_research_can_share_read_batches() {
    for names in [
        vec![
            "inspect_pe_imports",
            "inspect_pe_code",
            "inspect_unity_schema",
            "read_file",
        ],
        vec![
            "search_repositories",
            "fetch_url",
            "search_engine_references",
            "inspect_engine_reference",
            "adapter_protocol",
        ],
    ] {
        assert!(validate_batch(&batch_calls(&names)).is_ok(), "{names:?}");
    }
}

#[test]
fn read_batches_stop_at_eight_operations_and_allow_progress_reports() {
    let mut names = vec!["fetch_url"; 8];
    names.push("report_progress");
    assert!(validate_batch(&batch_calls(&names)).is_ok());
    names.push("read_file");
    assert!(validate_batch(&batch_calls(&names)).is_err());
}

#[test]
fn independent_reads_can_accompany_one_python_probe_without_post_run_workspace_reads() {
    for names in [
        vec!["read_file", "search_text", "run_engine_python"],
        vec!["inspect_engine_reference", "run_engine_python"],
        vec![
            "run_engine_python",
            "inspect_engine_reference",
            "inspect_adapter_source",
        ],
        vec![
            "list_files",
            "read_file",
            "run_engine_python",
            "inspect_pe_imports",
            "list_adapters",
        ],
    ] {
        assert!(validate_batch(&batch_calls(&names)).is_ok(), "{names:?}");
    }
    for names in [
        vec!["run_engine_python", "read_file"],
        vec!["run_engine_python", "search_text"],
        vec!["read_file", "run_engine_python", "list_files"],
        vec!["run_engine_python", "run_engine_python"],
        vec!["read_file", "run_tool"],
        vec!["read_file", "test_adapter"],
    ] {
        assert!(validate_batch(&batch_calls(&names)).is_err(), "{names:?}");
    }
}

#[test]
fn write_batches_count_the_final_run_or_verification_toward_eight_operations() {
    for run in ["run_engine_python", "run_tool", "test_adapter"] {
        let mut names = vec!["write_file"; 7];
        names.push(run);
        assert!(validate_batch(&batch_calls(&names)).is_ok(), "{run}");
        names.insert(0, "replace_text");
        assert!(validate_batch(&batch_calls(&names)).is_err(), "{run}");
    }
    assert!(validate_batch(&batch_calls(&["replace_text"; 8])).is_ok());
}

#[test]
fn dependent_reads_publication_and_checkpoints_cannot_mix_with_writes() {
    for names in [
        vec!["write_file", "read_file"],
        vec!["read_file", "write_file"],
        vec!["run_engine_python", "write_file"],
        vec!["write_file", "run_engine_python", "run_tool"],
        vec!["stage_resources", "read_file"],
        vec!["write_file", "finish"],
        vec!["read_file", "checkpoint"],
        vec!["fetch_url", "use_engine_reference"],
        vec!["inspect_siglus_game", "read_file"],
    ] {
        assert!(validate_batch(&batch_calls(&names)).is_err(), "{names:?}");
    }
}

#[test]
fn template_batches_allow_only_explicit_preparation_composition_and_verification() {
    for names in [
        vec!["stage_resources", "compose_adapter_template"],
        vec!["compose_adapter_template", "test_adapter"],
        vec![
            "stage_resources",
            "compose_adapter_template",
            "test_adapter",
        ],
    ] {
        assert!(validate_batch(&batch_calls(&names)).is_ok(), "{names:?}");
    }
    for names in [
        vec!["stage_resources", "test_adapter"],
        vec!["compose_adapter_template", "stage_resources"],
        vec!["compose_adapter_template", "finish"],
        vec!["test_adapter", "write_file"],
    ] {
        assert!(validate_batch(&batch_calls(&names)).is_err(), "{names:?}");
    }
}

#[test]
fn tool_catalog_keeps_legacy_argument_contracts_and_optional_groups() {
    let tools = tool_definitions().expect("embedded catalog");
    let properties = |name| {
        &tools
            .iter()
            .find(|tool| tool["function"]["name"] == name)
            .expect("tool")["function"]["parameters"]["properties"]
    };
    assert_eq!(properties("list_files")["limit"]["maximum"], 200);
    assert!(properties("list_files").get("path").is_some());
    assert!(
        properties("try_builtin_adapter")
            .get("checkRoundtrip")
            .is_some()
    );
    assert!(properties("run_engine_component").get("output").is_some());
    assert!(
        properties("copy_engine_knowledge_tools")
            .get("tool")
            .is_some()
    );
    assert_eq!(
        properties("checkpoint")["coverageSampleCorrections"]["maxItems"],
        4
    );
    let names = |selected: Vec<Value>| {
        selected
            .into_iter()
            .map(|tool| tool["function"]["name"].as_str().expect("name").to_owned())
            .collect::<Vec<_>>()
    };
    let basic = names(filter_tools(&tools, &[]).expect("basic tools"));
    assert!(basic.contains(&"list_adapters".into()));
    assert!(!basic.contains(&"run_tool".into()));
    let development =
        names(filter_tools(&tools, &[json!("development")]).expect("development tools"));
    assert!(development.contains(&"run_tool".into()));
    assert!(!development.contains(&"inspect_pe_code".into()));
    assert_eq!(
        filter_tools(&tools, &[json!("all")]).expect("all tools"),
        tools
    );
}

pub(super) fn fixture(
    root: &Path,
) -> (EngineService, AdaptationRequest<'static>, PathBuf, Session) {
    let assets = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let service = EngineService::new(&assets, ToolPaths::development())
        .with_shared_directory(root.join("shared"));
    let game = root.join("game");
    fs::create_dir_all(&game).expect("fixture");
    fs::write(
        game.join("text.json"),
        "[\"原文\",\"second\",\"third\",\"fourth\"]\n",
    )
    .expect("fixture");
    let workspace = root.join("project/adaptation/current");
    fs::create_dir_all(workspace.join("src/tools")).expect("fixture");
    fs::create_dir_all(workspace.join("resources")).expect("fixture");
    fs::copy(
        game.join("text.json"),
        workspace.join("resources/text.json"),
    )
    .expect("staged fixture");
    fs::write(
        workspace.join("src/adapter.py"),
        include_str!("../../tests/fixtures/json_adapter.py"),
    )
    .expect("fixture");
    let mut session = Session::default();
    session.extra.insert(
        "resourceHashes".into(),
        json!({"text.json":hash_file(&game.join("text.json")).expect("hash")}),
    );
    register_python(&mut session, "src/adapter.py").expect("selection");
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
    (service, request, workspace, session)
}

#[tokio::test]
async fn siglus_inspection_uses_bound_resources_when_installed_files_are_missing() {
    let root = tempfile::tempdir().expect("fixture");
    let (service, mut request, workspace, mut state) = fixture(root.path());
    if !service.tools.python().is_file() {
        return;
    }
    let source = root.path().join("sources");
    fs::create_dir(&source).expect("source directory");
    for file in ["Scene.pck", "Gameexe.dat", "SiglusEngine.exe"] {
        let path = source.join(file);
        fs::write(&path, b"fixture without embedded sources").expect("source");
        request.inputs.files.insert(file.into(), path);
    }
    let result = service
        .adaptation_tool(
            &request,
            &workspace,
            &mut state,
            "inspect_siglus_game",
            &json!({"source":"missing.ss"}),
            &CancellationToken::new(),
            None,
        )
        .await
        .expect("read bound package without installed files");
    assert_eq!(result["sources"], json!([]));
    assert!(!request.game_directory.join("Scene.pck").exists());
    assert!(!workspace.join("resources/Scene.pck").exists());
}

#[tokio::test]
async fn invalid_release_replacement_preserves_the_saved_selection() {
    let root = tempfile::tempdir().expect("fixture");
    let (service, request, workspace, mut state) = fixture(root.path());
    let original = serde_json::to_value(&state.release_files).expect("selection");
    let error = service.test_adapter(&request, &workspace, &mut state, &json!({"kind":"engine","key":"fixture","name":"Fixture","resourcePatterns":["*.json"],"releaseFiles":[{"path":"src/adapter.py","role":"source","purpose":"entry"},{"path":"tools/invalid.py","role":"source","purpose":"invalid role"}]}), &CancellationToken::new(), None).await.expect_err("invalid release");
    assert!(error.to_string().contains("发布"));
    assert_eq!(
        serde_json::to_value(&state.release_files).expect("selection"),
        original
    );
}

#[tokio::test]
async fn full_verification_requires_the_selected_executables_actual_locale_profile() {
    let root = tempfile::tempdir().expect("fixture");
    let (service, request, workspace, mut state) = fixture(root.path());
    fs::write(request.game_directory.join("game.exe"), b"MZ fixture").expect("executable");
    fs::write(
        request.game_directory.join("game.exe.le.config"),
        b"profile",
    )
    .expect("profile");
    fs::copy(
        request.game_directory.join("game.exe"),
        workspace.join("resources/game.exe"),
    )
    .expect("staged executable");
    state.extra.get_mut("resourceHashes").expect("hashes")["game.exe"] =
        json!(hash_file(&request.game_directory.join("game.exe")).expect("hash"));
    state.extra.insert("launchInspection".into(), json!({"localeProfiles":[{"path":"game.exe.le.config","executable":"game.exe","executableExists":true}]}));
    let error = service.test_adapter(&request, &workspace, &mut state, &json!({"kind":"engine","key":"fixture","name":"Fixture","resourcePatterns":["*.json","*.exe"]}), &CancellationToken::new(), None).await.expect_err("unstaged locale profile");
    assert!(error.to_string().contains("game.exe.le.config"));
    assert!(!workspace.join("build").exists());
}

#[tokio::test]
async fn verification_caches_keep_full_results_separate_from_trials_and_recheck_artifacts() {
    let root = tempfile::tempdir().expect("fixture");
    let (service, request, workspace, mut state) = fixture(root.path());
    if !service.tools.python().is_file() || !service.tools.vntextpatch().is_file() {
        return;
    }
    let args =
        json!({"kind":"engine","key":"fixture","name":"Fixture","resourcePatterns":["*.json"]});
    let cancellation = CancellationToken::new();
    state.total_turns = 3;
    state.update_progress("breakthrough", "已定位文本表。", None, true, None);
    let events = std::sync::Mutex::new(Vec::new());
    let report = |event| events.lock().expect("events").push(event);
    let first = service
        .test_adapter(
            &request,
            &workspace,
            &mut state,
            &args,
            &cancellation,
            Some(&report),
        )
        .await
        .expect("full");
    assert_eq!(first["stage"], "finish-ready");
    assert_eq!(state.extra["highestVerificationMilestone"], 4);
    let events = events.into_inner().expect("events");
    let extraction = events
        .iter()
        .find(|event| event.stage == "验收文本提取")
        .expect("extraction progress");
    assert_eq!(extraction.progress_note["message"], "已定位文本表。");
    assert_eq!(extraction.turn, 3);
    assert_eq!(
        events.last().expect("verification progress").progress_note["kind"],
        "verified"
    );
    assert_eq!(state.extra["lastBreakthrough"], state.progress_note);
    state.total_turns = 9;
    let mut notes = args.clone();
    notes["pendingCoverage"] = json!(["菜单尚未支持"]);
    notes["runtimeChecks"] = json!(["检查游戏显示"]);
    let cached = service
        .test_adapter(
            &request,
            &workspace,
            &mut state,
            &notes,
            &cancellation,
            None,
        )
        .await
        .expect("cache");
    assert_eq!(cached["reused"], true);
    assert_eq!(cached["pendingCoverage"][0], "菜单尚未支持");
    assert_eq!(state.extra["lastVerificationProgressTurn"], 3);
    let mut trial = args.clone();
    trial["trialFiles"] = json!(["text.json"]);
    let scoped = service
        .test_adapter(
            &request,
            &workspace,
            &mut state,
            &trial,
            &cancellation,
            None,
        )
        .await
        .expect("trial");
    assert_eq!(scoped["stage"], "trial");
    assert!(state.verified_package.is_none());
    assert!(
        state.progress_note["message"]
            .as_str()
            .expect("trial note")
            .contains("小范围")
    );
    let restored = service
        .test_adapter(&request, &workspace, &mut state, &args, &cancellation, None)
        .await
        .expect("full cache");
    assert_eq!(restored["reused"], true);
    assert!(state.verified_package.is_some());
    assert!(
        state.progress_note["message"]
            .as_str()
            .expect("full note")
            .contains("资源验收已通过")
    );
    let package = verification::build_directory(
        &workspace,
        state
            .verified_fingerprint
            .as_deref()
            .expect("verified implementation"),
    )
    .join("package");
    fs::write(package.join("src/adapter.py"), "invalid artifact").expect("damage package");
    let rebuilt = service
        .test_adapter(&request, &workspace, &mut state, &args, &cancellation, None)
        .await
        .expect("recheck");
    assert_eq!(rebuilt["reused"], false);
    assert_eq!(rebuilt["passed"], true);
}

#[tokio::test]
async fn repair_trials_check_selected_baselines_without_promoting_full_verification() {
    let root = tempfile::tempdir().expect("fixture");
    let (service, mut request, workspace, mut state) = fixture(root.path());
    if !service.tools.python().is_file() || !service.tools.vntextpatch().is_file() {
        return;
    }
    request.objective = "Repair".into();
    let baseline_units = [
        TranslationUnit {
            id: "0".into(),
            resource_path: "text.json".into(),
            locator: "0".into(),
            source_text: "原文".into(),
            context: "stable".into(),
            speaker: None,
            kind: "dialogue".into(),
            protected_tokens: None,
            shared_text_group: None,
        },
        TranslationUnit {
            id: "outside".into(),
            resource_path: "outside.json".into(),
            locator: "0".into(),
            source_text: "outside".into(),
            context: "stable".into(),
            speaker: None,
            kind: "dialogue".into(),
            protected_tokens: None,
            shared_text_group: None,
        },
    ];
    let request = AdaptationRequest {
        baseline_units: &baseline_units,
        ..request
    };
    let args = json!({"kind":"engine","key":"fixture","name":"Fixture","resourcePatterns":["*.json"],"trialFiles":["text.json"]});
    let cancellation = CancellationToken::new();
    state.total_turns = 5;
    let passed = service
        .test_adapter(&request, &workspace, &mut state, &args, &cancellation, None)
        .await
        .expect("trial");
    assert_eq!(passed["passed"], true);
    assert_eq!(state.extra["highestVerificationMilestone"], 1);
    let mut changed_baseline = baseline_units.clone();
    changed_baseline[0].context = "changed baseline".into();
    let request = AdaptationRequest {
        baseline_units: &changed_baseline,
        ..request
    };
    state.total_turns = 9;
    let failed = service
        .test_adapter(&request, &workspace, &mut state, &args, &cancellation, None)
        .await
        .expect("trial mismatch");
    assert_eq!(failed["passed"], false);
    assert!(failed["diagnostics"].to_string().contains("已有文本"));
    assert_eq!(state.extra["lastVerificationProgressTurn"], 5);
}

#[tokio::test]
async fn discovery_rejects_missing_staged_required_resources_before_resource_verification() {
    let root = tempfile::tempdir().expect("fixture");
    let (service, request, workspace, mut state) = fixture(root.path());
    if !service.tools.python().is_file() || !service.tools.vntextpatch().is_file() {
        return;
    }
    fs::write(request.game_directory.join("extra.json"), "[]").expect("extra candidate");
    let entry = workspace.join("src/adapter.py");
    fs::write(
        &entry,
        fs::read_to_string(&entry).expect("source").replace(
            "requiredFiles=['text.json']",
            "requiredFiles=sorted(r['resourceFiles'])",
        ),
    )
    .expect("dynamic probe");
    let result=service.test_adapter(&request,&workspace,&mut state,&json!({"kind":"engine","key":"fixture","name":"Fixture","resourcePatterns":["*.json"]}),&CancellationToken::new(),None).await.expect("discovery failure result");
    assert_eq!(result["stage"], "discovery");
    assert_eq!(result["passed"], false);
    assert!(result["diagnostics"].to_string().contains("必需资源不一致"));
    assert_eq!(state.extra["highestVerificationMilestone"], 1);
}

#[tokio::test]
async fn independent_coverage_mismatches_stop_before_original_roundtrip() {
    let root = tempfile::tempdir().expect("fixture");
    let (service, request, workspace, mut state) = fixture(root.path());
    if !service.tools.python().is_file() || !service.tools.vntextpatch().is_file() {
        return;
    }
    let result=service.test_adapter(&request,&workspace,&mut state,&json!({"kind":"engine","key":"fixture","name":"Fixture","resourcePatterns":["*.json"],"coverageSamples":[{"resourcePath":"text.json","locator":"0","sourceText":"wrong anchor"}]}),&CancellationToken::new(),None).await.expect("coverage failure result");
    assert_eq!(result["stage"], "verification");
    assert_eq!(result["passed"], false);
    assert!(
        !state
            .verification
            .as_ref()
            .expect("verification")
            .original_roundtrip_passed
    );
    assert_eq!(state.extra["highestVerificationMilestone"], 2);
}

#[tokio::test]
async fn small_extraction_cannot_publish_without_verified_coverage_evidence() {
    let root = tempfile::tempdir().expect("fixture");
    let (service, request, workspace, mut state) = fixture(root.path());
    if !service.tools.python().is_file() || !service.tools.vntextpatch().is_file() {
        return;
    }
    let text = serde_json::to_vec(&vec!["原文"; 22]).unwrap();
    fs::write(request.game_directory.join("text.json"), &text).unwrap();
    fs::write(workspace.join("resources/text.json"), text).unwrap();
    state.extra.insert(
        "resourceHashes".into(),
        json!({"text.json":hash_file(&request.game_directory.join("text.json")).unwrap()}),
    );
    let args =
        json!({"kind":"engine","key":"fixture","name":"Fixture","resourcePatterns":["*.json"]});
    let token = CancellationToken::new();
    let tested = service
        .test_adapter(&request, &workspace, &mut state, &args, &token, None)
        .await
        .unwrap();
    assert_eq!(tested["passed"], true, "{tested}");
    assert_eq!(tested["units"], 22);
    assert_eq!(tested["extractedSources"], json!({"text.json":22}));
    assert_eq!(tested["coveragePending"], true);
    assert!(state.verified_package.is_some());
    for evidence in [Value::Null, json!(true), json!("All resources are small")] {
        let error = service.finish_adapter(&request, &workspace, &mut state,
            &json!({"summary":"Partial helper text only","allowPartial":true,"smallGameEvidence":evidence}), &token).await.unwrap_err();
        assert!(
            error.to_string().contains("主要文本覆盖尚未确认"),
            "{error}"
        );
        assert!(!request.package_directory.join("packages").exists());
    }
}

#[tokio::test]
async fn small_game_requires_both_verified_anchors_and_no_known_omissions() {
    let root = tempfile::tempdir().expect("fixture");
    let (service, request, workspace, mut state) = fixture(root.path());
    if !service.tools.python().is_file() || !service.tools.vntextpatch().is_file() {
        return;
    }
    let mut args = json!({"kind":"engine","key":"fixture","name":"Fixture","resourcePatterns":["*.json"],"coverageSamples":[{"resourcePath":"text.json","locator":"0","sourceText":"原文"}],"pendingCoverage":["Unconfirmed text coverage"]});
    let token = CancellationToken::new();
    let tested = service
        .test_adapter(&request, &workspace, &mut state, &args, &token, None)
        .await
        .unwrap();
    assert_eq!(tested["passed"], true, "{tested}");
    let proof = json!({"summary":"Small game verified","allowPartial":true,"smallGameEvidence":"text.json is the only game resource, with four original entries and no additional scripts or archives."});
    assert!(
        service
            .finish_adapter(&request, &workspace, &mut state, &proof, &token)
            .await
            .is_err()
    );
    args["pendingCoverage"] = json!([]);
    let reused = service
        .test_adapter(&request, &workspace, &mut state, &args, &token, None)
        .await
        .unwrap();
    assert_eq!(reused["reused"], true, "{reused}");
    assert!(
        service
            .finish_adapter(
                &request,
                &workspace,
                &mut state,
                &json!({"summary":"Missing size evidence"}),
                &token
            )
            .await
            .is_err()
    );
    let published = service
        .finish_adapter(&request, &workspace, &mut state, &proof, &token)
        .await
        .unwrap();
    let directory = Path::new(published["packageDirectory"].as_str().unwrap());
    let report: Value = read_json(&directory.join("verification.json")).unwrap();
    assert_eq!(report["smallGameEvidence"], proof["smallGameEvidence"]);
    assert_eq!(report["coverageSamples"], args["coverageSamples"]);
}

#[tokio::test]
async fn only_unchanged_fully_verified_packages_can_publish() {
    let root = tempfile::tempdir().expect("fixture");
    let (service, request, workspace, mut session) = fixture(root.path());
    if !service.tools.python().is_file() || !service.tools.vntextpatch().is_file() {
        return;
    }
    let entry = workspace.join("src/adapter.py");
    let source = fs::read_to_string(&entry).expect("fixture source");
    let source = source.replace(
        "requiredFiles=['text.json']",
        "requiredFiles=['text.json']+(['extra.json'] if (root / 'extra.json').is_file() else []), buildHints={'alternate': (root / 'layout.json').is_file()}",
    );
    fs::write(&entry, source).expect("discovery fixture");
    let args = json!({"kind":"engine","key":"fixture","name":"Fixture","resourcePatterns":["*.json"],"coverageSamples":[{"resourcePath":"text.json","locator":"0","sourceText":"原文"}]});
    let mut trial_args = args.clone();
    trial_args["trialFiles"] = json!(["text.json"]);
    let cancellation = CancellationToken::new();
    let trial = service
        .test_adapter(
            &request,
            &workspace,
            &mut session,
            &trial_args,
            &cancellation,
            None,
        )
        .await
        .expect("trial verification");
    assert_eq!(trial["passed"], true, "{trial}");
    assert_eq!(trial["stage"], "trial");
    let publication = json!({
        "summary": "静态验收通过；游戏显示未测试。",
        "smallGameEvidence": "text.json is the only text resource and contains four entries; no other scripts or archives are present."
    });
    assert!(
        service
            .finish_adapter(
                &request,
                &workspace,
                &mut session,
                &publication,
                &cancellation
            )
            .await
            .is_err()
    );
    let verified = service
        .test_adapter(
            &request,
            &workspace,
            &mut session,
            &args,
            &cancellation,
            None,
        )
        .await
        .expect("full verification");
    assert_eq!(verified["passed"], true, "{verified}");
    assert_eq!(verified["stage"], "finish-ready");
    // Older receipts contain an absolute package path from before data relocation.
    let old_package =
        verification::build_directory(&workspace, session.verified_fingerprint.as_deref().unwrap())
            .join("package");
    session.verified_package.as_mut().unwrap()["directoryPath"] = json!(old_package);
    session.extra.get_mut(VERIFICATION_CACHE_KEY).unwrap()["package"]["directoryPath"] =
        json!(old_package);
    let moved = root.path().join("relocated");
    save_session(&workspace.join("session.json"), &mut session)
        .await
        .unwrap();
    fs::rename(&workspace, &moved).unwrap();
    let workspace = moved;
    let mut session = load_session(&workspace.join("session.json")).unwrap();
    let published = service
        .finish_adapter(
            &request,
            &workspace,
            &mut session,
            &publication,
            &cancellation,
        )
        .await
        .expect("publish");
    assert_eq!(published["success"], true);
    let rechecked = service
        .test_adapter(
            &request,
            &workspace,
            &mut session,
            &args,
            &cancellation,
            None,
        )
        .await
        .unwrap();
    assert_eq!(rechecked["reused"], true, "{rechecked}");
    for name in ["extra.json", "layout.json"] {
        let path = request.game_directory.join(name);
        fs::write(&path, "[]").expect("new probe candidate");
        let changed = service
            .finish_adapter(
                &request,
                &workspace,
                &mut session,
                &publication,
                &cancellation,
            )
            .await
            .expect_err("discovery changed");
        assert!(changed.to_string().contains("必需资源或探测上下文发生变化"));
        fs::remove_file(path).expect("remove probe candidate");
    }
    let mut changed_request = request.clone();
    changed_request.objective = "ExpandCoverage".into();
    assert!(
        service
            .finish_adapter(
                &changed_request,
                &workspace,
                &mut session,
                &publication,
                &cancellation,
            )
            .await
            .expect_err("changed objective requires verification")
            .to_string()
            .contains("目标或已有文本基线")
    );
    let changed_baseline = [TranslationUnit {
        id: "existing".into(),
        resource_path: "text.json".into(),
        locator: "0".into(),
        source_text: "different source".into(),
        context: String::new(),
        speaker: None,
        kind: "dialogue".into(),
        protected_tokens: None,
        shared_text_group: None,
    }];
    let changed_request = AdaptationRequest {
        baseline_units: &changed_baseline,
        ..request.clone()
    };
    assert!(
        service
            .finish_adapter(
                &changed_request,
                &workspace,
                &mut session,
                &publication,
                &cancellation,
            )
            .await
            .expect_err("changed baseline requires verification")
            .to_string()
            .contains("目标或已有文本基线")
    );
    fs::write(workspace.join("src/adapter.py"), "print('changed')").expect("edit");
    assert!(
        service
            .finish_adapter(
                &request,
                &workspace,
                &mut session,
                &publication,
                &cancellation,
            )
            .await
            .is_err()
    );
}

#[test]
fn interrupted_conversations_keep_tool_order_and_unknown_session_fields() {
    let mut state:Session=Session::from_snapshot(json!({"messages":[{"role":"assistant","content":"","toolCalls":[{"id":"c","name":"write_file","arguments":"{}"}],"toolCallId":null,"providerData":null}],"domainRule":"retained"})).expect("legacy session");
    normalize_messages(&mut state.messages);
    assert_eq!(
        state.messages[0]["tool_calls"][0]["function"]["name"],
        "write_file"
    );
    assert_eq!(
        serde_json::to_value(state.record).expect("state")["domainRule"],
        "retained"
    );
}

#[test]
fn legacy_numeric_enums_and_provider_only_turns_remain_readable() {
    let directory = tempfile::tempdir().expect("fixture");
    let path = directory.path().join("session.json");
    let provider = json!([{"type":"reasoning","encrypted_content":"opaque","summary":[]},{"type":"function_call","id":"fc_1","call_id":"call_1","name":"read_file","arguments":"{}","status":"completed"}]);
    write_json(&path,&json!({"objective":0,"lastStatus":4,"checkpoint":null,"releaseFiles":null,"messages":[{"role":"assistant","content":"","toolCalls":null,"toolCallId":null,"providerData":provider}],"domainRule":"kept"})).expect("fixture");
    let state = load_session(&path).expect("legacy state");
    assert_eq!(state.objective, "Develop");
    assert_eq!(state.last_status, AdaptationStatus::BudgetExhausted);
    assert_eq!(state.messages[0]["providerData"], provider);
    let replay = replay(&state);
    assert_eq!(replay[1]["call_id"], "call_1");
    assert_eq!(replay[0]["encrypted_content"], "opaque");
    assert!(visible_json(&replay[0]).get("encrypted_content").is_none());
}

#[test]
fn tool_readback_uses_retained_result_and_legacy_session_fallback() {
    let root = tempfile::tempdir().expect("fixture");
    let workspace = root.path();
    fs::create_dir(workspace.join("results")).expect("results");
    let value = json!({"success":true,"output":format!("{}末尾证据", "a".repeat(20000))});
    write_json(
        &workspace
            .join("results")
            .join(format!("{}.json", safe_call_id("full"))),
        &value,
    )
    .expect("stored result");
    let state = Session {
        messages: vec![
            json!({"role":"tool","tool_call_id":"full","content":preview(&value.to_string(),16000,true)}),
            json!({"role":"tool","toolCallId":"legacy","content":"旧会话完整结果"}),
            json!({"type":"function_call_output","call_id":"responses","output":"Responses 完整结果"}),
        ],
        ..Session::default()
    };
    let full = read_tool_result(
        workspace,
        &state,
        &json!({"toolCallId":"full","query":"末尾证据"}),
    )
    .expect("full readback");
    assert_eq!(full["toolCallId"], "full");
    assert!(full["content"].as_str().expect("page").contains("末尾证据"));
    for (id, expected) in [
        ("legacy", "旧会话完整结果"),
        ("responses", "Responses 完整结果"),
    ] {
        let page = read_tool_result(workspace, &state, &json!({"toolCallId":id}))
            .expect("legacy readback");
        assert_eq!(page["content"], expected);
    }
}

#[test]
fn oversized_tool_result_keeps_failure_status_and_tail_in_valid_json() {
    let content = format!(
        r#"{{"success":false,"output":"{}","error":"末尾失败原因"}}"#,
        "a".repeat(20000)
    );
    let shortened: Value =
        serde_json::from_str(&preview(&content, 16000, false)).expect("valid preview JSON");
    assert_eq!(shortened["success"], false);
    assert_eq!(shortened["truncated"], true);
    assert!(
        shortened["tail"]
            .as_str()
            .expect("tail")
            .contains("末尾失败原因")
    );
}

#[test]
fn explicit_readback_excerpts_survive_replay_for_both_saved_protocols() {
    let content = json!({"success":true,"content":"证据".repeat(5000)}).to_string();
    for call in [
        json!({"type":"function_call","call_id":"read","name":"read_tool_result"}),
        json!({"role":"assistant","providerData":[{"type":"function_call","call_id":"read","name":"read_tool_result"}]}),
        json!({"role":"assistant","providerData":{"role":"assistant","tool_calls":[{"id":"read","function":{"name":"read_tool_result"}}]}}),
        json!({"role":"assistant","toolCalls":[{"id":"read","name":"read_tool_result"}]}),
    ] {
        let state = Session {
            messages: vec![
                call,
                json!({"role":"tool","tool_call_id":"read","content":content}),
            ],
            ..Session::default()
        };
        assert_eq!(
            replay(&state).last().expect("tool output")["content"],
            content
        );
    }
}

#[tokio::test]
async fn progress_reports_validate_kind_and_emit_chinese_titles() {
    let root = tempfile::tempdir().expect("fixture");
    let (service, request, workspace, mut session) = fixture(root.path());
    let events = std::sync::Mutex::new(Vec::new());
    let progress = |event| events.lock().expect("events").push(event);
    let cancellation = CancellationToken::new();
    service
        .adaptation_tool(
            &request,
            &workspace,
            &mut session,
            "report_progress",
            &json!({"kind":"breakthrough","message":" 已定位资源。 "}),
            &cancellation,
            Some(&progress),
        )
        .await
        .expect("progress");
    assert_eq!(events.lock().expect("events")[0].stage, "关键突破");
    assert_eq!(session.progress_note["message"], "已定位资源。");
    for args in [
        json!({"kind":"verified","message":"不能自称验证"}),
        json!({"kind":"exploring","message":" "}),
    ] {
        assert!(
            service
                .adaptation_tool(
                    &request,
                    &workspace,
                    &mut session,
                    "report_progress",
                    &args,
                    &cancellation,
                    Some(&progress)
                )
                .await
                .is_err()
        );
    }
    assert_eq!(events.lock().expect("events").len(), 1);
}
