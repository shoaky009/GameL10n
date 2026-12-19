//! Prepares archive index evidence and bounded sample trials for automatic adaptation.

use super::{
    ARCHIVE_ERROR_PREVIEW_CHARS, ARCHIVE_INDEX_FOLLOWUPS, ARCHIVE_PREPARATIONS, Budget,
    MAX_AUTOMATIC_TRIALS_PER_PASS, extension, limit, preparation_skip, reject,
    samples::{checked_hash, try_cached_sample, try_component_sample},
    template_trials_disabled,
};
use crate::{
    CancellationToken, EngineError, EngineService,
    adaptation::{
        ARCHIVE_SAMPLE_HELPER_TIMEOUT_SECS, AdaptationRequest, COMPONENT_PROBE_TIMEOUT, Session,
        components, text,
    },
    adaptation_assets::ARCHIVE_TEMPLATES,
    discovery::{Inventory, resolve_relative},
    service::ADAPTERS_DIR,
};
use gamel10n_translation::files::hash_text;
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::Path};

pub(in crate::adaptation) async fn inspect_archives(
    service: &EngineService,
    request: &AdaptationRequest<'_>,
    inventory: &Inventory,
    workspace: &Path,
    state: &mut Session,
    cancellation: &CancellationToken,
) -> Result<(), EngineError> {
    let mut prepared = Vec::new();
    for preparation in ARCHIVE_PREPARATIONS {
        if let Some(report) =
            (preparation.inspect)(service, request, inventory, workspace, state, cancellation)
                .await?
        {
            prepared.push(report);
        }
    }
    let mut reports =
        inspect_archive_samples(service, request, inventory, workspace, state, cancellation)
            .await?;
    prepared.append(&mut reports);
    let reports = prepared;
    if reports.is_empty() {
        state.extra.remove("automaticArchiveTrials");
    } else {
        state
            .extra
            .insert("automaticArchiveTrials".into(), json!(reports));
    }
    Ok(())
}

fn archive_index_source_identity(
    path: &Path,
    inspection: &crate::adaptation_assets::ArchiveIndexInspection,
) -> Result<String, EngineError> {
    let metadata = path.metadata()?;
    // An index report is a diagnostic clue. File identity avoids reading an entire archive on resume.
    Ok(hash_text(
        &json!([
            path,
            metadata.len(),
            metadata.modified()?,
            crate::adaptation_context::DISCOVERY_REVISION,
            components::archive_index_version(inspection)?
        ])
        .to_string(),
    ))
}

fn archive_trial_disabled(service: &EngineService, format: &str) -> bool {
    if crate::vntextpatch::FORMATS.contains(&format) {
        return service
            .disabled_families
            .contains(&crate::vntextpatch::adapter_id(format));
    }
    template_trials_disabled(service, |template| template.format == format)
}

