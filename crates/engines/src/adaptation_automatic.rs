//! Bounded parser trials and first-turn composition of complete resource templates.
use super::*;
use crate::adaptation_assets::{
    ARCHIVE_TEMPLATES, ArchiveTemplate, DEFAULT_TEMPLATE_CANDIDATE_LIMIT, MAX_TEMPLATE_TOTAL_BYTES,
    ProbeReportKind,
};
use crate::discovery::{ADAPTER_ENTRY_PATH, glob_match, is_link};
use crate::protocol::RESPONSE_FILE_KEY;
use sha2::{Digest, Sha256};
use std::{io::Read, time::Duration};

#[path = "adaptation_automatic/qlie.rs"]
mod qlie;
#[path = "adaptation_automatic/script_bundles.rs"]
mod script_bundles;

const RUNTIME_CHECK: &str = "游戏启动、译文显示、字体及排版尚未实机验证。";
const AUTOMATIC_PHASE_BUDGET: Duration = Duration::from_secs(60);
const AUTOMATIC_TEMPLATE_BUDGET: Duration = Duration::from_secs(300);
const SAMPLE_HASH_BUFFER_BYTES: usize = 128 * 1024;
const MAX_RETAINED_TRIALS: usize = 6;
const MAX_AUTOMATIC_TRIALS_PER_PASS: usize = 3;
const MAX_SKIPPED_TRIAL_NOTES: usize = 6;
const TRIAL_ERROR_PREVIEW_CHARS: usize = 500;
pub(super) const ARCHIVE_ERROR_PREVIEW_CHARS: usize = 240;
pub(super) const MAX_AUTOMATIC_ARCHIVES: usize = 16;
pub(super) const MAX_PROBE_EXECUTABLES: usize = 8;
const MAX_AUTOMATIC_TEMPLATE_RESOURCES: usize = 1_024;
const MAX_SCAN_ENTRIES: usize = 20_000;
const MAX_DIAGNOSTICS_RETAINED: usize = 12;

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SampleCheckMetrics {
    pub checks: u64,
    pub sample_count: u64,
    pub sample_bytes: u64,
    pub cache_hits: u64,
    pub elapsed_ms: u64,
}

impl SampleCheckMetrics {
    pub fn since(&self, before: &Self) -> Self {
        Self {
            checks: self.checks.saturating_sub(before.checks),
            sample_count: self.sample_count.saturating_sub(before.sample_count),
            sample_bytes: self.sample_bytes.saturating_sub(before.sample_bytes),
            cache_hits: self.cache_hits.saturating_sub(before.cache_hits),
            elapsed_ms: self.elapsed_ms.saturating_sub(before.elapsed_ms),
        }
    }

    pub fn record(&mut self, started: Instant, count: usize, bytes: u64, cached: bool) {
        self.checks += 1;
        self.sample_count += count as u64;
        self.sample_bytes += bytes;
        self.cache_hits += u64::from(cached);
        self.elapsed_ms += started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
    }

    pub fn include_elapsed(&mut self, started: Instant, before: &Self) {
        let elapsed = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        self.elapsed_ms +=
            elapsed.saturating_sub(self.elapsed_ms.saturating_sub(before.elapsed_ms));
    }
}

