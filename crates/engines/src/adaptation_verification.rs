//! Packaging and verification shared by model-driven adapter tools.
use super::*;
use crate::launch_companions;
use crate::protocol::{BuildMode, ProbeResult};

pub(super) use crate::service::VERIFIER_REVISION;

fn legacy_exit_only_failure(cache: &Value) -> bool {
    cache["readsAdapterFailureResponse"] != true
        && cache["result"]["passed"] == false
        && cache["result"]["issues"].as_array().is_some_and(|issues| {
            issues.iter().any(|issue| {
                issue["code"] == "adapter-operation"
                    && issue["actual"]
                        .as_str()
                        .is_some_and(|actual| actual.starts_with("适配器处理失败：工具退出："))
            })
        })
}

fn verified_public_dependency(
    service: &EngineService,
    state: &Session,
    path: &str,
    digest: &str,
) -> Result<bool, EngineError> {
    if !path.starts_with("tools/") {
        return Ok(false);
    }
    let relative = workspace_file(path);
    if components::matches_shipped_dependency(service, &relative, digest)? {
        return Ok(true);
    }
    let Some(source) = state
        .extra
        .get("toolSources")
        .and_then(|sources| sources.get(&relative))
    else {
        return Ok(false);
    };
    if source["sha256"] != digest {
        return Ok(false);
    }
    let Some(url) = source["url"].as_str() else {
        return Ok(false);
    };
    service.has_verified_public_download(url, digest)
}

fn input_file_error(path: &Path, error: std::io::Error) -> EngineError {
    EngineError::Io(std::io::Error::new(
        error.kind(),
        format!("无法读取验收资源 {}：{error}", path.display()),
    ))
}

fn samples(coverage: &Value) -> Value {
    coverage
        .get("samples")
        .cloned()
        .unwrap_or_else(|| json!([]))
}

fn validate_release_selection(selection: &[ReleaseFile]) -> Result<Vec<ReleaseFile>, EngineError> {
    if selection.is_empty() || selection.len() > 512 {
        return Err(EngineError::Rejected("发布清单需包含 1 到 512 项。".into()));
    }
    let mut selected = Vec::with_capacity(selection.len());
    let mut paths = BTreeSet::new();
    for file in selection {
        if file.path.encode_utf16().count() > 512
            || file.path.contains('\\')
            || file
                .path
                .split('/')
                .any(|part| matches!(part, "" | "." | ".."))
            || !paths.insert(file.path.to_lowercase())
        {
            return Err(EngineError::Rejected(format!(
                "发布文件需要不重复的规范相对路径：{}",
                file.path
            )));
        }
        select_release(&mut selected, file.clone())?;
    }
    if !selected
        .iter()
        .any(|file| file.path == "src/adapter.py" && file.role == "source")
    {
        return Err(EngineError::Rejected(
            "发布选择必须包含 src/adapter.py。".into(),
        ));
    }
    selected.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(selected)
}

fn require_launch_resources(state: &Session, inputs: &AdaptationInputs) -> Result<(), EngineError> {
    let profiles = state
        .extra
        .get("launchInspection")
        .and_then(|inspection| inspection["localeProfiles"].as_array());
    let approved = state.extra.get("resourceHashes").and_then(Value::as_object);
    let staged = |path: &str| {
        approved.is_some_and(|files| files.keys().any(|file| file.eq_ignore_ascii_case(path)))
    };
    for profile in profiles.into_iter().flatten() {
        if profile["executable"]
            .as_str()
            .is_some_and(|path| !inputs.excludes(path) && staged(path))
            && let Some(path) = profile["path"].as_str()
            && !inputs.excludes(path)
            && !staged(path)
        {
            return Err(EngineError::Rejected(format!(
                "所选程序有转区配置尚未纳入验证，请 stage_resources 并声明资源发现规则：{path}"
            )));
        }
    }
    Ok(())
}

pub(super) const MILESTONE_NONE: u32 = 0;
pub(super) const MILESTONE_COMPILED: u32 = 1;
pub(super) const MILESTONE_DISCOVERY: u32 = 2;
pub(super) const MILESTONE_ORIGINAL_ROUNDTRIP: u32 = 3;
pub(super) const MILESTONE_COMPLETE: u32 = 4;

fn progress(state: &mut Session, milestone: u32) {
    let previous = state
        .extra
        .get("highestVerificationMilestone")
        .and_then(|value| {
            value.as_u64().or_else(|| match value.as_str()? {
                "None" => Some(u64::from(MILESTONE_NONE)),
                "Compiled" => Some(u64::from(MILESTONE_COMPILED)),
                "Discovery" => Some(u64::from(MILESTONE_DISCOVERY)),
                "OriginalRoundtrip" => Some(u64::from(MILESTONE_ORIGINAL_ROUNDTRIP)),
                "Complete" => Some(u64::from(MILESTONE_COMPLETE)),
                _ => None,
            })
        })
        .unwrap_or(0);
    if u64::from(milestone) > previous || milestone == MILESTONE_COMPLETE {
        if u64::from(milestone) > previous {
            state
                .record
                .extra
                .insert("highestVerificationMilestone".into(), json!(milestone));
        }
        state.record.extra.insert(
            "lastVerificationProgressTurn".into(),
            json!(state.record.total_turns),
        );
    }
}

fn report_verification_progress(
    state: &mut Session,
    result: &Value,
    original_roundtrip_passed: bool,
    callback: ProgressCallback<'_>,
) {
    let stage = result["stage"].as_str().unwrap_or_default();
    let passed = result["passed"] == true;
    let message = match (stage, passed) {
        ("discovery", true) => "已确认适配器能识别当前游戏资源；提取和中文回填尚未验收。",
        ("finish-ready", true) if result["coveragePending"] == true => {
            "当前选中资源验收已通过，主要文字覆盖仍待确认。"
        }
        ("finish-ready", true)
            if result["pendingCoverage"]
                .as_array()
                .is_some_and(|items| !items.is_empty()) =>
        {
            "当前选中资源验收已通过，仍有已登记的文字遗漏。"
        }
        ("finish-ready", true) => {
            "原文回填、中文回填和局部试译的资源验收已通过；游戏启动与显示仍需实际验证。"
        }
        ("trial", true) => "所选资源的小范围试验已通过；仍需完整资源验收，游戏启动与显示尚未验证。",
        ("verification", false) if original_roundtrip_passed => {
            "原文回填已通过逐字节验证；中文或局部试译验收尚未通过，正在修复。"
        }
        _ => return,
    };
    state.update_progress("verified", message, Some("test_adapter"), false, callback);
}

fn evidence<'a>(
    request: &AdaptationRequest<'a>,
    state: &Session,
    trial: Option<&[String]>,
) -> (Value, Vec<&'a TranslationUnit>) {
    let mut coverage = state.text_coverage.clone();
    let included = |path: &str| {
        trial.is_none_or(|files| {
            files
                .iter()
                .any(|file| file.eq_ignore_ascii_case(&path.replace('\\', "/")))
        })
    };
    coverage["samples"] = json!(
        samples(&coverage)
            .as_array()
            .into_iter()
            .flatten()
            .filter(|sample| sample["resourcePath"].as_str().is_some_and(&included))
            .collect::<Vec<_>>()
    );
    let baseline = if request.objective.eq_ignore_ascii_case("repair") {
        request
            .baseline_units
            .iter()
            .filter(|unit| included(&unit.resource_path))
            .collect()
    } else {
        vec![]
    };
    (coverage, baseline)
}

fn failed_build_translations<'a>(
    request: &'a AdaptationRequest<'_>,
    trial: Option<&[String]>,
) -> Option<Cow<'a, BTreeMap<String, String>>> {
    let translations = request.inputs.failed_build_translations.as_deref()?;
    if !request.objective.eq_ignore_ascii_case("repair") || translations.is_empty() {
        return None;
    }
    let Some(trial) = trial else {
        return Some(Cow::Borrowed(translations));
    };
    let selected = request
        .baseline_units
        .iter()
        .filter(|unit| {
            trial
                .iter()
                .any(|file| file.eq_ignore_ascii_case(&unit.resource_path.replace('\\', "/")))
        })
        .filter_map(|unit| Some((unit.id.clone(), translations.get(&unit.id)?.clone())))
        .collect::<BTreeMap<_, _>>();
    (!selected.is_empty()).then_some(Cow::Owned(selected))
}

#[derive(Default)]
pub(super) struct FingerprintStats {
    fingerprint_ms: u128,
    discovery_ms: u128,
    passes: u64,
    hashed_files: u64,
    hashed_bytes: u64,
    identity_files: u64,
    game_files: BTreeSet<String>,
    staged_files: BTreeSet<String>,
    candidate_files: usize,
    candidate_bytes: u64,
    discovery_read_files: u64,
    discovery_read_bytes: u64,
}

impl FingerprintStats {
    fn record_probe(&mut self, evidence: &Value) {
        self.discovery_read_files += evidence["readFiles"].as_u64().unwrap_or(0);
        self.discovery_read_bytes += evidence["readBytes"].as_u64().unwrap_or(0);
    }

    fn apply(&self, result: &mut Value) {
        result["fingerprintMs"] = json!(self.fingerprint_ms);
        result["discoveryMs"] = json!(self.discovery_ms);
        result["fingerprintStats"] = json!({
            "passes": self.passes,
            "hashedFiles": self.hashed_files,
            "hashedBytes": self.hashed_bytes,
            "identityFiles": self.identity_files,
            "gameFiles": self.game_files.len(),
            "stagedFiles": self.staged_files.len(),
            "gamePaths": self.game_files.iter().take(8).collect::<Vec<_>>(),
            "stagedPaths": self.staged_files.iter().take(8).collect::<Vec<_>>(),
            "pathsTruncated": self.game_files.len() > 8 || self.staged_files.len() > 8,
            "candidateFiles": self.candidate_files,
            "candidateBytes": self.candidate_bytes,
            "discoveryReadFiles": self.discovery_read_files,
            "discoveryReadBytes": self.discovery_read_bytes,
        });
    }
}

struct DiscoveryInputs {
    evidence: Value,
    probe: ProbeResult,
    fixed_encoding_target: Option<String>,
    display_dependencies: Result<Option<String>, EngineError>,
    resources: Vec<String>,
    game_launch_files: Vec<String>,
    staged_launch_files: Vec<String>,
    complete: bool,
}

struct InputFingerprint {
    digest: String,
    base_digest: String,
    staged_hashes: BTreeMap<String, String>,
}

fn file_identities(
    root: &Path,
    files: &BTreeSet<String>,
    inputs: &AdaptationInputs,
) -> Result<BTreeMap<String, Value>, EngineError> {
    files
        .iter()
        .map(|file| {
            let path = inputs.file(root, file)?;
            let metadata = path.metadata().map_err(|error| input_file_error(&path, error))?;
            Ok((
                file.clone(),
                json!({
                    "length": metadata.len(),
                    "modified": format!("{:?}", metadata.modified().map_err(|error| input_file_error(&path, error))?),
                    "created": metadata.created().ok().map(|time| format!("{time:?}")),
                }),
            ))
        })
        .collect()
}

pub(super) fn input_hashes(
    root: &Path,
    files: &BTreeSet<String>,
    inputs: &AdaptationInputs,
    stats: &mut FingerprintStats,
) -> Result<BTreeMap<String, String>, EngineError> {
    files
        .iter()
        .map(|file| {
            let path = inputs.file(root, file)?;
            stats.hashed_bytes += path
                .metadata()
                .map_err(|error| input_file_error(&path, error))?
                .len();
            stats.hashed_files += 1;
            let digest = hash_file(&path).map_err(|error| match error {
                gamel10n_translation::files::FileError::Io { source, .. } => {
                    input_file_error(&path, source)
                }
                error => file_error(error),
            })?;
            if inputs
                .expected_hash(file)
                .is_some_and(|expected| !digest.eq_ignore_ascii_case(expected))
            {
                return Err(EngineError::Rejected(format!(
                    "已绑定的制作输入发生变化：{file}；已有文本基线保留。"
                )));
            }
            Ok((file.clone(), digest))
        })
        .collect()
}

fn candidate_inventory(inventory: &Inventory, patterns: &[String]) -> BTreeMap<String, u64> {
    inventory
        .files
        .iter()
        .filter(|file| {
            patterns
                .iter()
                .any(|pattern| crate::discovery::glob_match(pattern, &file.path))
        })
        .map(|file| (file.path.clone(), file.length))
        .collect()
}

