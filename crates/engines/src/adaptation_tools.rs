//! Handlers for the adaptation tool registry.
use super::*;
use super::{
    catalog::{copy_knowledge_sources, knowledge_candidates, report_knowledge},
    dispatch::{filter_tools, tool_definitions},
    workspace::{tool_file, tool_root},
};

pub(super) fn load_tool_groups(state: &mut Session, args: &Value) -> Result<Value, EngineError> {
    if args
        .get("mode")
        .and_then(Value::as_str)
        .is_some_and(|mode| !matches!(mode, "add" | "replace"))
    {
        return Err(EngineError::Protocol("mode 必须为 add 或 replace。".into()));
    }
    let groups = strings(args, "groups")?;
    let mut selected = if args.get("mode").and_then(Value::as_str) == Some("replace") {
        Vec::new()
    } else {
        state
            .extra
            .get("enabledToolGroups")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    for group in groups {
        if ![
            "reuse",
            "development",
            "research",
            "native",
            "unity",
            "siglus",
            "all",
        ]
        .contains(&group.as_str())
        {
            return Err(EngineError::Protocol(format!("未知工具组：{group}")));
        }
        let value = json!(group);
        if !selected.contains(&value) {
            selected.push(value);
        }
    }
    state
        .extra
        .insert("enabledToolGroups".into(), json!(selected));
    let classified = filter_tools(&tool_definitions()?, &selected)?;
    Ok(
        json!({"groups":selected,"groupTools":classified.iter().filter_map(|tool|tool["function"]["name"].as_str()).collect::<Vec<_>>(),"toolDefinitionsFixed":true,"success":true,"nextAction":"全部工具定义均已提供，请直接调用所需工具；工具组分类不改变 API 工具集。"}),
    )
}

pub(super) fn report_progress(
    state: &mut Session,
    args: &Value,
    progress: ProgressCallback<'_>,
) -> Result<Value, EngineError> {
    let kind = text(args, "kind")?;
    if !matches!(
        kind,
        "exploring" | "breakthrough" | "implementing" | "correction"
    ) {
        return Err(EngineError::Protocol(
            "进展类型必须是 exploring、breakthrough、implementing 或 correction。".into(),
        ));
    }
    let message = text(args, "message")?.trim();
    if message.is_empty() || message.chars().count() > 400 {
        return Err(EngineError::Protocol(
            "进度说明必须为 1 到 400 字符。".into(),
        ));
    }
    let repair_update = repair::approach(state, args)?;
    decision::update(state, args)?;
    if let Some((index, approach)) = repair_update {
        state.repairs[index].approach = Some(approach);
        state.repairs[index].status = repair::Status::Analyzing;
    }
    let changed = state.update_progress(kind, message, Some("report_progress"), true, progress);
    Ok(
        json!({"changed":changed,"note":state.progress_note,"problem":state.decision.current_problem,"validation":false}),
    )
}

pub(super) async fn inspect_workspace_files(
    service: &EngineService,
    request: &AdaptationRequest<'_>,
    workspace: &Path,
    state: &Session,
    name: &str,
    args: &Value,
    cancellation: &CancellationToken,
) -> Result<Value, EngineError> {
    let mut params = args.clone();
    params["operation"] = json!(name);
    params["root"] = json!(tool_root(request, workspace, args)?);
    let workspace_root = args["root"].as_str().unwrap_or("workspace") == "workspace";
    params["workspaceRoot"] = json!(workspace_root);
    if workspace_root {
        params["componentSourceDirectories"] = json!(
            components::release_source_directories()
                .map(workspace_file)
                .collect::<Vec<_>>()
        );
    }
    let inputs = args["root"] == "game";
    params["inputFiles"] = if inputs && name == "read_file" {
        let path = text(args, "path")?;
        json!({path:request.inputs.file(&request.game_directory, path)?})
    } else if inputs {
        json!(request.inputs.files)
    } else if args["root"].as_str().unwrap_or("workspace") == "workspace" {
        json!(
            resources::inputs(workspace, state)?
                .files
                .into_iter()
                .map(|(relative, path)| (format!("resources/{relative}"), path))
                .collect::<BTreeMap<_, _>>()
        )
    } else {
        json!({})
    };
    params["excludedFiles"] = if inputs {
        json!(request.inputs.excluded)
    } else {
        json!([])
    };
    service.helper(&params, cancellation).await
}

pub(super) fn find_game_file(
    request: &AdaptationRequest<'_>,
    args: &Value,
) -> Result<Value, EngineError> {
    let requested = text(args, "path")?.replace('\\', "/");
    let exact = resolve_relative(&request.game_directory, &requested)?;
    let query = requested.rsplit('/').next().unwrap_or("").to_lowercase();
    let inventory = Inventory::scan(&request.game_directory)?;
    let matches: Vec<_> = inventory
        .files
        .iter()
        .filter(|file| file.path.rsplit('/').next().unwrap_or("").to_lowercase() == query)
        .take(21)
        .map(|file| file.path.clone())
        .collect();
    Ok(
        json!({"requested":requested,"exactPathExists":exact.is_file(),"matches":matches.iter().take(20).collect::<Vec<_>>(),"partial":!inventory.complete||matches.len()>20,"note":"文件存在不代表游戏进程能够按相同路径访问；还需核对工作目录、转区环境与脚本引用的原始字节。"}),
    )
}

pub(super) fn inspect_existing_text(
    request: &AdaptationRequest<'_>,
    args: &Value,
) -> Result<Value, EngineError> {
    if args.get("patchTextQuery").is_some() {
        if ["resourcePath", "offset", "limit"]
            .iter()
            .any(|key| args.get(key).is_some())
        {
            return Err(EngineError::Protocol(
                "按补丁译文查找时请单独提供 patchTextQuery。".into(),
            ));
        }
        let query = text(args, "patchTextQuery")?;
        let dialogue = args["missingGlyphs"]
            .as_str()
            .or_else(|| args["selectedGlyphs"].as_str())
            .map(|_| request.baseline_units);
        let samples = font::patch_samples(&request.inputs, query, dialogue)?;
        let excerpts = font::sample_excerpts(&samples, query, request.baseline_units);
        return Ok(json!({"available":true,"patchSamples":excerpts}));
    }
    let offset = number(args, "offset", 0, 0, 1_000_000)? as usize;
    let limit = number(args, "limit", 10, 1, 20)? as usize;
    let resource = args
        .get("resourcePath")
        .and_then(Value::as_str)
        .unwrap_or("")
        .replace('\\', "/");
    let units: Vec<_> = request
        .baseline_units
        .iter()
        .filter(|unit| {
            resource.is_empty()
                || unit
                    .resource_path
                    .replace('\\', "/")
                    .eq_ignore_ascii_case(&resource)
        })
        .collect();
    Ok(
        json!({"available":true,"units":units.iter().skip(offset).take(limit).collect::<Vec<_>>(),"total":units.len(),"offset":offset,"nextOffset":(offset+limit).min(units.len()),"more":offset+limit<units.len(),"resources":request.baseline_units.iter().map(|unit|&unit.resource_path).collect::<BTreeSet<_>>().into_iter().take(40).collect::<Vec<_>>()}),
    )
}

pub(super) async fn inspect_native_resource(
    service: &EngineService,
    request: &AdaptationRequest<'_>,
    workspace: &Path,
    name: &str,
    args: &Value,
    cancellation: &CancellationToken,
) -> Result<Value, EngineError> {
    let mut payload = args.clone();
    payload["path"] = json!(tool_file(request, workspace, args, text(args, "path")?)?);
    payload["query"] = json!(optional_text(args, "query", "")?);
    if name == "inspect_pe_imports" {
        payload["offset"] = json!(number(args, "offset", 0, 0, 8192)?);
        payload["limit"] = json!(number(args, "limit", 20, 1, u64::MAX)?.min(40));
    } else if name == "inspect_pe_code" {
        let ranges = args
            .get("ranges")
            .and_then(Value::as_array)
            .filter(|ranges| !ranges.is_empty() && ranges.len() <= 8)
            .ok_or_else(|| EngineError::Protocol("ranges 必须包含 1–8 个代码范围。".into()))?;
        let mut total = 0;
        let mut normalized = Vec::new();
        for range in ranges {
            let address = text(range, "address")?.trim();
            let parsed = if address.to_ascii_lowercase().starts_with("0x") {
                u64::from_str_radix(&address[2..], 16)
            } else {
                address.parse::<u64>()
            };
            if parsed.is_err() {
                return Err(EngineError::Protocol(
                    "address 必须是 0x 开头的十六进制或十进制地址字符串。".into(),
                ));
            }
            let length = number(range, "length", 256, 1, 4096)?;
            total += length;
            normalized.push(json!({"address":address,"length":length}));
        }
        if total > 16384 {
            return Err(EngineError::Protocol(
                "代码范围合计不得超过 16384 字节。".into(),
            ));
        }
        payload["ranges"] = json!(normalized);
        payload["addressKind"] = json!(optional_text(args, "addressKind", "va")?);
        payload["instructionLimit"] = json!(number(args, "instructionLimit", 80, 1, 200)?);
    } else {
        payload["offset"] = json!(number(args, "offset", 0, 0, 1_000_000)?);
        payload["limit"] = json!(number(args, "limit", 4, 1, 8)?);
        payload["mode"] = json!(optional_text(args, "mode", "types")?);
        payload["queryKind"] = json!(optional_text(args, "queryKind", "literal")?);
    }
    payload["operation"] = json!(match name {
        "inspect_pe_imports" => "pe_imports",
        "inspect_pe_code" => "pe_code",
        _ =>
            if args.get("mode").and_then(Value::as_str) == Some("references") {
                "unity_references"
            } else {
                "unity_schema"
            },
    });
    if let Some(assembly) = args.get("assemblyPath").and_then(Value::as_str) {
        payload["assemblyPath"] = json!(tool_file(request, workspace, args, assembly)?);
    }
    let mut result = service.inspect_native(&payload, cancellation).await?;
    if name == "inspect_pe_imports" {
        crate::adaptation_context::annotate_pe_imports(&mut result);
    }
    if name == "inspect_unity_schema" {
        result["components"] = json!(components::related(Some("unity"))?);
    }
    Ok(result)
}

pub(super) fn update_release_files(
    workspace: &Path,
    state: &mut Session,
    args: &Value,
) -> Result<Value, EngineError> {
    let mut next = state.release_files.clone();
    if let Some(files) = args.get("files") {
        let files: Vec<ReleaseFile> = serde_json::from_value(files.clone())?;
        for file in files {
            if !resolve_relative(workspace, &workspace_file(&file.path))?.is_file() {
                return Err(EngineError::Rejected(format!(
                    "发布文件不存在：{}",
                    file.path
                )));
            }
            select_release(&mut next, file)?;
        }
    }
    if let Some(remove) = args.get("remove") {
        let remove: Vec<String> = serde_json::from_value(remove.clone())?;
        for path in &remove {
            resolve_relative(workspace, path)?;
        }
        next.retain(|file| {
            !remove
                .iter()
                .any(|path| path.eq_ignore_ascii_case(&file.path))
        });
    }
    components::retain_release_sources(&state.release_files, &mut next)?;
    let inventory = Inventory::scan(&workspace.join("src"))?;
    if next.iter().any(|file| file.path.starts_with("tools/"))
        && workspace.join("src/tools/sources.json").is_file()
    {
        select_release(
            &mut next,
            ReleaseFile {
                path: "tools/sources.json".into(),
                role: "license".into(),
                purpose: "下载依赖的来源与校验记录".into(),
            },
        )?;
    }
    let unregistered: Vec<_> = inventory
        .files
        .iter()
        .map(|file| {
            (
                if file.path.starts_with("tools/") {
                    file.path.clone()
                } else {
                    format!("src/{}", file.path)
                },
                file.length,
            )
        })
        .filter(|(path, _)| {
            !components::is_release_source(path)
                && !next.iter().any(|file| file.path.eq_ignore_ascii_case(path))
        })
        .collect();
    state.release_files = next;
    Ok(
        json!({"releaseFiles":components::visible_release_files(&state.release_files).collect::<Vec<_>>(),"unregisteredCount":unregistered.len(),"unregisteredBytes":unregistered.iter().map(|(_,bytes)|bytes).sum::<u64>(),"unregistered":unregistered.iter().take(30).map(|(path,bytes)|json!({"path":path,"bytes":bytes})).collect::<Vec<_>>(),"nextAction":"请登记适配器实际使用的文件。组件的随附源码已由宿主管理，分析脚本与样本保留在 work/ 即可"}),
    )
}

const REFERENCE_PROJECTS: &str = include_str!("../references/adaptation-sources.json");
static MSG_TOOL_MANUAL: &str = include_str!("../../../third_party/msg-tool/README.md");

fn source_document(path: &str) -> Option<&'static str> {
    if let Some((_, support)) = crate::service::builtins::adaptation_support()
        .find(|(_, support)| support.source_document.0 == path)
    {
        return Some(support.source_document.1);
    }
    Some(match path {
        "sources/yuris.md" => include_str!("../../../docs/adapters/engines/yuris.md"),
        "sources/system4-fnl.md" => {
            include_str!("../../../docs/adapters/engines/system4-ain14-msg1-fnl.md")
        }
        "sources/msg-tool.md" => MSG_TOOL_MANUAL,
        "sources/kirikiritools.md" => include_str!("../../../third_party/KirikiriTools/README.md"),
        "sources/krkr2.md" => include_str!("../references/Kirikiri_text_encoding.md"),
        "sources/kirikiri-ecosystem.md" => include_str!("../references/Kirikiri_ecosystem.md"),
        "sources/sextractor.md" => include_str!("../../../third_party/SExtractor/README.md"),
        "sources/vntextpatch.md" => include_str!("../../../docs/adapters/engines/vntextpatch.md"),
        "sources/vntextpatch-notice.md" => {
            include_str!("../../../third_party/VNTextPatch/NOTICE.md")
        }
        "sources/vntextproxy.md" => {
            include_str!("../../../docs/adapters/components/vntextproxy-runtime.md")
        }
        "sources/gdi-text-bridge.md" => {
            include_str!("../../../docs/adapters/components/gdi-text-bridge.md")
        }
        "sources/nekosdk.md" => include_str!("../../../docs/adapters/engines/nekosdk.md"),
        "sources/whale-dat.md" => include_str!("../../../docs/adapters/engines/whale-dat.md"),
        "sources/ai5v-mes.md" => include_str!("../../../docs/adapters/engines/ai5v-mes.md"),
        "sources/uif.md" => include_str!("../references/uif.md"),
        "sources/msg-tool.LICENSE" => {
            include_str!("../../../third_party/msg-tool/msg-tool-LICENSE.txt")
        }
        "sources/kirikiritools.LICENSE" => {
            include_str!("../../../third_party/KirikiriTools/LICENSE")
        }
        "sources/sextractor-engine.ini" => {
            include_str!("../../../third_party/SExtractor/engine.ini")
        }
        "sources/sextractor-reg.yaml" => include_str!("../../../third_party/SExtractor/reg.yaml"),
        "sources/sextractor.LICENSE" => include_str!("../../../third_party/SExtractor/LICENSE"),
        _ => return None,
    })
}

