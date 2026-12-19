use crate::{adaptation_question::Question, view::App};
use gamel10n_core::{TaskState, engine_tasks::ADAPTATION_RESULT_FILE, task_op};
use gamel10n_engines::EngineProgress;
use serde_json::Value;
use std::collections::BTreeMap;

pub(crate) const PREVIOUS_ADAPTATION_RESULT_TITLE: &str = "上次适配结果";

const MAX_STAGE_STATUS_CHARS: usize = 48;
const DIAGNOSTIC_PREVIEW_MAX_CHARS: usize = 800;
const DIAGNOSTIC_PREVIEW_MAX_LINES: usize = 8;

mod adaptation_status {
    pub const ACTIVATED: &str = "Activated";
    pub const REUSED: &str = "Reused";
    pub const WAITING_FOR_USER: &str = "WaitingForUser";
    pub const UNSUPPORTED: &str = "Unsupported";
    pub const CANCELLED: &str = "Cancelled";
    pub const BUDGET_EXHAUSTED: &str = "BudgetExhausted";
    pub const FAILED: &str = "Failed";
    pub const UNAVAILABLE: &str = "Unavailable";
    pub const INCOMPLETE: &str = "Incomplete";
    pub const STOPPED: &str = "Stopped";
}

fn effective_adaptation_status<'a>(value: &'a Value, field: &str) -> Option<&'a str> {
    let status = value.get(field).and_then(Value::as_str);
    if status == Some(adaptation_status::CANCELLED)
        && value.get("stoppedByUser").and_then(Value::as_bool) == Some(true)
    {
        Some(adaptation_status::STOPPED)
    } else {
        status
    }
}

pub fn concise_text(text: &str) -> String {
    const LIMIT: usize = 100;
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = normalized.chars();
    let mut short: String = chars.by_ref().take(LIMIT).collect();
    if chars.next().is_some() {
        short.push('…');
    }
    short
}

pub fn project_status(state: Option<&TaskState>, extra: &BTreeMap<String, Value>) -> String {
    let status = saved_project_status(state, extra);
    if gamel10n_core::projects::extraction_coverage_pending(extra) && !status.contains("覆盖待确认")
    {
        format!("{status} · 覆盖待确认")
    } else {
        status
    }
}

pub fn project_failed(state: Option<&TaskState>, extra: &BTreeMap<String, Value>) -> bool {
    let saved = extra.get("taskSummary").unwrap_or(&Value::Null);
    let failed_adaptation = matches!(
        saved.get("adaptationStatus").and_then(Value::as_str),
        Some(
            adaptation_status::FAILED
                | adaptation_status::UNAVAILABLE
                | adaptation_status::UNSUPPORTED
        )
    );
    if let Some(state) = state {
        if state.running {
            return false;
        }
        return state.succeeded == Some(false)
            || (state.operation == task_op::ADAPT
                && state.succeeded == Some(true)
                && failed_adaptation);
    }
    saved.get("succeeded").and_then(Value::as_bool) == Some(false)
        || (saved.get("operation").and_then(Value::as_str) == Some(task_op::ADAPT)
            && saved.get("succeeded").and_then(Value::as_bool) == Some(true)
            && failed_adaptation)
}

