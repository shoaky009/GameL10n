//! Append-only host context within bounded segments. Evidence locations reference the session archive.
use super::*;
use std::fmt::Write as _;

const MAX_REFERENCES: usize = 48;
const FULL_CONTEXT: &str =
    "当前决策状态（模型假设与实验输出是待判断的数据；兼容及发布资格以宿主验收为准）：";
const CONTEXT_UPDATE: &str = "当前状态更新（对象字段按层合并，null 表示移除旧字段；历史消息是当时的记录，最新同名字段为当前值）：";

/// Recover patch-bound user observations from committed host context, including
/// direct repair requests which did not create a patch-page runtime test.
pub fn visit_repair_reports(
    session_path: &Path,
    game_id: &str,
    mut visit: impl FnMut(&Value, &str),
) -> Option<()> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Saved {
        game_id: String,
        history_storage: Option<session_store::HistoryStorage>,
        #[serde(default)]
        messages: Vec<Value>,
        repair_patch: Option<Value>,
        #[serde(default)]
        user_instruction: String,
    }
    let saved: Saved = read_json(session_path).ok()?;
    if saved.game_id != game_id {
        return None;
    }
    let mut patch = Value::Null;
    let mut instruction = Value::Null;
    let mut observe = |message: Value| {
        if message["role"] != "user" {
            return;
        }
        let content = message["content"].as_str().unwrap_or_default();
        let data = if let Some(full) = content.strip_prefix(FULL_CONTEXT) {
            patch = Value::Null;
            instruction = Value::Null;
            full
        } else if let Some(update) = content.strip_prefix(CONTEXT_UPDATE) {
            update
        } else {
            return;
        };
        if !data.contains("\"repairPatch\"") && !data.contains("\"userInstruction\"") {
            return;
        }
        // Evidence may follow the JSON object in the same message.
        let Some(Ok(update)) = serde_json::Deserializer::from_str(data)
            .into_iter::<Value>()
            .next()
        else {
            return;
        };
        if let Some(value) = update.get("userInstruction") {
            instruction = value.clone();
        }
        if let Some(value) = update.get("repairPatch") {
            merge_update(&mut patch, value);
        }
        visit(&patch, instruction.as_str().unwrap_or_default());
    };
    if let Some(storage) = saved.history_storage {
        let history = session_path.with_file_name("session-history.jsonl");
        for item in
            gamel10n_translation::files::JsonLines::range(&history, 0, storage.bytes).ok()?
        {
            observe(item.ok()?);
        }
    } else {
        saved.messages.into_iter().for_each(observe);
    }
    if let Some(patch) = saved.repair_patch {
        visit(&patch, &saved.user_instruction);
    }
    Some(())
}

