//! Runs built-in sample checks and archive components and composes adapter templates.

use super::{
    MAX_TRIAL_FILES, MAX_TRIAL_SAMPLE_BYTES, ReleaseFile, Session, automatic, boolean, components,
    copy::copy_unmodified,
    file_error, resources, strings, text,
    workspace::{register_python, register_release, write_unmodified},
};
use crate::{
    CancellationToken, EngineError, EngineService,
    discovery::resolve_relative,
    protocol::{AdapterRequest, OP_BUILD, OP_EXTRACT},
    service::{ADAPTERS_DIR, hashes},
};
use gamel10n_translation::files::write_json;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    time::Instant,
};

impl EngineService {
    pub(super) async fn try_builtin_sample(
        &self,
        workspace: &Path,
        state: &mut Session,
        args: &Value,
        cancellation: &CancellationToken,
    ) -> Result<Value, EngineError> {
        let requested = text(args, "format")?;
        if components::sample_source(requested)?.is_some() {
            return automatic::component_trials(self, workspace, state, args, cancellation).await;
        }
        let format = crate::vntextpatch::FORMATS
            .iter()
            .copied()
            .find(|format| format.eq_ignore_ascii_case(requested))
            .ok_or_else(|| EngineError::Protocol("未找到该格式的内置解析器。".into()))?;
        let directory = text(args, "directory")?.replace('\\', "/");
        if !matches!(directory.split('/').next(), Some("resources" | "work")) {
            return Err(EngineError::Protocol(
                "试提取目录只能是 resources、work 或它们的子目录。".into(),
            ));
        }

        let files: Vec<_> = strings(args, "files")?
            .into_iter()
            .map(|file| file.replace('\\', "/"))
            .collect();
        let mut source_input = None;
        let check_roundtrip = boolean(args, "checkRoundtrip", true)?;
        let check_translation = boolean(args, "checkTranslation", true)?;
        let mut result = json!({
            "format": format,
            "status": "rejected",
            "stage": "inputs",
            "parseStatus": "not-run",
            "roundtripStatus": if check_roundtrip { "not-run" } else { "skipped" },
            "translationStatus": if check_translation { "not-run" } else { "skipped" },
            "unitCount": 0, "samples": [], "warnings": [], "sourceHashes": {},
            "error": null, "diagnostic": null, "runtimeStatus": "not-tested",
        });
        let mut source_hashes = BTreeMap::new();
        let sample_started = Instant::now();
        let mut sample_bytes = 0_u64;
        let outcome = async {
            if files.is_empty() {
                return Err(EngineError::Rejected(
                    "请明确选择要试提取的样本文件。".into(),
                ));
            }
            if files.len() > MAX_TRIAL_FILES {
                result["status"] = json!("limit-exceeded");
                return Err(EngineError::Rejected(format!(
                    "单次试提取最多 {MAX_TRIAL_FILES} 个完整资源；这不是引擎不受支持的结论。"
                )));
            }
            let selected: BTreeSet<_> = files.iter().map(|file| file.to_lowercase()).collect();
            if selected.len() != files.len() {
                return Err(EngineError::Rejected("样本文件列表包含重复路径。".into()));
            }
            for file in &files {
                if cancellation.is_cancelled() {
                    return Err(EngineError::Cancelled);
                }
                let path = resources::file(workspace, state, &format!("{directory}/{file}"))?;
                sample_bytes = sample_bytes.saturating_add(path.metadata()?.len());
                if sample_bytes > MAX_TRIAL_SAMPLE_BYTES {
                    result["status"] = json!("limit-exceeded");
                    return Err(EngineError::Rejected(format!(
                        "所选样本合计超过单次 {} MiB；这不是引擎不受支持的结论。",
                        MAX_TRIAL_SAMPLE_BYTES / (1024 * 1024)
                    )));
                }
            }
            let source = source_input
                .insert(resources::source(
                    workspace,
                    state,
                    &directory,
                    &files,
                    cancellation,
                )?)
                .directory();
            require_builtin_companions(format, source, &files)?;
            source_hashes = hashes(source, &files)?;
            result["sourceHashes"] = json!(source_hashes);
            result["status"] = json!("failed");
            result["stage"] = json!("parse");
            result["parseStatus"] = json!("failed");
            let mut extract = AdapterRequest::new(OP_EXTRACT, source);
            extract.resource_files = Some(files.clone());
            let extraction =
                automatic::trial_response(self, extract, format, &mut result, cancellation)
                    .await?
                    .extraction
                    .ok_or_else(|| EngineError::Protocol("内置解析器未返回提取结果。".into()))?;
            let units = automatic::record_trial_extraction(extraction, &selected, &mut result)?;

            if check_roundtrip {
                result["stage"] = json!("original-roundtrip");
                result["roundtripStatus"] = json!("failed");
                let temporary = tempfile::tempdir()?;
                let mut build = AdapterRequest::new(OP_BUILD, source);
                build.resource_files = Some(files.clone());
                build.output_directory = Some(temporary.path().into());
                build.translations = Some(BTreeMap::new().into());
                let build =
                    automatic::trial_response(self, build, format, &mut result, cancellation)
                        .await?
                        .build
                        .ok_or_else(|| {
                            EngineError::Protocol("内置解析器未返回原文回填结果。".into())
                        })?;
                automatic::verify_original_sample(
                    temporary.path(),
                    &build,
                    &selected,
                    &files,
                    &source_hashes,
                )?;
                result["roundtripStatus"] = json!("passed");
            }
            if check_translation && !units.is_empty() {
                automatic::check_translation(
                    self,
                    source,
                    format,
                    &files,
                    &units,
                    &mut result,
                    cancellation,
                )
                .await?;
            }
            result["status"] = json!(if units.is_empty() {
                "no-text"
            } else {
                "passed"
            });
            result["stage"] = json!("complete");
            Ok::<_, EngineError>(())
        }
        .await;
        if matches!(outcome, Err(EngineError::Cancelled)) {
            state
                .sample_checks
                .record(sample_started, files.len(), sample_bytes, false);
            return Err(EngineError::Cancelled);
        }
        if let Err(error) = outcome {
            result["error"] = json!(error.to_string());
        }
        if let Some(source) = &source_input
            && !source_hashes.is_empty()
            && hashes(source.directory(), &files).ok().as_ref() != Some(&source_hashes)
        {
            result["status"] = json!("failed");
            result["stage"] = json!("input-integrity");
            result["parseStatus"] = json!("inconclusive");
            result["roundtripStatus"] = json!("inconclusive");
            result["translationStatus"] = json!("inconclusive");
            result["error"] = json!("试提取期间源样本发生变化，结果不能作为验证依据。");
        }
        automatic::remember_trial(state, &directory, &files, &result);
        state
            .sample_checks
            .record(sample_started, files.len(), sample_bytes, false);
        Ok(result)
    }