pub(super) async fn query_engine_reference(
    service: &EngineService,
    workspace: &Path,
    state: &mut Session,
    name: &str,
    args: &Value,
    cancellation: &CancellationToken,
) -> Result<Value, EngineError> {
    let mut params = json!({
        "operation": name,
        "referenceKnowledge": crate::reference_knowledge::knowledge(),
    });
    for key in [
        "query",
        "source",
        "sourceOffset",
        "engine",
        "path",
        "offset",
        "length",
    ] {
        if let Some(value) = args.get(key) {
            params[key] = value.clone();
        }
    }
    if name == "search_engine_references" {
        params["sourceProjects"] = serde_json::from_str(REFERENCE_PROJECTS)?;
        params["bundledReferences"] = json!(crate::service::bundled_reference_aliases());
        let query = text(args, "query")?;
        let mut hints = components::list(query)?;
        params["formatManual"] = json!(MSG_TOOL_MANUAL);
        hints.truncate(6);
        params["localComponents"] = json!(hints);
    }
    if name == "inspect_engine_reference"
        && let Some(path) = args["path"].as_str()
        && let Some(content) = source_document(path)
    {
        params["sourceDocument"] = json!(content);
    } else {
        let catalog = service
            .adaptation_reference(workspace, state)
            .and_then(|pin| service.resolve_catalog(pin));
        match catalog {
            Ok(library) => {
                params["library"] = json!(library.path);
                params["revision"] = library.pin["revision"].clone();
                if let Some(upstream) = library.pin.get("upstreamRevision") {
                    params["upstreamRevision"] = upstream.clone();
                }
                state.extra.insert("engineReference".into(), library.pin);
            }
            Err(error) if name == "inspect_engine_reference" => return Err(error),
            Err(error) => params["referenceIndexError"] = json!(error.to_string()),
        }
    }
    let mut result = service.helper(&params, cancellation).await?;
    if let Some((_, support)) = crate::service::builtins::adaptation_support()
        .find(|(adapter, _)| result["capability"] == adapter.id)
    {
        result["capability"] = (support.description)();
    }
    Ok(result)
}