pub(super) async fn inspect_archive_samples(
    service: &EngineService,
    request: &AdaptationRequest<'_>,
    inventory: &Inventory,
    workspace: &Path,
    state: &mut Session,
    cancellation: &CancellationToken,
) -> Result<Vec<Value>, EngineError> {
    let first_preparation = state.total_turns == 0 && state.pending_calls.is_empty();
    let mut saved_followups = Vec::new();
    let mut reports =
        if let Some(Value::Array(mut saved)) = state.extra.remove("automaticArchiveTrials") {
            saved.retain(|report| {
                if report["format"]
                    .as_str()
                    .is_some_and(|format| archive_trial_disabled(service, format))
                {
                    return false;
                }
                if ARCHIVE_PREPARATIONS
                    .iter()
                    .any(|preparation| report["format"] == preparation.format)
                {
                    return false;
                }
                if report["followup"] == true {
                    saved_followups.push(report.clone());
                    return false;
                }
                if report.get("inspectionComponent").is_none() {
                    return !first_preparation;
                }
                let Some(archive) = report["archive"].as_str() else {
                    return false;
                };
                let Some(inspection) = report["format"]
                    .as_str()
                    .and_then(crate::adaptation_assets::archive_index_inspection)
                else {
                    return false;
                };
                if request.inputs.excludes(archive) {
                    return false;
                }
                request
                    .inputs
                    .file(&request.game_directory, archive)
                    .and_then(|path| archive_index_source_identity(&path, inspection))
                    .is_ok_and(|identity| report["indexSourceIdentity"] == identity)
            });
            saved
        } else {
            Vec::new()
        };
    let mut existing_index_counts = BTreeMap::<String, usize>::new();
    for report in &reports {
        if let Some(format) = report["format"].as_str()
            && crate::adaptation_assets::archive_index_inspection(format).is_some()
            && report.get("indexInspection").is_some()
        {
            *existing_index_counts.entry(format.to_owned()).or_insert(0) += 1;
        }
    }
    let mut non_index_count = 0usize;
    let archives: Vec<_> =
        crate::adaptation_context::archive_samples(&state.record.extra["builtinDiscovery"])
            .into_iter()
            .map(|sample| (sample.format, sample.archive, sample.index))
            .filter(|(format, archive, _)| {
                let inspection = crate::adaptation_assets::archive_index_inspection(format);
                (first_preparation || inspection.is_some())
                    && !reports.iter().any(|report| {
                        inspection.is_some()
                            && report["format"] == *format
                            && report["archive"] == *archive
                            && report.get("indexInspection").is_some()
                    })
            })
            .filter(|(format, archive, index)| {
                let code = if archive_trial_disabled(service, format) {
                    "family-disabled"
                } else if request.inputs.excludes(archive)
                    || index.is_some_and(|path| request.inputs.excludes(path))
                {
                    "resource-excluded"
                } else {
                    return true;
                };
                state.preparation_skips.push(preparation_skip(
                    "archive-trial",
                    code,
                    json!({"format":format,"archive":archive,"index":index}),
                ));
                false
            })
            .filter(|(format, _, _)| {
                if let Some(inspection) = crate::adaptation_assets::archive_index_inspection(format) {
                    let count = existing_index_counts
                        .entry(inspection.format.to_owned())
                        .or_insert(0);
                    if *count >= inspection.max_archives {
                        return false;
                    }
                    *count += 1;
                    true
                } else {
                    if non_index_count >= MAX_AUTOMATIC_TRIALS_PER_PASS {
                        return false;
                    }
                    non_index_count += 1;
                    true
                }
            })
            .map(|(format, archive, index)| {
                (
                    format.to_owned(),
                    archive.to_owned(),
                    index.map(str::to_owned),
                )
            })
            .collect();
    if !archives.is_empty() {
        let budget = Budget::new(cancellation, COMPONENT_PROBE_TIMEOUT);
        let token = &budget.token;
        for (format, archive, index) in archives {
        let format = format.as_str();
        let sample_spec = crate::adaptation_assets::archive_sample_spec(format);
        let result = async {
            let paths = std::iter::once(("archive", archive.as_str()))
                .chain(index.as_deref().map(|index| ("index", index)))
                .map(|(role, path)| Ok((role.to_owned(), request.inputs.file(&request.game_directory, path)?)))
                .collect::<Result<BTreeMap<_, _>, EngineError>>()?;
            let _inputs = crate::source::lock_inputs(&paths, token)?;
            if let Some(inspection) = crate::adaptation_assets::archive_index_inspection(format) {
                let identity = archive_index_source_identity(&paths["archive"], inspection)?;
                let evidence = components::inspect_archive_index(service, inspection, &paths["archive"], token).await?;
                if archive_index_source_identity(&paths["archive"], inspection)? != identity {
                    return Err(reject("索引检查期间输入发生变化，结果未保存。"));
                }
                return Ok(json!({
                    "status":if evidence["success"] == true {"index-inspected"} else {"index-unavailable"},
                    "indexInspection":evidence,
                    "inspectionComponent":inspection.component,
                    "indexSourceIdentity":identity,
                    "scope":"仅记录封包索引结构。成员内容、过滤器、脚本解析和运行兼容性仍待验证。"
                }));
            }
            let mut executables = if sample_spec.scan_sibling_executables {
                let parent = Path::new(&archive).parent();
                inventory
                    .files
                    .iter()
                    .filter(|file| {
                        file.length <= 16 << 20
                            && Path::new(&file.path).parent() == parent
                            && extension(&file.path) == "exe"
                            && !request.inputs.excludes(&file.path)
                    })
                    .take(9)
                    .filter_map(|file| {
                        let path = request.inputs.file(&request.game_directory, &file.path).ok()?;
                        Some((file.path.clone(), path))
                    })
                    .collect::<BTreeMap<_, _>>()
            } else {
                BTreeMap::new()
            };
            let _executables = match crate::source::lock_inputs(&executables, token) {
                Ok(handles) => handles,
                Err(error @ EngineError::Cancelled) => return Err(error),
                Err(_) => {
                    executables.clear();
                    Vec::new()
                }
            };
            let reference = service.adaptation_reference(workspace, state)?;
            let library = service.reference_library(&reference)?;
            let scratch = tempfile::Builder::new().prefix("archive-samples-").tempdir()?;
            let mut report = service.helper(
                &json!({"operation":"archive_samples","format":format,"archive":paths["archive"],
                    "index":paths.get("index"),"executables":executables,"directory":scratch.path(),"library":library,
                    "adapters":service.asset_root.join(ADAPTERS_DIR),
                    "timeoutSeconds":ARCHIVE_SAMPLE_HELPER_TIMEOUT_SECS}),
                token,
            ).await?;
            let samples: Vec<Value> = serde_json::from_value(
                report.as_object_mut().and_then(|report| report.remove("samples")).unwrap_or(json!([])),
            )?;
            let template = ARCHIVE_TEMPLATES.iter().find(|template| template.format == format);
            let mut trials = Vec::new();
            for sample in samples {
                let member = text(&sample, "member")?;
                let source = resolve_relative(scratch.path(), text(&sample, "path")?)?;
                let (files, paths) = if let Some(files) = sample.get("files") {
                    let files: Vec<String> = serde_json::from_value(files.clone())?;
                    let paths = files.iter().map(|file| Ok((file.clone(), resolve_relative(&source, file)?)))
                        .collect::<Result<BTreeMap<_, _>, EngineError>>()?;
                    (files, paths)
                } else {
                    let name = sample_spec.fallback_sample_name.to_owned();
                    (vec![name.clone()], BTreeMap::from([(name, source)]))
                };
                let mut hashes = BTreeMap::new();
                let mut size = 0;
                for (file, path) in &paths {
                    let length = path.metadata()?.len();
                    size += length;
                    hashes.insert(file, (length, checked_hash(path, length, token)?));
                }
                let sample_fingerprint = if sample.get("files").is_some() {
                    json!(hashes)
                } else {
                    json!(hashes[&files[0]].1)
                };
                let identity = hash_text(&json!([archive, member, sample_fingerprint]).to_string());
                let directory = format!("work/archive-samples/{identity}");
                for (file, path) in &paths {
                    let target = resolve_relative(workspace, &format!("{directory}/{file}"))?;
                    if !target.is_file() {
                        let parent = target.parent().ok_or_else(|| reject("封包样本路径无效"))?;
                        fs::create_dir_all(parent)?;
                        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
                        std::io::copy(&mut fs::File::open(path)?, &mut temporary)?;
                        match temporary.persist_noclobber(&target) {
                            Ok(_) => {}
                            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {}
                            Err(error) => return Err(error.error.into()),
                        }
                    }
                    let (length, hash) = &hashes[file];
                    if &checked_hash(&target, *length, token)? != hash {
                        return Err(reject("封包样本副本发生变化"));
                    }
                }
                let relative = format!("{directory}/{}", files.first().ok_or_else(|| reject("封包未返回样本"))?);
                let component = sample_spec
                    .sample_component
                    .or_else(|| template.and_then(|template| template.sample_component));
                let outcome = if let Some(component) = component {
                    try_component_sample(service, workspace, state, component, &relative, (true, true), token).await?
                } else {
                    try_cached_sample(service, workspace, state, format, &directory, &files, token).await?
                };
                let has_text = outcome["parseStatus"] == "passed"
                    && outcome["unitCount"].as_u64().is_some_and(|count| count > 0);
                trials.push(json!({"member":member,"sample":relative,"bytes":size,
                    "files":files.iter().skip(1).map(|file|format!("{directory}/{file}")).collect::<Vec<_>>(),
                    "parseStatus":outcome["parseStatus"],"roundtripStatus":outcome["roundtripStatus"],
                    "translationStatus":outcome["translationStatus"],"unitCount":outcome["unitCount"],
                    "errorType":outcome["diagnostic"]["errorType"],"error":outcome["error"].as_str().map(|error|limit(error,ARCHIVE_ERROR_PREVIEW_CHARS)),
                }));
                if has_text {
                    if outcome["roundtripStatus"] == "passed"
                        && outcome["diagnostic"]["errorType"] == "UnicodeEncodeError"
                    {
                        report["nextAction"] = json!("索引、脚本提取和原字节往返已通过。复用已有解析组件实现适配器入口，定向确认译文编码与游戏端解码、字体。");
                    }
                    break;
                }
            }
            report["trials"] = json!(trials);
            let sample_passed = crate::adaptation_context::archive_sample_passed(&report);
            if let Some(next_action) =
                crate::adaptation_assets::archive_sample_next_action(format, &report, sample_passed)
            {
                report["nextAction"] = json!(next_action);
            }
            if let Some(template) = template
                && sample_passed
                && !service.disabled_families.contains(&format!("template.{}", template.id))
            {
                report["templateId"] = json!(template.id);
                report["nextAction"] = json!(format!(
                    "复用 {} 的封包和脚本实现。已有自动组合结果时沿用其验收进度，继续确认译文编码和游戏显示",
                    template.name
                ));
            }
            Ok::<_, EngineError>(report)
        }.await;
        let mut report = match result {
            Ok(report) => report,
            Err(EngineError::Cancelled) if cancellation.is_cancelled() => {
                return Err(EngineError::Cancelled);
            }
            Err(EngineError::Isolation(error)) => return Err(EngineError::Isolation(error)),
            Err(EngineError::Cancelled | EngineError::Timeout) => json!({"status":"timed-out"}),
            Err(error) => {
                json!({"status":"unavailable","error":limit(&error.to_string(),ARCHIVE_ERROR_PREVIEW_CHARS)})
            }
        };
        report["format"] = json!(format);
        report["archive"] = json!(archive);
        report["runtimeStatus"] = json!("not-tested");
        if let Some(inspection) = crate::adaptation_assets::archive_index_inspection(format) {
            report["inspectionComponent"] = json!(inspection.component);
        }
        if let Some(index) = index {
            report["index"] = json!(index);
        }
        reports.push(report);
        if token.is_cancelled() {
            break;
        }
        }
    }
    for followup in ARCHIVE_INDEX_FOLLOWUPS {
        if reports
            .iter()
            .any(|report| report["format"] == followup.format)
            && !archive_trial_disabled(service, followup.format)
        {
            (followup.inspect)(
                service,
                request,
                inventory,
                &mut reports,
                &saved_followups,
                cancellation,
            )
            .await?;
        }
    }
    Ok(reports)
}
