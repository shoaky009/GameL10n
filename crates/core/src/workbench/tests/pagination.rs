use super::*;

#[tokio::test]
async fn patch_diff_compares_effective_text_for_current_and_legacy_majiro_builds() {
    use gamel10n_translation::files::write_json;
    let (_root, app, id, _) = fixture().await;
    let directory = app.project_directory(&id).unwrap();
    let build = "patches/majiro";
    std::fs::create_dir_all(directory.join(build)).unwrap();
    write_json(
        &directory.join(format!(
            "{build}{}",
            crate::engine_tasks::PATCH_TEXTS_SUFFIX
        )),
        &serde_json::json!({"1":"你好[name]", "2":"再见"}),
    )
    .unwrap();
    app.save_translation_edit(&id, "2", " 再见 ".into(), false)
        .await
        .unwrap();
    let latest = directory.join(crate::engine_tasks::LATEST_PATCH_RESULT_FILE);
    let mut record = serde_json::json!({
        "patchDirectory": build,
        "adapterVersionRef": {"adapterId":"vntextpatch-majiro","version":"1"}
    });
    for (policy, expected) in [
        (None, 0),
        (Some("verbatim"), 1),
        (Some("sourceBoundedWhitespace"), 0),
    ] {
        if let Some(policy) = policy {
            record["textPolicy"] = policy.into();
        }
        write_json(&latest, &record).unwrap();
        let diff = app
            .project_patch_status(&id)
            .await
            .unwrap()
            .translation_diff
            .unwrap();
        assert_eq!(diff.modified, expected);
    }
    let _task = app
        .begin(&id, crate::task_op::TRANSLATE, "翻译中")
        .await
        .unwrap();
    assert_eq!(
        app.project_patch_status(&id)
            .await
            .unwrap()
            .translation_diff
            .unwrap()
            .changed(),
        0
    );
    assert_eq!(
        app.workbench_row(&id, "2").await.unwrap().text.as_deref(),
        Some(" 再见 ")
    );
}

#[tokio::test]
async fn category_filters_match_stored_adapter_kinds() {
    use gamel10n_translation::files::{read_json, write_json};
    let (_root, app, id, _) = fixture().await;
    let source = app
        .project_directory(&id)
        .unwrap()
        .join("extraction/native.json");
    let mut analysis: crate::StoredAnalysis = read_json(&source).unwrap();
    analysis.extraction.units[0].kind = "prompt".into();
    analysis.extraction.units[1].kind = "system".into();
    for (id, kind) in [
        ("4", "narration"),
        ("5", "menu"),
        ("6", "title"),
        ("7", "prologue"),
    ] {
        analysis.extraction.units.push(TranslationUnit {
            id: id.into(),
            locator: id.into(),
            kind: kind.into(),
            ..analysis.extraction.units[0].clone()
        });
    }
    write_json(&source, &analysis).unwrap();
    for (kind, expected) in [
        ("system", vec!["1", "2"]),
        ("prompt", vec!["1"]),
        ("choice", vec!["3"]),
        ("dialogue", vec!["4"]),
        ("ui", vec!["5", "6"]),
        ("title", vec!["6"]),
        ("prologue", vec!["7"]),
    ] {
        let filter = WorkbenchFilter {
            kind: kind.into(),
            ..Default::default()
        };
        assert_eq!(app.matching_text_ids(&id, &filter).await.unwrap(), expected);
    }
}

