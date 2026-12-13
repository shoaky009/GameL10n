//! Runs parser and component samples and checks extraction, rebuilds and cached results.

use super::{
    AUTOMATIC_PHASE_BUDGET, Budget, ComponentSample, MAX_RETAINED_TRIALS, cancelled, limit, reject,
    sample_files,
};
use crate::adaptation::{
    MAX_TRIAL_FILES, MAX_TRIAL_SAMPLE_BYTES, Session, boolean, components, first_chars, resources,
    strings, text,
};
use crate::{
    CancellationToken, EngineError, EngineService,
    discovery::{ADAPTER_ENTRY_PATH, Inventory, resolve_relative},
    protocol::{AdapterRequest, OP_BUILD, OP_EXTRACT, RESPONSE_FILE_KEY},
    service::hashes,
};
use gamel10n_translation::{TranslationUnit, files::hash_text};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

const SAMPLE_HASH_BUFFER_BYTES: usize = 128 * 1024;

pub(super) fn checked_hash(
    path: &Path,
    expected: u64,
    token: &CancellationToken,
) -> Result<String, EngineError> {
    cancelled(token)?;
    let mut input = fs::File::open(path)?;
    if input.metadata()?.len() != expected {
        return Err(reject("自动试用样本大小发生变化。"));
    }
    let mut digest = Sha256::new();
    let mut buffer = vec![0_u8; SAMPLE_HASH_BUFFER_BYTES];
    let mut total = 0_u64;
    loop {
        cancelled(token)?;
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        total += count as u64;
        if total > expected {
            return Err(reject("自动试用样本超出预算。"));
        }
        digest.update(&buffer[..count]);
    }
    if total != expected {
        return Err(reject("自动试用样本被截断。"));
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn sample_hashes(
    root: &Path,
    lengths: &BTreeMap<String, u64>,
    token: &CancellationToken,
) -> Result<BTreeMap<String, String>, EngineError> {
    lengths
        .iter()
        .map(|(relative, length)| {
            Ok((
                relative.clone(),
                checked_hash(&resolve_relative(root, relative)?, *length, token)?,
            ))
        })
        .collect()
}

pub(super) async fn sample_hashes_async(
    root: &Path,
    lengths: &BTreeMap<String, u64>,
    token: &CancellationToken,
) -> Result<BTreeMap<String, String>, EngineError> {
    let root = root.to_path_buf();
    let lengths = lengths.clone();
    let token = token.clone();
    tokio::task::spawn_blocking(move || sample_hashes(&root, &lengths, &token))
        .await
        .map_err(|error| EngineError::Protocol(error.to_string()))?
}

fn parser_fingerprint(
    service: &EngineService,
    token: &CancellationToken,
) -> Result<String, EngineError> {
    let executable = service.tools.vntextpatch();
    if !executable.is_file() {
        return Err(EngineError::ToolMissing(executable));
    }
    let assembly = executable.with_extension("dll");
    let runtime = executable.with_extension("runtimeconfig.json");
    let mut files = vec![executable];
    if assembly.is_file() {
        files.push(assembly);
    }
    if runtime.is_file() {
        files.push(runtime);
    }
    let capstone = service
        .tools
        .vntextpatch()
        .with_file_name(crate::native_tools::CAPSTONE_LIBRARY);
    if capstone.is_file() {
        files.push(capstone);
    }
    let hashes: Vec<_> = files
        .iter()
        .map(|path| checked_hash(path, path.metadata()?.len(), token))
        .collect::<Result<_, EngineError>>()?;
    Ok(hash_text(&serde_json::to_string(&hashes)?))
}

pub(super) fn deterministic(diagnostic: &Value) -> bool {
    let mut diagnostic = diagnostic;
    while let Some(inner) = diagnostic.get("inner").filter(|inner| inner.is_object()) {
        diagnostic = inner;
    }
    matches!(
        diagnostic["errorType"].as_str(),
        Some(
            "System.IO.InvalidDataException"
                | "System.IO.EndOfStreamException"
                | "System.Text.DecoderFallbackException"
                | "System.Text.EncoderFallbackException"
                | "System.ArgumentOutOfRangeException"
                | "System.IndexOutOfRangeException"
                | "System.OverflowException"
        )
    )
}

pub(in crate::adaptation) async fn trial_response(
    service: &EngineService,
    mut request: AdapterRequest,
    format: &str,
    result: &mut Value,
    cancellation: &CancellationToken,
) -> Result<crate::protocol::AdapterResponse, EngineError> {
    let temporary = tempfile::tempdir()?;
    request.format = Some(format.into());
    request.extra.insert(
        RESPONSE_FILE_KEY.into(),
        json!(temporary.path().join("response.json")),
    );
    let response: Value = crate::ToolProcess::new(service.tools.vntextpatch())
        .with_response_file(temporary.path().join("response.json"))
        .with_failure_response()
        .execute(&request, cancellation)
        .await?;
    if response.get("diagnostic").is_some() {
        result["diagnostic"] = response["diagnostic"].clone();
    }
    serde_json::from_value::<crate::protocol::AdapterResponse>(response)?.checked()
}

pub(in crate::adaptation) fn record_trial_extraction(
    extraction: crate::protocol::ExtractionResult,
    selected: &BTreeSet<String>,
    result: &mut Value,
) -> Result<Vec<TranslationUnit>, EngineError> {
    let mut ids = BTreeSet::new();
    for unit in &extraction.units {
        if unit.id.trim().is_empty()
            || !ids.insert(&unit.id)
            || !selected.contains(&unit.resource_path.replace('\\', "/").to_lowercase())
        {
            return Err(EngineError::Protocol(
                "内置解析器返回重复文本 ID 或样本范围之外的文本。".into(),
            ));
        }
    }
    result["parseStatus"] = json!("passed");
    result["unitCount"] = json!(extraction.units.len());
    result["samples"] = Value::Array(
        extraction
            .units
            .iter()
            .take(5)
            .map(|unit| {
                json!({
                    "resourcePath":unit.resource_path, "locator":unit.locator,
                    "text":first_chars(&unit.source_text, 300), "kind":unit.kind
                })
            })
            .collect(),
    );
    let warnings = extraction
        .warnings
        .iter()
        .map(String::as_str)
        .chain(std::iter::once(
            "本次仅检查所选样本；各阶段独立记录，仍须完整资源验收与游戏运行验证。",
        ));
    result["warnings"] = Value::Array(
        warnings
            .take(12)
            .map(|warning| json!(first_chars(warning, 500)))
            .collect(),
    );
    Ok(extraction.units)
}

pub(in crate::adaptation) fn verify_original_sample(
    output: &Path,
    build: &crate::protocol::BuildResult,
    selected: &BTreeSet<String>,
    files: &[String],
    source_hashes: &BTreeMap<String, String>,
) -> Result<(), EngineError> {
    let inventory = Inventory::scan(output)?;
    let actual: BTreeSet<_> = inventory
        .files
        .iter()
        .map(|file| file.path.to_lowercase())
        .collect();
    let reported: BTreeSet<_> = build
        .files
        .iter()
        .map(|file| file.replace('\\', "/").to_lowercase())
        .collect();
    if !inventory.complete
        || &actual != selected
        || &reported != selected
        || build.files.len() != selected.len()
        || build.launch_executable.is_some()
        || build.launch.is_some()
    {
        return Err(EngineError::Rejected(
            "原文回填产生的完整文件集合与所选样本不一致。".into(),
        ));
    }
    if &hashes(output, files)? != source_hashes {
        return Err(EngineError::Rejected("原文回填改变了样本字节。".into()));
    }
    Ok(())
}

pub(in crate::adaptation) async fn check_translation(
    service: &EngineService,
    source: &Path,
    format: &str,
    files: &[String],
    units: &[TranslationUnit],
    result: &mut Value,
    cancellation: &CancellationToken,
) -> Result<(), EngineError> {
    let mut kinds = BTreeSet::new();
    let mut translations = BTreeMap::new();
    let mut trial_ids = Vec::new();
    for (index, unit) in units.iter().enumerate() {
        if kinds.contains(unit.kind.as_str()) {
            continue;
        }
        let text = gamel10n_translation::text::verification_text(unit, index, true);
        if text != unit.source_text {
            kinds.insert(unit.kind.as_str());
            trial_ids.push(&unit.id);
            translations.insert(unit.id.clone(), text);
            if trial_ids.len() == 3 {
                break;
            }
        }
    }
    if translations.is_empty() {
        result["translationStatus"] = json!("inconclusive");
        return Ok(());
    }
    let output = tempfile::tempdir()?;
    result["stage"] = json!("translation-build");
    result["translationStatus"] = json!("failed");
    let mut build = AdapterRequest::new(OP_BUILD, source);
    build.resource_files = Some(files.to_vec());
    build.output_directory = Some(output.path().into());
    let translations = Arc::new(translations);
    build.translations = Some(Arc::clone(&translations));
    let built = trial_response(service, build, format, result, cancellation)
        .await?
        .build
        .ok_or_else(|| reject("内置解析器未返回小样中文回填结果。"))?;
    let selected: BTreeSet<_> = files.iter().map(|file| file.to_lowercase()).collect();
    let inventory = Inventory::scan(output.path())?;
    if !inventory.complete
        || inventory
            .files
            .iter()
            .map(|file| file.path.to_lowercase())
            .collect::<BTreeSet<_>>()
            != selected
        || built
            .files
            .iter()
            .map(|file| file.to_lowercase())
            .collect::<BTreeSet<_>>()
            != selected
        || built.files.len() != files.len()
        || built.launch_executable.is_some()
        || built.launch.is_some()
    {
        return Err(reject("小样中文回填的文件集合与所选样本不一致。"));
    }
    result["stage"] = json!("translation-readback");
    let mut extract = AdapterRequest::new(OP_EXTRACT, output.path());
    extract.resource_files = Some(files.to_vec());
    let extracted = trial_response(service, extract, format, result, cancellation)
        .await?
        .extraction
        .ok_or_else(|| reject("内置解析器未返回小样中文复提结果。"))?;
    let after: BTreeMap<_, _> = extracted
        .units
        .iter()
        .map(|unit| (unit.id.as_str(), unit))
        .collect();
    if after.len() != units.len() || after.len() != extracted.units.len() {
        result["issues"] = json!([crate::VerificationIssue::new(
            crate::VerificationIssueCode::TextCount,
            "translation-readback"
        )
        .difference(&units.len().to_string(), &extracted.units.len().to_string())]);
        return Err(reject("小样中文复提改变了文本数量或产生重复 ID。"));
    }
    for original in units {
        let expected = translations
            .get(&original.id)
            .unwrap_or(&original.source_text);
        let actual = after.get(original.id.as_str()).copied();
        let mut issue = crate::VerificationIssue::new(
            crate::VerificationIssueCode::TextMismatch,
            "translation-readback",
        )
        .at(&original.resource_path, Some(&original.id))
        .unit_difference(original, actual, expected, false, true);
        if actual.is_none() || !issue.field_differences.is_empty() {
            issue.code = if actual.is_none() {
                crate::VerificationIssueCode::MissingUnit
            } else if issue
                .field_differences
                .iter()
                .any(|difference| difference.field == "sourceText")
            {
                crate::VerificationIssueCode::TextMismatch
            } else if issue
                .field_differences
                .iter()
                .any(|difference| difference.field == "protectedTokens")
            {
                crate::VerificationIssueCode::ProtectedTokens
            } else {
                crate::VerificationIssueCode::IdentityMismatch
            };
            let fields = issue.field_names();
            result["issues"] = json!([issue]);
            return Err(reject(format!(
                "小样中文复提不一致：{}（变化字段：{fields}）。",
                original.id
            )));
        }
    }
    result["translationStatus"] = json!("passed");
    result["translatedUnitId"] = json!(trial_ids.first());
    result["translatedUnitIds"] = json!(trial_ids);
    Ok(())
}

fn parser_reuse(workspace: &Path, format: &str, result: &mut Value) {
    if (result["parseStatus"] != "passed" && result["status"] != "passed")
        || result["unitCount"].as_u64().is_none_or(|count| count == 0)
    {
        return;
    }
    if !crate::vntextpatch::FORMATS.contains(&format) {
        result["nextAction"] = json!(
            "复用此组件中已通过的步骤，仅修复失败阶段；封包、过滤器、编码与完整适配器仍须单独验收。"
        );
        return;
    }
    if workspace.join(ADAPTER_ENTRY_PATH).exists() {
        if let Some(result) = result.as_object_mut() {
            result.remove("reuseCall");
        }
        result["nextAction"] = json!(
            "保留当前适配器入口与运行依赖，通过 tools.gamel10n_host.parser 复用已通过的解析步骤；按各阶段结果补齐回填、编码等缺口，仍须完整 test_adapter。"
        );
    } else {
        result["reuseCall"] = json!({"tool":"copy_adapter","arguments":{
            "id":crate::vntextpatch::adapter_id(format),
            "version":crate::vntextpatch::ADAPTER_VERSION
        }});
    }
}

pub(in crate::adaptation) fn remember_trial<'a>(
    state: &mut Session,
    directory: &str,
    files: impl IntoIterator<Item = &'a String>,
    result: &Value,
) {
    let mut observation = result.clone();
    observation["directory"] = json!(directory);
    observation["files"] = Value::Array(files.into_iter().cloned().map(Value::String).collect());
    observation["observedAt"] = json!(chrono::Utc::now().to_rfc3339());

    let Some(trials) = state
        .extra
        .get_mut("builtinTrials")
        .and_then(Value::as_array_mut)
    else {
        state
            .extra
            .insert("builtinTrials".into(), Value::Array(vec![observation]));
        return;
    };
    trials.retain(|trial| {
        !(trial["format"] == result["format"]
            && trial["directory"] == directory
            && trial["files"] == observation["files"])
    });
    trials.push(observation);
    if trials.len() > MAX_RETAINED_TRIALS {
        trials.remove(0);
    }
}

pub(super) fn resolve_component_sample<'a>(
    format: &'a str,
    file: &str,
    root: &Path,
    known_files: &[String],
    resolve: impl Fn(&str) -> Result<PathBuf, EngineError>,
) -> Result<ComponentSample<'a>, EngineError> {
    let files = match components::sample_discovery(format)? {
        Some(discovery) => discovery.paths(file),
        None => BTreeMap::from([("input".into(), file.to_owned())]),
    };
    let paths = files
        .into_iter()
        .map(|(role, mut relative)| {
            if role != "input" {
                if let Some(known) = known_files
                    .iter()
                    .find(|known| known.eq_ignore_ascii_case(&relative))
                {
                    relative = known.clone();
                } else {
                    // Preserve the disk spelling of companion paths even on case-insensitive hosts.
                    let logical = resolve_relative(root, &relative)?;
                    let name = logical
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or_default();
                    if let Some(parent) = logical.parent()
                        && let Ok(entries) = fs::read_dir(parent)
                    {
                        let mut matches = entries.filter_map(Result::ok).filter(|entry| {
                            entry
                                .file_name()
                                .to_str()
                                .is_some_and(|file| file.eq_ignore_ascii_case(name))
                        });
                        if let Some(entry) = matches.next() {
                            if matches.next().is_some() {
                                return Err(reject(format!(
                                    "伴随资源路径存在多个大小写匹配项：{relative}"
                                )));
                            }
                            relative = Path::new(&relative)
                                .with_file_name(entry.file_name())
                                .to_string_lossy()
                                .replace('\\', "/");
                        }
                    }
                }
            }
            let path = resolve(&relative)?;
            if !path.is_file() {
                return Err(reject(format!("小样缺少必需资源：{relative}")));
            }
            Ok((role, (relative, path)))
        })
        .collect::<Result<_, EngineError>>()?;
    Ok(ComponentSample { format, paths })
}

