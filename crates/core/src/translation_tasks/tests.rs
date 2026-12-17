use super::*;

async fn trial_fixture() -> (tempfile::TempDir, Application, String, TranslationOptions) {
    use gamel10n_translation::files::{hash_text, write_json};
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
    let units = ["Hello", "Goodbye"]
        .into_iter()
        .enumerate()
        .map(|(index, text)| {
            let line = index + 1;
            crate::TranslationUnit {
                id: format!("line-{line}"),
                resource_path: "story.txt".into(),
                locator: line.to_string(),
                source_text: text.into(),
                context: "opening".into(),
                speaker: None,
                kind: "dialogue".into(),
                protected_tokens: None,
                shared_text_group: None,
            }
        })
        .collect();
    write_json(
        &app.project_directory(&project.id)
            .unwrap()
            .join("extraction/native.json"),
        &crate::StoredAnalysis {
            schema_version: 2,
            coverage_pending: false,
            fixed_output_encoding: None,
            format: "fixture".into(),
            source_directory: game.clone(),
            resource_files: vec!["story.txt".into()],
            source_hashes: std::collections::BTreeMap::from([(
                "story.txt".into(),
                hash_text("Hello\nGoodbye"),
            )]),
            adapter: None,
            probe: None,
            extraction: gamel10n_engines::protocol::ExtractionResult {
                units,
                warnings: vec![],
            },
        },
    )
    .unwrap();
    app.save_translation_edit(&project.id, "line-1", "你好".into(), true)
        .await
        .unwrap();
    // A changed snapshot must fail the build, after reusing the saved translation.
    std::fs::write(game.join("story.txt"), "changed source").unwrap();
    let options = TranslationOptions {
        unit_ids: Some(vec!["line-1".into()]),
        build_patch_after: true,
        ..Default::default()
    };
    (root, app, project.id, options)
}

#[tokio::test]
async fn project_primary_apis_receive_distinct_requests_concurrently() {
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
    };
    let (_root, app, project, _) = trial_fixture().await;
    let first = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let second = TcpListener::bind("127.0.0.1:0").await.unwrap();
    for (id, listener) in [("first", &first), ("second", &second)] {
        app.save_api_profile(
            crate::settings::ApiProfile {
                id: id.into(),
                name: id.into(),
                model: id.into(),
                endpoint: format!("http://{}/v1", listener.local_addr().unwrap()),
                protocol: "ChatCompletions".into(),
                translation_format: crate::settings::FORMAT_PLAIN_TEXT.into(),
                max_concurrency: Some(1),
                ..Default::default()
            },
            None,
            false,
        )
        .await
        .unwrap();
    }
    app.save_project_settings(
        &project,
        serde_json::json!({
            "translationProfileIds": ["first", "second", "unused"],
            "translationPrimaryProfileCount": 2
        }),
    )
    .await
    .unwrap();
    let options = TranslationOptions {
        unit_ids: Some(vec!["line-1".into(), "line-2".into()]),
        retranslation_id: Some("a".repeat(32)),
        ..Default::default()
    };
    let respond = async {
        // Hold both connections open before answering either API.
        let ((first, _), (second, _)) = tokio::try_join!(first.accept(), second.accept()).unwrap();
        for stream in [first, second] {
            let mut reader = BufReader::new(stream);
            let mut length = None;
            loop {
                let mut header = String::new();
                assert!(reader.read_line(&mut header).await.unwrap() > 0);
                if header == "\r\n" {
                    break;
                }
                if let Some((name, value)) = header.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = Some(value.trim().parse().unwrap());
                }
            }
            let mut request = vec![0; length.unwrap()];
            reader.read_exact(&mut request).await.unwrap();
            let request: Value = serde_json::from_slice(&request).unwrap();
            let source = request["messages"].as_array().unwrap().last().unwrap()["content"]
                .as_str()
                .unwrap();
            let translation = if source.contains("Hello") {
                "你好呀"
            } else {
                assert!(source.contains("Goodbye"), "{source}");
                "再见啦"
            };
            let body = serde_json::json!({"choices":[{"finish_reason":"stop","message":{"content":translation}}]}).to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            reader
                .get_mut()
                .write_all(response.as_bytes())
                .await
                .unwrap();
        }
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(8), async {
        tokio::join!(app.translate_project(&project, options), respond)
    })
    .await
    .unwrap();
    let result = result.unwrap();
    assert_eq!((result.completed, result.failed), (2, 0));
    assert_eq!(result.translations["line-1"], "你好呀");
    assert_eq!(result.translations["line-2"], "再见啦");
}