#[tokio::test]
async fn keyword_search_matches_all_terms_within_one_field_on_disk_and_live_workbench() {
    use gamel10n_translation::files::{read_json, write_json};
    let (_root, app, id, _) = fixture().await;
    let path = app
        .project_directory(&id)
        .unwrap()
        .join("extraction/native.json");
    let mut analysis: crate::StoredAnalysis = read_json(&path).unwrap();
    let units = &mut analysis.extraction.units;
    units[0].source_text = "魔法使いの少女 Alice".into();
    units[1].source_text = "少女".into();
    units[1].resource_path = "魔法 Alice".into();
    units[2].speaker = Some("İpek — 女主".into());
    units.push(TranslationUnit {
        id: "4".into(),
        locator: "4".into(),
        source_text: "魔法 少女 Alice".into(),
        ..units[0].clone()
    });
    write_json(&path, &analysis).unwrap();
    app.save_translation_edit(&id, "3", "琥珀は海の中 Amber".into(), false)
        .await
        .unwrap();

    for live in [false, true] {
        let _task = if live {
            Some(
                app.begin(&id, crate::task_op::TRANSLATE, "翻译中")
                    .await
                    .unwrap(),
            )
        } else {
            None
        };
        assert_eq!(app.live_workbench(&id).await, live);
        let combined = WorkbenchFilter {
            query: "İPEK 女主".into(),
            source_query: "OPT".into(),
            translation_query: "AMBER".into(),
            resource_path: Some("menu".into()),
            selected_ids: Some(vec!["1".into(), "3".into(), "3".into()]),
            kind: "choice".into(),
            status: "edited".into(),
        };
        assert_eq!(app.matching_text_ids(&id, &combined).await.unwrap(), ["3"]);
        let page = app.workbench_page(&id, &combined, 0, 100).await.unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.rows[0].unit.id, "3");
        assert_eq!(
            app.adjacent_text(&id, &combined, "1", 1).await.unwrap(),
            Some(("3".into(), 0))
        );
        for (query, translation_query, expected) in [
            ("OPTION", "Amber", true),
            ("AMBER", "Amber", true),
            ("OPTION", "不存在", false),
            ("OPTION Amber", "Amber", false),
        ] {
            let filter = WorkbenchFilter {
                query: query.into(),
                translation_query: translation_query.into(),
                ..combined.clone()
            };
            assert_eq!(
                app.matching_text_ids(&id, &filter).await.unwrap().len(),
                usize::from(expected),
                "query {query:?}, live={live}"
            );
        }
        for (query, expected) in [
            (" 少女\u{3000}ALICE\t魔法 ", &["1", "4"][..]),
            ("\"魔法 少女\" Alice", &["4"][..]),
            ("海 琥珀", &["3"][..]),
            (" \t ", &["1", "2", "3", "4"][..]),
        ] {
            let filter = WorkbenchFilter {
                query: query.into(),
                ..Default::default()
            };
            assert_eq!(
                app.matching_text_ids(&id, &filter).await.unwrap(),
                expected,
                "query {query:?}, live={live}"
            );
            let page = app.workbench_page(&id, &filter, 0, 100).await.unwrap();
            assert_eq!(page.total, expected.len());
            assert_eq!(
                page.rows
                    .iter()
                    .map(|r| r.unit.id.as_str())
                    .collect::<Vec<_>>(),
                expected
            );
        }
        let filter = WorkbenchFilter {
            query: "少女 魔法".into(),
            ..Default::default()
        };
        assert_eq!(
            app.adjacent_text(&id, &filter, "1", 1).await.unwrap(),
            Some(("4".into(), 1))
        );
        let literal_source = WorkbenchFilter {
            source_query: "魔法 少女".into(),
            ..Default::default()
        };
        assert_eq!(
            app.matching_text_ids(&id, &literal_source).await.unwrap(),
            ["4"]
        );
        let literal_translation = WorkbenchFilter {
            translation_query: "海 琥珀".into(),
            ..Default::default()
        };
        assert!(
            app.matching_text_ids(&id, &literal_translation)
                .await
                .unwrap()
                .is_empty()
        );
    }
}

pub(super) async fn paginated_story()
-> (tempfile::TempDir, Application, String, Vec<TranslationUnit>) {
    use crate::workbench::page_file::SIZE;
    use gamel10n_translation::files::{read_json, write_json};

    let (root, app, id, _) = fixture().await;
    let path = app
        .project_directory(&id)
        .unwrap()
        .join("extraction/native.json");
    let mut analysis: crate::StoredAnalysis = read_json(&path).unwrap();
    let template = &analysis.extraction.units[0];
    analysis.extraction.units = (0..SIZE + 3)
        .map(|i| TranslationUnit {
            id: i.to_string(),
            source_text: format!("line {i}"),
            resource_path: if i < SIZE + 2 { "story" } else { "menu" }.into(),
            context: String::new(),
            ..template.clone()
        })
        .collect();
    write_json(&path, &analysis).unwrap();

    (root, app, id, analysis.extraction.units)
}

