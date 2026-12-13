use super::*;
pub(super) async fn fixture() -> (tempfile::TempDir, Application, String, Vec<TranslationUnit>) {
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    std::fs::create_dir(&game).unwrap();
    let app = Application::open(
        root.path().join("data"),
        &crate::ToolPaths::new(root.path().join("tools")),
    )
    .await
    .unwrap();
    let project = app.add_project(&game).await.unwrap();
    let units = vec![
        TranslationUnit {
            id: "1".into(),
            resource_path: "story".into(),
            locator: "1".into(),
            source_text: "Hello [name]".into(),
            context: "scene".into(),
            speaker: None,
            kind: "dialogue".into(),
            protected_tokens: None,
            shared_text_group: None,
        },
        TranslationUnit {
            id: "2".into(),
            resource_path: "story".into(),
            locator: "2".into(),
            source_text: "Goodbye".into(),
            context: "scene".into(),
            speaker: None,
            kind: "dialogue".into(),
            protected_tokens: None,
            shared_text_group: None,
        },
        TranslationUnit {
            id: "3".into(),
            resource_path: "menu".into(),
            locator: "3".into(),
            source_text: "Option".into(),
            context: "scene".into(),
            speaker: None,
            kind: "choice".into(),
            protected_tokens: None,
            shared_text_group: None,
        },
    ];
    let directory = app.project_directory(&project.id).unwrap();
    gamel10n_translation::files::write_json(
        &directory.join("extraction/native.json"),
        &crate::StoredAnalysis {
            schema_version: 1,
            coverage_pending: false,
            format: "test".into(),
            source_directory: game,
            resource_files: Vec::new(),
            source_hashes: BTreeMap::new(),
            adapter: None,
            probe: None,
            fixed_output_encoding: None,
            extraction: gamel10n_engines::protocol::ExtractionResult {
                units: units.clone(),
                warnings: Vec::new(),
            },
        },
    )
    .unwrap();
    let policy = policy(&project.settings);
    let mut memory = TranslationMemory::load(directory.join("memory"), None).unwrap();
    memory
        .store_batch(
            units[..2]
                .iter()
                .zip(["你好[name]", "再见"])
                .map(|(unit, text)| {
                    (
                        memory_key(unit, &policy),
                        gamel10n_translation::storage::MemoryEntry {
                            key: None,
                            source_text: unit.source_text.clone(),
                            context: unit.context.clone(),
                            translation: text.into(),
                            provider: "test".into(),
                            created_at: gamel10n_translation::storage::now(),
                        },
                    )
                })
                .collect(),
        )
        .unwrap();
    (root, app, project.id, units)
}

#[tokio::test]
async fn cold_patch_selections_keep_edits_and_conflicts_out_of_the_full_cache() {
    let (_root, app, id, units) = fixture().await;
    let mut edits = TranslationEdits::default();
    edits.entries.insert(
        "2".into(),
        TranslationEdit::new(&units[1], "简体中文", "回头见".into(), true),
    );
    edits.save(&app.project_directory(&id).unwrap()).unwrap();

    let selected = ["2".into(), "2".into()];
    let expected = BTreeMap::from([("2".into(), "回头见".into())]);
    assert_eq!(
        app.saved_translations(&id, Some(&selected), true)
            .await
            .unwrap(),
        expected
    );
    app.check_patch_copies(&id, &expected).await.unwrap();
    let conflict = app
        .check_patch_copies(&id, &BTreeMap::from([("1".into(), "不同[name]".into())]))
        .await
        .unwrap_err();
    assert!(matches!(conflict, CoreError::PatchTextLocation { unit_ids, .. } if unit_ids == ["1"]));
    for stale in [vec![], vec!["2".into(), "absent".into()]] {
        let error = app
            .saved_translations(&id, Some(&stale), false)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("选区为空或已失效"));
    }
    assert!(!app.workbenches.lock().await.contains_key(&id));
    let all = app.saved_translations(&id, None, false).await.unwrap();
    assert_eq!(all["1"], "你好[name]");
    assert_eq!(all["2"], "回头见");
    assert_eq!(
        app.saved_translations(&id, Some(&selected), true)
            .await
            .unwrap(),
        expected
    );
}