#[expect(
    clippy::too_many_arguments,
    reason = "Discovery checks the existing package against independent game and staged inputs."
)]
async fn discover_inputs(
    service: &EngineService,
    request: &AdaptationRequest<'_>,
    workspace: &Path,
    state: &Session,
    package: &PackageManifest,
    handle: &AdapterHandle,
    trial: Option<&[String]>,
    cancellation: &CancellationToken,
    stats: &mut FingerprintStats,
) -> Result<DiscoveryInputs, EngineError> {
    let staged_root = workspace.join("resources");
    let staged_inputs = resources::inputs(workspace, state)?;
    if let Some(files) = trial {
        let (probe, evidence) = service
            .probe_inputs_with_evidence(handle, &staged_root, files, &staged_inputs, cancellation)
            .await?;
        stats.record_probe(&evidence);
        return Ok(DiscoveryInputs {
            evidence,
            fixed_encoding_target: None,
            display_dependencies: Ok(None),
            probe: probe
                .ok_or_else(|| EngineError::Rejected("适配器未识别所选完整试验资源。".into()))?,
            resources: files.to_vec(),
            game_launch_files: vec![],
            staged_launch_files: vec![],
            complete: true,
        });
    }
    let game = request
        .inputs
        .inventory(Inventory::scan(&request.game_directory)?)?;
    let staged = staged_inputs.inventory(Inventory::scan(&staged_root)?)?;
    let mut patterns = state.resource_patterns.clone();
    if let Some(recognition) = &state.recognition {
        for rule in recognition.required.iter().chain(&recognition.hints) {
            patterns.extend(rule.patterns.iter().cloned());
        }
    }
    patterns.extend([
        format!("**/{}", launch_companions::PROFILE_PATTERN),
        launch_companions::PROFILE_PATTERN.into(),
    ]);
    let game_candidates = candidate_inventory(&game, &patterns);
    let staged_candidates = candidate_inventory(&staged, &patterns);
    stats.candidate_files = game_candidates.len() + staged_candidates.len();
    stats.candidate_bytes = game_candidates
        .values()
        .chain(staged_candidates.values())
        .sum();
    let recognition = game.recognize_with(package.recognition.as_ref(), &|relative| {
        request.inputs.file(&request.game_directory, relative).ok()
    });
    if package.recognition.is_some()
        && recognition.0 == crate::discovery::RecognitionStatus::NoMatch
    {
        return Err(EngineError::Rejected(
            "声明的必要识别条件不符合实际游戏。".into(),
        ));
    }
    let (sample, sample_evidence) = service
        .probe_inputs_with_evidence(
            handle,
            &staged_root,
            &package.resources(&staged),
            &staged_inputs,
            cancellation,
        )
        .await?;
    stats.record_probe(&sample_evidence);
    let sample = sample.ok_or_else(|| {
        EngineError::Rejected("适配器未能识别暂存样本，请检查候选规则与 64 KiB 探测边界。".into())
    })?;
    let (actual, actual_evidence) = service
        .probe_inputs_with_evidence(
            handle,
            &request.game_directory,
            &package.resources(&game),
            &request.inputs,
            cancellation,
        )
        .await?;
    stats.record_probe(&actual_evidence);
    let actual =
        actual.ok_or_else(|| EngineError::Rejected("适配器未能识别真实游戏资源。".into()))?;
    let paths = |files: &[String]| {
        files
            .iter()
            .map(|file| file.replace('\\', "/").to_lowercase())
            .collect::<BTreeSet<_>>()
    };
    let staged_required = paths(&sample.required_files);
    let game_required = paths(&actual.required_files);
    if staged_required != game_required {
        let difference = |left: &BTreeSet<String>, right: &BTreeSet<String>| {
            let mut paths = left.difference(right);
            let mut names = paths
                .by_ref()
                .take(8)
                .map(|path| path.chars().take(160).collect::<String>())
                .collect::<Vec<_>>();
            if paths.next().is_some() {
                names.push("…".into());
            }
            names.join("、")
        };
        return Err(EngineError::Rejected(format!(
            "真实游戏与暂存样本的必需资源不一致。仅真实游戏选择 [{}]，仅暂存样本选择 [{}]。请核对 probe 和资源规则，暂存已确认的必需资源",
            difference(&game_required, &staged_required),
            difference(&staged_required, &game_required),
        )));
    }
    let executable = |probe: &ProbeResult| {
        probe
            .original_executable
            .as_ref()
            .map(|path| path.replace('\\', "/").to_lowercase())
    };
    if executable(&sample) != executable(&actual) {
        return Err(EngineError::Rejected(
            "真实游戏与暂存样本的原启动入口不一致。".into(),
        ));
    }
    // Probe only sees bounded copies; its actual reads and candidate set cover discovery
    // changes without reading the unrelated bodies of unselected archives.
    Ok(DiscoveryInputs {
        fixed_encoding_target: None,
        display_dependencies: Ok(None),
        evidence: json!({
            "gameCandidates":game_candidates,"stagedCandidates":staged_candidates,
            "gameComplete":game.complete,"stagedComplete":staged.complete,
            "recognition":recognition,"sample":sample,"actual":actual,
            "sampleReads":sample_evidence,"actualReads":actual_evidence,
        }),
        resources: actual.required_files.clone(),
        // Resource order and output naming follow the probe on the complete game.
        probe: ProbeResult {
            launch: actual.launch.or(sample.launch),
            ..actual
        },
        game_launch_files: launch_companions::profile_files(&game),
        staged_launch_files: launch_companions::profile_files(&staged),
        complete: game.complete && staged.complete,
    })
}

fn fingerprint(
    request: &AdaptationRequest<'_>,
    workspace: &Path,
    state: &Session,
    discovery_only: bool,
    trial: Option<&[String]>,
    discovery: &DiscoveryInputs,
    stats: &mut FingerprintStats,
) -> Result<InputFingerprint, EngineError> {
    let approved: BTreeMap<String, String> = serde_json::from_value(
        state
            .extra
            .get("resourceHashes")
            .cloned()
            .unwrap_or_else(|| json!({})),
    )?;
    if approved.is_empty() {
        return Err(EngineError::Rejected(
            "请先 stage_resources 选择用于验证的真实资源。".into(),
        ));
    }
    let staged_root = workspace.join("resources");
    let staged_bindings = resources::inputs(workspace, state)?;
    let mut game_files: BTreeSet<_> = discovery.resources.iter().cloned().collect();
    let mut staged_files = game_files.clone();
    if let Some(files) = trial {
        game_files.extend(files.iter().cloned());
        staged_files.extend(files.iter().cloned());
    } else {
        game_files.extend(discovery.game_launch_files.iter().cloned());
        staged_files.extend(discovery.staged_launch_files.iter().cloned());
        game_files.extend(approved.keys().cloned());
        staged_files.extend(approved.keys().cloned());
    }
    stats.passes += 1;
    stats.game_files.extend(game_files.iter().cloned());
    stats.staged_files.extend(staged_files.iter().cloned());
    let (game_inputs, staged_inputs, staged_hashes) = if discovery_only {
        // Bounded probe evidence plus file metadata is sufficient for discovery reuse.
        // Full and trial verification still establish byte-for-byte source integrity.
        let game_inputs = file_identities(&request.game_directory, &game_files, &request.inputs)?;
        let staged_inputs = file_identities(&staged_root, &staged_files, &staged_bindings)?;
        stats.identity_files += (game_inputs.len() + staged_inputs.len()) as u64;
        (json!(game_inputs), json!(staged_inputs), BTreeMap::new())
    } else {
        let game_hashes =
            input_hashes(&request.game_directory, &game_files, &request.inputs, stats)?;
        let mut staged_hashes = BTreeMap::new();
        let mut separate = BTreeSet::new();
        for path in &staged_files {
            if let Some(digest) = game_hashes.get(path)
                && request.inputs.file(&request.game_directory, path)?
                    == staged_bindings.file(&staged_root, path)?
            {
                staged_hashes.insert(path.clone(), digest.clone());
            } else {
                separate.insert(path.clone());
            }
        }
        staged_hashes.extend(input_hashes(
            &staged_root,
            &separate,
            &staged_bindings,
            stats,
        )?);
        for (path, hash) in &approved {
            if trial.is_some_and(|files| !files.iter().any(|file| file.eq_ignore_ascii_case(path)))
            {
                continue;
            }
            if game_hashes.get(path) != Some(hash) || staged_hashes.get(path) != Some(hash) {
                return Err(EngineError::Rejected(format!(
                    "原资源或工作副本发生变化，请重新 stage_resources 并验证：{path}"
                )));
            }
        }
        for path in &discovery.resources {
            if game_hashes.get(path) != staged_hashes.get(path) {
                return Err(EngineError::Rejected(format!(
                    "真实游戏与暂存必需资源内容不一致，请重新 stage_resources：{path}"
                )));
            }
        }
        (json!(game_hashes), json!(staged_hashes), staged_hashes)
    };
    let (coverage, baseline) = evidence(request, state, trial);
    let failed_build_translations = failed_build_translations(request, trial);
    let implementation = workspace_fingerprint(workspace, state)?;
    let approved = approved
        .iter()
        .filter(|(path, _)| {
            trial.is_none_or(|files| files.iter().any(|file| file.eq_ignore_ascii_case(path)))
        })
        .collect::<BTreeMap<_, _>>();
    // Preserve the saved fingerprint and separately identify the inputs to the roundtrip checks.
    let digest_inputs = |include_coverage| -> Result<String, EngineError> {
        let mut hash = Sha256::new();
        let mut serializer = serde_json::Serializer::new(&mut hash);
        let mut inputs = serializer.serialize_map(None)?;
        inputs.serialize_entry("cacheSchema", &4)?;
        inputs.serialize_entry("verifierRevision", &VERIFIER_REVISION)?;
        inputs.serialize_entry("host", "rust-python-v2")?;
        inputs.serialize_entry("implementation", &implementation)?;
        inputs.serialize_entry("gameDirectory", &request.game_directory)?;
        inputs.serialize_entry("discovery", &discovery.evidence)?;
        inputs.serialize_entry("gameResources", &game_inputs)?;
        inputs.serialize_entry("stagedResources", &staged_inputs)?;
        inputs.serialize_entry("approvedResources", &approved)?;
        inputs.serialize_entry("objective", &request.objective)?;
        if let Some(language) = &discovery.fixed_encoding_target {
            inputs.serialize_entry("fixedEncodingTarget", language)?;
        }
        if let Ok(Some(dependencies)) = &discovery.display_dependencies {
            inputs.serialize_entry("displayDependencies", dependencies)?;
        }
        inputs.serialize_entry("baseline", &baseline)?;
        if let Some(translations) = &failed_build_translations {
            inputs.serialize_entry("failedBuildTranslations", translations.as_ref())?;
            inputs.serialize_entry("failedBuildTargetLanguage", &request.inputs.target_language)?;
        }
        if include_coverage {
            inputs.serialize_entry("coverage", &samples(&coverage))?;
        }
        inputs.serialize_entry("launchInspection", &state.extra.get("launchInspection"))?;
        inputs.serialize_entry("discoveryOnly", &discovery_only)?;
        inputs.serialize_entry("trialFiles", &trial)?;
        if let Some(check) = state.extra.get("dialogueFontRepair") {
            inputs.serialize_entry("dialogueFontRepair", check)?;
        }
        inputs.end()?;
        Ok(format!("{:x}", hash.finalize()))
    };
    Ok(InputFingerprint {
        digest: digest_inputs(true)?,
        base_digest: digest_inputs(false)?,
        staged_hashes,
    })
}

pub(super) fn current_test_arguments(state: &Session) -> Value {
    json!({
        "kind": state.family["kind"],
        "key": state.family["key"],
        "name": state.family["name"],
        "resourcePatterns": state.resource_patterns,
    })
}

pub(super) fn full_build_timed_out(result: &Value) -> bool {
    result["passed"] == false
        && matches!(
            result["stage"].as_str(),
            Some("verification" | "full-build-retest")
        )
        && result["issues"].as_array().is_some_and(|issues| {
            issues.iter().any(|issue| {
                issue["stage"] == "full-translation-build" && issue["code"] == "timeout"
            })
        })
}

fn refresh_result(mut result: Value, state: &Session, reused: bool) -> Value {
    result["reused"] = json!(reused);
    result["runtimeTested"] = json!(false);
    result["pendingCoverage"] = json!(coverage_list(state, "pending"));
    result["runtimeChecks"] = json!(coverage_list(state, "runtimeChecks"));
    let continuing_full_build_retest = result["passed"] == false
        && result["stage"] == "full-build-retest"
        && workflow::awaiting_full_build_retest(state);
    if full_build_timed_out(&result) || continuing_full_build_retest {
        let mut arguments = current_test_arguments(state);
        arguments["fullBuildOnly"] = json!(true);
        result["retestCall"] = json!({"tool":"test_adapter","arguments":arguments});
        result["nextAction"] =
            json!("完成构建修复后，用 retestCall 复测全量构建。构建复测通过后宿主继续完整验收。");
    } else if result["passed"] == false
        && matches!(
            result["issues"]
                .get(0)
                .and_then(|issue| issue["stage"].as_str()),
            Some("partial-translation-build" | "full-translation-build")
        )
    {
        result["nextAction"] = json!(
            "优先用诊断中的原始成员、伴随文件和出错译文局部复现。修复后比对写入与复提结果，覆盖同一失败条件，再执行完整 test_adapter。"
        );
    }
    if reused {
        for key in ["compileMs", "discoveryMs", "verificationMs"] {
            result[key] = json!(0);
        }
    }
    result
}

