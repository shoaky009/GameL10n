use super::*;
use crate::task_op;

#[tokio::test]
async fn only_completed_recognition_changes_the_next_goal_to_repair() {
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    let app = Application::open(root.path().join("data"), &ToolPaths::new("missing"))
        .await
        .unwrap();
    let id = app.add_project(&game).await.unwrap().id;
    let details = app
        .project_directory(&id)
        .unwrap()
        .join("adaptation-result.json");
    for (operation, status, succeeded, expected) in [
        ("recognize", "", true, "repair"),
        ("recognize", "", true, "repair"),
        ("recognize", "", false, "recognize"),
        ("adapt", "Activated", true, "repair"),
        ("adapt", "Reused", true, "repair"),
        ("adapt", "BudgetExhausted", true, "recognize"),
        ("adapt", "WaitingForUser", true, "recognize"),
        ("adapt", "Incomplete", true, "recognize"),
        ("adapt", "Unsupported", true, "recognize"),
        ("adapt", "Failed", false, "recognize"),
        ("adapt", "Activated", false, "recognize"),
    ] {
        app.save_project_settings(&id, serde_json::json!({"recognitionGoal": "recognize"}))
            .await
            .unwrap();
        let _task = app.begin(&id, operation, "识别中").await.unwrap();
        write_json(&details, &serde_json::json!({"status": status})).unwrap();
        let result = if succeeded {
            Ok("结束".into())
        } else {
            Err("失败".into())
        };
        app.finish(&id, operation, result).await.unwrap();
        let project = app.open_project(&id).await.unwrap();
        assert_eq!(
            project.next_recognition_goal(),
            Some(expected),
            "{operation} {status}"
        );
        assert_eq!(
            project.settings["recognitionGoal"], expected,
            "{operation} {status}"
        );
    }
}

#[tokio::test]
async fn repeated_successful_adaptation_recovers_its_new_summary_without_rereading_details() {
    let temporary = tempfile::tempdir().unwrap();
    let data = temporary.path().join("data");
    let game = temporary.path().join("game");
    fs::create_dir(&game).unwrap();
    let app = Application::open(data.clone(), &ToolPaths::new("missing"))
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    let directory = app.project_directory(&project.id).unwrap();
    let details = directory.join("adaptation-result.json");
    write_json(
        &details,
        &serde_json::json!({"status":"Activated", "pendingCoverage":[]}),
    )
    .unwrap();
    let _task = app
        .begin(&project.id, "adapt", "first adaptation")
        .await
        .unwrap();
    app.finish(&project.id, "adapt", Ok("first result".into()))
        .await
        .unwrap();
    drop(_task);
    let metadata = directory.join("game.json");
    let previous = fs::read(&metadata).unwrap();

    write_json(
        &details,
        &serde_json::json!({"status":"Activated", "pendingCoverage":["menu", "settings"]}),
    )
    .unwrap();
    let _task = app
        .begin(&project.id, "adapt", "second adaptation")
        .await
        .unwrap();
    fs::remove_file(&metadata).unwrap();
    fs::create_dir(&metadata).unwrap();
    app.finish(&project.id, "adapt", Ok("second result".into()))
        .await
        .unwrap();
    fs::remove_dir(&metadata).unwrap();
    fs::write(&metadata, previous).unwrap();
    fs::write(&details, "must recover from the committed task summary").unwrap();
    drop(_task);
    drop(app);

    let reopened = Application::open(data, &ToolPaths::new("missing"))
        .await
        .unwrap();
    let recovered = reopened.open_project(&project.id).await.unwrap();
    assert_eq!(recovered.extra["taskSummary"]["pendingCoverageCount"], 2);
    let saved: GameProject = read_json(&metadata).unwrap();
    assert_eq!(saved.extra["taskSummary"], recovered.extra["taskSummary"]);
    assert_eq!(
        reopened.task_state(&project.id).await.unwrap().message,
        "second result"
    );
}

#[tokio::test]
async fn unavailable_adaptation_details_do_not_prevent_persisting_a_terminal_result() {
    let temporary = tempfile::tempdir().unwrap();
    let game = temporary.path().join("game");
    fs::create_dir(&game).unwrap();
    let app = Application::open(temporary.path().join("data"), &ToolPaths::new("missing"))
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    let directory = app.project_directory(&project.id).unwrap();
    fs::write(
        directory.join("adaptation-result.json"),
        "invalid detail payload",
    )
    .unwrap();
    let _task = app.begin(&project.id, "adapt", "starting").await.unwrap();
    let mut events = app.subscribe();

    app.finish(&project.id, "adapt", Ok("finished".into()))
        .await
        .unwrap();
    let saved: StoredTaskState = read_json(&directory.join("rust-task.json")).unwrap();
    assert_eq!(saved.state.succeeded, Some(true));
    assert_eq!(saved.task_summary.unwrap()["succeeded"], true);
    assert!(std::iter::from_fn(|| events.try_recv().ok()).any(|event| {
        matches!(event, AppEvent::Log { line, .. } if line.contains("适配详情暂未加入摘要"))
    }));
}