    pub(super) async fn inspect_component(
        &self,
        args: &Value,
        cancellation: &CancellationToken,
    ) -> Result<Value, EngineError> {
        components::inspect(self, args, cancellation)
    }

    pub(super) async fn run_component(
        &self,
        workspace: &Path,
        state: &Session,
        args: &Value,
        cancellation: &CancellationToken,
    ) -> Result<Value, EngineError> {
        let component = text(args, "id")?;
        let spec = crate::adaptation_assets::archive_component_spec(component)
            .ok_or_else(|| EngineError::Protocol("未知封包组件。".into()))?;
        let operation = text(args, "operation")?;
        if !spec.operations.contains(&operation) {
            return Err(EngineError::Protocol("不支持的封包组件操作。".into()));
        }
        if let Some((required, message)) = spec.required_filter
            && args["filter"].as_str() != Some(required)
        {
            return Err(EngineError::Rejected(message.into()));
        }
        let archive = text(args, "archive")?.replace('\\', "/");
        if !archive.starts_with("resources/") && !archive.starts_with("work/") {
            return Err(EngineError::Protocol("组件输入必须是已暂存资源。".into()));
        }
        let archive_path = resources::file(workspace, state, &archive)?;
        let mut component_inputs = BTreeMap::from([(archive, archive_path.clone())]);
        if let Some(maximum) = spec.max_input_bytes
            && archive_path.metadata()?.len() > maximum
        {
            return Err(EngineError::Rejected("封包超过组件输入大小限制。".into()));
        }
        let output_relative = text(args, "output")?.replace('\\', "/");
        if !output_relative.starts_with("work/") {
            return Err(EngineError::Protocol(
                "组件输出必须是 work/ 下的新目录。".into(),
            ));
        }
        let output = resolve_relative(workspace, &output_relative)?;
        if output.exists() {
            return Err(EngineError::Rejected(
                "组件输出目录已存在，请读取已有 manifest.json 或选择新的目录。".into(),
            ));
        }
        if archive_path.starts_with(&output) {
            return Err(EngineError::Protocol("组件输入和输出目录不能重叠。".into()));
        }
        let mut payload = args.clone();
        payload["protocolVersion"] = json!(1);
        payload["component"] = json!(component);
        payload["archive"] = json!(archive_path);
        payload["responseFile"] = json!(output.join("manifest.json"));
        payload["outputDirectory"] = json!(output.join("files"));
        payload["outputFile"] = json!(
            output.join("rebuilt").join(
                archive_path
                    .file_name()
                    .ok_or_else(|| EngineError::Protocol("封包文件名无效。".into()))?
            )
        );
        payload["verifyContents"] = json!(boolean(args, "verifyContents", false)?);
        let mut seen_extra_args = std::collections::BTreeSet::new();
        for declared in crate::adaptation_assets::declared_component_extra_args() {
            if !seen_extra_args.insert(declared.arg) || args.get(declared.arg).is_none() {
                continue;
            }
            let Some(allowed) = spec
                .extra_inputs
                .iter()
                .find(|entry| entry.arg == declared.arg)
            else {
                return Err(EngineError::Protocol(declared.wrong_component_error.into()));
            };
            let relative = text(args, allowed.arg)?.replace('\\', "/");
            let scope_ok = (allowed.allow_resources && relative.starts_with("resources/"))
                || (allowed.allow_work && relative.starts_with("work/"));
            let extension_ok = allowed.extension.is_none_or(|expected| {
                Path::new(&relative)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case(expected))
            });
            if !scope_ok || !extension_ok {
                return Err(EngineError::Protocol(allowed.scope_error.into()));
            }
            let path = resources::file(workspace, state, &relative)?;
            if let Some(message) = allowed.non_overlap_error
                && path.starts_with(&output)
            {
                return Err(EngineError::Protocol(message.into()));
            }
            payload[allowed.arg] = json!(path);
            component_inputs.insert(relative, path);
        }
        if let Some(replacements) = payload
            .get_mut("replacements")
            .and_then(Value::as_object_mut)
        {
            if operation != "rebuild" || replacements.len() > 128 {
                return Err(EngineError::Protocol(
                    "replacements 仅用于 rebuild，最多 128 项。".into(),
                ));
            }
            for (_, value) in replacements.iter_mut() {
                let relative = value
                    .as_str()
                    .ok_or_else(|| EngineError::Protocol("替换文件路径无效。".into()))?;
                if !relative.starts_with("work/") {
                    return Err(EngineError::Protocol("替换文件必须位于 work/。".into()));
                }
                let path = resolve_relative(workspace, relative)?;
                if !path.is_file() || path.starts_with(&output) {
                    return Err(EngineError::Rejected(
                        "替换文件不存在或与输出目录重叠。".into(),
                    ));
                }
                *value = json!(path);
            }
        }
        let _input_handles = crate::source::lock_inputs(&component_inputs, cancellation)?;
        let reference = self.adaptation_reference(workspace, state)?;
        let library = self.reference_library(&reference)?;
        let mut response=self.helper(&json!({"operation":"archive_component","request":payload,"adapters":self.asset_root.join(ADAPTERS_DIR),"library":library}),cancellation).await?;
        response["status"] = json!(if response["success"] == true {
            "passed"
        } else {
            "failed"
        });
        response["version"] = json!(spec.version);
        response["revision"] = reference["revision"].clone();
        response["manifest"] = json!(format!("{output_relative}/manifest.json"));
        response["runtimeStatus"] = json!("not-tested");
        if response["success"] == true && operation == "extract" {
            response["extractedDirectory"] = json!(format!("{output_relative}/files"));
            for &(field, file_name) in spec.output_path_fields {
                if response[field] == file_name {
                    response[field] = json!(format!("{output_relative}/{file_name}"));
                }
            }
        }
        if response["success"] == true && operation == "rebuild" {
            response["rebuiltArchive"] = json!(format!(
                "{output_relative}/rebuilt/{}",
                archive_path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
            ));
        }
        Ok(response)
    }

    pub(super) async fn compose_template(
        &self,
        workspace: &Path,
        state: &mut Session,
        args: &Value,
        cancellation: &CancellationToken,
    ) -> Result<Value, EngineError> {
        let id = text(args, "id")?;
        let template = crate::adaptation_assets::template_catalog()
            .into_iter()
            .find(|template| template["id"] == id)
            .ok_or_else(|| EngineError::Protocol("未知组合模板。".into()))?;
        let composition = crate::adaptation_assets::template_composition(id)
            .ok_or_else(|| EngineError::Protocol("未知组合模板。".into()))?;
        if let Some((required, message)) = composition.required_filter
            && args.get("filter").and_then(Value::as_str) != Some(required)
        {
            return Err(EngineError::Rejected(message.into()));
        }
        let module = composition.module;
        let main_args = if composition.pass_template_id_to_main {
            format!("{id:?}")
        } else {
            String::new()
        };
        let entry =
            format!("import sys\nfrom tools.{module} import main\nsys.exit(main({main_args}))\n");
        let refresh = args["refreshRuntime"] == true;
        if refresh
            && (!state.objective.eq_ignore_ascii_case("repair")
                || state
                    .extra
                    .get("automaticTemplate")
                    .and_then(|v| v["templateId"].as_str())
                    != Some(id)
                || fs::read(workspace.join("src/adapter.py"))? != entry.as_bytes())
        {
            return Err(EngineError::Rejected(
                "更新共享组件需要同一组合模板的修复任务和原有模板入口。".into(),
            ));
        }
        self.bind_reference(
            workspace,
            state,
            None,
            composition.bind_vntextpatch_reference,
            cancellation,
        )?;
        let patterns = args
            .get("resourcePatterns")
            .cloned()
            .unwrap_or_else(|| template["resourcePatterns"].clone());
        if composition.writes_template_config {
            let config = json!({"schemaVersion":1,"templateId":id,"templateVersion":1,"format":template["format"],"archiveComponent":template["archiveComponent"],"filter":args.get("filter"),"scriptExtensions":template["scriptExtensions"],"resourcePatterns":patterns});
            write_json(&workspace.join("src/tools/adapter-template.json"), &config)
                .map_err(file_error)?;
            register_release(
                state,
                ReleaseFile {
                    path: "tools/adapter-template.json".into(),
                    role: "runtime".into(),
                    purpose: "固定资源、容器与脚本组合模板。".into(),
                },
            )?;
        }
        for relative in composition.component_files {
            let source = self.asset_root.join(ADAPTERS_DIR).join(relative);
            // Published templates import their components as siblings under tools/.
            let file = relative.rsplit_once('/').map_or(relative, |(_, name)| name);
            let target = workspace.join("src/tools").join(file);
            if refresh && target.is_file() && fs::read(&source)? != fs::read(&target)? {
                let hash = gamel10n_translation::files::hash_file(&target).map_err(file_error)?;
                let previous = workspace
                    .join("work/previous-template-runtime")
                    .join(hash)
                    .join(file);
                copy_unmodified(&target, &previous)?;
                fs::copy(&source, &target)?;
            } else {
                copy_unmodified(&source, &target)?;
            }
            register_release(
                state,
                ReleaseFile {
                    path: format!("tools/{file}"),
                    role: "runtime".into(),
                    purpose: "固定组合模板实现与封包处理。".into(),
                },
            )?;
        }
        if !composition.optional_components.is_empty() {
            components::copy_available(self, workspace, state, composition.optional_components)?;
        }
        if composition.embedded_script_template {
            write_unmodified(
                &workspace.join("src/tools/script_template.py"),
                include_str!("../../python/script_template.py"),
            )?;
            register_release(
                state,
                ReleaseFile {
                    path: "tools/script_template.py".into(),
                    role: "runtime".into(),
                    purpose: "复用原生解析器的完整资源组合模板。".into(),
                },
            )?;
        }
        write_unmodified(&workspace.join("src/adapter.py"), &entry)?;
        register_python(state, "src/adapter.py")?;
        state.resource_patterns = serde_json::from_value(patterns)?;
        if !refresh || state.recognition.is_none() {
            state.recognition = serde_json::from_value(template["recognition"].clone())?;
        }
        let limitations = composition.limitations;
        let files = components::visible_release_files(&state.release_files);
        Ok(json!({
            "success":true,"template":template,
            "files":files.clone().map(|file|format!("src/{}",file.path)).collect::<Vec<_>>(),
            "releaseFiles":files.collect::<Vec<_>>(),
            "testArguments":{"kind":"template","key":id,"name":template["family"]["name"],"resourcePatterns":state.resource_patterns},
            "limitations":limitations,"nextAction":"暂存与规则匹配的真实资源，用返回的 testArguments 调用完整 test_adapter"
        }))
    }
}

