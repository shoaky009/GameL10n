//! Tool selection, batch validation and dispatch for an adaptation turn.

use super::{
    AdaptationRequest, Session, VERIFICATION_CACHE_KEYS, automatic, boolean,
    builtins::describe_engine_components,
    components, editor, font,
    publication::apply_coverage,
    published_reuse,
    readback::{read_session_history, read_tool_result},
    repair, resources, strings, text, tools, verification,
    workspace::workspace_fingerprint,
};
use crate::{CancellationToken, EngineError, EngineService, ProgressCallback};
use gamel10n_translation::{files::compact_json_len, provider::ToolCall};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{future::Future, path::Path, pin::Pin};

pub(super) fn validate_tool_arguments(args: &Value) -> Result<(), EngineError> {
    if !args.is_object() || compact_json_len(args)? > 512 * 1024 {
        return Err(EngineError::Protocol(
            "工具参数必须为不超过 512 KiB 的对象。".into(),
        ));
    }
    Ok(())
}

pub(super) fn validate_batch(calls: &[ToolCall]) -> Result<(), String> {
    let work: Vec<_> = calls
        .iter()
        .filter(|call| call.name != "report_progress")
        .collect();
    if work.len() <= 1 {
        return Ok(());
    }
    let workspace_reads = ["list_files", "read_file", "search_text"];
    let static_reads = [
        "find_game_file",
        "inspect_existing_text",
        "inspect_game_launch",
        "inspect_pe_imports",
        "inspect_pe_code",
        "inspect_unity_schema",
        "list_adapters",
        "inspect_builtin_adapter",
        "inspect_adapter_source",
        "inspect_adapter_component",
        "adapter_protocol",
        "inspect_engine_knowledge",
        "inspect_engine_component",
        "read_tool_result",
        "read_session_history",
        "search_engine_references",
        "inspect_engine_reference",
        "search_repositories",
        "fetch_url",
    ];
    let is_workspace_read = |name: &str| workspace_reads.contains(&name);
    let is_read = |name: &str| is_workspace_read(name) || static_reads.contains(&name);
    if work.len() <= 8 {
        let mut saw_python_run = false;
        let mut valid_read_or_probe = true;
        for call in &work {
            let name = call.name.as_str();
            if name == "run_engine_python" {
                if saw_python_run {
                    valid_read_or_probe = false;
                    break;
                }
                saw_python_run = true;
            } else if is_workspace_read(name) {
                if saw_python_run {
                    valid_read_or_probe = false;
                    break;
                }
            } else if !is_read(name) {
                valid_read_or_probe = false;
                break;
            }
        }
        if valid_read_or_probe {
            return Ok(());
        }
    }
    if work.len() <= 8
        && work[..work.len() - 1]
            .iter()
            .all(|call| ["write_file", "replace_text"].contains(&call.name.as_str()))
        && [
            "write_file",
            "replace_text",
            "run_engine_python",
            "run_tool",
            "test_adapter",
        ]
        .contains(&work[work.len() - 1].name.as_str())
    {
        return Ok(());
    }
    let names: Vec<_> = work.iter().map(|call| call.name.as_str()).collect();
    if matches!(
        names.as_slice(),
        ["stage_resources", "compose_adapter_template"]
            | ["compose_adapter_template", "test_adapter"]
            | [
                "stage_resources",
                "compose_adapter_template",
                "test_adapter"
            ]
    ) {
        return Ok(());
    }
    Err(format!(
        "本批未执行：工具顺序 [{}] 不符合批次规则。可批量最多 8 项独立读取（含 inspect_engine_reference，可附带 1 次 run_engine_python，工作区读取须在其前）；或顺序提交最多 8 项编辑，末项可为一次 run_engine_python/run_tool/test_adapter；或按 stage_resources → compose_adapter_template → test_adapter 顺序组合（首末可省略）。写操作、run_tool 和 test_adapter 不能与读取混批；所有参数须已明确，前置失败即跳过后续。发布、checkpoint 和停止请单独调用。",
        names.join(" → ")
    ))
}