#[test]
fn original_translation_scope_restores_selection_and_retranslation_task() {
    let scope:TranslationScope=serde_json::from_str(r#"{"unitIds":["original-id"],"buildPatchAfter":true,"completed":false,"retranslationId":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#).unwrap();
    let options = scope.options();
    assert_eq!(options.unit_ids, Some(vec!["original-id".into()]));
    assert!(options.build_patch_after);
    assert!(!options.install_patch_after);
    assert_eq!(options.retranslation_id, Some("a".repeat(32)));
    let persisted =
        serde_json::to_value(TranslationScope::from_options(options.clone(), None, false)).unwrap();
    assert_eq!(persisted["unitIds"][0], "original-id");
    assert_eq!(persisted["buildPatchAfter"], true);
    assert_eq!(persisted["installPatchAfter"], false);
    assert_eq!(persisted["completed"], false);

    let mut install_options = options;
    install_options.install_patch_after = true;
    let roundtrip: TranslationScope = serde_json::from_value(
        serde_json::to_value(TranslationScope::from_options(install_options, None, false)).unwrap(),
    )
    .unwrap();
    assert!(roundtrip.options().install_patch_after);
    assert!(roundtrip.options().build_patch_after);
}

#[tokio::test]
async fn queued_translation_can_cancel_before_loading_sources_and_resume_later() {
    let (root, app, id, mut options) = trial_fixture().await;
    options.build_patch_after = false;
    let extraction = app
        .project_directory(&id)
        .unwrap()
        .join("extraction/native.json");
    let original = std::fs::read(&extraction).unwrap();
    drop(app);
    let app = Application::open(
        root.path().join("data"),
        &crate::ToolPaths::new(root.path().join("tools")),
    )
    .await
    .unwrap();
    app.save_concurrency(1).await.unwrap();
    let token = CancellationToken::new();
    let permit = app.translation_permit(&token).await.unwrap();
    // Loading while queued would fail before cancellation reaches the waiting task.
    std::fs::write(&extraction, b"invalid extraction JSON").unwrap();
    let review = app.begin_review(&id).await.unwrap();
    let mut events = app.subscribe();
    let run = app.translate_project(&id, options.clone());
    tokio::pin!(run);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            tokio::select! {
                event = events.recv() => {
                    if let crate::AppEvent::TaskChanged(state) = event.unwrap()
                        && state.running
                    {
                        break;
                    }
                }
                result = &mut run => panic!("queued task loaded sources: {result:?}"),
            }
        }
    })
    .await
    .unwrap();
    app.cancel(&id).await;
    let result = tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .unwrap();
    assert!(matches!(
        result,
        Err(CoreError::Engine(gamel10n_engines::EngineError::Cancelled))
    ));
    assert!(!app.task_state(&id).await.unwrap().running);
    let paused = app.translation_scope(&id).await.unwrap().unwrap();
    assert!(!paused.completed);
    let task_id = paused.task_id.unwrap();

    std::fs::write(&extraction, original).unwrap();
    drop(permit);
    let resumed = app.resume_translation(&id, true).await.unwrap();
    assert_eq!((resumed.completed, resumed.cache_hits), (1, 1));
    assert_eq!(resumed.translations["line-1"], "你好");
    assert!(!review.is_cancelled());
    assert!(app.review_running(&id));
    app.cancel_review(&id);
    assert!(review.is_cancelled());
    app.finish_review(&id, Err("cancelled".into()))
        .await
        .unwrap();
    assert_eq!(app.task_state(&id).await.unwrap().succeeded, Some(true));
    let completed = app.translation_scope(&id).await.unwrap().unwrap();
    assert!(completed.completed);
    assert_eq!(completed.task_id, Some(task_id));
    app.translate_project(&id, options).await.unwrap();
    let next = app.translation_scope(&id).await.unwrap().unwrap();
    assert_ne!(next.task_id.unwrap(), task_id);
}