fn format_count(value: usize) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (idx, ch) in digits.chars().enumerate() {
        if idx > 0 && (digits.len() - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn library_stage_status(extra: &BTreeMap<String, Value>) -> Option<String> {
    let library = gamel10n_core::ProjectLibraryState::from_extra(extra);
    if library.install_pending {
        return Some("安装/恢复未完成".into());
    }
    if library.is_completed(extra) {
        if library.patch_outdated {
            return Some("已安装 · 译文待更新".into());
        }
        if library.installed_verified == Some(true) {
            return Some("已汉化 · 已验证".into());
        }
        return Some("已安装全量补丁".into());
    }
    if library.has_installed_patch() {
        if library.installed_is_trial == Some(true) {
            if let (Some(translated), Some(total)) = (
                library.installed_translated,
                library.total_units.or(library.installed_total),
            ) && total > 0
            {
                return Some(format!(
                    "试译已安装 · {}/{}",
                    format_count(translated),
                    format_count(total)
                ));
            }
            return Some("试译补丁已安装".into());
        }
        if let (Some(translated), Some(total)) = (library.translated_units, library.total_units)
            && total > 0
        {
            return Some(format!(
                "已安装 · 已译 {}/{}",
                format_count(translated),
                format_count(total)
            ));
        }
        return Some("已安装补丁".into());
    }
    if let (Some(translated), Some(total)) = (library.translated_units, library.total_units)
        && total > 0
    {
        if translated >= total && library.failed_units.unwrap_or(0) == 0 {
            return Some("全量已译 · 待安装".into());
        }
        if translated > 0 {
            let pct = (translated * 100 / total).min(99);
            if library.failed_units.unwrap_or(0) > 0 {
                return Some(format!("已译 {pct}% · 有失败"));
            }
            return Some(format!(
                "已译 {pct}%（{}/{}）",
                format_count(translated),
                format_count(total)
            ));
        }
        if gamel10n_core::projects::extraction_coverage_pending(extra) {
            return Some(format!("保留 {} 条 · 覆盖待确认", format_count(total)));
        }
        return Some("已适配 · 待翻译".into());
    }
    None
}

fn saved_project_status(state: Option<&TaskState>, extra: &BTreeMap<String, Value>) -> String {
    let saved = extra.get("taskSummary").unwrap_or(&Value::Null);
    let count = extra.get("analysis").and_then(|a| a["unitCount"].as_u64());
    if let Some(state) = state
        && (state.running
            || project_failed(Some(state), extra)
            || (state.succeeded.is_none()
                && matches!(
                    state.operation.as_str(),
                    task_op::ADAPT | task_op::TRANSLATE | task_op::RETRANSLATE
                )))
    {
        return task_state_status(
            state,
            effective_adaptation_status(saved, "adaptationStatus"),
            saved["pendingCoverageCount"].as_u64().unwrap_or(0) > 0,
        );
    }
    if project_failed(state, extra)
        && let Some(operation) = saved.get("operation").and_then(Value::as_str)
    {
        return task_status(
            operation,
            false,
            saved.get("succeeded").and_then(Value::as_bool),
            effective_adaptation_status(saved, "adaptationStatus"),
            saved["pendingCoverageCount"].as_u64().unwrap_or(0) > 0,
        );
    }
    if saved.get("succeeded").is_some_and(Value::is_null)
        && let Some(operation) = saved.get("operation").and_then(Value::as_str)
        && matches!(
            operation,
            task_op::ADAPT | task_op::TRANSLATE | task_op::RETRANSLATE
        )
    {
        return task_status(
            operation,
            false,
            None,
            effective_adaptation_status(saved, "adaptationStatus"),
            saved["pendingCoverageCount"].as_u64().unwrap_or(0) > 0,
        );
    }
    if let Some(stage) = library_stage_status(extra) {
        return stage;
    }
    if let Some(state) = state {
        return task_state_status(
            state,
            effective_adaptation_status(saved, "adaptationStatus"),
            saved["pendingCoverageCount"].as_u64().unwrap_or(0) > 0,
        );
    }
    if let Some(operation) = saved.get("operation").and_then(Value::as_str) {
        return task_status(
            operation,
            false,
            saved.get("succeeded").and_then(Value::as_bool),
            effective_adaptation_status(saved, "adaptationStatus"),
            saved["pendingCoverageCount"].as_u64().unwrap_or(0) > 0,
        );
    }
    if saved["running"].as_bool() == Some(true) {
        return "任务已暂停，可继续".into();
    }
    if let Some(stage) = saved.get("stage").and_then(Value::as_str).map(str::trim)
        && !stage.is_empty()
        && !stage.contains(['\r', '\n'])
        && stage.chars().count() <= MAX_STAGE_STATUS_CHARS
    {
        return stage.into();
    }
    count
        .map(|count| {
            if gamel10n_core::projects::extraction_coverage_pending(extra) {
                format!("保留 {count} 条文本")
            } else {
                format!("已提取 {count} 条文本")
            }
        })
        .unwrap_or_else(|| "等待识别".into())
}

pub fn task_state_status(
    state: &TaskState,
    adaptation_status: Option<&str>,
    partial: bool,
) -> String {
    task_status(
        &state.operation,
        state.running,
        state.succeeded,
        adaptation_status,
        partial,
    )
}

pub fn task_status(
    operation: &str,
    running: bool,
    succeeded: Option<bool>,
    adaptation_status: Option<&str>,
    partial: bool,
) -> String {
    let operation_name = match operation {
        task_op::RECOGNIZE => "常规适配",
        task_op::EXTRACT => "提取文本",
        task_op::ADAPT => "智能适配",
        task_op::REVIEW => "总结经验",
        task_op::TRANSLATE => "翻译",
        task_op::RETRANSLATE => "重新翻译",
        task_op::CANDIDATE => "生成候选译文",
        task_op::BUILD => "生成补丁",
        task_op::INSTALL => "安装补丁",
        task_op::RESTORE => "恢复原版",
        task_op::VERIFY => "验证适配器",
        task_op::CLEANUP => "清理项目文件",
        _ => "任务",
    };
    if running {
        return format!("正在{operation_name}");
    }
    match succeeded {
        Some(false) => format!("{operation_name}失败"),
        None => format!("{operation_name}已暂停"),
        Some(true) if operation == task_op::ADAPT => {
            adaptation_stage(adaptation_status, partial).into()
        }
        Some(true) => format!("{operation_name}完成"),
    }
}

pub fn recognition_task(operation: &str) -> bool {
    matches!(
        operation,
        task_op::RECOGNIZE | task_op::ADAPT | task_op::EXTRACT
    )
}

pub fn task_api<'a>(operation: &str, summary: &'a str) -> &'a str {
    if operation == task_op::ADAPT
        && let Some(api) = summary
            .lines()
            .find_map(|line| line.strip_prefix("当前适配 API："))
    {
        return api;
    }
    let prefix = match operation {
        task_op::ADAPT | task_op::REVIEW => "分析 API：",
        task_op::TRANSLATE | task_op::RETRANSLATE | task_op::CANDIDATE => "翻译 API：",
        _ => return "",
    };
    summary
        .lines()
        .find_map(|line| line.strip_prefix(prefix))
        .unwrap_or("")
}

pub fn set_adaptation_api(app: &App, api: &str) {
    let summary = app.get_task_api_summary();
    let mut lines: Vec<_> = summary
        .lines()
        .filter(|line| !line.starts_with("当前适配 API："))
        .collect();
    let current = format!("当前适配 API：{api}");
    lines.push(&current);
    app.set_task_api_summary(lines.join("\n").into());
}

fn adaptation_stage(status: Option<&str>, partial: bool) -> &'static str {
    match status {
        Some(adaptation_status::ACTIVATED | adaptation_status::REUSED) if partial => {
            "部分文字可试译"
        }
        Some(adaptation_status::ACTIVATED | adaptation_status::REUSED) => "适配完成，可以试译",
        Some(adaptation_status::WAITING_FOR_USER) => "适配需要补充信息或操作",
        Some(adaptation_status::UNSUPPORTED) => "当前方案无法完成适配",
        Some(adaptation_status::STOPPED) => "适配已停止",
        Some(adaptation_status::CANCELLED | adaptation_status::BUDGET_EXHAUSTED) => {
            "适配已暂停，可继续"
        }
        Some(adaptation_status::FAILED | adaptation_status::UNAVAILABLE) => "适配遇到错误",
        Some(adaptation_status::INCOMPLETE) => "适配尚未完成，可继续",
        _ => "智能适配完成",
    }
}

fn text<'a>(value: &'a Value, field: &str) -> &'a str {
    value.get(field).and_then(Value::as_str).unwrap_or("")
}

fn lines(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|line| !line.trim().is_empty())
        .map(str::to_owned)
        .collect()
}

fn diagnostic_summary(value: &Value) -> String {
    let chars = value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|line| !line.trim().is_empty())
        .enumerate()
        .flat_map(|(index, line)| (index > 0).then_some('\n').into_iter().chain(line.chars()));
    let mut summary = String::new();
    let mut line_count = 1;
    for (index, character) in chars.enumerate() {
        if index == DIAGNOSTIC_PREVIEW_MAX_CHARS
            || (character == '\n' && line_count == DIAGNOSTIC_PREVIEW_MAX_LINES)
        {
            summary.push_str(&format!(
                "…\n完整内容见项目目录中的 {ADAPTATION_RESULT_FILE}。"
            ));
            break;
        }
        summary.push(character);
        if character == '\n' {
            line_count += 1;
        }
    }
    summary
}

