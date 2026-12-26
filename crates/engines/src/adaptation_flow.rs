//! Persisted model/tool orchestration, independent of desktop UI and adapter runtime.
use super::dispatch::{tool_definitions, tool_group_context, validate_batch};
use super::*;
use gamel10n_translation::provider::{
    AnalysisStreamTiming, ESTIMATED_BYTES_PER_TOKEN, HTTP_REQUEST_TIMEOUT, ProviderError,
    diagnostic_codes,
};
use std::{fmt::Write as _, time::Duration};

const MAX_TURN_RETRIES: u8 = 2;
const MAX_RETRY_BACKOFF: Duration = Duration::from_secs(30);
const MAX_CONSECUTIVE_NO_TOOL_TURNS: u8 = 3;
const MIN_TURN_OUTPUT_TOKENS: u64 = 256;
const AUTOMATIC_TEST_PREFIX: &str =
    "宿主已按现有参数自动执行 test_adapter，原始验收标准未变。结果：";
const PROGRESS_REVIEW_TURN_INTERVAL: u32 = 24;

fn turn_retry(error: &ProviderError, attempt: u8) -> Option<(&'static str, Duration)> {
    let code = error.diagnostic.code.as_str();
    match (error.status_code, code) {
        (Some(HTTP_REQUEST_TIMEOUT), _)
        | (
            None,
            diagnostic_codes::NETWORK_ERROR
            | diagnostic_codes::NETWORK_INTERRUPTED
            | diagnostic_codes::REQUEST_TIMEOUT
            | diagnostic_codes::STREAM_INCOMPLETE,
        ) => {
            let delay = error
                .retry_after
                .unwrap_or(Duration::from_secs(u64::from(attempt)));
            Some(("network-retry", delay.min(MAX_RETRY_BACKOFF)))
        }
        (None, diagnostic_codes::TOOL_CALL | diagnostic_codes::AGENT_TOOL_FORMAT) => {
            Some(("tool-call-retry", Duration::ZERO))
        }
        (
            None,
            diagnostic_codes::STREAM_FORMAT
            | diagnostic_codes::API_JSON_SYNTAX
            | diagnostic_codes::CHAT_CHOICES
            | diagnostic_codes::CHAT_INCOMPLETE
            | diagnostic_codes::RESPONSES_STATUS
            | diagnostic_codes::RESPONSES_OUTPUT
            | diagnostic_codes::RESPONSES_INCOMPLETE
            | diagnostic_codes::EMPTY_CONTENT,
        ) => Some(("stream-format-retry", Duration::ZERO)),
        _ => None,
    }
}

#[cfg(test)]
const CHECKPOINT_REQUEST: &str = "当前会话较长。下一步先调用 checkpoint，保存已确认的引擎和版本、现有源码及资源路径、已通过与失败的验证、排除的方案和下一项具体操作。摘要优先控制在 3000 字内，保留当前实现必需的字段顺序、数组步长、调用约定和证据位置；明确已覆盖、已知遗漏和未调查的文字类别。详细反汇编和源码引用路径及范围，避免复制全文。这是保存已有进度，不需要重新扫描游戏、查找同一资料或重跑已完成测试。";

pub(super) fn objective_context(objective: &str) -> &'static str {
    if objective.eq_ignore_ascii_case("repair") {
        "当前任务目标：修复现有支持（Repair）。按用户报告的现象和崩溃阶段排查。repairPatch 标明反馈对应的补丁，installation 保存程序安装记录，launch 保存项目启动配置（configured）、经本程序启动记录（lastAppLaunch）和本次申报方式（reported）：仅当 reported.source 为 app-launch 或 user-selected 时视为本次实际启动方式，source 为 unspecified 时勿将 configured 假定为实际启动方式，仅在确实影响定位时再询问用户。patchId 相符或 journalMatchesPatchFiles 表示已有安装依据，直接调查失败阶段。优先用 comparison 中上一份实测反馈和清单差异定位回归。安装时间只证明安装操作，同一补丁重装前与该版本对应的故障记录仍有参考价值。先用现有记录和用户已有答复，仅在证据冲突或缺失且影响下一步时追问一次。保留现有文本的 ID、上下文、speaker、kind、protectedTokens 及其他缓存字段，使已提交译文可复用；有原有文本基线时用 inspect_existing_text 按需查看。沿用已确认方案，不默认扩展到菜单、参数表或其他文字类别。已知其他覆盖遗漏保留并在 finish 的 summary 披露，可 allowPartial=true 完成本次修复。完整 test_adapter 通过且反馈已处理后直接 finish；运行效果待验证放在 runtimeChecks，不要求先运行游戏，也不自动开始补全其他类别。"
    } else if objective.eq_ignore_ascii_case("expandcoverage") {
        "当前任务目标：扩展文字覆盖（ExpandCoverage）。沿用现有解析、字体和回填方案，按实际证据补齐玩家可见文字。保留已有单位的 ID、上下文、speaker、kind 和 protectedTokens。优先处理当前已知遗漏，未调查类别不等于已知缺失；完整验收后收敛发布，运行效果待验证放在 runtimeChecks。"
    } else {
        "当前任务目标：开发可用适配器（Develop）。实现提取和目标语言回填。已定位对白字体且确认缺字时，把可覆盖译文的字体接入首次译文构建，并保留未译原文的字形。字体来源尚不明确时可继续试译。复用已有源码及调查结论，完整 test_adapter 通过后收敛发布，披露已知遗漏与运行效果待验证项。"
    }
}

fn number(state: &Session, key: &str) -> u32 {
    state
        .extra
        .get(key)
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(u64::from(u32::MAX)) as u32
}
fn set_number(state: &mut Session, key: &str, value: u32) {
    state.extra.insert(key.into(), json!(value));
}
fn sequential(calls: &[ToolCall]) -> bool {
    calls
        .iter()
        .filter(|call| call.name != "report_progress")
        .any(|call| {
            matches!(
                call.name.as_str(),
                "write_file" | "replace_text" | "stage_resources" | "compose_adapter_template"
            )
        })
}

fn append_failure(state: &mut Session, call: &ToolCall, reason: &str) {
    decision::record(state, call, &Value::Null);
    let failure = json!({"success": false, "error": reason});
    state.push_tool_result(&call.id, failure.to_string());
}

fn same_repair(state: &Session, request: &AdaptationRequest<'_>) -> bool {
    let previous = state
        .extra
        .get("repairPatch")
        .and_then(|p| p["patchId"].as_str());
    let current = request
        .inputs
        .repair_patch
        .as_ref()
        .and_then(|p| p["patchId"].as_str());
    request.objective.eq_ignore_ascii_case("repair")
        && state.objective.eq_ignore_ascii_case("repair")
        && previous.is_some()
        && previous == current
        && state.repair_issue == request.inputs.repair_issue
}