fn accept(
    state: &mut Session,
    package: Value,
    implementation: &str,
    verification: VerificationResult,
    request: &AdaptationRequest<'_>,
) -> Result<(), EngineError> {
    let context = verification_context(request, state, package["fixedEncodingTarget"].as_str())?;
    state.verified_package = Some(package);
    state.verified_fingerprint = Some(implementation.into());
    state.verification = Some(verification);
    state
        .extra
        .insert("rustVerifiedContextFingerprint".into(), json!(context));
    state.record.extra.insert(
        "rustVerifiedCoverageFingerprint".into(),
        json!(hash_text(&samples(&state.record.text_coverage).to_string())),
    );
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "The two fingerprint layers share the package, resource scope and execution controls."
)]
async fn inspect_inputs(
    service: &EngineService,
    request: &AdaptationRequest<'_>,
    workspace: &Path,
    state: &Session,
    package: &PackageManifest,
    handle: &AdapterHandle,
    discovery_only: bool,
    full_build_only: bool,
    trial: Option<&[String]>,
    cancellation: &CancellationToken,
    stats: &mut FingerprintStats,
) -> Result<(DiscoveryInputs, InputFingerprint), EngineError> {
    let started = Instant::now();
    let discovery = discover_inputs(
        service,
        request,
        workspace,
        state,
        package,
        handle,
        trial,
        cancellation,
        stats,
    )
    .await;
    stats.discovery_ms += started.elapsed().as_millis();
    let mut discovery = discovery?;
    if !discovery_only {
        discovery.fixed_encoding_target = request
            .inputs
            .fixed_output_encoding_target(handle, Some(&discovery.probe))?
            .map(str::to_owned);
        if !full_build_only {
            discovery.display_dependencies = service.display_verification_fingerprint(
                handle,
                &workspace.join("resources"),
                &discovery.resources,
                &resources::inputs(workspace, state)?,
            );
        }
    }
    let started = Instant::now();
    let fingerprint = fingerprint(
        request,
        workspace,
        state,
        discovery_only,
        trial,
        &discovery,
        stats,
    );
    stats.fingerprint_ms += started.elapsed().as_millis();
    Ok((discovery, fingerprint?))
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct TestArguments {
    kind: String,
    key: String,
    name: String,
    resource_patterns: Vec<String>,
}

impl TestArguments {
    pub(super) fn parse(args: &Value) -> Result<Self, EngineError> {
        let value: Self = serde_json::from_value(args.clone())?;
        validate_family(&value.kind, &value.key, &value.name)?;
        if value.resource_patterns.len() > 1024 {
            return Err(EngineError::Protocol("数组参数过长。".into()));
        }
        for pattern in &value.resource_patterns {
            validate_pattern(pattern)?;
        }
        Ok(value)
    }
}

async fn replay_archive_member(
    service: &EngineService,
    workspace: &Path,
    state: &Session,
    adapter: &AdapterHandle,
    previous: &VerificationResult,
    cancellation: &CancellationToken,
) -> Result<bool, EngineError> {
    let (Some(retry), Some(issue)) = (&previous.archive_member_retry, previous.issues.first())
    else {
        return Ok(false);
    };
    let Some(unit_id) = issue.unit_id.as_deref() else {
        return Ok(false);
    };
    let Some(retry_spec) = crate::adaptation_assets::archive_member_retry_spec(&retry.resource)
    else {
        return Ok(false);
    };
    if !matches!(adapter, AdapterHandle::Python { .. })
        || retry.members.is_empty()
        || retry.members.len() > 3
        || retry.translations.is_empty()
        || retry.translations.len() > 2
    {
        return Ok(false);
    }
    let archive = resources::file(workspace, state, &format!("resources/{}", retry.resource))?;
    let _locked = crate::source::lock_inputs(
        &BTreeMap::from([(retry.resource.clone(), archive.clone())]),
        cancellation,
    )?;
    let scratch = tempfile::Builder::new()
        .prefix("member-retest-")
        .tempdir()?;
    let reference = service.adaptation_reference(workspace, state)?;
    let library = service.reference_library(&reference)?;
    let sample = service.helper(
        &json!({"operation":"archive_samples","format":retry_spec.format,"archive":archive,
            "components":service.asset_root.join(crate::service::ADAPTER_COMPONENTS_DIR),
            "members":retry.members,"directory":scratch.path(),"library":library,"timeoutSeconds":ARCHIVE_SAMPLE_HELPER_TIMEOUT_SECS}),
        cancellation,
    ).await?;
    if sample["status"] != "sampled" {
        return Ok(false);
    }
    let source = scratch.path().join("source");
    let target = resolve_relative(&source, &retry.resource)?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::rename(scratch.path().join(retry_spec.fixture_file), target)?;
    let resources = vec![retry.resource.clone()];
    let mut extract = AdapterRequest::new("extract", &source);
    extract.resource_files = Some(resources.clone());
    let Some(original) = service
        .execute(adapter, &extract, cancellation)
        .await?
        .extraction
    else {
        return Ok(false);
    };
    let Some(unit) = original.units.iter().find(|unit| unit.id == unit_id) else {
        return Ok(false);
    };
    let expected_speaker = serde_json::from_str::<Option<String>>(&issue.expected).ok();
    if expected_speaker.as_ref() != Some(&unit.speaker)
        || unit.resource_path != retry.resource
        || !retry
            .translations
            .keys()
            .all(|id| original.units.iter().any(|unit| &unit.id == id))
    {
        return Ok(false);
    }
    let output = scratch.path().join("output");
    fs::create_dir(&output)?;
    let mut build = AdapterRequest::new("build", &source);
    build.resource_files = Some(resources.clone());
    build.output_directory = Some(output.clone());
    build.translations = Some(Arc::new(retry.translations.clone()));
    let Some(built) = service.execute(adapter, &build, cancellation).await?.build else {
        return Ok(false);
    };
    if built.mode != BuildMode::Replace {
        return Ok(false);
    }
    let extract = built.extraction_request(&source, &output, &resources);
    let Some(rebuilt) = service
        .execute(adapter, &extract, cancellation)
        .await?
        .extraction
    else {
        return Ok(false);
    };
    let Some(actual) = rebuilt.units.iter().find(|unit| unit.id == unit_id) else {
        return Ok(false);
    };
    let expected = retry.translations.get(unit_id).unwrap_or(&unit.source_text);
    let difference =
        crate::VerificationIssue::new(crate::VerificationIssueCode::IdentityMismatch, &issue.stage)
            .unit_difference(unit, Some(actual), expected, false, true);
    let actual_speaker = serde_json::from_str::<Option<String>>(&issue.actual).ok();
    Ok(actual_speaker.as_ref() == Some(&actual.speaker)
        && difference.field_differences == issue.field_differences
        && retry.translations.iter().all(|(id, translation)| {
            rebuilt
                .units
                .iter()
                .any(|unit| &unit.id == id && &unit.source_text == translation)
        }))
}

pub(super) async fn test_adapter(
    service: &EngineService,
    request: &AdaptationRequest<'_>,
    workspace: &Path,
    state: &mut Session,
    args: &Value,
    cancellation: &CancellationToken,
    callback: ProgressCallback<'_>,
) -> Result<Value, EngineError> {
    let changes = resources::reconcile(request, workspace, state, cancellation, callback)?;
    if !changes.is_empty() {
        EngineService::report(
            callback,
            "更新验证资源",
            format!(
                "已同步制作输入，更新 {} 个资源副本，移除 {} 个过期记录。",
                changes.rebound.len(),
                changes.removed.len()
            ),
        );
        state.extra.insert("resourceChanges".into(), json!(changes));
    }
    // Applying new coverage samples invalidates publication eligibility immediately.
    let previous_receipt = state
        .verified_package
        .clone()
        .zip(state.verified_fingerprint.clone());
    let scope = TestScope::configure(workspace, state, args)?;
    let full = !scope.discovery_only && scope.trial.is_none() && !scope.full_build_only;
    let previous_member_failure = if full && state.workflow.running.is_some() {
        state
            .verification
            .as_ref()
            .filter(|previous| !previous.passed && previous.archive_member_retry.is_some())
            .cloned()
    } else {
        None
    };
    let previous_full_verification = if full {
        state.coverage_retry.take().or_else(|| {
            let verification = state.verification.take().filter(|verification| {
                verification.passed
                    && verification.original_roundtrip_passed
                    && verification.verified_extraction.is_some()
            })?;
            let (package, implementation) = previous_receipt?;
            Some(PreviousVerification {
                package,
                implementation,
                input: state
                    .extra
                    .get(VERIFICATION_CACHE_KEY)?
                    .get("fingerprint")?
                    .clone(),
                result: verification,
            })
        })
    } else {
        None
    };
    state.verified_package = None;
    state.verified_fingerprint = None;
    if scope.trial.is_none() {
        if !scope.full_build_only {
            state.verification = None;
        }
        require_launch_resources(state, &request.inputs)?;
    }
    let package = prepare_test_package(service, workspace, state, &scope, cancellation).await?;
    state.extra.remove(scope.cache_key());
    let mut test = AdapterTest {
        service,
        request,
        workspace,
        scope: &scope,
        package: &package,
        cancellation,
        callback,
        stats: FingerprintStats::default(),
        cacheable: true,
        reused: false,
        input: None,
        base_input: None,
        display_dependencies: None,
        probe: None,
        verification: None,
        verification_ms: 0,
        verification_directory: None,
        stage: if scope.trial.is_some() {
            "trial"
        } else {
            "discovery"
        },
    };
    let checked = test
        .verify(state, previous_member_failure, previous_full_verification)
        .await;
    test.finish(state, checked).await
}

struct TestScope {
    id: String,
    trial: Option<Vec<String>>,
    discovery_only: bool,
    full_build_only: bool,
}

impl TestScope {
    fn configure(workspace: &Path, state: &mut Session, args: &Value) -> Result<Self, EngineError> {
        let parameters = TestArguments::parse(
            &json!({"kind":text(args,"kind")?,"key":text(args,"key")?,"name":text(args,"name")?,"resourcePatterns":strings(args,"resourcePatterns")?}),
        )?;
        state.family = json!({"kind":parameters.kind,"key":parameters.key,"name":parameters.name});
        state.resource_patterns = parameters.resource_patterns;
        if let Some(recognition) = args.get("recognition") {
            state.recognition = if recognition.is_null() {
                None
            } else {
                Some(serde_json::from_value(recognition.clone())?)
            };
        }
        if let Some(recognition) = &state.recognition {
            recognition.validate()?;
        }
        if let Some(selection) = args.get("releaseFiles") {
            let mut selection: Vec<ReleaseFile> = serde_json::from_value(selection.clone())?;
            components::retain_release_sources(&state.release_files, &mut selection)?;
            state.release_files = validate_release_selection(&selection)?;
        }
        apply_coverage(state, args)?;
        let discovery_only = args
            .get("discoveryOnly")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let full_build_only = args["fullBuildOnly"] == true;
        if full_build_only && (discovery_only || args.get("trialFiles").is_some()) {
            return Err(EngineError::Rejected(
                "fullBuildOnly 需要使用完整资源范围，不能与 discoveryOnly 或 trialFiles 同时使用。"
                    .into(),
            ));
        }
        let trial = args
            .get("trialFiles")
            .map(|value| serde_json::from_value::<Vec<String>>(value.clone()))
            .transpose()?
            .map(|files| {
                files
                    .into_iter()
                    .map(|file| file.replace('\\', "/"))
                    .collect::<Vec<_>>()
            });
        if let Some(files) = &trial {
            if discovery_only {
                return Err(EngineError::Rejected(
                    "trialFiles 与 discoveryOnly 不能同时使用。".into(),
                ));
            }
            let unique: BTreeSet<_> = files.iter().map(|file| file.to_lowercase()).collect();
            if files.is_empty() || files.len() > MAX_TRIAL_FILES || unique.len() != files.len() {
                return Err(EngineError::Rejected(format!(
                    "trialFiles 需要 1–{MAX_TRIAL_FILES} 个不重复的完整资源路径。"
                )));
            }
            let approved = state.extra.get("resourceHashes");
            for file in files {
                resolve_relative(&workspace.join("resources"), file)?;
                if approved.and_then(|value| value.get(file)).is_none() {
                    return Err(EngineError::Rejected(format!(
                        "试验资源尚未 stage_resources：{file}"
                    )));
                }
            }
        }
        Ok(Self {
            id: format!("{}.{}", parameters.kind, parameters.key),
            discovery_only,
            full_build_only,
            trial,
        })
    }
    fn cache_key(&self) -> &'static str {
        if self.discovery_only {
            DISCOVERY_VERIFICATION_CACHE_KEY
        } else if self.full_build_only {
            FULL_BUILD_VERIFICATION_CACHE_KEY
        } else if self.trial.is_some() {
            TRIAL_VERIFICATION_CACHE_KEY
        } else {
            VERIFICATION_CACHE_KEY
        }
    }
}

struct TestPackage {
    implementation: String,
    directory: PathBuf,
    manifest_hash: String,
    parsed: PackageManifest,
    handle: AdapterHandle,
    cached: Option<Value>,
    reused_package: bool,
    compile_ms: u128,
}

pub(super) fn build_directory(workspace: &Path, implementation: &str) -> PathBuf {
    workspace.join("builds").join(&implementation[..20])
}

async fn prepare_test_package(
    service: &EngineService,
    workspace: &Path,
    state: &mut Session,
    scope: &TestScope,
    cancellation: &CancellationToken,
) -> Result<TestPackage, EngineError> {
    let preparation_started = Instant::now();
    service.bind_reference(workspace, state, None, false, cancellation)?;
    state.release_files = validate_release_selection(&state.release_files)?;
    if state
        .extra
        .get("resourceHashes")
        .and_then(Value::as_object)
        .is_none_or(|files| files.is_empty())
    {
        return Err(EngineError::Rejected(
            "请先 stage_resources 选择用于验证的真实资源。".into(),
        ));
    }
    let implementation = workspace_fingerprint(workspace, state)?;
    let cache_key = scope.cache_key();
    let cached = state.extra.get(cache_key).cloned().filter(|cache| {
        cache["revision"] == VERIFIER_REVISION && cache["implementation"] == implementation
    });
    let directory = build_directory(workspace, &implementation);
    let package = directory.join("package");
    let prepared = cached_test_package(service, &package, cached.as_ref(), cancellation).await?;
    let package_was_valid = prepared.is_some();
    let id = &scope.id;
    let version = &implementation[..16];
    let (parsed, handle) = if let Some(prepared) = prepared {
        prepared
    } else {
        if package.try_exists()? {
            fs::remove_dir_all(&package)?;
        }
        fs::create_dir_all(&package)?;
        let approved: BTreeMap<String, String> = serde_json::from_value(
            state
                .extra
                .get("resourceHashes")
                .cloned()
                .unwrap_or_else(|| json!({})),
        )?;
        let mut package_files = BTreeMap::new();
        let mut python_files = vec![];
        for file in &state.release_files {
            let source = resolve_relative(workspace, &workspace_file(&file.path))?;
            let digest = hash_file(&source).map_err(file_error)?;
            if approved.values().any(|hash| hash == &digest)
                && !verified_public_dependency(service, state, &file.path, &digest)?
            {
                return Err(EngineError::Rejected(format!(
                    "发布选择包含游戏原始资源：{}。若为公共依赖，请用 download_tool 获取可核实的公开来源；不要通过重命名或打包绕过检查。",
                    file.path
                )));
            }
            let target = resolve_relative(&package, &file.path)?;
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(source, &target)?;
            if file.path.ends_with(".py") {
                python_files.push(target);
            }
            package_files.insert(file.path.clone(), digest);
        }
        if let Err(error) = service
            .helper(
                &json!({"operation":"syntax","files":python_files}),
                cancellation,
            )
            .await
        {
            if matches!(&error, EngineError::Rejected(_))
                && implementation == workspace_fingerprint(workspace, state)?
            {
                state.extra.insert(cache_key.into(),json!({"implementation":implementation,"revision":VERIFIER_REVISION,"compilationError":error.to_string()}));
            }
            return Err(error);
        }
        let sources = package_files
            .iter()
            .filter(|(path, _)| path.starts_with("src/"))
            .collect::<BTreeMap<_, _>>();
        let source_sha256 = hash_text(&serde_json::to_string(&sources)?);
        let assembly_sha256 = package_files
            .get(crate::discovery::ADAPTER_ENTRY_PATH)
            .ok_or_else(|| EngineError::Protocol("缺少适配器入口。".into()))?;
        let manifest = json!({
            "id": id,
            "version": version,
            "manifestVersion": crate::discovery::PYTHON_MANIFEST_VERSION,
            "protocolVersion": crate::protocol::PROTOCOL_VERSION,
            "discoveryIndexVersion": crate::discovery::DISCOVERY_INDEX_VERSION,
            "family": state.family,
            "resourceFiles": [],
            "resourcePatterns": state.resource_patterns,
            "recognition": state.recognition,
            "sourceSha256": source_sha256,
            "assemblySha256": assembly_sha256,
            "packageFiles": package_files,
            "releaseFiles": state.release_files
        });
        write_json(
            &package.join(crate::discovery::PACKAGE_MANIFEST_FILE),
            &manifest,
        )
        .map_err(file_error)?;
        let parsed = PackageManifest::load(&package)?;
        let handle = parsed.handle(&package)?;
        (parsed, handle)
    };
    progress(state, MILESTONE_COMPILED);
    let compile_ms = preparation_started.elapsed().as_millis();
    Ok(TestPackage {
        implementation,
        directory,
        manifest_hash: hash_file(&package.join(crate::discovery::PACKAGE_MANIFEST_FILE))
            .map_err(file_error)?,
        parsed,
        handle,
        cached,
        reused_package: package_was_valid,
        compile_ms,
    })
}