#[tokio::test]
async fn cached_terminal_tasks_do_not_reread_task_or_adaptation_payloads() {
    let temporary = tempfile::tempdir().unwrap();
    let game = temporary.path().join("game");
    fs::create_dir(&game).unwrap();
    let app = Application::open(temporary.path().join("data"), &ToolPaths::new("missing"))
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    let directory = app.project_directory(&project.id).unwrap();
    write_json(
        &directory.join("adaptation-result.json"),
        &serde_json::json!({
            "status":"Activated", "pendingCoverage":[],
        }),
    )
    .unwrap();
    let _task = app.begin(&project.id, "adapt", "starting").await.unwrap();
    app.finish(&project.id, "adapt", Ok("finished".into()))
        .await
        .unwrap();
    fs::write(directory.join("rust-task.json"), "must not be read again").unwrap();
    fs::write(
        directory.join("adaptation-result.json"),
        "must not be read again",
    )
    .unwrap();
    let mut events = app.subscribe();

    app.open_project(&project.id).await.unwrap();
    assert_eq!(
        app.task_state(&project.id).await.unwrap().message,
        "finished"
    );
    assert!(events.try_recv().is_err());
}

#[tokio::test]
async fn reopening_a_read_only_project_keeps_the_previous_writers_latest_task() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    let tools = ToolPaths::new("missing");
    let writer = Application::open(data.clone(), &tools).await.unwrap();
    let id = writer.add_project(&game).await.unwrap().id;
    writer
        .cleanup_materials(
            &id,
            &[crate::cleanup::CleanupCategory::SourceResources],
            None,
        )
        .await
        .unwrap();
    let reader = Application::open(data.clone(), &tools).await.unwrap();
    assert_eq!(
        reader.open_project(&id).await.unwrap().extra["taskSummary"]["operation"],
        task_op::CLEANUP
    );

    assert!(writer.install_patch(&id).await.is_err());
    let latest = writer.open_project(&id).await.unwrap().extra["taskSummary"].clone();
    assert_eq!(latest["operation"], task_op::INSTALL);
    drop(writer);

    assert_eq!(
        reader.open_project(&id).await.unwrap().extra["taskSummary"],
        latest
    );
    assert_eq!(
        reader.task_state(&id).await.unwrap().operation,
        task_op::INSTALL
    );
    let reopened = Application::open(data, &tools).await.unwrap();
    assert_eq!(
        reopened.list_projects("").await[0].extra["taskSummary"],
        latest
    );
    assert_eq!(
        reopened.store.get(&id).await.unwrap().extra["taskSummary"],
        latest
    );
}

#[tokio::test]
async fn unavailable_logs_do_not_prevent_starting_or_finishing_tasks() {
    let temporary = tempfile::tempdir().unwrap();
    let game = temporary.path().join("game");
    fs::create_dir(&game).unwrap();
    let app = Application::open(temporary.path().join("data"), &ToolPaths::new("missing"))
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    let directory = app.project_directory(&project.id).unwrap();
    fs::write(directory.join("logs"), "unavailable").unwrap();
    let mut events = app.subscribe();

    let _task = app
        .begin(&project.id, "translate", "starting")
        .await
        .unwrap();
    assert!(matches!(
        app.begin(&project.id, "build", "overlapping").await,
        Err(CoreError::ProjectBusy)
    ));
    app.finish(&project.id, "translate", Ok("finished".into()))
        .await
        .unwrap();

    let saved: TaskState = read_json(&directory.join("rust-task.json")).unwrap();
    assert!(!saved.running && saved.succeeded == Some(true));
    assert_eq!(
        app.task_state(&project.id).await.unwrap().message,
        "finished"
    );
    assert!(std::iter::from_fn(|| events.try_recv().ok()).any(|event| {
        matches!(event, AppEvent::Log { line, .. } if line.contains("日志写入失败"))
    }));
}

#[tokio::test]
async fn failed_start_state_write_preserves_the_previous_terminal_state() {
    let temporary = tempfile::tempdir().unwrap();
    let game = temporary.path().join("game");
    fs::create_dir(&game).unwrap();
    let app = Application::open(temporary.path().join("data"), &ToolPaths::new("missing"))
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    let _task = app
        .begin(&project.id, "translate", "starting")
        .await
        .unwrap();
    app.finish(&project.id, "translate", Ok("finished".into()))
        .await
        .unwrap();
    let path = app
        .project_directory(&project.id)
        .unwrap()
        .join("rust-task.json");
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();

    assert!(app.begin(&project.id, "build", "starting").await.is_err());
    let state = app.task_state(&project.id).await.unwrap();
    assert!(!state.running && state.succeeded == Some(true) && state.message == "finished");
}