/// Returns whether the same model can pick up a budget pause once local inputs are checked.
pub(super) fn recover(
    state: &mut Session,
    request: &AdaptationRequest<'_>,
    identity: &str,
    blocker_reply: Option<&str>,
) -> Result<bool, EngineError> {
    let instruction = request.user_instruction.trim();
    let changed_instruction = instruction != state.user_instruction.trim();
    let changed_objective =
        !request.objective.is_empty() && !request.objective.eq_ignore_ascii_case(&state.objective);
    let changed_task = changed_objective
        || changed_instruction
        || request.inputs.repair_issue != state.repair_issue;
    let changed_model = state.extra.get("modelIdentity").and_then(Value::as_str) != Some(identity);
    let resume_budget = request.resume_session
        && state.last_status == AdaptationStatus::BudgetExhausted
        && !changed_task
        && !changed_model
        && state.running_tool_id.is_none()
        && state.workflow.running.is_none()
        // A text-only reply that exceeded the budget can still need a follow-up instruction.
        && state
            .messages
            .last()
            .is_some_and(|last| last["role"] != "assistant" || !state.pending_calls.is_empty());
    let repair = same_repair(state, request);
    let question = state
        .extra
        .get("blocker")
        .filter(|_| state.last_status == AdaptationStatus::WaitingForUser)
        .and_then(blocker_prompt);
    let exchange = match (question, blocker_reply.map(str::trim)) {
        (Some(prompt), Some(reply))
            if request.resume_session && !changed_task && !reply.is_empty() =>
        {
            Some((prompt.to_owned(), reply))
        }
        (_, Some(_)) => {
            return Err(EngineError::Rejected(
                "当前会话没有匹配的待回答问题。".into(),
            ));
        }
        // A fresh report on the same patch can also answer the last requested test.
        (Some(prompt), None) if !request.resume_session && repair && !instruction.is_empty() => {
            Some((prompt.to_owned(), instruction))
        }
        _ => None,
    };
    if !repair {
        state.extra.remove("repairReplies");
    }
    if !request.resume_session || changed_task || repair {
        state.extra.remove("blockerReplies");
    }
    if let Some((prompt, reply)) = exchange {
        decision::record_reply(state, prompt, reply, repair)?;
    } else if !state.extra.contains_key("repairReplies")
        && !state.extra.contains_key("blockerReplies")
    {
        state.extra.remove("blockerReplyText");
    }
    // Preparation can save or finish the run before the first model call.
    state.extra.remove("blocker");
    state.extra.remove("stoppedByUser");
    state.next_action.clear();
    if state.last_status == AdaptationStatus::WaitingForUser {
        state.last_status = AdaptationStatus::Incomplete;
    }
    workflow::recover(state);
    if let Some(interrupted) = state.running_tool_id.take() {
        for ticket in &mut state.repairs {
            if ticket.status == repair::Status::Verifying {
                ticket.status = repair::Status::Patched;
            }
        }
        let dependent = state.extra.get("pendingCallsAreSequential") == Some(&json!(true))
            || sequential(&state.pending_calls);
        if dependent {
            state.workflow.needs_verification = false;
        }
        let mut remaining = Vec::new();
        for call in std::mem::take(&mut state.pending_calls) {
            if call.id == interrupted {
                append_failure(
                    state,
                    &call,
                    "上次执行被中断，结果未确认。请先检查现有文件，再决定是否重试。",
                );
            } else if dependent {
                append_failure(
                    state,
                    &call,
                    "前置操作被中断，本步骤未执行。请检查已有文件后重新决定下一步。",
                );
            } else {
                remaining.push(call);
            }
        }
        state.pending_calls = remaining;
        state.verified_fingerprint = None;
        state.verified_package = None;
        state
            .extra
            .insert("pendingCallsAreSequential".into(), json!(false));
    }
    if changed_task {
        state.workflow.needs_verification = false;
        decision::reset_problem(state);
        for call in std::mem::take(&mut state.pending_calls) {
            append_failure(
                state,
                &call,
                "用户更新了任务目标或补充要求，本步骤尚未执行。请根据最新要求重新决定下一步。",
            );
        }
        state.verified_package = None;
        state.verified_fingerprint = None;
        // Keep the existing conversation for the model, but scope the next handoff to this task.
        let start = session_store::base(state) + state.messages.len();
        state.extra.insert("notesTaskStart".into(), json!(start));
    }
    state.extra.remove("contextBoundary");
    state.extra.remove("preferredOutputTokens");
    if changed_task {
        state.extra.remove("contextVerificationPhases");
    }
    if changed_instruction {
        state
            .extra
            .insert("instructionCleared".into(), json!(instruction.is_empty()));
        state.user_instruction = instruction.into();
    }
    if changed_model {
        for call in std::mem::take(&mut state.pending_calls) {
            append_failure(
                state,
                &call,
                "模型已更换；请沿用已有文件和验证结果，根据当前任务决定下一步。",
            );
        }
        state.history_start = state.messages.len();
        decision::reset_context(state);
    }
    state.extra.insert("modelIdentity".into(), json!(identity));
    if !request.objective.is_empty() {
        state.objective.clone_from(&request.objective);
    }
    state.repair_issue = request.inputs.repair_issue;
    Ok(resume_budget)
}

pub(super) fn native_runtime_changed(state: &mut Session) {
    dependency_changed(
        state,
        "原生工具版本已更新，现有源码和会话可继续使用，发布前需用当前工具重新验收",
    );
}

pub(super) fn reference_library_changed(state: &mut Session) {
    state.extra.remove("checkedReferenceSources");
    dependency_changed(
        state,
        "共享适配依赖已更新，现有源码和会话可继续使用，发布前需用当前依赖重新验收",
    );
}

fn dependency_changed(state: &mut Session, message: &str) {
    for call in std::mem::take(&mut state.pending_calls) {
        append_failure(state, &call, message);
    }
    state.push_user_message(message);
    resources::invalidate(state);
    state.workflow.needs_verification = state.workflow.verification_args.is_some();
    state.workflow.last_attempt = None;
    state.extra.remove("highestVerificationMilestone");
    if state.progress_note["kind"] == "verified" {
        state.progress_note = Value::Null;
    }
    if state
        .extra
        .get("lastBreakthrough")
        .is_some_and(|note| note["kind"] == "verified")
    {
        state.extra.remove("lastBreakthrough");
    }
    if state
        .extra
        .get("compactedBreakthrough")
        .is_some_and(|note| note["kind"] == "verified")
    {
        state.extra.remove("compactedBreakthrough");
    }
}

pub(super) fn workspace_files(workspace: &Path, subdirectory: &str, limit: usize) -> Vec<String> {
    let Ok(entries) = fs::read_dir(workspace.join(subdirectory)) else {
        return vec![];
    };
    let mut files: Vec<_> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_file())
        .collect();
    files.sort_by_key(|entry| std::cmp::Reverse(entry.metadata().and_then(|m| m.modified()).ok()));
    let mut names: Vec<_> = files
        .into_iter()
        .take(limit)
        .map(|entry| format!("{subdirectory}/{}", entry.file_name().to_string_lossy()))
        .collect();
    names.sort();
    names
}

pub(super) fn compact_context(
    state: &Session,
    disabled: &BTreeSet<String>,
) -> Result<String, EngineError> {
    let mut context = "主程序已缩短已完成阶段的工作历史。当前决策状态提供已有笔记、当前源码、发布清单、最新宿主验收和精确证据入口；这是已有记录的恢复，不是新的语义或验收结论。笔记属于历史模型判断，以当前源码和宿主结果为准。直接推进下一项实现或处理明确诊断，缺少具体字段或调用参数时按 toolCallId/messageIndex 定向回查，不重新浏览整个工程或重跑已有实验。test_adapter 默认复用已保存的发布清单。".to_owned();
    context.push_str(&crate::adaptation_context::builtin_context(
        state, disabled,
    )?);
    Ok(context)
}

fn compact_history(state: &mut Session, disabled: &BTreeSet<String>) -> Result<(), EngineError> {
    state.extra.remove("compactionsWithoutNotes");
    state.extra.remove("notesTaskStart");
    let mut failures = history::failures(
        &state.messages,
        state.record.history_start,
        session_store::base(state),
    );
    if let Some(previous) = state
        .record
        .extra
        .get("contextFailures")
        .and_then(Value::as_array)
    {
        for failure in previous {
            if failures.len() == 8 {
                break;
            }
            if !failures
                .iter()
                .any(|current| current["toolCallId"] == failure["toolCallId"])
            {
                failures.push(failure.clone());
            }
        }
    }
    state
        .record
        .extra
        .insert("contextFailures".into(), json!(failures));
    state.record.extra.insert(
        "recoveryEvidenceIndex".into(),
        history::archive_index(
            &state.messages,
            state.record.history_start,
            session_store::base(state),
        ),
    );
    if let Some(inspections) = state.record.extra.get("nativeInspections").cloned() {
        state
            .record
            .extra
            .insert("compactedNativeInspections".into(), inspections);
    }
    if let Some(probes) = state.record.extra.get("successfulProbes").cloned() {
        state
            .record
            .extra
            .insert("compactedSuccessfulProbes".into(), probes);
    }
    if let Some(reports) = state.record.extra.get("completedReports").cloned() {
        state
            .record
            .extra
            .insert("compactedReports".into(), reports);
    }
    if let Some(breakthrough) = state
        .record
        .extra
        .get("lastBreakthrough")
        .filter(|value| {
            value.is_object() && !value["message"].as_str().unwrap_or_default().is_empty()
        })
        .cloned()
    {
        state
            .record
            .extra
            .insert("compactedBreakthrough".into(), breakthrough);
    } else {
        state.record.extra.remove("compactedBreakthrough");
    }
    let recent = history::recent(&state.messages[state.history_start..]).to_vec();
    let context = compact_context(state, disabled)?;
    state.history_start = state.messages.len();
    state.push_user_message(context);
    state.messages.extend(recent);
    decision::reset_context(state);
    Ok(())
}

