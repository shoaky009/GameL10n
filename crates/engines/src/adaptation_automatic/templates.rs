//! Qualifies template inputs and coordinates automatic composition, verification and publication.

use super::{
    Budget, MAX_AUTOMATIC_ARCHIVES, RUNTIME_CHECK, TEMPLATE_INPUT_POLICIES, TemplateInputPlan,
    cancelled, candidates, extension, limit, preparation_skip, record, reject,
    samples::sample_hashes_async, script_bundles, stage,
};
use crate::{
    AdapterHandle, CancellationToken, EngineError, EngineService, PackageManifest,
    ProgressCallback,
    adaptation::{
        ARCHIVE_SAMPLE_HELPER_TIMEOUT_SECS, AdaptationRequest, Session, coverage_list, file_error,
        session_store, text, workflow,
    },
    adaptation_assets::{
        ARCHIVE_TEMPLATES, ArchiveTemplate, DEFAULT_TEMPLATE_CANDIDATE_LIMIT,
        MAX_TEMPLATE_TOTAL_BYTES, ProbeReportKind,
    },
    discovery::{glob_match, is_link},
    service::ADAPTERS_DIR,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

const AUTOMATIC_TEMPLATE_BUDGET: Duration = Duration::from_secs(300);

const MAX_AUTOMATIC_TEMPLATE_RESOURCES: usize = 1_024;
const MAX_SCAN_ENTRIES: usize = 20_000;
const MAX_DIAGNOSTICS_RETAINED: usize = 12;

pub(super) fn template_skip_reason(
    request: &AdaptationRequest<'_>,
    workspace: &Path,
    state: &Session,
    prepare_for_model: bool,
) -> Result<Option<&'static str>, EngineError> {
    let reason = if !prepare_for_model && request.require_model_analysis {
        "model-analysis-required"
    } else if !request.inputs.files.is_empty() || !request.inputs.excluded.is_empty() {
        "custom-resource-inputs"
    } else if !request.objective.eq_ignore_ascii_case("develop") || request.improve_existing {
        "existing-adapter-objective"
    } else if !request.baseline_units.is_empty() {
        "existing-text-baseline"
    } else if (!prepare_for_model && state.total_turns > 0) || !state.pending_calls.is_empty() {
        "adaptation-in-progress"
    } else if state.verified_package.is_some()
        || state.release_files.iter().any(|file| {
            !prepare_for_model
                || file.role != "runtime"
                || !file.path.strip_prefix("tools/").is_some_and(bootstrap_tool)
        })
    {
        "existing-adapter-files"
    } else if state
        .extra
        .get("reuseFailures")
        .and_then(Value::as_array)
        .is_some_and(|failures| !failures.is_empty())
    {
        "previous-reuse-failure"
    } else if has_adapter_source(workspace, prepare_for_model)? {
        "existing-source-files"
    } else if !prepare_for_model && session_store::has_history(state) {
        "existing-conversation"
    } else if !request.user_instruction.trim().is_empty()
        || !state.user_instruction.trim().is_empty()
    {
        "custom-instructions"
    } else if !prepare_for_model && state.extra.contains_key("automaticTemplate") {
        "template-already-attempted"
    } else {
        return Ok(None);
    };
    Ok(Some(reason))
}

fn bootstrap_tool(name: &str) -> bool {
    matches!(
        name,
        "gamel10n_host.py" | "engine-reference.json" | "vntextpatch-reference.json"
    )
}