#[tokio::test]
async fn context_uses_adjacent_rows_across_pages_but_stops_at_resource_boundaries() {
    use crate::workbench::page_file::SIZE;

    let (_root, app, id, units) = paginated_story().await;
    for i in [0, SIZE / 2, SIZE - 1, SIZE, SIZE + 1, SIZE + 2] {
        let expected = context_text(
            &units[i],
            i.checked_sub(1).map(|j| &units[j]),
            units.get(i + 1),
        );
        assert_eq!(
            app.workbench_context(&id, &i.to_string()).await.unwrap(),
            expected
        );
    }
}

#[tokio::test]
async fn batch_review_keeps_the_correct_text_for_out_of_order_selections_across_pages() {
    use crate::workbench::page_file::SIZE;

    let (_root, app, id, _) = paginated_story().await;
    let keys = [SIZE + 2, 1, SIZE, SIZE - 1, 4].map(|i| i.to_string());
    for key in &keys {
        app.save_translation_edit(&id, key, format!("edited {key}"), false)
            .await
            .unwrap();
    }
    assert_eq!(
        app.mark_reviewed(&id, &keys, true).await.unwrap(),
        keys.len()
    );
    let reviewed = WorkbenchFilter {
        status: "reviewed".into(),
        ..Default::default()
    };
    let page = app.workbench_page(&id, &reviewed, 0, 100).await.unwrap();
    assert_eq!(page.summary.reviewed, keys.len());
    assert_eq!(page.rows.len(), keys.len());
    for (row, i) in page.rows.iter().zip([1, 4, SIZE - 1, SIZE, SIZE + 2]) {
        assert_eq!(row.unit.id, i.to_string());
        assert_eq!(row.text, Some(format!("edited {i}")));
    }
}