pub(super) fn continuation(
    state: &Session,
    inventory: Option<&Inventory>,
    baseline: usize,
) -> Result<String, EngineError> {
    // The decision builder appends host state changes; retain only run notices here.
    let mut context = String::new();
    if state.extra.get("instructionCleared") == Some(&json!(true)) {
        context.push_str("\n用户已清空之前的补充要求，按原任务目标继续。");
    }
    if let Some(changes) = state.extra.get("resourceChanges") {
        let _ = write!(
            context,
            "\n主程序已将暂存资源与制作输入同步：{changes}。已有源码、发布清单和译文保留；受影响的验收缓存已失效。此前要求刷新资源记录的步骤已经完成，无需用户维护会话或恢复旧补丁。按当前资源继续验收；需要调整所选集合时用 stage_resources(replace=true)。"
        );
    }
    if let Some(binding) = state.extra.get("inputBinding") {
        let _ = write!(
            context,
            "\n宿主制作输入：{binding}。game 读取、暂存、验收与发布使用相同的原文输入；installed 读取当前安装文件，仅供故障诊断。已有基线绑定只保证文本身份一致，不证明资源从未被外部修改。"
        );
    }
    let previously_verified = matches!(
        state.last_status,
        AdaptationStatus::Activated | AdaptationStatus::Reused
    );
    let has_prior_progress = !state.messages.is_empty()
        || state.total_turns > 0
        || !state.notes.is_empty()
        || !state.auto_notes.is_empty()
        || state.verified_package.is_some()
        || !state.repairs.is_empty()
        || previously_verified;
    if state.messages.is_empty() {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct InventoryPreview<'a> {
            files: &'a [crate::discovery::InventoryFile],
            file_count: usize,
            inventory_complete: bool,
            baseline_units: usize,
        }

        let inventory = inventory
            .ok_or_else(|| EngineError::Protocol("缺少资源清单，无法初始化模型会话。".into()))?;
        context.push('\n');
        if !has_prior_progress {
            context.push_str("分析此游戏并实现可复用的引擎解析与回填。");
        }
        let _ = write!(context, "游戏目录：{}\n资源清单：", state.game_directory.display());
        context.push_str(&serde_json::to_string(&InventoryPreview {
            files: &inventory.files[..inventory.files.len().min(100)],
            file_count: inventory.files.len(),
            inventory_complete: inventory.complete,
            baseline_units: baseline,
        })?);
    }
    if has_prior_progress {
        context.push_str("\n继续完成当前目标。先解决最近的验证失败和未完成步骤，复用现有代码及调查结论。编码、字体和回填问题属于适配工作；继续调查和验证可行方案。只有确实缺少用户信息或已有证据表明无法支持时，调用 report_blocker 说明具体原因和下一步。");
        let input = repair::input_key(state);
        if let Some(ticket) = repair::pending(state, &input).next_back() {
            let _ = write!(
                context,
                "\n优先处理 repairTickets 中的 {}，对应验收阶段 {}。沿用已有小样和失败详情，直接修正已确定的实现问题。仍有关键假设待确认时，优先在受影响资源上做一次能决定实现方案的小样试验，再做完整验收",
                ticket.id, ticket.issue.stage,
            );
        }
        if previously_verified {
            context.push_str("\n此前适配已通过验证，沿用已有解析、字体和回填方案处理当前目标。不要直接重复发布旧适配器；保留已有文本 ID、上下文和类型，使已提交译文仍可复用。");
        }
    }
    Ok(context)
}

fn selectors(args: &Value) -> Value {
    let mut result = serde_json::Map::new();
    for key in [
        "path",
        "root",
        "format",
        "id",
        "version",
        "engine",
        "tool",
        "directory",
        "discoveryOnly",
        "fullBuildOnly",
        "script",
        "copyFrom",
        "module",
        "questionId",
        "reportFile",
        "toolCallId",
        "messageIndex",
        "offset",
        "length",
        "limit",
        "encoding",
        "fileByteOffset",
    ] {
        if let Some(value) = args.get(key) {
            result.insert(key.into(), value.clone());
        }
    }
    if let Some(files) = args["trialFiles"].as_array() {
        result.insert("trialFilesCount".into(), json!(files.len()));
    }
    if let Some(files) = args["files"].as_array() {
        result.insert("filesCount".into(), json!(files.len()));
    }
    if let Some(query) = args["query"].as_str() {
        result.insert("queryFingerprint".into(), json!(hash_text(query)));
    }
    Value::Object(result)
}

fn failure_diagnostic(value: &Value) -> Option<&str> {
    ["error", "reportError"]
        .into_iter()
        .filter_map(|key| value[key].as_str())
        .map(str::trim)
        .find(|text| !text.is_empty())
        .or_else(|| {
            value["diagnostics"]
                .as_array()?
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .find(|text| !text.is_empty())
        })
        .or_else(|| {
            value["stderr"]
                .as_str()?
                .lines()
                .rev()
                .map(str::trim)
                .find(|line| !line.is_empty())
        })
}

fn result_trace(value: &Value) -> Value {
    let mut result = serde_json::Map::new();
    if let Some(samples) = value.get("builtinSamples") {
        let trials: Vec<_> = samples["trials"].as_array().into_iter().flatten().map(|trial|
            json!({"format":trial["format"],"status":trial["status"],"stage":trial["stage"],"parseStatus":trial["parseStatus"],"roundtripStatus":trial["roundtripStatus"],"translationStatus":trial["translationStatus"],"cached":trial["cached"],"unitCount":trial["unitCount"]})).collect();
        result.insert("builtinSamples".into(), json!({"status":samples["status"],"trials":trials,
            "components":samples["components"].as_array().into_iter().flatten().map(|component|&component["id"]).collect::<Vec<_>>()}));
    }
    for key in [
        "stage",
        "phase",
        "passed",
        "coveragePending",
        "units",
        "extractedSourceCount",
        "extractedSources",
        "timedOut",
        "exitCode",
        "executionSucceeded",
        "scriptSha256",
        "revision",
        "questionId",
        "changed",
        "verificationConfigured",
        "testArgumentsRegistered",
        "referenceOnly",
        "reused",
        "compileMs",
        "discoveryMs",
        "verificationMs",
        "fingerprintMs",
        "fingerprintStats",
        "verificationStagesMs",
        "partialBuildOpportunity",
        "performanceOpportunities",
        "validationUnitsOpportunity",
        "bitmapFontStyle",
    ] {
        if let Some(field) = value.get(key) {
            result.insert(key.into(), field.clone());
        }
    }
    if value["retestCall"].is_object() {
        result.insert("retestCallOffered".into(), json!(true));
    }
    for key in ["error", "reportError"] {
        if let Some(error) = value[key].as_str() {
            result.insert(key.into(), json!(first_chars(error, 600)));
        }
    }
    if !history::successful(value)
        && let Some(error) = failure_diagnostic(value)
    {
        result.insert("error".into(), json!(first_chars(error, 600)));
    }
    if let Some(report) = value["report"].as_object() {
        result.insert(
            "report".into(),
            [
                "status",
                "tested",
                "matched",
                "failureCount",
                "file",
                "sha256",
            ]
            .iter()
            .filter_map(|key| report.get(*key).map(|field| ((*key).into(), field.clone())))
            .collect::<serde_json::Map<_, _>>()
            .into(),
        );
    }
    Value::Object(result)
}