async fn cached_test_package(
    service: &EngineService,
    path: &Path,
    cached: Option<&Value>,
    cancellation: &CancellationToken,
) -> Result<Option<(PackageManifest, AdapterHandle)>, EngineError> {
    let Some(cache) = cached else {
        return Ok(None);
    };
    if let Some(error) = cache["compilationError"].as_str() {
        return Err(EngineError::Rejected(error.into()));
    }
    let Ok((manifest, handle)) = checked_package(path, &cache["package"]) else {
        return Ok(None);
    };
    if service.tool_paths(Some(path), cancellation).await.is_err() {
        return Ok(None);
    }
    Ok(Some((manifest, handle)))
}

pub(super) fn checked_package(
    path: &Path,
    receipt: &Value,
) -> Result<(PackageManifest, AdapterHandle), EngineError> {
    let hash = hash_file(&path.join("package.json")).map_err(file_error)?;
    let manifest = PackageManifest::load(path)?;
    if receipt["manifestSha256"] != hash || receipt["manifest"] != serde_json::to_value(&manifest)?
    {
        return Err(EngineError::Rejected(
            "验收包清单已变化，请重新完整验收。".into(),
        ));
    }
    let handle = manifest.handle(path)?;
    Ok((manifest, handle))
}

#[derive(Clone, Debug)]
pub(super) struct PreviousVerification {
    package: Value,
    implementation: String,
    input: Value,
    result: VerificationResult,
}

struct AdapterTest<'a, 'r> {
    service: &'a EngineService,
    request: &'a AdaptationRequest<'r>,
    workspace: &'a Path,
    cancellation: &'a CancellationToken,
    callback: ProgressCallback<'a>,
    scope: &'a TestScope,
    package: &'a TestPackage,
    stats: FingerprintStats,
    stage: &'a str,
    cacheable: bool,
    reused: bool,
    input: Option<String>,
    base_input: Option<String>,
    display_dependencies: Option<String>,
    probe: Option<ProbeResult>,
    verification: Option<VerificationResult>,
    verification_ms: u128,
    verification_directory: Option<PathBuf>,
}

impl AdapterTest<'_, '_> {
    async fn inspect(
        &mut self,
        state: &Session,
    ) -> Result<(DiscoveryInputs, InputFingerprint), EngineError> {
        inspect_inputs(
            self.service,
            self.request,
            self.workspace,
            state,
            &self.package.parsed,
            &self.package.handle,
            self.scope.discovery_only,
            self.scope.full_build_only,
            self.scope.trial.as_deref(),
            self.cancellation,
            &mut self.stats,
        )
        .await
    }

    async fn verify(
        &mut self,
        state: &mut Session,
        previous_member_failure: Option<VerificationResult>,
        previous_full_verification: Option<PreviousVerification>,
    ) -> Result<bool, EngineError> {
        let (discovery, fingerprint) = self.inspect(state).await?;
        if self.package.implementation != workspace_fingerprint(self.workspace, state)? {
            return Err(EngineError::Rejected(
                "验收准备期间源码或依赖发生变化，请重新验收。".into(),
            ));
        }
        self.input = Some(fingerprint.digest);
        self.base_input = Some(fingerprint.base_digest);
        self.cacheable &= discovery.complete;
        let display_available = discovery.display_dependencies.is_ok();
        self.cacheable &= display_available;
        self.display_dependencies = discovery.display_dependencies.ok().flatten();
        let resources = discovery.resources;
        self.probe = Some(discovery.probe);
        let cached = self.package.cached.as_ref().filter(|cached| {
            display_available
                && self.package.reused_package
                && cached["result"].is_object()
                && !legacy_exit_only_failure(cached)
        });
        let previous_full_verification = previous_full_verification.filter(|previous| {
            cached.is_some_and(|cached| {
                cached["package"] == previous.package
                    && cached["implementation"] == previous.implementation
                    && cached["fingerprint"] == previous.input
            })
        });
        if let Some(cached) = cached
            && self
                .input
                .as_ref()
                .is_some_and(|input| cached["fingerprint"] == *input)
        {
            self.reused = true;
            if !self.scope.discovery_only {
                self.stage = cached["result"]["stage"].as_str().unwrap_or("discovery");
                self.verification = cached
                    .get("verification")
                    .filter(|value| !value.is_null())
                    .map(|value| serde_json::from_value::<VerificationResult>(value.clone()))
                    .transpose()?;
                if self.scope.trial.is_none()
                    && self.stage == "finish-ready"
                    && cached["result"]["passed"] == true
                    && let Some(result) = self.verification.as_mut().filter(|verification| {
                        verification.passed && verification.original_roundtrip_passed
                    })
                    && let Some(previous) = &previous_full_verification
                    && result.resource_hashes == previous.result.resource_hashes
                {
                    result
                        .verified_extraction
                        .clone_from(&previous.result.verified_extraction);
                }
            }
            return Ok(cached["result"]["passed"] == true);
        }
        if let Some(previous) = previous_full_verification
            && let Some(cached) = cached
            && discovery.complete
            && cached["result"]["stage"] == "finish-ready"
            && cached["result"]["passed"] == true
            && self
                .base_input
                .as_ref()
                .is_some_and(|base| cached["baseFingerprint"] == *base)
            && resources.len() == previous.result.resource_hashes.len()
            && resources.iter().all(|resource| {
                previous
                    .result
                    .resource_hashes
                    .get(resource)
                    .is_some_and(|hash| fingerprint.staged_hashes.get(resource) == Some(hash))
            })
            && let Some(extraction) = &previous.result.verified_extraction
            && extraction.matches(
                self.service,
                &self.package.handle,
                &previous.result.resource_hashes,
                &resources,
                self.probe.as_ref(),
            )?
        {
            self.reused = true;
            let coverage = extraction.check_coverage_samples(&state.text_coverage);
            let (passed, result) = match coverage {
                Ok(()) => {
                    self.stage = "finish-ready";
                    (true, previous.result)
                }
                Err(error) => {
                    self.stage = "verification";
                    let mut result = previous.result.clone();
                    result.issues.push(crate::VerificationIssue::from_error(
                        "initial-extraction",
                        &error,
                    ));
                    result.diagnostics = vec![format!("[initial-extraction] {error}")];
                    result.verified_extraction = None;
                    state.coverage_retry = Some(previous);
                    // Keep the resource evidence available for a corrected sample.
                    state
                        .extra
                        .insert(VERIFICATION_CACHE_KEY.into(), cached.clone());
                    (false, result)
                }
            };
            self.verification = Some(result);
            return Ok(passed);
        }
        if self.scope.trial.is_none() {
            progress(state, MILESTONE_DISCOVERY);
        }
        if self.scope.discovery_only {
            return Ok(true);
        }
        self.stage = if self.scope.trial.is_some() {
            "trial"
        } else if self.scope.full_build_only {
            "full-build-retest"
        } else {
            "verification"
        };
        if let Some(previous) = previous_member_failure
            && previous.resource_hashes.len() == resources.len()
            && resources.iter().all(|resource| {
                previous
                    .resource_hashes
                    .get(resource)
                    .is_some_and(|hash| fingerprint.staged_hashes.get(resource) == Some(hash))
            })
            && self.replay_failure(state, previous).await?
        {
            return Ok(false);
        }
        self.verify_resources(
            state,
            &resources,
            &fingerprint.staged_hashes,
            discovery.complete,
        )
        .await
    }