#[tokio::test]
async fn filtered_pages_keep_extraction_order_across_edits_and_index_recovery() {
    use gamel10n_translation::files::{read_json, write_json};
    use std::fs;
    let (root, app, id, _) = fixture().await;
    let dir = app.project_directory(&id).unwrap();
    let source = dir.join("extraction/native.json");
    let mut original: crate::StoredAnalysis = read_json(&source).unwrap();
    let template = original.extraction.units[0].clone();
    original.extraction.units = (0..405)
        .map(|i| TranslationUnit {
            id: format!("id-{i}"),
            source_text: if i % 2 == 0 { "Needle" } else { "filler" }.into(),
            resource_path: format!("scene/{}", i / 100),
            ..template.clone()
        })
        .collect();
    write_json(&source, &original).unwrap();
    let query = WorkbenchFilter {
        query: "NEEDLE".into(),
        ..Default::default()
    };
    let visited = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let superseded = app
        .workbench_page_while(&id, &query, 100, 100, move || {
            visited.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 2
        })
        .await;
    assert!(matches!(
        superseded,
        Err(CoreError::Engine(gamel10n_engines::EngineError::Cancelled))
    ));
    let page = app.workbench_page(&id, &query, 100, 100).await.unwrap();
    assert_eq!((page.total, page.offset, page.rows.len()), (203, 100, 100));
    let expected: Vec<_> = (200..400).step_by(2).map(|i| format!("id-{i}")).collect();
    assert_eq!(
        page.rows.into_iter().map(|r| r.unit.id).collect::<Vec<_>>(),
        expected
    );
    let last = app.workbench_page(&id, &query, 200, 100).await.unwrap();
    assert_eq!(
        last.rows.into_iter().map(|r| r.unit.id).collect::<Vec<_>>(),
        ["id-400", "id-402", "id-404"]
    );
    assert_eq!(
        app.adjacent_text(&id, &query, "id-198", 1).await.unwrap(),
        Some(("id-200".into(), 100))
    );
    assert_eq!(app.workbench_text_index(&id, "id-0").await.unwrap(), Some(0));
    assert_eq!(
        app.workbench_text_index(&id, "id-205").await.unwrap(),
        Some(205)
    );
    assert_eq!(
        app.workbench_text_index(&id, "missing").await.unwrap(),
        None
    );
    app.save_translation_edit(&id, "id-1", "needle".into(), false)
        .await
        .unwrap();
    let page = app.workbench_page(&id, &query, 100, 100).await.unwrap();
    assert_eq!((page.total, page.rows[0].unit.id.as_str()), (204, "id-198"));
    app.save_translation_edit(&id, "id-1", "saved elsewhere".into(), true)
        .await
        .unwrap();
    let page = app.workbench_page(&id, &query, 100, 100).await.unwrap();
    assert_eq!((page.total, page.rows[0].unit.id.as_str()), (203, "id-200"));
    let select = WorkbenchFilter {
        query: "needle".into(),
        resource_path: Some("scene/2".into()),
        kind: "dialogue".into(),
        selected_ids: Some(vec!["id-200".into(), "id-300".into(), "id-201".into()]),
        ..Default::default()
    };
    assert_eq!(
        app.matching_text_ids(&id, &select).await.unwrap(),
        ["id-200"]
    );
    drop(app);
    let data = dir.join("workbench-v1/pages.bin");
    let idx = dir.join("workbench-v1/pages.idx");
    let record = dir.join("project-migrations.json");
    let modified = |p: &std::path::Path| fs::metadata(p).unwrap().modified().unwrap();
    let committed = (modified(&data), modified(&idx), modified(&record));
    let reopen = Application::open(root.path().join("data"), &crate::ToolPaths::new("missing"))
        .await
        .unwrap();
    assert_eq!(
        reopen
            .workbench_row(&id, "id-1")
            .await
            .unwrap()
            .text
            .as_deref(),
        Some("saved elsewhere")
    );
    assert_eq!(
        (modified(&data), modified(&idx), modified(&record)),
        committed
    );
    let baseline = fs::read(&idx).unwrap();
    for broken in [None, Some(b"broken".as_slice())] {
        if let Some(bytes) = broken {
            fs::write(&idx, bytes).unwrap();
        } else {
            fs::remove_file(&idx).unwrap();
        }
        assert_eq!(
            reopen
                .workbench_page(&id, &query, 200, 100)
                .await
                .unwrap()
                .rows
                .len(),
            3
        );
        assert_eq!(fs::read(&idx).unwrap(), baseline);
        assert_eq!(
            (modified(&data), modified(&record)),
            (committed.0, committed.2)
        );
    }
    fs::remove_file(&record).unwrap();
    assert_eq!(
        reopen
            .workbench_page(&id, &query, 0, 100)
            .await
            .unwrap()
            .total,
        203
    );
    assert!(record.is_file());
    assert_eq!(modified(&data), committed.0);
    let mut damaged = fs::read(&data).unwrap();
    *damaged.last_mut().unwrap() ^= 1;
    fs::write(&data, damaged).unwrap();
    assert_eq!(
        reopen
            .workbench_page(&id, &query, 200, 100)
            .await
            .unwrap()
            .total,
        203
    );
    fs::remove_file(&data).unwrap();
    let row = reopen.workbench_row(&id, "id-1").await.unwrap();
    assert_eq!(row.text.as_deref(), Some("saved elsewhere"));
    assert!(row.reviewed);
    assert_eq!(
        reopen.matching_text_ids(&id, &query).await.unwrap().len(),
        203
    );
}