fn assistant_progress(
    state: &mut Session,
    text: &str,
    calls: &[ToolCall],
    progress: ProgressCallback<'_>,
) {
    if calls.iter().any(|call| call.name == "report_progress") {
        return;
    }
    let text = text.trim();
    let Some(line) = text.lines().next() else {
        return;
    };
    for (kind, title) in [
        ("exploring", "仍在探索"),
        ("breakthrough", "关键突破"),
        ("implementing", "方案已确定"),
        ("correction", "进展更正"),
    ] {
        let Some(rest) = line.strip_prefix(title) else {
            continue;
        };
        let Some(message) = rest
            .strip_prefix('：')
            .or_else(|| rest.strip_prefix(':'))
            .map(str::trim)
        else {
            continue;
        };
        if message.is_empty() || message.chars().count() > 400 {
            return;
        }
        state.update_progress(kind, message, None, true, progress);
        return;
    }
    // Only short public commentary accompanying work is eligible. Never infer a
    // breakthrough or validation from prose, tool output, or private reasoning.
    if !calls.is_empty()
        && !calls
            .iter()
            .any(|call| matches!(call.name.as_str(), "finish" | "report_blocker"))
        && !text.contains(['\r', '\n'])
        && !text.starts_with(['{', '[', '`', '#', '<', '|'])
        && text.chars().count() <= 400
    {
        state.update_progress("update", text, None, true, progress);
    }
}

fn record_tool(state: &mut Session, call: &ToolCall, args: &Value, value: &Value) {
    if !history::successful(value) {
        return;
    }
    if matches!(
        call.name.as_str(),
        "copy_adapter_components" | "use_engine_reference" | "compose_adapter_template"
    ) || (call.name == "copy_adapter" && value["referenceOnly"] != true)
        || (call.name == "test_adapter" && state.verified_package.is_some())
    {
        set_number(state, "lastImplementationTurn", state.total_turns);
    }
    if call.name == "run_engine_python" {
        let mut args = args.clone();
        if let Some(object) = args.as_object_mut() {
            object.remove("content");
        }
        if args.to_string().len() <= 8192 {
            let mut observation = json!({
                "tool":call.name, "toolCallId":call.id,
                "messageIndex":session_store::base(state) + state.messages.len(),
                "arguments":args, "report":value.get("report"),
                "scriptSha256":value.get("scriptSha256"),
                "inputFingerprint":decision::input_fingerprint(state),
            });
            if !value["report"].is_object()
                && let Some(stdout) = value["stdout"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                observation["stdoutPreview"] = json!(notes::excerpt(stdout, 384));
            }
            let probes = state
                .extra
                .entry("successfulProbes".into())
                .or_insert(json!([]));
            if let Some(probes) = probes.as_array_mut() {
                probes.retain(|p| p["arguments"] != args);
                probes.push(observation);
                if probes.len() > 3 {
                    probes.remove(0);
                }
            }
        }
        if let Some(report) = value.get("report").filter(|report| report.is_object())
            && let Some(file) = report["file"].as_str().filter(|file| !file.is_empty())
        {
            const MAX_COMPLETED_REPORTS: usize = 8;
            let entry = json!({
                "file": file,
                "status": report.get("status"),
                "summary": report.get("summary").and_then(Value::as_str).map(|text| first_chars(text, 240)),
                "tested": report.get("tested"),
                "matched": report.get("matched"),
                "script": args.get("script"),
                "toolCallId": call.id,
                "messageIndex": session_store::base(state) + state.messages.len(),
            });
            let reports = state
                .extra
                .entry("completedReports".into())
                .or_insert(json!([]));
            if let Some(reports) = reports.as_array_mut() {
                reports.retain(|existing| existing["file"] != file);
                reports.push(entry);
                if reports.len() > MAX_COMPLETED_REPORTS {
                    reports.remove(0);
                }
            }
        }
    }
    if matches!(call.name.as_str(), "inspect_pe_imports" | "inspect_pe_code") {
        record_native_inspection(state, call, args, value);
    }
}