#[tokio::test]
async fn terminal_state_write_failure_is_reported_without_leaving_a_busy_task() {
    let temporary = tempfile::tempdir().unwrap();
    let game = temporary.path().join("game");
    fs::create_dir(&game).unwrap();
    let app = Application::open(temporary.path().join("data"), &ToolPaths::new("missing"))
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    let _task = app
        .begin(&project.id, "translate", "starting")
        .await
        .unwrap();
    let path = app
        .project_directory(&project.id)
        .unwrap()
        .join("rust-task.json");
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    let mut events = app.subscribe();

    assert!(
        app.finish(&project.id, "translate", Ok("finished".into()))
            .await
            .is_err()
    );
    let state = app.task_state(&project.id).await.unwrap();
    assert!(!state.running && state.succeeded == Some(false));
    assert!(state.message.contains("任务终态保存失败"));
    assert!(
        matches!(events.try_recv().unwrap(), AppEvent::TaskChanged(state) if !state.running && state.succeeded == Some(false))
    );
    assert!(
        !app.update_task_progress(&project.id, "translate", "late progress")
            .await
    );
    fs::remove_dir(&path).unwrap();
    let _task = app.begin(&project.id, "build", "next task").await.unwrap();
}

#[tokio::test]
async fn interrupted_tasks_are_durably_recovered_with_their_summary() {
    let temporary = tempfile::tempdir().unwrap();
    let data = temporary.path().join("data");
    let game = temporary.path().join("game");
    fs::create_dir(&game).unwrap();
    let app = Application::open(data.clone(), &ToolPaths::new("missing"))
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    let _task = app
        .begin(&project.id, "translate", "starting")
        .await
        .unwrap();
    // A process exit skips the task guard destructor.
    std::mem::forget(_task);
    drop(app);

    let reopened = Application::open(data, &ToolPaths::new("missing"))
        .await
        .unwrap();
    let recovered = reopened.open_project(&project.id).await.unwrap();
    let state: TaskState = read_json(
        &reopened
            .project_directory(&project.id)
            .unwrap()
            .join("rust-task.json"),
    )
    .unwrap();
    assert!(!state.running && state.succeeded.is_none() && state.message.contains("中断"));
    assert_eq!(
        recovered.extra["taskSummary"],
        serde_json::json!({
            "stage":"任务已暂停", "operation":"translate", "succeeded":null, "running":false,
        })
    );
    assert_eq!(
        reopened.list_projects("").await[0].extra["taskSummary"],
        recovered.extra["taskSummary"]
    );
}

#[tokio::test]
async fn opening_a_terminal_task_recovers_a_failed_project_summary_write() {
    let temporary = tempfile::tempdir().unwrap();
    let data = temporary.path().join("data");
    let game = temporary.path().join("game");
    fs::create_dir(&game).unwrap();
    let app = Application::open(data.clone(), &ToolPaths::new("missing"))
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    let _task = app
        .begin(&project.id, "translate", "starting")
        .await
        .unwrap();
    let path = app
        .project_directory(&project.id)
        .unwrap()
        .join("game.json");
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();

    app.finish(&project.id, "translate", Ok("finished".into()))
        .await
        .unwrap();
    assert_eq!(
        app.task_state(&project.id).await.unwrap().succeeded,
        Some(true)
    );
    fs::remove_dir(&path).unwrap();
    write_json(&path, &project).unwrap();
    drop(_task);
    drop(app);

    let reopened = Application::open(data, &ToolPaths::new("missing"))
        .await
        .unwrap();
    let recovered = reopened.open_project(&project.id).await.unwrap();
    let saved: GameProject = read_json(&path).unwrap();
    assert_eq!(saved.extra["taskSummary"]["succeeded"], true);
    assert_eq!(saved.extra["taskSummary"], recovered.extra["taskSummary"]);
}