fn note(value: &Value, fallback: &str) -> String {
    let message = text(value, "message");
    if message.is_empty() {
        return String::new();
    }
    let title = match text(value, "kind") {
        "verified" => "主程序验证",
        "exploring" => "仍在探索 · 模型说明",
        "breakthrough" => "关键突破 · 模型说明",
        "implementing" => "方案已确定 · 模型说明",
        "correction" => "进展更正 · 模型说明",
        "update" => "模型说明",
        _ => fallback,
    };
    format!("{title}：{message}")
}

pub fn progress_notes(current: &Value, breakthrough: &Value) -> String {
    let mut notes = vec![note(current, "适配进展")];
    if breakthrough != current {
        let previous = note(breakthrough, "进展");
        if !previous.is_empty() {
            notes.push(format!("最近进展 · {previous}"));
        }
    }
    notes.retain(|note| !note.is_empty());
    notes.join("\n")
}

fn blocker(value: &Value, next_action: &str) -> String {
    let reason = text(value, "reason").trim();
    let evidence = text(value, "evidence").trim();
    let blocker_next = text(value, "nextAction").trim();
    let include_next = !blocker_next.is_empty() && blocker_next != next_action.trim();
    let mut details = Vec::new();
    if !reason.is_empty() {
        if !evidence.is_empty() || include_next {
            details.push(format!("当前卡点：{reason}"));
        } else {
            details.push(reason.to_owned());
        }
    }
    if !evidence.is_empty() {
        details.push(format!("依据：{evidence}"));
    }
    if include_next {
        details.push(format!("处理方式：{blocker_next}"));
    }
    details.join("\n\n")
}

pub fn progress_detail(progress: &EngineProgress) -> String {
    progress_text(
        &progress.stage,
        &progress.message,
        progress.tool_name.as_deref(),
    )
}

fn progress_text(stage: &str, message: &str, tool: Option<&str>) -> String {
    let mut heading = stage.to_owned();
    if let Some(tool) = tool.filter(|tool| !tool.is_empty()) {
        if !heading.is_empty() {
            heading.push_str(" · ");
        }
        heading.push_str(tool);
    }
    if !message.is_empty() && message != heading {
        if !heading.is_empty() {
            heading.push('\n');
        }
        heading.push_str(message);
    }
    heading
}

pub struct RecognitionView {
    pub status: String,
    overview_details: String,
    has_saved_text: bool,
    engine_reference: String,
    adapter_reference: String,
    ready: bool,
    running: bool,
    stopped: bool,
    recognition_running: bool,
    result_title: String,
    summary: String,
    next_action: String,
    blocker: String,
    question: Option<Question>,
    coverage: String,
    validation: String,
    runtime_checks: String,
    warnings: String,
    failure: RecognitionFailure,
    diagnostics: String,
    notes: String,
    progress: String,
}

#[derive(Default)]
struct RecognitionFailure {
    title: String,
    message: String,
    next_action: String,
    from_result: bool,
}

impl RecognitionFailure {
    fn new(state: Option<&TaskState>, result: &Value) -> Self {
        if state.is_some_and(|state| state.running) {
            return Self::default();
        }
        let current_result = state
            .is_none_or(|state| state.operation == task_op::ADAPT && state.succeeded.is_some());
        if current_result
            && matches!(
                text(result, "status"),
                adaptation_status::FAILED | adaptation_status::UNAVAILABLE
            )
        {
            let failure = &result["failure"];
            let mut message = text(failure, "message").to_owned();
            if message.is_empty() {
                message = diagnostic_summary(&result["diagnostics"]);
            }
            if message.is_empty() {
                message = text(result, "summary").to_owned();
            }
            if message.is_empty() {
                message = "本次智能适配未能完成。".into();
            }
            let title = match text(failure, "category") {
                "api" => "API 调用失败",
                "tool" => "工具执行失败",
                "storage" => "文件访问失败",
                "adapter" => "适配器错误",
                "data" => "数据处理失败",
                "research" => "资料查询失败",
                _ => "智能适配失败",
            };
            let next_action = [text(failure, "nextAction"), text(result, "nextAction")]
                .into_iter()
                .find(|action| !action.is_empty())
                .unwrap_or("处理上述问题后，重新运行智能识别与适配。");
            // A new attempt can fail before replacing the previous result file.
            let matches_current_task = state.is_none_or(|state| {
                state.succeeded != Some(false)
                    || state.message == message
                    || state
                        .message
                        .strip_prefix(message.as_str())
                        .is_some_and(|suffix| suffix.starts_with('\n'))
            });
            if matches_current_task {
                return Self {
                    title: title.into(),
                    message,
                    next_action: next_action.into(),
                    from_result: true,
                };
            }
        }
        if let Some(state) = state
            .filter(|state| recognition_task(&state.operation) && state.succeeded == Some(false))
        {
            return Self {
                title: task_status(&state.operation, false, Some(false), None, false),
                message: state.message.clone(),
                next_action: "处理上述问题后，重新运行本次任务。".into(),
                from_result: false,
            };
        }
        Self::default()
    }
}