fn record_native_inspection(state: &mut Session, call: &ToolCall, args: &Value, value: &Value) {
    const MAX_NATIVE_INSPECTIONS: usize = 16;
    let path = args["path"].as_str().unwrap_or_default();
    if path.is_empty() {
        return;
    }
    let entry = if call.name == "inspect_pe_imports" {
        let query = args["query"].as_str().unwrap_or_default();
        let matches: Vec<Value> = value["imports"]
            .as_array()
            .into_iter()
            .flatten()
            .take(8)
            .filter_map(|item| {
                let name = item["name"].as_str()?;
                let vas: Vec<String> = item["candidateReferences"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .take(4)
                    .filter_map(|site| {
                        site["vaHex"]
                            .as_str()
                            .map(str::to_owned)
                            .or_else(|| site["rvaHex"].as_str().map(str::to_owned))
                    })
                    .collect();
                Some(json!({"name": name, "vas": vas}))
            })
            .collect();
        json!({
            "tool": "inspect_pe_imports",
            "toolCallId": call.id,
            "path": path,
            "query": query,
            "matches": matches,
        })
    } else {
        let ranges: Vec<String> = value["ranges"]
            .as_array()
            .into_iter()
            .flatten()
            .take(8)
            .filter_map(|range| {
                let va = range["va"].as_str()?;
                let next = range["nextAddress"].as_str();
                Some(match next {
                    Some(end) => format!("{va}..{end}"),
                    None => va.to_owned(),
                })
            })
            .collect();
        if ranges.is_empty() {
            return;
        }
        json!({
            "tool": "inspect_pe_code",
            "toolCallId": call.id,
            "path": path,
            "ranges": ranges,
        })
    };
    let inspections = state
        .extra
        .entry("nativeInspections".into())
        .or_insert(json!([]));
    if let Some(items) = inspections.as_array_mut() {
        items.retain(|existing| {
            !(existing["tool"] == entry["tool"]
                && existing["path"] == entry["path"]
                && existing.get("query") == entry.get("query")
                && existing.get("ranges") == entry.get("ranges"))
        });
        items.push(entry);
        if items.len() > MAX_NATIVE_INSPECTIONS {
            items.remove(0);
        }
    }
}

fn is_pre_extraction_investigation(state: &Session) -> bool {
    if state.objective.eq_ignore_ascii_case("repair") || state.verified_package.is_some() {
        return false;
    }
    if number(state, "highestVerificationMilestone") >= verification::MILESTONE_ORIGINAL_ROUNDTRIP {
        return false;
    }
    let has_native_inspections = state
        .extra
        .get("nativeInspections")
        .and_then(Value::as_array)
        .is_some_and(|items| !items.is_empty());
    let has_format_problem = state.decision.current_problem.as_ref().is_some_and(|problem| {
        matches!(
            problem.layer,
            decision::Layer::EngineFamily | decision::Layer::EngineVariant
        )
    });
    has_native_inspections || has_format_problem
}

fn review_message(
    state: &Session,
    implementation_review: bool,
    verification_review: bool,
) -> String {
    let mut review = String::new();
    if is_pre_extraction_investigation(state) {
        review.push_str("逆向收敛检查：当前仍处于前置解密或格式定位阶段，尚未有可提取的样本。请先核对已有 notes、nativeInspections 和 previousFailures，避免重复已经排除的明文扫描、密文暴力猜参或重查相同 PE 导入/反汇编范围。若已定位到关键调用点（如 VirtualAlloc、加载器或过滤回调），优先顺着上层调用者与数据来源追查到底，不要中途中断；也不要在尚无法解码出至少一份真实样本前，只为满足流程而编写会失败的占位 adapter.py 去跑 test_adapter。每次切换路线或长段逆向后，将已确认地址、载荷位置与已排除方向写入 checkpoint；首个真实样本可独立解码并通过解析器核验后，再接入 src 执行 test_adapter。无需为回应本提示额外调用模型或写总结文件。\n");
    } else {
        if implementation_review {
            review.push_str("收敛检查：请对照已有源码和最近验证结果，优先完成一个能进入 test_adapter 的实现步骤。若仍需调查，选一个会决定实现方案的实验，将相关已知地址和边界放在同一脚本中批量检查，得到结果后接入 src。区分当前游戏已有证据的阻碍与假设的边界；不要用不断增加探针和笔记代替实现，也不要反复验证未修改的失败代码。确实需要更多研究时，简短说明待解决的问题和决定下一步的判据，然后继续工具操作；无需为回应本提示额外调用模型或写总结文件。若已有关键突破或路线已明确，可在同一响应用 report_progress 简短说明，然后继续实际操作。保留真实限制，不降低原文、中文回填和发布验收要求。已通过完整验收时，根据本次目标直接 finish；长会话可先 checkpoint，勿重复调查或增加其他类别。临时资源分析使用 work/*.py 和 run_engine_python；已复制的解析组件修改后通过 test_adapter 验证。\n");
        }
        if verification_review {
            if state.objective.eq_ignore_ascii_case("repair") {
                review.push_str("修复进展检查：调查期间用反馈中的样本检验修法。若只是复制了候选工具或准备了素材，继续接入实际补丁。修复涉及的代码、配置或资源已用于补丁后，再用 test_adapter 完整验收。已有验收失败时先处理具体 diagnostics。\n");
            } else {
                review.push_str("验证进展检查：已有较长时间未推进 test_adapter 的已通过阶段。连续修改源码、checkpoint、报告进度和重复失败的测试不会刷新此记录。请用现有资源与已保存的发布清单尽快运行 test_adapter；已有失败时先修复明确的 diagnostics，再验证修正。不要反复测试未变化的失败实现。若仍有具体阻碍，简短说明决定下一步的实验或实现判据并继续操作。不降低原文、中文回填及发布验收要求；完整验收通过且当前目标完成后直接 finish。无需为此提示额外调用模型或写总结文件。\n");
            }
        }
    }
    review.push_str(objective_context(&state.objective));
    review
}

// Stream compact JSON array bytes directly into SHA-256 so large transcripts are never cloned
// or materialized as multi-megabyte temporary strings just to verify prefix stability.
fn hash_message_slices(
    messages: &[Value],
    prefix_len: Option<usize>,
) -> serde_json::Result<(Option<String>, String)> {
    fn finish_array(hash: Sha256) -> String {
        format!("{:x}", hash.chain_update(b"]").finalize())
    }

    let mut hash = Sha256::new().chain_update(b"[");
    let mut prefix_hash = None;
    for (index, message) in messages.iter().enumerate() {
        // Close the shorter array before the separator for the next message.
        if prefix_len == Some(index) {
            prefix_hash = Some(finish_array(hash.clone()));
        }
        if index > 0 {
            hash.update(b",");
        }
        serde_json::to_writer(&mut hash, message)?;
    }
    let full_hash = finish_array(hash);
    if prefix_len == Some(messages.len()) {
        prefix_hash = Some(full_hash.clone());
    }
    Ok((prefix_hash, full_hash))
}

// Compare local requests within the same segment. Provider cache usage is reported separately.
fn request_prefix(
    state: &mut Session,
    messages: &[Value],
    instructions: &str,
    tools: &str,
) -> serde_json::Result<Value> {
    let segment_start = session_store::base(state) + state.history_start;
    let previous = state.extra.get("requestPrefix");
    let same_segment = previous.is_some_and(|previous| {
        previous["segmentStart"] == segment_start
            && previous["instructions"] == instructions
            && previous["tools"] == tools
    });
    let previous_messages = previous
        .and_then(|value| value["messages"].as_u64())
        .and_then(|value| usize::try_from(value).ok())
        .unwrap_or(0);
    let (prefix, digest) = hash_message_slices(messages, same_segment.then_some(previous_messages))?;
    let preserved = same_segment.then(|| {
        previous
            .zip(prefix.as_deref())
            .is_some_and(|(previous, hash)| previous["sha256"] == hash)
    });
    state.extra.insert(
        "requestPrefix".into(),
        json!({
            "segmentStart": segment_start, "instructions": instructions, "tools": tools,
            "messages": messages.len(), "sha256": digest,
        }),
    );
    Ok(json!({
        "segmentStart": segment_start, "preserved": preserved,
        "previousMessages": previous_messages, "messages": messages.len(),
    }))
}

#[expect(
    clippy::too_many_arguments,
    reason = "Explicit persisted session and model/tool boundaries avoid hidden mutable state."
)]
pub(super) async fn run(
    service: &EngineService,
    request: &AdaptationRequest<'_>,
    provider: &OpenAiProvider,
    workspace: &Path,
    path: &Path,
    state: &mut Session,
    continuation: String,
    cancellation: &CancellationToken,
    progress: ProgressCallback<'_>,
    trace_run: &impl Fn(Value) -> Result<(), EngineError>,
) -> Result<(AdaptationStatus, String, Option<AdapterHandle>), EngineError> {
    decision::bootstrap(state);
    let initial_usage = state.usage.total_tokens();
    // Keep the full registry in order across turns and resumes for a stable request prefix.
    let all = tool_definitions()?;
    let known_tools: Vec<String> = all
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str().map(str::to_owned))
        .collect();
    let knowledge = crate::adaptation_context::knowledge_context(
        request,
        state,
        &service.disabled_families,
        progress,
    )?;
    state
        .extra
        .insert("matchedKnowledge".into(), json!(knowledge.entries));
    let mut continuation = (!continuation.is_empty()).then_some(continuation);
    for key in ["lastImplementationTurn", "lastVerificationProgressTurn"] {
        if !state.extra.contains_key(key) {
            set_number(
                state,
                key,
                if state.total_turns
                    >= if key == "lastImplementationTurn" {
                        60
                    } else {
                        PROGRESS_REVIEW_TURN_INTERVAL
                    }
                {
                    0
                } else {
                    state.total_turns
                },
            );
        }
    }
    if state.verified_package.is_some() {
        set_number(
            state,
            "highestVerificationMilestone",
            verification::MILESTONE_COMPLETE,
        );
    }
    state.decision.references = format!(
        "{}\n{}",
        knowledge.context,
        crate::adaptation_context::builtin_guidance(state, &service.disabled_families)
    )
    .trim()
    .to_owned();
    let instructions = format!(
        "{}\n{}{}",
        include_str!("../prompts/adaptation.md"),
        tool_group_context(),
        request
            .inputs
            .repair_issue
            .map_or("", RepairIssue::guidance)
    );
    let instruction_fingerprint = hash_text(&instructions);
    let (tools_bytes, tool_fingerprint) = {
        let definitions = serde_json::to_string(&all)?;
        (definitions.len(), hash_text(&definitions))
    };
    trace_run(
        json!({"operation":"engine-knowledge","entries":knowledge.entries,"instructionFingerprint":instruction_fingerprint}),
    )?;
    let mut run = AdaptationRun {
        service,
        request,
        provider,
        workspace,
        path,
        cancellation,
        progress,
        trace: trace_run,
        tools: all,
        known_tools,
        instructions,
        instruction_fingerprint,
        tool_fingerprint,
        tools_bytes,
        initial_usage,
        recovering_output: false,
        turn_retries: 0,
        consecutive_no_tool_turns: 0,
        next_retry: None,
    };
    loop {
        if cancellation.is_cancelled() {
            return Ok(cancelled_run());
        }
        if let Some(done) = run.pending_tools(state).await? {
            return Ok(done);
        }
        run.workflow_steps(state).await?;
        run.prepare_turn(state, continuation.take())?;
        if let Some(done) = run.model_turn(state).await? {
            return Ok(done);
        }
    }
}

type RunOutcome = (AdaptationStatus, String, Option<AdapterHandle>);

fn cancelled_run() -> RunOutcome {
    (
        AdaptationStatus::Cancelled,
        "任务已取消，现有进度已保留。".into(),
        None,
    )
}