    async fn replay_failure(
        &mut self,
        state: &mut Session,
        mut previous: VerificationResult,
    ) -> Result<bool, EngineError> {
        let started = Instant::now();
        let budget = automatic::Budget::new(self.cancellation, std::time::Duration::from_secs(15));
        match replay_archive_member(
            self.service,
            self.workspace,
            state,
            &self.package.handle,
            &previous,
            &budget.token,
        )
        .await
        {
            Ok(true) => {
                self.stage = "member-retest";
                self.cacheable = false;
                self.verification_ms = started.elapsed().as_millis();
                previous.original_roundtrip_passed = false;
                previous.units = 0;
                previous.extracted_sources.clear();
                previous.stage_timings_ms =
                    BTreeMap::from([(self.stage.into(), self.verification_ms as u64)]);
                previous.diagnostics.truncate(1);
                previous
                    .diagnostics
                    .push("封包成员复测重现了相同的说话人差异。修正后继续完整验收。".into());
                self.verification = Some(previous);
                Ok(true)
            }
            Err(EngineError::Cancelled) if self.cancellation.is_cancelled() => {
                Err(EngineError::Cancelled)
            }
            Err(error @ EngineError::Isolation(_)) => Err(error),
            Ok(false) | Err(_) => Ok(false),
        }
    }
    async fn verify_resources(
        &mut self,
        state: &mut Session,
        resources: &[String],
        staged_hashes: &BTreeMap<String, String>,
        complete: bool,
    ) -> Result<bool, EngineError> {
        let (coverage, baseline) = evidence(self.request, state, self.scope.trial.as_deref());
        let failed_build_translations =
            failed_build_translations(self.request, self.scope.trial.as_deref());
        let output = tempfile::Builder::new()
            .prefix("verification-")
            .tempdir_in(&self.package.directory)?;
        // Reports persist independently of disposable resource and rebuild trees.
        self.verification_directory = Some(self.package.directory.join(
            format!("{}.json", output.path().file_name().unwrap_or_default().to_string_lossy()),
        ));
        let source = resources::source(
            self.workspace,
            state,
            "resources",
            resources,
            self.cancellation,
        )?;
        let started = Instant::now();
        let forward = |event| {
            if let Some(callback) = self.callback {
                callback(state.progress(event));
            }
        };
        let publish_preview = |extraction: Arc<crate::protocol::ExtractionResult>| {
            forward(EngineProgress {
                stage: "验收文本提取".into(),
                message: format!(
                    "已核对 {} 条原文，可在翻译与校对中查看。",
                    extraction.units.len()
                ),
                translation_preview: Some(extraction),
                ..Default::default()
            });
        };
        let glyph_repair = state
            .extra
            .get("dialogueFontRepair")
            .map(|v| serde_json::from_value::<crate::service::glyph_repair::GlyphRepair>(v.clone()))
            .transpose()?;
        let glyph_repair = glyph_repair
            .as_ref()
            .filter(|check| resources.contains(&check.resource));
        let result = if self.scope.full_build_only {
            self.service
                .verify_full_build(
                    &self.package.handle,
                    source.directory(),
                    resources,
                    output.path(),
                    baseline,
                    &coverage,
                    Some(staged_hashes),
                    self.probe.as_ref(),
                    glyph_repair,
                    failed_build_translations.as_deref(),
                    self.request.inputs.target_language.as_deref(),
                    self.cancellation,
                    Some(&forward),
                )
                .await?
        } else {
            self.service
                .verify_with_coverage_cleanup(
                    &self.package.handle,
                    source.directory(),
                    resources,
                    output.path(),
                    baseline,
                    &coverage,
                    Some(staged_hashes),
                    self.probe.as_ref(),
                    glyph_repair,
                    failed_build_translations.as_deref(),
                    self.request.inputs.target_language.as_deref(),
                    (self.scope.trial.is_none() && complete && self.callback.is_some())
                        .then_some(&publish_preview),
                    self.cancellation,
                    Some(&forward),
                )
                .await?
        };
        self.verification_ms = started.elapsed().as_millis();
        self.cacheable &= result.cacheable;
        if self.scope.trial.is_none() && !self.scope.full_build_only {
            if result.original_roundtrip_passed {
                progress(state, MILESTONE_ORIGINAL_ROUNDTRIP);
            }
            if result.passed {
                self.stage = "finish-ready";
            }
        }
        let passed = result.passed;
        self.verification = Some(result);
        Ok(passed)
    }
    async fn finish(
        mut self,
        state: &mut Session,
        checked: Result<bool, EngineError>,
    ) -> Result<Value, EngineError> {
        let (mut passed, mut diagnostics) = match checked {
        Ok(passed) => (
            passed,
            self.verification
                .as_ref()
                .map(|result| result.diagnostics.clone())
                .unwrap_or_else(|| {
                    vec!["真实游戏与样本的探测结果一致；尚未执行完整资源哈希校验、提取及回填验收，不能发布。".into()]
                }),
        ),
        Err(error @ (EngineError::Cancelled | EngineError::Isolation(_))) => return Err(error),
        Err(error) => {
            self.cacheable &= !matches!(&error, EngineError::Io(_) | EngineError::Timeout);
            (false, vec![error.to_string()])
        }
    };
        if self.input.is_some() && !self.reused {
            let final_input = self.inspect(state).await;
            let changed = match final_input {
                Ok((discovery, final_input)) => {
                    self.cacheable &= discovery.complete;
                    self.cacheable &= discovery.display_dependencies.is_ok();
                    (passed && discovery.display_dependencies.is_err())
                        || self.input.as_ref() != Some(&final_input.digest)
                        || self.package.implementation
                            != workspace_fingerprint(self.workspace, state)?
                }
                Err(error @ (EngineError::Cancelled | EngineError::Isolation(_))) => {
                    return Err(error);
                }
                Err(error) => {
                    diagnostics.push(format!("验收输入复核失败：{error}"));
                    true
                }
            };
            if changed {
                passed = false;
                self.cacheable = false;
                if self.stage == "finish-ready" {
                    self.stage = "verification";
                }
                diagnostics.push(
                    "验收期间源码、资源或发现依据发生变化，请重新暂存变化资源并重新验收。".into(),
                );
            }
        }
        self.save_report(state, passed, diagnostics)
    }
    fn save_report(
        self,
        state: &mut Session,
        passed: bool,
        diagnostics: Vec<String>,
    ) -> Result<Value, EngineError> {
        let Self {
            request,
            workspace,
            callback,
            cacheable,
            reused,
            input,
            base_input,
            display_dependencies,
            stage,
            stats,
            probe,
            mut verification,
            verification_directory,
            verification_ms,
            scope,
            package,
            ..
        } = self;
        let compile_ms = package.compile_ms;
        let implementation = &package.implementation;
        let id = &scope.id;
        let version = &implementation[..16];
        let trial = &scope.trial;
        let cache_key = scope.cache_key();
        if let Some(verification) = &mut verification {
            verification.passed = passed;
            verification.cacheable = cacheable;
            verification.diagnostics.clone_from(&diagnostics);
            if let Some(directory) = &verification_directory {
                write_json(directory, verification).map_err(file_error)?;
                // Full issue lists belong to the report rather than recurring session snapshots.
                verification.adapter_issues.clear();
            }
            if trial.is_none() && !scope.full_build_only {
                state.verification = Some(verification.clone());
            }
        }
        if passed && stage == "finish-ready" && !reused {
            progress(state, MILESTONE_COMPLETE);
        }
        let selected = trial
            .as_ref()
            .or_else(|| probe.as_ref().map(|probe| &probe.required_files))
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut package_info = json!({"id":id,"version":version,"manifest":package.parsed,"manifestSha256":package.manifest_hash,"resourceFiles":selected,"resourceHashes":verification.as_ref().map(|result|&result.resource_hashes)});
        if passed && stage == "finish-ready" {
            if let Some(dependencies) = display_dependencies {
                package_info["displayDependencyFingerprint"] = json!(dependencies);
            }
            if let Some(probe) = &probe {
                package_info["probeContext"] = json!(probe.request_context());
            }
            if let Some(language) = request
                .inputs
                .fixed_output_encoding_target(&package.handle, probe.as_ref())?
            {
                package_info["fixedEncodingTarget"] = json!(language);
            }
            accept(
                state,
                package_info.clone(),
                implementation,
                verification
                    .clone()
                    .ok_or_else(|| EngineError::Protocol("完整验收缺少结果。".into()))?,
                request,
            )?;
        }
        let mut result = json!({"passed":passed,"stage":stage,"diagnostics":diagnostics,"id":id,"version":version,"compileMs":compile_ms,"verificationMs":verification_ms,"verificationStagesMs":if reused {None}else{verification.as_ref().map(|result|&result.stage_timings_ms)},"trialFiles":trial,"probe":probe,"nextAction":if !passed{"修复 diagnostics 后重新验收。"}else if stage=="trial"{"小范围试验通过；省略 trialFiles 执行完整验收后才能 finish。"}else if stage=="discovery"{"资源发现通过；执行完整 test_adapter 后才能发布。"}else{"完整资源验收通过，当前目标完成后 finish；已知遗漏需要 allowPartial 并明确披露。"}});
        if scope.full_build_only && passed {
            result["nextAction"] =
                json!("全量构建复测通过。继续完整验收，检查成品回读及其余阶段。");
        }
        result["issues"] = json!(
            verification
                .as_ref()
                .map(|verification| verification.issues.as_slice())
                .unwrap_or_default()
        );
        result["evidenceFile"] = json!(verification_directory.as_ref().and_then(|directory| {
            directory
                .strip_prefix(workspace)
                .ok()
                .map(|path| path.to_string_lossy().replace('\\', "/"))
        }));
        if !passed && result["issues"].as_array().is_none_or(Vec::is_empty) {
            result["issues"] = json!([crate::VerificationIssue::new(
                crate::VerificationIssueCode::AdapterOperation,
                stage
            )
            .difference("verification passes", &diagnostics.join("; "))]);
        }
        if let Some(files) = trial {
            result["trialBytes"] = json!(
                files
                    .iter()
                    .map(
                        |file| resources::file(workspace, state, &format!("resources/{file}"))
                            .and_then(|path| Ok(path.metadata()?.len()))
                    )
                    .sum::<Result<u64, EngineError>>()?
            );
        }
        result = refresh_result(result, state, reused);
        if let Some(verification) = &verification {
            result["units"] = json!(verification.units);
            result["extractedSourceCount"] = json!(verification.extracted_sources.len());
            result["extractedSources"] = json!(
                verification
                    .extracted_sources
                    .iter()
                    .take(8)
                    .collect::<BTreeMap<_, _>>()
            );
        }
        let coverage_pending =
            passed && stage == "finish-ready" && small_extraction_needs_review(request, state);
        result["coveragePending"] = json!(coverage_pending);
        if coverage_pending {
            result["nextAction"] = json!(format!(
                "当前资源仅提取 {} 条文本（少于 {SMALL_EXTRACTION_THRESHOLD} 条），主要文字覆盖待确认。核对 extractedSources 与主要脚本和封包。若发现未纳入的主文本资源，在下次 test_adapter 更新 resourcePatterns 并提交独立 coverageSamples。若确为小体量游戏，提供独立样本并通过完整验收，再在 finish 的 smallGameEvidence 中说明主要文本资源、规模和排除遗漏的依据。仍有已知遗漏时不能发布。",
                verification.as_ref().map_or(0, |result| result.units)
            ));
        }
        report_verification_progress(
            state,
            &result,
            verification
                .as_ref()
                .is_some_and(|result| result.original_roundtrip_passed),
            callback,
        );
        result["compileMs"] = json!(compile_ms);
        stats.apply(&mut result);
        if cacheable
            && input.is_some()
            && !(cache_key == VERIFICATION_CACHE_KEY && state.coverage_retry.is_some())
        {
            state.extra.insert(cache_key.into(),json!({"fingerprint":input,"baseFingerprint":base_input,"implementation":implementation,"revision":VERIFIER_REVISION,"readsAdapterFailureResponse":true,"package":package_info,"verification":verification,"result":result}));
        }
        if !reused
            && trial.is_none()
            && let Some(verification) = &verification
        {
            if !scope.full_build_only {
                components::offer_validation_units(state, verification, &mut result);
            }
            components::offer_performance_components(
                state,
                &package.parsed.package_files,
                verification,
                &mut result,
            );
        }
        if trial.is_none()
            && !scope.full_build_only
            && !state.extra.contains_key("partialBuildAdviceShown")
            && let (Some(probe), Some(verification)) = (&probe, &verification)
            && let Some(opportunity) = components::partial_build_opportunity(
                &package.parsed.package_files,
                package.parsed.family["key"].as_str().unwrap_or_default(),
                probe,
                verification,
            )
        {
            result["partialBuildOpportunity"] = opportunity;
            if passed && !coverage_pending {
                result["nextAction"] = json!(
                    "完整资源验收通过。试译构建较慢，可按 partialBuildOpportunity 接入组件并重验，也可按当前结果 finish。已知遗漏需要 allowPartial 并明确披露。"
                );
            }
            state
                .extra
                .insert("partialBuildAdviceShown".into(), json!(true));
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(root: &Path) -> (EngineService, AdaptationRequest<'static>, PathBuf, Session) {
        let assets = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let service = EngineService::new(&assets, crate::ToolPaths::development())
            .with_shared_directory(root.join("shared"));
        let game = root.join("game");
        let workspace = root.join("project/adaptation/current");
        fs::create_dir_all(&game).expect("game");
        fs::create_dir_all(workspace.join("resources")).expect("resources");
        fs::create_dir_all(workspace.join("src/tools")).expect("source");
        fs::write(game.join("text.json"), "[\"原文\",\"second\"]\n").expect("resource");
        fs::copy(
            game.join("text.json"),
            workspace.join("resources/text.json"),
        )
        .expect("staged resource");
        let adapter = include_str!("../tests/fixtures/json_adapter.py").replace(
            "requiredFiles=['text.json']",
            "requiredFiles=[p for p in r['resourceFiles'] if p.endswith('.json')]",
        );
        fs::write(workspace.join("src/adapter.py"), adapter).expect("adapter");
        let mut state = Session::default();
        state.extra.insert(
            "resourceHashes".into(),
            json!({"text.json":hash_file(&game.join("text.json")).expect("hash")}),
        );
        register_python(&mut state, "src/adapter.py").expect("selection");
        let request = AdaptationRequest {
            game_id: "fixture".into(),
            game_directory: game,
            inputs: AdaptationInputs::default(),
            project_directory: root.join("project"),
            package_directory: root.join("extensions"),
            package_directories: vec![],
            reference_package_directories: vec![],
            indexed_packages: Default::default(),
            user_instruction: String::new(),
            objective: "Develop".into(),
            improve_existing: false,
            require_model_analysis: false,
            resume_session: false,
            reuse_failures: vec![],
            builtin_probes: vec![],
            discovery_inventory: None,
            limits: AdaptationLimits::default(),
            baseline_units: &[],
        };
        (service, request, workspace, state)
    }

    fn arguments() -> Value {
        json!({"kind":"engine","key":"fixture","name":"Fixture","resourcePatterns":["*.json","*.bin"]})
    }

    #[test]
    fn full_build_timeouts_offer_a_callable_retest_with_the_current_scope() {
        let mut state = Session::default();
        let workspace = Path::new("unused");
        TestScope::configure(workspace, &mut state, &arguments()).unwrap();
        for stage in ["verification", "full-build-retest"] {
            let failure = json!({"passed":false,"stage":stage,"issues":[
                {"code":"timeout","stage":"full-translation-build"}
            ]});
            let result = refresh_result(failure, &state, false);
            let call = &result["retestCall"];
            assert_eq!(call["tool"], "test_adapter");
            let scope = TestScope::configure(workspace, &mut state, &call["arguments"]).unwrap();
            assert!(scope.full_build_only);
            assert_eq!(current_test_arguments(&state), arguments());
        }
    }

    #[test]
    fn failed_build_retest_keeps_its_call_while_full_verification_is_deferred() {
        let mut state = Session::default();
        let workspace = Path::new("unused");
        TestScope::configure(workspace, &mut state, &arguments()).unwrap();
        let failure = json!({"passed":false,"stage":"full-build-retest","issues":[
            {"code":"adapter-operation","stage":"full-translation-build"}
        ]});
        let standalone = refresh_result(failure.clone(), &state, false);
        assert!(standalone.get("retestCall").is_none());

        workflow::observe(
            &mut state,
            workspace,
            "test_adapter",
            &arguments(),
            &json!({"passed":false,"stage":"verification","issues":[
                {"code":"timeout","stage":"full-translation-build"}
            ]}),
        );
        let result = refresh_result(failure, &state, false);
        let mut retest = arguments();
        retest["fullBuildOnly"] = json!(true);
        assert_eq!(
            result["retestCall"],
            json!({"tool":"test_adapter","arguments":retest})
        );
    }

    #[test]
    fn trial_build_timeout_does_not_suggest_a_full_build_retest() {
        let result = refresh_result(
            json!({"passed":false,"stage":"trial","issues":[
                {"code":"timeout","stage":"full-translation-build"}
            ]}),
            &Session::default(),
            false,
        );
        assert!(result.get("retestCall").is_none());
    }

    #[tokio::test]
    async fn fixed_output_encoding_blocks_incompatible_target_even_after_cached_verification() {
        let root = tempfile::tempdir().unwrap();
        let (service, mut request, workspace, mut state) = fixture(root.path());
        if !service.tools.python().is_file() {
            return;
        }
        let adapter = workspace.join("src/adapter.py");
        let source = fs::read_to_string(&adapter).unwrap().replace(
            "description='fixture', requiredFiles=",
            "description='fixture', buildHints={'fixedOutputEncoding':'cp932'}, requiredFiles=",
        );
        fs::write(adapter, source).unwrap();
        let mut args = arguments();
        args["coverageSamples"] = json!([
            {"resourcePath":"text.json","locator":"0","sourceText":"原文"}
        ]);
        let token = CancellationToken::new();
        // The test parser writes UTF-8 regardless of its declaration. Its previous complete
        // acceptance must not override newly known target incompatibility.
        let accepted = service
            .test_adapter(&request, &workspace, &mut state, &args, &token, None)
            .await
            .unwrap();
        assert_eq!(accepted["stage"], "finish-ready", "{accepted}");
        request.inputs.target_language = Some("zh-Hans".into());
        let error = service
            .finish_adapter(
                &request,
                &workspace,
                &mut state,
                &json!({"summary":"Fixture", "smallGameEvidence":"Complete fixture data"}),
                &token,
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("CP932"), "{error}");
        let rejected = service
            .test_adapter(&request, &workspace, &mut state, &args, &token, None)
            .await
            .unwrap();
        assert_eq!(rejected["passed"], false, "{rejected}");
        assert!(rejected["diagnostics"].to_string().contains("CP932"));
        assert!(state.verified_package.is_none());
    }

    #[tokio::test]
    async fn failed_patch_translations_are_replayed_in_the_matching_roundtrip_scope() {
        for full in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let (service, mut request, workspace, mut state) = fixture(root.path());
            if !service.tools.python().is_file() {
                return;
            }
            request.objective = "Repair".into();
            let token = CancellationToken::new();
            let path = workspace.join("src/adapter.py");
            let mut actual = BTreeMap::from([("1".into(), "真实译文\r\n".into())]);
            if full {
                actual.insert("0".into(), "第一句".into());
            }
            let exact_map = serde_json::to_string(&actual).unwrap();
            let code = fs::read_to_string(&path).unwrap().replace(
                "    changed = ",
                &format!("    if translations == {exact_map}:\n        raise ValueError('previous actual patch failed')\n    changed = "),
            );
            fs::write(&path, code).unwrap();
            let args = arguments();
            let synthetic = service
                .test_adapter(&request, &workspace, &mut state, &args, &token, None)
                .await
                .unwrap();
            assert_eq!(synthetic["passed"], true, "{synthetic}");
            request.inputs.failed_build_translations = Some(Arc::new(actual));
            let replay = service
                .test_adapter(&request, &workspace, &mut state, &args, &token, None)
                .await
                .unwrap();
            assert_eq!(replay["passed"], false, "{replay}");
            assert_eq!(replay["reused"], false);
            assert_eq!(
                replay["issues"][0]["stage"],
                if full {
                    "full-translation-build"
                } else {
                    "partial-translation-build"
                }
            );
            assert!(state.verified_package.is_none());
            assert!(
                replay["diagnostics"]
                    .to_string()
                    .contains("previous actual patch failed")
            );
            let changed = Arc::make_mut(request.inputs.failed_build_translations.as_mut().unwrap());
            changed.insert("1".into(), "真实译文".into());
            let corrected = service
                .test_adapter(&request, &workspace, &mut state, &args, &token, None)
                .await
                .unwrap();
            assert_eq!(corrected["passed"], true, "{corrected}");
            assert_eq!(corrected["reused"], false);
            assert!(
                corrected["diagnostics"]
                    .to_string()
                    .contains("真实译文回填与回读验收")
            );
        }
    }

    #[tokio::test]
    async fn coverage_samples_reuse_the_verified_extraction_and_reject_mismatches() {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) = fixture(root.path());
        if !service.tools.python().is_file() {
            return;
        }
        let token = CancellationToken::new();
        let mut args = arguments();
        let initial = service
            .test_adapter(&request, &workspace, &mut state, &args, &token, None)
            .await
            .unwrap();
        assert_eq!(initial["stage"], "finish-ready", "{initial}");

        let mut restored: Session =
            Session::from_snapshot(serde_json::to_value(&state.record).unwrap()).unwrap();
        args["coverageSamples"] = json!([
            {"resourcePath":"text.json","locator":"0","sourceText":"原文"}
        ]);
        let rechecked = service
            .test_adapter(&request, &workspace, &mut state, &args, &token, None)
            .await
            .unwrap();
        assert_eq!(rechecked["stage"], "finish-ready", "{rechecked}");
        assert_eq!(rechecked["reused"], true);
        assert_eq!(rechecked["verificationMs"], 0);
        assert!(rechecked["verificationStagesMs"].is_null());
        assert!(state.verified_package.is_some());

        let after_restart = service
            .test_adapter(&request, &workspace, &mut restored, &args, &token, None)
            .await
            .unwrap();
        assert_eq!(after_restart["stage"], "finish-ready", "{after_restart}");
        assert_eq!(after_restart["reused"], false);

        let mut wrong = args.clone();
        wrong["coverageSamples"] = json!([
            {"resourcePath":"text.json","locator":"1","sourceText":"wrong anchor"}
        ]);
        let rejected = service
            .test_adapter(&request, &workspace, &mut state, &wrong, &token, None)
            .await
            .unwrap();
        assert_eq!(rejected["passed"], false);
        assert_eq!(rejected["reused"], true);
        assert!(
            rejected["diagnostics"]
                .to_string()
                .contains("独立覆盖锚点不匹配")
        );
        assert!(state.verified_package.is_none());
        assert!(state.verified_fingerprint.is_none());
        assert_eq!(
            state.extra[VERIFICATION_CACHE_KEY]["result"]["passed"],
            true
        );

        args["coverageSamples"][0] = json!(
            {"resourcePath":"text.json","locator":"1","sourceText":"second"}
        );
        let recovered = service
            .test_adapter(&request, &workspace, &mut state, &args, &token, None)
            .await
            .unwrap();
        assert_eq!(recovered["stage"], "finish-ready", "{recovered}");
        assert_eq!(recovered["reused"], true);
        assert_eq!(recovered["verificationMs"], 0);
        assert!(state.verified_package.is_some());
    }