pub(super) fn describe_engine_components(args: &Value) -> Result<Value, EngineError> {
    let mut components = crate::adaptation_assets::engine_components();
    if args.get("id").is_some() {
        let id = text(args, "id")?;
        components.retain(|component| component["id"] == id);
        if components.is_empty() {
            return Err(EngineError::Rejected(format!("未知引擎组件：{id}")));
        }
    }
    const BYTES_PER_MIB: u64 = 1024 * 1024;
    Ok(json!({
        "components":components,
        "dependencies":["Shared Python 3.14.10","Installed shared GalTransl library; standard library only, no pip or runtime downloads."],
        "limits":{
            "xp3ArchiveMiB":crate::adaptation_assets::MAX_XP3_ARCHIVE_BYTES / BYTES_PER_MIB,
            "indexedArchiveIndexMiB":crate::adaptation_assets::MAX_ARCHIVE_MANIFEST_BYTES / BYTES_PER_MIB,
            "selectedMemberMiB":MAX_TRIAL_SAMPLE_BYTES / BYTES_PER_MIB,
            "selectedTotalMiB":crate::adaptation_assets::MAX_TEMPLATE_TOTAL_BYTES / BYTES_PER_MIB,
            "entries":crate::adaptation_assets::MAX_ARCHIVE_ENTRIES,
            "memberNamesMiB":crate::adaptation_assets::MAX_MEMBER_NAMES_BYTES / BYTES_PER_MIB,
        },
        "input":"run_engine_component: id, operation, archive (resources/ or work/), output (new work/ directory). Optional members or lowercase extensions select extraction. Rebuild replacements map exact member names to work/ files. XP3 requires filter=none. Encrypted KIF uses a staged keyExecutable. Whale DAT v2 accepts gameTitle for scripts and filenameManifest under work/ for assets.",
        "output":"Bounded summary plus work/<output>/manifest.json with resolved member names and lengths. Inspection reads the index, plus a few member prefixes when verifying an encrypted KIF filename key. Unread member SHA256 is null. verifyContents=true hashes members within the component's limits. readBytes records actual source reads. Extract writes files/. Supported rebuilds write rebuilt/<original filename> and verify member contents.",
        "usage":"Stage a real archive, then call the component directly; no Python wrapper or model-generated parser is needed. Use try_builtin_adapter on extracted scripts. Component success is structural evidence, not runtime or adapter acceptance."
    }))
}

