//! Translation task coordination and provider selection, without desktop dependencies.

use crate::{
    Application, CancellationToken, CoreError,
    application::{CachedAnalysis, EXTRACTION_DIR},
    metrics::{MODE_CONTINUED, MODE_NEW},
    settings::{MAX_CONCURRENT_TRANSLATIONS, project_settings_keys},
    task_op,
};
use gamel10n_engines::protocol::ExtractionResult;
use gamel10n_translation::files::{read_json, write_json, write_json_compact};
use gamel10n_translation::{
    execution::{
        MEMORY_DIR, TranslationEngine, TranslationOptions, TranslationRunResult, TranslationTask,
    },
    provider::OpenAiProvider,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

const TRANSLATION_SCOPE_FILE: &str = "translation-scope.json";
const MAX_PREVIEW_SLOT: u8 = 1;
const PERMIT_POLL_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Default)]
pub(crate) struct TranslationScheduler {
    active: Mutex<usize>,
    changed: Notify,
}

#[cfg(test)]
mod tests {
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
            let ((first, _), (second, _)) =
                tokio::try_join!(first.accept(), second.accept()).unwrap();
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
            serde_json::to_value(TranslationScope::from_options(options.clone(), None, false))
                .unwrap();
        assert_eq!(persisted["unitIds"][0], "original-id");
        assert_eq!(persisted["buildPatchAfter"], true);
        assert_eq!(persisted["installPatchAfter"], false);
        assert_eq!(persisted["completed"], false);