pub(super) async fn run_engine_python(
    service: &EngineService,
    request: &AdaptationRequest<'_>,
    workspace: &Path,
    state: &mut Session,
    args: &Value,
    cancellation: &CancellationToken,
) -> Result<Value, EngineError> {
    let mut samples = automatic::sample_files(workspace, args)?;
    if let Some(id) = args.get("questionId") {
        decision::validate_question_id(
            id.as_str()
                .ok_or_else(|| EngineError::Protocol("questionId 必须是字符串。".into()))?,
        )?;
    }
    let mut params = args.clone();
    if let Some(params) = params.as_object_mut() {
        params.remove("sampleFiles");
    }
    params["operation"] = json!("run");
    params["workspace"] = json!(workspace);
    let resource_inputs = resources::inputs(workspace, state)?;
    let _input_handles = crate::source::lock_inputs(&resource_inputs.files, cancellation)?;
    params["resourceDirectory"] = json!(request.game_directory);
    params["resourcePaths"] = json!(resource_inputs.files);
    params["resourceFiles"] = json!(resource_inputs.files.keys().collect::<Vec<_>>());
    let mut sample_patterns = crate::adaptation_context::sample_output_patterns()?;
    if request
        .inputs
        .font_probe_language
        .as_deref()
        .and_then(font::target_sample)
        .is_some()
        && !state.extra.contains_key("fontFilesChecked")
    {
        sample_patterns.extensions.extend(font::FONT_EXTENSIONS.iter().map(|ext| (*ext).to_owned()));
    }
    params["sampleExtensions"] = json!(sample_patterns.extensions);
    params["sampleFileNames"] = json!(sample_patterns.file_names);
    if params.get("questionId").is_none()
        && let Some(problem) = &state.decision.current_problem
    {
        params["questionId"] = json!(problem.id);
    }
    let resolved = service
        .tool_paths(Some(&workspace.join("src")), cancellation)
        .await?;
    let library = match resolved.library {
        Some(library) => library,
        None => service.resolve_catalog(service.current_reference()?)?,
    };
    params["library"] = json!(library.path);
    params["toolPaths"] = resolved.paths;
    let mut result = service.helper(&params, cancellation).await?;
    result["revision"] = library.pin["revision"].clone();
    if ReferenceKind::of(&library.pin)?.is_catalog() {
        state.extra.insert("engineReference".into(), library.pin);
    }
    if result["success"] == true {
        let outputs: Vec<_> = result["writtenFiles"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|name| font::is_font_file(name))
            .take(4)
            .map(str::to_owned)
            .collect();
        if let Some(advice) = font::file_advice(request, workspace, state, &outputs, cancellation) {
            result["fontAdvice"] = advice;
        }
    }
    samples.extend(
        result["registeredSamples"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|file| !crate::discovery::is_documentation_file(file))
            .take(12)
            .map(str::to_owned),
    );
    if samples.is_empty() {
        samples.extend(
            result["writtenFiles"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|file| !font::is_font_file(file))
                .filter(|file| !crate::discovery::is_documentation_file(file))
                .take(128)
                .map(str::to_owned),
        );
    }
    if let Some(result) = result.as_object_mut() {
        result.remove("registeredSamples");
        result.remove("writtenFiles");
        if result.get("writtenFilesPartial") == Some(&json!(false)) {
            result.remove("writtenFilesPartial");
        }
    }
    let mut seen = BTreeSet::new();
    samples.retain(|file| seen.insert(file.to_lowercase()));
    if !samples.is_empty() {
        result["builtinSamples"] = automatic::sample_result(
            automatic::inspect_samples(service, workspace, state, &samples, cancellation).await,
        );
    }
    Ok(result)
}