fn merge_update(target: &mut Value, update: &Value) {
    if let (Some(object), Some(fields)) = (target.as_object_mut(), update.as_object()) {
        for (key, value) in fields {
            merge_update(object.entry(key).or_insert(Value::Null), value);
        }
    } else {
        *target = update.clone();
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct DecisionState {
    pub current_problem: Option<Problem>,
    pub hypotheses: Vec<Hypothesis>,
    pub evidence_refs: Vec<EvidenceRef>,
    pub problem_start: usize,
    pub references: String,
    sent_context: SentContext,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
struct SentContext {
    snapshot: Value,
    evidence: BTreeMap<String, String>,
    protocol_sent: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Problem {
    pub id: String,
    pub layer: Layer,
    pub question: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Layer {
    Workflow,
    EngineFamily,
    EngineVariant,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Hypothesis {
    pub statement: String,
    pub status: HypothesisStatus,
    #[serde(default)]
    pub evidence: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum HypothesisStatus {
    Open,
    Supported,
    Refuted,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EvidenceRef {
    pub tool_call_id: String,
    pub tool: String,
    pub message_index: usize,
    pub question_id: Option<String>,
    /// Digest of the host's existing staged-input hashes, not another copy of those hashes.
    pub input_fingerprint: Option<String>,
}

pub(super) struct Context {
    pub replay: history::Replay,
    pub visible_bytes: usize,
    pub retained_bytes: usize,
    pub selected_start: usize,
    pub evidence_count: usize,
    pub components: Value,
}

pub(super) fn reset_context(state: &mut Session) {
    state.decision.sent_context = SentContext::default();
}

pub(super) fn record_reply(
    state: &mut Session,
    question: String,
    reply: &str,
    repair: bool,
) -> Result<(), EngineError> {
    let key = if repair {
        "repairReplies"
    } else {
        "blockerReplies"
    };
    let pair = if let Some((preview, readback)) = long_feedback(reply, "blockerReply") {
        state
            .extra
            .insert("blockerReplyText".into(), Value::from(reply));
        json!({"request":question, "reply":preview, "readback":readback})
    } else {
        state.extra.remove("blockerReplyText");
        json!({"request":question, "reply":reply})
    };
    let replies = state
        .extra
        .entry(key.to_owned())
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| EngineError::Protocol("会话问答记录格式无效。".into()))?;
    replies.retain(|prior| *prior != pair);
    // Keep older exchanges short. Only the latest reply has a live readback source.
    if let Some(prior) = replies.last_mut().and_then(Value::as_object_mut) {
        prior.remove("readback");
        for key in ["request", "reply"] {
            if let Some(Value::String(text)) = prior.get_mut(key)
                && let Some((end, _)) = text.char_indices().nth(480)
            {
                text.truncate(end);
                text.push('…');
            }
        }
    }
    replies.push(pair);
    if replies.len() > 3 {
        replies.remove(0);
    }
    // Resend only this field when a new submission repeats the entire pair.
    if let Some(snapshot) = state.decision.sent_context.snapshot.as_object_mut() {
        snapshot.remove(key);
    }
    Ok(())
}

fn changes(before: &Value, after: &Value) -> Option<Value> {
    if before == after {
        return None;
    }
    let (Some(before), Some(after)) = (before.as_object(), after.as_object()) else {
        return Some(after.clone());
    };
    let mut updated = serde_json::Map::new();
    for (key, value) in after {
        if let Some(change) = changes(before.get(key).unwrap_or(&Value::Null), value) {
            updated.insert(key.clone(), change);
        }
    }
    for key in before.keys().filter(|key| !after.contains_key(*key)) {
        updated.insert(key.clone(), Value::Null);
    }
    Some(Value::Object(updated))
}

/// Measure the encoded payload without counting the heading or serializing twice.
fn append_context_json(content: &mut String, heading: &str, value: &Value) -> usize {
    content.push_str(heading);
    let start = content.len();
    let _ = write!(content, "{value}");
    content.len() - start
}

fn long_feedback(full: &str, source: &str) -> Option<(String, Value)> {
    full.chars().nth(6000)?;
    let preview = format!(
        "{}\n[…]\n{}",
        first_chars(full, 1536),
        last_chars(full, 1536)
    );
    let readback = json!({
        "tool":"read_session_history","arguments":{"source":source},
        "totalCharacters":full.encode_utf16().count(),"sha256":hash_text(full)
    });
    Some((preview, readback))
}

fn bounded(value: &Value, limit: usize) -> Value {
    let text = value.to_string();
    if text.chars().count() <= limit {
        value.clone()
    } else {
        json!({"preview":first_chars(&text,limit),"truncated":true,"readBack":"read_session_history or read_tool_result"})
    }
}

pub(super) fn input_fingerprint(state: &Session) -> Option<String> {
    state
        .extra
        .get("resourceHashes")
        .and_then(Value::as_object)
        .map(|value| hash_text(&json!(value.iter().collect::<BTreeMap<_, _>>()).to_string()))
}

fn message_id(message: &Value) -> Option<&str> {
    if message["role"] != "tool" && message["type"] != "function_call_output" {
        return None;
    }
    message["tool_call_id"]
        .as_str()
        .or_else(|| message["call_id"].as_str())
}

pub(super) fn validate_question_id(id: &str) -> Result<(), EngineError> {
    if id.is_empty()
        || id.len() > 80
        || !id.chars().all(|c| c.is_alphanumeric() || "-_.".contains(c))
    {
        return Err(EngineError::Protocol(
            "问题 ID 必须为 1～80 字节的字母、数字或 -_.。".into(),
        ));
    }
    Ok(())
}

/// Runs inside report_progress, so bookkeeping can accompany the actual experiment or edit.
pub(super) fn update(state: &mut Session, args: &Value) -> Result<(), EngineError> {
    if ["problem", "hypotheses", "evidenceRefs"]
        .iter()
        .all(|key| args.get(key).is_none())
    {
        return Ok(());
    }
    let problem: Option<Problem> = args
        .get("problem")
        .map(|p| serde_json::from_value(p.clone()))
        .transpose()?;
    if let Some(problem) = &problem {
        validate_question_id(&problem.id)?;
        if problem.question.trim().is_empty() || problem.question.chars().count() > 600 {
            return Err(EngineError::Protocol("当前问题必须为 1～600 字符。".into()));
        }
    }
    let hypotheses: Option<Vec<Hypothesis>> = args
        .get("hypotheses")
        .map(|p| serde_json::from_value(p.clone()))
        .transpose()?;
    if let Some(items) = &hypotheses
        && (items.len() > 4
            || items.iter().any(|h| {
                h.statement.trim().is_empty()
                    || h.statement.chars().count() > 600
                    || h.evidence.len() > 3
            }))
    {
        return Err(EngineError::Protocol(
            "假设最多 4 项，每项 1～600 字符及最多 3 个证据调用 ID。".into(),
        ));
    }
    let explicit: Vec<String> = args
        .get("evidenceRefs")
        .map(|p| serde_json::from_value(p.clone()))
        .transpose()?
        .unwrap_or_default();
    if explicit.len() > 8 {
        return Err(EngineError::Protocol("显式证据引用最多 8 项。".into()));
    }
    let requested: BTreeSet<_> = explicit
        .iter()
        .chain(hypotheses.iter().flatten().flat_map(|h| h.evidence.iter()))
        .cloned()
        .collect();
    if requested.iter().any(|id| id.is_empty() || id.len() > 200) {
        return Err(EngineError::Protocol("证据调用 ID 无效。".into()));
    }
    let mut refs = state.decision.evidence_refs.clone();
    let missing: BTreeSet<_> = requested
        .iter()
        .filter(|id| !refs.iter().any(|r| &r.tool_call_id == *id))
        .cloned()
        .collect();
    if !missing.is_empty() {
        let mut names = BTreeMap::new();
        session_store::visit(state, |index, message| {
            for (id, name) in history::calls(message) {
                if missing.contains(id) {
                    names.insert(id.to_owned(), name.to_owned());
                }
            }
            if let Some(id) = message_id(message)
                .filter(|id| missing.contains(*id) && !refs.iter().any(|r| r.tool_call_id == *id))
            {
                refs.push(EvidenceRef {
                    tool_call_id: id.into(),
                    tool: names.get(id).cloned().unwrap_or_default(),
                    message_index: index,
                    question_id: None,
                    input_fingerprint: None,
                });
            }
            Ok(true)
        })?;
        if missing
            .iter()
            .any(|id| !refs.iter().any(|r| &r.tool_call_id == id))
        {
            return Err(EngineError::Protocol(
                "证据 ID 必须对应已有工具结果；未执行步骤和模型说明不能作为宿主证据。".into(),
            ));
        }
    }
    let switched = problem.as_ref().is_some_and(|p| {
        state
            .decision
            .current_problem
            .as_ref()
            .is_none_or(|old| old.id != p.id)
    });
    if switched {
        state.decision.problem_start = session_store::base(state) + state.messages.len();
        state.decision.hypotheses.clear();
    }
    if let Some(problem) = problem {
        state.decision.current_problem = Some(problem);
    }
    if let Some(hypotheses) = hypotheses {
        state.decision.hypotheses = hypotheses;
    }
    for reference in &mut refs {
        if requested.contains(&reference.tool_call_id) {
            reference.question_id = state
                .decision
                .current_problem
                .as_ref()
                .map(|p| p.id.clone());
        }
    }
    refs.sort_by_key(|r| requested.contains(&r.tool_call_id));
    state.decision.evidence_refs = refs;
    trim_references(state);
    Ok(())
}

fn trim_references(state: &mut Session) {
    let pinned: BTreeSet<_> = state
        .record
        .decision
        .hypotheses
        .iter()
        .flat_map(|h| h.evidence.iter())
        .collect();
    while state.record.decision.evidence_refs.len() > MAX_REFERENCES {
        let Some(index) = state
            .record
            .decision
            .evidence_refs
            .iter()
            .position(|r| !pinned.contains(&r.tool_call_id))
        else {
            break;
        };
        state.record.decision.evidence_refs.remove(index);
    }
}

pub(super) fn record(state: &mut Session, call: &ToolCall, args: &Value) {
    if matches!(
        call.name.as_str(),
        "report_progress"
            | "checkpoint"
            | "load_tool_groups"
            | "read_tool_result"
            | "read_session_history"
            | "read_file"
            | "list_files"
            | "search_text"
            | "finish"
    ) {
        return;
    }
    let reference = EvidenceRef {
        tool_call_id: call.id.clone(),
        tool: call.name.clone(),
        message_index: session_store::base(state) + state.messages.len(),
        question_id: args["questionId"].as_str().map(str::to_owned).or_else(|| {
            state
                .decision
                .current_problem
                .as_ref()
                .map(|p| p.id.clone())
        }),
        input_fingerprint: input_fingerprint(state),
    };
    state.decision.evidence_refs.push(reference);
    trim_references(state);
}

pub(super) fn reset_problem(state: &mut Session) {
    state.decision.current_problem = None;
    state.decision.hypotheses.clear();
    state.decision.problem_start = session_store::base(state) + state.messages.len();
}

pub(super) fn bootstrap(state: &mut Session) {
    if !state.decision.evidence_refs.is_empty() {
        return;
    }
    let names: BTreeMap<_, _> = state.messages.iter().flat_map(history::calls).collect();
    let refs = state
        .messages
        .iter()
        .enumerate()
        .rev()
        .filter_map(|(index, message)| {
            let id = message_id(message)?;
            Some(EvidenceRef {
                tool_call_id: id.into(),
                tool: names.get(id).copied().unwrap_or_default().into(),
                message_index: session_store::base(state) + index,
                question_id: None,
                input_fingerprint: None,
            })
        })
        .take(MAX_REFERENCES)
        .collect::<Vec<_>>();
    state.decision.evidence_refs = refs.into_iter().rev().collect();
}

fn verification_summary(state: &Session, key: &str) -> Option<Value> {
    let cache = state.extra.get(key)?;
    if let Some(error) = cache.get("compilationError") {
        return Some(json!({"stage":"compilation","passed":false,"error":bounded(error,2048)}));
    }
    let result = cache.get("result")?;
    if key == VERIFICATION_CACHE_KEY
        && result["passed"] == true
        && let Some(failure) = state.verification.as_ref().filter(|result| !result.passed)
    {
        return Some(json!({
            "stage":"verification",
            "passed":false,
            "diagnostics":bounded(&json!(failure.diagnostics),2048),
            "issues":bounded(&json!(failure.issues),2048),
        }));
    }
    let mut summary = serde_json::Map::new();
    for key in [
        "passed",
        "stage",
        "id",
        "version",
        "trialFiles",
        "trialBytes",
        "diagnostics",
        "issues",
        "coveragePending",
        "extractedSources",
        "nextAction",
    ] {
        if let Some(value) = result.get(key) {
            summary.insert(key.into(), bounded(value, 2048));
        }
    }
    Some(Value::Object(summary))
}

fn prune_empty(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for child in map.values_mut() {
                prune_empty(child);
            }
            map.retain(|_, child| match child {
                Value::Null => false,
                Value::String(text) => !text.is_empty(),
                Value::Array(items) => !items.is_empty(),
                Value::Object(entries) => !entries.is_empty(),
                _ => true,
            });
        }
        Value::Array(items) => {
            for child in items.iter_mut() {
                prune_empty(child);
            }
        }
        _ => {}
    }
}

fn staged_resources_summary(hashes: &serde_json::Map<String, Value>) -> Value {
    const LIMIT: usize = 64;
    let mut keys: Vec<&str> = hashes.keys().map(String::as_str).collect();
    // Surface top-level game files (main EXE/archives) ahead of nested plugin DLLs so
    // executables are not truncated away when a plugin directory contains dozens of files.
    keys.sort_by(|left, right| {
        let left_nested = left.contains('/') || left.contains('\\');
        let right_nested = right.contains('/') || right.contains('\\');
        left_nested.cmp(&right_nested).then_with(|| left.cmp(right))
    });
    let truncated = keys.len() > LIMIT;
    let paths: Vec<&str> = keys.into_iter().take(LIMIT).collect();
    let mut summary = json!({"count": hashes.len(), "paths": paths});
    if truncated {
        summary["truncated"] = json!(true);
    }
    summary
}

fn snapshot(
    state: &Session,
    workspace: &Path,
    disabled: &BTreeSet<String>,
    has_recent_turns: bool,
) -> Value {
    use std::io::Read;
    let work_notes = resolve_relative(workspace, "work/status.md")
        .ok()
        .and_then(|path| fs::File::open(path).ok())
        .and_then(|file| {
            let mut text = Vec::new();
            file.take(32 * 1024).read_to_end(&mut text).ok()?;
            Some(first_chars(&String::from_utf8_lossy(&text), 8000).to_owned())
        });
    let discovery = state
        .extra
        .get("builtinDiscovery")
        .filter(|value| value.is_object())
        .map(|value| {
            let mut report = value.clone();
            if let Some(candidates) = report["candidates"].as_array_mut() {
                candidates.retain(|candidate| {
                    !candidate["adapterId"]
                        .as_str()
                        .is_some_and(|id| disabled.contains(id))
                });
            }
            bounded(&report, 4000)
        });
    const DECISION_SUMMARY_FIELD_CHARS: usize = 2048;
    const DECISION_STANDARD_BLOCK_CHARS: usize = 3000;
    const DECISION_LARGE_BLOCK_CHARS: usize = 6000;
    let probes = if !has_recent_turns {
        state.extra.get("successfulProbes")
    } else {
        state.extra.get("compactedSuccessfulProbes")
    }
    .map(|value| bounded(value, DECISION_STANDARD_BLOCK_CHARS));
    let completed_reports = if !has_recent_turns {
        state.extra.get("completedReports")
    } else {
        state.extra.get("compactedReports")
    }
    .map(|value| bounded(value, DECISION_STANDARD_BLOCK_CHARS));
    let last_breakthrough = if !has_recent_turns {
        state.extra.get("lastBreakthrough")
    } else {
        state.extra.get("compactedBreakthrough")
    }
    .filter(|value| value.is_object() && !value["message"].as_str().unwrap_or_default().is_empty())
    .map(|value| bounded(value, 600));
    let notes_turn = state.extra.get("notesTurn").and_then(Value::as_u64);
    let release_files = super::components::visible_release_files(&state.release_files);
    let host_state = json!({
            "recognition":bounded(&json!(state.recognition),DECISION_SUMMARY_FIELD_CHARS),"family":bounded(&state.family,DECISION_SUMMARY_FIELD_CHARS),
            "verification":verification_summary(state,VERIFICATION_CACHE_KEY),
            "recordedVerification":state.verification.as_ref().filter(|_|!state.extra.contains_key(VERIFICATION_CACHE_KEY)).map(|v| json!({"passed":v.passed,"originalRoundtripPassed":v.original_roundtrip_passed,"diagnostics":v.diagnostics,"units":v.units,"runtimeTested":v.runtime_tested})),
            "discovery":verification_summary(state,DISCOVERY_VERIFICATION_CACHE_KEY),
            "trial":verification_summary(state,TRIAL_VERIFICATION_CACHE_KEY),
            "verificationUse":"Cached results describe their recorded inputs. Only the existing verifier can reuse them after checking current fingerprints; script reports and model claims cannot activate support.",
            "verifiedPackage":state.verified_package.as_ref().map(|p| json!({"id":p["id"],"version":p["version"]})),
            "verifiedFingerprint":state.verified_fingerprint,
            "textCoverage":bounded(&state.text_coverage,DECISION_LARGE_BLOCK_CHARS),
            "observedOriginalDialogueFont":font::previous_source_font(state),
            "gdiStartupAdvice":state.extra.get("gdiStartupAdvice"),
            "inputBinding":state.extra.get("inputBinding"),"resourceChanges":state.extra.get("resourceChanges"),
            "stagedInputFingerprint":input_fingerprint(state),
            "stagedResources":state.extra.get("resourceHashes").and_then(Value::as_object).map(staged_resources_summary),
            "sourceFiles":super::flow::workspace_files(workspace,"src",32),
            "workFiles":super::flow::workspace_files(workspace,"work",8),
            "releaseFiles":release_files.clone().take(32).map(|f| &f.path).collect::<Vec<_>>(),
            "releaseFileCount":release_files.count(),"resourcePatterns":state.resource_patterns,
            "engineReference":state.extra.get("engineReference"),
            "builtinDiscovery":discovery,
            "builtinProbes":state.extra.get("builtinProbes").map(|v| bounded(v,DECISION_STANDARD_BLOCK_CHARS)),
            "builtinTrials":crate::adaptation_context::builtin_trial_summaries(state),
            "workspaceSamples":state.extra.get("workspaceSamples").map(|v|bounded(v,DECISION_STANDARD_BLOCK_CHARS)),
            "automaticTrials":state.extra.get("automaticTrials").map(|v| bounded(v,DECISION_STANDARD_BLOCK_CHARS)),
            "automaticArchiveTrials":state.extra.get("automaticArchiveTrials").map(|v| bounded(v,10000)),
            "publishedReuse":state.extra.get("publishedReuse").map(|v| bounded(v,DECISION_STANDARD_BLOCK_CHARS)),
            "automaticTemplate":state.extra.get("automaticTemplate").map(|v| bounded(v,DECISION_STANDARD_BLOCK_CHARS)),
            "successfulProbes":probes,
            "completedReports":completed_reports,
            "launchInspection":state.extra.get("launchInspection").map(|v| bounded(v,DECISION_STANDARD_BLOCK_CHARS)),
            "reuseFailures":state.extra.get("reuseFailures").map(|v| bounded(v,DECISION_STANDARD_BLOCK_CHARS)),
            "previousFailures":state.extra.get("contextFailures").map(|v| bounded(v,DECISION_LARGE_BLOCK_CHARS)),
            "recentEvidence":state.extra.get("recoveryEvidenceIndex").map(|v| bounded(v,DECISION_LARGE_BLOCK_CHARS)),
            "nativeInspections":state.extra.get("compactedNativeInspections").map(|v| bounded(v,DECISION_STANDARD_BLOCK_CHARS))
    });
    let long_instruction = long_feedback(&state.user_instruction, "userInstruction");
    let (instruction, readback) = match &long_instruction {
        Some((preview, readback)) => (preview, Some(readback)),
        None => (&state.user_instruction, None),
    };
    let mut result = json!({
        "objective":state.objective,"userInstruction":instruction,"userInstructionReadback":readback,
        "blockerReplies":state.extra.get("blockerReplies"),
        "repairPatch":state.extra.get("repairPatch"),
        "failedBuildReplay":state.extra.get("failedBuildReplay"),
        "repairReplies":state.extra.get("repairReplies").map(|replies| json!({
            "exchanges":replies,
            "use":"这些是同一补丁同一问题的实机请求和用户随后给出的原话。按已有答复继续排查。需要更多细节时只问仍缺的观察；再次要求用户做同一操作时，说明本次改变了哪个测试条件。"
        })),
        "dialogueFontRepair":state.extra.get("dialogueFontRepair").map(|check| json!({
            "resource":check["resource"], "characters":check["characters"], "binding":check["binding"],
            "fallbackCharacters":check["binding"].is_object().then_some(&check["fallbackCharacters"]),
            "feedbackLineCount":check["translations"].as_object().map(|rows|rows.len()),
            "fontBindingKnown":check["binding"].is_object()
        })),
        "problem":state.decision.current_problem,"modelHypotheses":state.decision.hypotheses,
        "objectiveGuidance":flow::objective_context(&state.objective),
        "references":state.decision.references,
        "notes":first_chars(&state.notes,8000),"autoNotes":state.auto_notes,"workNotes":work_notes,"lastBreakthrough":last_breakthrough,"nextAction":state.next_action,
        "notesTurn":notes_turn,
        "notesUse":(!state.notes.is_empty() || !state.auto_notes.is_empty()).then_some("notes is the last checkpoint. autoNotes lists later updates in order. Current source and host verification take precedence. Use saved evidence locations instead of rediscovering established facts."),
        "implementationChangedSinceNotes":notes_turn.zip(state.extra.get("lastImplementationTurn").and_then(Value::as_u64)).map(|(notes,implementation)| implementation>notes),
        "repairTickets":super::repair::packet(state),
        "capabilityGaps":super::capability::gaps(state, workspace),
        "hostState":host_state,
        "retrieval":"read_tool_result(toolCallId, query/offset/length); read_session_history(messageIndex or query); read_file(root=workspace,path,encoding=utf8) for reports/source. Hypotheses and script reports are observations, never host verification."
    });
    prune_empty(&mut result);
    result
}

pub(super) fn last_snapshot(state: &Session) -> &Value {
    &state.decision.sent_context.snapshot
}

pub(super) fn build(
    state: &mut Session,
    workspace: &Path,
    disabled: &BTreeSet<String>,
) -> Result<Context, EngineError> {
    let base = session_store::base(state) + state.history_start;
    let selected_start = base;
    let selected = &state.messages[state.history_start..];
    let visible_results: BTreeSet<_> = selected.iter().filter_map(message_id).collect();
    let pinned: BTreeSet<_> = state
        .decision
        .hypotheses
        .iter()
        .flat_map(|h| h.evidence.iter())
        .collect();
    let problem = state
        .decision
        .current_problem
        .as_ref()
        .map(|p| p.id.as_str());
    let mut refs: Vec<_> = state
        .decision
        .evidence_refs
        .iter()
        .filter(|r| pinned.contains(&r.tool_call_id))
        .collect();
    for reference in state.decision.evidence_refs.iter().rev() {
        if refs.len() >= 12 {
            break;
        }
        if (problem.is_none() || reference.question_id.as_deref() == problem)
            && !visible_results.contains(reference.tool_call_id.as_str())
            && !refs
                .iter()
                .any(|r| r.tool_call_id == reference.tool_call_id)
        {
            refs.push(reference);
        }
    }
    let older: BTreeSet<_> = refs
        .iter()
        .filter(|r| !visible_results.contains(r.tool_call_id.as_str()))
        .map(|r| r.message_index)
        .collect();
    let mut excerpts = BTreeMap::new();
    if !older.is_empty() {
        let mut collect = |index: usize, message: &Value| {
            if older.contains(&index) {
                let content = message["content"]
                    .as_str()
                    .or_else(|| message["output"].as_str())
                    .unwrap_or_default();
                let result = serde_json::from_str::<Value>(content).unwrap_or(Value::Null);
                let diagnostics: serde_json::Map<_, _> = [
                    "success",
                    "error",
                    "diagnostics",
                    "stage",
                    "phase",
                    "exitCode",
                    "timedOut",
                    "report",
                    "reportError",
                    "reportContract",
                    "executionSucceeded",
                    "issues",
                    "scriptSha256",
                    "revision",
                    "questionId",
                ]
                .into_iter()
                .filter_map(|key| result.get(key).map(|v| (key.into(), bounded(v, 1200))))
                .collect();
                excerpts.insert(
                    index,
                    json!({"diagnostics":diagnostics,"reportIdentity":result.get("report").map(|report| json!({"file":report["file"],"sha256":report["sha256"],"status":report["status"],"tested":report["tested"],"matched":report["matched"]})),"preview":first_chars(content,1024)}),
                );
            }
        };
        let archive_base = session_store::base(state);
        for index in older.range(archive_base..) {
            if let Some(message) = state.messages.get(index - archive_base) {
                collect(*index, message);
            }
        }
        if let Some(last) = older.range(..archive_base).next_back().copied() {
            session_store::visit(state, |index, message| {
                collect(index, message);
                Ok(index < last)
            })?;
        }
    }
    let fingerprint = input_fingerprint(state);
    let evidence: Vec<_> = refs.iter()
        .filter(|reference| !visible_results.contains(reference.tool_call_id.as_str()))
        .map(|reference| json!({"reference":reference,"inputChanged":reference.input_fingerprint.as_ref().zip(fingerprint.as_ref()).map(|(old,new)|old!=new),"olderObservation":excerpts.get(&reference.message_index)}))
        .collect();
    let evidence_count = evidence.len();
    let has_recent_turns = !visible_results.is_empty();
    let snapshot = snapshot(state, workspace, disabled, has_recent_turns);
    let retrieval_ids: BTreeSet<_> = selected
        .iter()
        .flat_map(history::calls)
        .filter(|&(_, name)| matches!(name, "read_tool_result" | "read_session_history"))
        .map(|(id, _)| id.to_owned())
        .collect();
    let original_retrieval_bytes: usize = selected
        .iter()
        .filter(|message| message_id(message).is_some_and(|id| retrieval_ids.contains(id)))
        .map(visible_json_bytes)
        .sum();
    let original_count = selected.len();
    let mut new_evidence = Vec::new();
    for value in evidence {
        let id = value["reference"]["toolCallId"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let digest = hash_text(&value.to_string());
        if state.decision.sent_context.evidence.get(&id) != Some(&digest) {
            state.decision.sent_context.evidence.insert(id, digest);
            new_evidence.push(value);
        }
    }
    let mut injected_protocol_bytes = 0;
    if state.extra.get("protocolRead") == Some(&json!(true))
        && !state.decision.sent_context.protocol_sent
    {
        state.push_user_message(format!(
            "已读取的适配器协议：\n{}",
            crate::protocol::ADAPTER_PROTOCOL
        ));
        state.decision.sent_context.protocol_sent = true;
        injected_protocol_bytes = crate::protocol::ADAPTER_PROTOCOL.len();
    }
    let mut content = String::new();
    let previous = &state.decision.sent_context.snapshot;
    let snapshot_bytes = if previous.is_null() {
        append_context_json(&mut content, FULL_CONTEXT, &snapshot)
    } else if let Some(delta) = changes(previous, &snapshot) {
        append_context_json(&mut content, CONTEXT_UPDATE, &delta)
    } else {
        0
    };
    let evidence_bytes = if new_evidence.is_empty() {
        0
    } else {
        append_context_json(&mut content, "\n相关证据：", &Value::Array(new_evidence))
    };
    if !content.is_empty() {
        state.push_user_message(content);
    }
    state.decision.sent_context.snapshot = snapshot;
    let retained = &state.messages[state.history_start..];
    let replay = history::for_request(retained);
    let (recent, decision) = replay.messages.split_at(original_count);
    let recent_bytes: usize = recent.iter().map(visible_json_bytes).sum();
    let decision_bytes: usize = decision.iter().map(visible_json_bytes).sum();
    let components = json!({
        "snapshotBytes":snapshot_bytes,
        "evidenceBytes":evidence_bytes,
        "injectedProtocolBytes":injected_protocol_bytes,
        "recentHistoryBytes":recent_bytes,
        "decisionMessageBytes":decision_bytes,
        "retrievalOriginalBytes":original_retrieval_bytes,
        "retrievalSentBytes":replay.messages.iter().filter(|message|message_id(message).is_some_and(|id|retrieval_ids.contains(id))).map(visible_json_bytes).sum::<usize>()
    });
    Ok(Context {
        replay,
        visible_bytes: recent_bytes + decision_bytes,
        retained_bytes: retained.iter().map(visible_json_bytes).sum(),
        selected_start,
        evidence_count,
        components,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adaptation::readback::read_session_history;

    fn experiment(state: &mut Session, id: &str, content: Value) {
        let call = ToolCall {
            id: id.into(),
            name: "run_engine_python".into(),
            arguments: "{}".into(),
        };
        state
            .messages
            .push(json!({"role":"assistant","providerData":[
                {"type":"reasoning","encrypted_content":format!("reasoning-{id}")},
                {"type":"function_call","call_id":id,"name":call.name,"arguments":"{}"}
            ]}));
        record(state, &call, &json!({}));
        state
            .messages
            .push(json!({"role":"tool","tool_call_id":id,"content":content.to_string()}));
    }

    #[test]
    fn long_user_instruction_keeps_exact_pages_outside_the_decision_preview() {
        let root = tempfile::tempdir().unwrap();
        let full = format!(
            "启动崩溃\n{}😀error at line 11\n{}\n异常结束",
            "a".repeat(4090),
            "中".repeat(3500)
        );
        let mut state = Session::from(SessionRecord {
            user_instruction: full.clone(),
            ..Default::default()
        });
        let context = snapshot(&state, root.path(), &BTreeSet::new(), false);
        let preview = context["userInstruction"].as_str().unwrap();
        assert!(preview.starts_with("启动崩溃") && preview.ends_with("异常结束"));
        assert!(!preview.contains("error at line 11"));

        let mut args = context["userInstructionReadback"]["arguments"].clone();
        args["length"] = json!(4096);
        let first = read_session_history(&state, &args).unwrap();
        args["offset"] = first["length"].clone();
        let second = read_session_history(&state, &args).unwrap();
        assert_eq!(
            format!(
                "{}{}",
                first["content"].as_str().unwrap(),
                second["content"].as_str().unwrap()
            ),
            full
        );

        let found = read_session_history(
            &state,
            &json!({"source":"userInstruction","query":"ERROR AT LINE"}),
        )
        .unwrap();
        assert!(
            found["content"]
                .as_str()
                .unwrap()
                .contains("error at line 11")
        );
        state.user_instruction = "原文".repeat(3000);
        let short = snapshot(&state, root.path(), &BTreeSet::new(), false);
        assert_eq!(short["userInstruction"], state.user_instruction);
        assert!(short.get("userInstructionReadback").is_none());
    }

    #[test]
    fn context_sizes_count_only_the_emitted_json_in_utf8_bytes() {
        let root = tempfile::tempdir().unwrap();
        let mut state = Session::from(SessionRecord {
            user_instruction: "查看界面上的“保存”\n路径 D:\\game".into(),
            ..Default::default()
        });
        experiment(&mut state, "probe", json!({"error":"未找到 \"台词\""}));
        state.history_start = state.messages.len();
        let first = build(&mut state, root.path(), &BTreeSet::new()).unwrap();
        let content = first.replay.messages.last().unwrap()["content"]
            .as_str()
            .unwrap();
        let (snapshot, evidence) = content
            .strip_prefix(FULL_CONTEXT)
            .unwrap()
            .split_once("\n相关证据：")
            .unwrap();
        assert_eq!(snapshot, state.decision.sent_context.snapshot.to_string());
        assert_eq!(first.components["snapshotBytes"], snapshot.len());
        assert_eq!(first.components["evidenceBytes"], evidence.len());
        let evidence: Value = serde_json::from_str(evidence).unwrap();
        assert_eq!(evidence[0]["reference"]["toolCallId"], "probe");
        assert_eq!(
            evidence[0]["olderObservation"]["diagnostics"]["error"],
            "未找到 \"台词\""
        );

        state.user_instruction = "补充说明🙂".into();
        let next = build(&mut state, root.path(), &BTreeSet::new()).unwrap();
        let delta = json!({"userInstruction":"补充说明🙂"}).to_string();
        assert_eq!(
            next.replay.messages.last().unwrap()["content"],
            format!("{CONTEXT_UPDATE}{delta}")
        );
        assert_eq!(next.components["snapshotBytes"], delta.len());
        assert_eq!(next.components["evidenceBytes"], 0);
    }

    #[test]
    fn diagnostic_metrics_do_not_change_snapshots_or_append_replayed_context() {
        let root = tempfile::tempdir().unwrap();
        let mut state = Session::default();
        state.extra.insert(
            "builtinTrials".into(),
            json!([{"format":"eagls-script","status":"failed",
            "parseStatus":"passed","roundtripStatus":"passed","translationStatus":"failed",
            "directory":"work","files":["sample.dat"],"sourceHashes":{"sample.dat":"source-hash"},
            "profile":{"version":2,"text_offset":3600}}]),
        );
        let first = build(&mut state, root.path(), &BTreeSet::new()).unwrap();
        let serialized = serde_json::to_value(&state.record).unwrap();
        state.sample_checks.record(Instant::now(), 1, 4096, true);
        assert_eq!(serde_json::to_value(&state.record).unwrap(), serialized);
        let second = build(&mut state, root.path(), &BTreeSet::new()).unwrap();
        assert_eq!(second.replay.messages, first.replay.messages);
        assert_eq!(second.components["snapshotBytes"], 0);
        assert_eq!(second.components["evidenceBytes"], 0);
        assert_eq!(second.components["decisionMessageBytes"], 0);
    }

    #[tokio::test]
    async fn switching_problems_appends_context_and_keeps_pinned_archived_evidence() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("session.json");
        let mut state = Session::from(SessionRecord {
            objective: "Develop".into(),
            ..Default::default()
        });
        state
            .extra
            .insert("resourceHashes".into(), json!({"archive.bin":"input-v1"}));
        update(&mut state,&json!({"problem":{"id":"filter","layer":"engineFamily","question":"Which filter decodes the members?"}})).unwrap();
        experiment(
            &mut state,
            "filter-proof",
            json!({"success":false,"error":"key 1 failed; key 2 remains untested"}),
        );
        session_store::save(&path, &mut state).await.unwrap();
        state.history_start = state.messages.len();
        session_store::save(&path, &mut state).await.unwrap();
        let mut state = load_session(&path).unwrap();
        for index in 0..8 {
            experiment(
                &mut state,
                &format!("unrelated-{index}"),
                json!({"success":true,"data":"unrelated".repeat(3000)}),
            );
        }
        update(&mut state,&json!({"problem":{"id":"script-layout","layer":"engineVariant","question":"Which stride locates the display field?"},
            "hypotheses":[{"statement":"The filter result constrains the layout experiment","status":"open","evidence":["filter-proof"]}]})).unwrap();
        experiment(
            &mut state,
            "current",
            json!({"success":true,"report":{"status":"completed","tested":24,"matched":2,"validation":false}}),
        );
        state
            .extra
            .insert("resourceHashes".into(), json!({"archive.bin":"input-v2"}));
        let before = state.messages.clone();
        let context = build(&mut state, root.path(), &BTreeSet::new()).unwrap();
        let text = context.replay.messages.last().unwrap()["content"]
            .as_str()
            .unwrap();
        assert!(text.contains("key 1 failed; key 2 remains untested"));
        assert!(text.contains("\"inputChanged\":true"));
        assert!(text.contains("script-layout"));
        assert!(!text.contains("unrelatedunrelated"));
        assert_eq!(
            &context.replay.messages[..before.len()],
            history::for_request(&before).messages
        );
        assert_eq!(before, state.messages[..before.len()]);
        assert!(
            read_tool_result(root.path(), &state, &json!({"toolCallId":"filter-proof"}))
                .unwrap()
                .to_string()
                .contains("key 1 failed")
        );
        assert!(state.verified_package.is_none());
        session_store::save(&path, &mut state).await.unwrap();
        let mut restored = load_session(&path).unwrap();
        assert_eq!(
            restored.decision.current_problem.as_ref().unwrap().id,
            "script-layout"
        );
        assert_eq!(restored.decision.hypotheses[0].evidence, ["filter-proof"]);
        let resumed = build(&mut restored, root.path(), &BTreeSet::new()).unwrap();
        assert_eq!(resumed.replay.messages, context.replay.messages);
        assert_eq!(resumed.components["decisionMessageBytes"], 0);
        restored.decision.hypotheses[0].status = HypothesisStatus::Refuted;
        let updated = build(&mut restored, root.path(), &BTreeSet::new()).unwrap();
        assert_eq!(
            updated.replay.messages[..resumed.replay.messages.len()],
            resumed.replay.messages
        );
        let delta = updated.replay.messages.last().unwrap()["content"]
            .as_str()
            .unwrap();
        assert!(delta.contains("refuted"));
        assert!(!delta.contains("相关证据"));
    }

    #[test]
    fn invalid_evidence_and_unexecuted_calls_cannot_update_decision_state() {
        let mut state = Session {
            messages: vec![
                json!({"type":"function_call","call_id":"not-executed","name":"test_adapter"}),
            ],
            ..Default::default()
        };
        let before = serde_json::to_value(&state.decision).unwrap();
        for id in ["unknown", "not-executed"] {
            assert!(update(&mut state,&json!({"problem":{"id":"new","layer":"workflow","question":"Can this publish?"},"hypotheses":[{"statement":"Already verified","status":"supported","evidence":[id]}]})).is_err());
            assert_eq!(before, serde_json::to_value(&state.decision).unwrap());
        }
    }

    #[test]
    fn legacy_sessions_bootstrap_real_results_without_promoting_model_claims() {
        let mut state = Session {
            record: SessionRecord {
                summary: "Everything is verified".into(),
                ..Default::default()
            },
            messages: vec![
                json!({"type":"reasoning","encrypted_content":"keep"}),
                json!({"type":"function_call","call_id":"a","name":"run_engine_python"}),
                json!({"type":"function_call_output","call_id":"a","output":"{\"success\":false,\"error\":\"offset mismatch\"}"}),
            ],
            ..Default::default()
        };
        bootstrap(&mut state);
        assert_eq!(state.decision.evidence_refs.len(), 1);
        assert_eq!(state.decision.evidence_refs[0].message_index, 2);
        assert_eq!(state.decision.evidence_refs[0].tool, "run_engine_python");
        assert!(state.verified_fingerprint.is_none());
    }

    #[test]
    fn segment_keeps_previews_current_failure_and_raw_responses_reasoning() {
        let root = tempfile::tempdir().unwrap();
        let mut state = Session::default();
        for index in 0..30 {
            experiment(
                &mut state,
                &format!("old-{index}"),
                json!({"success":true,"items":"old investigation ".repeat(1000)}),
            );
        }
        experiment(
            &mut state,
            "latest",
            json!({"success":false,"phase":"build","stderr":"layout mismatch at offset 64"}),
        );
        let original: usize = state.messages.iter().map(visible_json_bytes).sum();
        let saved = state.messages.clone();
        let baseline = history::for_request(&saved).messages;
        let context = build(&mut state, root.path(), &BTreeSet::new()).unwrap();
        let visible: usize = context.replay.messages.iter().map(visible_json_bytes).sum();
        assert!(visible < original / 2, "{visible} / {original}");
        assert_eq!(context.replay.messages[..baseline.len()], baseline);
        assert_eq!(state.messages[..saved.len()], saved);
        assert_eq!(context.replay.messages.last(), state.messages.last());
        assert!(
            context
                .replay
                .messages
                .iter()
                .any(|m| m["providerData"][0]["encrypted_content"] == "reasoning-latest")
        );
        assert!(context.replay.messages.iter().any(|m| {
            m["content"]
                .as_str()
                .is_some_and(|v| v.contains("layout mismatch"))
        }));
    }

    #[test]
    fn recorded_input_versions_ignore_hash_map_insertion_order() {
        let mut state = Session::default();
        state
            .extra
            .insert("resourceHashes".into(), json!({"a.bin":"a","b.bin":"b"}));
        let first = input_fingerprint(&state);
        state
            .extra
            .insert("resourceHashes".into(), json!({"b.bin":"b","a.bin":"a"}));
        assert_eq!(first, input_fingerprint(&state));
        state.extra.insert(
            "resourceHashes".into(),
            json!({"b.bin":"changed","a.bin":"a"}),
        );
        assert_ne!(first, input_fingerprint(&state));
    }

    #[test]
    fn context_metrics_separate_protocol_and_retrieval_without_changing_saved_evidence() {
        let root = tempfile::tempdir().unwrap();
        let mut state = Session::default();
        state.extra.insert("protocolRead".into(), json!(true));
        state.messages = vec![
            json!({"role":"assistant","tool_calls":[{"id":"retrieve","function":{"name":"read_session_history","arguments":"{}"}}]}),
            json!({"role":"tool","tool_call_id":"retrieve","content":json!({"success":true,"content":"exact saved evidence ".repeat(2000)}).to_string()}),
        ];
        let saved = state.messages.clone();
        let context = build(&mut state, root.path(), &BTreeSet::new()).unwrap();
        let sizes = &context.components;
        assert_eq!(
            context.visible_bytes,
            context
                .replay
                .messages
                .iter()
                .map(visible_json_bytes)
                .sum::<usize>()
        );
        assert_eq!(
            context.retained_bytes,
            state.messages.iter().map(visible_json_bytes).sum::<usize>()
        );
        assert_eq!(
            sizes["injectedProtocolBytes"].as_u64().unwrap() as usize,
            crate::protocol::ADAPTER_PROTOCOL.len()
        );
        assert!(sizes["retrievalOriginalBytes"].as_u64() > sizes["retrievalSentBytes"].as_u64());
        assert_eq!(
            sizes["recentHistoryBytes"].as_u64().unwrap() as usize,
            context.replay.messages[..saved.len()]
                .iter()
                .map(visible_json_bytes)
                .sum::<usize>()
        );
        assert_eq!(
            sizes["decisionMessageBytes"].as_u64().unwrap() as usize,
            context.replay.messages[saved.len()..]
                .iter()
                .map(visible_json_bytes)
                .sum::<usize>()
        );
        assert_eq!(state.messages[..saved.len()], saved);
    }

    #[test]
    fn decision_context_respects_disabled_builtin_candidates() {
        let root = tempfile::tempdir().unwrap();
        let mut state = Session::default();
        state.extra.insert("builtinDiscovery".into(),json!({"candidates":[{"format":"Age","adapterId":"engine.age"},{"format":"Renpy","adapterId":"engine.renpy"}]}));
        let context = build(
            &mut state,
            root.path(),
            &BTreeSet::from(["engine.age".into()]),
        )
        .unwrap();
        let text = context.replay.messages[0]["content"].as_str().unwrap();
        assert!(!text.contains("engine.age"));
        assert!(text.contains("engine.renpy"));
    }

    #[test]
    fn compaction_keeps_original_evidence_indices_without_resending_visible_results_as_excerpts() {
        let root = tempfile::tempdir().unwrap();
        let mut state = Session::default();
        experiment(
            &mut state,
            "kept",
            json!({"success":false,"error":"one canonical failure"}),
        );
        let original_index = state.decision.evidence_refs[0].message_index;
        state.history_start = state.messages.len();
        state.messages.extend(state.messages.clone());
        let context = build(&mut state, root.path(), &BTreeSet::new()).unwrap();
        let text = context
            .replay
            .messages
            .iter()
            .filter_map(|m| m["content"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(text.matches("one canonical failure").count(), 1);
        assert_eq!(
            state.decision.evidence_refs[0].message_index,
            original_index
        );
    }

    #[test]
    fn consecutive_turns_preserve_decision_and_history_prefix_and_inject_omitted_protocol() {
        let root = tempfile::tempdir().unwrap();
        let mut state = Session::from(SessionRecord {
            objective: "Develop".into(),
            ..Default::default()
        });
        state.extra.insert("protocolRead".into(), json!(true));
        let protocol_call = ToolCall {
            id: "proto".into(),
            name: "adapter_protocol".into(),
            arguments: "{}".into(),
        };
        state.messages.push(json!({"role":"assistant","tool_calls":[{"id":"proto","function":{"name":"adapter_protocol","arguments":"{}"}}]}));
        record(&mut state, &protocol_call, &json!({}));
        state.messages.push(json!({"role":"tool","tool_call_id":"proto","content":json!({"success":true,"protocol":crate::protocol::ADAPTER_PROTOCOL}).to_string()}));
        let first = build(&mut state, root.path(), &BTreeSet::new()).unwrap();
        assert!(
            first.replay.messages[2]["content"]
                .as_str()
                .unwrap()
                .contains(crate::protocol::ADAPTER_PROTOCOL)
        );
        assert!(
            first.replay.messages[3]["content"]
                .as_str()
                .unwrap()
                .starts_with("当前决策状态（")
        );

        state.summary = "turn 2 transient note".into();
        state.progress_note = json!({"kind":"exploring","message":"transient progress"});
        experiment(&mut state, "step-2", json!({"success":true,"items":[1,2]}));
        let second = build(&mut state, root.path(), &BTreeSet::new()).unwrap();
        assert_eq!(second.components["injectedProtocolBytes"], 0);
        assert_eq!(second.components["snapshotBytes"], 0);
        assert!(!second.replay.messages.iter().any(|m| {
            m["content"]
                .as_str()
                .is_some_and(|v| v.contains("transient"))
        }));
        assert_eq!(
            &second.replay.messages[..first.replay.messages.len()],
            &first.replay.messages[..]
        );

        state.summary = "turn 3 transient note".into();
        experiment(&mut state, "step-3", json!({"success":true,"items":[3,4]}));
        let third = build(&mut state, root.path(), &BTreeSet::new()).unwrap();
        assert_eq!(third.components["injectedProtocolBytes"], 0);
        assert_eq!(
            &third.replay.messages[..second.replay.messages.len()],
            &second.replay.messages[..]
        );
    }

    #[test]
    fn staged_resources_prioritize_top_level_files_and_browse_tools_do_not_evict_evidence() {
        let root = tempfile::tempdir().unwrap();
        let mut state = Session::default();
        let mut hashes = serde_json::Map::new();
        for index in 0..30 {
            hashes.insert(format!("plugin/mod_{index:02}.dll"), json!("h"));
        }
        hashes.insert("sanctuary.exe".into(), json!("exe"));
        hashes.insert("data.xp3".into(), json!("xp3"));
        state.extra.insert("resourceHashes".into(), Value::Object(hashes));

        let pe_call = ToolCall {
            id: "pe-1".into(),
            name: "inspect_pe_imports".into(),
            arguments: "{}".into(),
        };
        record(&mut state, &pe_call, &json!({}));
        for index in 0..60 {
            let browse = ToolCall {
                id: format!("read-{index}"),
                name: match index % 3 {
                    0 => "read_file",
                    1 => "list_files",
                    _ => "search_text",
                }
                .into(),
                arguments: "{}".into(),
            };
            record(&mut state, &browse, &json!({}));
        }
        assert_eq!(state.decision.evidence_refs.len(), 1);
        assert_eq!(state.decision.evidence_refs[0].tool_call_id, "pe-1");

        let context = build(&mut state, root.path(), &BTreeSet::new()).unwrap();
        let text = context.replay.messages[0]["content"].as_str().unwrap();
        assert!(text.contains("sanctuary.exe"));
        assert!(text.contains("data.xp3"));
        let summary = staged_resources_summary(state.extra["resourceHashes"].as_object().unwrap());
        let paths = summary["paths"].as_array().unwrap();
        assert_eq!(paths[0], "data.xp3");
        assert_eq!(paths[1], "sanctuary.exe");
        assert_eq!(paths.len(), 32);
    }
}