struct AdaptationRun<'a, 'r, T> {
    service: &'a EngineService,
    request: &'a AdaptationRequest<'r>,
    provider: &'a OpenAiProvider,
    workspace: &'a Path,
    path: &'a Path,
    cancellation: &'a CancellationToken,
    progress: ProgressCallback<'a>,
    trace: &'a T,
    tools: Vec<Value>,
    known_tools: Vec<String>,
    instructions: String,
    instruction_fingerprint: String,
    tool_fingerprint: String,
    tools_bytes: usize,
    initial_usage: u64,
    recovering_output: bool,
    turn_retries: u8,
    consecutive_no_tool_turns: u8,
    next_retry: Option<(&'static str, String, Duration)>,
}

const VISIBLE_HISTORY_COMPACT_BYTES: usize = 192 * 1024;
const COMPACT_MIN_GROWTH_BYTES: usize = 80 * 1024;
const VISIBLE_HISTORY_HARD_CAP_BYTES: usize = 288 * 1024;
#[path = "adaptation_flow/notes.rs"]
mod notes;

fn segment_baseline(state: &Session) -> Option<&Value> {
    let start = session_store::base(state) + state.history_start;
    state
        .extra
        .get("segmentBaseline")
        .filter(|entry| entry["segmentStart"].as_u64() == Some(start as u64))
}

pub(super) fn visible_compact_limit(state: &Session) -> usize {
    let baseline = segment_baseline(state)
        .and_then(|entry| entry["visibleBytes"].as_u64())
        .and_then(|bytes| usize::try_from(bytes).ok())
        .unwrap_or(0);
    VISIBLE_HISTORY_COMPACT_BYTES
        .max(baseline.saturating_add(COMPACT_MIN_GROWTH_BYTES))
        .min(VISIBLE_HISTORY_HARD_CAP_BYTES)
}

impl<T: Fn(Value) -> Result<(), EngineError>> AdaptationRun<'_, '_, T> {
    async fn pending_tools(&self, state: &mut Session) -> Result<Option<RunOutcome>, EngineError> {
        let sequential = sequential(&state.pending_calls);
        state
            .extra
            .insert("pendingCallsAreSequential".into(), json!(sequential));
        if let Err(error) = validate_batch(&state.pending_calls) {
            state.workflow.needs_verification = false;
            (self.trace)(
                json!({"operation":"tool-batch-rejected","turn":state.total_turns,"error":error,"tools":state.pending_calls.iter().map(|call| &call.name).collect::<Vec<_>>()}),
            )?;
            for call in std::mem::take(&mut state.pending_calls) {
                append_failure(state, &call, &error);
            }
            save_session(self.path, state).await?;
        }
        while let Some(call) = state.pending_calls.first().cloned() {
            if self.cancellation.is_cancelled() {
                return Ok(Some(cancelled_run()));
            }
            if let Some(done) = self.execute_tool(state, &call, sequential).await? {
                return Ok(Some(done));
            }
        }
        Ok(None)
    }

    async fn execute_tool(
        &self,
        state: &mut Session,
        call: &ToolCall,
        sequential: bool,
    ) -> Result<Option<RunOutcome>, EngineError> {
        state.running_tool_id = Some(call.id.clone());
        save_session(self.path, state).await?;
        let args = serde_json::from_str::<Value>(&call.arguments);
        if let Some(progress) = self.progress {
            progress(EngineProgress {
                translation_preview: None,
                stage: "执行适配工具".into(),
                message: crate::tool_activity::message(
                    &call.name,
                    args.as_ref().unwrap_or(&Value::Null),
                ),
                message_from_model: false,
                tool_name: Some(call.name.clone()),
                usage: state.usage.clone(),
                turn: state.total_turns,
                api_requests: Some(state.api_requests()),
                api_requests_estimated: state.api_requests_estimated(),
                status_only: false,
                progress_note: state.progress_note.clone(),
                last_breakthrough: state
                    .extra
                    .get("lastBreakthrough")
                    .cloned()
                    .unwrap_or_default(),
            });
        }
        let started = Instant::now();
        let sample_checks_before = state.sample_checks.clone();
        let metadata = json!({"id":call.id,"name":call.name,"selectors":args.as_ref().map(selectors).unwrap_or(Value::Null),"argumentFingerprint":hash_text(&call.arguments)});
        (self.trace)(json!({"operation":"tool-start","turn":state.total_turns,"call":metadata}))?;
        let outcome = match &args {
            Ok(args) => {
                self.service
                    .adaptation_tool(
                        self.request,
                        self.workspace,
                        state,
                        &call.name,
                        args,
                        self.cancellation,
                        self.progress,
                    )
                    .await
            }
            Err(error) => Err(EngineError::Protocol(error.to_string())),
        };
        let mut value = match outcome {
            Ok(value) => value,
            Err(EngineError::Cancelled) => {
                (self.trace)(
                    json!({"operation":"tool-end","turn":state.total_turns,"call":metadata,"status":"cancelled","elapsedMs":started.elapsed().as_millis(),"sampleChecks":state.sample_checks.since(&sample_checks_before)}),
                )?;
                return Ok(Some(cancelled_run()));
            }
            Err(error @ EngineError::Isolation(_)) => return Err(error),
            Err(error) => json!({"success":false,"error":error.to_string()}),
        };
        if let Some(object) = value.as_object_mut() {
            object.entry("success").or_insert(json!(true));
        }
        let success = history::successful(&value);
        if !success && let Some(progress) = self.progress {
            let diagnostic = failure_diagnostic(&value)
                .and_then(|text| text.lines().next())
                .unwrap_or("未返回错误详情。")
                .chars()
                .take(160)
                .collect::<String>();
            progress(state.progress(EngineProgress {
                stage: "工具执行失败".into(),
                message: format!("{}：{diagnostic}", call.name),
                tool_name: Some(call.name.clone()),
                ..EngineProgress::default()
            }));
        }
        if success
            && value["changed"] == true
            && matches!(call.name.as_str(), "write_file" | "replace_text")
            && args
                .as_ref()
                .ok()
                .and_then(|args| args["path"].as_str())
                .is_some_and(|path| path.replace('\\', "/").starts_with("src/"))
        {
            repair::patched(state);
        }
        record_tool(state, call, args.as_ref().unwrap_or(&Value::Null), &value);
        workflow::observe(
            state,
            self.workspace,
            &call.name,
            args.as_ref().unwrap_or(&Value::Null),
            &value,
        );
        decision::record(state, call, args.as_ref().unwrap_or(&Value::Null));
        let content = value.to_string();
        let trace_result = result_trace(&value);
        (self.trace)(
            json!({"operation":"tool-end","turn":state.total_turns,"call":metadata,"elapsedMs":started.elapsed().as_millis(),"success":success,"outputBytes":content.len(),"resultFingerprint":hash_text(&content),"result":trace_result,"sampleChecks":state.sample_checks.since(&sample_checks_before)}),
        )?;
        state.push_tool_result(&call.id, content);
        state.pending_calls.remove(0);
        state.running_tool_id = None;
        if sequential && !success && call.name != "report_progress" {
            state.workflow.needs_verification = false;
            for pending in std::mem::take(&mut state.pending_calls) {
                append_failure(
                    state,
                    &pending,
                    "前置操作失败，本步骤未执行。请先修复该错误。",
                );
            }
        }
        save_session(self.path, state).await?;
        if call.name == "finish" && success {
            let directory = PathBuf::from(text(&value, "packageDirectory")?);
            return Ok(Some((
                AdaptationStatus::Activated,
                state.summary.clone(),
                Some(PackageManifest::load(&directory)?.handle(&directory)?),
            )));
        }
        if call.name == "report_blocker" && value["stopped"] == true {
            let status = if value["kind"] == "needs_input" {
                AdaptationStatus::WaitingForUser
            } else {
                AdaptationStatus::Unsupported
            };
            return Ok(Some((status, state.summary.clone(), None)));
        }
        Ok(None)
    }