#[tokio::test]
async fn paused_adaptation_releases_the_baseline_and_preview_but_keeps_committed_pages() {
    let (_root, app, id, _) = fixture().await;
    let task = app.begin(&id, crate::task_op::ADAPT, "适配").await.unwrap();
    let baseline = app.cached_analysis(&id).await.unwrap().unwrap();
    let mut preview = baseline.extraction().clone();
    preview.units.truncate(1);
    app.publish_translation_preview(&id, Arc::new(preview))
        .await;
    let (analysis, workbench) = app.workbench(&id).await.unwrap();
    assert_eq!(analysis.extraction().units.len(), 1);
    let old = Arc::downgrade(&baseline);
    let live = Arc::downgrade(&analysis);
    let rows = Arc::downgrade(&workbench);
    drop((baseline, analysis, workbench));

    task.cancel();
    app.finish(&id, crate::task_op::ADAPT, Err("已暂停".into()))
        .await
        .unwrap();
    assert!(old.upgrade().is_none());
    assert!(live.upgrade().is_none());
    assert!(rows.upgrade().is_none());
    let page = app
        .workbench_page(&id, &Default::default(), 1, 1)
        .await
        .unwrap();
    assert_eq!(page.total, 3);
    assert_eq!(page.rows[0].text.as_deref(), Some("再见"));
    assert!(app.resident_analysis(&id).await.is_none());
}

#[tokio::test]
async fn browsing_retains_only_the_current_project_pages() {
    let (root, app, id, units) = fixture().await;
    app.workbench_page(&id, &WorkbenchFilter::default(), 0, 1)
        .await
        .unwrap();
    for index in 0..4 {
        let game = root.path().join(format!("game-{index}"));
        std::fs::create_dir(&game).unwrap();
        let project = app.add_project(&game).await.unwrap();
        gamel10n_translation::files::write_json(
            &app.project_directory(&project.id)
                .unwrap()
                .join("extraction/native.json"),
            &crate::StoredAnalysis {
                schema_version: 1,
                coverage_pending: false,
                format: "test".into(),
                source_directory: game,
                resource_files: Vec::new(),
                source_hashes: BTreeMap::new(),
                extraction: gamel10n_engines::protocol::ExtractionResult {
                    units: units.clone(),
                    warnings: Vec::new(),
                },
                adapter: None,
                probe: None,
                fixed_output_encoding: None,
            },
        )
        .unwrap();
        app.workbench_page(&project.id, &WorkbenchFilter::default(), 0, 1)
            .await
            .unwrap();
        app.workbench_page(&id, &WorkbenchFilter::default(), 0, 1)
            .await
            .unwrap();
    }
    assert!(app.workbenches.lock().await.is_empty());
    assert_eq!(app.paged_workbench.lock().unwrap().as_ref().unwrap().id, id);
}

#[tokio::test]
async fn fixed_encoding_flags_saved_translations_and_edits_in_paged_workbench() {
    use gamel10n_translation::files::{read_json, write_json};

    let (_root, app, id, _) = fixture().await;
    let invalid = WorkbenchFilter {
        status: "invalid".into(),
        ..Default::default()
    };
    assert_eq!(
        app.workbench_page(&id, &invalid, 0, 100)
            .await
            .unwrap()
            .total,
        0
    );
    let path = app
        .project_directory(&id)
        .unwrap()
        .join("extraction/native.json");
    let mut analysis: crate::StoredAnalysis = read_json(&path).unwrap();
    // Legacy native extraction records predate explicit encoding metadata.
    analysis.format = "Kaguya".into();
    write_json(&path, &analysis).unwrap();
    let page = app.workbench_page(&id, &invalid, 0, 100).await.unwrap();
    assert_eq!(page.total, 2);
    assert_eq!(page.summary.translated, 2);
    assert_eq!(page.summary.failed, 0);
    assert_eq!(page.rows[0].text.as_deref(), Some("你好[name]"));
    assert_eq!(page.rows[1].text.as_deref(), Some("再见"));
    assert!(page.rows.iter().all(|row| {
        row.issues
            .iter()
            .any(|issue| issue.code == ISSUE_UNENCODABLE_TRANSLATION)
    }));
    let failure = app
        .generate_patch(&id, None, false)
        .await
        .unwrap_err()
        .to_string();
    assert!(failure.contains("2 条无法用适配器的输出编码表示"));
    assert!(failure.contains("story · 1"));
    assert_eq!(app.task_state(&id).await.unwrap().patch_failure_unit_ids, ["1", "2"]);

    app.save_translation_edit(&id, "1", "你好[name]".into(), true)
        .await
        .unwrap_err();
    app.save_translation_edit(&id, "1", "Hello [name]".into(), true)
        .await
        .unwrap();
    assert_eq!(app.matching_text_ids(&id, &invalid).await.unwrap(), ["2"]);
    let row = app.workbench_row(&id, "1").await.unwrap();
    assert_eq!(row.model_text.as_deref(), Some("你好[name]"));
    assert!(row.reviewed);
    let selected = app
        .saved_translations(&id, Some(&["1".into()]), false)
        .await
        .unwrap();
    assert_eq!(selected["1"], "Hello [name]");
}