#[tokio::test]
async fn patch_selection_does_not_read_unrelated_memory_shards() {
    let (_root, app, id, units) = fixture().await;
    let policy = policy(&app.store.get(&id).await.unwrap().settings);
    let key = memory_key(&units[0], &policy);
    let other = memory_key(&units[1], &policy);
    assert_ne!(&key[..2], &other[..2]);
    let dir = app.project_directory(&id).unwrap().join(MEMORY_DIR);
    std::fs::write(dir.join(format!("{}.json", &other[..2])), b"{").unwrap();
    let saved = app
        .saved_translations(&id, Some(&["1".into()]), false)
        .await
        .unwrap();
    assert_eq!(saved["1"], "你好[name]");
    assert!(app.saved_translations(&id, None, false).await.is_err());
}

#[test]
fn glossary_uses_existing_equal_sign_and_preserves_values() {
    assert_eq!(
        parse_terminology(&Value::String("Alice=艾丽丝\n key = a=b\n".into())),
        BTreeMap::from([
            ("Alice".into(), "艾丽丝".into()),
            ("key".into(), "a=b".into())
        ])
    );
}
#[tokio::test]
async fn candidate_only_row_can_be_found_and_adopted_from_an_old_snapshot() {
    let (_root, app, id, units) = fixture().await;
    let unit = &units[2];
    let mut edits = TranslationEdits::default();
    edits.candidates.insert(
        unit.id.clone(),
        TranslationEdit::new(unit, "简体中文", "选项".into(), false),
    );
    edits.save(&app.project_directory(&id).unwrap()).unwrap();
    let filter = WorkbenchFilter {
        status: "candidate".into(),
        ..Default::default()
    };
    assert_eq!(
        app.matching_text_ids(&id, &filter).await.unwrap(),
        std::slice::from_ref(&unit.id)
    );
    app.adopt_candidate(&id, &unit.id).await.unwrap();
    let row = app.workbench_row(&id, &unit.id).await.unwrap();
    assert_eq!(row.text.as_deref(), Some("选项"));
    assert!(row.candidate.is_none());
}

#[tokio::test]
async fn untranslated_row_retains_old_edits_and_candidates_until_discarded() {
    let (_root, app, id, units) = fixture().await;
    let unit = &units[2];
    let language = &policy(&Value::Null).target_language;
    let mut edits = TranslationEdits::default();
    let mut old_unit = unit.clone();
    old_unit.source_text = "Previous source".into();
    edits.entries.insert(
        unit.id.clone(),
        TranslationEdit::new(&old_unit, language, "历史译文".into(), true),
    );
    edits.candidates.insert(
        unit.id.clone(),
        TranslationEdit::new(unit, language, "候选译文".into(), false),
    );
    edits.save(&app.project_directory(&id).unwrap()).unwrap();

    let row = app.workbench_row(&id, &unit.id).await.unwrap();
    assert!(row.text.is_none() && !row.reviewed);
    assert_eq!(row.previous_edit.as_deref(), Some("历史译文"));
    assert_eq!(row.candidate.as_deref(), Some("候选译文"));
    app.discard_candidate(&id, &unit.id).await.unwrap();
    assert_eq!(
        app.workbench_row(&id, &unit.id)
            .await
            .unwrap()
            .previous_edit
            .as_deref(),
        Some("历史译文")
    );
    app.undo_translation_edit(&id, &unit.id).await.unwrap();

    let _task = app.begin(&id, "translate", "翻译中").await.unwrap();
    let (_, workbench) = app.workbench(&id).await.unwrap();
    assert_eq!(workbench.lock().await.rows.len(), 2);
    let missing = WorkbenchFilter {
        status: "missing".into(),
        ..Default::default()
    };
    assert_eq!(
        app.matching_text_ids(&id, &missing).await.unwrap(),
        std::slice::from_ref(&unit.id)
    );
    assert!(app.workbench_row(&id, "absent").await.is_err());
    app.check_patch_copies(&id, &BTreeMap::from([(unit.id.clone(), "试译".into())]))
        .await
        .unwrap();
    app.save_translation_edit(&id, &unit.id, "新译文".into(), true)
        .await
        .unwrap();
    let conflict = app
        .check_patch_copies(&id, &BTreeMap::from([(unit.id.clone(), "试译".into())]))
        .await
        .unwrap_err();
    assert!(
        matches!(&conflict, CoreError::PatchTextLocation { unit_ids, .. } if unit_ids == std::slice::from_ref(&unit.id))
    );
    assert!(conflict.to_string().contains("译文「新译文」"));
    assert_eq!(
        app.saved_translations(&id, Some(std::slice::from_ref(&unit.id)), true)
            .await
            .unwrap()
            .get(&unit.id)
            .map(String::as_str),
        Some("新译文")
    );
}

