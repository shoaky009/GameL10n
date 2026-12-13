//! UI-neutral engine execution and independent resource verification.

pub(crate) mod builtins;
mod discover;
mod reference_libraries;
pub(crate) use reference_libraries::{ReferenceKind, bundled_reference_aliases};
mod display;
pub use display::PatchTranslationCopies;
pub(crate) mod font_advice;
pub(crate) mod glyph_repair;
mod verification;
mod verification_policy;

pub(crate) const VERIFIER_REVISION: u32 = 28;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    ffi::OsString,
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant, SystemTime},
};

use gamel10n_translation::{
    TokenUsage, TranslationUnit,
    files::{hash_file, hash_text, read_json, write_json},
    storage::SHA256_HEX_LEN,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    AdapterHandle, CancellationToken, EngineError, PackageManifest, ToolPaths, ToolProcess,
    discovery::{Inventory, PACKAGE_MANIFEST_FILE, resolve_relative},
    native_tools::RUNTIME_MANIFEST,
    protocol::{
        AdapterRequest, AdapterResponse, BuildMode, ExtractionResult, OP_EXTRACT, OP_PROBE,
        OP_VALIDATE, PROTOCOL_VERSION, ProbeResult, STAGE_EXTRACTION,
    },
    python::{ISOLATED_FLAG, MAX_PYTHON_TIMEOUT_SECS, PYTHON_BASE_ARGS, PythonAdapter},
    research::GIT_SHA1_HEX_LEN,
    vntextpatch::VnTextPatch,
};

pub(crate) const ADAPTERS_DIR: &str = "adapters";
pub(super) const BOUNDED_PROBE_BUDGET: Duration = Duration::from_secs(45);

const HOST_HELPER_FILE: &str = "rust-host-v1.py";
const READONLY_INPUTS_FILE: &str = "readonly_inputs.py";
const ISOLATION_FILE: &str = "isolation.py";
const ENGINE_TOOLS_DIR: &str = "engine-tools";
pub(crate) const ENGINE_REFERENCE_PIN: &str = "tools/engine-reference.json";

const WORK_DIR: &str = "work";
const HELPER_TIMEOUT_GRACE_SECS: u64 = 10;
const PROBE_HEADER_BYTES: u64 = 65_536;
const PROBE_MAX_ROUNDS: usize = 4;
const PROBE_MAX_RANGES: usize = 64;
const PROBE_MAX_RANGE_BYTES: u64 = 1024 * 1024;
const PROBE_MAX_TOTAL_BYTES: u64 = 8 * 1024 * 1024;

pub(crate) fn read_engine_reference_pin(path: &Path) -> Result<Option<Value>, EngineError> {
    if !path.try_exists()? {
        return Ok(None);
    }
    let pin: Value = read_json(path).map_err(|error| EngineError::Protocol(error.to_string()))?;
    if !pin["reference"].is_object() {
        return Err(EngineError::Protocol("依赖缺少 reference。".into()));
    }
    validate_reference(&pin["reference"])?;
    Ok(Some(pin))
}

fn validate_reference(reference: &Value) -> Result<(), EngineError> {
    ReferenceKind::of(reference)?;
    for (key, length) in [
        ("revision", GIT_SHA1_HEX_LEN),
        ("librarySha256", SHA256_HEX_LEN),
    ] {
        if !reference[key].as_str().is_some_and(|hash| {
            hash.len() == length && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
        }) {
            return Err(EngineError::Protocol(format!("引擎依赖 {key} 无效。")));
        }
    }
    Ok(())
}

pub(crate) struct ResolvedEngineLibrary {
    pub(crate) pin: Value,
    pub(crate) path: PathBuf,
}

pub(crate) struct ResolvedToolPaths {
    pub(crate) paths: Value,
    pub(crate) library: Option<ResolvedEngineLibrary>,
}