pub(super) fn inspect_engine_knowledge(
    service: &EngineService,
    request: &AdaptationRequest<'_>,
    state: &mut Session,
    args: &Value,
    progress: ProgressCallback<'_>,
) -> Result<Value, EngineError> {
    if args.get("sourceOffset").is_some() && args["id"].as_str().is_none_or(str::is_empty) {
        return Err(EngineError::Protocol(
            "读取来源证据需要指定经验 id。".into(),
        ));
    }
    let candidates = if ["id", "query"].iter().any(|key| {
        args[key]
            .as_str()
            .is_some_and(|value| !value.trim().is_empty())
    }) {
        None
    } else {
        Some(knowledge_candidates(request, state)?)
    };
    let value = crate::review::read_knowledge(
        &request.package_directory.join("engine-knowledge"),
        args,
        candidates.as_deref(),
        &service.disabled_families,
    )?;
    if let Some(id) = args
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    {
        report_knowledge(state, &value, id, None, progress);
        let sources = value["origins"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if args.get("sourceOffset").is_some() {
            let offset = number(args, "sourceOffset", 0, 0, 100000)? as usize;
            let page = crate::review::knowledge_page(
                sources
                    .iter()
                    .skip(offset)
                    .map(|origin| json!({"title":origin["title"],"evidence":origin["evidence"]})),
            );
            let next_offset = offset + page.len();
            return Ok(
                json!({"id":id,"revision":value["revision"],"sourceGames":page,"sourceGameCount":sources.len(),"nextSourceOffset":next_offset,"more":next_offset<sources.len()}),
            );
        }
        let mut family = value["family"].clone();
        if family["adapterId"].is_null() {
            family["adapterId"] = json!(format!(
                "{}.{}",
                text(&family, "kind")?,
                text(&family, "key")?
            ));
        }
        return Ok(
            json!({"id":id,"revision":value["revision"],"knowledgeName":family["name"],"family":family,"conditions":value["conditions"],"summary":value["summary"],"guidance":value["guidance"],"reuseOptions":service.knowledge_reuse_options(request,&value)?,"engineCandidateMatches":crate::adaptation_context::knowledge_match_score(&value,&knowledge_candidates(request,state)?)>0,"tools":value["tools"].as_array().into_iter().flatten().map(|tool|json!({"name":tool["name"],"description":tool["description"],"usage":tool["usage"],"files":tool["files"].as_object().map(|files|files.keys().collect::<Vec<_>>())})).collect::<Vec<_>>(),"sourceGameCount":sources.len(),"limitation":"先根据当前资源核对适用条件。来源游戏的结论不能代替本游戏的提取、回填、字形或运行验证；需要来源证据时，使用相同 id 和 sourceOffset=0 分页读取。"}),
        );
    }
    Ok(value)
}

pub(super) fn copy_engine_knowledge_tools(
    service: &EngineService,
    request: &AdaptationRequest<'_>,
    workspace: &Path,
    state: &mut Session,
    args: &Value,
    progress: ProgressCallback<'_>,
) -> Result<Value, EngineError> {
    let entry = crate::review::read_knowledge(
        &request.package_directory.join("engine-knowledge"),
        &json!({"id":text(args,"id")?}),
        None,
        &service.disabled_families,
    )?;
    let name = text(args, "tool")?;
    let tool = entry["tools"]
        .as_array()
        .and_then(|tools| {
            tools
                .iter()
                .find(|tool| tool["name"].as_str() == Some(name))
        })
        .ok_or_else(|| EngineError::Rejected("所选引擎经验没有该工具。".into()))?;
    let files = tool["files"]
        .as_object()
        .ok_or_else(|| EngineError::Protocol("经验工具源码无效。".into()))?;
    let id = text(args, "id")?;
    let revision = text(&entry, "revision")?;
    let copied = copy_knowledge_sources(workspace, id, revision, files)?;
    report_knowledge(state, &entry, text(args, "id")?, Some(name), progress);
    Ok(
        json!({"id":id,"revision":revision,"knowledgeName":entry["family"]["name"],"knowledgeTool":name,"files":copied,"usage":tool["usage"],"next":format!("{}工具源码不代表适配器已验收；回填仍须 test_adapter。",if files.keys().any(|path|path.ends_with(".cs")){"历史 C# 辅助源码仅供参考，请将需要的分析逻辑改为 work/*.py 后用 run_engine_python 运行。"}else{"核对资源条件和输入路径后，用 run_engine_python 在当前样本上运行。"})}),
    )
}

/// A lookup with no local sources can go straight to external research.
/// With local hits, report whether the session has already seen all of them.
pub(super) fn remember_reference_sources(state: &mut Session, result: &Value) -> Option<bool> {
    let mut sources = BTreeSet::new();
    for (key, field, prefix) in [
        ("projects", "id", "project"),
        ("matches", "id", "engine"),
        ("components", "id", "component"),
        ("referenceFiles", "path", "file"),
    ] {
        for item in result[key].as_array().into_iter().flatten() {
            if let Some(id) = item[field].as_str() {
                sources.insert(format!("{prefix}/{id}"));
            }
        }
    }
    if let Some(id) = result["capability"]["id"].as_str() {
        sources.insert(format!("component/{id}"));
    }
    if let Some(path) = result["path"].as_str() {
        sources.insert(format!("file/{path}"));
    }
    for row in result["registrations"].as_array().into_iter().flatten() {
        if let Some(id) = row["source"]["repository"]
            .as_str()
            .or_else(|| row["id"].as_str()?.split(':').next())
        {
            sources.insert(format!("project/{id}"));
        }
    }
    if sources.is_empty() {
        return None;
    }
    let checked = state
        .extra
        .entry(String::from("checkedReferenceSources"))
        .or_insert_with(|| json!({}));
    let already_checked = sources.iter().all(|source| checked[source] == true);
    for source in sources {
        checked[source] = json!(true);
    }
    Some(already_checked)
}

async fn local_research(
    service: &EngineService,
    workspace: &Path,
    state: &mut Session,
    query: &str,
    args: &Value,
    cancellation: &CancellationToken,
) -> Result<Option<Value>, EngineError> {
    let mut units = 0;
    let query: String = query
        .chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= 128
        })
        .collect();
    if query
        .chars()
        .filter(|c| c.is_alphanumeric() && c.len_utf16() == 1)
        .count()
        < 2
    {
        return Ok(None);
    }
    let result = query_engine_reference(
        service,
        workspace,
        state,
        "search_engine_references",
        &json!({"query":query}),
        cancellation,
    )
    .await?;
    let Some(already_checked) = remember_reference_sources(state, &result) else {
        return Ok(None);
    };
    if already_checked
        && args["localGap"]
            .as_str()
            .is_some_and(|gap| !gap.trim().is_empty())
    {
        return Ok(None);
    }
    let engine_ids: Vec<_> = result["matches"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["id"].as_str())
        .collect();
    Ok(Some(
        json!({"status":"local-first","networkUsed":false,"query":query,
        "projects":result["projects"],"registrations":result["registrations"],
        "nextSourceOffset":result["nextSourceOffset"],"engines":engine_ids,
        "components":result["components"],"capability":result["capability"],"referenceFiles":result["referenceFiles"],
        "nextAction":"用 inspect_adapter_component(id) 查看组件，或用 inspect_engine_reference 按引擎 ID、manual、localPath 或 referenceFiles 中的 path 读取资料。仍缺少具体操作、布局或版本时，在外部工具参数 localGap 中说明缺口。"}),
    ))
}