pub(super) async fn try_component_sample(
    service: &EngineService,
    workspace: &Path,
    state: &mut Session,
    format: &str,
    file: &str,
    checks: (bool, bool),
    token: &CancellationToken,
) -> Result<Value, EngineError> {
    let (directory, relative) = file
        .split_once('/')
        .ok_or_else(|| reject("小样路径无效。"))?;
    let known_files = component_known_files(state, directory);
    let sample = resolve_component_sample(
        format,
        relative,
        &workspace.join(directory),
        &known_files,
        |relative| resources::file(workspace, state, &format!("{directory}/{relative}")),
    )?;
    check_component_sample(service, workspace, state, directory, &sample, checks, token).await
}

pub(super) fn component_known_files(state: &Session, directory: &str) -> Vec<String> {
    if directory == "resources" {
        state.bindings.files.keys().cloned().collect()
    } else {
        Vec::new()
    }
}

pub(super) async fn check_component_sample(
    service: &EngineService,
    workspace: &Path,
    state: &mut Session,
    directory: &str,
    sample: &ComponentSample<'_>,
    checks: (bool, bool),
    token: &CancellationToken,
) -> Result<Value, EngineError> {
    let format = sample.format;
    let paths = &sample.paths;
    let source =
        components::sample_source(format)?.ok_or_else(|| reject("该组件未提供小样检查入口。"))?;
    let inputs: BTreeMap<_, _> = paths.values().cloned().collect();
    let lengths = inputs
        .iter()
        .map(|(file, path)| Ok((file.clone(), path.metadata()?.len())))
        .collect::<Result<BTreeMap<_, _>, EngineError>>()?;
    let size: u64 = lengths
        .values()
        .fold(0_u64, |sum, size| sum.saturating_add(*size));
    if inputs.len() > MAX_TRIAL_FILES || size > MAX_TRIAL_SAMPLE_BYTES {
        return Err(reject("小样超过 12 文件／64 MiB 预算。"));
    }
    let _input_handles = crate::source::lock_inputs(&inputs, token)?;
    let started = Instant::now();
    let hash_samples = || {
        inputs
            .iter()
            .map(|(file, path)| Ok((file.clone(), checked_hash(path, lengths[file], token)?)))
            .collect::<Result<BTreeMap<_, _>, EngineError>>()
    };
    let outcome = async {
        let hashes = hash_samples()?;
        let reference = service.adaptation_reference(workspace, state)?;
        let library = service.reference_library(&reference)?;
        let component = gamel10n_translation::files::hash_bytes(source);
        let fingerprint = if inputs.len() == 1 {
            let file = &paths["input"].0;
            hash_text(&json!({"revision":1,"format":format,"file":format!("{directory}/{file}"),"hash":hashes[file],"component":component,"reference":reference,"checks":checks}).to_string())
        } else {
            let roles: BTreeMap<_, _> = paths.iter().map(|(role, (file, _))| (role, file)).collect();
            hash_text(&json!({"revision":2,"format":format,"directory":directory,"files":hashes,"roles":roles,"component":component,"reference":reference,"checks":checks}).to_string())
        };
        if let Some(trial) = state.extra.get("builtinTrials").and_then(Value::as_array)
            .into_iter().flatten().find(|trial| trial["fingerprint"] == fingerprint)
        {
            let mut result = trial.clone();
            result["cached"] = json!(true);
            parser_reuse(workspace, format, &mut result);
            if result["status"] == "passed" {
                components::recommend_for_sample(format, &mut result)?;
            }
            return Ok(result);
        }
        let mut request = json!({"operation":"verify","checkRoundtrip":checks.0,"checkTranslation":checks.1});
        for (role, (_, path)) in paths {
            request[role] = json!(path);
        }
        let mut result = components::check_sample(service, &library, source, &request, token).await?;
        if hash_samples()? != hashes {
            return Err(reject("小样检查期间输入发生变化，结果未保存。"));
        }
        result["format"] = json!(format);
        result["status"] = json!(if result["success"] == true {
            if result["fieldCount"] == 0 { "no-text" } else { "passed" }
        } else { "failed" });
        result["unitCount"] = result["fieldCount"].clone();
        result["sourceHashes"] = json!(hashes);
        result["runtimeStatus"] = json!("not-tested");
        result["cached"] = json!(false);
        if result["success"] == true || matches!(
            result["diagnostic"]["errorType"].as_str(),
            Some("ValueError" | "IndexError" | "KeyError" | "UnicodeDecodeError" | "UnicodeEncodeError" | "struct.error")
        ) {
            result["fingerprint"] = json!(fingerprint);
        }
        parser_reuse(workspace, format, &mut result);
        if result["status"] == "passed" {
            components::recommend_for_sample(format, &mut result)?;
        }
        remember_trial(state, directory, inputs.keys(), &result);
        Ok(result)
    }.await;
    state.sample_checks.record(
        started,
        inputs.len(),
        size,
        outcome
            .as_ref()
            .is_ok_and(|result| result["cached"] == true),
    );
    outcome
}

