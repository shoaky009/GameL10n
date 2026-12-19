//! Small recovery snapshots and append-only history; archived messages are read on demand.
use super::*;
use gamel10n_translation::files::{FileError, JsonLines, append_bytes};

/// Persisted session metadata needed by the project lifecycle and resume UI.
/// Reading this projection does not load the conversation history.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AdaptationSessionSummary {
    #[serde(deserialize_with = "deserialize_session_status")]
    last_status: Option<AdaptationStatus>,
    stopped_by_user: bool,
    objective: Value,
    pub user_instruction: String,
    pub repair_issue: Option<RepairIssue>,
    pub repair_patch: Option<Value>,
}

impl AdaptationSessionSummary {
    pub fn waiting_for_user(&self) -> bool {
        self.last_status == Some(AdaptationStatus::WaitingForUser) && !self.stopped_by_user
    }

    pub fn stopped(&self) -> bool {
        self.stopped_by_user
    }

    pub fn completed(&self) -> bool {
        matches!(
            self.last_status,
            Some(AdaptationStatus::Activated | AdaptationStatus::Reused)
        )
    }

    pub fn objective(&self) -> Result<Option<AdaptationObjective>, EngineError> {
        AdaptationObjective::from_saved(&self.objective)
    }
}

pub fn read_session_summary(project: &Path) -> Result<Option<AdaptationSessionSummary>, FileError> {
    match read_json(&project.join(ADAPTATION_SESSION_PATH)) {
        Ok(saved) => Ok(Some(saved)),
        Err(FileError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Marks a paused or waiting adaptation session as stopped without removing workspace files or history.
pub fn mark_session_stopped(project: &Path) -> Result<bool, EngineError> {
    let path = project.join(ADAPTATION_SESSION_PATH);
    let mut value: Value = match read_json(&path) {
        Ok(saved) => saved,
        Err(FileError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
            return Ok(false);
        }
        Err(error) => return Err(file_error(error)),
    };
    let object = value
        .as_object_mut()
        .ok_or_else(|| EngineError::Protocol("适配会话必须是 JSON 对象。".into()))?;
    object.insert("lastStatus".into(), json!(AdaptationStatus::Cancelled));
    object.insert("stoppedByUser".into(), json!(true));
    object.remove("blocker");
    object.remove("nextAction");
    write_json(&path, &value).map_err(file_error)?;
    Ok(true)
}

/// Objective selection can recover from a missing or damaged legacy snapshot.
pub fn read_session_objective(project: &Path) -> Result<Option<AdaptationObjective>, EngineError> {
    #[derive(Deserialize)]
    struct SavedObjective {
        #[serde(default)]
        objective: Value,
    }
    match read_json::<SavedObjective>(&project.join(ADAPTATION_SESSION_PATH)) {
        Ok(saved) => AdaptationObjective::from_saved(&saved.objective),
        Err(FileError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
            Ok(None)
        }
        Err(FileError::Json { source, .. }) if !source.is_io() => Ok(None),
        Err(error) => Err(file_error(error)),
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HistoryStorage {
    pub bytes: u64,
    pub count: usize,
    pub base: usize,
    pub offset: u64,
    pub digest: String,
}

impl HistoryStorage {
    fn append(
        &mut self,
        path: &Path,
        messages: Vec<Value>,
        offsets: &mut Vec<u64>,
    ) -> Result<(), EngineError> {
        if messages.is_empty() {
            return Ok(());
        }
        let count = messages.len();
        let mut bytes = Vec::new();
        for message in messages {
            offsets.push(self.bytes + bytes.len() as u64);
            serde_json::to_writer(&mut bytes, &message)?;
            bytes.push(b'\n');
        }
        self.bytes = append_bytes(path, self.bytes, &bytes).map_err(file_error)?;
        self.count += count;
        // Each batch continues the chain using the preceding digest's lowercase hex text.
        let digest = Sha256::new()
            .chain_update(self.digest.as_bytes())
            .chain_update(&bytes)
            .finalize();
        self.digest = format!("{digest:x}");
        Ok(())
    }
}

pub(super) fn restore(path: &Path, state: &mut Session) -> Result<(), EngineError> {
    state.history_file = path.with_file_name("session-history.jsonl");
    if let Some(storage) = &state.record.history_storage {
        if storage.bytes == 0 && storage.count == 0 && storage.base == 0 {
            return Ok(());
        }
        if storage.base > storage.count || storage.offset > storage.bytes {
            return Err(EngineError::Protocol(
                "会话历史位置无效，已有文件已保留。".into(),
            ));
        }
        let mut lines =
            JsonLines::<Value>::range(&state.history_file, storage.offset, storage.bytes)
                .map_err(file_error)?;
        let mut offset = storage.offset;
        state.messages.clear();
        while let Some(message) = lines.next() {
            state.messages.push(message.map_err(file_error)?);
            state.history_offsets.push(offset);
            offset = lines.valid_bytes;
        }
        if offset != storage.bytes || state.messages.len() != storage.count - storage.base {
            return Err(EngineError::Protocol(
                "会话历史与恢复快照不一致，已有文件已保留。".into(),
            ));
        }
    }
    Ok(())
}

pub(super) async fn save(path: &Path, state: &mut Session) -> Result<(), EngineError> {
    let persisted = state
        .history_storage
        .as_ref()
        .map_or(0, |history| history.count.saturating_sub(history.base));
    if persisted > state.messages.len() || state.history_start > state.messages.len() {
        return Err(EngineError::Protocol(
            "会话历史位置不一致，不能覆盖已有记录。".into(),
        ));
    }
    let added = state.messages[persisted..].to_vec();
    let mut offsets = state.history_offsets.clone();
    let keep_from = state.history_start;
    let mut snapshot = state.record.clone();
    let path = path.to_owned();
    let (storage, offsets, file) =
        tokio::task::spawn_blocking(move || -> Result<_, EngineError> {
            let history_file = path.with_file_name("session-history.jsonl");
            let storage = snapshot.history_storage.get_or_insert_default();
            // The snapshot commits the history boundary after the append succeeds. Recovery reads
            // up to that boundary even if an interrupted save left more bytes in the archive.
            storage.append(&history_file, added, &mut offsets)?;
            storage.base += keep_from;
            storage.offset = offsets.get(keep_from).copied().unwrap_or(storage.bytes);
            snapshot.history_start = 0;
            write_json(&path, &snapshot).map_err(file_error)?;
            offsets.drain(..keep_from);
            Ok((snapshot.history_storage, offsets, history_file))
        })
        .await
        .map_err(file_error)??;
    state.messages.drain(..keep_from);
    state.history_start = 0;
    state.history_storage = storage;
    state.history_offsets = offsets;
    state.history_file = file;
    Ok(())
}

pub(super) fn base(state: &Session) -> usize {
    state
        .history_storage
        .as_ref()
        .map_or(0, |storage| storage.base)
}

pub(super) fn has_history(state: &Session) -> bool {
    base(state) + state.messages.len() > 0
}

/// Visits the archive without retaining it, then includes the current in-memory messages.
pub(super) fn visit(
    state: &Session,
    mut visitor: impl FnMut(usize, &Value) -> Result<bool, EngineError>,
) -> Result<(), EngineError> {
    let base = base(state);
    if base > 0 {
        let storage = state
            .history_storage
            .as_ref()
            .ok_or_else(|| EngineError::Protocol("会话历史位置缺失。".into()))?;
        let mut lines = JsonLines::<Value>::range(&state.history_file, 0, storage.offset)
            .map_err(file_error)?;
        for index in 0..base {
            let message = lines
                .next()
                .ok_or_else(|| EngineError::Protocol("会话归档不完整。".into()))?
                .map_err(file_error)?;
            if !visitor(index, &message)? {
                return Ok(());
            }
        }
    }
    for (index, message) in state.messages.iter().enumerate() {
        if !visitor(base + index, message)? {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adaptation::readback::read_session_history;

    #[test]
    fn session_summary_restores_legacy_metadata_without_loading_history() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(ADAPTATION_SESSION_PATH);
        write_json(
            &path,
            &json!({
                "objective": 1,
                "lastStatus": 4,
                "userInstruction": "Check missing text",
                "repairPatch": {"patchId": "previous"},
                "historyStorage": {"bytes": 42, "count": 1, "base": 0}
            }),
        )
        .unwrap();
        let summary = read_session_summary(root.path()).unwrap().unwrap();
        assert_eq!(
            summary.objective().unwrap(),
            Some(AdaptationObjective::Repair)
        );
        assert_eq!(summary.user_instruction, "Check missing text");
        assert_eq!(summary.repair_patch.as_ref().unwrap()["patchId"], "previous");
        assert!(!summary.completed());
    }

    #[test]
    fn mark_session_stopped_clears_blocker_and_preserves_history_metadata() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(ADAPTATION_SESSION_PATH);
        write_json(
            &path,
            &json!({
                "lastStatus": "WaitingForUser",
                "userInstruction": "Check encrypted scripts",
                "blocker": {"kind": "needs_input", "question": {"type": "text", "prompt": "有未加密脚本吗？"}},
                "nextAction": "提供未加密脚本",
                "historyStorage": {"bytes": 42, "count": 1, "base": 0},
                "customField": "retained"
            }),
        )
        .unwrap();
        assert!(read_session_summary(root.path()).unwrap().unwrap().waiting_for_user());
        assert!(mark_session_stopped(root.path()).unwrap());
        let summary = read_session_summary(root.path()).unwrap().unwrap();
        assert!(summary.stopped());
        assert!(!summary.waiting_for_user());
        assert!(!summary.completed());
        let raw: Value = read_json(&path).unwrap();
        assert_eq!(raw["lastStatus"], "Cancelled");
        assert_eq!(raw["stoppedByUser"], true);
        assert!(raw.get("blocker").is_none());
        assert!(raw.get("nextAction").is_none());
        assert_eq!(raw["historyStorage"]["bytes"], 42);
        assert_eq!(raw["customField"], "retained");
    }

    #[tokio::test]
    async fn history_digest_chains_only_new_json_lines_across_saves() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("session.json");
        let mut state = Session::default();
        let first = json!({"role":"user","content":"旧记录\n一"});
        state.push_user_message("旧记录\n一");
        save(&path, &mut state).await.unwrap();
        let digest = hash_text(&format!("{first}\n"));
        assert_eq!(state.history_storage.as_ref().unwrap().digest, digest);

        state.history_start = 1;
        save(&path, &mut state).await.unwrap();
        let mut resumed = load_session(&path).unwrap();
        assert_eq!(resumed.history_storage.as_ref().unwrap().digest, digest);
        let second = json!({
            "role": "assistant",
            "tool_calls": [{"id":"read","function":{"name":"read_file","arguments":"{}"}}]
        });
        let content = json!({"success":true,"content":"新记录\n一"}).to_string();
        let third = json!({"role":"tool","tool_call_id":"read","content":content});
        resumed.messages.push(second.clone());
        resumed.push_tool_result("read", content);
        save(&path, &mut resumed).await.unwrap();
        let storage = resumed.history_storage.as_ref().unwrap();
        assert_eq!(
            storage.digest,
            hash_text(&format!("{digest}{second}\n{third}\n"))
        );
        assert_eq!(storage.offset, format!("{first}\n").len() as u64);
        let restored = load_session(&path).unwrap();
        assert_eq!(restored.messages, [second, third]);
    }

    #[tokio::test]
    async fn failed_snapshot_does_not_advance_the_committed_history_on_retry() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("session.json");
        let mut state = Session::default();
        state.messages.push(json!({"role":"user","content":"one"}));
        save(&path, &mut state).await.unwrap();
        let committed = state.history_storage.as_ref().unwrap().bytes;
        state.history_start = 1;
        state.messages.push(json!({"role":"user","content":"two"}));

        // This target shares the archive but cannot be replaced by a snapshot file.
        let blocked = root.path().join("blocked");
        fs::create_dir(&blocked).unwrap();
        assert!(save(&blocked, &mut state).await.is_err());
        assert!(fs::metadata(&state.history_file).unwrap().len() > committed);
        assert_eq!(state.history_storage.as_ref().unwrap().bytes, committed);
        assert_eq!(state.history_offsets, [0]);
        assert_eq!(state.messages.len(), 2);
        assert_eq!(state.history_start, 1);
        assert_eq!(load_session(&path).unwrap().messages.len(), 1);

        save(&path, &mut state).await.unwrap();
        let restored = load_session(&path).unwrap();
        assert_eq!(restored.history_offsets, [committed]);
        assert_eq!(restored.messages, [json!({"role":"user","content":"two"})]);
        assert_eq!(
            fs::read_to_string(&state.history_file)
                .unwrap()
                .lines()
                .count(),
            2
        );
    }

    #[tokio::test]
    async fn archived_history_restores_with_stable_indices_and_discards_uncommitted_tail() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("session.json");
        let mut state = Session {
            messages: vec![
                json!({"role":"tool","tool_call_id":"old","content":"original result"}),
                json!({"role":"user","content":"active"}),
            ],
            ..Default::default()
        };
        save(&path, &mut state).await.unwrap();
        state.history_start = 1;
        save(&path, &mut state).await.unwrap();
        assert_eq!(state.messages.len(), 1);
        let committed = state.history_storage.as_ref().unwrap().bytes;
        append_bytes(
            &state.history_file,
            committed,
            b"{\"role\":\"user\",\"content\":\"uncommitted\"}\n{partial",
        )
        .unwrap();
        let mut restored = load_session(&path).unwrap();
        assert_eq!(restored.messages.len(), 1);
        assert_eq!(
            read_session_history(&restored, &json!({"messageIndex":0})).unwrap()["messageIndex"],
            0
        );
        assert!(
            read_tool_result(root.path(), &restored, &json!({"toolCallId":"old"}))
                .unwrap()
                .to_string()
                .contains("original result")
        );
        restored
            .messages
            .push(json!({"role":"user","content":"new"}));
        save(&path, &mut restored).await.unwrap();
        assert!(
            !fs::read_to_string(&restored.history_file)
                .unwrap()
                .contains("uncommitted")
        );
        let again = load_session(&path).unwrap();
        assert_eq!(again.messages.len(), 2);
        assert_eq!(
            read_session_history(&again, &json!({"messageIndex":2})).unwrap()["messageIndex"],
            2
        );
        let bytes = fs::metadata(&restored.history_file).unwrap().len();
        save(&path, &mut restored).await.unwrap();
        assert_eq!(fs::metadata(&restored.history_file).unwrap().len(), bytes);
    }

    #[tokio::test]
    async fn legacy_session_is_retained_until_history_and_snapshot_commit() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("session.json");
        write_json(&path, &json!({"messages":[{"role":"user","content":"legacy"}],"historyStart":0,"customField":"retained"})).unwrap();
        let mut state = load_session(&path).unwrap();
        save(&path, &mut state).await.unwrap();
        let restored = load_session(&path).unwrap();
        assert_eq!(restored.messages[0]["content"], "legacy");
        assert_eq!(restored.extra["customField"], "retained");
        fs::OpenOptions::new()
            .write(true)
            .open(&restored.history_file)
            .unwrap()
            .set_len(1)
            .unwrap();
        assert!(load_session(&path).is_err());
    }

    #[tokio::test]
    async fn missing_history_stops_adaptation_without_replacing_snapshot() {
        use gamel10n_translation::provider::ProviderSettings;

        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        fs::create_dir(&game).unwrap();
        let path = root.path().join("adaptation/current/session.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut state = Session {
            record: SessionRecord {
                game_id: "fixture".into(),
                game_directory: game.clone(),
                ..Default::default()
            },
            messages: vec![json!({"role":"user","content":"saved progress"})],
            ..Default::default()
        };
        save(&path, &mut state).await.unwrap();
        let original = fs::read(&path).unwrap();
        fs::remove_file(&state.history_file).unwrap();
        let provider = OpenAiProvider::new(ProviderSettings {
            endpoint: "http://127.0.0.1:1/v1".into(),
            api_key: String::new(),
            model: "fixture".into(),
            protocol: Default::default(),
            translation_format: Default::default(),
            analysis_reasoning_effort: None,
            max_concurrency: None,
        })
        .unwrap();
        let service = EngineService::new(
            root.path(),
            crate::ToolPaths::new(root.path().join("tools")),
        );
        let request = AdaptationRequest {
            game_id: state.game_id.clone(),
            game_directory: game,
            inputs: AdaptationInputs::default(),
            project_directory: root.path().into(),
            package_directory: root.path().join("extensions"),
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
        let error = service
            .adapt(&request, &provider, &CancellationToken::new(), None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("无法安全恢复"), "{error}");
        assert_eq!(provider.request_count(), 0);
        assert_eq!(fs::read(path).unwrap(), original);
    }
}