async fn local_url_research(
    service: &EngineService,
    workspace: &Path,
    state: &mut Session,
    args: &Value,
    cancellation: &CancellationToken,
) -> Result<Option<Value>, EngineError> {
    let url = reqwest::Url::parse(text(args, "url")?).map_err(file_error)?;
    crate::research::validate_url(&url)?;
    let segments: Vec<_> = url.path_segments().into_iter().flatten().collect();
    let repository = match url.host_str() {
        Some("api.github.com") if segments.first() == Some(&"repos") => segments.get(2),
        Some("github.com" | "raw.githubusercontent.com" | "codeload.github.com") => segments.get(1),
        _ => None,
    };
    let query = [
        repository.copied().unwrap_or(url.host_str().unwrap_or("")),
        args["query"].as_str().unwrap_or(""),
    ]
    .join(" ");
    local_research(service, workspace, state, query.trim(), args, cancellation).await
}

pub(super) async fn fetch_research_url(
    service: &EngineService,
    workspace: &Path,
    state: &mut Session,
    args: &Value,
    cancellation: &CancellationToken,
) -> Result<Value, EngineError> {
    if let Some(result) = local_url_research(service, workspace, state, args, cancellation).await? {
        return Ok(result);
    }
    service.fetch_url(args, cancellation).await
}