impl EngineService {
    // Instantiate the boxed tool futures alongside the caller so they share the
    // verification and process code already used by the adaptation workflow.
    #[inline]
    #[expect(
        clippy::too_many_arguments,
        reason = "Tool execution keeps request, persisted state and execution controls explicit at the host boundary."
    )]
    pub(super) fn adaptation_tool<'a>(
        &'a self,
        request: &'a AdaptationRequest<'_>,
        workspace: &'a Path,
        state: &'a mut Session,
        name: &'a str,
        args: &'a Value,
        cancellation: &'a CancellationToken,
        progress: ProgressCallback<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<Value, EngineError>> + Send + 'a>> {
        // Keep verification out of the general tool handler's debug stack frame.
        if name == "test_adapter" {
            Box::pin(async move {
                validate_tool_arguments(args)?;
                self.test_adapter(request, workspace, state, args, cancellation, progress)
                    .await
            })
        } else {
            Box::pin(self.run_adaptation_tool(
                request,
                workspace,
                state,
                name,
                args,
                cancellation,
                progress,
            ))
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Tool execution borrows the request, session, and operation controls."
    )]
    async fn run_adaptation_tool(
        &self,
        request: &AdaptationRequest<'_>,
        workspace: &Path,
        state: &mut Session,
        name: &str,
        args: &Value,
        cancellation: &CancellationToken,
        progress: ProgressCallback<'_>,
    ) -> Result<Value, EngineError> {
        validate_tool_arguments(args)?;
        match name {
            "load_tool_groups" => tools::load_tool_groups(state, args),
            "report_progress" => tools::report_progress(state, args, progress),
            "list_files" | "read_file" | "search_text" => {
                tools::inspect_workspace_files(
                    self,
                    request,
                    workspace,
                    state,
                    name,
                    args,
                    cancellation,
                )
                .await
            }
            "find_game_file" => tools::find_game_file(request, args),
            "inspect_existing_text" => {
                let mut result = tools::inspect_existing_text(request, args)?;
                let missing = args["missingGlyphs"].as_str();
                if let (Some(chars), Some(rows)) = (
                    missing.or_else(|| args["selectedGlyphs"].as_str()),
                    result["patchSamples"].as_array(),
                ) && !chars.is_empty()
                    && chars.chars().count() <= 24
                    && !rows.is_empty()
                {
                    let prior: Option<crate::service::glyph_repair::GlyphRepair> = state
                        .extra
                        .get("dialogueFontRepair")
                        .map(|v| serde_json::from_value(v.clone()))
                        .transpose()?;
                    if let Some(check) = &prior
                        && rows.iter().all(|row| {
                            row["baseline"]["resourcePath"].as_str()
                                != Some(check.resource.as_str())
                        })
                    {
                        return Ok(result);
                    }
                    if let Some(check) = &prior
                        && rows.iter().any(|row| {
                            row["id"]
                                .as_str()
                                .is_some_and(|id| check.translations.contains_key(id))
                        })
                        && chars.chars().all(|c| {
                            check.characters.contains(c)
                                && (missing.is_none() || !check.fallback_characters.contains(c))
                        })
                    {
                        if check.binding.is_object() {
                            result["selectedDialogueFont"] = check.binding.clone();
                        }
                        result["feedbackReplay"] = json!({"characters":check.characters,"fontBindingKnown":check.binding.is_object()});
                        return Ok(result);
                    }
                    let reported = rows
                        .iter()
                        .filter_map(|row| Some((row["id"].as_str()?.to_owned(), chars.to_owned())))
                        .collect();
                    if let Some(check) = font::prepare_repair(
                        self,
                        request,
                        &reported,
                        missing.is_none(),
                        prior.as_ref(),
                        cancellation,
                    )
                    .await?
                    {
                        if check.binding.is_object() {
                            result["selectedDialogueFont"] = check.binding.clone();
                        }
                        result["feedbackReplay"] = json!({"characters":check.characters,"fontBindingKnown":check.binding.is_object()});
                        state
                            .extra
                            .insert("dialogueFontRepair".into(), json!(check));
                    }
                }
                Ok(result)
            }
            "inspect_game_launch" => {
                self.helper(
                    &json!({"operation":"inspect_game_launch","root":request.game_directory}),
                    cancellation,
                )
                .await
            }
            "inspect_pe_imports" | "inspect_pe_code" | "inspect_unity_schema" => {
                tools::inspect_native_resource(self, request, workspace, name, args, cancellation)
                    .await
            }
            "adapter_protocol" => {
                static PROTOCOL: &str = crate::protocol::ADAPTER_PROTOCOL;
                state.extra.insert("protocolRead".into(), json!(true));
                Ok(json!({"protocol":PROTOCOL}))
            }
            "list_adapters" => self.adapter_list(request, state, args, cancellation),
            "inspect_builtin_adapter" => {
                crate::adaptation_assets::inspect_builtin(self, request, state, args, cancellation)
                    .await
            }
            "try_builtin_adapter" => {
                self.try_builtin_sample(workspace, state, args, cancellation)
                    .await
            }
            "inspect_siglus_game" => {
                crate::service::builtins::inspect_siglus_game(self, request, args, cancellation)
                    .await
            }
            "stage_resources" => {
                let files = strings(args, "files")?;
                let mut result = resources::stage(
                    request,
                    workspace,
                    state,
                    &files,
                    boolean(args, "replace", false)?,
                    cancellation,
                    progress,
                )?;
                if let Some(advice) =
                    font::staged_advice(self, request, workspace, state, cancellation).await
                {
                    result["fontAdvice"] = advice;
                }
                Ok(result)
            }
            "write_file" => editor::write_file(workspace, state, args),
            "replace_text" => editor::replace_text(workspace, state, args),
            "remove_file" => editor::remove_file(workspace, state, args),
            "update_release_files" => tools::update_release_files(workspace, state, args),
            "inspect_adapter_source" => published_reuse::inspect(request, args),
            "copy_adapter" => {
                self.copy_adapter(request, workspace, state, args, cancellation)
                    .await
            }
            "inspect_adapter_component" => components::inspect(self, args, cancellation),
            "copy_adapter_components" => {
                components::copy_selected(self, workspace, state, args, cancellation).await
            }
            "search_engine_references" | "inspect_engine_reference" => {
                let result =
                    tools::query_engine_reference(self, workspace, state, name, args, cancellation)
                        .await?;
                tools::remember_reference_sources(state, &result);
                Ok(result)
            }
            "use_engine_reference" => {
                let native = match args.get("nativeTools") {
                    None => false,
                    Some(value) => value
                        .as_bool()
                        .ok_or_else(|| EngineError::Protocol("nativeTools 必须为布尔值".into()))?,
                };
                self.bind_reference(workspace, state, None, native, cancellation)
            }
            "run_engine_python" => {
                tools::run_engine_python(self, request, workspace, state, args, cancellation).await
            }
            "run_tool" => {
                let mut params = args.clone();
                params["operation"] = json!("run_tool");
                params["workspace"] = json!(workspace);
                let inputs = resources::inputs(workspace, state)?;
                let _input_handles = crate::source::lock_inputs(&inputs.files, cancellation)?;
                params["resourcePaths"] = json!(inputs.files);
                self.helper(&params, cancellation).await
            }
            "inspect_engine_component" => describe_engine_components(args),
            "inspect_font_coverage" => font::run(
                workspace,
                state,
                &request.inputs,
                request.baseline_units,
                args,
                cancellation,
            ),
            "run_engine_component" => {
                let mut result = self
                    .run_component(workspace, state, args, cancellation)
                    .await?;
                if result["success"] == true && args["operation"] == "extract" {
                    result["builtinSamples"] = automatic::sample_result(
                        automatic::inspect_directory(
                            self,
                            workspace,
                            state,
                            text(&result, "extractedDirectory")?,
                            cancellation,
                        )
                        .await,
                    );
                }
                Ok(result)
            }
            "compose_adapter_template" => {
                self.compose_template(workspace, state, args, cancellation)
            }
            "inspect_engine_knowledge" => {
                tools::inspect_engine_knowledge(self, request, state, args, progress)
            }
            "copy_engine_knowledge_tools" => {
                tools::copy_engine_knowledge_tools(self, request, workspace, state, args, progress)
            }
            "search_repositories" => {
                tools::search_repositories(self, workspace, state, args, cancellation).await
            }
            "fetch_url" => {
                tools::fetch_research_url(self, workspace, state, args, cancellation).await
            }
            "download_tool" => {
                tools::download_tool(self, workspace, state, args, cancellation, progress).await
            }
            "read_tool_result" => read_tool_result(workspace, state, args),
            "read_session_history" => read_session_history(state, args),
            "finish" => {
                self.finish_adapter(request, workspace, state, args, cancellation)
                    .await
            }
            "checkpoint" => {
                let summary = text(args, "summary")?;
                if summary.trim().is_empty() || summary.encode_utf16().count() > 8000 {
                    return Err(EngineError::Protocol(
                        "进度摘要必须在 1 到 8000 字符之间。".into(),
                    ));
                }
                apply_coverage(state, args)?;
                state.auto_notes.clear();
                state.checkpoint = summary.into();
                state.notes = summary.into();
                state
                    .record
                    .extra
                    .insert("notesTurn".into(), json!(state.record.total_turns));
                Ok(
                    json!({"saved":true,"summary":state.checkpoint,"nextAction":"继续处理下一项具体实现或验收；完整验收通过后直接 finish。"}),
                )
            }
            "report_blocker" => tools::report_blocker(state, args),
            _ => Err(EngineError::Rejected(format!(
                "此宿主不提供工具 {name}；请使用当前工具清单和 Python 入口。"
            ))),
        }
    }

    pub(super) async fn test_adapter(
        &self,
        request: &AdaptationRequest<'_>,
        workspace: &Path,
        state: &mut Session,
        args: &Value,
        cancellation: &CancellationToken,
        progress: ProgressCallback<'_>,
    ) -> Result<Value, EngineError> {
        let scope = repair::Scope::from_args(args);
        repair::begin(state, &scope);
        // Full verification also runs inside the desktop's small worker stack.
        let result = Box::pin(verification::test_adapter(
            self,
            request,
            workspace,
            state,
            args,
            cancellation,
            progress,
        ))
        .await;
        let implementation = workspace_fingerprint(workspace, state).unwrap_or_default();
        match result {
            Ok(mut result) => {
                repair::observe(state, scope, &implementation, &result);
                result["repairTickets"] = repair::packet(state);
                Ok(result)
            }
            Err(error @ (EngineError::Cancelled | EngineError::Isolation(_))) => Err(error),
            Err(error) => {
                let stage = if VERIFICATION_CACHE_KEYS.iter().any(|key| {
                    state
                        .extra
                        .get(*key)
                        .is_some_and(|cache| cache["compilationError"].is_string())
                }) {
                    "compilation"
                } else {
                    "preparation"
                };
                let issue = crate::VerificationIssue::from_error(stage, &error);
                repair::observe(
                    state,
                    scope,
                    &implementation,
                    &json!({"passed":false,"issues":[issue],"diagnostics":[error.to_string()]}),
                );
                Err(error)
            }
        }
    }
}