#[tokio::test]
async fn a_committed_translation_cannot_resume_on_a_live_preview() {
    let (_root, app, id, mut options) = trial_fixture().await;
    options.build_patch_after = false;
    let task_id = Some(uuid::Uuid::new_v4());
    app.save_translation_scope(&id, TranslationScope::from_options(options, task_id, false))
        .await
        .unwrap();
    let recognition = app.begin(&id, task_op::ADAPT, "正在识别。").await.unwrap();
    let analysis = app.cached_analysis(&id).await.unwrap().unwrap();
    app.publish_translation_preview(&id, Arc::new(analysis.extraction().clone()))
        .await;
    assert!(matches!(
        app.resume_translation(&id, false).await,
        Err(CoreError::ProjectBusy)
    ));
    let saved = app.translation_scope(&id).await.unwrap().unwrap();
    assert_eq!(saved.task_id, task_id);
    assert!(saved.preview_slot.is_none() && !saved.completed);
    app.finish(&id, task_op::ADAPT, Err("暂停".into()))
        .await
        .unwrap();
    drop(recognition);
    assert_eq!(
        app.resume_translation(&id, true)
            .await
            .unwrap()
            .translations["line-1"],
        "你好"
    );
}

#[tokio::test]
async fn preview_translation_resumes_its_original_input_and_preserves_recognition_state() {
    use gamel10n_translation::storage::memory_key;
    let (root, app, id, _) = trial_fixture().await;
    let directory = app.project_directory(&id).unwrap();
    let mut final_analysis: crate::application::ResidentAnalysis =
        read_json(&directory.join("extraction/native.json")).unwrap();
    let mut early = (*final_analysis.extraction).clone();
    let mut extra = early.units[1].clone();
    extra.id = "early-only".into();
    early.units.push(extra);
    let policy = crate::workbench::policy(&app.open_project(&id).await.unwrap().settings);
    let key = memory_key(&early.units[1], &policy);
    let receipt = "a".repeat(64);
    write_json(&directory.join("translation-execution.json"), &serde_json::json!({"pending":{(receipt.clone()):{
        "request":{"requestKey":receipt,"provider":"local","sentAt":"2026-01-01T00:00:00Z","units":[{"id":"line-2","memoryKey":key}]},
        "response":{"translations":{"line-2":"再见"},"usage":{"inputTokens":1,"outputTokens":1}}
    }}})).unwrap();

    let recognition = app.begin(&id, "adapt", "正在识别。").await.unwrap();
    app.publish_translation_preview(&id, Arc::new(early)).await;
    let page = app
        .workbench_page(&id, &Default::default(), 0, 10)
        .await
        .unwrap();
    assert_eq!(page.total, 3);
    assert!(matches!(
        app.save_translation_edit(&id, "line-2", "修改".into(), false)
            .await,
        Err(CoreError::ProjectBusy)
    ));
    assert!(matches!(
        app.generate_patch(&id, None, false).await,
        Err(CoreError::ProjectBusy)
    ));

    app.save_concurrency(1).await.unwrap();
    let permit = app
        .translation_permit(&CancellationToken::new())
        .await
        .unwrap();
    let host = app.clone();
    let project = id.clone();
    let translation = tokio::spawn(async move {
        host.translate_project(&project, TranslationOptions::default())
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while app
            .translation_scope(&id)
            .await
            .unwrap()
            .is_none_or(|scope| scope.preview_slot.is_none())
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(matches!(
        app.translate_project(&id, Default::default()).await,
        Err(CoreError::ProjectBusy)
    ));
    assert_eq!(app.task_state(&id).await.unwrap().operation, "adapt");
    app.cancel_preview_translation(&id).await;
    assert!(translation.await.unwrap().is_err());
    assert!(!recognition.is_cancelled());
    drop(permit);

    let units = &mut Arc::make_mut(&mut final_analysis.extraction).units;
    units[1].context = "another scene".into();
    let mut added = units[1].clone();
    added.id = "later-only".into();
    added.source_text = "More".into();
    units.push(added);
    app.commit_analysis(&id, final_analysis).await.unwrap();
    app.finish(&id, "adapt", Ok("识别完成。".into()))
        .await
        .unwrap();
    drop(recognition);
    drop(app);

    let app = Application::open(
        root.path().join("data"),
        &crate::ToolPaths::new(root.path().join("tools")),
    )
    .await
    .unwrap();
    let snapshot = app.project_snapshot(&id).await.unwrap();
    assert!(snapshot.preview_translation_resumable);
    let result = app.resume_translation(&id, true).await.unwrap();
    assert_eq!(result.total, 3);
    assert_eq!(result.translations["early-only"], "再见");
    assert_eq!(result.translations["line-1"], "你好");
    let page = app
        .workbench_page(&id, &Default::default(), 0, 10)
        .await
        .unwrap();
    assert_eq!((page.summary.translated, page.summary.reviewed), (1, 1));
    assert!(
        app.workbench_row(&id, "line-2")
            .await
            .unwrap()
            .text
            .is_none()
    );
    assert!(
        app.workbench_row(&id, "later-only")
            .await
            .unwrap()
            .text
            .is_none()
    );
    assert_eq!(app.task_state(&id).await.unwrap().operation, "adapt");
    assert!(
        !app.project_snapshot(&id)
            .await
            .unwrap()
            .preview_translation_resumable
    );
}

#[tokio::test]
async fn recognition_can_commit_while_a_preview_request_is_in_flight() {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    let (_root, app, id, _) = trial_fixture().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut profile = app
        .settings()
        .await
        .unwrap()
        .api_configuration
        .profiles
        .remove(0);
    profile.endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    app.save_api_profile(profile, None, false).await.unwrap();

    let mut analysis: crate::application::ResidentAnalysis = read_json(
        &app.project_directory(&id)
            .unwrap()
            .join("extraction/native.json"),
    )
    .unwrap();
    let mut same = analysis.extraction.units[1].clone();
    same.id = "same-input".into();
    Arc::make_mut(&mut analysis.extraction).units.push(same);
    let _task = app.begin(&id, "adapt", "识别资源").await.unwrap();
    app.publish_translation_preview(&id, Arc::clone(&analysis.extraction))
        .await;

    let host = app.clone();
    let project = id.clone();
    let run =
        tokio::spawn(async move { host.translate_project(&project, Default::default()).await });
    let (mut connection, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
        .await
        .unwrap()
        .unwrap();
    let mut request = [0; 4096];
    assert!(connection.read(&mut request).await.unwrap() > 0);
    Arc::make_mut(&mut analysis.extraction).units[1].context = "another scene".into();
    app.commit_analysis(&id, analysis).await.unwrap();
    app.finish(&id, "adapt", Ok("识别完成。".into()))
        .await
        .unwrap();
    assert_eq!(app.task_state(&id).await.unwrap().operation, "translate");
    assert!(app.resident_analysis(&id).await.is_some());
    assert!(matches!(
        app.begin(&id, "build", "生成补丁").await,
        Err(CoreError::ProjectBusy)
    ));
    let initial = app
        .workbench_page(&id, &Default::default(), 0, 10)
        .await
        .unwrap();
    assert_eq!(initial.summary.translated, 1);

    let body = serde_json::json!({"choices":[{"finish_reason":"stop","message":{"content":r#"{"0":"再见"}"#}}]}).to_string();
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    connection.write_all(response.as_bytes()).await.unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!((result.completed, result.failed), (3, 0));
    assert!(app.resident_analysis(&id).await.is_none());
    assert!(!app.workbenches.lock().await.contains_key(&id));
    assert_eq!(
        app.workbench_row(&id, "same-input")
            .await
            .unwrap()
            .text
            .as_deref(),
        Some("再见")
    );
    assert!(
        app.workbench_row(&id, "line-2")
            .await
            .unwrap()
            .text
            .is_none()
    );
    assert!(app.workbench_row(&id, "line-1").await.unwrap().reviewed);
    assert_eq!(app.task_state(&id).await.unwrap().operation, "adapt");
}

#[tokio::test]
async fn auto_install_after_adaptation_requires_preview_translation_and_tracks_toggle_and_wait() {
    let (_root, app, id, _) = trial_fixture().await;
    let analysis = app
        .cached_analysis(&id)
        .await
        .unwrap()
        .unwrap()
        .extraction()
        .clone();
    let _task = app.begin(&id, "adapt", "正在适配").await.unwrap();
    app.publish_translation_preview(&id, Arc::new(analysis))
        .await;

    // Before translating any preview text, arming auto-install is rejected.
    let snapshot = app.project_snapshot(&id).await.unwrap();
    assert!(!snapshot.has_preview_translated);
    assert!(!snapshot.auto_install_after_adapt);
    assert!(
        app.set_auto_install_after_adaptation(&id, true)
            .await
            .is_err()
    );

    // Translating selected preview text enables arming and toggling.
    let run = app
        .translate_project(
            &id,
            TranslationOptions {
                unit_ids: Some(vec!["line-1".into()]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(run.completed, 1);
    let snapshot = app.project_snapshot(&id).await.unwrap();
    assert!(snapshot.has_preview_translated);
    assert!(!snapshot.auto_install_after_adapt);

    assert!(
        app.set_auto_install_after_adaptation(&id, true)
            .await
            .unwrap()
    );
    assert!(
        app.project_snapshot(&id)
            .await
            .unwrap()
            .auto_install_after_adapt
    );
    assert!(
        !app.set_auto_install_after_adaptation(&id, false)
            .await
            .unwrap()
    );
    assert!(
        !app.project_snapshot(&id)
            .await
            .unwrap()
            .auto_install_after_adapt
    );
    assert!(
        app.set_auto_install_after_adaptation(&id, true)
            .await
            .unwrap()
    );

    let plan = app.take_auto_install_plan(&id).await.unwrap();
    assert_eq!(
        plan,
        crate::application::PreviewTranslationTarget::Selected(std::collections::BTreeSet::from([
            "line-1".to_owned()
        ]))
    );
    assert!(!app.is_auto_install_armed(&id).await);
}

#[tokio::test]
async fn partial_trial_marks_task_failed_and_preserves_the_translation_scope() {
    let (_root, app, id, mut options) = trial_fixture().await;
    let directory = app.project_directory(&id).unwrap();
    let unit = app.workbench_row(&id, "line-2").await.unwrap().unit;
    let policy = crate::workbench::policy(&app.open_project(&id).await.unwrap().settings);
    let memory_key = gamel10n_translation::storage::memory_key(&unit, &policy);
    // A previous request was interrupted before its outcome was saved.
    gamel10n_translation::files::write_json(
        &directory.join("translation-execution.json"),
        &serde_json::json!({"pending": {"interrupted": {"request": {
            "requestKey": "interrupted", "provider": "unused", "sentAt": "2026-01-01T00:00:00Z",
            "units": [{"id": unit.id, "memoryKey": memory_key}]
        }}}}),
    )
    .unwrap();
    options.unit_ids = Some(vec!["line-1".into(), "line-2".into()]);
    options.retry_uncertain_requests = false;
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        app.translate_project(&id, options.clone()),
    )
    .await
    .unwrap()
    .unwrap();

    assert_eq!((result.completed, result.failed), (1, 1));
    assert_eq!(result.translations["line-1"], "你好");
    let state = app.task_state(&id).await.unwrap();
    assert!(!state.running);
    assert_eq!(state.operation, "translate");
    assert_eq!(state.succeeded, Some(false));
    let scope = app.translation_scope(&id).await.unwrap().unwrap();
    assert!(!scope.completed && scope.build_patch_after);
    assert_eq!(scope.unit_ids, options.unit_ids);
    assert!(!directory.join("patches").exists());
}

#[tokio::test]
async fn trial_build_failure_keeps_scope_resumable_without_retranslating() {
    let (_root, app, id, options) = trial_fixture().await;
    let mut events = app.subscribe();
    let first = tokio::time::timeout(Duration::from_secs(5), app.translate_project(&id, options))
        .await
        .unwrap()
        .unwrap_err();
    assert!(
        first.to_string().contains("已绑定的原始资源发生变化"),
        "{first}"
    );
    let mut states = Vec::new();
    let mut ended = Vec::new();
    while let Ok(event) = events.try_recv() {
        match event {
            crate::AppEvent::TaskChanged(state) => states.push(state),
            crate::AppEvent::OperationEnded(operation) => ended.push(operation),
            _ => {}
        }
    }
    assert_eq!(ended, [task_op::TRANSLATE]);
    assert!(
        states
            .iter()
            .filter(|state| !state.running)
            .all(|state| state.operation == "build")
    );
    assert_eq!(states.iter().filter(|state| !state.running).count(), 1);
    let scope = app.translation_scope(&id).await.unwrap().unwrap();
    assert!(!scope.completed && scope.build_patch_after);
    assert_eq!(scope.unit_ids, Some(vec!["line-1".into()]));
    let resumed = tokio::time::timeout(Duration::from_secs(5), app.resume_translation(&id, true))
        .await
        .unwrap()
        .unwrap_err();
    assert!(
        resumed.to_string().contains("已绑定的原始资源发生变化"),
        "{resumed}"
    );
    let state = app.task_state(&id).await.unwrap();
    assert_eq!(
        (state.operation.as_str(), state.succeeded),
        ("build", Some(false))
    );
    assert_eq!(
        app.workbench_row(&id, "line-1")
            .await
            .unwrap()
            .text
            .as_deref(),
        Some("你好")
    );
}

#[tokio::test]
async fn trial_cancellation_at_build_transition_preserves_task_and_selection() {
    let (_root, app, id, options) = trial_fixture().await;
    let mut events = app.subscribe();
    // Hold cache invalidation until the build's progress log can act as a barrier.
    let mut cache_guard = Some(app.workbenches.lock().await);
    let mut build_log_guard = None;
    let task = app.translate_project(&id, options);
    tokio::pin!(task);
    let mut cancelled_at_build = false;
    let mut states = Vec::new();
    let result = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            tokio::select! {
                biased;
                event = events.recv() => {
                    match event.unwrap() {
                        crate::AppEvent::TranslationChanged { progress, .. } if progress.stage == "翻译完成" => {
                            build_log_guard = Some(app.lock_log(&id).await);
                            drop(cache_guard.take());
                        }
                        crate::AppEvent::TaskChanged(state) => {
                            if state.running && state.operation == "build" && !cancelled_at_build {
                                assert!(matches!(app.begin(&id, "recognize", "blocked").await, Err(CoreError::ProjectBusy)));
                                app.cancel(&id).await;
                                drop(build_log_guard.take());
                                cancelled_at_build = true;
                            }
                            states.push(state);
                        }
                        _ => {}
                    }
                }
                result = &mut task => break result,
            }
        }
    }).await.unwrap();
    assert!(cancelled_at_build);
    assert!(matches!(
        result,
        Err(CoreError::Engine(gamel10n_engines::EngineError::Cancelled))
    ));
    assert!(
        states
            .iter()
            .filter(|state| !state.running)
            .all(|state| state.operation == "build")
    );
    let scope = app.translation_scope(&id).await.unwrap().unwrap();
    assert!(!scope.completed && scope.build_patch_after);
    assert_eq!(scope.unit_ids, Some(vec!["line-1".into()]));
    let state = app.task_state(&id).await.unwrap();
    assert!(!state.running && state.succeeded.is_none());
}