        let mut install_options = options;
        install_options.install_patch_after = true;
        let roundtrip: TranslationScope = serde_json::from_value(
            serde_json::to_value(TranslationScope::from_options(install_options, None, false))
                .unwrap(),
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
        let mut final_analysis: crate::StoredAnalysis =
            read_json(&directory.join("extraction/native.json")).unwrap();
        let mut early = final_analysis.extraction.clone();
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

        final_analysis.extraction.units[1].context = "another scene".into();
        let mut added = final_analysis.extraction.units[1].clone();
        added.id = "later-only".into();
        added.source_text = "More".into();
        final_analysis.extraction.units.push(added);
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

        let mut analysis: crate::StoredAnalysis = read_json(
            &app.project_directory(&id)
                .unwrap()
                .join("extraction/native.json"),
        )
        .unwrap();
        let mut same = analysis.extraction.units[1].clone();
        same.id = "same-input".into();
        analysis.extraction.units.push(same);
        let _task = app.begin(&id, "adapt", "识别资源").await.unwrap();
        app.publish_translation_preview(&id, Arc::new(analysis.extraction.clone()))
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
        analysis.extraction.units[1].context = "another scene".into();
        app.commit_analysis(&id, analysis).await.unwrap();
        app.finish(&id, "adapt", Ok("识别完成。".into()))
            .await
            .unwrap();
        assert_eq!(app.task_state(&id).await.unwrap().operation, "translate");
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
    async fn auto_install_after_adaptation_requires_preview_translation_and_tracks_toggle_and_wait()
    {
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
            crate::application::PreviewTranslationTarget::Selected(
                std::collections::BTreeSet::from(["line-1".to_owned()])
            )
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
        let first =
            tokio::time::timeout(Duration::from_secs(5), app.translate_project(&id, options))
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
        let resumed =
            tokio::time::timeout(Duration::from_secs(5), app.resume_translation(&id, true))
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
}
struct Permit(Arc<TranslationScheduler>);

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TranslationScope {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<uuid::Uuid>,
    pub unit_ids: Option<Vec<String>>,
    pub build_patch_after: bool,
    pub install_patch_after: bool,
    pub completed: bool,
    pub retranslation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<TranslationOptions>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview_slot: Option<u8>,
}
impl TranslationScope {
    pub fn options(&self) -> TranslationOptions {
        self.clone().into_options()
    }

    fn into_options(self) -> TranslationOptions {
        let mut options = self.options.unwrap_or_default();
        options.unit_ids = self.unit_ids;
        options.retranslation_id = self.retranslation_id;
        options.build_patch_after = self.build_patch_after || self.install_patch_after;
        options.install_patch_after = self.install_patch_after;
        options
    }
    fn from_options(
        options: TranslationOptions,
        task_id: Option<uuid::Uuid>,
        completed: bool,
    ) -> Self {
        Self {
            task_id,
            unit_ids: options.unit_ids.clone(),
            build_patch_after: options.build_patch_after || options.install_patch_after,
            install_patch_after: options.install_patch_after,
            completed,
            retranslation_id: options.retranslation_id.clone(),
            options: Some(options),
            preview_slot: None,
        }
    }
}
enum TranslationInput {
    Committed,
    ResumeCommitted,
    Preview(Arc<CachedAnalysis>),
    ResumePreview(u8),
}

impl Drop for Permit {
    fn drop(&mut self) {
        if let Ok(mut count) = self.0.active.lock() {
            *count = count.saturating_sub(1);
        }
        self.0.changed.notify_waiters();
    }
}

impl Application {
    pub async fn translation_providers(&self, id: &str) -> Result<Vec<OpenAiProvider>, CoreError> {
        let project = self.store.get(id).await?;
        let (providers, _) = self
            .load_translation_providers(id, &project.settings)
            .await?;
        Ok(providers)
    }

    async fn load_translation_providers(
        &self,
        id: &str,
        project_settings: &Value,
    ) -> Result<(Vec<OpenAiProvider>, usize), CoreError> {
        let settings = self.settings().await?;
        let (configured, primary_count) = settings
            .api_configuration
            .project_translation_profiles(project_settings);
        if configured.is_empty() {
            return Err(CoreError::InvalidData("请先选择可用的翻译 API。".into()));
        }
        let mut providers = Vec::with_capacity(configured.len());
        let mut active_primaries = 0;
        let mut unavailable = Vec::new();
        for (index, profile) in configured.into_iter().enumerate() {
            match self
                .decrypt_key(profile)
                .await
                .and_then(|key| profile.translation_provider(key))
            {
                Ok(provider) => {
                    providers.push(provider);
                    active_primaries += usize::from(index < primary_count);
                }
                Err(error) => {
                    unavailable.push(format!("翻译 API「{}」不可用：{error}", profile.name))
                }
            }
        }
        if providers.is_empty() {
            return Err(CoreError::InvalidData(unavailable.join("\n")));
        }
        for message in unavailable {
            self.log_task_message(id, &message).await;
        }
        Ok((providers, active_primaries.max(1)))
    }

    async fn translation_permit(
        &self,
        cancellation: &CancellationToken,
    ) -> Result<Permit, CoreError> {
        loop {
            if cancellation.is_cancelled() {
                return Err(gamel10n_engines::EngineError::Cancelled.into());
            }
            let notified = self.translation_scheduler.changed.notified();
            let maximum = self
                .settings()
                .await?
                .maximum_translations
                .clamp(1, MAX_CONCURRENT_TRANSLATIONS);
            {
                let mut active = self
                    .translation_scheduler
                    .active
                    .lock()
                    .map_err(|_| CoreError::InvalidData("翻译任务调度器不可用。".into()))?;
                if *active < maximum {
                    *active += 1;
                    return Ok(Permit(Arc::clone(&self.translation_scheduler)));
                }
            }
            tokio::select! {
                biased;
                _ = cancellation.cancelled() => return Err(gamel10n_engines::EngineError::Cancelled.into()),
                _ = notified => {}
                _ = tokio::time::sleep(PERMIT_POLL_INTERVAL) => {}
            }
        }
    }

    /// Translates inside an existing project task and releases its scheduler permit before returning.
    async fn translate_in_task(
        &self,
        id: &str,
        options: &mut TranslationOptions,
        task_id: Option<uuid::Uuid>,
        operation: &str,
        input: TranslationInput,
        cancellation: &CancellationToken,
    ) -> Result<TranslationRunResult, CoreError> {
        let project = self.store.get(id).await?;
        if options.batch_size == TranslationOptions::DEFAULT_BATCH_SIZE {
            options.batch_size = project
                .settings
                .get(project_settings_keys::BATCH_SIZE)
                .and_then(Value::as_u64)
                .unwrap_or(TranslationOptions::DEFAULT_BATCH_SIZE as u64)
                as usize;
        }
        let (providers, primary_count) = self
            .load_translation_providers(id, &project.settings)
            .await?;
        options.primary_provider_count = primary_count;
        let policy = crate::workbench::validated_policy(&project.settings)?;
        let directory = self.store.directory(id)?;
        self.report_translation_progress(
            id,
            operation,
            &format!(
                "文本翻译 API：{}",
                format_translation_groups(&providers, primary_count, |provider| format!(
                    "{}（{}）",
                    provider.display_name(),
                    provider.model()
                ))
            ),
            None,
        )
        .await;
        match &input {
            TranslationInput::Preview(analysis) => {
                let scope = TranslationScope::from_options(options.clone(), task_id, false);
                self.save_preview_input(id, scope, Arc::clone(analysis))
                    .await?
            }
            TranslationInput::Committed if !options.candidate_only => {
                let scope = TranslationScope::from_options(options.clone(), task_id, false);
                self.save_translation_scope(id, scope).await?
            }
            _ => {}
        }
        // Release translation concurrency capacity before building, but keep the project task.
        let result = {
            let _permit = self.translation_permit(cancellation).await?;
            let mode = match input {
                TranslationInput::ResumeCommitted | TranslationInput::ResumePreview(_) => {
                    MODE_CONTINUED
                }
                TranslationInput::Committed | TranslationInput::Preview(_) => MODE_NEW,
            };
            let analysis = match input {
                TranslationInput::Preview(analysis) => analysis,
                TranslationInput::ResumePreview(slot) => {
                    let path = preview_input_path(&directory, slot)?;
                    let extraction: ExtractionResult =
                        tokio::task::spawn_blocking(move || read_json(&path)).await??;
                    gamel10n_translation::validate_units(&extraction.units)?;
                    Arc::new(CachedAnalysis::Preview(Arc::new(extraction)))
                }
                TranslationInput::Committed | TranslationInput::ResumeCommitted => self
                    .cached_analysis(id)
                    .await?
                    .ok_or_else(|| CoreError::InvalidData("请先识别并提取游戏文本。".into()))?,
            };
            if let Some(warning) = analysis
                .native()
                .ok()
                .and_then(|stored| stored.output_encoding_warning(&policy.target_language))
            {
                self.log_task_message(id, &warning).await;
            }
            self.start_translation_metrics(id, operation, mode, &providers)
                .await;
            let engine = TranslationEngine::new(
                directory,
                Some(self.data_directory().join(MEMORY_DIR).join(id)),
            );
            let (progress_tx, mut progress_rx) = tokio::sync::mpsc::unbounded_channel();
            let report = move |progress| {
                let _ = progress_tx.send(progress);
            };
            let source = crate::workbench::TranslationSource::new(&analysis, &policy);
            let run = engine.run_task(
                &analysis.extraction().units,
                &providers,
                &policy,
                TranslationTask {
                    id: task_id,
                    options,
                },
                cancellation,
                report,
            );
            tokio::pin!(run);
            let result = loop {
                tokio::select! {
                    result = &mut run => break result,
                    Some(progress) = progress_rx.recv() => {
                        self.translation_progress(id, operation, &source, options, progress).await;
                    },
                }
            };
            while let Ok(progress) = progress_rx.try_recv() {
                self.translation_progress(id, operation, &source, options, progress)
                    .await;
            }
            let metrics_succeeded = match &result {
                Ok(run_result) => Some(run_result.failed == 0),
                Err(gamel10n_translation::execution::ExecutionError::Cancelled) => None,
                Err(_) => Some(false),
            };
            self.finish_translation_metrics(id, metrics_succeeded).await;
            let mut cache = self.workbenches.lock().await;
            self.workbench_revision
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            cache.remove(id);
            drop(cache);
            self.invalidate_paged_workbench(id);
            result.map_err(|error| match error {
                gamel10n_translation::execution::ExecutionError::Cancelled => {
                    CoreError::Engine(gamel10n_engines::EngineError::Cancelled)
                }
                error => CoreError::InvalidData(error.to_string()),
            })?
        };
        Ok(result)
    }

    pub async fn translate_project(
        &self,
        id: &str,
        options: TranslationOptions,
    ) -> Result<TranslationRunResult, CoreError> {
        self.run_translation(
            id,
            options,
            Some(uuid::Uuid::new_v4()),
            TranslationInput::Committed,
        )
        .await
    }

    async fn run_translation(
        &self,
        id: &str,
        mut options: TranslationOptions,
        task_id: Option<uuid::Uuid>,
        mut input: TranslationInput,
    ) -> Result<TranslationRunResult, CoreError> {
        let operation = if options.retranslation_id.is_some() {
            task_op::RETRANSLATE
        } else if options.candidate_only {
            task_op::CANDIDATE
        } else {
            task_op::TRANSLATE
        };
        let side_task = if operation == task_op::TRANSLATE
            && !options.build_patch_after
            && !options.install_patch_after
            && !matches!(input, TranslationInput::ResumeCommitted)
        {
            self.begin_preview_translation(
                id,
                matches!(input, TranslationInput::ResumePreview(_)),
                options.unit_ids.as_deref(),
            )
            .await?
        } else {
            None
        };
        let parallel = side_task.is_some();
        let (cancellation, preview) = match side_task {
            Some(task) => task,
            None => (self.begin(id, operation, "翻译任务等待执行。").await?, None),
        };
        if let Some(analysis) = preview
            && matches!(input, TranslationInput::Committed)
        {
            input = TranslationInput::Preview(analysis);
        }
        let operation = if parallel {
            task_op::PREVIEW_TRANSLATE
        } else {
            operation
        };
        let mut final_operation = operation;
        let mut patch = None;
        let mut installed = false;
        let result = async {
            if matches!(
                input,
                TranslationInput::ResumeCommitted | TranslationInput::ResumePreview(_)
            ) {
                let current: ScopeHeader =
                    read_json(&self.project_directory(id)?.join(TRANSLATION_SCOPE_FILE))?;
                let slot = match input {
                    TranslationInput::ResumePreview(slot) => Some(slot),
                    _ => None,
                };
                if current.completed || current.task_id != task_id || current.preview_slot != slot {
                    return Err(CoreError::InvalidData(
                        "上次翻译的范围已更新，请重新选择。".into(),
                    ));
                }
            }
            let result = self
                .translate_in_task(id, &mut options, task_id, operation, input, &cancellation)
                .await?;
            if options.candidate_only || result.failed != 0 {
                return Ok(result);
            }
            // A failed build/install must remain resumable even when every translation is already saved.
            if options.build_patch_after || options.install_patch_after {
                let _ = self.events.send(crate::AppEvent::OperationEnded(operation));
                final_operation = task_op::BUILD;
                self.progress(
                    id,
                    task_op::BUILD,
                    "翻译已保存，正在检查原始资源并生成补丁。",
                )
                .await;
                let built = self
                    .generate_patch_in_task(id, options.unit_ids.as_deref(), false, &cancellation)
                    .await?;
                patch = Some(built.clone());
                if options.install_patch_after {
                    final_operation = task_op::INSTALL;
                    self.install_patch_in_task(id, Some(&built), &cancellation)
                        .await?;
                    installed = true;
                }
            }
            if cancellation.is_cancelled() {
                return Err(gamel10n_engines::EngineError::Cancelled.into());
            }
            self.save_translation_scope(id, TranslationScope::from_options(options, task_id, true))
                .await?;
            Ok::<_, CoreError>(result)
        }
        .await;
        let outcome = match &result {
            Ok(result) if result.failed > 0 => Err(format!(
                "翻译未全部完成。成功 {} 条，失败 {} 条。",
                result.completed, result.failed
            )),
            Ok(result) => Ok(if installed {
                "翻译完成，已自动生成并安装补丁。请启动游戏检查译文显示、字体和换行。".into()
            } else if let Some(path) = &patch {
                format!("补丁已生成：{}。尚未验证游戏内显示。", path.display())
            } else {
                format!(
                    "翻译完成：成功 {} 条，失败 {} 条。",
                    result.completed, result.failed
                )
            }),
            Err(error) => Err(error.to_string()),
        };
        if parallel {
            self.finish_preview_translation(id, outcome).await?;
        } else {
            self.finish(id, final_operation, outcome).await?;
        }
        result
    }

    pub async fn resume_translation(
        &self,
        id: &str,
        collect_translations: bool,
    ) -> Result<TranslationRunResult, CoreError> {
        self.ensure_writable().await?;
        let scope = self
            .translation_scope(id)
            .await?
            .filter(|scope| !scope.completed)
            .ok_or_else(|| CoreError::InvalidData("找不到可继续的翻译任务。".into()))?;
        let input = if let Some(slot) = scope.preview_slot {
            self.open_project(id).await?;
            TranslationInput::ResumePreview(slot)
        } else {
            TranslationInput::ResumeCommitted
        };
        let task_id = scope.task_id;
        let mut options = scope.into_options();
        options.collect_translations = collect_translations;
        self.run_translation(id, options, task_id, input).await
    }

    async fn report_translation_progress(
        &self,
        id: &str,
        operation: &str,
        message: &str,
        progress: Option<&gamel10n_translation::execution::TranslationProgress>,
    ) {
        if operation == task_op::PREVIEW_TRANSLATE {
            self.preview_translation_progress(id, message, progress)
                .await;
        } else {
            if let Some(progress) = progress {
                self.set_task_translation_progress(id, progress).await;
            }
            self.progress(id, operation, message).await;
        }
    }

    async fn translation_progress(
        &self,
        id: &str,
        operation: &str,
        source: &crate::workbench::TranslationSource<'_>,
        options: &TranslationOptions,
        mut progress: gamel10n_translation::execution::TranslationProgress,
    ) {
        self.checkpoint_translation_metrics(id).await;
        if !progress.updates.is_empty() || !progress.failure_updates.is_empty() {
            let cached = self.workbenches.lock().await.get(id).cloned();
            if let Some(workbench) = cached {
                source.apply(&mut *workbench.lock().await, &mut progress, options);
            }
        }
        self.report_translation_progress(id, operation, &progress.message, Some(&progress))
            .await;
        let _ = self.events.send(crate::AppEvent::TranslationChanged {
            project_id: id.into(),
            parallel: operation == task_op::PREVIEW_TRANSLATE,
            progress,
        });
    }

    async fn save_preview_input(
        &self,
        id: &str,
        mut scope: TranslationScope,
        analysis: Arc<CachedAnalysis>,
    ) -> Result<(), CoreError> {
        let directory = self.project_directory(id)?;
        tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
            let scope_path = directory.join(TRANSLATION_SCOPE_FILE);
            let previous = saved_preview_slot(&directory);
            // Keep the previous input readable until the new scope has committed.
            let slot = if previous == Some(0) {
                MAX_PREVIEW_SLOT
            } else {
                0
            };
            let input_path = preview_input_path(&directory, slot)?;
            let source = analysis.extraction();
            if let Some(ids) = &scope.unit_ids {
                let selected: std::collections::HashSet<_> = ids.iter().collect();
                let units: Vec<_> = source
                    .units
                    .iter()
                    .filter(|unit| selected.contains(&unit.id))
                    .collect();
                if units.is_empty() || units.len() != selected.len() {
                    return Err(CoreError::InvalidData(
                        "文本选区为空或已失效，请重新选择。".into(),
                    ));
                }
                #[derive(Serialize)]
                struct SelectedInput<'a> {
                    units: Vec<&'a crate::TranslationUnit>,
                }
                write_json_compact(&input_path, &SelectedInput { units })?;
            } else {
                write_json_compact(&input_path, source)?;
            }
            scope.preview_slot = Some(slot);
            write_json(&scope_path, &scope)?;
            if let Some(old) = previous
                && let Ok(path) = preview_input_path(&directory, old)
            {
                let _ = std::fs::remove_file(path);
            }
            Ok(())
        })
        .await?
    }

    async fn save_translation_scope(
        &self,
        id: &str,
        scope: TranslationScope,
    ) -> Result<(), CoreError> {
        let directory = self.store.directory(id)?;
        let path = directory.join(TRANSLATION_SCOPE_FILE);
        tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
            write_json(&path, &scope)?;
            for slot in 0..=MAX_PREVIEW_SLOT {
                let _ = std::fs::remove_file(preview_input_path(&directory, slot)?);
            }
            Ok(())
        })
        .await??;
        Ok(())
    }
    pub async fn translation_scope(&self, id: &str) -> Result<Option<TranslationScope>, CoreError> {
        let path = self.store.directory(id)?.join(TRANSLATION_SCOPE_FILE);
        if !path.is_file() {
            return Ok(None);
        }
        Ok(Some(gamel10n_translation::files::read_json(&path)?))
    }
    pub async fn task_api_summary(&self, id: &str) -> Result<String, CoreError> {
        let project = self.store.get(id).await?;
        let settings = self.settings().await?;
        let configuration = &settings.api_configuration;
        let analysis = configuration.project_analysis_profile_id(&project.settings);
        let repair = configuration.project_repair_profile_id(&project.settings);
        let label = |id: &str| {
            configuration
                .profiles
                .iter()
                .find(|profile| profile.id == id)
                .map(|profile| {
                    format!(
                        "{}（{} · {}）",
                        profile.name, profile.model, profile.protocol
                    )
                })
                .unwrap_or_else(|| "配置不可用".into())
        };
        let analysis = analysis.map(label).unwrap_or_else(|| "未选择".into());
        let repair = repair.map(label).unwrap_or_else(|| "未选择".into());
        let current = if project
            .extra
            .get("adaptationObjective")
            .and_then(Value::as_str)
            == Some("Repair")
        {
            &repair
        } else {
            &analysis
        };
        let (ids, primary_count) = configuration.project_translation_groups(&project.settings);
        let translation = format_translation_groups(&ids, primary_count, |id| label(id));
        Ok(format!(
            "分析 API：{analysis}\n用途：智能识别、适配和总结\n修复 API：{repair}\n用途：崩溃、字体及补丁问题修复\n翻译 API：{translation}\n用途：文本翻译、重译和候选译文\n当前适配 API：{current}"
        ))
    }
}