pub(super) async fn search_repositories(
    service: &EngineService,
    workspace: &Path,
    state: &mut Session,
    args: &Value,
    cancellation: &CancellationToken,
) -> Result<Value, EngineError> {
    let query = text(args, "query")?;
    if query.len() > 512 {
        return Err(EngineError::Protocol("检索条件过长。".into()));
    }
    if let Some(result) =
        local_research(service, workspace, state, query, args, cancellation).await?
    {
        return Ok(result);
    }
    let mut url =
        reqwest::Url::parse("https://api.github.com/search/repositories").map_err(file_error)?;
    url.query_pairs_mut()
        .append_pair("per_page", "8")
        .append_pair("q", query);
    let document = service
        .fetch_reference(
            url.as_str(),
            args.get("refresh")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            cancellation,
        )
        .await?;
    let data: Value = serde_json::from_slice(&document.content)?;
    let items = data["items"].as_array().cloned().unwrap_or_default();
    Ok(
        json!({"retrievedAt":document.retrieved_at,"reused":document.reused,"stale":document.stale,"repositories":items.iter().map(|item|json!({"name":item["full_name"],"url":item["html_url"],"description":item["description"],"license":item["license"]["spdx_id"]})).collect::<Vec<_>>()}),
    )
}

pub(super) async fn download_tool(
    service: &EngineService,
    workspace: &Path,
    state: &mut Session,
    args: &Value,
    cancellation: &CancellationToken,
    progress: ProgressCallback<'_>,
) -> Result<Value, EngineError> {
    if cancellation.is_cancelled() {
        return Err(EngineError::Cancelled);
    }
    let normalized = text(args, "path")?.replace('\\', "/");
    let relative = normalized.as_str();
    if !relative.starts_with("src/tools/") && !relative.starts_with("work/") {
        return Err(EngineError::Protocol(
            "下载只能写入 src/tools/ 或 work/。".into(),
        ));
    }
    let path = write_path(workspace, relative)?;
    let mut release_files = written_selection(state, relative, args)?;
    let url = text(args, "url")?;
    crate::research::validate_url(&reqwest::Url::parse(url).map_err(file_error)?)?;
    let refresh = boolean(args, "refresh", false)?;
    if relative.starts_with("src/tools/")
        && release_files
            .iter()
            .any(|file| file.path.starts_with("tools/"))
    {
        select_release(
            &mut release_files,
            ReleaseFile {
                path: "tools/sources.json".into(),
                role: "license".into(),
                purpose: "下载依赖的来源与校验记录".into(),
            },
        )?;
    }
    let manifest = workspace.join("src/tools/sources.json");
    let mut provenance: BTreeMap<String, Value> =
        if relative.starts_with("src/tools/") && manifest.is_file() {
            read_json(&manifest).map_err(file_error)?
        } else {
            BTreeMap::new()
        };
    let key = relative.trim_start_matches("src/tools/");
    let pinned = provenance
        .get(key)
        .or_else(|| {
            state
                .extra
                .get("toolSources")
                .and_then(|sources| sources.get(relative))
        })
        .filter(|source| source["url"] == url)
        .and_then(|source| source["sha256"].as_str());
    let (sha256, bytes, reused, changed, source) = if !refresh && path.is_file() && pinned.is_some()
    {
        let digest = hash_file(&path).map_err(file_error)?;
        if Some(digest.as_str()) != pinned {
            return Err(EngineError::Rejected(format!(
                "目标工具已有本地修改，未覆盖：{relative}。请选择新路径，或用 refresh=true 明确重新下载。"
            )));
        }
        (digest, path.metadata()?.len(), true, false, "project")
    } else {
        let projects: Vec<Value> = serde_json::from_str(REFERENCE_PROJECTS)?;
        let release_hash = projects
            .iter()
            .map(|p| &p["releaseAsset"])
            .find(|asset| asset["url"] == url)
            .and_then(|asset| asset["sha256"].as_str());
        let expected = release_hash
            .or(if refresh { None } else { pinned })
            .map(str::to_owned);
        let needs_lookup = pinned.is_none() && release_hash.is_none();
        let cached = if needs_lookup && !refresh {
            service.cached_public_download(url)?
        } else {
            None
        };
        let download = if let Some(cached) = cached {
            cached
        } else {
            if needs_lookup
                && let Some(result) =
                    local_url_research(service, workspace, state, args, cancellation).await?
            {
                return Ok(result);
            }
            service
                .fetch_public_download(url, refresh, expected.as_deref(), cancellation)
                .await?
        };
        let changed =
            !path.is_file() || hash_file(&path).map_err(file_error)? != download.source.sha256;
        let parent = path
            .parent()
            .ok_or_else(|| EngineError::Protocol("下载路径缺少目录。".into()))?;
        fs::create_dir_all(parent)?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        let mut input = fs::File::open(&download.path)?;
        std::io::copy(&mut input, &mut temporary)?;
        if hash_file(temporary.path()).map_err(file_error)? != download.source.sha256 {
            return Err(EngineError::Rejected("下载副本与共享缓存不一致。".into()));
        }
        if cancellation.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        temporary
            .persist(&path)
            .map_err(|error| EngineError::Io(error.error))?;
        (
            download.source.sha256,
            download.source.bytes,
            download.reused,
            changed,
            if download.reused {
                "shared_cache"
            } else {
                "network"
            },
        )
    };
    if cancellation.is_cancelled() {
        return Err(EngineError::Cancelled);
    }
    if relative.starts_with("src/tools/") {
        provenance.insert(key.into(), json!({"url":url,"sha256":sha256}));
        write_json(&manifest, &provenance).map_err(file_error)?;
    }
    state.release_files = release_files;
    let sources = state
        .extra
        .entry("toolSources".into())
        .or_insert_with(|| json!({}));
    if !sources.is_object() {
        *sources = json!({});
    }
    sources[relative] = json!({"url":url,"sha256":sha256});
    if changed {
        state.verified_fingerprint = None;
    }
    if let Some(progress) = progress {
        let (stage, action) = match source {
            "project" => ("复用本地工具", "已复用经校验的项目文件"),
            "shared_cache" => ("命中下载缓存", "已从共享下载缓存恢复"),
            _ => ("联网下载完成", "已联网下载"),
        };
        progress(state.progress(EngineProgress {
            stage: stage.into(),
            message: format!("{action}：{relative}（{bytes} 字节）；来源：{url}"),
            tool_name: Some("download_tool".into()),
            ..EngineProgress::default()
        }));
    }
    Ok(
        json!({"path":relative,"sha256":sha256,"reused":reused,"source":source,"bytes":bytes,"releaseRegistered":state.release_files.iter().any(|file|workspace_file(&file.path)==relative)}),
    )
}