#[tokio::test]
async fn pages_from_saved_translations_match_a_disk_rebuild_and_keep_edits_separate() {
    let (_root, app, id, units) = fixture().await;
    let dir = app.project_directory(&id).unwrap();
    let mut edits = TranslationEdits::default();
    edits.entries.insert(
        "2".into(),
        TranslationEdit::new(&units[1], "简体中文", "回头见".into(), true),
    );
    edits.save(&dir).unwrap();
    let saved = app.saved_translations(&id, None, false).await.unwrap();
    assert_eq!(saved["2"], "回头见");
    let cached = app.workbenches.lock().await[&id].clone();
    assert!(cached.lock().await.page_key.is_some());
    let row = app.workbench_row(&id, "2").await.unwrap();
    assert_eq!(row.text.as_deref(), Some("回头见"));
    assert_eq!(row.model_text.as_deref(), Some("再见"));
    let pages = dir.join("workbench-v1/pages.bin");
    let index = dir.join("workbench-v1/pages.idx");
    let first = (
        std::fs::read(&pages).unwrap(),
        std::fs::read(&index).unwrap(),
    );
    app.workbenches.lock().await.remove(&id);
    std::fs::remove_file(&pages).unwrap();
    let row = app.workbench_row(&id, "2").await.unwrap();
    assert!(row.reviewed);
    assert_eq!(std::fs::read(&pages).unwrap(), first.0);
    assert_eq!(std::fs::read(&index).unwrap(), first.1);
}

#[tokio::test]
async fn previously_loaded_units_cannot_supply_pages_for_a_replaced_extraction() {
    use gamel10n_translation::files::{read_json, write_json};
    let (_root, app, id, _) = fixture().await;
    let _old = app.cached_analysis(&id).await.unwrap().unwrap();
    let native = app
        .project_directory(&id)
        .unwrap()
        .join("extraction/native.json");
    let mut stored: crate::StoredAnalysis = read_json(&native).unwrap();
    stored.extraction.units[1].source_text = "Different source".into();
    write_json(&native, &stored).unwrap();
    let (_, state) = app.workbench(&id).await.unwrap();
    assert!(state.lock().await.page_key.is_none());
    let row = app.workbench_row(&id, "2").await.unwrap();
    assert_eq!(row.unit.source_text, "Different source");
    assert!(row.text.is_none());
}