    async fn workflow_steps(&self, state: &mut Session) -> Result<(), EngineError> {
        for _ in 0..2 {
            let Some(step) = workflow::next(state, self.workspace)? else {
                break;
            };
            state.workflow.running = Some(step.fingerprint.clone());
            save_session(self.path, state).await?;
            let started = Instant::now();
            (self.trace)(
                json!({"operation":"host-step-start","step":"test_adapter","fingerprint":step.fingerprint,"turn":state.total_turns,"selectors":selectors(&step.arguments)}),
            )?;
            let mut value = match self
                .service
                .test_adapter(
                    self.request,
                    self.workspace,
                    state,
                    &step.arguments,
                    self.cancellation,
                    self.progress,
                )
                .await
            {
                Ok(value) => value,
                Err(error @ (EngineError::Cancelled | EngineError::Isolation(_))) => {
                    return Err(error);
                }
                Err(error) => {
                    json!({"passed":false,"success":false,"error":error.to_string(),"repairTickets":repair::packet(state)})
                }
            };
            state.workflow.running = None;
            state.workflow.last_attempt = Some(step.fingerprint.clone());
            workflow::observe(
                state,
                self.workspace,
                "test_adapter",
                &step.arguments,
                &value,
            );
            (self.trace)(
                json!({"operation":"host-step-end","step":"test_adapter","fingerprint":step.fingerprint,"turn":state.total_turns,"elapsedMs":started.elapsed().as_millis(),"passed":value["passed"],"stage":value["stage"],"issues":value["issues"],"selectors":selectors(&step.arguments),"result":result_trace(&value)}),
            )?;
            if let Some(object) = value.as_object_mut() {
                object.remove("repairTickets");
            }
            state.push_user_message(format!("{AUTOMATIC_TEST_PREFIX}{value}"));
            save_session(self.path, state).await?;
        }
        Ok(())
    }

    fn prepare_turn(
        &self,
        state: &mut Session,
        continuation: Option<String>,
    ) -> Result<(), EngineError> {
        if let Some(continuation) = continuation {
            state.push_user_message(continuation);
            state.extra.remove("instructionCleared");
        }
        if !state.checkpoint.is_empty() {
            state.notes = std::mem::take(&mut state.checkpoint);
            set_number(state, "notesTurn", state.total_turns);
        }
        let implementation_review = state.total_turns.saturating_sub(
            number(state, "lastImplementationTurn").max(number(state, "lastEfficiencyReviewTurn")),
        ) >= PROGRESS_REVIEW_TURN_INTERVAL;
        let verification_review = state.total_turns.saturating_sub(
            number(state, "lastVerificationProgressTurn")
                .max(number(state, "lastVerificationReviewTurn")),
        ) >= PROGRESS_REVIEW_TURN_INTERVAL;
        if implementation_review || verification_review {
            let review = review_message(state, implementation_review, verification_review);
            if implementation_review || is_pre_extraction_investigation(state) {
                set_number(state, "lastEfficiencyReviewTurn", state.total_turns);
            }
            if verification_review || is_pre_extraction_investigation(state) {
                set_number(state, "lastVerificationReviewTurn", state.total_turns);
            }
            state.push_user_message(review);
            (self.trace)(
                json!({"operation":"implementation-review","turn":state.total_turns,"lastImplementationTurn":number(state,"lastImplementationTurn"),"lastVerificationProgressTurn":number(state,"lastVerificationProgressTurn"),"highestVerificationMilestone":number(state,"highestVerificationMilestone")}),
            )?;
        }
        Ok(())
    }

    fn remaining_tokens(&self, state: &Session) -> u64 {
        let spent = state
            .usage
            .total_tokens()
            .saturating_sub(self.initial_usage);
        self.request.limits.maximum_tokens.saturating_sub(spent)
    }

    fn estimated_input_tokens(&self, visible: usize) -> u64 {
        (visible + self.instructions.len() + self.tools_bytes) as u64 / ESTIMATED_BYTES_PER_TOKEN
            + 1
    }

    async fn decision_context(
        &self,
        state: &mut Session,
    ) -> Result<decision::Context, EngineError> {
        let disabled = &self.service.disabled_families;
        let context = decision::build(state, self.workspace, disabled)?;
        let visible = context.visible_bytes;
        let retained = context.retained_bytes;
        // Full process output remains in the archive. Its omitted bytes need no extra compaction.
        let checkpoint_bytes = retained.saturating_sub(context.replay.process_bytes_saved);
        if visible <= visible_compact_limit(state) && checkpoint_bytes <= 768 * 1024 {
            return Ok(context);
        }

        let recent_bytes = history::recent(&context.replay.messages)
            .iter()
            .map(visible_json_bytes)
            .sum::<usize>();
        drop(context);
        self.maybe_generate_auto_notes(state, recent_bytes).await?;
        compact_history(state, disabled)?;
        (self.trace)(
            json!({"operation":"history-compacted","turn":state.total_turns,"reason":"history-size","visibleHistoryBytes":visible,"retainedHistoryBytes":retained,"checkpointHistoryBytes":checkpoint_bytes,"historyStart":state.history_start}),
        )?;
        let rebuilt = decision::build(state, self.workspace, disabled)?;
        let new_segment_start = session_store::base(state) + state.history_start;
        let carried_messages = state.messages.len() - state.history_start;
        state.extra.insert(
            "segmentBaseline".into(),
            json!({
                "segmentStart": new_segment_start,
                "visibleBytes": rebuilt.visible_bytes,
                "carriedMessages": carried_messages,
            }),
        );
        Ok(rebuilt)
    }