pub(super) fn report_blocker(state: &mut Session, args: &Value) -> Result<Value, EngineError> {
    let kind = text(args, "kind")?;
    if !matches!(kind, "needs_input" | "unsupported") {
        return Err(EngineError::Protocol("卡点类型无效。".into()));
    }
    for field in ["summary", "reason", "nextAction"] {
        let value = text(args, field)?.trim();
        if value.is_empty() || value.encode_utf16().count() > 2000 {
            return Err(EngineError::Protocol(format!(
                "{field} 必须说明具体原因或操作，且不能过长。"
            )));
        }
    }
    let can_continue = match args.get("canContinueLocally") {
        Some(Value::Bool(value)) => Some(*value),
        None => None,
        _ => {
            return Err(EngineError::Protocol(
                "canContinueLocally 必须为布尔值".into(),
            ));
        }
    };
    let has_evidence = args["evidence"].as_str().is_some_and(|evidence| {
        !evidence.trim().is_empty() && evidence.encode_utf16().count() <= 2000
    });
    let question = if kind == "needs_input" {
        args.get("question")
            .map(normalize_blocker_question)
            .transpose()?
    } else if args.get("question").is_some() {
        return Err(EngineError::Protocol(
            "unsupported 卡点不能携带用户问题。".into(),
        ));
    } else {
        None
    };
    if can_continue == Some(true)
        || (kind == "unsupported" && (can_continue != Some(false) || !has_evidence))
    {
        return Ok(
            json!({"stopped":false,"nextAction":"请继续当前可执行的本地工作。确有无法适配的阻碍时，提供已尝试方案和结果，并确认本地工作无法继续"}),
        );
    }
    state.summary = text(args, "summary")?.into();
    state.next_action = text(args, "nextAction")?.into();
    let mut blocker = args.clone();
    if let Some(question) = question {
        blocker["question"] = question;
    }
    state.extra.insert("blocker".into(), blocker.clone());
    Ok(json!({"stopped":true,"kind":kind,"success":true,"blocker":blocker}))
}