    #[tokio::test]
    async fn coverage_changes_cannot_reuse_verification_after_the_baseline_changes() {
        let root = tempfile::tempdir().unwrap();
        let (service, mut request, workspace, mut state) = fixture(root.path());
        if !service.tools.python().is_file() {
            return;
        }
        request.objective = "Repair".into();
        let token = CancellationToken::new();
        let mut args = arguments();
        let initial = service
            .test_adapter(&request, &workspace, &mut state, &args, &token, None)
            .await
            .unwrap();
        assert_eq!(initial["stage"], "finish-ready", "{initial}");

        let baseline = [TranslationUnit {
            id: "0".into(),
            resource_path: "text.json".into(),
            locator: "0".into(),
            source_text: "原文".into(),
            context: "different context".into(),
            speaker: None,
            kind: "dialogue".into(),
            protected_tokens: None,
            shared_text_group: None,
        }];
        let request = AdaptationRequest {
            baseline_units: &baseline,
            ..request
        };
        args["coverageSamples"] = json!([
            {"resourcePath":"text.json","locator":"0","sourceText":"原文"}
        ]);
        let changed = service
            .test_adapter(&request, &workspace, &mut state, &args, &token, None)
            .await
            .unwrap();
        assert_eq!(changed["passed"], false, "{changed}");
        assert_eq!(changed["reused"], false);
        assert_eq!(changed["issues"][0]["code"], "identity-mismatch");
    }

    #[tokio::test]
    async fn full_build_retest_runs_only_extraction_and_build_before_full_verification() {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) = fixture(root.path());
        if !service.tools.python().is_file() {
            return;
        }
        let cancellation = CancellationToken::new();
        let mut retest = arguments();
        retest["fullBuildOnly"] = json!(true);
        let result = service
            .test_adapter(
                &request,
                &workspace,
                &mut state,
                &retest,
                &cancellation,
                None,
            )
            .await
            .unwrap();
        assert_eq!(result["passed"], true, "{result}");
        assert_eq!(result["stage"], "full-build-retest");
        let stages = result["verificationStagesMs"].as_object().unwrap();
        assert!(stages.contains_key("initial-extraction"));
        assert!(stages.contains_key("full-translation-build"));
        for phase in [
            "repeated-extraction",
            "original-byte-roundtrip",
            "partial-translation-build",
            "full-translation-re-extraction",
        ] {
            assert!(!stages.contains_key(phase), "{result}");
        }
        assert!(state.verified_package.is_none());