pub(in crate::adaptation) async fn component_trials(
    service: &EngineService,
    workspace: &Path,
    state: &mut Session,
    args: &Value,
    cancellation: &CancellationToken,
) -> Result<Value, EngineError> {
    let directory = text(args, "directory")?.replace('\\', "/");
    let files: Vec<_> = strings(args, "files")?
        .iter()
        .map(|file| format!("{directory}/{}", file.replace('\\', "/")))
        .collect();
    let files = sample_files(workspace, &json!({"sampleFiles":files}))?;
    if files.is_empty() {
        return Err(reject("请明确选择要检查的完整样本。"));
    }
    let format = text(args, "format")?;
    let discovery = components::sample_discovery(format)?;
    let (known_directory, _) = files[0]
        .split_once('/')
        .ok_or_else(|| reject("小样路径无效。"))?;
    let mut known_files = component_known_files(state, known_directory);
    known_files.extend(files.iter().filter_map(|file| {
        file.split_once('/')
            .map(|(_, relative)| relative.to_owned())
    }));
    let groups = files
        .iter()
        .filter(|file| {
            !discovery
                .as_ref()
                .is_some_and(|discovery| discovery.is_companion(file))
        })
        .map(|file| {
            let (directory, relative) = file
                .split_once('/')
                .ok_or_else(|| reject("小样路径无效。"))?;
            let sample = resolve_component_sample(
                format,
                relative,
                &workspace.join(directory),
                &known_files,
                |relative| resources::file(workspace, state, &format!("{directory}/{relative}")),
            )?;
            Ok((directory, sample))
        })
        .collect::<Result<Vec<_>, EngineError>>()?;
    let total = groups.iter().try_fold(0_u64, |sum, (_, sample)| {
        Ok::<_, EngineError>(sum.saturating_add(sample.size_bytes()?))
    })?;
    if groups.is_empty()
        || groups
            .iter()
            .map(|(_, sample)| sample.paths.len())
            .sum::<usize>()
            > MAX_TRIAL_FILES
        || total > MAX_TRIAL_SAMPLE_BYTES
    {
        return Err(reject(
            "请选择完整的主样本及伴随资源，合计不得超过 12 文件／64 MiB。",
        ));
    }
    let checks = (
        boolean(args, "checkRoundtrip", true)?,
        boolean(args, "checkTranslation", true)?,
    );
    let budget = Budget::new(cancellation, AUTOMATIC_PHASE_BUDGET);
    let mut trials = Vec::new();
    for (directory, sample) in groups {
        trials.push(
            check_component_sample(
                service,
                workspace,
                state,
                directory,
                &sample,
                checks,
                &budget.token,
            )
            .await?,
        );
    }
    if trials.len() == 1 {
        return Ok(trials.remove(0));
    }
    let mut result = json!({"format":args["format"],"runtimeStatus":"not-tested","unitCount":trials.iter().filter_map(|trial|trial["unitCount"].as_u64()).sum::<u64>()});
    result["status"] = json!(if trials.iter().any(|trial| trial["status"] == "failed") {
        "failed"
    } else if result["unitCount"].as_u64().unwrap_or(0) > 0 {
        "passed"
    } else {
        "no-text"
    });
    for field in ["parseStatus", "roundtripStatus", "translationStatus"] {
        result[field] = trials
            .iter()
            .map(|trial| &trial[field])
            .find(|value| value.as_str() == Some("failed"))
            .or_else(|| {
                trials
                    .iter()
                    .map(|trial| &trial[field])
                    .find(|value| value.as_str() == Some("inconclusive"))
            })
            .unwrap_or(&trials[0][field])
            .clone();
    }
    result["trials"] = json!(trials);
    Ok(result)
}

