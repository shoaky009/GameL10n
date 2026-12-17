//! UI-neutral engine execution and independent resource verification.

pub(crate) mod builtins;
mod discover;
mod display;
mod execution;
pub(crate) mod font_advice;
pub(crate) mod glyph_repair;
mod probe;
mod reference_libraries;
mod runtime;
mod verification;
mod verification_policy;

pub use display::PatchTranslationCopies;
pub(crate) use reference_libraries::{ReferenceKind, bundled_reference_aliases};

pub(crate) const VERIFIER_REVISION: u32 = 28;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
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
    AdapterHandle, CancellationToken, EngineError, PackageManifest, ToolPaths,
    discovery::{Inventory, PACKAGE_MANIFEST_FILE, resolve_relative},
    protocol::{
        AdapterRequest, BuildMode, ExtractionResult, OP_EXTRACT, OP_VALIDATE, ProbeResult,
        STAGE_EXTRACTION,
    },
    research::GIT_SHA1_HEX_LEN,
};

pub(crate) const ADAPTERS_DIR: &str = "adapters";
pub(super) const BOUNDED_PROBE_BUDGET: Duration = Duration::from_secs(45);

const HOST_HELPER_FILE: &str = "rust-host-v1.py";
const READONLY_INPUTS_FILE: &str = "readonly_inputs.py";

const ENGINE_TOOLS_DIR: &str = "engine-tools";
pub(crate) const ENGINE_REFERENCE_PIN: &str = "tools/engine-reference.json";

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

pub type ProgressCallback<'a> = Option<&'a (dyn Fn(EngineProgress) + Send + Sync)>;

pub(crate) struct VerificationPreview<'a> {
    pub previous: std::sync::Weak<ExtractionResult>,
    pub publish: &'a (dyn Fn(Arc<ExtractionResult>) + Send + Sync),
}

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
        Ok(self
            .into_matching_shared_extraction(service, adapter, resource_hashes, probe)?
            .map(Arc::unwrap_or_clone))
    }

    /// Checks the same input fingerprint and keeps the live preview's shared text storage.
    pub fn into_matching_shared_extraction(
        self: Arc<Self>,
        service: &EngineService,
        adapter: &AdapterHandle,
        resource_hashes: &BTreeMap<String, String>,
        probe: &ProbeResult,
    ) -> Result<Option<Arc<ExtractionResult>>, EngineError> {
        if !self.matches(
            service,
            adapter,
            resource_hashes,
            &probe.required_files,
            Some(probe),
        )? {
            return Ok(None);
        }
        Ok(Some(Arc::unwrap_or_clone(self).extraction))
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

#[cfg(test)]
mod tests;