fn format_translation_groups<T>(
    profiles: &[T],
    primary_count: usize,
    label: impl Fn(&T) -> String,
) -> String {
    match profiles {
        [] => "未选择".into(),
        [one] => label(one),
        _ => {
            let (primary, backup) = profiles.split_at(primary_count);
            let mut text = format!(
                "主力 {}",
                primary.iter().map(&label).collect::<Vec<_>>().join(" + ")
            );
            if !backup.is_empty() {
                text.push_str("　备用 ");
                text.push_str(&backup.iter().map(label).collect::<Vec<_>>().join(" → "));
            }
            text
        }
    }
}

fn preview_input_path(
    directory: &std::path::Path,
    slot: u8,
) -> Result<std::path::PathBuf, CoreError> {
    if slot > MAX_PREVIEW_SLOT {
        return Err(CoreError::InvalidData("翻译输入快照无效。".into()));
    }
    Ok(directory
        .join(EXTRACTION_DIR)
        .join(format!("translation-input-{slot}.json")))
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct ScopeHeader {
    task_id: Option<uuid::Uuid>,
    completed: bool,
    preview_slot: Option<u8>,
}

pub(crate) fn saved_preview_slot(directory: &std::path::Path) -> Option<u8> {
    if !(0..=MAX_PREVIEW_SLOT)
        .any(|slot| preview_input_path(directory, slot).is_ok_and(|path| path.is_file()))
    {
        return None;
    }
    let slot = read_json::<ScopeHeader>(&directory.join(TRANSLATION_SCOPE_FILE))
        .ok()?
        .preview_slot?;
    preview_input_path(directory, slot)
        .ok()?
        .is_file()
        .then_some(slot)
}