pub(crate) fn definition(
    name: &str,
    description: &str,
    properties: Value,
    required: &[&str],
) -> Value {
    json!({"type":"function","function":{"name":name,"description":description,"parameters":{"type":"object","properties":properties,"required":required,"additionalProperties":false}}})
}

#[derive(Deserialize)]
struct ToolCatalog {
    groups: Vec<ToolGroup>,
    tools: Vec<Value>,
}

#[derive(Deserialize)]
struct ToolGroup {
    name: String,
    tools: Vec<String>,
}

fn tool_catalog() -> Result<ToolCatalog, EngineError> {
    Ok(serde_json::from_str(include_str!(
        "../../prompts/adaptation-tools.json"
    ))?)
}

pub(super) fn tool_definitions() -> Result<Vec<Value>, EngineError> {
    Ok(tool_catalog()?.tools)
}

pub(super) fn filter_tools(tools: &[Value], groups: &[Value]) -> Result<Vec<Value>, EngineError> {
    if groups.iter().any(|group| group.as_str() == Some("all")) {
        return Ok(tools.to_vec());
    }
    let catalog = tool_catalog()?;
    let requested: Vec<_> = groups.iter().filter_map(Value::as_str).collect();
    Ok(tools
        .iter()
        .filter(|tool| {
            let name = tool["function"]["name"].as_str().unwrap_or("");
            catalog
                .groups
                .iter()
                .find(|group| group.tools.iter().any(|tool| tool == name))
                .is_none_or(|group| requested.contains(&group.name.as_str()))
        })
        .cloned()
        .collect())
}

pub(super) fn tool_group_context() -> &'static str {
    include_str!("../../prompts/adaptation-tool-groups.md")
}
