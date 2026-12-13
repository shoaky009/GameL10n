//! Discovery and fingerprinting of original and staged verification inputs.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::Instant,
};

use gamel10n_translation::files::hash_file;
use serde::{Serializer, ser::SerializeMap};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{
    DiscoveryInputs, FingerprintStats, InputFingerprint, VERIFIER_REVISION, evidence,
    failed_build_translations, samples,
};
use crate::{
    AdapterHandle, CancellationToken, EngineError, EngineService, PackageManifest,
    adaptation::{
        AdaptationInputs, AdaptationRequest, Session, file_error, first_chars, resources,
        workspace_fingerprint,
    },
    discovery::Inventory,
    launch_companions,
    protocol::ProbeResult,
};

fn input_file_error(path: &Path, error: std::io::Error) -> EngineError {
    EngineError::Io(std::io::Error::new(
        error.kind(),
        format!("无法读取验收资源 {}：{error}", path.display()),
    ))
}

pub(super) fn require_launch_resources(
    state: &Session,
    inputs: &AdaptationInputs,
) -> Result<(), EngineError> {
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

pub(super) fn file_identities(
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

pub(in crate::adaptation) fn input_hashes(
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
pub(super) async fn discover_inputs(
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
                .map(|path| first_chars(path, 160))
                .collect::<Vec<_>>();
            if paths.next().is_some() {
                names.push("…");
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

pub(super) fn fingerprint(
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

#[expect(
    clippy::too_many_arguments,
    reason = "The two fingerprint layers share the package, resource scope and execution controls."
)]
pub(super) async fn inspect_inputs(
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