    async fn model_turn(&mut self, state: &mut Session) -> Result<Option<RunOutcome>, EngineError> {
        let mut decision_context = self.decision_context(state).await?;
        let visible = decision_context.visible_bytes;
        let retained = decision_context.retained_bytes;
        let output_limit = self.request.limits.maximum_output_tokens;
        let estimated = self.estimated_input_tokens(visible);
        let remaining = self.remaining_tokens(state);
        if remaining < estimated + MIN_TURN_OUTPUT_TOKENS {
            save_session(self.path, state).await?;
            return Ok(Some((
                AdaptationStatus::BudgetExhausted,
                "本次适配的 Token 预算不足，源码和进度已保存，可继续适配。".into(),
                None,
            )));
        }
        let mut messages = Vec::with_capacity(decision_context.replay.messages.len() + 1);
        messages.push(json!({"role":"system","content":self.instructions}));
        history::append_to_request(&mut messages, decision_context.replay.messages);
        decision_context.components["requestPrefix"] = request_prefix(
            state,
            &messages,
            &self.instruction_fingerprint,
            &self.tool_fingerprint,
        )?;
        save_session(self.path, state).await?;
        let requested = output_limit.min((remaining - estimated).min(u64::from(u32::MAX)) as u32);
        if !self.wait_for_retry(state).await? {
            return Ok(Some(cancelled_run()));
        }
        let started = Instant::now();
        repair::analyzing(state);
        let requests_before = self.provider.request_count();
        let metrics_before = self.provider.request_metrics();
        let response = self
            .provider
            .complete_agent(
                &messages,
                &self.tools,
                &self.known_tools,
                requested,
                self.cancellation,
            )
            .await;
        drop(messages);
        state.record_api_requests(
            self.provider
                .request_count()
                .saturating_sub(requests_before),
        );
        let metrics_after = self.provider.request_metrics();
        let verification_configured = state.workflow.verification_args.is_some();
        let trace_model = |mut entry: Value, timing: Option<&AnalysisStreamTiming>| {
            entry["verificationConfigured"] = Value::Bool(verification_configured);
            entry["streamAttempt"] = json!(timing);
            entry["apiMs"] = json!(metrics_after.api_ms.saturating_sub(metrics_before.api_ms));
            entry["waitingMs"] = json!(
                metrics_after
                    .waiting_ms
                    .saturating_sub(metrics_before.waiting_ms)
            );
            (self.trace)(entry)
        };
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                state.usage.accumulate(&error.usage);
                trace_model(
                    json!({
                        "operation": "model",
                        "status": "failed",
                        "turn": state.total_turns + 1,
                        "elapsedMs": started.elapsed().as_millis(),
                        "error": error.to_string(),
                        "diagnostic": error.diagnostic,
                        "failureCode": error.diagnostic.code,
                        "httpStatus": error.status_code,
                        "outcomeUnknown": error.outcome_unknown,
                        "usage": error.usage,
                        "maximumOutputTokens": requested,
                        "visibleHistoryBytes": visible,
                        "retainedHistoryBytes": retained,
                        "contextComponents": decision_context.components,
                        "instructionBytes": self.instructions.len(),
                        "instructionFingerprint": self.instruction_fingerprint,
                        "toolDefinitionBytes": self.tools_bytes,
                        "toolDefinitionFingerprint": self.tool_fingerprint,
                    }),
                    error.stream_timing.as_deref(),
                )?;
                save_session(self.path, state).await?;
                if error.is_cancelled() {
                    return Ok(Some(cancelled_run()));
                }
                if self.turn_retries < MAX_TURN_RETRIES
                    && let Some((operation, delay)) = turn_retry(&error, self.turn_retries + 1)
                {
                    self.turn_retries += 1;
                    self.next_retry = Some((operation, error.failure_summary(), delay));
                    return Ok(None);
                }
                if error.diagnostic.code == diagnostic_codes::OUTPUT_TOKEN_LIMIT
                    && !self.recovering_output
                    && requested == output_limit
                    && remaining.saturating_sub(error.usage.total_tokens())
                        > estimated + u64::from(output_limit)
                {
                    self.recovering_output = true;
                    state.push_user_message(
                        "上一次分析响应达到单次输出上限，整次响应未接受，其中的任何工具调用均未执行。\
                         已保存的源码和已完成工具结果仍有效，不要重新调查或读取整个工程。\
                         请缩小本轮操作：一次实现一个小文件，已有代码用 replace_text 局部修改，不要一次生成完整适配器。\
                         沿用已确认结论继续下一项具体操作。",
                    );
                    (self.trace)(
                        json!({"operation":"output-limit-recovery","previousLimit":requested,"maximumOutputTokens":output_limit}),
                    )?;
                    return Ok(None);
                }
                return Err(EngineError::Api(Box::new(error)));
            }
        };
        self.recovering_output = false;
        self.turn_retries = 0;
        state.total_turns += 1;
        let usage = completion_usage(&response, estimated)?;
        state.usage.accumulate(&usage);
        trace_model(
            json!({
                "operation": "model",
                "status": "completed",
                "turn": state.total_turns,
                "elapsedMs": started.elapsed().as_millis(),
                "usage": usage,
                "requestId": response.request_id,
                "tools": response.tool_calls.iter().map(|call| &call.name).collect::<Vec<_>>(),
                "visibleHistoryBytes": visible,
                "retainedHistoryBytes": retained,
                "omittedToolResults": decision_context.replay.omitted,
                "decisionHistoryStart": decision_context.selected_start,
                "decisionEvidenceCount": decision_context.evidence_count,
                "problemId": state.decision.current_problem.as_ref().map(|problem| &problem.id),
                "toolDefinitionBytes": self.tools_bytes,
                "toolDefinitionFingerprint": self.tool_fingerprint,
                "instructionBytes": self.instructions.len(),
                "instructionFingerprint": self.instruction_fingerprint,
                "availableToolCount": self.tools.len(),
                "maximumOutputTokens": requested,
                "contextComponents": decision_context.components,
            }),
            response.stream_timing.as_ref(),
        )?;
        let last_reply = response.text.trim().to_owned();
        self.store_response(state, response).await?;
        if state
            .usage
            .total_tokens()
            .saturating_sub(self.initial_usage)
            > self.request.limits.maximum_tokens
        {
            return Ok(Some((
                AdaptationStatus::BudgetExhausted,
                "本次适配的 Token 预算已用完，模型结果已保存，继续后执行剩余步骤。".into(),
                None,
            )));
        }
        if state.pending_calls.is_empty() {
            self.consecutive_no_tool_turns = self.consecutive_no_tool_turns.saturating_add(1);
            if self.consecutive_no_tool_turns >= MAX_CONSECUTIVE_NO_TOOL_TURNS {
                (self.trace)(json!({
                    "operation": "no-tool-circuit-breaker",
                    "turn": state.total_turns,
                    "consecutiveNoToolTurns": self.consecutive_no_tool_turns,
                }))?;
                state.run_failure = Some(AdaptationFailure::no_tool_calls(
                    self.consecutive_no_tool_turns,
                    &last_reply,
                ));
                return Ok(Some((
                    AdaptationStatus::Failed,
                    "智能适配已停止：模型连续多轮未调用工具，当前源码和调查记录已保留。".into(),
                    None,
                )));
            }
            let objective = objective_context(&state.objective);
            let guidance = if state.verified_package.is_some() {
                "完整资源验收已通过。若当前目标已完成，请直接 finish；在 summary 披露已知覆盖遗漏和仍需用户验证的运行效果。\
                 不要因未进游戏验证而重新开始研究或扩展其他类别。"
            } else {
                "适配尚未发布。请执行下一项工具操作，继续解决真实验证失败，包括中文编码和字体支持；不要仅返回阶段总结。"
            };
            state.push_user_message(format!(
                "{objective}\n全部工具定义均已提供，请直接选择下一项操作。{guidance}\
                 如果确实需要用户提供资料或操作，或调查后已确认无法支持，请单独调用 report_blocker，\
                 说明已尝试的方案、具体卡点和可执行的下一步。"
            ));
        } else {
            self.consecutive_no_tool_turns = 0;
        }
        Ok(None)
    }

    async fn wait_for_retry(&mut self, state: &Session) -> Result<bool, EngineError> {
        let turn_retries = self.turn_retries;
        let retry = self.next_retry.take();
        if let Some((operation, reason, delay)) = &retry {
            (self.trace)(
                json!({"operation":operation,"turn":state.total_turns+1,"retry":turn_retries,"reason":reason,"delayMs":delay.as_millis()}),
            )?;
        }
        if let Some(progress) = self.progress {
            progress(EngineProgress {
                translation_preview: None,
                stage: "智能适配".into(),
                message: match &retry {
                    Some((_, reason, _)) => {
                        format!("{reason}，正在重试（{turn_retries}/{MAX_TURN_RETRIES}）。")
                    }
                    None => "正在分析资源或规划下一步操作。".into(),
                },
                message_from_model: false,
                usage: state.usage.clone(),
                turn: state.total_turns,
                api_requests: Some(state.api_requests()),
                api_requests_estimated: state.api_requests_estimated(),
                tool_name: None,
                status_only: retry.is_none(),
                progress_note: state.progress_note.clone(),
                last_breakthrough: state
                    .extra
                    .get("lastBreakthrough")
                    .cloned()
                    .unwrap_or_default(),
            });
        }
        if let Some((_, _, delay)) = retry
            && !delay.is_zero()
        {
            tokio::select! {
                biased;
                _ = self.cancellation.cancelled() => return Ok(false),
                _ = tokio::time::sleep(delay) => {}
            }
        }
        Ok(true)
    }

    async fn store_response(
        &self,
        state: &mut Session,
        response: Completion,
    ) -> Result<(), EngineError> {
        if let Some(data) = response.provider_data {
            state
                .messages
                .push(json!({"role":"assistant","providerData":data}));
        } else if response.output_items.is_empty() {
            state.messages.push(json!({"role":"assistant","content":if response.text.is_empty(){Value::Null}else{json!(response.text)},"tool_calls":response.tool_calls.iter().map(|call|json!({"id":call.id,"type":"function","function":{"name":call.name,"arguments":call.arguments}})).collect::<Vec<_>>()}));
        } else {
            state
                .messages
                .push(json!({"role":"assistant","providerData":response.output_items}));
        }
        if !response.text.trim().is_empty() {
            state.summary = response.text.chars().take(8000).collect();
        }
        assistant_progress(state, &response.text, &response.tool_calls, self.progress);
        state.pending_calls = response.tool_calls;
        save_session(self.path, state).await?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "adaptation_flow/tests.rs"]
mod tests;