pub(super) async fn try_cached_sample(
    service: &EngineService,
    workspace: &Path,
    state: &mut Session,
    format: &str,
    directory: &str,
    files: &[String],
    token: &CancellationToken,
) -> Result<Value, EngineError> {
    let paths: BTreeMap<_, _> = files
        .iter()
        .map(|file| {
            Ok((
                file.clone(),
                resources::file(workspace, state, &format!("{directory}/{file}"))?,
            ))
        })
        .collect::<Result<_, EngineError>>()?;
    let lengths: BTreeMap<_, _> = files
        .iter()
        .map(|file| Ok((file.clone(), paths[file].metadata()?.len())))
        .collect::<Result<_, EngineError>>()?;
    if files.is_empty()
        || files.len() > MAX_TRIAL_FILES
        || lengths
            .values()
            .try_fold(0_u64, |sum, length| sum.checked_add(*length))
            .is_none_or(|bytes| bytes > MAX_TRIAL_SAMPLE_BYTES)
    {
        return Err(reject("试用样本超过 12 文件／64 MiB 预算。"));
    }
    let started = Instant::now();
    let before = state.sample_checks.clone();
    let hash_samples = || {
        paths
            .iter()
            .map(|(file, path)| Ok((file.clone(), checked_hash(path, lengths[file], token)?)))
            .collect::<Result<BTreeMap<_, _>, EngineError>>()
    };
    let outcome = async {
    let hashes = hash_samples()?;
    let parser = parser_fingerprint(service, token)?;
    let fingerprint = hash_text(&json!({"trialRevision":4,"format":format,"directory":directory,"parser":parser,"files":hashes}).to_string());
    if let Some(trial) = state
        .extra
        .get("builtinTrials")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|trial| trial["fingerprint"] == fingerprint)
    {
        let mut result = trial.clone();
        result["cached"] = json!(true);
        parser_reuse(workspace, format, &mut result);
        return Ok(result);
    }
    let result = service
        .try_builtin_sample(
            workspace,
            state,
            &json!({"format":format,"directory":directory,"files":files,"checkRoundtrip":true}),
            token,
        )
        .await?;
    if hash_samples()? != hashes
        || result["sourceHashes"] != json!(hashes)
        || parser_fingerprint(service, token)? != parser
    {
        return Err(reject("试用期间样本或解析工具发生变化，结果未缓存。"));
    }
    let mut result = result;
    if let Some(samples) = result["samples"].as_array_mut() {
        samples.truncate(2);
        for sample in samples {
            if let Some(text) = sample["text"].as_str() {
                sample["text"] = json!(limit(text, 120));
            }
        }
    }
    if let Some(trial) = state
        .extra
        .get_mut("builtinTrials")
        .and_then(Value::as_array_mut)
        .and_then(|trials| {
            trials.iter_mut().rev().find(|trial| {
                trial["format"] == format
                    && trial["directory"] == directory
                    && trial["files"] == json!(files)
            })
        })
    {
        let observed_at = trial["observedAt"].clone();
        *trial = result.clone();
        trial["directory"] = json!(directory);
        trial["files"] = json!(files);
        trial["observedAt"] = observed_at;
        trial["fingerprint"] = if matches!(result["status"].as_str(), Some("passed" | "no-text"))
            || deterministic(&result["diagnostic"])
        {
            json!(fingerprint)
        } else {
            Value::Null
        };
    }
    result["cached"] = json!(false);
    parser_reuse(workspace, format, &mut result);
    Ok(result)
    }.await;
    let nested = state.sample_checks.since(&before);
    if nested.checks == 0 {
        state.sample_checks.record(
            started,
            files.len(),
            lengths.values().sum(),
            outcome
                .as_ref()
                .is_ok_and(|result| result["cached"] == true),
        );
    } else {
        // A cache miss executes the native trial, whose samples are already counted.
        state.sample_checks.include_elapsed(started, &before);
    }
    outcome
}