#[tokio::test]
async fn concurrent_readers_migrate_once_and_refresh_after_new_translations() {
    let (root, app, id, units) = fixture().await;
    let directory = app.project_directory(&id).unwrap();
    let data = directory.join("workbench-v1/pages.bin");
    let record = directory.join("project-migrations.json");
    let interrupted = directory.join("workbench-v1/.workbench-build-interrupted");
    std::fs::create_dir_all(interrupted.parent().unwrap()).unwrap();
    std::fs::write(&interrupted, b"partial").unwrap();
    let other = Application::open(root.path().join("data"), &crate::ToolPaths::new("missing"))
        .await
        .unwrap();
    let (first, second) = tokio::join!(app.workbench_row(&id, "2"), other.workbench_row(&id, "2"));
    for row in [first, second] {
        assert_eq!(row.unwrap().text.as_deref(), Some("再见"));
    }
    let committed = std::fs::metadata(&record).unwrap().modified().unwrap();
    assert!(!interrupted.exists());
    let saved = app.saved_translations(&id, None, false).await.unwrap();
    assert_eq!(saved["2"], "再见");
    let policy = policy(&app.open_project(&id).await.unwrap().settings);
    let key = memory_key(&units[1], &policy);
    let mut memory = TranslationMemory::load(directory.join("memory"), None).unwrap();
    memory
        .store_batch(vec![(
            key,
            gamel10n_translation::storage::MemoryEntry {
                key: None,
                source_text: units[1].source_text.clone(),
                context: units[1].context.clone(),
                translation: "明天再见".into(),
                provider: "test".into(),
                created_at: gamel10n_translation::storage::now(),
            },
        )])
        .unwrap();
    assert_eq!(
        app.workbench_row(&id, "2").await.unwrap().text.as_deref(),
        Some("明天再见")
    );
    app.save_project_settings(&id, serde_json::json!({"targetLanguage": "English"}))
        .await
        .unwrap();
    assert!(app.workbench_row(&id, "2").await.unwrap().text.is_none());
    assert_eq!(
        std::fs::metadata(&record).unwrap().modified().unwrap(),
        committed
    );

    // Older clients must preserve a later format, including when its index needs repair.
    let bytes = std::fs::read(&data).unwrap();
    std::fs::write(&record, br#"{"version": 3}"#).unwrap();
    std::fs::remove_file(directory.join("workbench-v1/pages.idx")).unwrap();
    assert!(app.workbench_row(&id, "2").await.is_err());
    assert_eq!(std::fs::read(&data).unwrap(), bytes);
    assert_eq!(std::fs::read(&record).unwrap(), br#"{"version": 3}"#);
}

#[tokio::test]
async fn reopening_pages_checks_the_game_markers_that_control_resource_compatibility() {
    use gamel10n_translation::files::{read_json, write_json};
    let (root, app, id, _) = fixture().await;
    let native = app
        .project_directory(&id)
        .unwrap()
        .join("extraction/native.json");
    let mut stored: crate::StoredAnalysis = read_json(&native).unwrap();
    stored.adapter = Some(crate::ExtractionAdapter::Native {
        format: "KirikiriKs".into(),
    });
    stored.resource_files = vec!["data/story.ks".into(), "other.ks".into()];
    stored.extraction.units[0].resource_path = stored.resource_files[0].clone();
    for unit in &mut stored.extraction.units[1..] {
        unit.resource_path = stored.resource_files[1].clone();
    }
    write_json(&native, &stored).unwrap();
    let (_, cached) = app.workbench(&id).await.unwrap();
    assert!(cached.lock().await.page_key.is_some());
    assert_eq!(
        app.workbench_page(&id, &Default::default(), 0, 100)
            .await
            .unwrap()
            .total,
        3
    );
    let runtime = root.path().join("game/tyrano");
    std::fs::create_dir_all(runtime.join("plugins/kag")).unwrap();
    std::fs::write(runtime.join("tyrano.js"), []).unwrap();
    std::fs::write(runtime.join("plugins/kag/kag.js"), []).unwrap();
    app.invalidate_paged_workbench(&id);
    assert_eq!(
        app.matching_text_ids(&id, &Default::default())
            .await
            .unwrap(),
        ["2", "3"]
    );
    drop(app);
    let reopen = Application::open(root.path().join("data"), &crate::ToolPaths::new("missing"))
        .await
        .unwrap();
    assert_eq!(
        reopen
            .matching_text_ids(&id, &Default::default())
            .await
            .unwrap(),
        ["2", "3"]
    );
    drop(reopen);
    std::fs::remove_file(runtime.join("tyrano.js")).unwrap();
    let reopen = Application::open(root.path().join("data"), &crate::ToolPaths::new("missing"))
        .await
        .unwrap();
    assert_eq!(
        reopen
            .matching_text_ids(&id, &Default::default())
            .await
            .unwrap(),
        ["1", "2", "3"]
    );
}