fn has_adapter_source(workspace: &Path, prepare_for_model: bool) -> Result<bool, EngineError> {
    let source = workspace.join("src");
    if !source.is_dir() {
        return Ok(false);
    }
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        if !prepare_for_model || entry.file_name() != "tools" || !entry.file_type()?.is_dir() {
            return Ok(true);
        }
        for tool in fs::read_dir(entry.path())? {
            let tool = tool?;
            if !tool.file_type()?.is_file()
                || !tool.file_name().to_str().is_some_and(bootstrap_tool)
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn scan(root: &Path, token: &CancellationToken) -> Result<BTreeMap<String, u64>, EngineError> {
    if !root.is_dir() {
        return Err(reject("游戏目录不存在。"));
    }
    let mut pending = vec![root.to_path_buf()];
    let mut paths = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut entries = 0;
    while let Some(directory) = pending.pop() {
        cancelled(token)?;
        for entry in fs::read_dir(directory)? {
            cancelled(token)?;
            entries += 1;
            if entries > MAX_SCAN_ENTRIES {
                return Err(reject("目录扫描达到 20,000 项上限，资源列表不完整。"));
            }
            let entry = entry?;
            let metadata = entry.path().symlink_metadata()?;
            if is_link(&metadata) {
                return Err(reject("资源目录包含重解析点，不能自动确认完整范围。"));
            }
            if metadata.is_dir() {
                pending.push(entry.path());
            } else if metadata.is_file() {
                let relative = entry
                    .path()
                    .strip_prefix(root)
                    .map_err(file_error)?
                    .to_string_lossy()
                    .replace('\\', "/");
                if !seen.insert(relative.to_lowercase()) {
                    return Err(reject("资源目录存在大小写冲突，资源列表不完整。"));
                }
                paths.insert(relative, metadata.len());
            }
        }
    }
    Ok(paths)
}

pub(super) fn supported(
    paths: impl IntoIterator<Item = impl AsRef<str>>,
    template: &Value,
    extra_allowed_extensions: &[&str],
) -> Result<(), EngineError> {
    let other = crate::adaptation_context::coverage_extensions();
    let unsupported: Vec<_> = paths
        .into_iter()
        .filter_map(|path| {
            let path = path.as_ref();
            let extension = extension(path);
            let selected = template["scriptExtensions"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|item| {
                    item.as_str().is_some_and(|item| {
                        item.trim_start_matches('.')
                            .eq_ignore_ascii_case(&extension)
                    })
                });
            let allowed = extra_allowed_extensions
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(&extension));
            ((other.contains(extension.as_str()) && !selected && !allowed)
                || crate::adaptation_context::uncovered_script_name(path))
            .then(|| limit(path, 200))
        })
        .take(8)
        .collect();
    if unsupported.is_empty() {
        Ok(())
    } else {
        Err(reject(format!(
            "发现模板未覆盖的封包或脚本，需要继续确认，未自动发布：{}",
            unsupported.join("、")
        )))
    }
}

async fn probe_archive_template(
    service: &EngineService,
    request: &AdaptationRequest<'_>,
    workspace: &Path,
    state: &Session,
    template: &ArchiveTemplate,
    files: &[String],
    cancellation: &CancellationToken,
) -> Result<Value, EngineError> {
    let originals = files
        .iter()
        .map(|relative| {
            Ok((
                relative.clone(),
                request.inputs.file(&request.game_directory, relative)?,
            ))
        })
        .collect::<Result<BTreeMap<_, _>, EngineError>>()?;
    let _inputs = crate::source::lock_inputs(&originals, cancellation)?;
    let reference = service.adaptation_reference(workspace, state)?;
    let library = service.reference_library(&reference)?;
    service
        .helper(
            &json!({
                "operation":"archive_template_probe","root":request.game_directory,"module":template.source_module,"templateId":template.id,
                "files":files,"library":library,"adapters":service.asset_root.join(ADAPTERS_DIR),
                "timeoutSeconds":ARCHIVE_SAMPLE_HELPER_TIMEOUT_SECS
            }),
            cancellation,
        )
        .await
}

fn preparable_template(state: &Session) -> Option<&'static ArchiveTemplate> {
    let trials = state.extra.get("automaticArchiveTrials")?.as_array()?;
    let recipes = state.extra.get("publishedReuse").and_then(Value::as_array);
    ARCHIVE_TEMPLATES.iter().find(|template| {
        template.prepare_for_model
            && trials.iter().any(|sample| {
                sample["templateId"] == template.id
                    && crate::adaptation_context::archive_sample_passed(sample)
            })
            && !recipes.into_iter().flatten().any(|recipe| {
                recipe["id"]
                    .as_str()
                    .and_then(|id| id.strip_prefix("template."))
                    == Some(template.id)
            })
    })
}

pub(in crate::adaptation) fn can_prepare_for_model(state: &Session) -> bool {
    preparable_template(state).is_some()
        || ARCHIVE_TEMPLATES.iter().any(|template| {
            template.prepare_for_model
                && template.discovery_key.is_some_and(|key| {
                    state.extra["builtinDiscovery"][key]
                        .as_array()
                        .is_some_and(|resources| !resources.is_empty())
                })
        })
}