fn require_builtin_companions(
    format: &str,
    source: &Path,
    files: &[String],
) -> Result<(), EngineError> {
    let catalog = crate::adaptation_context::builtin_catalog();
    let Some(definition) = catalog
        .iter()
        .find(|definition| definition["format"] == format)
    else {
        return Ok(());
    };
    let extensions = definition["extensions"]
        .as_array()
        .ok_or_else(|| EngineError::Protocol("内置格式定义无效。".into()))?;
    let companions = definition["companions"]
        .as_array()
        .ok_or_else(|| EngineError::Protocol("内置伴随文件定义无效。".into()))?;
    for file in files {
        let extension = Path::new(file)
            .extension()
            .and_then(|extension| extension.to_str())
            .map(|extension| format!(".{extension}"))
            .unwrap_or_default();
        if !extensions.iter().any(|candidate| {
            candidate
                .as_str()
                .is_some_and(|candidate| candidate.eq_ignore_ascii_case(&extension))
        }) {
            continue;
        }
        let required = match crate::adaptation_assets::companion_requirement(
            format,
            &resolve_relative(source, file)?,
        )? {
            crate::adaptation_assets::CompanionRequirement::Skip => continue,
            crate::adaptation_assets::CompanionRequirement::Required => true,
            crate::adaptation_assets::CompanionRequirement::Optional => false,
        };
        for name in companions.iter().filter_map(Value::as_str) {
            let relative = Path::new(file)
                .parent()
                .unwrap_or_else(|| Path::new(""))
                .join(name)
                .to_string_lossy()
                .replace('\\', "/");
            let present = resolve_relative(source, &relative)?.is_file();
            if required && !present {
                return Err(EngineError::Rejected(format!(
                    "{file} 缺少同目录必需伴随文件 {relative}。"
                )));
            }
            if present
                && !files
                    .iter()
                    .any(|selected| selected.eq_ignore_ascii_case(&relative))
            {
                return Err(EngineError::Rejected(format!(
                    "解析 {file} 会读取伴随文件 {relative}；请将它一并加入 files，确保样本范围和大小可核验。"
                )));
            }
        }
    }
    Ok(())
}
