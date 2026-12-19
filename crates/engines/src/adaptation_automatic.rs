//! Bounded parser trials and first-turn composition of complete resource templates.
use super::*;
use crate::adaptation_assets::{ARCHIVE_TEMPLATES, ArchiveTemplate};
use std::time::Duration;

#[path = "adaptation_automatic/archives.rs"]
mod archives;
#[path = "adaptation_automatic/kirikiri.rs"]
mod kirikiri;
#[path = "adaptation_automatic/qlie.rs"]
mod qlie;
#[path = "adaptation_automatic/samples.rs"]
mod samples;
#[path = "adaptation_automatic/script_bundles.rs"]
mod script_bundles;
#[path = "adaptation_automatic/templates.rs"]
mod templates;

pub(super) use archives::inspect_archives;
pub(super) use samples::{
    check_translation, component_trials, record_trial_extraction, remember_trial, trial_response,
    verify_original_sample,
};
pub(super) use templates::can_prepare_for_model;

use samples::{
    check_component_sample, checked_hash, component_known_files, resolve_component_sample,
    sample_hashes_async, try_cached_sample,
};
use templates::{run_template, supported};

const RUNTIME_CHECK: &str = "游戏启动、译文显示、字体及排版尚未实机验证。";
const AUTOMATIC_PHASE_BUDGET: Duration = Duration::from_secs(60);

const MAX_RETAINED_TRIALS: usize = 6;
const MAX_AUTOMATIC_TRIALS_PER_PASS: usize = 3;
const MAX_SKIPPED_TRIAL_NOTES: usize = 6;
const TRIAL_ERROR_PREVIEW_CHARS: usize = 500;
pub(super) const ARCHIVE_ERROR_PREVIEW_CHARS: usize = 240;
pub(super) const MAX_AUTOMATIC_ARCHIVES: usize = 16;
pub(super) const MAX_PROBE_EXECUTABLES: usize = 8;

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

type ArchiveIndexFollowupFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), EngineError>> + Send + 'a>>;

type ArchiveIndexFollowupFn = for<'a, 'request> fn(
    &'a EngineService,
    &'a AdaptationRequest<'request>,
    &'a Inventory,
    &'a mut Vec<Value>,
    &'a [Value],
    &'a CancellationToken,
) -> ArchiveIndexFollowupFuture<'a>;

struct ArchiveIndexFollowup {
    format: &'static str,
    inspect: ArchiveIndexFollowupFn,
}

const ARCHIVE_INDEX_FOLLOWUPS: &[ArchiveIndexFollowup] = &[kirikiri::FOLLOWUP];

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
            if selected.len() > MAX_TRIAL_FILES
                || bytes.is_none_or(|bytes| bytes > MAX_TRIAL_SAMPLE_BYTES)
            {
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
            issues.push(format!(
                "{directory}：{}",
                limit(error, TRIAL_ERROR_PREVIEW_CHARS)
            ));
        }
    }
    if trials > 0 || !components.is_empty() || !issues.is_empty() {
        state.extra.insert("workspaceSamples".into(), json!({"trialCount":trials,"components":components,"issues":issues,"runtimeStatus":"not-tested"}));
    } else {
        state.extra.remove("workspaceSamples");
    }
    Ok(())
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

#[cfg(test)]
#[path = "adaptation_automatic/tests.rs"]
mod tests;