#[tokio::test]
async fn completed_tasks_keep_full_details_outside_the_project_index() {
    let temporary = tempfile::tempdir().unwrap();
    let data = temporary.path().join("data");
    let game = temporary.path().join("game");
    fs::create_dir(&game).unwrap();
    let app = Application::open(data.clone(), &ToolPaths::new("missing"))
        .await
        .unwrap();
    let project = app.add_project(&game).await.unwrap();
    let message = "完整适配结果。\n支持对白，但设置文字未覆盖。\n先试译并进游戏检查字体。";
    write_json(
        &app.project_directory(&project.id)
            .unwrap()
            .join("adaptation-result.json"),
        &serde_json::json!({"status":"Activated", "pendingCoverage":["设置文字"]}),
    )
    .unwrap();
    let _task = app.begin(&project.id, "adapt", "starting").await.unwrap();
    app.finish(&project.id, "adapt", Ok(message.into()))
        .await
        .unwrap();
    let index = app.list_projects("").await.remove(0);
    let reopened = Application::open(data, &ToolPaths::new("missing"))
        .await
        .unwrap();
    reopened.open_project(&project.id).await.unwrap();
    assert_eq!(
        (
            &index.extra["taskSummary"],
            reopened
                .task_state(&project.id)
                .await
                .unwrap()
                .message
                .as_str()
        ),
        (
            &serde_json::json!({"stage":"任务已完成", "operation":"adapt", "succeeded":true, "running":false, "adaptationStatus":"Activated", "pendingCoverageCount":1}),
            message
        ),
    );
}

#[tokio::test]
async fn running_projects_keep_start_order_until_the_task_finishes() {
    let temporary = tempfile::tempdir().unwrap();
    let app = Application::open(temporary.path().join("data"), &ToolPaths::new("missing"))
        .await
        .unwrap();
    let mut ids = Vec::new();
    for (index, name) in ["Z first task", "A second task", "Newest idle"]
        .iter()
        .enumerate()
    {
        let directory = temporary.path().join(name);
        fs::create_dir(&directory).unwrap();
        let mut project = app.add_project(&directory).await.unwrap();
        project.extra.insert(
            "updatedAt".into(),
            serde_json::json!(format!("2026-11-0{}T00:00:00Z", index + 1)),
        );
        app.store.save(&project).await.unwrap();
        ids.push(project.id);
    }
    let _task = app.begin(&ids[0], "translate", "queued").await.unwrap();
    let _task = app.begin(&ids[1], "translate", "queued").await.unwrap();
    let initial: Vec<_> = app
        .list_projects("")
        .await
        .into_iter()
        .map(|p| p.id)
        .collect();
    app.update_task_progress(&ids[1], "translate", "progress")
        .await;
    let progress: Vec<_> = app
        .list_projects("")
        .await
        .into_iter()
        .map(|p| p.id)
        .collect();
    app.finish(&ids[0], "translate", Ok("finished".into()))
        .await
        .unwrap();
    let finished: Vec<_> = app
        .list_projects("")
        .await
        .into_iter()
        .map(|p| p.id)
        .collect();
    assert_eq!(
        [initial, progress, finished],
        [
            vec![ids[0].clone(), ids[1].clone(), ids[2].clone()],
            vec![ids[0].clone(), ids[1].clone(), ids[2].clone()],
            vec![ids[1].clone(), ids[2].clone(), ids[0].clone()],
        ]
    );
    app.finish(&ids[1], "translate", Ok("finished".into()))
        .await
        .unwrap();
}

#[tokio::test]
async fn project_snapshot_exposes_live_translation_progress_while_running() {
    let temporary = tempfile::tempdir().unwrap();
    let app = Application::open(temporary.path().join("data"), &ToolPaths::new("missing"))
        .await
        .unwrap();
    let game = temporary.path().join("game");
    fs::create_dir(&game).unwrap();
    let project = app.add_project(&game).await.unwrap();
    let _task = app
        .begin(&project.id, "translate", "正在翻译")
        .await
        .unwrap();
    let progress = gamel10n_translation::execution::TranslationProgress {
        stage: "翻译".into(),
        message: "已完成 12 / 50 条。".into(),
        completed: 12,
        total: 50,
        cache_hits: 4,
        failed: 1,
        usage: gamel10n_translation::TokenUsage {
            input_tokens: 1200,
            output_tokens: 400,
            cached_tokens: Some(300),
            estimated: false,
        },
        units_per_second: Some(2.5),
        provider_states: Vec::new(),
        updates: Default::default(),
        failure_updates: Default::default(),
    };
    app.set_task_translation_progress(&project.id, &progress)
        .await;

    let running = app.project_snapshot(&project.id).await.unwrap();
    let live = running.translation_progress.unwrap();
    assert_eq!(
        (
            live.completed,
            live.total,
            live.cache_hits,
            live.failed,
            live.usage.input_tokens,
            live.usage.output_tokens,
            live.usage.cached_tokens,
            live.units_per_second,
        ),
        (12, 50, 4, 1, 1200, 400, Some(300), Some(2.5))
    );

    app.finish(&project.id, "translate", Ok("done".into()))
        .await
        .unwrap();
    let finished = app.project_snapshot(&project.id).await.unwrap();
    assert!(finished.translation_progress.is_none());
}
