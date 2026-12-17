//! Packaging and verification shared by model-driven adapter tools.

#[path = "adaptation_verification/bitmap_font.rs"]
mod bitmap_font;
#[path = "adaptation_verification/inputs.rs"]
mod inputs;
#[path = "adaptation_verification/package.rs"]
mod package;

use super::*;
use super::{
    publication::{apply_coverage, small_extraction_needs_review},
    workspace::verification_context,
};
use crate::protocol::{BuildMode, ProbeResult};

use inputs::{inspect_inputs, require_launch_resources};
use package::{prepare_test_package, validate_release_selection};

pub(super) use crate::service::VERIFIER_REVISION;
pub(super) use inputs::input_hashes;
pub(super) use package::{build_directory, checked_package};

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

fn samples(coverage: &Value) -> Value {
    coverage
        .get("samples")
        .cloned()
        .unwrap_or_else(|| json!([]))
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
            "adapters":service.asset_root.join(crate::service::ADAPTERS_DIR),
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
        bitmap_font_style: None,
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
    bitmap_font_style: Option<Value>,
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
            let mut preview = crate::service::VerificationPreview {
                previous: state.last_preview.clone(),
                publish: &publish_preview,
            };
            let result = self
                .service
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
                        .then_some(&mut preview),
                    self.cancellation,
                    Some(&forward),
                )
                .await?;
            state.last_preview = preview.previous;
            result
        };
        self.verification_ms = started.elapsed().as_millis();
        self.cacheable &= result.cacheable;
        if self.scope.trial.is_none() && !self.scope.full_build_only {
            if result.original_roundtrip_passed {
                progress(state, MILESTONE_ORIGINAL_ROUNDTRIP);
            }
            if result.passed {
                self.stage = "finish-ready";
                if complete && let Some(probe) = &self.probe {
                    self.bitmap_font_style =
                        self.sample_bitmap_font(source.directory(), probe).await?;
                }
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
            bitmap_font_style,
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
        if passed && let Some(style) = bitmap_font_style {
            result["bitmapFontStyle"] = style;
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
#[path = "adaptation_verification/tests.rs"]
mod tests;