        let result = service
            .test_adapter(
                &request,
                &workspace,
                &mut state,
                &arguments(),
                &cancellation,
                None,
            )
            .await
            .unwrap();
        assert_eq!(result["stage"], "finish-ready", "{result}");
        assert_eq!(result["reused"], false);
        assert!(state.verified_package.is_some());
    }

    #[tokio::test]
    async fn verification_refreshes_cached_exit_code_with_the_adapter_failure_response() {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) = fixture(root.path());
        if !service.tools.python().is_file() {
            return;
        }
        let entry = workspace.join("src/adapter.py");
        let source = fs::read_to_string(&entry).unwrap().replace(
            "    (output / 'text.json').write_bytes",
            concat!(
                "    try:\n",
                "        for value in changed:\n",
                "            value.encode('cp932')\n",
                "    except UnicodeEncodeError as error:\n",
                "        failure = dict(protocolVersion=1, success=False, errorKind='incompatible', error=str(error))\n",
                "        Path(r['responseFile']).write_text(json.dumps(failure), encoding='utf8')\n",
                "        sys.exit(1)\n",
                "    (output / 'text.json').write_bytes",
            ),
        );
        fs::write(&entry, source).unwrap();
        let args = arguments();
        let cancellation = CancellationToken::new();
        let mut first = service
            .test_adapter(&request, &workspace, &mut state, &args, &cancellation, None)
            .await
            .unwrap();
        assert_eq!(first["passed"], false);
        assert_eq!(first["issues"][0]["stage"], "partial-translation-build");
        assert!(
            first["issues"][0]["actual"]
                .as_str()
                .unwrap()
                .contains("'cp932' codec can't encode")
        );

        let cache = state.extra.get_mut("verificationCache").unwrap();
        cache
            .as_object_mut()
            .unwrap()
            .remove("readsAdapterFailureResponse");
        let generic = "适配器处理失败：工具退出：exit code: 1";
        first["issues"][0]["actual"] = json!(generic);
        first["diagnostics"] = json!([format!("[partial-translation-build] {generic}")]);
        cache["verification"]["issues"] = first["issues"].clone();
        cache["verification"]["diagnostics"] = first["diagnostics"].clone();
        cache["result"] = first;

        for reused in [false, true] {
            let checked = service
                .test_adapter(&request, &workspace, &mut state, &args, &cancellation, None)
                .await
                .unwrap();
            assert_eq!(checked["reused"], reused);
            assert_eq!(checked["passed"], false);
            assert!(
                checked["diagnostics"][0]
                    .as_str()
                    .unwrap()
                    .contains("'cp932' codec can't encode")
            );
            assert!(
                repair::packet(&state)
                    .to_string()
                    .contains("'cp932' codec can't encode")
            );
        }
    }

    #[tokio::test]
    async fn trial_discovery_reads_backup_headers_without_opening_unselected_resources() {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) = fixture(root.path());
        if !service.tools.python().is_file() {
            return;
        }
        let backup = request.game_directory.join("text.json.bak");
        fs::rename(request.game_directory.join("text.json"), &backup).unwrap();
        fs::remove_file(workspace.join("resources/text.json")).unwrap();
        state.bindings.root = Some(request.game_directory.clone());
        state.extra.insert(
            "resourceHashes".into(),
            json!({"text.json":hash_file(&backup).unwrap(), "unselected.bin":"unused"}),
        );
        state.bindings.files = BTreeMap::from([
            ("text.json".into(), backup),
            (
                "unselected.bin".into(),
                request.game_directory.join("absent.bin"),
            ),
        ]);
        let package: PackageManifest =
            serde_json::from_value(json!({"id":"engine.fixture","version":"1"})).unwrap();
        let adapter = AdapterHandle::Python {
            entry: workspace.join("src/adapter.py"),
            package_directory: None,
            id: "engine.fixture".into(),
            version: "1".into(),
        };
        let mut stats = FingerprintStats::default();
        let discovered = discover_inputs(
            &service,
            &request,
            &workspace,
            &state,
            &package,
            &adapter,
            Some(&["text.json".into()]),
            &CancellationToken::new(),
            &mut stats,
        )
        .await
        .unwrap();
        assert_eq!(discovered.resources, ["text.json"]);
        assert_eq!(stats.discovery_read_files, 1);
        assert!(stats.discovery_read_bytes <= 65_536);
        assert!(
            fs::read_dir(workspace.join("resources"))
                .unwrap()
                .next()
                .is_none()
        );
    }

    #[tokio::test]
    async fn only_full_resource_verification_exposes_original_text_for_translation() {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) = fixture(root.path());
        if !service.tools.python().is_file() {
            return;
        }
        let token = CancellationToken::new();
        resources::stage(
            &request,
            &workspace,
            &mut state,
            &["text.json".into()],
            false,
            &token,
            None,
        )
        .unwrap();
        for (extra, expected) in [
            (json!({"discoveryOnly":true}), false),
            (json!({"trialFiles":["text.json"]}), false),
            (json!({}), true),
        ] {
            let mut args = arguments();
            args.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let preview = std::sync::OnceLock::new();
            let observe = |event: EngineProgress| {
                if let Some(input) = event.translation_preview {
                    preview.set(input).unwrap();
                }
            };
            let report = test_adapter(
                &service,
                &request,
                &workspace,
                &mut state,
                &args,
                &token,
                Some(&observe),
            )
            .await
            .unwrap();
            assert_eq!(report["passed"], true, "{report}");
            assert_eq!(preview.get().is_some(), expected, "{args}");
            if let Some(input) = preview.get() {
                assert_eq!(
                    input
                        .units
                        .iter()
                        .map(|unit| unit.source_text.as_str())
                        .collect::<Vec<_>>(),
                    ["原文", "second"]
                );
            }
        }
    }

    #[tokio::test]
    async fn verification_retains_only_reports_after_success_failure_and_cancellation() {
        for case in 0..4 {
            let root = tempfile::tempdir().unwrap();
            let (service, request, workspace, mut state) = fixture(root.path());
            if !service.tools.python().is_file() || !service.tools.vntextpatch().is_file() {
                return;
            }
            let token = CancellationToken::new();
            resources::stage(
                &request,
                &workspace,
                &mut state,
                &["text.json".into()],
                false,
                &token,
                None,
            )
            .unwrap();
            let original = fs::read(request.game_directory.join("text.json")).unwrap();
            if case == 1 {
                let entry = workspace.join("src/adapter.py");
                let code = fs::read_to_string(&entry).unwrap().replace("elif r['operation'] == 'extract':", "elif r['operation'] == 'extract':\n    raise ValueError('invalid resource layout')");
                fs::write(entry, code).unwrap();
            } else if case == 3 {
                let entry = workspace.join("src/adapter.py");
                let code = fs::read_to_string(&entry).unwrap().replace(
                    "out['validation'] = dict(passed=True, issues=[], runtimeStatus='not-tested')",
                    "out['validation'] = dict(passed=False, issues=[dict(code='invalid-structure',message='结构错误 %d'%i,unitId=str(i)) for i in range(1024)], runtimeStatus='not-tested')",
                );
                fs::write(entry, code).unwrap();
            }
            let callback = |event: EngineProgress| {
                if case == 2 && event.stage == "验收文本提取" {
                    token.cancel();
                }
            };
            let outcome = test_adapter(
                &service,
                &request,
                &workspace,
                &mut state,
                &arguments(),
                &token,
                Some(&callback),
            )
            .await;
            if case == 2 {
                assert!(matches!(outcome, Err(EngineError::Cancelled)));
            } else {
                let result = outcome.unwrap();
                assert_eq!(result["passed"], case == 0, "{result}");
                let report =
                    resolve_relative(&workspace, result["evidenceFile"].as_str().unwrap()).unwrap();
                assert!(report.is_file());
                let report = read_json::<Value>(&report).unwrap();
                assert_eq!(report["passed"], case == 0);
                if case == 3 {
                    assert_eq!(report["adapterIssues"].as_array().unwrap().len(), 1024);
                    assert!(
                        state
                            .verification
                            .as_ref()
                            .unwrap()
                            .adapter_issues
                            .is_empty()
                    );
                    assert!(
                        state.extra["verificationCache"]["verification"]["adapterIssues"].is_null()
                    );
                }
            }
            assert_eq!(
                fs::read(request.game_directory.join("text.json")).unwrap(),
                original
            );
            assert!(
                fs::read_dir(workspace.join("resources"))
                    .unwrap()
                    .next()
                    .is_none()
            );
            for build in fs::read_dir(workspace.join("builds")).unwrap() {
                for output in fs::read_dir(build.unwrap().path()).unwrap() {
                    let path = output.unwrap().path();
                    assert!(
                        path.is_file() || path.file_name().unwrap() == "package",
                        "unexpected retained resource tree: {}",
                        path.display()
                    );
                }
            }
        }
    }

    #[test]
    fn launch_validation_distinguishes_original_profiles_from_patch_added_profiles() {
        let mut state = Session::default();
        state
            .extra
            .insert("resourceHashes".into(), json!({"game.exe":"selected"}));
        state.extra.insert(
            "launchInspection".into(),
            json!({"localeProfiles":[
                {"path":"game.exe.le.config","executable":"game.exe","executableExists":false}
            ]}),
        );
        let mut inputs = AdaptationInputs::default();
        assert!(require_launch_resources(&state, &inputs).is_err());
        inputs.excluded.insert("game.exe.le.config".into());
        require_launch_resources(&state, &inputs)
            .expect("patch-added profile is not original input");
        inputs.files.insert(
            "game.exe.le.config".into(),
            PathBuf::from("original-profile"),
        );
        assert!(require_launch_resources(&state, &inputs).is_err());
        state.extra.get_mut("resourceHashes").expect("hashes")["game.exe.le.config"] =
            json!("selected original");
        require_launch_resources(&state, &inputs).expect("original profile is staged");
    }

    #[tokio::test]
    async fn repair_rebinds_staged_inputs_and_publishes_against_the_same_baseline() {
        let root = tempfile::tempdir().expect("fixture");
        let (service, mut request, workspace, mut state) = fixture(root.path());
        if !service.tools.python().is_file() || !service.tools.vntextpatch().is_file() {
            return;
        }
        let source = request.project_directory.join("sources/baseline");
        fs::create_dir_all(&source).expect("source");
        fs::copy(
            request.game_directory.join("text.json"),
            source.join("text.json"),
        )
        .expect("baseline");
        let original_hash = hash_file(&source.join("text.json")).expect("hash");
        request
            .inputs
            .files
            .insert("text.json".into(), source.join("text.json"));
        request
            .inputs
            .hashes
            .insert("text.json".into(), original_hash.clone());
        request.inputs.excluded.insert("runtime.json".into());
        request.objective = "Repair".into();
        request.improve_existing = true;
        let baseline_units: Vec<_> = ["原文", "second"]
            .into_iter()
            .enumerate()
            .map(|(index, text)| TranslationUnit {
                id: index.to_string(),
                resource_path: "text.json".into(),
                locator: index.to_string(),
                source_text: text.into(),
                context: "stable".into(),
                speaker: None,
                kind: "dialogue".into(),
                protected_tokens: None,
                shared_text_group: None,
            })
            .collect();
        let request = AdaptationRequest {
            baseline_units: &baseline_units,
            ..request
        };
        for directory in [&request.game_directory, &workspace.join("resources")] {
            fs::write(
                directory.join("text.json"),
                b"installed patch is not the original JSON",
            )
            .expect("installed data");
            fs::write(directory.join("runtime.json"), b"patch-only dependency").expect("sidecar");
        }
        state.extra.insert("resourceHashes".into(), json!({
            "text.json":hash_file(&request.game_directory.join("text.json")).expect("installed hash"),
            "runtime.json":hash_file(&request.game_directory.join("runtime.json")).expect("sidecar hash"),
        }));
        let token = CancellationToken::new();
        let read = service
            .adaptation_tool(
                &request,
                &workspace,
                &mut state,
                "read_file",
                &json!({"root":"game","path":"text.json","encoding":"utf8"}),
                &token,
                None,
            )
            .await
            .expect("read original input");
        assert_eq!(
            serde_json::from_str::<Vec<String>>(read["content"].as_str().expect("content"))
                .expect("original JSON"),
            ["原文", "second"]
        );
        let installed = service
            .adaptation_tool(
                &request,
                &workspace,
                &mut state,
                "read_file",
                &json!({"root":"installed","path":"text.json","encoding":"utf8"}),
                &token,
                None,
            )
            .await
            .expect("read installed bytes for diagnosis");
        assert_eq!(
            installed["content"],
            "installed patch is not the original JSON"
        );
        let tested = service
            .test_adapter(&request, &workspace, &mut state, &arguments(), &token, None)
            .await
            .expect("repair verification");
        assert_eq!(tested["stage"], "finish-ready", "{tested}");
        assert_eq!(
            state.extra["resourceHashes"],
            json!({"text.json":original_hash})
        );
        assert!(!workspace.join("resources/runtime.json").exists());
        let published = service
            .finish_adapter(
                &request,
                &workspace,
                &mut state,
                &json!({"summary":"Repair verified against the saved text baseline."}),
                &token,
            )
            .await
            .expect("publish using bound inputs");
        assert_eq!(published["success"], true);
        assert_eq!(
            fs::read(request.game_directory.join("text.json")).expect("installed data"),
            b"installed patch is not the original JSON"
        );
        assert!(request.game_directory.join("runtime.json").is_file());
        fs::write(source.join("text.json"), "[\"原文\", \"second\"]")
            .expect("changed input with identical text");
        let error = resources::stage(
            &request,
            &workspace,
            &mut state,
            &["text.json".into()],
            false,
            &token,
            None,
        )
        .expect_err("bound bytes cannot change even when the text is unchanged");
        assert!(error.to_string().contains("已绑定的制作输入发生变化"));
        assert_eq!(
            state.extra["resourceHashes"]["text.json"],
            request.inputs.hashes["text.json"]
        );
        assert!(!workspace.join("resources/text.json").exists());
    }

    #[tokio::test]
    async fn staged_public_dependencies_require_host_verified_provenance() {
        let root = tempfile::tempdir().expect("fixture");
        let (service, request, workspace, mut state) = fixture(root.path());
        if !service.tools.python().is_file() || !service.tools.vntextpatch().is_file() {
            return;
        }
        let content = b"public font fixture";
        let digest = gamel10n_translation::files::hash_bytes(content);
        let url = "https://example.com/font.otf";
        for path in [
            request.game_directory.join("font.otf"),
            workspace.join("resources/font.otf"),
            workspace.join("src/tools/font.otf"),
        ] {
            fs::write(path, content).expect("font");
        }
        state.extra.get_mut("resourceHashes").expect("hashes")["font.otf"] = json!(digest);
        state.extra.insert(
            "toolSources".into(),
            json!({"src/tools/font.otf":{"url":url,"sha256":digest}}),
        );
        select_release(
            &mut state.release_files,
            ReleaseFile {
                path: "tools/font.otf".into(),
                role: "asset".into(),
                purpose: "runtime font".into(),
            },
        )
        .expect("font selection");
        let cancellation = CancellationToken::new();
        let error = service
            .test_adapter(
                &request,
                &workspace,
                &mut state,
                &arguments(),
                &cancellation,
                None,
            )
            .await
            .expect_err("model-authored provenance alone is insufficient");
        assert!(error.to_string().contains("游戏原始资源"));

        let directory = service.shared_directory.join("downloads").join(
            crate::research::public_download_cache_key(&reqwest::Url::parse(url).expect("URL")),
        );
        fs::create_dir_all(&directory).expect("download directory");
        fs::write(directory.join(format!("{digest}.bin")), content).expect("download content");
        write_json(
            &directory.join(format!("{digest}.json")),
            &crate::research::DownloadReceipt {
                url: url.into(),
                sha256: digest,
                bytes: content.len() as u64,
                retrieved_at: chrono::Utc::now(),
                media_type: None,
            },
        )
        .expect("host receipt");
        let tested = service
            .test_adapter(
                &request,
                &workspace,
                &mut state,
                &arguments(),
                &cancellation,
                None,
            )
            .await
            .expect("verified public font can be packaged");
        assert_eq!(tested["stage"], "finish-ready");
    }

    #[test]
    fn missing_verification_inputs_identify_the_path_and_keep_io_error_kind() {
        let root = tempfile::tempdir().expect("fixture");
        let path = "missing.dat";
        let error = file_identities(
            root.path(),
            &BTreeSet::from([path.into()]),
            &AdaptationInputs::default(),
        )
        .expect_err("missing input");
        assert!(
            matches!(&error, EngineError::Io(error) if error.kind() == std::io::ErrorKind::NotFound)
        );
        assert!(error.to_string().contains(path));
    }

    fn archive_fixture(
        root: &Path,
    ) -> (
        AdaptationRequest<'static>,
        PathBuf,
        Session,
        DiscoveryInputs,
    ) {
        let (_, request, workspace, mut state) = fixture(root);
        let archive = request.game_directory.join("archive.bin");
        fs::File::create(&archive)
            .expect("archive")
            .set_len(256 * 1024)
            .expect("archive length");
        fs::copy(&archive, workspace.join("resources/archive.bin")).expect("staged archive");
        state.extra.insert(
            "resourceHashes".into(),
            json!({"archive.bin":hash_file(&archive).expect("archive hash")}),
        );
        let discovery = DiscoveryInputs {
            fixed_encoding_target: None,
            display_dependencies: Ok(None),
            evidence: json!({"actualReads":{"ranges":[{"path":"archive.bin","offset":0,"length":65536,"sha256":"header"}]}}),
            probe: serde_json::from_value(json!({
                "engineId":"fixture","adapterId":"engine.fixture","adapterVersion":"1",
                "description":"fixture","requiredFiles":["archive.bin"],
            }))
            .expect("probe"),
            resources: vec!["archive.bin".into()],
            game_launch_files: vec![],
            staged_launch_files: vec![],
            complete: true,
        };
        (request, workspace, state, discovery)
    }

    #[test]
    fn display_dependency_changes_invalidate_full_and_coverage_reuse() {
        let root = tempfile::tempdir().unwrap();
        let (request, workspace, state, mut discovery) = archive_fixture(root.path());
        let fingerprint_for = |discovery: &DiscoveryInputs| {
            fingerprint(
                &request,
                &workspace,
                &state,
                false,
                None,
                discovery,
                &mut FingerprintStats::default(),
            )
            .unwrap()
        };
        let old = fingerprint_for(&discovery);
        discovery.display_dependencies = Ok(Some("display-v1".into()));
        let first = fingerprint_for(&discovery);
        discovery.display_dependencies = Ok(Some("display-v2".into()));
        let second = fingerprint_for(&discovery);
        assert_ne!(old.digest, first.digest);
        assert_ne!(old.base_digest, first.base_digest);
        assert_ne!(first.digest, second.digest);
        assert_ne!(first.base_digest, second.base_digest);
    }

    #[test]
    fn full_fingerprint_hashes_shared_original_once_and_distinct_copies_separately() {
        let root = tempfile::tempdir().unwrap();
        let (request, workspace, mut state, discovery) = archive_fixture(root.path());
        let mut stats = FingerprintStats::default();
        let copied = fingerprint(
            &request, &workspace, &state, false, None, &discovery, &mut stats,
        )
        .unwrap();
        assert_eq!(stats.hashed_files, 2);
        fs::remove_file(workspace.join("resources/archive.bin")).unwrap();
        state.bindings.files.insert(
            "archive.bin".into(),
            request.game_directory.join("archive.bin"),
        );
        let mut stats = FingerprintStats::default();
        let referenced = fingerprint(
            &request, &workspace, &state, false, None, &discovery, &mut stats,
        )
        .unwrap();
        assert_eq!(stats.hashed_files, 1);
        assert_eq!(stats.hashed_bytes, 256 * 1024);
        assert_eq!(referenced.digest, copied.digest);
    }

    #[test]
    fn discovery_fingerprint_tracks_metadata_without_hashing_archive_bodies() {
        let root = tempfile::tempdir().expect("fixture");
        let (request, workspace, state, discovery) = archive_fixture(root.path());
        let mut stats = FingerprintStats::default();
        let first = fingerprint(
            &request, &workspace, &state, true, None, &discovery, &mut stats,
        )
        .expect("first fingerprint");
        assert_eq!((stats.hashed_files, stats.hashed_bytes), (0, 0));
        assert_eq!(stats.identity_files, 2);
        assert!(first.staged_hashes.is_empty());
        let file = OpenOptions::new()
            .write(true)
            .open(request.game_directory.join("archive.bin"))
            .expect("archive");
        let modified = file
            .metadata()
            .expect("metadata")
            .modified()
            .expect("mtime");
        file.set_times(
            fs::FileTimes::new().set_modified(modified + std::time::Duration::from_secs(2)),
        )
        .expect("change metadata");
        let changed = fingerprint(
            &request,
            &workspace,
            &state,
            true,
            None,
            &discovery,
            &mut FingerprintStats::default(),
        )
        .expect("changed fingerprint");
        assert_ne!(first.digest, changed.digest);
    }

    #[test]
    fn full_and_trial_fingerprints_detect_body_changes_with_unchanged_metadata() {
        let root = tempfile::tempdir().expect("fixture");
        let (request, workspace, state, discovery) = archive_fixture(root.path());
        let files = ["archive.bin".into()];
        for root in [&request.game_directory, &workspace.join("resources")] {
            let path = root.join("archive.bin");
            let mut file = OpenOptions::new().write(true).open(path).expect("archive");
            let modified = file
                .metadata()
                .expect("metadata")
                .modified()
                .expect("mtime");
            std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(128 * 1024))
                .expect("body offset");
            file.write_all(b"changed body").expect("change body");
            file.set_times(fs::FileTimes::new().set_modified(modified))
                .expect("restore metadata");
        }
        for trial in [None, Some(files.as_slice())] {
            let result = fingerprint(
                &request,
                &workspace,
                &state,
                false,
                trial,
                &discovery,
                &mut FingerprintStats::default(),
            );
            assert!(
                matches!(result, Err(EngineError::Rejected(message)) if message.contains("stage_resources"))
            );
        }
    }

    #[test]
    fn full_fingerprint_rejects_required_source_mismatch_outside_approved_resources() {
        let root = tempfile::tempdir().expect("fixture");
        let (request, workspace, mut state, discovery) = archive_fixture(root.path());
        state.extra.insert(
            "resourceHashes".into(),
            json!({"text.json":hash_file(&request.game_directory.join("text.json")).expect("hash")}),
        );
        let mut file = OpenOptions::new()
            .write(true)
            .open(workspace.join("resources/archive.bin"))
            .expect("staged archive");
        std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(128 * 1024)).expect("body offset");
        file.write_all(b"changed staged body").expect("change body");
        drop(file);
        let result = fingerprint(
            &request,
            &workspace,
            &state,
            false,
            None,
            &discovery,
            &mut FingerprintStats::default(),
        );
        assert!(
            matches!(result, Err(EngineError::Rejected(message)) if message.contains("必需资源内容不一致"))
        );
    }

    #[test]
    fn incomplete_discovery_still_fingerprints_observed_changes() {
        let root = tempfile::tempdir().expect("fixture");
        let (_, request, workspace, state) = fixture(root.path());
        let probe = serde_json::from_value(json!({
            "engineId":"fixture","adapterId":"engine.fixture","adapterVersion":"1",
            "description":"fixture","requiredFiles":["text.json"],
        }))
        .expect("probe");
        let mut discovery = DiscoveryInputs {
            fixed_encoding_target: None,
            display_dependencies: Ok(None),
            evidence: json!({"gameComplete":false,"gameCandidates":{"text.json":21}}),
            probe,
            resources: vec!["text.json".into()],
            game_launch_files: vec![],
            staged_launch_files: vec![],
            complete: false,
        };
        let first = fingerprint(
            &request,
            &workspace,
            &state,
            true,
            None,
            &discovery,
            &mut FingerprintStats::default(),
        )
        .expect("fingerprint");
        discovery.evidence["gameCandidates"]["new.bin"] = json!(128);
        let changed = fingerprint(
            &request,
            &workspace,
            &state,
            true,
            None,
            &discovery,
            &mut FingerprintStats::default(),
        )
        .expect("changed fingerprint");
        assert_ne!(first.digest, changed.digest);
    }

    #[tokio::test]
    async fn discovery_cache_uses_bounded_candidates_and_detects_new_required_resources() {
        let root = tempfile::tempdir().expect("fixture");
        let (service, request, workspace, mut state) = fixture(root.path());
        if !service.tools.python().is_file() || !service.tools.vntextpatch().is_file() {
            return;
        }
        let media = request.game_directory.join("media.bin");
        fs::File::create(&media)
            .expect("media")
            .set_len(256 * 1024)
            .expect("length");
        let full_cache = json!({"result":{"passed":true,"stage":"finish-ready"}});
        state
            .extra
            .insert("verificationCache".into(), full_cache.clone());
        let trial_cache = json!({"result":{"passed":true,"stage":"trial"}});
        state
            .extra
            .insert("trialVerificationCache".into(), trial_cache.clone());
        let mut args = arguments();
        args["discoveryOnly"] = json!(true);
        let cancellation = CancellationToken::new();
        let first = test_adapter(
            &service,
            &request,
            &workspace,
            &mut state,
            &args,
            &cancellation,
            None,
        )
        .await
        .expect("discovery");
        assert_eq!(first["passed"], true);
        assert_eq!(first["stage"], "discovery");
        assert_eq!(first["fingerprintStats"]["hashedBytes"], 0);
        assert_eq!(state.extra["verificationCache"], full_cache);
        assert_eq!(state.extra["trialVerificationCache"], trial_cache);
        assert!(state.extra.contains_key("discoveryVerificationCache"));
        assert!(state.verified_package.is_none());
        assert!(state.verification.is_none());
        assert!(
            first["fingerprintStats"]["discoveryReadBytes"]
                .as_u64()
                .expect("reads")
                < 256 * 1024
        );
        let cached = test_adapter(
            &service,
            &request,
            &workspace,
            &mut state,
            &args,
            &cancellation,
            None,
        )
        .await
        .expect("cached discovery");
        assert_eq!(cached["reused"], true);
        assert_eq!(cached["fingerprintStats"]["passes"], 1);
        assert_eq!(cached["stage"], "discovery");
        assert_eq!(cached["fingerprintStats"]["hashedBytes"], 0);
        assert!(state.verified_package.is_none());
        let mut file = OpenOptions::new().write(true).open(&media).expect("media");
        file.write_all(b"changed header").expect("change header");
        drop(file);
        let changed = test_adapter(
            &service,
            &request,
            &workspace,
            &mut state,
            &args,
            &cancellation,
            None,
        )
        .await
        .expect("changed candidate");
        assert_eq!(changed["reused"], false);
        fs::remove_file(media).expect("remove media");
        let removed = test_adapter(
            &service,
            &request,
            &workspace,
            &mut state,
            &args,
            &cancellation,
            None,
        )
        .await
        .expect("removed candidate");
        assert_eq!(removed["reused"], false);
        fs::write(request.game_directory.join("new.json"), "[]").expect("new script");
        let added = test_adapter(
            &service,
            &request,
            &workspace,
            &mut state,
            &args,
            &cancellation,
            None,
        )
        .await
        .expect("new required resource");
        assert_eq!(added["passed"], false);
        assert!(
            added["diagnostics"]
                .to_string()
                .contains("仅真实游戏选择 [new.json]")
        );
        assert!(state.verified_package.is_none());
    }

    #[tokio::test]
    async fn selected_same_length_changes_reject_cached_verification() {
        let root = tempfile::tempdir().expect("fixture");
        let (service, request, workspace, mut state) = fixture(root.path());
        if !service.tools.python().is_file() || !service.tools.vntextpatch().is_file() {
            return;
        }
        let args = arguments();
        let cancellation = CancellationToken::new();
        let first = test_adapter(
            &service,
            &request,
            &workspace,
            &mut state,
            &args,
            &cancellation,
            None,
        )
        .await
        .expect("full verification");
        assert_eq!(first["passed"], true);
        let extraction = state
            .verification
            .as_ref()
            .and_then(|verification| verification.verified_extraction.clone())
            .expect("in-memory extraction");
        let cached = test_adapter(
            &service,
            &request,
            &workspace,
            &mut state,
            &args,
            &cancellation,
            None,
        )
        .await
        .expect("cached full verification");
        assert_eq!(cached["reused"], true);
        assert!(std::sync::Arc::ptr_eq(
            &extraction,
            state
                .verification
                .as_ref()
                .and_then(|verification| verification.verified_extraction.as_ref())
                .expect("preserved extraction"),
        ));
        let mut restored: Session =
            Session::from_snapshot(serde_json::to_value(&state.record).expect("saved session"))
                .expect("restored session");
        let restarted = test_adapter(
            &service,
            &request,
            &workspace,
            &mut restored,
            &args,
            &cancellation,
            None,
        )
        .await
        .expect("cached verification after restart");
        assert_eq!(restarted["reused"], true);
        assert!(
            restored
                .verification
                .as_ref()
                .expect("restored verification")
                .verified_extraction
                .is_none()
        );
        fs::write(
            request.game_directory.join("text.json"),
            "[\"原文\",\"SECOND\"]\n",
        )
        .expect("same length change");
        let changed = test_adapter(
            &service,
            &request,
            &workspace,
            &mut state,
            &args,
            &cancellation,
            None,
        )
        .await
        .expect("changed input");
        assert_eq!(changed["passed"], false);
        assert!(
            changed["diagnostics"]
                .to_string()
                .contains("stage_resources")
        );
        assert!(state.verified_package.is_none());
        assert!(state.verification.is_none());
    }

    #[tokio::test]
    async fn final_input_changes_revoke_success_and_the_persisted_report() {
        let root = tempfile::tempdir().expect("fixture");
        let (service, request, workspace, mut state) = fixture(root.path());
        if !service.tools.python().is_file() || !service.tools.vntextpatch().is_file() {
            return;
        }
        let changed = std::sync::atomic::AtomicBool::new(false);
        let callback = |event: EngineProgress| {
            if event.stage == "验收资源回填"
                && !changed.swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                fs::write(
                    request.game_directory.join("text.json"),
                    "[\"原文\",\"SECOND\"]\n",
                )
                .expect("change during verification");
            }
        };
        let result = test_adapter(
            &service,
            &request,
            &workspace,
            &mut state,
            &arguments(),
            &CancellationToken::new(),
            Some(&callback),
        )
        .await
        .expect("verification");
        assert!(changed.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(result["passed"], false);
        assert_eq!(result["stage"], "verification");
        assert!(state.verified_package.is_none());
        assert!(!state.verification.as_ref().expect("verification").passed);
        assert!(!state.extra.contains_key("verificationCache"));
        let build = fs::read_dir(workspace.join("builds"))
            .expect("builds")
            .next()
            .expect("build")
            .expect("entry")
            .path();
        let report = fs::read_dir(build)
            .expect("build outputs")
            .map(|entry| entry.expect("entry").path())
            .find(|path| path.is_file() && path.extension().is_some_and(|ext| ext == "json"))
            .expect("report");
        assert_eq!(
            read_json::<Value>(&report).expect("report JSON")["passed"],
            false
        );
    }

    #[test]
    fn fresh_complete_verification_refreshes_progress_but_repeated_partial_stages_do_not() {
        let mut state = Session::from(SessionRecord {
            total_turns: 4,
            ..Default::default()
        });
        progress(&mut state, 4);
        state.total_turns = 12;
        progress(&mut state, 3);
        assert_eq!(state.extra["lastVerificationProgressTurn"], 4);
        progress(&mut state, 4);
        assert_eq!(state.extra["lastVerificationProgressTurn"], 12);
        assert_eq!(state.extra["highestVerificationMilestone"], 4);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unknown_recognition_from_scan_cap_proceeds_to_probe_while_nomatch_is_rejected() {
        let root = tempfile::tempdir().expect("fixture");
        let (_, request, workspace, mut state) = fixture(root.path());
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let tools = crate::ToolPaths::new(root.path().join("tools"));
        fs::create_dir_all(tools.python().parent().expect("python dir")).expect("python dir");
        std::os::unix::fs::symlink("/usr/bin/python3", tools.python()).expect("symlink python");
        write_json(
            &tools.root.join("python/runtime.json"),
            &json!({"archiveSha256":"fixture"}),
        )
        .expect("runtime");
        let pin: Value =
            read_json(&repo.join("third_party/engine-tools/current.json")).expect("pin");
        let relative = format!(
            "references/{}/library.zip",
            pin["revision"].as_str().expect("rev")
        );
        let target = tools.root.join("engine-tools").join(&relative);
        fs::create_dir_all(target.parent().expect("ref dir")).expect("ref dir");
        fs::copy(repo.join("third_party/engine-tools").join(relative), target).expect("ref");
        write_json(&tools.root.join("engine-tools/current.json"), &pin).expect("pin copy");
        let service =
            EngineService::new(&repo, tools).with_shared_directory(root.path().join("shared"));

        // Place 130 non-matching *.json files sorting before z_target.json so recognition hits
        // RULE_FILE_LIMIT (128) and returns RecognitionStatus::Unknown rather than Match.
        for index in 0..130 {
            fs::write(
                request.game_directory.join(format!("a_{index:03}.json")),
                "{}",
            )
            .expect("filler");
        }
        fs::write(
            request.game_directory.join("text.json"),
            "[\"原文\",\"二\"]",
        )
        .expect("target");
        fs::copy(
            request.game_directory.join("text.json"),
            workspace.join("resources/text.json"),
        )
        .expect("staged");
        state.extra.insert(
            "resourceHashes".into(),
            json!({"text.json": hash_file(&request.game_directory.join("text.json")).expect("hash")}),
        );

        let mut args = arguments();
        args["resourcePatterns"] = json!(["text.json"]);
        args["discoveryOnly"] = json!(true);
        args["recognition"] = json!({
            "schemaVersion": 1,
            "required": [{
                "patterns": ["*.json"],
                "signatures": [{"offset": 0, "hex": "5b22", "origin": "start"}]
            }],
            "hints": []
        });
        let unknown_result = test_adapter(
            &service,
            &request,
            &workspace,
            &mut state,
            &args,
            &CancellationToken::new(),
            None,
        )
        .await
        .expect("unknown recognition proceeds to bounded probe");
        assert_eq!(unknown_result["passed"], true, "{unknown_result}");

        // A genuinely missing signature (NoMatch) must still be rejected.
        args["recognition"] = json!({
            "schemaVersion": 1,
            "required": [{
                "patterns": ["text.json"],
                "signatures": [{"offset": 0, "hex": "deadbeef", "origin": "start"}]
            }],
            "hints": []
        });
        let nomatch_result = test_adapter(
            &service,
            &request,
            &workspace,
            &mut state,
            &args,
            &CancellationToken::new(),
            None,
        )
        .await
        .expect("nomatch result");
        assert_eq!(nomatch_result["passed"], false, "{nomatch_result}");
        assert!(
            nomatch_result["diagnostics"]
                .to_string()
                .contains("声明的必要识别条件不符合实际游戏"),
            "{nomatch_result}"
        );
    }
}