pub(super) async fn run_template(
    service: &EngineService,
    request: &AdaptationRequest<'_>,
    workspace: &Path,
    state: &mut Session,
    path: &Path,
    cancellation: &CancellationToken,
    progress: ProgressCallback<'_>,
) -> Result<Option<AdapterHandle>, EngineError> {
    let archive_template = preparable_template(state).or_else(|| {
        ARCHIVE_TEMPLATES.iter().find(|template| {
            if template.exclusive_format_candidate
                && candidates(state)
                    .iter()
                    .any(|candidate| candidate["format"] != template.format)
            {
                return false;
            }
            if !template.discovery_key.is_some_and(|key| {
                state.extra["builtinDiscovery"][key]
                    .as_array()
                    .is_some_and(|archives| !archives.is_empty())
            }) {
                return false;
            }
            if service
                .disabled_families
                .contains(&format!("template.{}", template.id))
            {
                state.preparation_skips.push(preparation_skip(
                    "template-selection",
                    "template-disabled",
                    json!({"format":template.format,"templateId":template.id}),
                ));
                return false;
            }
            true
        })
    });
    let prepare_for_model = archive_template.is_some_and(|template| template.prepare_for_model);
    let skip = template_skip_reason(request, workspace, state, prepare_for_model)?.or_else(|| {
        (archive_template.is_none() && !script_bundles::has_eligible_candidate(&candidates(state)))
            .then_some("no-eligible-template")
    });
    if let Some(code) = skip {
        state.preparation_skips.push(preparation_skip(
            "template-selection",
            code,
            json!({"templateId":archive_template.map(|template| template.id),"publishedRecipes":state.extra.get("publishedReuse")}),
        ));
        return Ok(None);
    }
    let budget = Budget::new(cancellation, AUTOMATIC_TEMPLATE_BUDGET);
    let token = &budget.token;
    let mut report = json!({"revision":3,"status":"running","templateId":null,"stage":"resources","diagnostics":[],"evidenceFiles":[],"resourceBytes":null,"selectedBytes":null,"archiveReadBytes":null,"looseScripts":null,"archivedScripts":null,"mediaOnlyArchives":null});
    let outcome = async {
        record(state, path, "automaticTemplate", report.clone()).await?;
        EngineService::report(
            progress,
            "检查自动组合条件",
            "正在检查完整资源列表及模板未覆盖的脚本、封包和启动线索。",
        );
        let paths = scan(&request.game_directory, token)?;
        let bundle = if archive_template.is_none() {
            Some(script_bundles::plan(&paths)?)
        } else {
            None
        };
        let id = archive_template
            .map(|template| template.id)
            .unwrap_or_else(|| bundle.as_ref().unwrap().template_id);
        let mut template = crate::adaptation_assets::template_catalog()
            .into_iter()
            .find(|template| template["id"] == id)
            .unwrap();
        report["templateId"] = json!(id);
        let format = text(&template, "format")?;
        let parser_id = crate::vntextpatch::adapter_id(format);
        let has_bundle_archives = bundle.as_ref().is_some_and(script_bundles::BundlePlan::has_archives);
        if !has_bundle_archives && service.disabled_families.contains(&format!("template.{id}"))
            || archive_template.is_none() && service.disabled_families.contains(&parser_id)
        {
            return Err(reject(format!("模板或其内置解析器已禁用，未自动组合：{id}")));
        }
        let patterns: Vec<String> = serde_json::from_value(template["resourcePatterns"].clone())?;
        let template_input = |path: &str| {
            archive_template.is_some()
                && patterns.iter().any(|pattern| glob_match(pattern, path))
        };
        let mut candidate_files: Vec<_> = paths
            .keys()
            .filter(|path| template_input(path))
            .cloned()
            .collect();
        let loose_template =
            archive_template.is_some_and(|template| template.archive_component.is_none());
        let candidate_limit = archive_template
            .map_or(DEFAULT_TEMPLATE_CANDIDATE_LIMIT, |template| {
                template.candidate_limit
            });
        if candidate_files.len() > candidate_limit {
            return Err(reject(format!("自动组合的待检查资源超过 {candidate_limit} 项")));
        }
        let extra_paths = paths.keys().filter(|path| !template_input(path)).cloned().collect();
        let input_plan = if let Some(policy) = TEMPLATE_INPUT_POLICIES.iter().find(|policy| policy.template_id == id) {
            (policy.qualify)(&request.game_directory, extra_paths, &candidate_files, &paths, token, &mut report)?
        } else {
            TemplateInputPlan { remaining: extra_paths, additional_files: Vec::new(), validate_probe: None }
        };
        let extra_allowed = bundle
            .as_ref()
            .map_or(&[][..], script_bundles::BundlePlan::allowed_extra_extensions);
        if let Err(error) = supported(input_plan.remaining, &template, extra_allowed) {
            if !archive_template.is_some_and(|template| template.allow_uncovered_resources) {
                return Err(error);
            }
            report["coverageDiagnostic"] = json!(limit(&error.to_string(), 1000));
        }
        candidate_files.extend(input_plan.additional_files);
        let lengths: BTreeMap<_, _> = if let Some(profile) = archive_template {
            report["stage"] = json!(match profile.probe_report_kind {
                ProbeReportKind::Movie => "swf-inspection",
                ProbeReportKind::Ain => "ain-inspection",
                ProbeReportKind::Archive => "archive-inspection",
            });
            let evidence =
                probe_archive_template(service, request, workspace, state, profile, &candidate_files, token)
                    .await?;
            if let Some(validate) = input_plan.validate_probe {
                validate(&evidence, &mut report)?;
            }
            match profile.probe_report_kind {
                ProbeReportKind::Movie => {
                    report["movieProbe"] = json!({
                        "inspected": evidence["inspectedMovies"],
                        "selected": evidence["selectedMovies"],
                        "textUnits": evidence["textUnits"],
                        "skipped": evidence["skippedMovieCount"],
                        "examples": evidence["skippedMovies"],
                    });
                    report["selectedBytes"] = evidence["selectedBytes"].clone();
                }
                ProbeReportKind::Ain => {
                    report["ainProbe"] = evidence["scripts"].clone();
                    report["selectedBytes"] = evidence["selectedBytes"].clone();
                }
                ProbeReportKind::Archive => {
                    if !evidence["indexFingerprints"]
                        .as_object()
                        .is_some_and(|indices| !indices.is_empty())
                    {
                        return Err(reject("封包模板未返回已检查索引的指纹"));
                    }
                    if !prepare_for_model {
                        report["archiveIndexFingerprints"] = evidence["indexFingerprints"].clone();
                    }
                    report["mediaOnlyArchives"] = evidence["mediaOnlyArchives"].clone();
                    report["archiveReadBytes"] = evidence["indexBytes"].clone();
                    report["archivedScripts"] = evidence["scriptCount"].clone();
                    if let Some(duplicates) = evidence.get("duplicateScripts") {
                        report["duplicateScripts"] = duplicates.clone();
                    }
                    report["selectedBytes"] = evidence["scriptBytes"].clone();
                }
            }
            let selected: Vec<String> = serde_json::from_value(evidence["probe"]["requiredFiles"].clone())
                .map_err(|_| {
                    reject(
                        evidence["diagnostic"]
                            .as_str()
                            .unwrap_or("封包与脚本布局不符合组合模板"),
                    )
                })?;
            selected
                .into_iter()
                .map(|relative| {
                    let length = paths
                        .get(&relative)
                        .ok_or_else(|| reject("模板返回了清单以外的资源"))?;
                    Ok((relative, *length))
                })
                .collect::<Result<_, EngineError>>()?
        } else {
            paths
                .iter()
                .filter(|(path, _)| patterns.iter().any(|pattern| glob_match(pattern, path)))
                .map(|(path, length)| (path.clone(), *length))
                .collect()
        };
        let archive_count = bundle
            .as_ref()
            .map_or(0, script_bundles::BundlePlan::archive_count);
        if lengths.is_empty()
            || lengths.len() > MAX_AUTOMATIC_TEMPLATE_RESOURCES
            || archive_count > MAX_AUTOMATIC_ARCHIVES
        {
            return Err(reject(
                "自动组合需要 1～1,024 个资源，且最多 16 个封包；当前资源数量超出范围。",
            ));
        }
        if let Some(other) = candidates(state).into_iter().find(|candidate| {
            candidate["format"] != format
                && matches!(
                    candidate["evidenceKind"].as_str(),
                    Some("script-signature" | "container-signature" | "format-signature" | "container-header")
                )
        }) {
            return Err(reject(format!(
                "另有未被模板覆盖的格式证据：{}；{}",
                other["format"], other["evidence"]
            )));
        }
        if !prepare_for_model
            && let Some(launch) = state.extra.get("launchInspection")
            && (launch["partial"] == true
                || ["localeProfiles", "launchScripts", "errorLogs"]
                    .iter()
                    .any(|field| launch[*field].as_array().is_some_and(|items| !items.is_empty())))
        {
            return Err(reject(
                "存在尚需解释的启动配置、启动脚本、错误日志或不完整启动检查；先交给模型核对。",
            ));
        }
        if !coverage_list(state, "pending").is_empty()
            || !coverage_list(state, "runtimeChecks").is_empty()
        {
            return Err(reject("已有覆盖或运行待办需要继续处理，未自动完成任务。"));
        }
        let resource_bytes = lengths
            .values()
            .try_fold(0_u64, |sum, length| sum.checked_add(*length))
            .ok_or_else(|| reject("完整资源超过输入预算。"))?;
        let selected_bytes = lengths
            .iter()
            .filter(|(path, _)| {
                bundle
                    .as_ref()
                    .is_some_and(|plan| !plan.is_packed_resource(path))
            })
            .map(|(_, length)| *length)
            .sum::<u64>();
        report["resourceBytes"] = json!(resource_bytes);
        report["looseScripts"] = json!(
            bundle
                .as_ref()
                .map_or(0, script_bundles::BundlePlan::loose_scripts)
        );
        if archive_template.is_none() {
            report["selectedBytes"] = json!(selected_bytes);
            report["archivedScripts"] = json!(0);
            report["mediaOnlyArchives"] = json!(0);
        }
        if selected_bytes > MAX_TEMPLATE_TOTAL_BYTES {
            return Err(reject("松散脚本合计超过自动组合的 256 MiB 脚本预算。"));
        }
        // Only bound loose text-script bundles by total file size; streaming archive templates
        // bound index, entry count, and selected script bytes instead of media payload size.
        if archive_template.is_none()
            && !has_bundle_archives
            && (resource_bytes > MAX_TEMPLATE_TOTAL_BYTES
                || lengths.values().any(|length| *length > MAX_TEMPLATE_TOTAL_BYTES))
        {
            return Err(reject(format!(
                "完整资源超过自动组合的 {} MiB 输入预算，未缩小为少量样本发布。",
                MAX_TEMPLATE_TOTAL_BYTES / (1024 * 1024)
            )));
        }
        let hashes = sample_hashes_async(&request.game_directory, &lengths, token).await?;
        report["stage"] = json!("stage");
        record(state, path, "automaticTemplate", report.clone()).await?;
        stage(&request.game_directory, workspace, state, &lengths, &hashes, token)?;
        if let Some(plan) = bundle.as_ref().filter(|plan| plan.has_archives()) {
            template = script_bundles::inspect_archives(script_bundles::ArchiveInspection {
                service,
                workspace,
                state,
                session_path: path,
                plan,
                template,
                selected_bytes,
                report: &mut report,
                token,
                progress,
            })
            .await?;
        }
        report["stage"] = json!("compose");
        record(state, path, "automaticTemplate", report.clone()).await?;
        EngineService::report(
            progress,
            "自动组合适配器",
            format!("资源符合 {} 的条件，正在连接现有组件。", template["id"]),
        );
        let mut composition = json!({"id":template["id"]});
        if loose_template {
            composition["resourcePatterns"] = json!(lengths.keys().collect::<Vec<_>>());
        }
        let composed = service
            .compose_template(workspace, state, &composition, token)
            .await?;
        if !state.text_coverage.is_object() {
            state.text_coverage = json!({});
        }
        let mut checks = coverage_list(state, "runtimeChecks");
        checks.push(RUNTIME_CHECK.into());
        if let Some(profile) = archive_template {
            checks.extend(
                profile
                    .extra_runtime_checks
                    .iter()
                    .map(|check| (*check).to_owned()),
            );
        }
        if let Some(duplicates) = report["duplicateScripts"].as_u64().filter(|count| *count > 0) {
            checks.push(format!(
                "各卷有 {duplicates} 份同路径脚本，需要确认游戏加载顺序。"
            ));
        }
        state.text_coverage["runtimeChecks"] = json!(checks);
        let arguments = &composed["testArguments"];
        if prepare_for_model {
            workflow::register(state, arguments.clone());
        }
        report["stage"] = json!("verification");
        record(state, path, "automaticTemplate", report.clone()).await?;
        EngineService::report(
            progress,
            "验证自动组合适配器",
            "正在检查原字节往返，先做少量中文试写，通过后再验收全量中文回填。",
        );
        let tested = service
            .test_adapter(request, workspace, state, arguments, token, progress)
            .await?;
        report["diagnostics"] = tested["diagnostics"].clone();
        report["resourceVerificationPassed"] = tested["passed"].clone();
        report["verificationStage"] = tested["stage"].clone();
        if prepare_for_model {
            workflow::observe(state, workspace, "test_adapter", arguments, &tested);
            if tested["passed"] == true {
                report["nextAction"] = json!(archive_template.unwrap().prepared_next_action);
            } else if state
                .verification
                .as_ref()
                .is_some_and(|result| result.original_roundtrip_passed)
            {
                report["originalRoundtripPassed"] = json!(true);
                report["nextAction"] = json!("沿用已通过原文往返的模板和资源范围，处理当前译文验收问题及游戏内显示。修改后宿主按已保存的配方重新验收");
            }
            return Ok(None);
        }
        if tested["passed"]!=true||tested["stage"]!="finish-ready"||tested["coveragePending"]==true{return Ok(None);}
        report["stage"]=json!("scope-recheck");record(state,path,"automaticTemplate",report.clone()).await?;
        let current=scan(&request.game_directory,token)?;
        let same_indices = if let Some(profile) = archive_template {
            probe_archive_template(service, request, workspace, state, profile, &candidate_files, token)
                .await?["indexFingerprints"] == report["archiveIndexFingerprints"]
        } else {
            true
        };
        if paths.keys().ne(current.keys()) || !same_indices {state.verified_package=None;state.verified_fingerprint=None;return Err(reject("自动组合期间游戏资源范围发生变化，需重新确认模板适用范围；未自动发布"));}
        report["stage"]=json!("publish");record(state,path,"automaticTemplate",report.clone()).await?;
        let summary=format!("已自动组合 {}，全部匹配资源已通过提取、原字节往返、少量中文试写及全量中文回填验收。支持范围仅为此模板选中的脚本文本；独立文字覆盖{}，不代表整款游戏文字已完整覆盖。",template["family"]["name"].as_str().unwrap_or(""),if state.text_coverage["samples"].as_array().is_none_or(Vec::is_empty){"尚未评估"}else{"仅核对已保留样本"});
        let published=service.finish_adapter(request,workspace,state,&json!({"summary":summary}),token).await?;
        let directory=PathBuf::from(text(&published,"packageDirectory")?);Ok(Some(PackageManifest::load(&directory)?.handle(&directory)?))
    }.await;
    match outcome {
        Ok(adapter) => {
            report["status"] = json!(if adapter.is_some() {
                "activated"
            } else {
                "incomplete"
            });
            record(state, path, "automaticTemplate", report).await?;
            Ok(adapter)
        }
        Err(error) => {
            report["status"] = json!(if cancellation.is_cancelled() {
                "cancelled"
            } else if matches!(error, EngineError::Cancelled) {
                "timed-out"
            } else {
                "incomplete"
            });
            let diagnostics = report["diagnostics"]
                .as_array_mut()
                .ok_or_else(|| reject("自动组合诊断无效。"))?;
            diagnostics.push(json!(if matches!(error,EngineError::Cancelled)&&!cancellation.is_cancelled(){"自动组合达到 5 分钟预算；保留现有文件与证据，未完成的步骤交给模型继续，不代表格式不受支持。".into()}else{limit(&error.to_string(),2000)}));
            if diagnostics.len() > MAX_DIAGNOSTICS_RETAINED {
                diagnostics.drain(..diagnostics.len() - MAX_DIAGNOSTICS_RETAINED);
            }
            record(state, path, "automaticTemplate", report).await?;
            if matches!(&error, EngineError::Isolation(_)) {
                Err(error)
            } else if cancellation.is_cancelled() {
                Err(EngineError::Cancelled)
            } else {
                Ok(None)
            }
        }
    }
}