fn normalize_blocker_question(value: &Value) -> Result<Value, EngineError> {
    let object = value
        .as_object()
        .ok_or_else(|| EngineError::Protocol("question 必须是对象。".into()))?;
    let question_type = object.get("type").and_then(Value::as_str).ok_or_else(|| {
        EngineError::Protocol("question.type 必须为 text、single 或 multiple。".into())
    })?;
    if !matches!(question_type, "text" | "single" | "multiple") {
        return Err(EngineError::Protocol(
            "question.type 必须为 text、single 或 multiple。".into(),
        ));
    }
    let prompt = object
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|prompt| !prompt.is_empty())
        .ok_or_else(|| EngineError::Protocol("question.prompt 不能为空。".into()))?;
    if prompt.encode_utf16().count() > 1000 {
        return Err(EngineError::Protocol(
            "question.prompt 不能超过 1000 个字符。".into(),
        ));
    }
    let required = match object.get("required") {
        None => true,
        Some(Value::Bool(value)) => *value,
        _ => {
            return Err(EngineError::Protocol(
                "question.required 必须为布尔值。".into(),
            ));
        }
    };
    let options = match question_type {
        "text" => {
            if object.get("options").is_some() {
                return Err(EngineError::Protocol(
                    "text 类型的问题不能提供 options。".into(),
                ));
            }
            Vec::new()
        }
        _ => {
            let options = object
                .get("options")
                .and_then(Value::as_array)
                .ok_or_else(|| EngineError::Protocol("单选或多选问题必须提供 options。".into()))?;
            if !(2..=12).contains(&options.len()) {
                return Err(EngineError::Protocol(
                    "options 数量必须在 2 到 12 之间。".into(),
                ));
            }
            let mut normalized = Vec::with_capacity(options.len());
            for option in options {
                let option = option
                    .as_object()
                    .ok_or_else(|| EngineError::Protocol("question option 必须是对象。".into()))?;
                let id = option
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .ok_or_else(|| EngineError::Protocol("question option.id 不能为空。".into()))?;
                let label = option
                    .get("label")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|label| !label.is_empty())
                    .ok_or_else(|| {
                        EngineError::Protocol("question option.label 不能为空。".into())
                    })?;
                if id.encode_utf16().count() > 80 || label.encode_utf16().count() > 300 {
                    return Err(EngineError::Protocol(
                        "question option 的 id 或 label 过长。".into(),
                    ));
                }
                if normalized.iter().any(|item: &Value| item["id"] == id) {
                    return Err(EngineError::Protocol(
                        "question option.id 不能重复。".into(),
                    ));
                }
                normalized.push(json!({"id":id,"label":label}));
            }
            normalized
        }
    };
    Ok(json!({
        "type": question_type,
        "prompt": prompt,
        "required": required,
        "options": options,
    }))
}

#[cfg(test)]
mod tests {
    use super::{normalize_blocker_question, report_blocker};
    use serde_json::json;

    #[test]
    fn normalizes_single_and_multiple_questions() {
        let question = normalize_blocker_question(&json!({
            "type": "single",
            "prompt": "如何启动游戏？",
            "options": [
                {"id": "app", "label": "通过程序启动"},
                {"id": "direct", "label": "直接运行游戏"}
            ]
        }))
        .unwrap();
        assert_eq!(question["required"], true);
        assert_eq!(question["options"][0]["id"], "app");

        let question = normalize_blocker_question(&json!({
            "type": "multiple",
            "prompt": "出现了哪些现象？",
            "required": false,
            "options": [
                {"id": "missing", "label": "文字缺失"},
                {"id": "box", "label": "显示方框"}
            ]
        }))
        .unwrap();
        assert_eq!(question["type"], "multiple");
        assert_eq!(question["required"], false);
    }

    #[test]
    fn rejects_invalid_question_options() {
        let duplicate = normalize_blocker_question(&json!({
            "type": "single",
            "prompt": "选择启动方式",
            "options": [
                {"id": "same", "label": "一"},
                {"id": "same", "label": "二"}
            ]
        }));
        assert!(duplicate.is_err());

        let text_with_options = normalize_blocker_question(&json!({
            "type": "text",
            "prompt": "请描述现象",
            "options": []
        }));
        assert!(text_with_options.is_err());
    }

    #[test]
    fn report_blocker_persists_normalized_question() {
        let mut state = super::Session::default();
        let result = report_blocker(
            &mut state,
            &json!({
                "kind": "needs_input",
                "summary": "需要确认启动方式。",
                "reason": "检测到多个入口。",
                "nextAction": "请确认实际启动方式。",
                "question": {
                    "type": "single",
                    "prompt": "你通过哪种方式启动？",
                    "options": [
                        {"id": "app", "label": "通过程序启动"},
                        {"id": "direct", "label": "直接运行游戏"}
                    ]
                }
            }),
        )
        .unwrap();
        assert_eq!(result["stopped"], true);
        assert_eq!(state.extra["blocker"]["question"]["type"], "single");
        assert_eq!(result["blocker"]["question"]["options"].as_array().unwrap().len(), 2);
    }
}