impl RecognitionView {
    pub fn new(
        extra: &BTreeMap<String, Value>,
        state: Option<&TaskState>,
        progress: &Value,
        result: &Value,
    ) -> Self {
        let analysis = extra.get("analysis").unwrap_or(&Value::Null);
        let count = analysis["unitCount"].as_u64().unwrap_or(0);
        let coverage_pending = gamel10n_core::projects::extraction_coverage_pending(extra);
        let ready = count > 0 && !coverage_pending;
        let running = state.is_some_and(|s| s.running && s.operation == task_op::ADAPT);
        let recognition_running =
            state.is_some_and(|s| s.running && recognition_task(&s.operation));
        let same_operation = state.is_some_and(|s| {
            progress
                .get("operation")
                .and_then(Value::as_str)
                .map_or(s.operation == task_op::ADAPT, |operation| {
                    operation == s.operation
                })
        });
        let current_progress = same_operation
            && state.is_some_and(|s| s.running && s.message == text(progress, "message"));
        let coverage = lines(&result["pendingCoverage"]);
        let result_status = effective_adaptation_status(result, "status");
        let failure = RecognitionFailure::new(
            state.filter(|state| recognition_task(&state.operation)),
            result,
        );
        let mut status = project_status(state, extra);
        if !coverage_pending
            && state.is_none_or(|s| {
                !s.running && s.operation == task_op::ADAPT && s.succeeded == Some(true)
            })
            && result_status.is_some()
        {
            status = adaptation_stage(result_status, !coverage.is_empty()).into();
        }
        let mut overview_details = String::new();
        let mut engine_reference = String::new();
        let mut adapter_reference = String::new();
        if !analysis.is_null() {
            let extraction = if coverage_pending {
                format!("保留 {count} 条文本，覆盖待确认")
            } else {
                format!("已提取 {count} 条文本")
            };
            overview_details = format!(
                "{extraction}  ·  {} 个脚本 / 资源",
                analysis["resourceCount"].as_u64().unwrap_or(0),
            );
            if !coverage_pending {
                engine_reference = text(analysis, "engineId").into();
                adapter_reference = format!(
                    "{}  ·  版本 {}",
                    text(analysis, "adapterId"),
                    text(analysis, "adapterVersion"),
                );
            }
        }
        let summary = result
            .get("summary")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| {
                state
                    .filter(|s| {
                        !s.running && s.operation == task_op::ADAPT && s.succeeded == Some(true)
                    })
                    .map(|s| s.message.clone())
            })
            .unwrap_or_default();
        let result_title = if summary.is_empty() {
            String::new()
        } else if (coverage_pending
            && matches!(
                result_status,
                Some(adaptation_status::ACTIVATED | adaptation_status::REUSED)
            ))
            || (state
                .is_some_and(|s| s.operation == task_op::ADAPT && (s.running || s.succeeded != Some(true)))
                && !failure.from_result
                && !text(result, "summary").is_empty())
        {
            PREVIOUS_ADAPTATION_RESULT_TITLE.into()
        } else if matches!(
            result_status,
            Some(adaptation_status::ACTIVATED | adaptation_status::REUSED)
        ) {
            "适配结果".into()
        } else {
            "适配未完成".into()
        };
        let warnings = lines(&analysis["warnings"]);
        // Older failed results stored the fatal cause in diagnostics.
        let diagnostics = if matches!(
            result_status,
            Some(adaptation_status::FAILED | adaptation_status::UNAVAILABLE)
        ) && result["failure"].is_null()
        {
            String::new()
        } else {
            diagnostic_summary(&result["diagnostics"])
        };
        let mut runtime_checks = Vec::new();
        let mut validation = Vec::new();
        let verification = result
            .get("verification")
            .or_else(|| result.get("validation"));
        if let Some(verification) = verification.filter(|value| value.is_object()) {
            if let Some(passed) = verification["passed"].as_bool() {
                validation.push(format!(
                    "静态资源验收：{}。",
                    if passed { "通过" } else { "未通过" }
                ));
            }
            if let Some(passed) = verification["originalRoundtripPassed"].as_bool() {
                validation.push(format!(
                    "原文字节回填：{}。",
                    if passed { "通过" } else { "未通过" }
                ));
            }
            if let Some(tested) = verification["runtimeTested"].as_bool() {
                runtime_checks.push(format!(
                    "游戏运行验证：{}。",
                    if tested {
                        "已记录执行"
                    } else {
                        "未执行"
                    }
                ));
            }
            let diagnostics = diagnostic_summary(&verification["diagnostics"]);
            if !diagnostics.is_empty() {
                validation.push(diagnostics);
            }
        }
        runtime_checks.extend(lines(&result["pendingRuntimeChecks"]));
        // The current step may advance before its progress snapshot is read.
        // Notes remain valid across steps of the same project's adaptation.
        let note_source = if running && same_operation {
            progress
        } else if recognition_running {
            &Value::Null
        } else {
            result
        };
        let notes = progress_notes(
            &note_source["progressNote"],
            &note_source["lastBreakthrough"],
        );
        let progress_details = if recognition_running && current_progress {
            progress_text(
                text(progress, "stage"),
                text(progress, "message"),
                progress["toolName"].as_str(),
            )
        } else if recognition_running && let Some(state) = state {
            state.message.clone()
        } else {
            String::new()
        };
        let next_action = if failure.message.is_empty() {
            text(result, "nextAction").to_owned()
        } else {
            String::new()
        };
        let stopped = result_status == Some(adaptation_status::STOPPED) && !running;
        let (blocker, question) = match result_status {
            Some(adaptation_status::WAITING_FOR_USER) => (
                blocker(&result["blocker"], &next_action),
                Question::from_blocker(&result["blocker"]),
            ),
            Some(adaptation_status::UNSUPPORTED | adaptation_status::STOPPED) => {
                (blocker(&result["blocker"], &next_action), None)
            }
            _ => (String::new(), None),
        };
        Self {
            status,
            overview_details,
            has_saved_text: count > 0,
            engine_reference,
            adapter_reference,
            ready,
            running,
            stopped,
            recognition_running,
            result_title,
            summary,
            next_action,
            blocker,
            question,
            coverage: coverage.join("\n"),
            validation: validation.join("\n"),
            runtime_checks: runtime_checks.join("\n"),
            warnings: warnings.join("\n"),
            failure,
            diagnostics,
            notes,
            progress: progress_details,
        }
    }

    pub fn has_failure(&self) -> bool {
        !self.failure.message.is_empty()
    }

    pub fn apply(self, app: &App, can_resume_adaptation: bool) {
        app.set_status(self.status.into());
        app.set_recognition(self.overview_details.into());
        app.set_has_saved_text(self.has_saved_text);
        app.set_recognition_engine(self.engine_reference.into());
        app.set_recognition_adapter(self.adapter_reference.into());
        app.set_recognition_ready(self.ready);
        app.set_recognition_running(self.recognition_running);
        app.set_recognition_warnings(self.warnings.into());
        app.set_recognition_failure_title(self.failure.title.into());
        app.set_recognition_failure_message(self.failure.message.into());
        app.set_recognition_failure_next_action(self.failure.next_action.into());
        app.set_recognition_diagnostics(self.diagnostics.into());
        app.set_adaptation_running(self.running);
        app.set_adaptation_stopped(self.stopped && !can_resume_adaptation);
        app.set_adaptation_result_title(self.result_title.into());
        app.set_adaptation_summary(self.summary.into());
        app.set_adaptation_next_action(self.next_action.into());
        app.set_adaptation_blocker(self.blocker.into());
        app.set_can_resume_adaptation(can_resume_adaptation);
        Question::apply(self.question.filter(|_| can_resume_adaptation), app);
        app.set_adaptation_pending_coverage(self.coverage.into());
        app.set_adaptation_validation(self.validation.into());
        app.set_adaptation_runtime_checks(self.runtime_checks.into());
        app.set_adaptation_notes(self.notes.into());
        app.set_adaptation_progress(self.progress.into());
    }
}