#[tokio::test]
async fn proofreading_rejects_invalid_review_and_preserves_model_draft_on_undo() {
    let (_root, app, id, _) = fixture().await;
    app.save_translation_edit(&id, "1", "你好".into(), false)
        .await
        .unwrap();
    assert!(
        app.save_translation_edit(&id, "1", "你好".into(), true)
            .await
            .is_err()
    );
    assert_eq!(
        app.mark_reviewed(&id, &["1".into(), "2".into(), "3".into()], true)
            .await
            .unwrap(),
        1
    );
    let reviewed = app
        .matching_text_ids(
            &id,
            &WorkbenchFilter {
                status: "reviewed".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(reviewed, vec!["2"]);
    assert!(
        app.saved_translations(&id, Some(&["1".into()]), false)
            .await
            .is_err()
    );
    app.undo_translation_edit(&id, "1").await.unwrap();
    let row = app.workbench_row(&id, "1").await.unwrap();
    assert_eq!(row.text.as_deref(), Some("你好[name]"));
    assert!(!row.edited);
    assert!(row.issues.is_empty());
}
#[tokio::test]
async fn review_uses_saved_edits_and_skips_invalid_previously_reviewed_text() {
    let (_root, app, id, units) = fixture().await;
    let directory = app.project_directory(&id).unwrap();
    let language = policy(&Value::Null).target_language;
    let mut saved = TranslationEdits::default();
    let invalid = TranslationEdit::new(&units[0], &language, "缺少占位符".into(), true);
    saved.entries.insert(units[0].id.clone(), invalid.clone());
    saved.save(&directory).unwrap();

    let keys = ["1".to_owned(), "2".to_owned()];
    assert_eq!(app.mark_reviewed(&id, &keys, true).await.unwrap(), 1);
    assert_eq!(app.mark_reviewed(&id, &keys, false).await.unwrap(), 1);
    let edits = TranslationEdits::load(&directory).unwrap();
    assert_eq!(edits.entries["1"], invalid);
    assert_eq!(edits.entries["2"].text, "再见");
    assert!(!edits.entries["2"].reviewed);
    assert_eq!(edits.entries["2"].origin(), TranslationOrigin::Automatic);
}

#[tokio::test]
async fn failed_requests_keep_valid_translations_available_until_a_successful_request() {
    let (_root, app, id, units) = fixture().await;
    let failures: Vec<_> = units
        .iter()
        .map(|unit| gamel10n_translation::execution::RecordedIssue {
            code: "provider-error".into(),
            message: "请求超时".into(),
            unit_id: Some(unit.id.clone()),
            memory_key: Some(memory_key(unit, &policy(&Value::Null))),
        })
        .collect();
    gamel10n_translation::files::write_json(
        &app.project_directory(&id)
            .unwrap()
            .join("translation-errors.json"),
        &failures,
    )
    .unwrap();
    let filter = WorkbenchFilter {
        status: "failed".into(),
        ..Default::default()
    };
    let page = app.workbench_page(&id, &filter, 0, 100).await.unwrap();
    assert_eq!(page.total, 3);
    assert_eq!(page.summary.failed, 3);
    assert_eq!(page.summary.translated, 2);
    assert_eq!(page.summary.invalid, 0);
    assert_eq!(page.rows[0].text.as_deref(), Some("你好[name]"));
    assert_eq!(
        page.rows[0].failure.as_deref(),
        Some("上次翻译失败（当前已保存译文仍可使用）：请求超时")
    );
    assert_eq!(
        page.rows[2].failure.as_deref(),
        Some("上次翻译失败：请求超时")
    );
    assert_eq!(
        app.matching_text_ids(&id, &filter).await.unwrap(),
        vec!["1", "2", "3"]
    );

    app.save_translation_edit(&id, "1", "改译[name]".into(), false)
        .await
        .unwrap();
    assert_eq!(
        app.mark_reviewed(&id, &["2".into()], true).await.unwrap(),
        1
    );
    assert_eq!(
        app.matching_text_ids(&id, &filter).await.unwrap(),
        vec!["1", "2", "3"]
    );
    assert_eq!(
        app.saved_translations(&id, None, false).await.unwrap(),
        BTreeMap::from([
            ("1".into(), "改译[name]".into()),
            ("2".into(), "再见".into())
        ])
    );
    assert_eq!(
        app.saved_translations(&id, None, true).await.unwrap(),
        BTreeMap::from([("2".into(), "再见".into())])
    );

    let _task = app.begin(&id, "translate", "翻译中").await.unwrap();
    let (_, workbench) = app.workbench(&id).await.unwrap();
    workbench.lock().await.apply_progress(
        &gamel10n_translation::execution::TranslationProgress {
            stage: "翻译".into(),
            completed: 1,
            total: 1,
            cache_hits: 0,
            failed: 0,
            usage: Default::default(),
            message: "候选译文已保存".into(),
            units_per_second: None,
            provider_states: Vec::new(),
            updates: BTreeMap::from([("1".into(), "新候选[name]".into())]),
            failure_updates: BTreeMap::from([("1".into(), None)]),
        },
        &gamel10n_translation::execution::TranslationOptions {
            candidate_only: true,
            ..Default::default()
        },
    );
    let row = app.workbench_row(&id, "1").await.unwrap();
    assert!(row.failure.is_none());
    assert_eq!(row.text.as_deref(), Some("改译[name]"));
    assert_eq!(row.candidate.as_deref(), Some("新候选[name]"));
    assert_eq!(
        app.matching_text_ids(&id, &filter).await.unwrap(),
        vec!["2", "3"]
    );
}
#[tokio::test]
async fn empty_selection_does_not_open_extraction() {
    let (_root, app, id, _) = fixture().await;
    let directory = app.project_directory(&id).unwrap();
    std::fs::write(directory.join("extraction/native.json"), b"not JSON").unwrap();
    assert!(app.load_text_selection(&id).await.unwrap().is_empty());
    std::fs::write(directory.join("trial-selection.json"), b"[]").unwrap();
    assert!(app.load_text_selection(&id).await.unwrap().is_empty());

    // A nonempty saved selection must still be validated against the extraction.
    std::fs::write(directory.join("trial-selection.json"), b"[\"2\"]").unwrap();
    assert!(app.load_text_selection(&id).await.is_err());
}
#[tokio::test]
async fn selection_keeps_input_order_and_rejects_invalid_saves_on_disk_and_in_memory() {
    let (_root, app, id, _) = fixture().await;
    let path = app
        .project_directory(&id)
        .unwrap()
        .join("trial-selection.json");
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
        let selection = vec!["3".into(), "1".into(), "2".into()];
        app.save_text_selection(&id, &selection).await.unwrap();
        assert_eq!(app.load_text_selection(&id).await.unwrap(), selection);

        let bytes = br#"["3","missing","1","3","2"]"#;
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(app.load_text_selection(&id).await.unwrap(), selection);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        for invalid in [vec!["missing".into()], vec!["2".into(), "2".into()]] {
            assert!(app.save_text_selection(&id, &invalid).await.is_err());
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
    }
}
#[tokio::test]
async fn translation_origin_is_independent_of_review_and_overwrite_protection() {
    let (root, app, id, _) = fixture().await;
    let automatic = app.workbench_row(&id, "1").await.unwrap();
    assert_eq!(automatic.origin, TranslationOrigin::Automatic);
    app.save_translation_edit(&id, "1", automatic.text.unwrap(), true)
        .await
        .unwrap();
    let reviewed = app.workbench_row(&id, "1").await.unwrap();
    assert_eq!(reviewed.origin, TranslationOrigin::Automatic);
    assert!(reviewed.reviewed && reviewed.edited);
    app.mark_reviewed(&id, &["1".into(), "2".into()], true)
        .await
        .unwrap();
    assert_eq!(
        app.workbench_row(&id, "2").await.unwrap().origin,
        TranslationOrigin::Automatic
    );
    app.mark_reviewed(&id, &["1".into()], false).await.unwrap();
    assert_eq!(
        app.workbench_row(&id, "1").await.unwrap().origin,
        TranslationOrigin::Automatic
    );
    app.save_translation_edit(&id, "1", "人工修订[name]".into(), false)
        .await
        .unwrap();
    let manual = app.workbench_row(&id, "1").await.unwrap();
    assert_eq!(manual.origin, TranslationOrigin::Manual);
    assert!(manual.edited && !manual.reviewed);
    let filter = WorkbenchFilter {
        status: "manual".into(),
        ..Default::default()
    };
    assert_eq!(
        app.workbench_page(&id, &filter, 0, 100)
            .await
            .unwrap()
            .total,
        1
    );
    drop(app);
    let app = Application::open(root.path().join("data"), &crate::ToolPaths::new("missing"))
        .await
        .unwrap();
    assert_eq!(
        app.workbench_row(&id, "1").await.unwrap().origin,
        TranslationOrigin::Manual
    );
    assert_eq!(
        app.workbench_row(&id, "2").await.unwrap().origin,
        TranslationOrigin::Automatic
    );
}

#[tokio::test]
async fn legacy_edits_keep_unknown_origin_while_generated_candidates_remain_automatic() {
    let (root, app, id, units) = fixture().await;
    let directory = app.project_directory(&id).unwrap();
    let language = policy(&Value::Null).target_language;
    let mut edits = TranslationEdits::default();
    let mut legacy = serde_json::to_value(TranslationEdit::new(
        &units[0],
        &language,
        "历史译文[name]".into(),
        true,
    ))
    .unwrap();
    legacy.as_object_mut().unwrap().remove("origin");
    edits
        .entries
        .insert("1".into(), serde_json::from_value(legacy).unwrap());
    let mut candidate = TranslationEdit::new(&units[1], &language, "新的自动候选".into(), false);
    candidate.origin = TranslationOrigin::Unknown;
    candidate.is_generated = true;
    edits.candidates.insert("2".into(), candidate);
    edits.save(&directory).unwrap();
    let legacy = app.workbench_row(&id, "1").await.unwrap();
    assert_eq!(legacy.origin, TranslationOrigin::Unknown);
    app.save_translation_edit(&id, "1", legacy.text.unwrap(), true)
        .await
        .unwrap();
    assert_eq!(
        app.workbench_row(&id, "1").await.unwrap().origin,
        TranslationOrigin::Unknown
    );
    app.adopt_candidate(&id, "2").await.unwrap();
    let adopted = app.workbench_row(&id, "2").await.unwrap();
    assert_eq!(adopted.origin, TranslationOrigin::Automatic);
    assert!(adopted.edited && !adopted.reviewed);
    drop(app);
    let app = Application::open(root.path().join("data"), &crate::ToolPaths::new("missing"))
        .await
        .unwrap();
    assert_eq!(
        app.workbench_row(&id, "1").await.unwrap().origin,
        TranslationOrigin::Unknown
    );
    assert_eq!(
        app.workbench_row(&id, "2").await.unwrap().origin,
        TranslationOrigin::Automatic
    );
}

#[tokio::test]
async fn manual_correction_and_review_keep_interrupted_retranslation_identity() {
    let (_root, app, id, units) = fixture().await;
    let directory = app.project_directory(&id).unwrap();
    let language = policy(&Value::Null).target_language;
    let mut edits = TranslationEdits::default();
    let mut generated = TranslationEdit::new(&units[0], &language, "新译文[name]".into(), false);
    generated.is_generated = true;
    generated.retranslation_id = Some("a".repeat(32));
    edits.entries.insert("1".into(), generated);
    edits.save(&directory).unwrap();
    app.save_translation_edit(&id, "1", "校对译文[name]".into(), false)
        .await
        .unwrap();
    app.mark_reviewed(&id, &["1".into()], true).await.unwrap();
    let saved = TranslationEdits::load(&directory).unwrap();
    let edit = saved.find(&units[0], &language).unwrap();
    assert_eq!(
        edit.retranslation_id.as_deref(),
        Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
    );
    assert_eq!(edit.text, "校对译文[name]");
    assert!(edit.reviewed);
    assert!(!edit.is_generated);
}

mod pagination;
mod term_impact;