pub(super) struct Budget {
    pub token: CancellationToken,
    timer: tokio::task::JoinHandle<()>,
}
impl Budget {
    pub(super) fn new(parent: &CancellationToken, duration: Duration) -> Self {
        let token = parent.child_token();
        let deadline = token.clone();
        let timer = tokio::spawn(async move {
            tokio::time::sleep(duration).await;
            deadline.cancel();
        });
        Self { token, timer }
    }
}
impl Drop for Budget {
    fn drop(&mut self) {
        self.timer.abort();
    }
}
fn cancelled(token: &CancellationToken) -> Result<(), EngineError> {
    if token.is_cancelled() {
        Err(EngineError::Cancelled)
    } else {
        Ok(())
    }
}
fn reject(message: impl Into<String>) -> EngineError {
    EngineError::Rejected(message.into())
}
fn limit(value: &str, length: usize) -> String {
    value.chars().take(length).collect()
}
fn extension(path: &str) -> String {
    Path::new(path)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

pub(super) fn preparation_skip(stage: &str, code: &str, details: Value) -> Value {
    json!({"stage":stage,"code":code,"details":details})
}

fn template_skip_reason(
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

fn candidates(state: &Session) -> Vec<Value> {
    state
        .extra
        .get("builtinDiscovery")
        .and_then(|report| report["candidates"].as_array())
        .cloned()
        .unwrap_or_default()
}
async fn record(
    state: &mut Session,
    path: &Path,
    key: &str,
    value: Value,
) -> Result<(), EngineError> {
    state.extra.insert(key.into(), value);
    save_session(path, state).await
}

fn checked_hash(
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

async fn sample_hashes_async(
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

fn stage(
    game: &Path,
    _workspace: &Path,
    state: &mut Session,
    _lengths: &BTreeMap<String, u64>,
    expected: &BTreeMap<String, String>,
    token: &CancellationToken,
) -> Result<(), EngineError> {
    for (relative, hash) in expected {
        cancelled(token)?;
        let path = resolve_relative(game, relative)?;
        state
            .extra
            .entry("resourceHashes".into())
            .or_insert_with(|| json!({}))[relative] = json!(hash);
        state.bindings.files.insert(relative.clone(), path);
    }
    state.bindings.root = Some(game.to_owned());
    state.resources_referenced = true;
    Ok(())
}

fn sample_group(
    definition: &Value,
    root: &Path,
    script: &str,
    inputs: &AdaptationInputs,
) -> Result<Vec<String>, EngineError> {
    let script = script.replace('\\', "/");
    let source = inputs.file(root, &script)?;
    if !source.is_file() {
        return Err(reject(format!("候选样本不存在：{script}")));
    }
    let format = definition["format"].as_str().unwrap_or("");
    let required = match crate::adaptation_assets::companion_requirement(format, &source)? {
        crate::adaptation_assets::CompanionRequirement::Skip => return Ok(vec![script]),
        crate::adaptation_assets::CompanionRequirement::Required => true,
        crate::adaptation_assets::CompanionRequirement::Optional => false,
    };
    let mut group = vec![script.clone()];
    for companion in definition["companions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        let relative = Path::new(&script)
            .parent()
            .unwrap_or(Path::new(""))
            .join(companion)
            .to_string_lossy()
            .replace('\\', "/");
        if inputs.file(root, &relative)?.is_file() {
            group.push(relative);
        } else if required {
            return Err(reject(format!(
                "{script} 缺少同目录必需伴随文件 {relative}。"
            )));
        }
    }
    Ok(group)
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
fn deterministic(diagnostic: &Value) -> bool {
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

pub(super) async fn trial_response(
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

pub(super) fn record_trial_extraction(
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

pub(super) fn verify_original_sample(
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

pub(super) async fn check_translation(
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

pub(super) async fn run(
    service: &EngineService,
    request: &AdaptationRequest<'_>,
    workspace: &Path,
    state: &mut Session,
    path: &Path,
    cancellation: &CancellationToken,
    progress: ProgressCallback<'_>,
) -> Result<Option<AdapterHandle>, EngineError> {
    run_trials(
        service,
        request,
        workspace,
        state,
        path,
        cancellation,
        progress,
    )
    .await?;
    run_template(
        service,
        request,
        workspace,
        state,
        path,
        cancellation,
        progress,
    )
    .await
}

pub(super) fn sample_files(workspace: &Path, args: &Value) -> Result<Vec<String>, EngineError> {
    if args.get("sampleFiles").is_none() {
        return Ok(Vec::new());
    }
    let files: Vec<_> = strings(args, "sampleFiles")?
        .into_iter()
        .map(|file| file.replace('\\', "/"))
        .collect();
    if files.len() > MAX_TRIAL_FILES {
        return Err(EngineError::Protocol(format!(
            "单次最多提交 {MAX_TRIAL_FILES} 个样本文件。"
        )));
    }
    let mut known = BTreeSet::new();
    for file in &files {
        if !matches!(file.split('/').next(), Some("work" | "resources"))
            || !known.insert(file.to_lowercase())
        {
            return Err(EngineError::Protocol(
                "样本须为不重复的 work/ 或 resources/ 相对文件路径。".into(),
            ));
        }
        resolve_relative(workspace, file)?;
    }
    Ok(files)
}

// Supplementary checks must not discard a completed extraction or experiment.
pub(super) fn sample_result(outcome: Result<Value, EngineError>) -> Value {
    outcome.unwrap_or_else(|error| {
        json!({
            "status":if matches!(error, EngineError::Cancelled) {"cancelled"} else {"incomplete"},
            "error":limit(&error.to_string(),TRIAL_ERROR_PREVIEW_CHARS),"runtimeStatus":"not-tested"
        })
    })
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

pub(super) fn remember_trial<'a>(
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

struct ComponentSample<'a> {
    format: &'a str,
    paths: BTreeMap<String, (String, PathBuf)>,
}

impl ComponentSample<'_> {
    fn size_bytes(&self) -> Result<u64, EngineError> {
        self.paths.values().try_fold(0_u64, |sum, (_, path)| {
            Ok(sum.saturating_add(path.metadata()?.len()))
        })
    }
}

fn resolve_component_sample<'a>(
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

async fn try_component_sample(
    service: &EngineService,
    workspace: &Path,
    state: &mut Session,
    format: &str,
    file: &str,
    checks: (bool, bool),
    token: &CancellationToken,
) -> Result<Value, EngineError> {
    let (directory, relative) = file.split_once('/').ok_or_else(|| reject("小样路径无效。"))?;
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

fn component_known_files(state: &Session, directory: &str) -> Vec<String> {
    if directory == "resources" {
        state.bindings.files.keys().cloned().collect()
    } else {
        Vec::new()
    }
}

async fn check_component_sample(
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
    let source = components::sample_source(format)?
        .ok_or_else(|| reject("该组件未提供小样检查入口。"))?;
    let inputs: BTreeMap<_, _> = paths.values().cloned().collect();
    let lengths = inputs.iter().map(|(file, path)| Ok((file.clone(), path.metadata()?.len())))
        .collect::<Result<BTreeMap<_, _>, EngineError>>()?;
    let size: u64 = lengths.values().fold(0_u64, |sum, size| sum.saturating_add(*size));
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
pub(super) async fn component_trials(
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
    let (known_directory, _) = files[0].split_once('/').ok_or_else(|| reject("小样路径无效。"))?;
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
    if groups.is_empty() || groups.iter().map(|(_, sample)| sample.paths.len()).sum::<usize>() > MAX_TRIAL_FILES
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

async fn try_cached_sample(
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

pub(super) async fn inspect_samples(
    service: &EngineService,
    workspace: &Path,
    state: &mut Session,
    files: &[String],
    cancellation: &CancellationToken,
) -> Result<Value, EngineError> {
    let started = Instant::now();
    let before = state.sample_checks.clone();
    let budget = Budget::new(cancellation, AUTOMATIC_PHASE_BUDGET);
    let token = &budget.token;
    let mut result = json!({"status":"incomplete","trials":[],"runtimeStatus":"not-tested"});
    let outcome = async {
        let bindings = AdaptationInputs {
            files: resources::inputs(workspace, state)?
                .files
                .into_iter()
                .map(|(relative, path)| (format!("resources/{relative}"), path))
                .collect(),
            ..Default::default()
        };
        let report =
            crate::adaptation_context::inspect_builtin_samples(workspace, files, &bindings, token)?;
        result["candidates"] = report["candidates"].clone();
        result["components"] = report["components"].clone();
        let catalog = crate::adaptation_context::builtin_catalog();
        let mut selected_bytes = 0_u64;
        for candidate in report["candidates"].as_array().into_iter().flatten() {
            let Some(definition) = catalog.iter().find(|definition| {
                definition["format"] == candidate["format"]
                    && crate::vntextpatch::FORMATS
                        .contains(&definition["format"].as_str().unwrap_or(""))
            }) else {
                continue;
            };
            if service.disabled_families.contains(text(definition, "id")?) {
                continue;
            }
            let Some(first) = candidate["sampleFiles"]
                .as_array()
                .and_then(|files| files.first())
                .and_then(Value::as_str)
            else {
                continue;
            };
            let Some((directory, _)) = first.split_once('/') else {
                continue;
            };
            if !matches!(directory, "work" | "resources") {
                continue;
            }
            let mut selected = BTreeSet::new();
            for file in candidate["sampleFiles"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter_map(|file| file.strip_prefix(&format!("{directory}/")))
            {
                if definition["extensions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|ext| {
                        ext.as_str().is_some_and(|ext| {
                            ext.trim_start_matches('.')
                                .eq_ignore_ascii_case(&extension(file))
                        })
                    })
                {
                    for path in sample_group(
                        definition,
                        workspace,
                        &format!("{directory}/{file}"),
                        &bindings,
                    )? {
                        if let Some(relative) = path.strip_prefix(&format!("{directory}/")) {
                            selected.insert(relative.to_owned());
                        }
                    }
                }
            }
            if selected.is_empty() {
                continue;
            }
            let lengths = selected
                .iter()
                .map(|file| {
                    Ok(bindings
                        .file(workspace, &format!("{directory}/{file}"))?
                        .metadata()?
                        .len())
                })
                .collect::<Result<Vec<_>, EngineError>>()?;
            let bytes = lengths
                .iter()
                .try_fold(selected_bytes, |sum, bytes| sum.checked_add(*bytes));
            if selected.len() > MAX_TRIAL_FILES || bytes.is_none_or(|bytes| bytes > MAX_TRIAL_SAMPLE_BYTES) {
                continue;
            }
            selected_bytes = bytes.unwrap_or(0);
            let trial_budget = Budget::new(token, COMPONENT_PROBE_TIMEOUT);
            let trial = try_cached_sample(
                service,
                workspace,
                state,
                text(definition, "format")?,
                directory,
                &selected.into_iter().collect::<Vec<_>>(),
                &trial_budget.token,
            )
            .await?;
            result["trials"]
                .as_array_mut()
                .ok_or_else(|| reject("试用结果列表无效。"))?
                .push(trial);
            if result["trials"]
                .as_array()
                .is_some_and(|trials| trials.len() >= MAX_AUTOMATIC_TRIALS_PER_PASS)
            {
                break;
            }
        }
        for component in report["components"].as_array().into_iter().flatten() {
            let id = text(component, "id")?;
            if components::sample_source(id)?.is_none() {
                continue;
            }
            for file in component["sampleFiles"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .take(2)
            {
                if result["trials"]
                    .as_array()
                    .is_some_and(|trials| trials.len() >= MAX_AUTOMATIC_TRIALS_PER_PASS)
                {
                    break;
                }
                let Some((directory, relative)) = file.split_once('/') else {
                    continue;
                };
                let known_files = component_known_files(state, directory);
                let sample = match resolve_component_sample(
                    id,
                    relative,
                    &workspace.join(directory),
                    &known_files,
                    |relative| bindings.file(workspace, &format!("{directory}/{relative}")),
                ) {
                    Ok(sample) => sample,
                    Err(_) => continue,
                };
                let size = sample.size_bytes()?;
                if selected_bytes.saturating_add(size) > MAX_TRIAL_SAMPLE_BYTES {
                    continue;
                }
                selected_bytes += size;
                let trial = check_component_sample(
                    service,
                    workspace,
                    state,
                    directory,
                    &sample,
                    (true, true),
                    token,
                )
                .await?;
                result["trials"]
                    .as_array_mut()
                    .ok_or_else(|| reject("试用结果列表无效。"))?
                    .push(trial);
            }
        }
        Ok::<_, EngineError>(())
    }
    .await;
    state.sample_checks.include_elapsed(started, &before);
    match outcome {
        Ok(()) => result["status"] = json!("completed"),
        Err(EngineError::Cancelled) if cancellation.is_cancelled() => {
            return Err(EngineError::Cancelled);
        }
        Err(error) => {
            if matches!(error, EngineError::ToolMissing(_)) {
                result["status"] = json!("unavailable");
            }
            result["error"] = json!(limit(&error.to_string(), TRIAL_ERROR_PREVIEW_CHARS));
            result["nextAction"] = json!(
                "检查所选样本、伴随文件和本地解析工具；超时或工具故障不代表脚本格式不兼容。已有实验输出仍可复用。"
            );
        }
    }
    Ok(result)
}

pub(super) async fn inspect_directory(
    service: &EngineService,
    workspace: &Path,
    state: &mut Session,
    directory: &str,
    cancellation: &CancellationToken,
) -> Result<Value, EngineError> {
    let started = Instant::now();
    let before = state.sample_checks.clone();
    let outcome = (|| {
        let root = resolve_relative(workspace, directory)?;
        let report = crate::adaptation_context::inspect_builtin_discovery(&root, cancellation)?;
        let mut seen = BTreeSet::new();
        let files: Vec<_> = ["candidates", "components"]
            .into_iter()
            .flat_map(|key| report[key].as_array().into_iter().flatten())
            .flat_map(|candidate| candidate["sampleFiles"].as_array().into_iter().flatten())
            .filter_map(Value::as_str)
            .map(|file| format!("{directory}/{file}"))
            .filter(|file| seen.insert(file.to_lowercase()))
            .take(MAX_TRIAL_FILES)
            .collect();
        sample_files(workspace, &json!({"sampleFiles":files}))
    })();
    let outcome = match outcome {
        Ok(files) => inspect_samples(service, workspace, state, &files, cancellation).await,
        Err(EngineError::Cancelled) => Err(EngineError::Cancelled),
        Err(error) => Ok(
            json!({"status":"incomplete","error":limit(&error.to_string(),TRIAL_ERROR_PREVIEW_CHARS),"runtimeStatus":"not-tested"}),
        ),
    };
    state.sample_checks.include_elapsed(started, &before);
    outcome
}

pub(super) async fn inspect_workspace(
    service: &EngineService,
    workspace: &Path,
    state: &mut Session,
    cancellation: &CancellationToken,
) -> Result<(), EngineError> {
    let mut components = Vec::new();
    let mut issues = Vec::new();
    let mut trials = 0;
    let budget = Budget::new(cancellation, AUTOMATIC_PHASE_BUDGET);
    for directory in ["work", "resources"] {
        if !workspace.join(directory).is_dir() {
            continue;
        }
        let result =
            match inspect_directory(service, workspace, state, directory, &budget.token).await {
                Ok(result) => result,
                Err(EngineError::Cancelled) if !cancellation.is_cancelled() => {
                    issues.push("已有样本检查达到 60 秒预算，未完成部分仍需确认。".into());
                    break;
                }
                Err(error) => return Err(error),
            };
        trials += result["trials"].as_array().map_or(0, Vec::len);
        components.extend(
            result["components"]
                .as_array()
                .into_iter()
                .flatten()
                .cloned(),
        );
        if let Some(error) = result["error"].as_str() {
            issues.push(format!("{directory}：{}", limit(error, TRIAL_ERROR_PREVIEW_CHARS)));
        }
    }
    if trials > 0 || !components.is_empty() || !issues.is_empty() {
        state.extra.insert("workspaceSamples".into(), json!({"trialCount":trials,"components":components,"issues":issues,"runtimeStatus":"not-tested"}));
    } else {
        state.extra.remove("workspaceSamples");
    }
    Ok(())
}

type ArchivePreparationFuture<'a> = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<Option<Value>, EngineError>> + Send + 'a>,
>;

struct ArchivePreparation {
    format: &'static str,
    inspect: for<'a, 'request> fn(
        &'a EngineService,
        &'a AdaptationRequest<'request>,
        &'a Inventory,
        &'a Path,
        &'a mut Session,
        &'a CancellationToken,
    ) -> ArchivePreparationFuture<'a>,
}

// Preparations refresh family trials on continuation. Bounded member sampling
// runs before model analysis, while registered index checks can also refresh.
const ARCHIVE_PREPARATIONS: &[ArchivePreparation] = &[qlie::PREPARATION];

pub(super) async fn inspect_archives(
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
        inspect_archive_samples(service, request, inventory, workspace, state, cancellation).await?;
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

fn archive_index_source_identity(path: &Path, inspection: &crate::adaptation_assets::ArchiveIndexInspection) -> Result<String, EngineError> {
    let metadata = path.metadata()?;
    // An index report is a diagnostic clue. File identity avoids reading an entire archive on resume.
    Ok(hash_text(&json!([path, metadata.len(), metadata.modified()?, crate::adaptation_context::DISCOVERY_REVISION, components::archive_index_version(inspection)?]).to_string()))
}

fn template_trials_disabled(
    service: &EngineService,
    matches: impl Fn(&ArchiveTemplate) -> bool,
) -> bool {
    // Component-only formats have no independently selectable adapter family.
    let mut templates = ARCHIVE_TEMPLATES
        .iter()
        .filter(|template| matches(template))
        .peekable();
    templates.peek().is_some()
        && templates.all(|template| {
            service
                .disabled_families
                .contains(&format!("template.{}", template.id))
        })
}

fn archive_trial_disabled(service: &EngineService, format: &str) -> bool {
    if crate::vntextpatch::FORMATS.contains(&format) {
        return service
            .disabled_families
            .contains(&crate::vntextpatch::adapter_id(format));
    }
    template_trials_disabled(service, |template| template.format == format)
}

async fn inspect_archive_samples(
    service: &EngineService,
    request: &AdaptationRequest<'_>,
    inventory: &Inventory,
    workspace: &Path,
    state: &mut Session,
    cancellation: &CancellationToken,
) -> Result<Vec<Value>, EngineError> {
    let first_preparation = state.total_turns == 0 && state.pending_calls.is_empty();
    let mut reports = if let Some(Value::Array(mut saved)) =
        state.extra.remove("automaticArchiveTrials")
    {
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
            .take(MAX_AUTOMATIC_TRIALS_PER_PASS)
            .map(|(format, archive, index)| {
                (
                    format.to_owned(),
                    archive.to_owned(),
                    index.map(str::to_owned),
                )
            })
            .collect();
    if archives.is_empty() {
        return Ok(reports);
    }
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
    Ok(reports)
}

pub(super) async fn run_trials(
    service: &EngineService,
    request: &AdaptationRequest<'_>,
    workspace: &Path,
    state: &mut Session,
    path: &Path,
    cancellation: &CancellationToken,
    progress: ProgressCallback<'_>,
) -> Result<(), EngineError> {
    let mut declared_components = Vec::new();
    for component in state
        .extra
        .get("builtinDiscovery")
        .and_then(|report| report["components"].as_array())
        .into_iter()
        .flatten()
    {
        if let Some(id) = component["id"].as_str()
            && components::sample_discovery(id)?.is_some_and(|discovery| discovery.auto_trial)
        {
            declared_components.push(component.clone());
        }
    }
    // Bound originals may differ from installed files. Explicit workspace samples
    // remain available for these tasks without replacing their production inputs.
    if !request.inputs.files.is_empty() || !request.inputs.excluded.is_empty() {
        state.preparation_skips.push(preparation_skip(
            "script-trial",
            "custom-resource-inputs",
            Value::Null,
        ));
        if declared_components.is_empty() {
            return Ok(());
        }
    }
    let mut candidates = if request.inputs.files.is_empty() && request.inputs.excluded.is_empty() {
        candidates(state)
    } else {
        Vec::new()
    };
    if candidates.is_empty() && declared_components.is_empty() {
        state.preparation_skips.push(preparation_skip(
            "script-trial",
            "no-detected-candidate",
            Value::Null,
        ));
        return Ok(());
    }
    candidates
        .sort_by_key(|candidate| usize::from(candidate["evidenceKind"] != "script-signature"));
    let catalog = crate::adaptation_context::builtin_catalog();
    // Reserve an attempt for an enabled native parser when discovery offers one.
    let native_candidate = candidates.iter().any(|candidate| {
        catalog.iter().any(|definition| {
            definition["format"] == candidate["format"]
                && !service
                    .disabled_families
                    .contains(definition["id"].as_str().unwrap_or(""))
        })
    });
    let component_trial_limit = MAX_AUTOMATIC_TRIALS_PER_PASS - usize::from(native_candidate);
    let known_files = request.inputs.files.keys().cloned().collect::<Vec<_>>();
    let budget = Budget::new(cancellation, AUTOMATIC_PHASE_BUDGET);
    let token = &budget.token;
    let mut skipped = Vec::<String>::new();
    let mut reused = 0_u32;
    let mut attempted = 0;
    let mut selected_bytes = 0_u64;
    record(
        state,
        path,
        "automaticTrials",
        json!({"revision":1,"status":"running","reused":0,"skipped":[]}),
    )
    .await?;
    let outcome = async {
        for component in declared_components {
            if attempted >= component_trial_limit {
                break;
            }
            let id = text(&component, "id")?;
            if template_trials_disabled(service, |template| template.uses_sample_component(id)) {
                state.preparation_skips.push(preparation_skip(
                    "script-trial",
                    "family-disabled",
                    json!({"componentId": id}),
                ));
                continue;
            }
            for file in component["sampleFiles"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                cancelled(token)?;
                let sample = match resolve_component_sample(
                    id,
                    file,
                    &request.game_directory,
                    &known_files,
                    |relative| request.inputs.file(&request.game_directory, relative),
                ) {
                    Ok(sample) => sample,
                    Err(_) => continue,
                };
                let bytes = match sample.size_bytes() {
                    Ok(bytes) => bytes,
                    Err(_) => continue,
                };
                if bytes > MAX_TRIAL_SAMPLE_BYTES.saturating_sub(selected_bytes) {
                    continue;
                }
                selected_bytes += bytes;
                attempted += 1;
                EngineService::report(
                    progress,
                    "自动试用内置组件",
                    format!("正在检查 {id} 的 {} 个配套资源。", sample.paths.len()),
                );
                let trial_budget = Budget::new(token, COMPONENT_PROBE_TIMEOUT);
                match check_component_sample(
                    service,
                    workspace,
                    state,
                    "game",
                    &sample,
                    (true, true),
                    &trial_budget.token,
                )
                .await
                {
                    Ok(trial) => {
                        reused += u32::from(trial["cached"] == true);
                        save_session(path, state).await?;
                    }
                    Err(EngineError::Cancelled) if token.is_cancelled() => {
                        return Err(EngineError::Cancelled);
                    }
                    Err(error) => {
                        if skipped.len() < MAX_SKIPPED_TRIAL_NOTES {
                            skipped.push(format!(
                                "{id}：{}",
                                limit(&error.to_string(), ARCHIVE_ERROR_PREVIEW_CHARS)
                            ));
                        }
                    }
                }
                break;
            }
        }
        for candidate in candidates {
            if attempted >= MAX_AUTOMATIC_TRIALS_PER_PASS {
                break;
            }
            cancelled(token)?;
            let Some(definition) = catalog
                .iter()
                .find(|definition| definition["format"] == candidate["format"])
            else {
                continue;
            };
            if service
                .disabled_families
                .contains(definition["id"].as_str().unwrap_or(""))
            {
                state.preparation_skips.push(preparation_skip(
                    "script-trial",
                    "family-disabled",
                    json!({"format": definition["format"], "adapterId": definition["id"]}),
                ));
                continue;
            }
            let format = text(definition, "format")?;
            let mut lengths = BTreeMap::new();
            let mut scripts = 0;
            for script in candidate["sampleFiles"]
                .as_array()
                .into_iter()
                .flatten()
                .take(4)
                .filter_map(Value::as_str)
            {
                if scripts >= 2 {
                    break;
                }
                let ext = extension(script);
                let filename = Path::new(script).file_name().unwrap_or_default().to_string_lossy();
                let matches_extension = definition["extensions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|extension| {
                        extension.as_str().is_some_and(|extension| {
                            extension.trim_start_matches('.').eq_ignore_ascii_case(&ext)
                        })
                    });
                let is_companion = definition["companions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|name| {
                        name.as_str().is_some_and(|name| name.eq_ignore_ascii_case(&filename))
                    });
                if !matches_extension || is_companion {
                    continue;
                }
                let extra = (|| -> Result<BTreeMap<String, u64>, EngineError> {
                    sample_group(definition, &request.game_directory, script, &request.inputs)?
                        .into_iter()
                        .filter(|file| {
                            !lengths.keys().any(|known: &String| known.eq_ignore_ascii_case(file))
                        })
                        .map(|file| {
                            let length = resolve_relative(&request.game_directory, &file)?
                                .metadata()?
                                .len();
                            Ok((file, length))
                        })
                        .collect()
                })();
                let extra = match extra {
                    Ok(extra) => extra,
                    Err(error) => {
                        if skipped.len() < MAX_SKIPPED_TRIAL_NOTES {
                            skipped.push(format!(
                                "{format}：{}",
                                limit(&error.to_string(), ARCHIVE_ERROR_PREVIEW_CHARS)
                            ));
                        }
                        continue;
                    }
                };
                let bytes = extra.values().try_fold(0_u64, |sum, length| sum.checked_add(*length));
                if lengths.len() + extra.len() > MAX_TRIAL_FILES
                    || bytes.is_none_or(|bytes| {
                        bytes > MAX_TRIAL_SAMPLE_BYTES.saturating_sub(selected_bytes)
                    })
                {
                    if skipped.len() < MAX_SKIPPED_TRIAL_NOTES {
                        skipped.push(format!(
                            "{format}：{} 及伴随文件超过自动试用的 64 MiB／12 文件预算。",
                            limit(script, 80)
                        ));
                    }
                    continue;
                }
                selected_bytes += bytes.unwrap_or(0);
                lengths.extend(extra);
                scripts += 1;
            }
            if scripts == 0 {
                let archive_sample_passed = state.extra.get("automaticArchiveTrials")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .any(|report| {
                        report["format"] == format
                            && crate::adaptation_context::archive_sample_passed(report)
                    });
                if !archive_sample_passed && skipped.len() < MAX_SKIPPED_TRIAL_NOTES {
                    skipped.push(format!(
                        "{format}：没有可直接试用的裸脚本样本；封包、编译脚本和私有过滤器需要另行确认"
                    ));
                }
                continue;
            }
            attempted += 1;
            EngineService::report(
                progress,
                "自动试用内置解析器",
                format!("正在用 {} 个原始资源检查 {format} 的提取与原文回填。", lengths.len()),
            );
            let candidate_budget = Budget::new(token, COMPONENT_PROBE_TIMEOUT);
            let token = &candidate_budget.token;
            let hashes = sample_hashes_async(&request.game_directory, &lengths, token).await?;
            let conflict = lengths.iter().find(|(file, length)| {
                resolve_relative(&workspace.join("resources"), file).is_ok_and(|copy| {
                    copy.exists()
                        && !checked_hash(&copy, **length, token)
                            .is_ok_and(|hash| hash == hashes[*file])
                })
            });
            if let Some((file, _)) = conflict {
                if skipped.len() < MAX_SKIPPED_TRIAL_NOTES {
                    skipped.push(format!(
                        "{format}：已有工作副本与游戏文件不同，未替换 {file}；可直接提交工作区样本试用。"
                    ));
                }
                continue;
            }
            stage(&request.game_directory, workspace, state, &lengths, &hashes, token)?;
            let files: Vec<_> = lengths.keys().cloned().collect();
            let result = try_cached_sample(service, workspace, state, format, "resources", &files, token).await?;
            reused += u32::from(result["cached"] == true);
            let after = sample_hashes_async(&request.game_directory, &lengths, token).await?;
            let source_changed = result["sourceHashes"]
                .as_object()
                .into_iter()
                .flatten()
                .any(|(file, hash)| {
                    hashes.get(file).is_none_or(|expected| hash.as_str() != Some(expected))
                });
            if hashes != after || source_changed {
                return Err(reject("自动试用期间原始资源或样本发生变化，结果未缓存，请重新确认资源。"));
            }
            save_session(path, state).await?;
        }
        Ok::<_, EngineError>(())
    }.await;
    match outcome {
        Ok(()) => record(
            state,
            path,
            "automaticTrials",
            json!({"revision":1,"status":"completed","reused":reused,"skipped":skipped}),
        ).await,
        Err(EngineError::Cancelled) if cancellation.is_cancelled() => Err(EngineError::Cancelled),
        Err(EngineError::Cancelled) => record(
            state,
            path,
            "automaticTrials",
            json!({"revision":1,"status":"timed-out","reused":reused,"skipped":skipped,"error":"自动试用达到时间预算，未完成的结果未缓存；可继续定向分析，不代表格式不受支持。"}),
        ).await,
        Err(error) => record(
            state,
            path,
            "automaticTrials",
            json!({"revision":1,"status":"incomplete","reused":reused,"skipped":skipped,"error":limit(&error.to_string(),TRIAL_ERROR_PREVIEW_CHARS)}),
        ).await,
    }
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

fn supported(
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

pub(super) fn can_prepare_for_model(state: &Session) -> bool {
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

type ProbeValidation = Box<dyn Fn(&Value, &mut Value) -> Result<(), EngineError> + Send>;

struct TemplateInputPlan {
    remaining: Vec<String>,
    additional_files: Vec<String>,
    validate_probe: Option<ProbeValidation>,
}

type QualifyTemplateInputs = fn(
    &Path,
    Vec<String>,
    &[String],
    &BTreeMap<String, u64>,
    &CancellationToken,
    &mut Value,
) -> Result<TemplateInputPlan, EngineError>;

struct TemplateInputPolicy {
    template_id: &'static str,
    qualify: QualifyTemplateInputs,
}

const TEMPLATE_INPUT_POLICIES: &[TemplateInputPolicy] = &[qlie::INPUT_POLICY];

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

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(
        root: &Path,
        format: &str,
        resource: &str,
    ) -> (EngineService, AdaptationRequest<'static>, PathBuf, Session) {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let workspace = root.join("adaptation/current");
        fs::create_dir_all(workspace.join("work")).unwrap();
        fs::create_dir_all(root.join("game")).unwrap();
        let request = AdaptationRequest {
            game_id: "automatic-fixture".into(),
            game_directory: root.join("game"),
            inputs: AdaptationInputs::default(),
            project_directory: root.into(),
            package_directory: root.join("extensions"),
            package_directories: vec![],
            reference_package_directories: vec![],
            indexed_packages: Default::default(),
            user_instruction: String::new(),
            objective: "Develop".into(),
            improve_existing: false,
            require_model_analysis: false,
            resume_session: false,
            limits: AdaptationLimits::default(),
            baseline_units: &[],
            reuse_failures: vec![],
            builtin_probes: vec![],
            discovery_inventory: None,
        };
        let mut state = Session::from(SessionRecord {
            game_id: request.game_id.clone(),
            game_directory: request.game_directory.clone(),
            objective: "Develop".into(),
            ..Default::default()
        });
        state.extra.insert("builtinDiscovery".into(),json!({"revision":6,"candidates":[{"format":format,"evidenceKind":"script-signature","sampleFiles":[resource]}]}));
        state.extra.insert(
            "launchInspection".into(),
            json!({"partial":false,"localeProfiles":[],"launchScripts":[],"errorLogs":[]}),
        );
        (
            EngineService::new(&repo, crate::ToolPaths::development()),
            request,
            workspace,
            state,
        )
    }

    fn paired_table() -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend(16_u32.to_le_bytes());
        bytes.extend(0_u32.to_le_bytes());
        bytes.extend(4_u32.to_le_bytes());
        bytes.extend([b'A' ^ 255, b'B' ^ 255, b'C' ^ 255, 0]);
        bytes
    }

    #[tokio::test]
    async fn automatic_component_trials_are_opt_in_and_leave_a_native_trial_slot() {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) = fixture(root.path(), "Renpy", "scene.rpy");
        if !service.tools.vntextpatch().is_file() {
            return;
        }
        let game = &request.game_directory;
        fs::write(game.join("scene.rpy"), "label start:\n    \"こんにちは\"\n").unwrap();
        for i in 0..4 {
            fs::write(game.join(format!("neko{i}.txt")), b"NEKOSDK_ADVSCRIPT2\0").unwrap();
            fs::write(game.join(format!("script{i}.ain")), b"AI2\0payload").unwrap();
        }
        fs::write(game.join("scene.wsc"), b"unrelated").unwrap();
        fs::write(game.join("scene.scn"), b"PSB\0payload").unwrap();
        fs::create_dir_all(game.join("paired")).unwrap();
        fs::write(game.join("paired/TBLSTR.ARC"), paired_table()).unwrap();
        fs::write(game.join("paired/TBLSTR.ARI"), [2, 0, 0, 0, 4, 0, 0, 0]).unwrap();
        fs::create_dir_all(game.join("embedded")).unwrap();
        fs::write(game.join("embedded/TBLSTR.ARC"), b"UF01payload").unwrap();
        let token = CancellationToken::new();
        let discovery = crate::adaptation_context::inspect_builtin_discovery(game, &token).unwrap();
        let discovered = discovery["components"].as_array().unwrap();
        for id in [
            "system4-ain",
            "nekosdk-script",
            "willplus-wsc",
            "kirikiri-scn-text",
            "kaguya-tblstr",
            "kaguya-uf01",
        ] {
            assert!(
                discovered.iter().any(|component| component["id"] == id),
                "{id}: {discovery}"
            );
        }
        assert_eq!(
            discovered
                .iter()
                .find(|component| component["id"] == "nekosdk-script")
                .unwrap()["sampleFiles"]
                .as_array()
                .unwrap()
                .len(),
            4
        );
        state.extra.insert("builtinDiscovery".into(), discovery);
        run_trials(
            &service,
            &request,
            &workspace,
            &mut state,
            &workspace.join("session.json"),
            &token,
            None,
        )
        .await
        .unwrap();
        let trials = state.extra["builtinTrials"].as_array().unwrap();
        let formats: Vec<_> = trials
            .iter()
            .map(|trial| trial["format"].as_str().unwrap())
            .collect();
        assert_eq!(formats, ["nekosdk-script", "kaguya-tblstr", "Renpy"]);
        assert_eq!(state.sample_checks.checks, 3);
    }

    #[tokio::test]
    async fn automatic_paired_component_uses_bound_originals_and_hashes_both_files() {
        let root = tempfile::tempdir().unwrap();
        let (service, mut request, workspace, mut state) =
            fixture(root.path(), "unused", "ARC/TBLSTR.ARC");
        let game = &request.game_directory;
        fs::create_dir_all(game.join("ARC")).unwrap();
        fs::write(game.join("ARC/TBLSTR.ARC"), b"installed patch").unwrap();
        fs::write(game.join("ARC/TBLSTR.ARI"), b"installed index").unwrap();
        let arc = game.join("ARC/TBLSTR.ARC.bak");
        let ari = game.join("ARC/TBLSTR.ARI.bak");
        fs::write(&arc, paired_table()).unwrap();
        fs::write(&ari, [2, 0, 0, 0, 4, 0, 0, 0]).unwrap();
        request.inputs.files.insert("ARC/TBLSTR.ARC".into(), arc);
        request.inputs.files.insert("ARC/TBLSTR.ARI".into(), ari.clone());
        let token = CancellationToken::new();
        let report = crate::adaptation_context::inspect_builtin_discovery(game, &token).unwrap();
        assert_eq!(report["components"][0]["id"], "kaguya-tblstr");
        state.extra.insert("builtinDiscovery".into(), report);
        let path = workspace.join("session.json");
        run_trials(
            &service, &request, &workspace, &mut state, &path, &token, None,
        )
        .await
        .unwrap();
        let trial = &state.extra["builtinTrials"][0];
        assert_eq!(trial["status"], "passed", "{trial}");
        assert_eq!(trial["unitCount"], 1);
        assert_eq!(trial["roundtripStatus"], "passed");
        assert_eq!(trial["translationStatus"], "inconclusive");
        assert_eq!(trial["representableEditStatus"], "passed");
        assert_eq!(trial["files"], json!(["ARC/TBLSTR.ARC", "ARC/TBLSTR.ARI"]));
        assert_eq!(trial["sourceHashes"].as_object().unwrap().len(), 2);
        let recommendations = trial["recommendedComponents"].as_array().unwrap();
        assert!(recommendations.iter().any(|component| component["id"] == "kaguya-tblstr"));
        assert!(recommendations.iter().any(|component| component["id"] == "kaguya-wfl1"));
        let context = crate::adaptation_context::builtin_context(&state, &BTreeSet::new()).unwrap();
        assert!(context.contains("copy_adapter_components"));
        assert!(context.contains("representableEditStatus"));
        assert!(context.contains("kaguya-tblstr"));
        assert_eq!(state.sample_checks.sample_count, 2);
        assert_eq!(state.sample_checks.sample_bytes, 24);
        run_trials(
            &service, &request, &workspace, &mut state, &path, &token, None,
        )
        .await
        .unwrap();
        assert_eq!(state.sample_checks.cache_hits, 1);
        fs::write(ari, [2, 0, 0, 0, 5, 0, 0, 0]).unwrap();
        run_trials(
            &service, &request, &workspace, &mut state, &path, &token, None,
        )
        .await
        .unwrap();
        assert_eq!(state.sample_checks.cache_hits, 1);
        assert_eq!(state.sample_checks.sample_count, 6);
        assert_eq!(state.extra["builtinTrials"][0]["status"], "failed");
        assert_eq!(fs::read(game.join("ARC/TBLSTR.ARC")).unwrap(), b"installed patch");
    }

    #[tokio::test]
    async fn manual_pair_trial_discovers_companion_and_does_not_retry_it_as_a_script() {
        let root = tempfile::tempdir().unwrap();
        let (service, _, workspace, mut state) =
            fixture(root.path(), "unused", "test.arc");
        fs::write(workspace.join("work/sample.arc"), paired_table()).unwrap();
        fs::write(workspace.join("work/sample.ARI"), [2, 0, 0, 0, 4, 0, 0, 0]).unwrap();
        let token = CancellationToken::new();
        let args = json!({"format":"kaguya-tblstr","directory":"work","files":["sample.arc"]});
        let result = component_trials(&service, &workspace, &mut state, &args, &token)
            .await.unwrap();
        assert_eq!(result["status"], "passed", "{result}");
        assert!(result["sourceHashes"].get("sample.ARI").is_some());
        let args = json!({"format":"kaguya-tblstr","directory":"work","files":["sample.arc","sample.ARI"]});
        let repeated = component_trials(&service, &workspace, &mut state, &args, &token)
            .await.unwrap();
        assert_eq!(repeated["cached"], true);
        assert_eq!(state.sample_checks.checks, 2);
        assert_eq!(state.sample_checks.sample_count, 4);
    }

    #[tokio::test]
    async fn existing_implementation_preserves_source_during_local_trials() {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) = fixture(root.path(), "Renpy", "script.rpy");
        fs::create_dir_all(workspace.join("src")).unwrap();
        fs::write(workspace.join("src/adapter.py"), "existing code").unwrap();
        assert!(
            run(
                &service,
                &request,
                &workspace,
                &mut state,
                &workspace.join("session.json"),
                &CancellationToken::new(),
                None
            )
            .await
            .unwrap()
            .is_none()
        );
        assert_eq!(state.extra["automaticTrials"]["status"], "completed");
        assert!(!state.extra.contains_key("automaticTemplate"));
        assert_eq!(
            fs::read_to_string(workspace.join("src/adapter.py")).unwrap(),
            "existing code"
        );
    }

    #[tokio::test]
    async fn saved_messages_prevent_template_creation_before_first_turn() {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) = fixture(root.path(), "Renpy", "script.rpy");
        state
            .messages
            .push(json!({"role":"user","content":"saved context"}));
        assert_eq!(
            template_skip_reason(&request, &workspace, &state, false).unwrap(),
            Some("existing-conversation")
        );
        assert!(
            run_template(
                &service,
                &request,
                &workspace,
                &mut state,
                &workspace.join("session.json"),
                &CancellationToken::new(),
                None
            )
            .await
            .unwrap()
            .is_none()
        );
        assert!(!state.extra.contains_key("automaticTemplate"));
        assert!(!workspace.join("src").exists());
    }

    #[tokio::test]
    async fn required_model_analysis_prevents_local_template_publication() {
        let root = tempfile::tempdir().unwrap();
        let (service, mut request, workspace, mut state) =
            fixture(root.path(), "Renpy", "script.rpy");
        request.require_model_analysis = true;
        assert!(
            run(
                &service,
                &request,
                &workspace,
                &mut state,
                &workspace.join("session.json"),
                &CancellationToken::new(),
                None
            )
            .await
            .unwrap()
            .is_none()
        );
        assert!(!state.extra.contains_key("automaticTemplate"));
        assert_eq!(state.extra["automaticTrials"]["status"], "completed");
        assert!(!workspace.join("src").exists());
    }

    #[tokio::test]
    async fn template_checks_complete_scope_and_launch_before_writing_source() {
        for resource in ["archive.xp3", "other.ybn", "locale.config"] {
            let root = tempfile::tempdir().unwrap();
            let (service, request, workspace, mut state) =
                fixture(root.path(), "Renpy", "script.rpy");
            fs::write(
                request.game_directory.join("script.rpy"),
                "label start:\n    \"こんにちは\"\n",
            )
            .unwrap();
            fs::write(
                request.game_directory.join(resource),
                b"additional resource",
            )
            .unwrap();
            if resource == "locale.config" {
                state.extra.get_mut("launchInspection").unwrap()["localeProfiles"] =
                    json!([{"path":resource}]);
            }
            assert!(
                run_template(
                    &service,
                    &request,
                    &workspace,
                    &mut state,
                    &workspace.join("session.json"),
                    &CancellationToken::new(),
                    None
                )
                .await
                .unwrap()
                .is_none()
            );
            assert_eq!(state.extra["automaticTemplate"]["status"], "incomplete");
            assert!(!workspace.join("src").exists());
            assert!(state.verified_package.is_none());
        }
    }

    #[tokio::test]
    async fn deterministic_native_failure_keeps_diagnostics_and_reuses_fingerprint() {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) = fixture(root.path(), "Majiro", "bad.mjo");
        if !service.tools.vntextpatch().is_file() {
            return;
        }
        state.total_turns = 42;
        state.extra.insert(
            "reuseFailures".into(),
            json!([{"id":"engine.old","failedStage":"extraction"}]),
        );
        fs::write(
            request.game_directory.join("bad.mjo"),
            b"invalid format bytes",
        )
        .unwrap();
        let path = workspace.join("session.json");
        let token = CancellationToken::new();
        run_trials(
            &service, &request, &workspace, &mut state, &path, &token, None,
        )
        .await
        .unwrap();
        assert_eq!(state.extra["automaticTrials"]["status"], "completed");
        let first = &state.extra["builtinTrials"][0];
        assert_eq!(first["status"], "failed");
        assert!(deterministic(&first["diagnostic"]));
        assert!(first["fingerprint"].as_str().is_some());
        let fingerprint = first["fingerprint"].clone();
        assert_eq!(state.sample_checks.checks, 1);
        assert_eq!(state.sample_checks.sample_count, 1);
        assert_eq!(state.sample_checks.sample_bytes, 20);
        assert_eq!(state.sample_checks.cache_hits, 0);
        run_trials(
            &service, &request, &workspace, &mut state, &path, &token, None,
        )
        .await
        .unwrap();
        assert_eq!(state.extra["automaticTrials"]["reused"], 1);
        assert_eq!(state.sample_checks.checks, 2);
        assert_eq!(state.sample_checks.sample_bytes, 40);
        assert_eq!(state.sample_checks.cache_hits, 1);
        assert_eq!(state.extra["builtinTrials"].as_array().unwrap().len(), 1);
        assert_eq!(state.extra["builtinTrials"][0]["fingerprint"], fingerprint);
        assert_eq!(
            fs::read(request.game_directory.join("bad.mjo")).unwrap(),
            b"invalid format bytes"
        );
    }

    #[tokio::test]
    async fn resumed_trials_do_not_replace_existing_working_resources() {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) =
            fixture(root.path(), "KirikiriKs", "scene.ks");
        state.total_turns = 118;
        fs::write(request.game_directory.join("scene.ks"), b"installed patch").unwrap();
        fs::create_dir_all(workspace.join("resources")).unwrap();
        fs::write(workspace.join("resources/scene.ks"), b"original snapshot").unwrap();
        run_trials(
            &service,
            &request,
            &workspace,
            &mut state,
            &workspace.join("session.json"),
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            fs::read(workspace.join("resources/scene.ks")).unwrap(),
            b"original snapshot"
        );
        assert!(
            state.extra["automaticTrials"]["skipped"][0]
                .as_str()
                .unwrap()
                .contains("未替换")
        );
        assert!(!state.extra.contains_key("builtinTrials"));
    }

    #[tokio::test]
    async fn psb_samples_keep_component_failures_without_accepting_adapters() {
        let root = tempfile::tempdir().unwrap();
        let (service, _, workspace, mut state) = fixture(root.path(), "KirikiriKs", "archive.xp3");
        fs::write(
            workspace.join("work/scene.ks"),
            b"PSB\0\x03\0\0\0partial header",
        )
        .unwrap();
        fs::write(
            workspace.join("work/unrelated.rpy"),
            "label start:\n    \"無関係\"\n",
        )
        .unwrap();
        let result = inspect_samples(
            &service,
            &workspace,
            &mut state,
            &["work/scene.ks".into()],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(result["components"][0]["id"], "kirikiri-scn-text");
        assert_eq!(
            result["components"][0]["sampleFiles"],
            json!(["work/scene.ks"])
        );
        assert_eq!(result["candidates"], json!([]));
        assert_eq!(result["status"], "completed", "{result}");
        assert_eq!(result["trials"][0]["parseStatus"], "failed", "{result}");
        assert_eq!(result["trials"][0]["roundtripStatus"], "not-run");
        assert_eq!(result["trials"][0]["translationStatus"], "not-run");
        let repeated = inspect_samples(
            &service,
            &workspace,
            &mut state,
            &["work/scene.ks".into()],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(repeated["trials"][0]["cached"], true, "{repeated}");
        assert_eq!(repeated["trials"][0]["parseStatus"], "failed");
        assert!(state.verified_package.is_none());
        assert!(!workspace.join("src").exists());
    }

    #[test]
    fn sample_paths_are_optional_bounded_and_confined_to_working_copies() {
        let root = tempfile::tempdir().unwrap();
        assert!(sample_files(root.path(), &json!({})).unwrap().is_empty());
        for files in [
            json!(["src/adapter.py"]),
            json!(["work/../../outside.ks"]),
            json!(["work/a.ks", "work/A.ks"]),
            json!(vec!["work/a.ks"; 13]),
        ] {
            assert!(sample_files(root.path(), &json!({"sampleFiles":files})).is_err());
        }
        assert_eq!(
            sample_files(
                root.path(),
                &json!({"sampleFiles":["work/unpacked/scene.ks"]})
            )
            .unwrap(),
            ["work/unpacked/scene.ks"]
        );
    }

    #[test]
    fn trial_cache_refreshes_matching_samples_and_evicts_the_oldest_observation() {
        let mut state = Session::default();
        state.extra.insert("builtinTrials".into(), Value::Null);
        let files = ["scene.ks".to_owned()];
        let result = json!({"format":"KirikiriKs","status":"failed"});
        for index in 0..MAX_RETAINED_TRIALS {
            remember_trial(&mut state, &format!("work/{index}"), &files, &result);
        }
        let passed = json!({"format":"KirikiriKs","status":"passed"});
        remember_trial(&mut state, "work/0", &files, &passed);
        remember_trial(&mut state, "work/0", &["other.ks".into()], &result);

        let trials = state.extra["builtinTrials"].as_array().unwrap();
        assert_eq!(trials.len(), MAX_RETAINED_TRIALS);
        assert_eq!(trials[0]["directory"], "work/2");
        let updated = &trials[trials.len() - 2];
        assert_eq!(updated["directory"], "work/0");
        assert_eq!(updated["files"], json!(files));
        assert_eq!(updated["status"], "passed");
        assert_eq!(trials.last().unwrap()["files"], json!(["other.ks"]));
        assert!(passed.get("observedAt").is_none());
    }

    #[test]
    fn builtin_trial_preserves_warning_order_and_limits_previews() {
        let warnings: Vec<_> = (0..14)
            .map(|i| format!("{i}{}", "警告😀".repeat(200)))
            .collect();
        let extraction = crate::protocol::ExtractionResult {
            units: Vec::new(),
            warnings: warnings.clone(),
        };
        let mut result = json!({});
        record_trial_extraction(extraction, &BTreeSet::new(), &mut result).unwrap();
        let expected: Vec<_> = warnings
            .iter()
            .take(12)
            .map(|warning| warning.chars().take(500).collect::<String>())
            .collect();
        assert_eq!(result["warnings"], json!(expected));
    }

    #[tokio::test]
    async fn builtin_trial_rejects_duplicate_inputs_and_does_not_record_cancelled_results() {
        let root = tempfile::tempdir().unwrap();
        let (service, _, workspace, mut state) = fixture(root.path(), "KirikiriKs", "scene.ks");
        let mut args = json!({
            "format":"KirikiriKs","directory":"work","files":["scene.ks","SCENE.ks"],
            "checkRoundtrip":false,
        });
        let token = CancellationToken::new();
        let rejected = service
            .try_builtin_sample(&workspace, &mut state, &args, &token)
            .await
            .unwrap();
        assert_eq!(rejected["status"], "rejected");
        assert_eq!(rejected["stage"], "inputs");
        assert_eq!(rejected["parseStatus"], "not-run");
        assert_eq!(rejected["roundtripStatus"], "skipped");
        assert_eq!(rejected["translationStatus"], "not-run");
        assert!(rejected["error"].as_str().unwrap().contains("重复路径"));

        let saved = state.extra["builtinTrials"].clone();
        token.cancel();
        args["files"] = json!(["scene.ks"]);
        assert!(matches!(
            service
                .try_builtin_sample(&workspace, &mut state, &args, &token)
                .await,
            Err(EngineError::Cancelled)
        ));
        assert_eq!(state.extra["builtinTrials"], saved);
        assert_eq!(state.sample_checks.checks, 2);
    }

    #[tokio::test]
    async fn builtin_trial_can_preview_extracted_text_without_running_builds() {
        let root = tempfile::tempdir().unwrap();
        let (service, _, workspace, mut state) = fixture(root.path(), "KirikiriKs", "scene.ks");
        if !service.tools.vntextpatch().is_file() {
            return;
        }
        let text = "試験".repeat(200);
        fs::write(
            workspace.join("work/scene.ks"),
            format!("\u{feff}[cm]\n{text}[p]\n"),
        )
        .unwrap();
        let args = json!({
            "format":"KirikiriKs","directory":"work","files":["scene.ks"],
            "checkRoundtrip":false,"checkTranslation":false,
        });
        let result = service
            .try_builtin_sample(&workspace, &mut state, &args, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(result["status"], "passed", "{result}");
        assert_eq!(result["stage"], "complete");
        assert_eq!(result["parseStatus"], "passed");
        assert_eq!(result["roundtripStatus"], "skipped");
        assert_eq!(result["translationStatus"], "skipped");
        assert_eq!(
            result["samples"][0]["text"],
            text.chars().take(300).collect::<String>()
        );
        let warnings = result["warnings"].as_array().unwrap();
        assert!(
            warnings
                .last()
                .unwrap()
                .as_str()
                .unwrap()
                .contains("仅检查所选样本")
        );
        assert_eq!(
            state.extra["builtinTrials"][0]["samples"],
            result["samples"]
        );
        assert_eq!(state.api_requests(), 0);
    }

    #[tokio::test]
    async fn workspace_trials_reuse_content_hashes_and_preserve_existing_adapter() {
        let root = tempfile::tempdir().unwrap();
        let (service, _, workspace, mut state) = fixture(root.path(), "KirikiriKs", "archive.xp3");
        if !service.tools.vntextpatch().is_file() {
            return;
        }
        fs::write(
            workspace.join("work/scene.ks"),
            "\u{feff}[cm]\nこんにちは[p]\n",
        )
        .unwrap();
        state.total_turns = 118;
        state.resource_patterns = vec!["**/*.xp3".into()];
        let verified = json!({"id":"engine.existing","version":"1.0.0"});
        state.verified_package = Some(verified.clone());
        let files = ["work/scene.ks".into()];
        let token = CancellationToken::new();
        let requests_before = state.api_requests();
        let first = inspect_samples(&service, &workspace, &mut state, &files, &token)
            .await
            .unwrap();
        assert_eq!(first["trials"][0]["status"], "passed", "{first}");
        assert_eq!(first["trials"][0]["roundtripStatus"], "passed");
        assert_eq!(first["trials"][0]["cached"], false);
        assert_eq!(first["trials"][0]["reuseCall"]["tool"], "copy_adapter");
        fs::create_dir_all(workspace.join("src")).unwrap();
        fs::write(workspace.join("src/adapter.py"), "existing adapter").unwrap();
        let second = inspect_samples(&service, &workspace, &mut state, &files, &token)
            .await
            .unwrap();
        assert_eq!(second["trials"][0]["cached"], true);
        assert!(second["trials"][0]["reuseCall"].is_null());
        assert!(
            second["trials"][0]["nextAction"]
                .as_str()
                .unwrap()
                .contains("保留当前适配器入口")
        );
        fs::write(
            workspace.join("work/scene.ks"),
            "\u{feff}[cm]\nこんにちは[p]\n[cm]\n次の台詞[p]\n",
        )
        .unwrap();
        let changed = inspect_samples(&service, &workspace, &mut state, &files, &token)
            .await
            .unwrap();
        assert_eq!(changed["trials"][0]["cached"], false);
        assert!(
            changed["trials"][0]["unitCount"].as_u64().unwrap()
                > first["trials"][0]["unitCount"].as_u64().unwrap()
        );
        assert_eq!(
            fs::read_to_string(workspace.join("src/adapter.py")).unwrap(),
            "existing adapter"
        );
        assert_eq!(state.resource_patterns, ["**/*.xp3"]);
        assert_eq!(state.verified_package, Some(verified));
        assert_eq!(state.api_requests(), requests_before);
    }

    #[tokio::test]
    #[cfg(windows)]
    async fn oversized_backup_samples_are_rejected_before_opening_or_copying() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) =
            fixture(root.path(), "KirikiriKs", "scene.ks");
        let backup = request.game_directory.join("scene.ks.bak");
        let exclusive = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .open(&backup)
            .unwrap();
        exclusive.set_len(MAX_TRIAL_SAMPLE_BYTES + 1).unwrap();
        state.bindings.root = Some(request.game_directory.clone());
        state
            .bindings
            .files
            .insert("scene.ks".into(), backup.clone());
        state
            .extra
            .insert("resourceHashes".into(), json!({"scene.ks":"unused"}));
        let args = json!({"format":"KirikiriKs","directory":"resources","files":["scene.ks"]});
        let result = service
            .try_builtin_sample(&workspace, &mut state, &args, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(result["status"], "limit-exceeded", "{result}");
        let error = try_cached_sample(
            &service,
            &workspace,
            &mut state,
            "KirikiriKs",
            "resources",
            &["scene.ks".into()],
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("64 MiB"), "{error}");
        assert!(!workspace.join("resources/scene.ks").exists());
    }

    #[tokio::test]
    async fn analysis_reads_original_backup_paths_without_materializing_resources() {
        let root = tempfile::tempdir().unwrap();
        let (service, mut request, workspace, mut state) =
            fixture(root.path(), "KirikiriKs", "scene.bin");
        if !service.tools.python().is_file() {
            return;
        }
        let backup = request.game_directory.join("scene.bin.bak");
        fs::write(&backup, b"original").unwrap();
        fs::write(request.game_directory.join("scene.bin"), b"installed patch").unwrap();
        request
            .inputs
            .files
            .insert("scene.bin".into(), backup.clone());
        request
            .inputs
            .hashes
            .insert("scene.bin".into(), hash_file(&backup).unwrap());
        let token = CancellationToken::new();
        resources::stage(
            &request,
            &workspace,
            &mut state,
            &["scene.bin".into()],
            false,
            &token,
            None,
        )
        .unwrap();
        let result = service
            .adaptation_tool(
                &request,
                &workspace,
                &mut state,
                "run_engine_python",
                &json!({
            "script":"work/inspect.py", "content":r#"from pathlib import Path
assert resource_paths['scene.bin'].name == 'scene.bin.bak'
assert resource_paths['scene.bin'].read_bytes() == b'original'
for path in [resource_paths['scene.bin'], resource_directory / 'new.bin']:
    try:
        path.write_bytes(b'changed')
    except PermissionError:
        pass
    else:
        raise AssertionError('input write succeeded')
Path('work/result.json').write_text('{}', encoding='utf8')
"#}),
                &token,
                None,
            )
            .await
            .unwrap();
        assert_eq!(result["success"], true, "{result}");
        assert!(
            fs::read_dir(workspace.join("resources"))
                .unwrap()
                .next()
                .is_none()
        );
        assert!(!request.game_directory.join("new.bin").exists());
        assert_eq!(fs::read(&backup).unwrap(), b"original");
        assert_eq!(
            fs::read(request.game_directory.join("scene.bin")).unwrap(),
            b"installed patch"
        );
        fs::write(&backup, b"unlocked after analysis").unwrap();
    }

    #[tokio::test]
    async fn python_output_samples_are_tried_in_the_same_tool_call() {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) =
            fixture(root.path(), "KirikiriKs", "archive.xp3");
        if !service.tools.vntextpatch().is_file() || !service.tools.python().is_file() {
            return;
        }
        let args = json!({"script":"work/decode.py","content":"from pathlib import Path\nPath('work/scene.ks').write_text('[cm]\\nこんにちは[p]\\n', encoding='utf-8-sig')\n"});
        let result = service
            .adaptation_tool(
                &request,
                &workspace,
                &mut state,
                "run_engine_python",
                &args,
                &CancellationToken::new(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            result["builtinSamples"]["trials"][0]["status"], "passed",
            "{result}"
        );
        assert_eq!(state.api_requests(), 0);
        assert!(!workspace.join("src").exists());
    }

    #[tokio::test]
    async fn declared_ain_and_wsc_outputs_are_trialed_after_python() {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) = fixture(root.path(), "unused", "game.arc");
        if !service.tools.python().is_file() || service.current_reference().is_err() {
            return;
        }
        let result = service.adaptation_tool(
            &request, &workspace, &mut state, "run_engine_python",
            &json!({"script":"work/decode.py", "content":r#"from pathlib import Path
import struct, zlib
from python.engines.alicesoft import cipher
message = cipher(b'Hello', decrypt=False)
raw = b'VERS' + struct.pack('<I', 6) + b'CODE' + bytes(4) + b'FUNC'
raw += b'MSG1' + struct.pack('<III', 1, 0, len(message)) + message + b'MAIN'
compressed = zlib.compress(raw)
Path('work/Scenario.AIN').write_bytes(b'AI2\0' + bytes(4) + struct.pack('<II', len(raw), len(compressed)) + compressed)
wsc = b'\x41\0\0\0\0Hello\0\xff' + bytes(range(8))
Path('work/Scenario.WSC').write_bytes(bytes(((b << 2) & 255) | (b >> 6) for b in wsc))
"#}),
            &CancellationToken::new(), None,
        ).await.unwrap();
        let trials = result["builtinSamples"]["trials"].as_array().expect("automatic sample trials");
        for (format, file) in [("system4-ain", "Scenario.AIN"), ("willplus-wsc", "Scenario.WSC")] {
            let trial = trials.iter().find(|trial| trial["format"] == format)
                .unwrap_or_else(|| panic!("missing {format}: {result}"));
            assert_eq!(trial["parseStatus"], "passed", "{result}");
            assert_eq!(trial["roundtripStatus"], "passed", "{result}");
            assert!(trial["sourceHashes"][file].is_string(), "{result}");
        }
    }

    #[tokio::test]
    async fn named_python_output_sample_is_checked_with_its_companion() {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) =
            fixture(root.path(), "unused", "game.arc");
        if !service.tools.python().is_file() || service.current_reference().is_err() {
            return;
        }
        let result = service.adaptation_tool(
            &request, &workspace, &mut state, "run_engine_python",
            &json!({
                "script":"work/decode.py",
                "content":format!("from pathlib import Path\nPath('work/TbLsTr.ArC').write_bytes(bytes({:?}))\nPath('work/TBLSTR.ARI').write_bytes(bytes([2, 0, 0, 0, 4, 0, 0, 0]))", paired_table())
            }),
            &CancellationToken::new(), None,
        ).await.unwrap();
        assert_eq!(result["builtinSamples"]["components"][0]["id"], "kaguya-tblstr", "{result}");
        let trial = &result["builtinSamples"]["trials"][0];
        assert_eq!(trial["status"], "passed", "{result}");
        assert_eq!(trial["sourceHashes"].as_object().unwrap().len(), 2);
        assert_eq!(state.sample_checks.sample_count, 2);
    }

    #[tokio::test]
    async fn memory_samples_receive_native_stage_checks_without_model_requests() {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) =
            fixture(root.path(), "KirikiriKs", "game.xp3");
        if !service.tools.vntextpatch().is_file() || !service.tools.python().is_file() {
            return;
        }
        let result = service.adaptation_tool(&request, &workspace, &mut state, "run_engine_python",
            &json!({"script":"work/decode.py","workingDirectory":"work","content":"save_sample('work/scene.ks', '[cm]\\nこんにちは[p]\\n[cm]\\n保持原文[p]\\n'.encode('utf-8-sig'))"}),
            &CancellationToken::new(), None).await.unwrap();
        let trial = &result["builtinSamples"]["trials"][0];
        assert_eq!(result["success"], true, "{result}");
        assert_eq!(trial["parseStatus"], "passed", "{result}");
        assert_eq!(trial["roundtripStatus"], "passed");
        assert_eq!(trial["translationStatus"], "passed");
        assert_eq!(trial["runtimeStatus"], "not-tested");
        assert_eq!(state.api_requests(), 0);
        assert!(state.verified_package.is_none());
        assert!(!workspace.join("src").exists());
    }

    #[tokio::test]
    async fn saved_puppet_dialogue_sample_offers_the_build_component() {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) =
            fixture(root.path(), "KirikiriKs", "game.xp3");
        if !service.tools.python().is_file() {
            return;
        }
        let result = service.adaptation_tool(&request, &workspace, &mut state, "run_engine_python",
            &json!({"script":"work/sample.py","content":"save_sample('work/cメッセージ.tjs', b'/* PuppetEngine */')\nsave_sample('work/menu.tjs', b'/* PuppetEngine */')"}),
            &CancellationToken::new(), None).await.unwrap();
        let components = result["builtinSamples"]["components"].as_array().unwrap();
        assert_eq!(components.len(), 1, "{result}");
        assert_eq!(
            components[0]["sampleFiles"],
            json!(["work/cメッセージ.tjs"])
        );
        let call = &components[0]["copyCall"];
        service
            .adaptation_tool(
                &request,
                &workspace,
                &mut state,
                call["tool"].as_str().unwrap(),
                &call["arguments"],
                &CancellationToken::new(),
                None,
            )
            .await
            .unwrap();
        for module in ["kirikiri_puppet_font", "patch_font", "sfnt"] {
            assert!(workspace.join(format!("src/tools/{module}.py")).is_file());
        }
        assert_eq!(state.api_requests(), 0);
    }

    #[tokio::test]
    async fn decoded_layout_samples_reveal_an_unfamiliar_root_in_the_same_probe() {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) =
            fixture(root.path(), "KirikiriKs", "game.xp3");
        if !service.tools.python().is_file() || service.current_reference().is_err() {
            return;
        }
        fs::write(
            workspace.join("work/tree.py"),
            include_str!("../tests/fixtures/kirikiri_scn_fixture.py"),
        )
        .unwrap();
        let script = r#"import runpy
psb = runpy.run_path('work/tree.py')['psb']
scene = {'scenes': [{'texts': [['id', [[None, 'Hello', 5, 'Hello', 'Hello']], None, None, None]]}]}
trees = {'a': scene, 'b': scene, 'c': {'config': 'other'}}
for name in select_script_samples({key: tree.keys() for key, tree in trees.items()}):
    save_sample('work/' + name + '.scn', psb(trees[name]))
"#;
        let result = service
            .adaptation_tool(
                &request,
                &workspace,
                &mut state,
                "run_engine_python",
                &json!({"script":"work/sample.py","content":script}),
                &CancellationToken::new(),
                None,
            )
            .await
            .unwrap();
        let trials = result["builtinSamples"]["trials"].as_array().unwrap();
        assert_eq!(trials.len(), 2, "{result}");
        for (path, status) in [("a.scn", "passed"), ("c.scn", "failed")] {
            assert!(trials.iter().any(|trial| {
                trial["sourceHashes"].get(path).is_some() && trial["parseStatus"] == status
            }), "{result}");
        }
        assert_eq!(state.api_requests(), 0);
    }

    #[tokio::test]
    async fn component_samples_preserve_checks_across_recovery_and_invalidate_changed_bytes() {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) =
            fixture(root.path(), "KirikiriKs", "game.xp3");
        if !service.tools.python().is_file() || service.current_reference().is_err() {
            return;
        }
        fs::write(
            workspace.join("work/scn_fixture.py"),
            include_str!("../tests/fixtures/kirikiri_scn_fixture.py"),
        )
        .unwrap();
        let script = "import runpy\npsb=runpy.run_path('work/scn_fixture.py')['psb']\ntree={'scenes':[{'title':'Opening','texts':[['actor',[[None,'Original',8,'Original','Original']],None,None,None]]}]}\nsave_sample('work/scene.scn', psb(tree))\n";
        let token = CancellationToken::new();
        let result = service
            .adaptation_tool(
                &request,
                &workspace,
                &mut state,
                "run_engine_python",
                &json!({"script":"work/decode.py","content":script}),
                &token,
                None,
            )
            .await
            .unwrap();
        let trial = &result["builtinSamples"]["trials"][0];
        assert_eq!(trial["format"], "kirikiri-scn-text", "{result}");
        assert_eq!(
            trial["recommendedComponents"][0]["id"],
            "kirikiri-scn-parallel",
            "{result}"
        );
        for field in ["parseStatus", "roundtripStatus", "translationStatus"] {
            assert_eq!(trial[field], "passed", "{field}: {result}");
        }
        let path = workspace.join("session.json");
        save_session(&path, &mut state).await.unwrap();
        let mut restored = load_session(&path).unwrap();
        let result = inspect_samples(
            &service,
            &workspace,
            &mut restored,
            &["work/scene.scn".into()],
            &token,
        )
        .await
        .unwrap();
        assert_eq!(result["trials"][0]["cached"], true, "{result}");
        assert_eq!(
            result["trials"][0]["recommendedComponents"],
            trial["recommendedComponents"],
            "{result}"
        );
        let result = service
            .adaptation_tool(
                &request,
                &workspace,
                &mut restored,
                "run_engine_python",
                &json!({"script":"work/decode.py","content":script.replace("Opening", "Changed")}),
                &token,
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            result["builtinSamples"]["trials"][0]["cached"], false,
            "{result}"
        );
        assert!(restored.verified_package.is_none());
        assert!(restored.workflow.verification_args.is_none());
        assert_eq!(restored.api_requests(), 0);
        assert!(!workspace.join("src").exists());
    }

    #[tokio::test]
    async fn translated_sample_readback_rejects_changes_to_untouched_metadata() {
        let root = tempfile::tempdir().unwrap();
        let (service, _, workspace, _) = fixture(root.path(), "KirikiriKs", "game.xp3");
        if !service.tools.vntextpatch().is_file() {
            return;
        }
        let source = workspace.join("work");
        fs::write(
            source.join("scene.ks"),
            "\u{feff}[cm]\nこんにちは[p]\n[cm]\n保持原文[p]\n",
        )
        .unwrap();
        let token = CancellationToken::new();
        let mut response = json!({});
        let mut request = AdapterRequest::new("extract", &source);
        request.resource_files = Some(vec!["scene.ks".into()]);
        let mut units = trial_response(&service, request, "KirikiriKs", &mut response, &token)
            .await
            .unwrap()
            .extraction
            .unwrap()
            .units;
        assert!(units.len() >= 2);
        units[1].speaker = Some("unexpected speaker".into());
        let result = check_translation(
            &service,
            &source,
            "KirikiriKs",
            &["scene.ks".into()],
            &units,
            &mut response,
            &token,
        )
        .await;
        assert!(result.is_err(), "{response}");
        assert_eq!(response["stage"], "translation-readback");
        assert_eq!(response["translationStatus"], "failed");
        assert_eq!(
            response["issues"][0]["fieldDifferences"][0]["field"],
            "speaker"
        );
    }

    #[tokio::test]
    async fn eagls_component_reuses_parse_and_roundtrip_when_encoding_is_not_ready() {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) = fixture(root.path(), "Eagls", "game.pak");
        if !service.tools.python().is_file() || service.current_reference().is_err() {
            return;
        }
        let script = "from python.engines.eagls import crypt_script\nheader=b'START'.ljust(32,b'\\0')+bytes(3600-32)\nplain=header+'$START\\r\\n#太郎&1\"本文\"\\r\\n'.encode('cp932')+b'\\x83\\x83'\nsave_sample('work/sample.dat',crypt_script(plain,text_offset=3600,key=b'EAGLS_SYSTEM',version=2))\n";
        let token = CancellationToken::new();
        let result = service
            .adaptation_tool(
                &request,
                &workspace,
                &mut state,
                "run_engine_python",
                &json!({"script":"work/sample.py","content":script}),
                &token,
                None,
            )
            .await
            .unwrap();
        assert_eq!(result["success"], true, "{result}");
        let args = json!({"format":"eagls-script","directory":"work","files":["sample.dat"]});
        let result = service
            .try_builtin_sample(&workspace, &mut state, &args, &token)
            .await
            .unwrap();
        assert_eq!(result["parseStatus"], "passed", "{result}");
        assert_eq!(result["roundtripStatus"], "passed");
        assert_eq!(result["translationStatus"], "failed");
        assert_eq!(result["diagnostic"]["errorType"], "UnicodeEncodeError");
        assert_eq!(result["profile"]["version"], 2);
        assert_eq!(result["profile"]["text_offset"], 3600);
        let before = state.sample_checks.clone();
        let repeated = service
            .try_builtin_sample(&workspace, &mut state, &args, &token)
            .await
            .unwrap();
        assert_eq!(repeated["cached"], true);
        let cached_metrics = state.sample_checks.since(&before);
        assert_eq!(cached_metrics.checks, 1);
        assert_eq!(cached_metrics.sample_count, 1);
        assert_eq!(
            cached_metrics.sample_bytes,
            fs::metadata(workspace.join("work/sample.dat"))
                .unwrap()
                .len()
        );
        assert_eq!(cached_metrics.cache_hits, 1);
        fs::write(workspace.join("work/sample.dat"), b"changed sample").unwrap();
        let changed = service
            .try_builtin_sample(&workspace, &mut state, &args, &token)
            .await
            .unwrap();
        assert_eq!(changed["cached"], false);
        assert_ne!(changed["sourceHashes"], repeated["sourceHashes"]);
        assert_eq!(state.api_requests(), 0);
        assert!(state.verified_package.is_none());
        assert!(!workspace.join("src").exists());
    }

    #[tokio::test]
    async fn continuation_discovers_existing_samples_without_a_declared_file_list() {
        let root = tempfile::tempdir().unwrap();
        let (service, _, workspace, mut state) = fixture(root.path(), "Renpy", "game.rpa");
        if !service.tools.vntextpatch().is_file() {
            return;
        }
        fs::create_dir_all(workspace.join("work/decoded")).unwrap();
        fs::write(workspace.join("work/decoded/ReAdMe.TxT"), b"YSTBpayload").unwrap();
        for (file, text) in [
            ("a.rpy", "label a:\n    return\n"),
            ("b.rpy", "label b:\n    return\n"),
            ("c.rpy", "label c:\n    \"こんにちは\"\n"),
        ] {
            fs::write(workspace.join("work/decoded").join(file), text).unwrap();
        }
        fs::write(
            workspace.join("work/decoded/scene.scn"),
            b"PSB\0\x03\0\0\0partial header",
        )
        .unwrap();
        state.total_turns = 118;
        let requests = state.api_requests();
        inspect_workspace(&service, &workspace, &mut state, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(state.extra["workspaceSamples"]["trialCount"], 2);
        assert_eq!(state.sample_checks.checks, 2);
        let expected_samples = state.extra["builtinTrials"]
            .as_array()
            .unwrap()
            .iter()
            .map(|trial| trial["files"].as_array().unwrap().len() as u64)
            .sum::<u64>();
        assert_eq!(state.sample_checks.sample_count, expected_samples);
        let before = state.sample_checks.clone();
        inspect_workspace(&service, &workspace, &mut state, &CancellationToken::new())
            .await
            .unwrap();
        let cached_metrics = state.sample_checks.since(&before);
        assert_eq!(cached_metrics.checks, 2);
        assert_eq!(cached_metrics.cache_hits, 2);
        assert_eq!(cached_metrics.sample_count, before.sample_count);
        assert_eq!(cached_metrics.sample_bytes, before.sample_bytes);
        assert_eq!(state.extra["builtinTrials"][0]["status"], "passed");
        assert_eq!(state.extra["builtinTrials"][0]["unitCount"], 1);
        assert_eq!(state.api_requests(), requests);
        assert!(!workspace.join("src").exists());
        assert!(state.verified_package.is_none());
        let context = decision::build(&mut state, &workspace, &BTreeSet::new()).unwrap();
        let visible = context
            .replay
            .messages
            .iter()
            .filter_map(|message| message["content"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(visible.contains("workspaceSamples"));
        assert!(visible.contains("kirikiri-scn-text"));
        assert!(visible.contains("builtinTrials"));
    }

    #[tokio::test]
    async fn python_automatic_samples_skip_documents_but_explicit_samples_remain_available() {
        for registered in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let (service, request, workspace, mut state) =
                fixture(root.path(), "Yuris", "game.ypf");
            if !service.tools.python().is_file() || service.current_reference().is_err() {
                return;
            }
            let script = if registered {
                "save_sample('work/ReAdMe.TxT', b'YSTBpayload')"
            } else {
                "from pathlib import Path\nPath('work/ReAdMe.TxT').write_bytes(b'YSTBpayload')"
            };
            let token = CancellationToken::new();
            let result = service
                .adaptation_tool(
                    &request,
                    &workspace,
                    &mut state,
                    "run_engine_python",
                    &json!({"script":"work/docs.py","content":script}),
                    &token,
                    None,
                )
                .await
                .unwrap();
            assert_eq!(result["success"], true, "{result}");
            assert!(result.get("builtinSamples").is_none(), "{result}");
            assert_eq!(
                fs::read(workspace.join("work/ReAdMe.TxT")).unwrap(),
                b"YSTBpayload"
            );
            let result = service.adaptation_tool(&request,&workspace,&mut state,"run_engine_python",
                &json!({"script":"work/inspect.py","content":"print('sample selected')","sampleFiles":["work/ReAdMe.TxT"]}),&token,None).await.unwrap();
            assert_eq!(
                result["builtinSamples"]["candidates"][0]["sampleFiles"],
                json!(["work/ReAdMe.TxT"]),
                "{result}"
            );
        }
    }

    #[tokio::test]
    async fn failed_experiment_retains_automatic_sample_checks_without_becoming_successful() {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) =
            fixture(root.path(), "KirikiriKs", "game.xp3");
        if !service.tools.vntextpatch().is_file() || !service.tools.python().is_file() {
            return;
        }
        let result = service.adaptation_tool(&request, &workspace, &mut state, "run_engine_python",
            &json!({"script":"work/decode.py","content":"from pathlib import Path\nPath('work/scene.ks').write_text('[cm]\\nこんにちは[p]\\n', encoding='utf-8-sig')\nraise ValueError('later probe failed')\n"}),
            &CancellationToken::new(), None).await.unwrap();
        assert_eq!(result["success"], false, "{result}");
        assert_eq!(result["executionSucceeded"], false);
        assert_eq!(result["builtinSamples"]["trials"][0]["status"], "passed");
        assert_eq!(state.sample_checks.checks, 1);
        assert_eq!(state.sample_checks.sample_count, 1);
        assert_eq!(
            state.sample_checks.sample_bytes,
            fs::metadata(workspace.join("work/scene.ks")).unwrap().len()
        );
        assert!(!result.as_object().unwrap().contains_key("writtenFiles"));
        assert!(state.verified_package.is_none());
    }

    #[tokio::test]
    #[ignore = "Requires GAMEL10N_PARSER_SAMPLE_DIRECTORY with existing script samples and native runtime tools."]
    async fn stored_scripts_are_discovered_and_parsed_with_pinned_native_tools() {
        let samples = PathBuf::from(
            std::env::var_os("GAMEL10N_PARSER_SAMPLE_DIRECTORY").expect("sample directory"),
        );
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let root = tempfile::Builder::new()
            .prefix("parser-samples-")
            .tempdir_in(repo.join("target"))
            .unwrap();
        let (service, _, workspace, mut state) = fixture(root.path(), "KirikiriKs", "game.xp3");
        assert!(service.tools.vntextpatch().is_file());
        let inventory = Inventory::scan(&samples).unwrap();
        let mut hashes = BTreeMap::new();
        let mut bytes = 0;
        for file in inventory
            .files
            .iter()
            .filter(|file| extension(&file.path) == "ks")
            .take(12)
        {
            bytes += file.length;
            assert!(bytes <= 8 * 1024 * 1024);
            let source = resolve_relative(&samples, &file.path).unwrap();
            hashes.insert(file.path.clone(), hash_file(&source).unwrap());
            let destination =
                resolve_relative(&workspace.join("work/samples"), &file.path).unwrap();
            fs::create_dir_all(destination.parent().unwrap()).unwrap();
            fs::copy(source, destination).unwrap();
        }
        assert!(!hashes.is_empty());
        state.total_turns = 118;
        let requests = state.api_requests();
        inspect_workspace(&service, &workspace, &mut state, &CancellationToken::new())
            .await
            .unwrap();
        let trials = state.extra["builtinTrials"]
            .as_array()
            .expect("local parser trials");
        assert!(
            trials.iter().any(|trial| trial["status"] == "passed"
                && trial["unitCount"].as_u64().is_some_and(|count| count > 0)),
            "{trials:?}"
        );
        for (file, hash) in &hashes {
            assert_eq!(
                hash_file(&resolve_relative(&samples, file).unwrap()).unwrap(),
                *hash
            );
        }
        assert_eq!(state.api_requests(), requests);
        assert!(state.verified_package.is_none());
        println!(
            "{} source files preserved; local trial units: {:?}",
            hashes.len(),
            trials
                .iter()
                .map(|trial| &trial["unitCount"])
                .collect::<Vec<_>>()
        );
    }

    #[tokio::test]
    async fn unavailable_parser_assets_do_not_reject_the_sample_format() {
        let root = tempfile::tempdir().unwrap();
        let (mut service, _, workspace, mut state) =
            fixture(root.path(), "KirikiriKs", "archive.xp3");
        service.tools.root = root.path().join("missing-runtime");
        fs::write(
            workspace.join("work/scene.ks"),
            "\u{feff}[cm]\nこんにちは[p]\n",
        )
        .unwrap();
        let files = ["work/scene.ks".into()];
        let result = inspect_samples(
            &service,
            &workspace,
            &mut state,
            &files,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(result["status"], "unavailable", "{result}");
        assert!(!state.extra.contains_key("builtinTrials"));
        let stopped = CancellationToken::new();
        stopped.cancel();
        assert!(matches!(
            inspect_samples(&service, &workspace, &mut state, &files, &stopped).await,
            Err(EngineError::Cancelled)
        ));
    }

    #[tokio::test]
    async fn small_template_retains_verification_for_model_coverage_review() {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) = fixture(root.path(), "Renpy", "script.rpy");
        let service = service.with_execution_isolation(false);
        if !service.tools.vntextpatch().is_file() || !service.tools.python().is_file() {
            return;
        }
        fs::write(
            request.game_directory.join("script.rpy"),
            "label start:\n    \"こんにちは世界。\"\n",
        )
        .unwrap();
        let adapter = run(
            &service,
            &request,
            &workspace,
            &mut state,
            &workspace.join("session.json"),
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
        assert!(adapter.is_none());
        assert_eq!(state.extra["automaticTemplate"]["status"], "incomplete");
        let verification = state.verification.as_ref().unwrap();
        assert!(verification.passed);
        assert_eq!(verification.units, 1);
        assert!(state.verified_package.is_some());
        assert!(!request.package_directory.join("packages").exists());
    }

    #[tokio::test]
    async fn complete_loose_template_verifies_and_publishes_without_model() {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) = fixture(root.path(), "Renpy", "script.rpy");
        let service = service.with_execution_isolation(false);
        if !service.tools.vntextpatch().is_file() || !service.tools.python().is_file() {
            return;
        }
        fs::write(
            request.game_directory.join("script.rpy"),
            format!(
                "label start:\n{}",
                "    \"こんにちは世界。\"\n".repeat(SMALL_EXTRACTION_THRESHOLD)
            ),
        )
        .unwrap();
        let original = fs::read(request.game_directory.join("script.rpy")).unwrap();
        let adapter = run(
            &service,
            &request,
            &workspace,
            &mut state,
            &workspace.join("session.json"),
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
        assert!(adapter.is_some(), "{}", state.extra["automaticTemplate"]);
        assert_eq!(state.extra["automaticTemplate"]["status"], "activated");
        assert_eq!(
            state.extra["automaticTemplate"]["templateId"],
            "loose-renpy"
        );
        let verification = state.verification.as_ref().unwrap();
        assert!(verification.passed);
        assert_eq!(verification.units, SMALL_EXTRACTION_THRESHOLD);
        assert_eq!(state.usage.input_tokens, 0);
        assert_eq!(state.usage.output_tokens, 0);
        assert_eq!(
            fs::read(request.game_directory.join("script.rpy")).unwrap(),
            original
        );
        assert_eq!(coverage_list(&state, "runtimeChecks"), vec![RUNTIME_CHECK]);
    }

    #[tokio::test]
    async fn disabled_template_families_skip_component_trials() {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) = fixture(root.path(), "NekoSDK", "scene.txt");
        let service = service.with_disabled_families([
            "template.nekopack4a-advscript2".into(),
            "template.system4-ain-msg1".into(),
        ]);
        assert!(template_trials_disabled(&service, |template| {
            template.uses_sample_component("system4-ain")
        }));
        assert!(!template_trials_disabled(&service, |template| {
            template.uses_sample_component("kaguya-tblstr")
        }));
        fs::write(
            request.game_directory.join("scene.txt"),
            b"NEKOSDK_ADVSCRIPT2\0",
        )
        .unwrap();
        state.extra.insert(
            "builtinDiscovery".into(),
            json!({
                "components":[{"id":"nekosdk-script","sampleFiles":["scene.txt"]}]
            }),
        );
        run_trials(
            &service,
            &request,
            &workspace,
            &mut state,
            &workspace.join("session.json"),
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
        assert_eq!(state.sample_checks.checks, 0);
        assert!(!state.extra.contains_key("builtinTrials"));
        assert!(state.preparation_skips.iter().any(|skip| {
            skip["code"] == "family-disabled" && skip["details"]["componentId"] == "nekosdk-script"
        }));
    }

    #[tokio::test]
    async fn disabled_template_family_skips_archive_trials_and_discards_saved_reports() {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) = fixture(root.path(), "NekoSDK", "scr.pak");
        let service = service.with_disabled_families(["template.nekopack4a-advscript2".into()]);
        state.total_turns = 1;
        state.extra.insert(
            "builtinDiscovery".into(),
            json!({"scriptArchives":[{"format":"NekoSDK","archive":"scr.pak"}]}),
        );
        state.extra.insert(
            "automaticArchiveTrials".into(),
            json!([{"format":"NekoSDK","archive":"scr.pak","templateId":"nekopack4a-advscript2"}]),
        );
        let inventory = Inventory::scan(&request.game_directory).unwrap();
        let cancellation = CancellationToken::new();
        assert!(
            inspect_archive_samples(
                &service,
                &request,
                &inventory,
                &workspace,
                &mut state,
                &cancellation
            )
            .await
            .unwrap()
            .is_empty()
        );
        state.total_turns = 0;
        assert!(
            inspect_archive_samples(
                &service,
                &request,
                &inventory,
                &workspace,
                &mut state,
                &cancellation
            )
            .await
            .unwrap()
            .is_empty()
        );
        assert!(
            state
                .preparation_skips
                .iter()
                .any(|skip| skip["code"] == "family-disabled")
        );
    }

    #[tokio::test]
    async fn nekopack_recognition_prepares_a_verified_dialogue_member() {
        let root = tempfile::tempdir().unwrap();
        let (service, mut request, workspace, mut state) =
            fixture(root.path(), "NekoSDK", "scr.pak");
        let service = service.with_execution_isolation(false);
        if !service.tools.python().is_file() {
            return;
        }
        let reference = service.adaptation_reference(&workspace, &state).unwrap();
        let library = service.reference_library(&reference).unwrap();
        let original = request.game_directory.join("scr.pak");
        let fixture = r#"
import pathlib, struct, sys
sys.path.insert(0, sys.argv[1])
from python.archives.nekopack import build_pak
header = bytearray(212)
struct.pack_into('<I', header, 12, 5)
fields = ['[テキスト表示] speed:1', '花子', 'こんにちは'] + [''] * 30
encoded = [field.encode('cp932') + b'\0' for field in fields]
script = b'NEKOSDK_ADVSCRIPT2\0' + struct.pack('<I', 1) + header
script += b''.join(struct.pack('<I', len(value)) + value for value in encoded)
pathlib.Path(sys.argv[2]).write_bytes(build_pak({'scene.txt': script, 'image.bin': b'fixture-media'}))
"#;
        assert!(
            std::process::Command::new(service.tools.python())
                .args(["-I", "-X", "utf8", "-c", fixture])
                .arg(library)
                .arg(&original)
                .status()
                .unwrap()
                .success()
        );
        fs::create_dir_all(request.game_directory.join("update")).unwrap();
        fs::copy(&original, request.game_directory.join("update/scr.pak")).unwrap();
        let cancellation = CancellationToken::new();
        state.extra.insert(
            "builtinDiscovery".into(),
            crate::adaptation_context::inspect_builtin_discovery(
                &request.game_directory,
                &cancellation,
            )
            .unwrap(),
        );
        let inventory = Inventory::scan(&request.game_directory).unwrap();
        inspect_archives(
            &service,
            &request,
            &inventory,
            &workspace,
            &mut state,
            &cancellation,
        )
        .await
        .unwrap();
        let result = &state.extra["automaticArchiveTrials"][0];
        assert_eq!(result["templateId"], "nekopack4a-advscript2", "{result}");
        assert_eq!(result["archive"], "scr.pak");
        assert_eq!(
            state.extra["automaticArchiveTrials"][1]["archive"],
            "update/scr.pak"
        );
        let trial = &result["trials"][0];
        assert_eq!(trial["unitCount"], 2, "{trial}");
        assert_eq!(trial["roundtripStatus"], "passed", "{trial}");
        assert_eq!(trial["errorType"], "UnicodeEncodeError", "{trial}");
        assert!(can_prepare_for_model(&state));
        assert!(
            run_template(
                &service,
                &request,
                &workspace,
                &mut state,
                &workspace.join("session.json"),
                &cancellation,
                None,
            )
            .await
            .unwrap()
            .is_none()
        );
        assert_eq!(
            state.extra["automaticTemplate"]["stage"],
            "archive-inspection"
        );
        assert!(!workspace.join("src").exists());

        let package = root.path().join("published");
        fs::create_dir_all(&package).unwrap();
        let manifest: PackageManifest = serde_json::from_value(json!({
            "id":"template.nekopack4a-advscript2","version":"1","manifestVersion":4,"protocolVersion":1,
            "family":{"kind":"template","key":"nekopack4a-advscript2","name":"NekoSDK"},
            "resourcePatterns":["**/*.pak"],"packageFiles":{"src/adapter.py":"fixture"}
        })).unwrap();
        write_json(&package.join("package.json"), &manifest).unwrap();
        request.reference_package_directories.push(package.clone());
        assert!(super::super::published_reuse::sampled_recipes(&request, &state).is_empty());
        super::super::capability::publish(
            &package,
            &manifest,
            &crate::VerificationResult {
                passed: true,
                original_roundtrip_passed: true,
                stage_timings_ms: BTreeMap::from([
                    ("partial-translation-re-extraction".into(), 0),
                    ("full-translation-re-extraction".into(), 0),
                    ("original-resource-check".into(), 0),
                ]),
                ..crate::VerificationResult::default()
            },
        )
        .unwrap();
        let reuse = super::super::published_reuse::sampled_recipes(&request, &state);
        assert_eq!(reuse[0]["id"], "template.nekopack4a-advscript2");
        assert_eq!(
            reuse[0]["sampledArchives"],
            json!(["scr.pak", "update/scr.pak"])
        );
        state.extra.insert("publishedReuse".into(), json!(reuse));
        assert!(!can_prepare_for_model(&state));
    }

    #[tokio::test]
    async fn whale_archive_tool_reuses_generated_names_for_selective_asset_extraction() {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) = fixture(root.path(), "Whale", "script.dat");
        let service = service.with_execution_isolation(false);
        if !service.tools.python().is_file() {
            return;
        }
        let script = r#"
import pathlib, sys
sys.path.insert(0, sys.argv[1])
from test_whale_dat import dat
work = pathlib.Path(sys.argv[2])
text = 'BG school\n【花子】「こんにちは」\n'.encode('cp932')
(work / 'script.dat').write_bytes(dat([('scene', 2, text)]))
(work / 'images.dat').write_bytes(dat([('bg/school.tlg', 0, b'expected asset')]))
"#;
        assert!(
            std::process::Command::new(service.tools.python())
                .args(["-I", "-B", "-X", "utf8", "-c", script])
                .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("python"))
                .arg(workspace.join("work"))
                .status()
                .unwrap()
                .success()
        );
        let cancellation = CancellationToken::new();
        let result = service
            .adaptation_tool(
                &request,
                &workspace,
                &mut state,
                "run_engine_component",
                &json!({"id":"archive.whale-dat","operation":"extract","archive":"work/script.dat",
                    "output":"work/whale-scripts","gameTitle":"Fixture"}),
                &cancellation,
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            result["filenameManifest"], "work/whale-scripts/filenames.json",
            "{result}"
        );
        assert_eq!(
            result["builtinSamples"]["trials"][0]["unitCount"], 2,
            "{result}"
        );
        let assets = service
            .adaptation_tool(
                &request,
                &workspace,
                &mut state,
                "run_engine_component",
                &json!({"id":"archive.whale-dat","operation":"extract","archive":"work/images.dat",
                    "output":"work/whale-media","filenameManifest":result["filenameManifest"]}),
                &cancellation,
                None,
            )
            .await
            .unwrap();
        assert_eq!(assets["resolvedCount"], 1, "{assets}");
        assert_eq!(
            fs::read(workspace.join("work/whale-media/files/bg/school.tlg")).unwrap(),
            b"expected asset"
        );
    }

    #[tokio::test]
    async fn complete_archive_template_inspects_all_members_before_publication() {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) = fixture(root.path(), "Renpy", "scripts.rpa");
        let service = service.with_execution_isolation(false);
        if !service.tools.vntextpatch().is_file() || !service.tools.python().is_file() {
            return;
        }
        let archive = request.game_directory.join("scripts.rpa");
        let script = r#"import pathlib, pickle, sys, zlib
key = 0x12345678
body = bytearray(b'RPA-3.0 ' + b'0' * 16 + b' 12345678\n')
index = {}
for name, data in {'script.rpy': ('label start:\n' + '    "こんにちは世界。"\n' * 1000).encode(), 'image.png': b'fixture-media'}.items():
    index[name] = [(len(body) ^ key, len(data) ^ key, b'')]
    body.extend(data)
body[8:24] = f'{len(body):016x}'.encode()
body.extend(zlib.compress(pickle.dumps(index, protocol=3)))
pathlib.Path(sys.argv[1]).write_bytes(body)
"#;
        assert!(
            std::process::Command::new(service.tools.python())
                .args(["-I", "-X", "utf8", "-c", script])
                .arg(&archive)
                .status()
                .unwrap()
                .success()
        );
        let original = fs::read(&archive).unwrap();
        fs::create_dir_all(workspace.join("resources")).unwrap();
        fs::copy(&archive, workspace.join("resources/game.rpa")).unwrap();
        let extracted = service.adaptation_tool(&request, &workspace, &mut state, "run_engine_component",
            &json!({"id":"archive.rpa3","operation":"extract","archive":"resources/game.rpa","output":"work/unpacked","extensions":[".rpy"]}),
            &CancellationToken::new(), None).await.unwrap();
        assert_eq!(
            extracted["builtinSamples"]["trials"][0]["status"], "passed",
            "{extracted}"
        );
        assert!(state.verified_package.is_none());
        let adapter = run(
            &service,
            &request,
            &workspace,
            &mut state,
            &workspace.join("session.json"),
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
        let report = &state.extra["automaticTemplate"];
        assert!(adapter.is_some(), "{report}");
        assert_eq!(report["templateId"], "rpa3-renpy");
        assert_eq!(report["archivedScripts"], 1);
        let evidence = report["evidenceFiles"][0].as_str().unwrap();
        let manifest: Value =
            serde_json::from_slice(&fs::read(workspace.join(evidence)).unwrap()).unwrap();
        assert_eq!(manifest["entries"].as_array().unwrap().len(), 2);
        assert_eq!(fs::read(&archive).unwrap(), original);
        assert_eq!(state.usage.input_tokens, 0);
        assert_eq!(state.usage.output_tokens, 0);
    }
}