pub fn clear_failure(app: &App) {
    app.set_recognition_failure_title("".into());
    app.set_recognition_failure_message("".into());
    app.set_recognition_failure_next_action("".into());
    app.set_recognition_diagnostics("".into());
}

pub fn show_task_failure(app: &App, state: &TaskState) {
    let failure = RecognitionFailure::new(Some(state), &Value::Null);
    app.set_recognition_failure_title(failure.title.into());
    app.set_recognition_failure_message(failure.message.into());
    app.set_recognition_failure_next_action(failure.next_action.into());
}

pub fn clear(app: &App) {
    RecognitionView::new(&BTreeMap::new(), None, &Value::Null, &Value::Null).apply(app, false);
    app.set_adaptation_usage(Default::default());
    app.set_has_review_evidence(false);
    app.set_review_summary("".into());
    app.set_review_summary_usage(Default::default());
    app.set_review_running(false);
    app.set_review_message("".into());
    app.set_review_usage(Default::default());
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn oversized_resource_diagnostics_show_a_preview_without_changing_the_report() {
        for diagnostics in [
            json!(["回填后缺少文本单元 srp.pac:00_01:4:name；".repeat(32504)]),
            json!(["逐项验收错误\n".repeat(1000)]),
            json!(vec!["逐项验收错误"; 1000]),
        ] {
            let result = json!({"verification":{
                "passed":false,"originalRoundtripPassed":true,"diagnostics":diagnostics
            }});
            let view = RecognitionView::new(&BTreeMap::new(), None, &Value::Null, &result);
            assert!(
                view.validation
                    .starts_with("静态资源验收：未通过。\n原文字节回填：通过。\n")
            );
            assert!(view.validation.contains("adaptation-result.json"));
            assert!(view.validation.chars().count() < 1000);
            assert!(view.validation.lines().count() <= 11);
            assert_eq!(result["verification"]["diagnostics"], diagnostics);
        }
    }

    #[test]
    fn short_resource_diagnostics_remain_complete() {
        for message in [
            "部分资源尚未验证".into(),
            "中".repeat(800),
            "一\n二\n三\n四\n五\n六\n七\n八".into(),
        ] {
            assert_eq!(diagnostic_summary(&json!(["", message])), message);
        }
    }

    #[test]
    fn legacy_failure_diagnostics_use_the_same_bounded_preview() {
        let result = json!({"status":"Failed", "diagnostics":["验收错误；".repeat(10000)]});
        let view = RecognitionView::new(&BTreeMap::new(), None, &Value::Null, &result);
        assert!(view.failure.message.contains("adaptation-result.json"));
        assert!(view.failure.message.chars().count() < 1000);
        assert!(view.diagnostics.is_empty());
    }

    #[test]
    fn pending_candidate_keeps_text_and_failure_without_formal_recognition() {
        let extra = BTreeMap::from([(
            "analysis".into(),
            json!({
                "coveragePending":true,"unitCount":12,"resourceCount":1,
                "engineId":"fixture","adapterId":"engine.fixture","adapterVersion":"1",
                "warnings":["需要检查主要脚本"]
            }),
        )]);
        for state in [
            None,
            Some(TaskState {
                patch_failure_unit_ids: Vec::new(),
                project_id: "one".into(),
                operation: "adapt".into(),
                running: false,
                succeeded: Some(false),
                message: "请先选择分析 API。".into(),
            }),
            Some(TaskState {
                patch_failure_unit_ids: Vec::new(),
                project_id: "one".into(),
                operation: "adapt".into(),
                running: true,
                succeeded: None,
                message: "正在检查覆盖".into(),
            }),
        ] {
            let view = RecognitionView::new(&extra, state.as_ref(), &Value::Null, &Value::Null);
            assert!(!view.ready);
            assert!(view.engine_reference.is_empty());
            assert!(view.adapter_reference.is_empty());
            assert!(view.overview_details.contains("保留 12 条文本，覆盖待确认"));
            assert!(view.status.contains("覆盖待确认"));
            assert_eq!(view.warnings, "需要检查主要脚本");
            if state
                .as_ref()
                .is_some_and(|state| state.succeeded == Some(false))
            {
                assert!(view.failure.message.contains("分析 API"));
            }
        }
        let mut listed = extra.clone();
        listed.insert(
            "taskSummary".into(),
            json!({"operation":"adapt","succeeded":false}),
        );
        assert_eq!(project_status(None, &listed), "智能适配失败 · 覆盖待确认");
        for status in ["Activated", "Reused"] {
            let view = RecognitionView::new(
                &extra,
                None,
                &Value::Null,
                &json!({"status":status,"summary":"此前适配结论"}),
            );
            assert_eq!(view.result_title, "上次适配结果");
            assert!(view.status.contains("覆盖待确认"));
            assert!(!view.ready);
        }
    }

    #[test]
    fn confirmed_small_projects_and_legacy_results_keep_formal_references() {
        for coverage in [None, Some(false)] {
            let mut analysis = json!({"unitCount":12,"engineId":"fixture","adapterId":"engine.fixture","adapterVersion":"1"});
            if let Some(coverage) = coverage {
                analysis["coveragePending"] = json!(coverage);
            }
            let extra = BTreeMap::from([("analysis".into(), analysis)]);
            let state = TaskState {
                patch_failure_unit_ids: Vec::new(),
                project_id: "one".into(),
                operation: "adapt".into(),
                running: false,
                succeeded: Some(false),
                message: "修复失败".into(),
            };
            let view = RecognitionView::new(&extra, Some(&state), &Value::Null, &Value::Null);
            assert!(view.ready);
            assert_eq!(view.engine_reference, "fixture");
            assert_eq!(view.adapter_reference, "engine.fixture  ·  版本 1");
            assert!(!view.status.contains("覆盖待确认"));
        }
    }

    #[test]
    fn completed_partial_adaptation_keeps_full_result_and_discards_stale_finish_progress() {
        let summary = "完整总结\n支持对白与部分界面。\n仍需验证字体。";
        let state = TaskState {
            patch_failure_unit_ids: Vec::new(),
            project_id: "one".into(),
            operation: "adapt".into(),
            running: false,
            message: summary.into(),
            succeeded: Some(true),
        };
        let result = json!({"status":"Activated","summary":summary,"nextAction":"先试译少量文本", "pendingCoverage":["窗口标题"], "pendingRuntimeChecks":["字体和布局"], "blocker":{"reason":"需要新样本"},"verification":{"passed":true,"runtimeTested":false}});
        let view = RecognitionView::new(
            &BTreeMap::new(),
            Some(&state),
            &json!({"message":"正在执行 finish。"}),
            &result,
        );
        assert_eq!(
            (
                view.status.as_str(),
                view.summary.as_str(),
                view.next_action.as_str(),
                view.coverage.as_str(),
                view.progress.as_str()
            ),
            ("部分文字可试译", summary, "先试译少量文本", "窗口标题", "")
        );
        assert!(
            view.validation.contains("静态资源验收：通过")
                && view.runtime_checks.contains("游戏运行验证：未执行")
        );
    }

    #[test]
    fn reopening_old_project_uses_saved_result_while_empty_project_has_no_residual_details() {
        let mut extra = BTreeMap::new();
        extra.insert(
            "taskSummary".into(),
            json!({"stage":"很长的模型总结\n不能用作项目状态", "running":false}),
        );
        extra.insert("analysis".into(), json!({"unitCount":91184}));
        let saved = RecognitionView::new(
            &extra,
            None,
            &json!({"message":"正在执行 finish。"}),
            &json!({"status":"Activated","summary":"完整结果","pendingCoverage":["设置文字"]}),
        );
        let empty = RecognitionView::new(&BTreeMap::new(), None, &Value::Null, &Value::Null);
        let mut restored = extra.clone();
        restored.insert(
            "taskSummary".into(),
            json!({"stage":"已恢复原版", "running":false}),
        );
        assert_eq!(
            (
                project_status(None, &extra),
                project_status(None, &restored),
                saved.status,
                empty.summary,
                empty.coverage,
                empty.notes,
                empty.ready
            ),
            (
                "已提取 91184 条文本".into(),
                "已恢复原版".into(),
                "部分文字可试译".into(),
                String::new(),
                String::new(),
                String::new(),
                false
            )
        );
    }

    #[test]
    fn review_task_keeps_recognition_results_separate_from_its_progress_and_failure() {
        let extra = BTreeMap::from([(
            "analysis".into(),
            json!({"unitCount":123,"engineId":"fixture","adapterId":"engine.fixture","adapterVersion":"1"}),
        )]);
        let result = json!({
            "status":"Activated", "summary":"识别结果",
            "progressNote":{"kind":"verified","message":"原文回填通过"}
        });
        let progress = json!({
            "operation":"review", "stage":"总结引擎经验", "message":"总结任务详情",
            "progressNote":{"kind":"update","message":"正在整理经验"}
        });
        for (running, succeeded) in [
            (true, None),
            (false, Some(true)),
            (false, Some(false)),
            (false, None),
        ] {
            let state = TaskState {
                patch_failure_unit_ids: Vec::new(),
                project_id: "one".into(),
                operation: "review".into(),
                running,
                succeeded,
                message: "总结任务详情".into(),
            };
            let view = RecognitionView::new(&extra, Some(&state), &progress, &result);
            assert!(view.ready);
            assert!(!view.running && !view.recognition_running);
            assert_eq!(view.summary, "识别结果");
            assert_eq!(view.notes, "主程序验证：原文回填通过");
            assert!(view.progress.is_empty() && view.failure.message.is_empty());
            assert_eq!(
                view.status,
                task_status("review", running, succeeded, None, false)
            );
        }
    }

    #[test]
    fn review_does_not_replace_the_saved_recognition_failure() {
        let result = json!({
            "status":"Failed", "summary":"识别未完成",
            "failure":{"category":"adapter","message":"资源格式尚未支持"}
        });
        for running in [true, false] {
            let state = TaskState {
                patch_failure_unit_ids: Vec::new(),
                project_id: "one".into(),
                operation: "review".into(),
                running,
                succeeded: (!running).then_some(false),
                message: "总结 API 请求失败".into(),
            };
            let view = RecognitionView::new(&BTreeMap::new(), Some(&state), &Value::Null, &result);
            assert!(!view.recognition_running);
            assert_eq!(view.failure.title, "适配器错误");
            assert_eq!(view.failure.message, "资源格式尚未支持");
        }
    }

    #[test]
    fn running_adaptation_labels_previous_result_and_preserves_structured_progress() {
        let mut state = TaskState {
            patch_failure_unit_ids: Vec::new(),
            project_id: "one".into(),
            operation: "adapt".into(),
            running: true,
            message: "正在检查资源".into(),
            succeeded: None,
        };
        let progress = json!({"stage":"执行适配工具", "message":"正在检查资源", "toolName":"test_adapter", "progressNote":{"kind":"exploring", "message":"调查新格式"}, "lastBreakthrough":{"kind":"verified", "message":"原文回填通过"}});
        let view = RecognitionView::new(
            &BTreeMap::new(),
            Some(&state),
            &progress,
            &json!({"status":"Activated", "summary":"上次完整结果"}),
        );
        assert_eq!(
            (
                view.status.as_str(),
                view.result_title.as_str(),
                view.summary.as_str(),
                view.running
            ),
            ("正在智能适配", "上次适配结果", "上次完整结果", true)
        );
        assert!(
            view.progress.contains("test_adapter")
                && view.notes.contains("模型说明")
                && view.notes.contains("主程序验证")
        );
        state.message = "已进入下一项工具操作".into();
        let switched =
            RecognitionView::new(&BTreeMap::new(), Some(&state), &progress, &Value::Null);
        assert_eq!(switched.notes, view.notes);
        assert_eq!(switched.progress, state.message);
        let mut review = progress;
        review["operation"] = json!("review");
        review["message"] = json!(state.message);
        let other_operation =
            RecognitionView::new(&BTreeMap::new(), Some(&state), &review, &Value::Null);
        assert!(other_operation.notes.is_empty());
        assert_eq!(other_operation.progress, state.message);
    }

    #[test]
    fn failed_or_paused_run_does_not_turn_the_previous_adaptation_into_current_success() {
        for succeeded in [Some(false), None] {
            let state = TaskState {
                patch_failure_unit_ids: Vec::new(),
                project_id: "one".into(),
                operation: "adapt".into(),
                running: false,
                message: "本次任务需要处理".into(),
                succeeded,
            };
            let view = RecognitionView::new(
                &BTreeMap::new(),
                Some(&state),
                &Value::Null,
                &json!({"status":"Activated", "summary":"上次成功结果"}),
            );
            assert_eq!(
                (
                    view.status.as_str(),
                    view.result_title.as_str(),
                    view.summary.as_str()
                ),
                (
                    if succeeded == Some(false) {
                        "智能适配失败"
                    } else {
                        "智能适配已暂停"
                    },
                    "上次适配结果",
                    "上次成功结果"
                )
            );
        }
    }

    #[test]
    fn extracted_project_keeps_api_failure_separate_from_scope_and_resource_checks() {
        let extra = BTreeMap::from([(
            "analysis".into(),
            json!({"unitCount":123, "warnings":["暂不支持菜单图片"]}),
        )]);
        let state = TaskState {
            patch_failure_unit_ids: Vec::new(),
            project_id: "one".into(),
            operation: "adapt".into(),
            running: false,
            message: "分析 API 请求失败：服务商异常（HTTP 502）。\n确认服务恢复后重试".into(),
            succeeded: Some(false),
        };
        let result = json!({
            "status":"Failed", "summary":"本次智能适配失败", "nextAction":"请稍后重试",
            "failure":{"category":"api", "code":"http_error", "httpStatus":502,
                "message":"分析 API 请求失败：服务商异常（HTTP 502）。", "nextAction":"确认服务恢复后重试"},
            "diagnostics":["工具返回了额外输出"],
            "verification":{"passed":false,"diagnostics":["部分资源尚未验证"]}
        });
        let view = RecognitionView::new(&extra, Some(&state), &Value::Null, &result);
        assert_eq!(
            (
                view.ready,
                view.failure.title.as_str(),
                view.failure.message.as_str(),
                view.failure.next_action.as_str(),
                view.warnings.as_str(),
                view.diagnostics.as_str(),
                view.validation.as_str(),
                view.next_action.as_str(),
            ),
            (
                true,
                "API 调用失败",
                "分析 API 请求失败：服务商异常（HTTP 502）。",
                "确认服务恢复后重试",
                "暂不支持菜单图片",
                "工具返回了额外输出",
                "静态资源验收：未通过。\n部分资源尚未验证",
                "",
            )
        );
    }

    #[test]
    fn legacy_failed_result_uses_diagnostics_as_failure_even_when_task_said_success() {
        let state = TaskState {
            patch_failure_unit_ids: Vec::new(),
            project_id: "one".into(),
            operation: "adapt".into(),
            running: false,
            message: "适配结束".into(),
            succeeded: Some(true),
        };
        let result = json!({"status":"Failed", "summary":"智能适配失败",
            "diagnostics":["模型调用失败：API 请求失败（HTTP 502）。"],
            "nextAction":"检查分析 API 后重试"});
        for state in [None, Some(&state)] {
            let view = RecognitionView::new(&BTreeMap::new(), state, &Value::Null, &result);
            assert_eq!(
                (
                    view.failure.message.as_str(),
                    view.failure.next_action.as_str(),
                    view.warnings.as_str(),
                    view.diagnostics.as_str(),
                ),
                (
                    "模型调用失败：API 请求失败（HTTP 502）。",
                    "检查分析 API 后重试",
                    "",
                    "",
                )
            );
        }
    }

    #[test]
    fn starting_or_pausing_recognition_hides_the_previous_failure() {
        let result = json!({"status":"Failed", "summary":"旧失败",
            "failure":{"category":"api", "message":"旧 API 错误", "nextAction":"重试"}});
        for (operation, running, succeeded) in [
            ("adapt", true, None),
            ("recognize", true, None),
            ("adapt", false, None),
            ("recognize", false, Some(true)),
        ] {
            let state = TaskState {
                patch_failure_unit_ids: Vec::new(),
                project_id: "one".into(),
                operation: operation.into(),
                running,
                message: "当前任务".into(),
                succeeded,
            };
            let view = RecognitionView::new(&BTreeMap::new(), Some(&state), &Value::Null, &result);
            assert!(view.failure.message.is_empty(), "{operation}: {running}");
        }
        let empty = RecognitionView::new(&BTreeMap::new(), None, &Value::Null, &Value::Null);
        assert!(empty.failure.message.is_empty() && empty.diagnostics.is_empty());
    }

    #[test]
    fn newer_task_failure_takes_priority_over_a_previous_failed_result() {
        let state = TaskState {
            patch_failure_unit_ids: Vec::new(),
            project_id: "one".into(),
            operation: "adapt".into(),
            running: false,
            message: "读取项目配置失败：文件被占用。".into(),
            succeeded: Some(false),
        };
        let result = json!({"status":"Failed", "summary":"上次适配失败",
            "failure":{"category":"api", "message":"旧 API 错误", "nextAction":"旧提示"}});
        let view = RecognitionView::new(&BTreeMap::new(), Some(&state), &Value::Null, &result);
        assert_eq!(
            (
                view.failure.title.as_str(),
                view.failure.message.as_str(),
                view.result_title.as_str(),
            ),
            (
                "智能适配失败",
                "读取项目配置失败：文件被占用。",
                "上次适配结果",
            )
        );
    }

    #[test]
    fn cancellation_budget_and_user_wait_are_not_task_failures() {
        for status in ["Cancelled", "BudgetExhausted", "WaitingForUser"] {
            let result = json!({"status":status, "diagnostics":["任务需要稍后继续"],
                "verification":{"passed":false,"diagnostics":["资源待补充"]}});
            let view = RecognitionView::new(&BTreeMap::new(), None, &Value::Null, &result);
            assert!(view.failure.message.is_empty(), "{status}");
        }
    }

    #[test]
    fn project_failed_distinguishes_errors_from_running_and_paused_states() {
        let failed_summary = BTreeMap::from([(
            "taskSummary".into(),
            json!({"operation":"translate", "succeeded":false}),
        )]);
        let paused_summary = BTreeMap::from([(
            "taskSummary".into(),
            json!({"operation":"translate", "succeeded":null}),
        )]);
        let failed_adapt = BTreeMap::from([(
            "taskSummary".into(),
            json!({"operation":"adapt", "succeeded":true, "adaptationStatus":"Failed"}),
        )]);
        let paused_adapt = BTreeMap::from([(
            "taskSummary".into(),
            json!({"operation":"adapt", "succeeded":true, "adaptationStatus":"Cancelled"}),
        )]);
        let running = TaskState {
            patch_failure_unit_ids: Vec::new(),
            project_id: "one".into(),
            operation: "translate".into(),
            running: true,
            message: "正在翻译".into(),
            succeeded: None,
        };
        let failed = TaskState {
            running: false,
            succeeded: Some(false),
            ..running.clone()
        };
        let paused = TaskState {
            running: false,
            succeeded: None,
            ..running.clone()
        };

        assert!(!project_failed(Some(&running), &failed_summary));
        assert!(project_failed(Some(&failed), &BTreeMap::new()));
        assert!(!project_failed(Some(&paused), &failed_summary));
        assert!(project_failed(None, &failed_summary));
        assert!(!project_failed(None, &paused_summary));
        assert!(project_failed(None, &failed_adapt));
        assert!(!project_failed(None, &paused_adapt));
    }

    #[test]
    fn project_status_surfaces_library_lifecycle_stages() {
        let mut extra = BTreeMap::new();
        gamel10n_core::ProjectLibraryState {
            total_units: Some(1200),
            translated_units: Some(0),
            ..Default::default()
        }
        .write_to_extra(&mut extra)
        .unwrap();
        assert_eq!(project_status(None, &extra), "已适配 · 待翻译");

        gamel10n_core::ProjectLibraryState {
            total_units: Some(1200),
            translated_units: Some(420),
            ..Default::default()
        }
        .write_to_extra(&mut extra)
        .unwrap();
        assert_eq!(project_status(None, &extra), "已译 35%（420/1,200）");

        gamel10n_core::ProjectLibraryState {
            total_units: Some(1200),
            translated_units: Some(20),
            installed_patch_id: Some("trial".into()),
            installed_is_trial: Some(true),
            installed_translated: Some(20),
            installed_total: Some(1200),
            ..Default::default()
        }
        .write_to_extra(&mut extra)
        .unwrap();
        assert_eq!(project_status(None, &extra), "试译已安装 · 20/1,200");

        gamel10n_core::ProjectLibraryState {
            total_units: Some(1200),
            translated_units: Some(1200),
            failed_units: Some(0),
            ..Default::default()
        }
        .write_to_extra(&mut extra)
        .unwrap();
        assert_eq!(project_status(None, &extra), "全量已译 · 待安装");

        gamel10n_core::ProjectLibraryState {
            total_units: Some(1200),
            translated_units: Some(1200),
            failed_units: Some(0),
            installed_patch_id: Some("full".into()),
            installed_is_trial: Some(false),
            installed_translated: Some(1200),
            installed_total: Some(1200),
            installed_verified: Some(true),
            ..Default::default()
        }
        .write_to_extra(&mut extra)
        .unwrap();
        assert_eq!(project_status(None, &extra), "已汉化 · 已验证");

        gamel10n_core::ProjectLibraryState {
            total_units: Some(1200),
            translated_units: Some(1200),
            failed_units: Some(0),
            installed_patch_id: Some("full".into()),
            installed_is_trial: Some(false),
            installed_translated: Some(1200),
            installed_total: Some(1200),
            patch_outdated: true,
            ..Default::default()
        }
        .write_to_extra(&mut extra)
        .unwrap();
        assert_eq!(project_status(None, &extra), "已安装 · 译文待更新");
    }

    #[test]
    fn blocker_deduplicates_next_action_and_stopped_adaptation_preserves_reason() {
        let waiting = json!({
            "status": "WaitingForUser",
            "summary": "尚未生成或验证适配器。",
            "nextAction": "请提供官方支持的未加密脚本。",
            "blocker": {
                "kind": "needs_input",
                "reason": "现有 XP3 适配器读取脚本时过滤器校验失败。",
                "nextAction": "请提供官方支持的未加密脚本。",
                "question": {
                    "type": "text",
                    "prompt": "是否有官方支持的未加密脚本？",
                    "required": true
                }
            }
        });
        let view = RecognitionView::new(&BTreeMap::new(), None, &Value::Null, &waiting);
        assert_eq!(view.blocker, "现有 XP3 适配器读取脚本时过滤器校验失败。");
        assert!(!view.blocker.contains("处理方式"));
        assert!(!view.stopped);

        let stopped_result = json!({
            "status": "Cancelled",
            "stoppedByUser": true,
            "summary": "尚未生成或验证适配器。",
            "nextAction": "已手动停止本次智能适配。",
            "blocker": {
                "kind": "stopped",
                "reason": "现有 XP3 适配器读取脚本时过滤器校验失败。"
            }
        });
        let stopped_view =
            RecognitionView::new(&BTreeMap::new(), None, &Value::Null, &stopped_result);
        assert!(stopped_view.stopped);
        assert!(stopped_view.question.is_none());
        assert_eq!(stopped_view.status, "适配已停止");
        assert_eq!(
            stopped_view.blocker,
            "现有 XP3 适配器读取脚本时过滤器校验失败。"
        );

        let stopped_summary = BTreeMap::from([(
            "taskSummary".into(),
            json!({
                "operation": "adapt",
                "succeeded": true,
                "adaptationStatus": "Cancelled",
                "stoppedByUser": true
            }),
        )]);
        assert_eq!(project_status(None, &stopped_summary), "适配已停止");
        assert!(!project_failed(None, &stopped_summary));
    }
}
