use super::{pagination::paginated_story, *};

#[tokio::test]
async fn terminology_impact_keeps_extraction_order_and_ignores_filtered_view() {
    use crate::workbench::page_file::SIZE;
    use gamel10n_translation::files::{read_json, write_json};

    let (_root, app, id, _) = paginated_story().await;
    let dir = app.project_directory(&id).unwrap();
    let path = dir.join("extraction/native.json");
    let mut stored: crate::StoredAnalysis = read_json(&path).unwrap();
    let units = &mut stored.extraction.units;
    units[1].source_text = "Good morning".into();
    units[SIZE - 1].speaker = Some("Alice".into());
    units[SIZE].context = "Alice's room".into();
    units[SIZE + 1].source_text = "alice".into();
    units[SIZE + 2].source_text = "Alice".into();
    let mut edits = TranslationEdits::default();
    let language = &policy(&Value::Null).target_language;
    let candidate = &units[SIZE + 2];
    edits.candidates.insert(
        candidate.id.clone(),
        TranslationEdit::new(candidate, language, "候选".into(), false),
    );
    edits.entries.insert(
        candidate.id.clone(),
        TranslationEdit::new(&units[0], language, "旧校对".into(), true),
    );
    edits.save(&dir).unwrap();
    write_json(&path, &stored).unwrap();
    for i in [SIZE, 1, SIZE + 1, SIZE - 1] {
        app.save_translation_edit(&id, &i.to_string(), "校对".into(), false)
            .await
            .unwrap();
    }
    let filter = WorkbenchFilter {
        status: "missing".into(),
        ..Default::default()
    };
    app.workbench_page(&id, &filter, 0, 10).await.unwrap();
    let result = app
        .save_project_settings_with_terminology_impact(
            &id,
            serde_json::json!({"terminology": "Good morning=早安\nAlice=爱丽丝"}),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        result.affected_unit_ids,
        [1, SIZE - 1, SIZE].map(|i| i.to_string())
    );
    assert!(app.resident_analysis(&id).await.is_none());
    assert!(!app.workbenches.lock().await.contains_key(&id));
    let page = app.workbench_page(&id, &filter, 0, 1).await.unwrap();
    assert_eq!(page.summary.translated, 4);
}

#[tokio::test]
async fn saving_terminology_without_pages_does_not_retain_the_old_workbench() {
    let (_root, app, id, _) = fixture().await;
    let dir = app.project_directory(&id).unwrap();
    assert!(!dir.join("workbench-v1/pages.bin").exists());
    let saved = app
        .merge_project_terminology(&id, &[("Goodbye".into(), "再会".into())])
        .await
        .unwrap();
    assert_eq!(saved.affected_unit_ids, ["2"]);
    assert!(app.resident_analysis(&id).await.is_none());
    assert!(!app.workbenches.lock().await.contains_key(&id));
    let page = app
        .workbench_page(&id, &Default::default(), 0, 3)
        .await
        .unwrap();
    assert_eq!(page.summary.translated, 1);
    assert!(page.rows[1].text.is_none());
}

#[tokio::test]
async fn damaged_last_page_discards_partial_impact_and_retries_from_source() {
    use crate::workbench::page_file::SIZE;
    let (_root, app, id, _) = paginated_story().await;
    let keys = [1, SIZE + 1].map(|i| i.to_string());
    for key in &keys {
        app.save_translation_edit(&id, key, "校对".into(), false)
            .await
            .unwrap();
    }
    let path = app
        .project_directory(&id)
        .unwrap()
        .join("workbench-v1/pages.bin");
    let mut bytes = std::fs::read(&path).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    std::fs::write(&path, bytes).unwrap();

    let result = app
        .save_project_terminology_with_impact(&id, "line=行".into())
        .await
        .unwrap();
    assert_eq!(result.affected_unit_ids, keys);
    assert!(app.resident_analysis(&id).await.is_none());
    let last = app.workbench_row(&id, &keys[1]).await.unwrap();
    assert_eq!(last.text.as_deref(), Some("校对"));
}

#[tokio::test]
async fn failed_impact_read_leaves_the_policy_and_missing_pages_untouched() {
    let (_root, app, id, units) = fixture().await;
    let project = app.store.get(&id).await.unwrap();
    let key = memory_key(&units[1], &policy(&project.settings));
    let dir = app.project_directory(&id).unwrap();
    let shard = dir.join(MEMORY_DIR).join(format!("{}.json", &key[..2]));
    std::fs::write(shard, b"{").unwrap();
    app.save_project_terminology_with_impact(&id, "Goodbye=再会".into())
        .await
        .unwrap_err();
    assert_eq!(app.store.get(&id).await.unwrap().settings, project.settings);
    assert!(!dir.join("workbench-v1").exists());
}

#[tokio::test]
async fn saving_terminology_before_extraction_can_correct_invalid_settings() {
    let (_root, app, id, _) = fixture().await;
    let dir = app.project_directory(&id).unwrap();
    std::fs::remove_file(dir.join("extraction/native.json")).unwrap();
    app.save_project_settings(&id, serde_json::json!({"terminology": "old=one\nold=two"}))
        .await
        .unwrap();
    let saved = app
        .save_project_terminology_with_impact(&id, "old=新".into())
        .await
        .unwrap();
    assert_eq!(saved.changed_terms, ["old"]);
    assert!(saved.affected_unit_ids.is_empty());
}

#[tokio::test]
async fn only_a_committed_policy_change_releases_the_previous_workbench() {
    let (_root, app, id, _) = fixture().await;
    let (analysis, state) = app.workbench(&id).await.unwrap();
    let old = Arc::downgrade(&state);
    drop(state);
    app.save_project_settings(&id, serde_json::json!({"batchSize": 5}))
        .await
        .unwrap();
    let updates = serde_json::json!({"terminology":"scene=场景", "batchSize":0});
    app.save_project_settings_with_terminology_impact(&id, updates)
        .await
        .unwrap_err();
    assert!(old.upgrade().is_some());
    let result = app
        .save_project_terminology_with_impact(&id, "scene=场景".into())
        .await
        .unwrap();
    assert_eq!(result.affected_unit_ids, ["1", "2"]);
    assert!(old.upgrade().is_none());
    assert!(Arc::ptr_eq(
        &analysis,
        &app.resident_analysis(&id).await.unwrap()
    ));
    let page = app
        .workbench_page(&id, &Default::default(), 0, 3)
        .await
        .unwrap();
    assert_eq!(page.summary.translated, 0);
}

#[tokio::test]
async fn terminology_impact_uses_the_live_preview_instead_of_committed_pages() {
    let (_root, app, id, units) = fixture().await;
    let mut preview = units[1].clone();
    preview.id = "preview".into();
    assert!(app.workbench_row(&id, "2").await.unwrap().text.is_some());
    let _task = app.begin(&id, crate::task_op::ADAPT, "适配").await.unwrap();
    app.publish_translation_preview(
        &id,
        Arc::new(gamel10n_engines::protocol::ExtractionResult {
            units: vec![preview],
            warnings: vec![],
        }),
    )
    .await;
    let saved = app
        .merge_project_terminology(&id, &[("Goodbye".into(), "再会".into())])
        .await
        .unwrap();
    assert_eq!(saved.affected_unit_ids, ["preview"]);
}