fn canonical_output(path: &Path) -> Result<PathBuf, EngineError> {
    let path = std::path::absolute(path)?;
    for ancestor in path.ancestors() {
        match ancestor.canonicalize() {
            Ok(root) => {
                let remaining = path.strip_prefix(ancestor).expect("ancestor of output");
                if remaining
                    .components()
                    .any(|c| !matches!(c, std::path::Component::Normal(_)))
                {
                    return Err(EngineError::Protocol("输出路径包含目录穿越。".into()));
                }
                return Ok(root.join(remaining));
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    && ancestor.symlink_metadata().is_err() =>
            {
                continue;
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(EngineError::Protocol("无法解析输出路径。".into()))
}

pub type ProgressCallback<'a> = Option<&'a (dyn Fn(EngineProgress) + Send + Sync)>;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineProgress {
    #[serde(skip)]
    pub translation_preview: Option<Arc<ExtractionResult>>,
    pub stage: String,
    pub message: String,
    /// The message is model-authored and retains its punctuation in project logs.
    #[serde(skip)]
    pub message_from_model: bool,
    pub usage: TokenUsage,
    pub tool_name: Option<String>,
    pub turn: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_requests: Option<u64>,
    #[serde(default)]
    pub api_requests_estimated: bool,
    /// Refreshes the current status without adding a user-facing log entry.
    #[serde(skip)]
    pub status_only: bool,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub progress_note: Value,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub last_breakthrough: Value,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryResult {
    pub adapter: Option<AdapterHandle>,
    pub probe: Option<ProbeResult>,
    pub diagnostics: Vec<String>,
    pub file_count: usize,
    pub complete: bool,
    #[serde(default)]
    pub reuse_failures: Vec<GeneratedAdapterReuseFailure>,
    #[serde(default)]
    pub builtin_probes: Vec<BuiltinAdapterProbeObservation>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneratedAdapterReuseFailure {
    pub id: String,
    pub version: String,
    pub failed_stage: String,
    pub evidence: Vec<String>,
    #[serde(default)]
    pub source_directory: Option<PathBuf>,
    #[serde(default)]
    pub original_roundtrip_passed: bool,
    #[serde(default)]
    pub input_fingerprint: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BuiltinAdapterProbeObservation {
    pub format: String,
    pub status: String,
    pub resources: Vec<String>,
    pub diagnostic: Option<String>,
    pub observed_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerificationResult {
    pub passed: bool,
    pub original_roundtrip_passed: bool,
    pub diagnostics: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<crate::VerificationIssue>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub adapter_issues: Vec<gamel10n_translation::ValidationIssue>,
    pub units: usize,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extracted_sources: BTreeMap<String, usize>,
    pub runtime_tested: bool,
    pub resource_hashes: BTreeMap<String, String>,
    #[serde(default = "cacheable_verification")]
    pub cacheable: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub stage_timings_ms: BTreeMap<String, u64>,
    #[serde(skip)]
    pub accepts_validation_context: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_member_retry: Option<ArchiveMemberRetry>,
    /// Only the current invocation can hand off extracted text to the project.
    #[serde(skip)]
    pub verified_extraction: Option<Arc<VerifiedExtraction>>,
}

/// Inputs for reproducing a partial translation failure in a small archive fixture.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveMemberRetry {
    pub resource: String,
    pub members: BTreeSet<String>,
    pub translations: BTreeMap<String, String>,
}

impl ArchiveMemberRetry {
    fn for_speaker_difference(
        issue: &crate::VerificationIssue,
        unit: &TranslationUnit,
        units: &[TranslationUnit],
        translations: &BTreeMap<String, String>,
    ) -> Option<Self> {
        let spec = crate::adaptation_assets::archive_member_retry_spec(&unit.resource_path)?;
        if issue.code != crate::VerificationIssueCode::IdentityMismatch
            || issue.field_differences.len() != 1
            || issue.field_differences[0].field != "speaker"
            || translations.is_empty()
            || translations.len() > 2
            || translations.values().any(|value| value.len() > 4096)
        {
            return None;
        }
        let member = |unit: &TranslationUnit| {
            if unit.resource_path != issue.resource_path.as_deref()? {
                return None;
            }
            (spec.member_name)(&unit.locator).map(str::to_owned)
        };
        let mut members = BTreeSet::from([member(unit)?]);
        for id in translations.keys() {
            let translated = units.iter().find(|unit| unit.id == *id)?;
            members.insert(member(translated)?);
        }
        Some(Self {
            resource: unit.resource_path.clone(),
            members,
            translations: translations.clone(),
        })
    }
}

/// A successful verification's original text, bound to the package, resource bytes and extraction request.
/// It is intentionally absent from saved sessions and published verification reports.
#[derive(Clone, Debug)]
pub struct VerifiedExtraction {
    input_fingerprint: String,
    extraction: Arc<ExtractionResult>,
}

impl VerifiedExtraction {
    pub(crate) fn matches(
        &self,
        service: &EngineService,
        adapter: &AdapterHandle,
        resource_hashes: &BTreeMap<String, String>,
        resources: &[String],
        probe: Option<&ProbeResult>,
    ) -> Result<bool, EngineError> {
        Ok(
            verified_adapter_fingerprint(service, adapter)?.is_some_and(|package| {
                self.input_fingerprint
                    == extraction_fingerprint(&package, resource_hashes, resources, probe)
            }),
        )
    }

    pub(crate) fn check_coverage_samples(&self, coverage: &Value) -> Result<(), EngineError> {
        check_coverage_samples(&self.extraction.units, coverage)
    }

    /// The caller supplies freshly checked snapshot hashes. Changed inputs use normal extraction.
    pub fn into_matching_extraction(
        self: Arc<Self>,
        service: &EngineService,
        adapter: &AdapterHandle,
        resource_hashes: &BTreeMap<String, String>,
        probe: &ProbeResult,
    ) -> Result<Option<ExtractionResult>, EngineError> {
        if !self.matches(
            service,
            adapter,
            resource_hashes,
            &probe.required_files,
            Some(probe),
        )? {
            return Ok(None);
        }
        Ok(Some(Arc::unwrap_or_clone(
            Arc::unwrap_or_clone(self).extraction,
        )))
    }
}

fn extraction_fingerprint(
    manifest_hash: &str,
    resources: &BTreeMap<String, String>,
    resource_order: &[String],
    probe: Option<&ProbeResult>,
) -> String {
    let inputs = json!({
        "verifierRevision": VERIFIER_REVISION,
        "manifest": manifest_hash,
        "resources": resources,
        "resourceOrder": resource_order,
        "context": probe.map(ProbeResult::request_context),
    });
    hash_text(&inputs.to_string())
}

fn check_coverage_samples(units: &[TranslationUnit], coverage: &Value) -> Result<(), EngineError> {
    for sample in coverage["samples"].as_array().into_iter().flatten() {
        if !units.iter().any(|unit| {
            Some(unit.resource_path.as_str()) == sample["resourcePath"].as_str()
                && Some(unit.locator.as_str()) == sample["locator"].as_str()
                && Some(unit.source_text.as_str()) == sample["sourceText"].as_str()
        }) {
            return Err(EngineError::Rejected(format!(
                "独立覆盖锚点不匹配：{} {}",
                sample["resourcePath"], sample["locator"]
            )));
        }
    }
    Ok(())
}

fn verified_adapter_fingerprint(
    service: &EngineService,
    adapter: &AdapterHandle,
) -> Result<Option<String>, EngineError> {
    let AdapterHandle::Python {
        package_directory: Some(directory),
        id,
        version,
        entry,
    } = adapter
    else {
        return Ok(None);
    };
    if !directory.join(PACKAGE_MANIFEST_FILE).is_file() {
        return Ok(None);
    }
    let manifest = PackageManifest::load(directory)?;
    if &manifest.id != id || &manifest.version != version {
        return Ok(None);
    }
    let declared = manifest.handle(directory)?;
    if let AdapterHandle::Python {
        entry: declared_entry,
        ..
    } = declared
        && entry.canonicalize()? != declared_entry.canonicalize()?
    {
        return Ok(None);
    }
    service
        .verification_package_hash(&manifest, directory)
        .map(Some)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ValidationContext<'a> {
    schema_version: u32,
    source_directory: &'a Path,
    output_directory: &'a Path,
    resource_files: &'a [String],
    output_files: &'a [String],
    original_units: &'a [TranslationUnit],
    output_units: &'a [TranslationUnit],
}

fn cacheable_verification() -> bool {
    true
}

/// Reusable non-isolated helper script directory owned by an application or service instance,
/// automatically cleaned up when the last owner drops on normal exit.
#[derive(Clone, Debug, Default)]
pub struct SharedHelperDir(Arc<Mutex<Option<tempfile::TempDir>>>);

impl SharedHelperDir {
    pub fn new() -> Self {
        Self::default()
    }

    fn ensure_scripts(
        &self,
        source: &str,
        readonly_inputs: &str,
    ) -> Result<(PathBuf, PathBuf), EngineError> {
        let mut guard = self
            .0
            .lock()
            .map_err(|_| EngineError::Protocol("辅助脚本缓存不可用。".into()))?;
        let needs_init = guard.as_ref().is_none_or(|dir| {
            !dir.path().join(HOST_HELPER_FILE).is_file()
                || !dir.path().join(READONLY_INPUTS_FILE).is_file()
        });
        if needs_init {
            let directory = tempfile::tempdir()?;
            fs::write(directory.path().join(HOST_HELPER_FILE), source)?;
            fs::write(directory.path().join(READONLY_INPUTS_FILE), readonly_inputs)?;
            *guard = Some(directory);
        }
        let dir_path = guard
            .as_ref()
            .expect("shared helper initialized")
            .path()
            .to_path_buf();
        let helper = dir_path.join(HOST_HELPER_FILE);
        Ok((dir_path, helper))
    }
}

#[derive(Clone, Debug)]
pub struct EngineService {
    pub asset_root: PathBuf,
    pub tools: ToolPaths,
    pub shared_directory: PathBuf,
    shared_helper_dir: SharedHelperDir,
    pub(crate) disabled_families: BTreeSet<String>,
    excluded_adapters: BTreeSet<(String, String)>,
    preferred_adapter: Option<String>,
    ordered_packages_only: bool,
    discovery_inputs: crate::adaptation::AdaptationInputs,
    pub(crate) build_identity: Option<(String, String)>,
    pub(crate) isolate_execution: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DiscoveryVerification {
    ProbeOnly,
    Complete,
}

impl EngineService {
    pub fn new(asset_root: impl Into<PathBuf>, tools: ToolPaths) -> Self {
        let shared_directory = tools.root.join(ENGINE_TOOLS_DIR);
        Self {
            asset_root: asset_root.into(),
            tools,
            shared_directory,
            shared_helper_dir: SharedHelperDir::new(),
            disabled_families: BTreeSet::new(),
            excluded_adapters: BTreeSet::new(),
            preferred_adapter: None,
            ordered_packages_only: false,
            discovery_inputs: Default::default(),
            build_identity: None,
            isolate_execution: cfg!(windows),
        }
    }

    pub fn with_shared_directory(mut self, directory: impl Into<PathBuf>) -> Self {
        self.shared_directory = directory.into();
        self
    }

    pub fn with_shared_helper_dir(mut self, directory: SharedHelperDir) -> Self {
        self.shared_helper_dir = directory;
        self
    }

    pub fn with_execution_isolation(mut self, enabled: bool) -> Self {
        self.isolate_execution = cfg!(windows) && enabled;
        self
    }

    /// Identifies the host binary in diagnostic logs without changing model context.
    pub fn with_build_identity(mut self, version: &str, git_hash: &str) -> Self {
        self.build_identity = Some((version.into(), git_hash.into()));
        self
    }

    /// Checks supplied packages in their given order without built-in fallback.
    pub fn with_ordered_packages_only(mut self) -> Self {
        self.ordered_packages_only = true;
        self
    }

    /// Probe and verify published packages against the original resources behind an installed patch.
    pub fn with_discovery_inputs(mut self, inputs: crate::adaptation::AdaptationInputs) -> Self {
        self.discovery_inputs = inputs;
        self
    }

    pub fn with_disabled_families(mut self, families: impl IntoIterator<Item = String>) -> Self {
        self.disabled_families = families.into_iter().collect();
        self
    }

    /// Keeps an existing project's adapter ahead of newly available built-in profiles.
    pub fn with_preferred_adapter(mut self, adapter_id: Option<String>) -> Self {
        self.preferred_adapter = adapter_id;
        self
    }

    /// Skips candidates already found incompatible during this recognition attempt.
    pub fn with_excluded_adapters(
        mut self,
        adapters: impl IntoIterator<Item = (String, String)>,
    ) -> Self {
        self.excluded_adapters = adapters.into_iter().collect();
        self
    }

    /// Identifies build code that can change independently of the adapter's saved identity.
    /// A published Python package already binds its own files in its manifest.
    pub async fn patch_builder_fingerprint(
        &self,
        adapter: &AdapterHandle,
        cancellation: &CancellationToken,
    ) -> Result<Option<String>, EngineError> {
        let inputs = match adapter {
            AdapterHandle::Python {
                package_directory: Some(directory),
                ..
            } => {
                let Some(files) = self.package_runtime_hashes(directory)? else {
                    return Ok(None);
                };
                files
            }
            AdapterHandle::Python { entry, .. } => {
                return verified_file_hash(entry, false).map(Some);
            }
            AdapterHandle::Native { .. } => self.create_native_pin()?,
            bundled => {
                let registration = bundled
                    .bundled_registration()
                    .ok_or_else(|| EngineError::Protocol("未登记的内置适配器。".into()))?;
                return (registration.fingerprint)(self, cancellation)
                    .await
                    .map(Some);
            }
        };
        Ok(Some(hash_text(&inputs.to_string())))
    }

    /// Checks a published package and its pinned shared dependencies without reading a game.
    pub async fn verify_package(
        &self,
        directory: &Path,
        cancellation: &CancellationToken,
    ) -> Result<VerificationResult, EngineError> {
        if cancellation.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        let manifest = PackageManifest::load(directory)?;
        self.verify_package_handle(directory, &manifest, cancellation)
            .await?;
        let files: Vec<_> = manifest
            .package_files
            .keys()
            .filter(|file| file.ends_with(".py"))
            .map(|file| resolve_relative(directory, file))
            .collect::<Result<_, _>>()?;
        self.helper(&json!({"operation":"syntax","files":files}), cancellation)
            .await?;
        Ok(VerificationResult {
            passed: true,
            diagnostics: vec![
                "发布文件哈希、Python 语法及运行依赖校验通过；本次未执行游戏资源验收或运行游戏。"
                    .into(),
            ],
            ..VerificationResult::default()
        })
    }

    /// Checks the published files and freshly hashes pinned dependencies before manual verification.
    pub async fn verify_package_handle(
        &self,
        directory: &Path,
        manifest: &PackageManifest,
        cancellation: &CancellationToken,
    ) -> Result<AdapterHandle, EngineError> {
        let adapter = manifest.handle(directory)?;
        self.tool_paths_checked(Some(directory), true, cancellation)
            .await?;
        Ok(adapter)
    }

    pub(crate) fn report(progress: ProgressCallback<'_>, stage: &str, message: impl Into<String>) {
        if let Some(progress) = progress {
            progress(EngineProgress {
                stage: stage.into(),
                message: message.into(),
                ..EngineProgress::default()
            });
        }
    }

    pub(crate) async fn helper(
        &self,
        request: &Value,
        cancellation: &CancellationToken,
    ) -> Result<Value, EngineError> {
        const SOURCE: &str = include_str!("../python/host.py");
        const READONLY_INPUTS: &str = include_str!("../python/readonly_inputs.py");
        let isolated = self.isolate_execution
            && matches!(request["operation"].as_str(), Some("run" | "run_tool"));
        let (_fresh_dir, helper_dir, helper) = if isolated {
            // Fresh files inherit grantable ACLs instead of retaining permissions from an old install.
            let directory = tempfile::tempdir()?;
            let helper = directory.path().join(HOST_HELPER_FILE);
            fs::write(&helper, SOURCE)?;
            fs::write(directory.path().join(READONLY_INPUTS_FILE), READONLY_INPUTS)?;
            let dir_path = directory.path().to_path_buf();
            (Some(directory), dir_path, helper)
        } else {
            let (dir_path, helper) = self
                .shared_helper_dir
                .ensure_scripts(SOURCE, READONLY_INPUTS)?;
            (None, dir_path, helper)
        };
        let mut process = ToolProcess::new(self.tools.python())
            .with_arguments(
                PYTHON_BASE_ARGS
                    .into_iter()
                    .map(OsString::from)
                    .chain([helper.into_os_string()]),
            )
            .with_timeout(Duration::from_secs(
                request
                    .get("timeoutSeconds")
                    .and_then(Value::as_u64)
                    .unwrap_or(MAX_PYTHON_TIMEOUT_SECS)
                    .clamp(1, MAX_PYTHON_TIMEOUT_SECS)
                    + HELPER_TIMEOUT_GRACE_SECS,
            ));
        if isolated {
            fs::write(
                helper_dir.join(ISOLATION_FILE),
                include_str!("../python/isolation.py"),
            )?;
            process = process.with_arguments([OsString::from(ISOLATED_FLAG)]);
            let workspace = PathBuf::from(
                request["workspace"]
                    .as_str()
                    .ok_or_else(|| EngineError::Protocol("缺少执行工作目录。".into()))?,
            );
            let mut read_paths = vec![self.tools.root.clone(), helper_dir];
            let mut input_paths = Vec::new();
            if let Some(paths) = request["resourcePaths"].as_object() {
                input_paths.extend(paths.values().filter_map(Value::as_str).map(PathBuf::from));
            }
            // Only run_engine_python supplies these host-resolved paths. run_tool
            // arguments must not become filesystem grants through extra JSON keys.
            if request["operation"] == "run" {
                if let Some(path) = request["resourceDirectory"]
                    .as_str()
                    .filter(|p| !p.is_empty())
                {
                    input_paths.push(path.into());
                }
                if let Some(path) = request["library"].as_str().filter(|path| !path.is_empty()) {
                    read_paths.push(path.into());
                }
                for key in ["hostCommand", "vnTextPatchCommand"] {
                    if let Some(executable) = request["toolPaths"][key][0].as_str() {
                        let path = Path::new(executable);
                        if path.is_absolute()
                            && path.is_file()
                            && let Some(parent) = path.parent()
                        {
                            read_paths.push(parent.into());
                        }
                    }
                }
            }
            let work = resolve_relative(&workspace, WORK_DIR)?;
            fs::create_dir_all(&work)?;
            read_paths.push(workspace.clone());
            process = process
                .with_current_directory(&workspace)
                .with_isolation(self.tools.isolated_runner(), read_paths, vec![work])
                .with_isolated_inputs(input_paths);
        }
        let result: Value = process.execute(request, cancellation).await?;
        if !result
            .get("success")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return Err(EngineError::Rejected(
                result
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("Python 辅助操作失败。")
                    .into(),
            ));
        }
        Ok(result.get("result").cloned().unwrap_or(Value::Null))
    }

    pub(crate) async fn inspect_native(
        &self,
        request: &Value,
        cancellation: &CancellationToken,
    ) -> Result<Value, EngineError> {
        let mut request = request.clone();
        request["protocolVersion"] = json!(PROTOCOL_VERSION);
        let response: Value = ToolProcess::new(self.tools.vntextpatch())
            .with_arguments([OsString::from("inspect")])
            .execute(&request, cancellation)
            .await?;
        if response["success"].as_bool() != Some(true) {
            return Err(EngineError::Rejected(
                response["error"]
                    .as_str()
                    .unwrap_or("静态分析失败。")
                    .into(),
            ));
        }
        Ok(response["result"].clone())
    }

    pub(crate) fn current_reference(&self) -> Result<Value, EngineError> {
        self.current_reference_for_kind(ReferenceKind::Catalog)
    }

    pub(crate) fn current_reference_for_kind(
        &self,
        kind: ReferenceKind,
    ) -> Result<Value, EngineError> {
        let name = kind.manifest_name();
        let current = self.tools.root.join(ENGINE_TOOLS_DIR).join(name);
        if !current.is_file() {
            return Err(EngineError::Rejected(format!(
                "缺少当前共享引擎工具库 {name}，请通过设置恢复工具文件。"
            )));
        }
        let reference: Value =
            read_json(&current).map_err(|error| EngineError::Protocol(error.to_string()))?;
        validate_reference(&reference)?;
        if ReferenceKind::of(&reference)? != kind {
            return Err(EngineError::Protocol("当前引擎工具库类型无效。".into()));
        }
        Ok(reference)
    }

    pub(crate) fn reference_library(&self, reference: &Value) -> Result<PathBuf, EngineError> {
        self.resolve_reference_library(reference, false)
    }

    pub(crate) fn resolve_catalog(&self, pin: Value) -> Result<ResolvedEngineLibrary, EngineError> {
        if !ReferenceKind::of(&pin)?.is_catalog() {
            return Err(EngineError::Protocol("引擎依赖不是共享参考目录。".into()));
        }
        let path = self.reference_library(&pin)?;
        Ok(ResolvedEngineLibrary { pin, path })
    }

    pub(crate) async fn reference_library_checked(
        &self,
        reference: &Value,
        force_rehash: bool,
    ) -> Result<PathBuf, EngineError> {
        if !force_rehash {
            return self.reference_library(reference);
        }
        let service = self.clone();
        let reference = reference.clone();
        tokio::task::spawn_blocking(move || service.resolve_reference_library(&reference, true))
            .await
            .map_err(|error| EngineError::Protocol(error.to_string()))?
    }

    fn resolve_reference_library(
        &self,
        reference: &Value,
        force_rehash: bool,
    ) -> Result<PathBuf, EngineError> {
        let revision = reference
            .get("revision")
            .and_then(Value::as_str)
            .ok_or_else(|| EngineError::Protocol("引擎依赖缺少 revision。".into()))?;
        if revision.len() != GIT_SHA1_HEX_LEN
            || !revision.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(EngineError::Protocol("引擎依赖版本无效。".into()));
        }
        let relative = format!("references/{revision}/library.zip");
        let expected = reference
            .get("librarySha256")
            .and_then(Value::as_str)
            .ok_or_else(|| EngineError::Protocol("引擎依赖缺少文件哈希。".into()))?;
        let root = self.tools.root.join(ENGINE_TOOLS_DIR);
        let path = resolve_relative(&root, &relative)?;
        if !path.is_file() {
            return Err(EngineError::Rejected(format!(
                "缺少当前引擎库 {revision}，请通过设置恢复工具文件。"
            )));
        }
        if verified_file_hash(&path, force_rehash)? != expected {
            return Err(EngineError::Rejected(
                "共享引擎工具库内容已变化，请恢复当前工具文件。".into(),
            ));
        }
        Ok(path)
    }

    pub(crate) async fn tool_paths(
        &self,
        package: Option<&Path>,
        cancellation: &CancellationToken,
    ) -> Result<ResolvedToolPaths, EngineError> {
        self.tool_paths_checked(package, false, cancellation).await
    }

    fn host_tool_paths(&self) -> Value {
        let paths = json!({"python": self.tools.python()});
        #[cfg(unix)]
        {
            let mut paths = paths;
            let glyphs = self.tools.root.join("glyphs");
            paths["glyphRasterizer"] = json!(glyphs.join("gamel10n-glyph-rasterizer"));
            paths["glyphFont"] = json!(glyphs.join("NotoSerifSC-VF.ttf"));
            if let Some(font) = std::env::var_os("GAMEL10N_SIMSUN_FONT") {
                paths["simsunFont"] = json!(PathBuf::from(font));
            }
            paths
        }
        #[cfg(not(unix))]
        paths
    }

    async fn tool_paths_checked(
        &self,
        package: Option<&Path>,
        force_rehash: bool,
        cancellation: &CancellationToken,
    ) -> Result<ResolvedToolPaths, EngineError> {
        let mut paths = self.host_tool_paths();
        let mut bound_library = None;
        let mut native = Some(self.tools.vntextpatch());
        if let Some(package) = package {
            let native_pin = package.join(crate::native_tools::PIN_PATH);
            let has_native_pin = native_pin.is_file();
            if has_native_pin {
                let pin: Value = read_json(&native_pin)
                    .map_err(|error| EngineError::Protocol(error.to_string()))?;
                native = Some(self.resolve_native_tools(&pin)?);
            }
            if let Some(pin) = read_engine_reference_pin(&package.join(ENGINE_REFERENCE_PIN))? {
                if pin["nativePinRequired"] == true && !has_native_pin {
                    native = None;
                }
                let runtime: Value =
                    read_json(&self.tools.root.join("python").join(RUNTIME_MANIFEST))
                        .map_err(|error| EngineError::Protocol(error.to_string()))?;
                if !crate::python::pinned_runtime_matches(&pin, &runtime) {
                    return Err(EngineError::Rejected(
                        "适配器固定的 Python 版本与当前工具不一致，请恢复原版本。".into(),
                    ));
                }
                if let Some(files) = runtime.get("files").and_then(Value::as_object) {
                    let python_root = self.tools.root.join("python");
                    let checks: Vec<(String, String)> = files
                        .iter()
                        .map(|(relative, expected)| {
                            (relative.clone(), expected.as_str().unwrap_or("").to_owned())
                        })
                        .collect();
                    tokio::task::spawn_blocking(move || {
                        for (relative, expected) in checks {
                            let path = resolve_relative(&python_root, &relative)?;
                            if verified_file_hash(&path, force_rehash)? != expected {
                                return Err(EngineError::Rejected(format!(
                                    "共享 Python 文件已变化：{relative}"
                                )));
                            }
                        }
                        Ok::<_, EngineError>(())
                    })
                    .await
                    .map_err(|error| EngineError::Protocol(error.to_string()))??;
                }
                let library = self
                    .resolve_current_reference(
                        ReferenceKind::of(&pin["reference"])?,
                        force_rehash,
                        cancellation,
                    )
                    .await?;
                paths["engineLibrary"] = json!(library.path);
                bound_library = Some(library);
            }
        }
        if let Some(executable) = native {
            paths["vnTextPatch"] = json!(executable);
            paths["vnTextPatchCommand"] = json!([executable]);
            paths["hostCommand"] = json!([executable]);
        }
        Ok(ResolvedToolPaths {
            paths,
            library: bound_library,
        })
    }

    pub async fn execute(
        &self,
        adapter: &AdapterHandle,
        request: &AdapterRequest,
        cancellation: &CancellationToken,
    ) -> Result<AdapterResponse, EngineError> {
        self.execute_with_hashes(adapter, request, None, None, cancellation)
            .await
    }

    /// Supplies previously checked source and patch hashes to the adapter's integrity checks.
    /// A passing validation rechecks the entire supplied source baseline.
    /// Callers must keep the checked inputs stable until execution starts.
    pub async fn execute_with_hashes(
        &self,
        adapter: &AdapterHandle,
        request: &AdapterRequest,
        expected_source_hashes: Option<&BTreeMap<String, String>>,
        expected_patch_hashes: Option<&BTreeMap<String, String>>,
        cancellation: &CancellationToken,
    ) -> Result<AdapterResponse, EngineError> {
        let mut request = request.clone();
        if let Some(output) = &request.output_directory {
            let source = request.source_directory.canonicalize()?;
            let output = canonical_output(output)?;
            if output == source || output.starts_with(&source) || source.starts_with(&output) {
                return Err(EngineError::Protocol(
                    "适配器输出目录必须与源目录分离。".into(),
                ));
            }
        }
        if let Some(files) = &request.resource_files {
            for relative in files {
                resolve_relative(&request.source_directory, relative)?;
            }
        }
        if let Some(output) = request
            .output_directory
            .as_ref()
            .filter(|_| request.operation == OP_EXTRACT)
        {
            if request.extra.get("buildMode").and_then(Value::as_str) != Some("overlay")
                || !matches!(adapter, AdapterHandle::Python { .. })
            {
                return Err(EngineError::Protocol(
                    "结合补丁提取文本需要 Python 适配器显式支持 overlay 模式。".into(),
                ));
            }
            let files: Vec<String> = serde_json::from_value(
                request
                    .extra
                    .get("outputFiles")
                    .cloned()
                    .unwrap_or(Value::Null),
            )?;
            for relative in files {
                if !resolve_relative(output, &relative)?.is_file() {
                    return Err(EngineError::Protocol(format!(
                        "覆盖包声明的文件不存在：{relative}"
                    )));
                }
            }
        }
        let source_hashes =
            if builtins::checks_resource_scope(adapter) && request.operation != OP_PROBE {
                match request.resource_files.as_ref() {
                    Some(files) => Some(match expected_source_hashes {
                        Some(expected) => selected_hashes(expected, files)?,
                        None => {
                            let source_dir = request.source_directory.clone();
                            let files = files.clone();
                            tokio::task::spawn_blocking(move || hashes(&source_dir, &files))
                                .await
                                .map_err(|error| EngineError::Protocol(error.to_string()))??
                        }
                    }),
                    None => None,
                }
            } else {
                None
            };
        let patch_hashes = if matches!(request.operation.as_str(), OP_VALIDATE | OP_EXTRACT) {
            match request.output_directory.as_ref() {
                Some(output) => Some(match expected_patch_hashes {
                    Some(expected) => expected.clone(),
                    None => {
                        let output = output.clone();
                        tokio::task::spawn_blocking(move || directory_hashes(&output))
                            .await
                            .map_err(|error| EngineError::Protocol(error.to_string()))??
                    }
                }),
                None => None,
            }
        } else {
            None
        };
        // Only the paired validator may reuse build-time proofs. Source hashes are already
        // available for resource integrity, including for replace-mode builds.
        let readback_scope =
            |output_directory: &Option<PathBuf>| json!([adapter, source_hashes, output_directory]);
        if let Some(mut bound) = request.extra.remove("memberReadback")
            && request.operation == OP_VALIDATE
            && source_hashes.is_some()
            && bound.get("scope") == Some(&readback_scope(&request.output_directory))
            && let Some(record) = bound.get_mut("record")
        {
            request.extra.insert("memberReadback".into(), record.take());
        }
        let response = match adapter {
            AdapterHandle::Native { format } => {
                request.format = Some(format.clone());
                VnTextPatch::new(&self.tools)
                    .execute(&request, cancellation)
                    .await
            }
            AdapterHandle::Python {
                entry,
                package_directory,
                ..
            } => {
                if let Some(package) = package_directory {
                    if package.join(PACKAGE_MANIFEST_FILE).is_file() {
                        PackageManifest::load(package)?.handle(package)?;
                    }
                    request
                        .extra
                        .insert("adapterDirectory".into(), json!(package));
                }
                request.extra.insert(
                    "toolPaths".into(),
                    self.tool_paths(package_directory.as_deref(), cancellation)
                        .await?
                        .paths,
                );
                PythonAdapter::new(&self.tools, entry)?
                    .with_execution_isolation(self.isolate_execution)
                    .execute_with_assets(self, &request, cancellation)
                    .await
            }
            bundled => {
                let registration = bundled
                    .bundled_registration()
                    .ok_or_else(|| EngineError::Protocol("未登记的内置适配器。".into()))?;
                registration.execute(self, &mut request, cancellation).await
            }
        };
        if response
            .as_ref()
            .is_err_and(|error| !matches!(error, EngineError::Incompatible { .. }))
        {
            return response;
        }
        let validated_sources = expected_source_hashes.filter(|_| {
            request.operation == OP_VALIDATE
                && response.as_ref().is_ok_and(|response| {
                    response
                        .validation
                        .as_ref()
                        .is_some_and(|validation| validation.passed && validation.issues.is_empty())
                })
        });
        if let Some(expected) = validated_sources.or(source_hashes.as_ref()) {
            let source_dir = request.source_directory.clone();
            let files: Vec<_> = expected.keys().cloned().collect();
            let actual = tokio::task::spawn_blocking(move || hashes(&source_dir, &files))
                .await
                .map_err(|error| EngineError::Protocol(error.to_string()))??;
            if actual != *expected {
                return Err(EngineError::Rejected(
                    "适配器修改了只读源资源；操作未被接受。".into(),
                ));
            }
        }
        if let (Some(expected), Some(output)) = (patch_hashes, &request.output_directory) {
            let output = output.clone();
            let actual = tokio::task::spawn_blocking(move || directory_hashes(&output))
                .await
                .map_err(|error| EngineError::Protocol(error.to_string()))??;
            if actual != expected {
                return Err(EngineError::Rejected(
                    "适配器在读取或校验期间修改了补丁输出。".into(),
                ));
            }
        }
        let mut response = response?;
        if let Some(build) = response.build.as_mut()
            && let Some(record) = build.member_readback.take()
            && source_hashes.is_some()
        {
            build.member_readback =
                Some(json!({"scope": readback_scope(&request.output_directory), "record": record}));
        }
        // A script may report its implementation version; project pins use the immutable package version.
        if let (
            AdapterHandle::Python {
                package_directory: Some(package),
                id,
                version,
                ..
            },
            Some(probe),
        ) = (adapter, response.probe.as_mut())
            && package.join(PACKAGE_MANIFEST_FILE).is_file()
        {
            probe.adapter_id.clone_from(id);
            probe.adapter_version.clone_from(version);
        }
        if let Some(probe) = &response.probe {
            if let Some(launch) = &probe.launch {
                launch.validate_relative()?;
            }
            if probe.required_files.is_empty() {
                return Err(EngineError::Protocol("适配器没有选择必需资源。".into()));
            }
            for relative in &probe.required_files {
                resolve_relative(&request.source_directory, relative)?;
                if request.resource_files.as_ref().is_some_and(|files| {
                    !files.iter().any(|file| file.eq_ignore_ascii_case(relative))
                }) {
                    return Err(EngineError::Protocol(format!(
                        "适配器选择了候选以外的资源：{relative}"
                    )));
                }
            }
            let normalized: BTreeSet<_> = probe
                .required_files
                .iter()
                .map(|path| path.replace('\\', "/").to_lowercase())
                .collect();
            if normalized.len() != probe.required_files.len() {
                return Err(EngineError::Protocol("适配器返回重复的必需资源。".into()));
            }
            if let Some(executable) = &probe.original_executable {
                resolve_relative(&request.source_directory, executable)?;
                if !normalized.contains(&executable.replace('\\', "/").to_lowercase()) {
                    return Err(EngineError::Protocol(
                        "原启动程序必须包含在 requiredFiles 中。".into(),
                    ));
                }
            }
        }
        if let Some(extraction) = &mut response.extraction {
            validate_raw_units(&extraction.units, &request.source_directory)?;
            if builtins::checks_resource_scope(adapter) {
                let allowed: BTreeSet<_> = if let Some(resources) = &request.resource_files {
                    resources
                        .iter()
                        .map(|path| path.replace('\\', "/").to_lowercase())
                        .collect()
                } else {
                    Inventory::scan(&request.source_directory)?
                        .files
                        .into_iter()
                        .map(|file| file.path.to_lowercase())
                        .collect()
                };
                for unit in &extraction.units {
                    if unit.id.encode_utf16().count() > 512 {
                        return Err(EngineError::Incompatible {
                            stage: STAGE_EXTRACTION,
                            message: "提取的文本 ID 超过 512 字符。".into(),
                        });
                    }
                    if !allowed.contains(&unit.resource_path.replace('\\', "/").to_lowercase()) {
                        return Err(EngineError::Incompatible {
                            stage: STAGE_EXTRACTION,
                            message: format!("提取的文字不属于所选资源：{}", unit.resource_path),
                        });
                    }
                }
                if !extraction
                    .units
                    .iter()
                    .any(|unit| !unit.source_text.trim().is_empty())
                {
                    return Err(EngineError::Incompatible {
                        stage: STAGE_EXTRACTION,
                        message: "适配器返回的提取记录为空或全部为纯空白，没有可翻译内容。".into(),
                    });
                }
                extraction
                    .units
                    .retain(|unit| !unit.source_text.trim().is_empty());
            }
        }
        if let Some(validation) = &response.validation
            && validation.passed
            && !validation.issues.is_empty()
        {
            return Err(EngineError::Protocol(
                "适配器同时报告校验通过和阻塞问题。".into(),
            ));
        }
        if let Some(build) = &response.build {
            if build.mode == BuildMode::Overlay && !matches!(adapter, AdapterHandle::Python { .. })
            {
                return Err(EngineError::Protocol(
                    "覆盖包模式需要 Python 适配器。".into(),
                ));
            }
            let output = request
                .output_directory
                .as_ref()
                .ok_or_else(|| EngineError::Protocol("构建缺少输出目录。".into()))?;
            let declared: BTreeSet<_> =
                build.files.iter().map(|path| path.to_lowercase()).collect();
            if declared.len() != build.files.len() {
                return Err(EngineError::Protocol("补丁包含重复文件路径。".into()));
            }
            for relative in &build.files {
                if build.mode == BuildMode::Overlay
                    && resolve_relative(&request.source_directory, relative)?.exists()
                {
                    return Err(EngineError::Protocol(format!(
                        "覆盖包不能替换原资源，请使用新增路径或 replace 模式：{relative}"
                    )));
                }
                if !resolve_relative(output, relative)?.is_file() {
                    return Err(EngineError::Protocol(format!(
                        "适配器声明的输出不存在：{relative}"
                    )));
                }
            }
            let launch = build.launch_target()?;
            if let Some(launch) = &launch
                && launch.location == crate::protocol::LaunchLocation::Patch
                && !declared.contains(&launch.configuration.executable.to_lowercase())
            {
                return Err(EngineError::Protocol(
                    "补丁启动程序必须包含在声明输出中。".into(),
                ));
            }
            let inventory = Inventory::scan(output)?;
            if !inventory.complete || crate::discovery::is_link(&output.symlink_metadata()?) {
                return Err(EngineError::Protocol("无法完整核对补丁输出目录。".into()));
            }
            for file in inventory.files {
                if !declared.contains(&file.path.to_lowercase()) {
                    return Err(EngineError::Protocol(format!(
                        "补丁包含未声明输出：{}",
                        file.path
                    )));
                }
                let extension = Path::new(&file.path)
                    .extension()
                    .and_then(|value| value.to_str())
                    .unwrap_or("")
                    .to_lowercase();
                let executable = ["exe", "bat", "cmd", "ps1"].contains(&extension.as_str());
                #[cfg(unix)]
                let executable =
                    executable || crate::discovery::is_host_program(&output.join(&file.path));
                if executable
                    && launch.is_none()
                    && !resolve_relative(&request.source_directory, &file.path)?.is_file()
                {
                    return Err(EngineError::Protocol(
                        "新增可执行补丁输出必须声明明确的启动入口。".into(),
                    ));
                }
                if extension == "exe" {
                    let path = resolve_relative(output, &file.path)?;
                    let original = resolve_relative(&request.source_directory, &file.path)?
                        .is_file()
                        .then(|| request.source_directory.join(&file.path));
                    let original =
                        (verification_policy::for_adapter(adapter).original_executable)(&file.path)
                            .map(|path| request.source_directory.join(path))
                            .or(original);
                    let checked=self.inspect_native(&json!({"operation":"executable_check","path":path,"original":original}),cancellation).await?;
                    if checked["passed"].as_bool() != Some(true) {
                        return Err(EngineError::Rejected(format!(
                            "补丁 EXE 静态加载检查未通过：{}",
                            checked["issues"]
                        )));
                    }
                }
            }
        }
        Ok(response)
    }

    pub async fn discover(
        &self,
        source: &Path,
        packages: &[PathBuf],
        cancellation: &CancellationToken,
        progress: ProgressCallback<'_>,
    ) -> Result<DiscoveryResult, EngineError> {
        Self::report(progress, "扫描游戏资源", "正在读取目录与格式线索。");
        let inventory = self.discovery_inputs.inventory(Inventory::scan(source)?)?;
        self.discover_with_inventory(source, packages, &inventory, cancellation, progress)
            .await
    }

    pub async fn discover_with_inventory(
        &self,
        source: &Path,
        packages: &[PathBuf],
        inventory: &Inventory,
        cancellation: &CancellationToken,
        progress: ProgressCallback<'_>,
    ) -> Result<DiscoveryResult, EngineError> {
        self.discover_with_inventory_and_failures(
            source,
            packages,
            inventory,
            &[],
            DiscoveryVerification::ProbeOnly,
            None,
            cancellation,
            progress,
        )
        .await
    }

    pub async fn discover_with_failures(
        &self,
        source: &Path,
        packages: &[PathBuf],
        previous_failures: &[GeneratedAdapterReuseFailure],
        cancellation: &CancellationToken,
        progress: ProgressCallback<'_>,
    ) -> Result<DiscoveryResult, EngineError> {
        let inventory = self.discovery_inputs.inventory(Inventory::scan(source)?)?;
        self.discover_with_inventory_and_failures(
            source,
            packages,
            &inventory,
            previous_failures,
            DiscoveryVerification::Complete,
            None,
            cancellation,
            progress,
        )
        .await
    }

    /// Probe a selected runtime against current logical game inputs.
    pub async fn probe_adapter(
        &self,
        adapter: &AdapterHandle,
        source: &Path,
        inputs: &crate::adaptation::AdaptationInputs,
        cancellation: &CancellationToken,
    ) -> Result<Option<ProbeResult>, EngineError> {
        if let Some(package) = adapter.package_directory() {
            let manifest = PackageManifest::load(package)?;
            let inventory = inputs.inventory(Inventory::scan(source)?)?;
            return self
                .probe_bounded_with_inputs(
                    adapter,
                    source,
                    &manifest.resources(&inventory),
                    inputs,
                    cancellation,
                )
                .await;
        }
        if !inputs.files.is_empty() || !inputs.excluded.is_empty() {
            return Err(EngineError::Protocol(
                "该适配器无法对已绑定的制作输入执行探测。".into(),
            ));
        }
        Ok(self
            .execute(adapter, &AdapterRequest::new(OP_PROBE, source), cancellation)
            .await?
            .probe)
    }

    /// Execute a developer request against an unpublished script using its supplied tool paths.
    pub async fn execute_script_tool(
        &self,
        entry: &Path,
        request: &AdapterRequest,
        cancellation: &CancellationToken,
    ) -> Result<AdapterResponse, EngineError> {
        PythonAdapter::new(&self.tools, entry)?
            .with_execution_isolation(self.isolate_execution)
            .execute(request, cancellation)
            .await
    }

    /// Execute a developer request addressed to the native script worker.
    pub async fn execute_native_tool(
        &self,
        request: &AdapterRequest,
        cancellation: &CancellationToken,
    ) -> Result<AdapterResponse, EngineError> {
        VnTextPatch::new(&self.tools)
            .execute(request, cancellation)
            .await
    }

    pub async fn probe_bounded(
        &self,
        adapter: &AdapterHandle,
        source: &Path,
        resources: &[String],
        cancellation: &CancellationToken,
    ) -> Result<Option<ProbeResult>, EngineError> {
        self.probe_bounded_with_evidence(adapter, source, resources, cancellation)
            .await
            .map(|(probe, _)| probe)
    }

    pub(crate) async fn probe_bounded_with_evidence(
        &self,
        adapter: &AdapterHandle,
        source: &Path,
        resources: &[String],
        cancellation: &CancellationToken,
    ) -> Result<(Option<ProbeResult>, Value), EngineError> {
        self.probe_bounded_with_limit(
            adapter,
            source,
            resources,
            &crate::adaptation::AdaptationInputs::default(),
            cancellation,
            BOUNDED_PROBE_BUDGET,
        )
        .await
    }

    pub async fn probe_bounded_with_inputs(
        &self,
        adapter: &AdapterHandle,
        source: &Path,
        resources: &[String],
        inputs: &crate::adaptation::AdaptationInputs,
        cancellation: &CancellationToken,
    ) -> Result<Option<ProbeResult>, EngineError> {
        self.probe_inputs_with_evidence(adapter, source, resources, inputs, cancellation)
            .await
            .map(|(probe, _)| probe)
    }

    pub(crate) async fn probe_inputs_with_evidence(
        &self,
        adapter: &AdapterHandle,
        source: &Path,
        resources: &[String],
        inputs: &crate::adaptation::AdaptationInputs,
        cancellation: &CancellationToken,
    ) -> Result<(Option<ProbeResult>, Value), EngineError> {
        self.probe_bounded_with_limit(
            adapter,
            source,
            resources,
            inputs,
            cancellation,
            BOUNDED_PROBE_BUDGET,
        )
        .await
    }

    async fn probe_bounded_with_limit(
        &self,
        adapter: &AdapterHandle,
        source: &Path,
        resources: &[String],
        inputs: &crate::adaptation::AdaptationInputs,
        cancellation: &CancellationToken,
        limit: Duration,
    ) -> Result<(Option<ProbeResult>, Value), EngineError> {
        let budget = crate::process::ProcessBudget::new(limit);
        self.probe_bounded_with_budget(adapter, source, resources, inputs, cancellation, &budget)
            .await
    }

    async fn probe_bounded_with_budget(
        &self,
        adapter: &AdapterHandle,
        source: &Path,
        resources: &[String],
        inputs: &crate::adaptation::AdaptationInputs,
        cancellation: &CancellationToken,
        budget: &Arc<crate::process::ProcessBudget>,
    ) -> Result<(Option<ProbeResult>, Value), EngineError> {
        let deadline = cancellation.child_token();
        let operation = crate::process::ProcessBudget::scope(
            Arc::clone(budget),
            self.probe_bounded_inner(adapter, source, resources, inputs, &deadline),
        );
        tokio::pin!(operation);
        tokio::select! {
            result = &mut operation => result,
            () = budget.expired() => {
                deadline.cancel();
                let _ = operation.await;
                Err(EngineError::Timeout)
            }
        }
    }

    async fn probe_bounded_inner(
        &self,
        adapter: &AdapterHandle,
        source: &Path,
        resources: &[String],
        inputs: &crate::adaptation::AdaptationInputs,
        cancellation: &CancellationToken,
    ) -> Result<(Option<ProbeResult>, Value), EngineError> {
        let staged = tempfile::tempdir()?;
        let mut files = Vec::new();
        for relative in resources {
            if cancellation.is_cancelled() {
                return Err(EngineError::Cancelled);
            }
            let path = inputs.file(source, relative)?;
            let length = path.metadata()?.len();
            let target = resolve_relative(staged.path(), relative)?;
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut bytes = Vec::new();
            File::open(path)?
                .take(PROBE_HEADER_BYTES)
                .read_to_end(&mut bytes)?;
            fs::write(target, &bytes)?;
            files.push(json!({"path":relative,"length":length,"headerBytes":bytes.len()}));
        }
        let staged_hashes = hashes(
            staged.path(),
            &files
                .iter()
                .filter_map(|value| value["path"].as_str().map(str::to_owned))
                .collect::<Vec<_>>(),
        )?;
        let header_bytes: u64 = files
            .iter()
            .filter_map(|file| file["headerBytes"].as_u64())
            .sum();
        let mut evidence_ranges: BTreeMap<(String, u64, u64), String> = files
            .iter()
            .filter_map(|file| {
                let path = file["path"].as_str()?;
                Some((
                    (path.to_owned(), 0, file["headerBytes"].as_u64()?),
                    staged_hashes.get(path)?.clone(),
                ))
            })
            .collect();
        let mut request = AdapterRequest::new(OP_PROBE, staged.path());
        request.resource_files = Some(resources.to_vec());
        request.extra.insert("probeFiles".into(), json!(files));
        request.extra.insert(
            "probeReadLimits".into(),
            json!({
                "maximumRounds": PROBE_MAX_ROUNDS,
                "maximumRanges": PROBE_MAX_RANGES,
                "maximumRangeBytes": PROBE_MAX_RANGE_BYTES,
                "maximumTotalBytes": PROBE_MAX_TOTAL_BYTES,
            }),
        );
        let ranges_directory = tempfile::tempdir()?;
        let mut ranges = Vec::new();
        let mut seen = BTreeSet::new();
        let mut total = 0_u64;
        let mut range_hashes: BTreeMap<PathBuf, String> = BTreeMap::new();
        for round in 0..=PROBE_MAX_ROUNDS {
            let response = self.execute(adapter, &request, cancellation).await?;
            if hashes(
                staged.path(),
                &staged_hashes.keys().cloned().collect::<Vec<_>>(),
            )? != staged_hashes
            {
                return Err(EngineError::Rejected("适配器修改了探测输入。".into()));
            }
            for (path, expected) in &range_hashes {
                if hash_file(path).map_err(|error| EngineError::Protocol(error.to_string()))?
                    != *expected
                {
                    return Err(EngineError::Rejected("适配器修改了只读探测片段。".into()));
                }
            }
            if response.probe_reads.is_empty() {
                let ranges = evidence_ranges
                    .iter()
                    .map(|((path, offset, length), hash)| {
                        json!({"path": path, "offset": offset, "length": length, "sha256": hash})
                    })
                    .collect::<Vec<_>>();
                return Ok((
                    response.probe,
                    json!({"ranges": ranges, "readFiles": files.len(), "readBytes": header_bytes + total}),
                ));
            }
            if round == PROBE_MAX_ROUNDS || response.probe.is_some() {
                return Err(EngineError::Protocol(
                    "适配器探测读取轮数或结果冲突。".into(),
                ));
            }
            for range in response.probe_reads {
                if !resources.contains(&range.path)
                    || range.length == 0
                    || range.length > PROBE_MAX_RANGE_BYTES
                    || ranges.len() >= PROBE_MAX_RANGES
                    || total + range.length > PROBE_MAX_TOTAL_BYTES
                    || !seen.insert((range.path.clone(), range.offset, range.length))
                {
                    return Err(EngineError::Protocol(
                        "适配器请求了超出范围、重复或过量的探测片段。".into(),
                    ));
                }
                let path = inputs.file(source, &range.path)?;
                if range
                    .offset
                    .checked_add(range.length)
                    .is_none_or(|end| end > path.metadata().map(|value| value.len()).unwrap_or(0))
                {
                    return Err(EngineError::Protocol("探测片段超出文件长度。".into()));
                }
                let mut stream = File::open(path)?;
                stream.seek(SeekFrom::Start(range.offset))?;
                let mut bytes = vec![0; range.length as usize];
                stream.read_exact(&mut bytes)?;
                let path = ranges_directory
                    .path()
                    .join(format!("range-{}.bin", ranges.len()));
                fs::write(&path, bytes)?;
                let hash =
                    hash_file(&path).map_err(|error| EngineError::Protocol(error.to_string()))?;
                if evidence_ranges
                    .insert(
                        (range.path.clone(), range.offset, range.length),
                        hash.clone(),
                    )
                    .is_some_and(|previous| previous != hash)
                {
                    return Err(EngineError::Rejected("探测期间原资源片段发生变化。".into()));
                }
                range_hashes.insert(path.clone(), hash);
                total += range.length;
                ranges.push(json!({"path":range.path,"offset":range.offset,"length":range.length,"dataPath":path}));
            }
            request.extra.insert("probeRanges".into(), json!(ranges));
        }
        Err(EngineError::Protocol("适配器未完成探测。".into()))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Verification exposes independent resource, baseline and execution controls without coupling to project storage."
    )]
    pub async fn verify(
        &self,
        adapter: &AdapterHandle,
        source: &Path,
        resources: &[String],
        directory: &Path,
        baseline: &[TranslationUnit],
        cancellation: &CancellationToken,
        progress: ProgressCallback<'_>,
    ) -> Result<VerificationResult, EngineError> {
        self.verify_with_coverage(
            adapter,
            source,
            resources,
            directory,
            baseline,
            &Value::Null,
            None,
            None,
            None,
            cancellation,
            progress,
        )
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Verification retains per-game probe choices without staging unrelated resources."
    )]
    pub async fn verify_probed(
        &self,
        adapter: &AdapterHandle,
        source: &Path,
        probe: &ProbeResult,
        directory: &Path,
        baseline: &[TranslationUnit],
        cancellation: &CancellationToken,
        progress: ProgressCallback<'_>,
    ) -> Result<VerificationResult, EngineError> {
        self.verify_with_coverage(
            adapter,
            source,
            &probe.required_files,
            directory,
            baseline,
            &Value::Null,
            None,
            Some(probe),
            None,
            cancellation,
            progress,
        )
        .await
    }
}

fn record_verification_stage(
    timings: &mut BTreeMap<String, u64>,
    phase: &str,
    started: &mut Instant,
) {
    *timings.entry(phase.into()).or_default() += started.elapsed().as_millis() as u64;
    *started = Instant::now();
}

fn directory_hashes(root: &Path) -> Result<BTreeMap<String, String>, EngineError> {
    let inventory = Inventory::scan(root)?;
    if !inventory.complete {
        return Err(EngineError::Rejected(
            "补丁目录扫描未完成，无法确认只读验证。".into(),
        ));
    }
    hashes(
        root,
        &inventory
            .files
            .into_iter()
            .map(|file| file.path)
            .collect::<Vec<_>>(),
    )
}

#[derive(Clone, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(windows)]
    creation_time: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
}

fn file_stamp(path: &Path) -> Result<FileStamp, EngineError> {
    let meta = fs::metadata(path)?;
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    #[cfg(windows)]
    use std::os::windows::fs::MetadataExt;
    Ok(FileStamp {
        len: meta.len(),
        modified: meta.modified().ok(),
        #[cfg(windows)]
        creation_time: meta.creation_time(),
        #[cfg(unix)]
        ino: meta.ino(),
        #[cfg(unix)]
        ctime: meta.ctime(),
        #[cfg(unix)]
        ctime_nsec: meta.ctime_nsec(),
    })
}

fn file_hash_cache() -> &'static Mutex<HashMap<PathBuf, (FileStamp, String)>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (FileStamp, String)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Caches SHA-256 digests of runtime/library files keyed by metadata for normal execution,
/// while explicit integrity checks pass `force_rehash = true` to always recompute from disk.
fn verified_file_hash(path: &Path, force_rehash: bool) -> Result<String, EngineError> {
    let stamp = file_stamp(path)?;
    let cache = file_hash_cache();
    if !force_rehash
        && let Ok(guard) = cache.lock()
        && let Some((cached_stamp, digest)) = guard.get(path)
        && *cached_stamp == stamp
    {
        return Ok(digest.clone());
    }
    let digest = hash_file(path).map_err(|error| EngineError::Protocol(error.to_string()))?;
    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= 512 {
            guard.clear();
        }
        guard.insert(path.to_path_buf(), (stamp, digest.clone()));
    }
    Ok(digest)
}

pub(crate) fn hashes(
    root: &Path,
    resources: &[String],
) -> Result<BTreeMap<String, String>, EngineError> {
    resources
        .iter()
        .map(|relative| {
            Ok((
                relative.clone(),
                hash_file(&resolve_relative(root, relative)?)
                    .map_err(|error| EngineError::Protocol(error.to_string()))?,
            ))
        })
        .collect()
}

fn selected_hashes(
    expected: &BTreeMap<String, String>,
    resources: &[String],
) -> Result<BTreeMap<String, String>, EngineError> {
    resources
        .iter()
        .map(|path| {
            expected
                .get(path)
                .cloned()
                .map(|hash| (path.clone(), hash))
                .ok_or_else(|| EngineError::Protocol(format!("验收资源缺少内容哈希：{path}")))
        })
        .collect()
}

fn token_set(unit: &TranslationUnit) -> BTreeSet<&str> {
    unit.protected_tokens
        .iter()
        .flatten()
        .map(String::as_str)
        .collect()
}

fn validate_raw_units(units: &[TranslationUnit], source: &Path) -> Result<(), EngineError> {
    let mut seen = std::collections::HashSet::with_capacity(units.len());
    let mut checked_paths = std::collections::HashSet::new();
    for unit in units {
        if unit.id.trim().is_empty() || !seen.insert(unit.id.as_str()) {
            return Err(EngineError::Incompatible {
                stage: "extraction",
                message: "提取包含空 ID 或重复 ID。".into(),
            });
        }
        if checked_paths.insert(unit.resource_path.as_str()) {
            resolve_relative(source, &unit.resource_path)?;
        }
        if let Some(tokens) = &unit.protected_tokens
            && (tokens.len() > 64
                || tokens.iter().any(|token| {
                    token.is_empty()
                        || token.encode_utf16().count() > 256
                        || !unit.source_text.contains(token)
                }))
        {
            return Err(EngineError::Incompatible {
                stage: "extraction",
                message: "提取的运行时占位符声明无效。".into(),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
