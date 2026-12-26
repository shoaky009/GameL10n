//! Reusable adapter component metadata and the component-specific source whitelist.
use super::{
    ReleaseFile, Session, copy::PreparedCopy, select_release, strings, text, workspace_file,
};
use crate::{
    CancellationToken, EngineError, EngineService, discovery::resolve_relative, native_tools,
};
use gamel10n_translation::files::{hash_bytes, read_json, write_json};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    io::Read,
    path::Path,
};

const VERSION: &str = "2.34.0";
pub(super) const HOST_HELPER_PATH: &str = "tools/gamel10n_host.py";
pub(super) static HOST_HELPER: &[u8] = crate::adaptation_assets::ADAPTER_HOST_SOURCE.as_bytes();

// Only replace unmodified protocol bridges from earlier releases. A custom
// bridge at the same path still needs the normal dependency conflict check.
pub(super) fn previous_host_helper(sha256: &str) -> bool {
    matches!(
        sha256,
        "92f4a14fdd03b8a523deb23ae79a0fa3708dc22e762b4760be0176c8c0c54378"
            | "79e3bb2332f5a2fc5bac043a9aa14815f2eab8a15d6561354b783124843727b5"
            | "02a22c8320d4b9d749465112aa5a84deeab7e79b9e076b3802c8ad7c3e957887"
            | "67cc421ae1d564e279e5e186336c3e74c5666f6c5a7013bca597d348029fd736"
            | "30eaca25e6003922a38685bf56a97516af61b7203aba14fa1d0d0c426d4d3ced"
    )
}

const SLOW_STAGE_MS: u64 = 10_000;
const USAGE: &str = "按 api 和 example 接入组件，有 probeCall 时可直接运行小样。work/ 下的探针用于分析，src/tools/ 下的组件供正式适配器复用。接入后仍需当前资源验收和游戏显示验证";
#[path = "adaptation_components/attached_sources.rs"]
mod attached_sources;
use attached_sources::REGISTRATIONS as ATTACHED_SOURCES;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Component {
    id: String,
    name: String,
    scope: String,
    origin: String,
    api: String,
    example: String,
    files: Vec<ComponentFile>,
    #[serde(default)]
    prepared_assets: BTreeMap<String, PinnedAsset>,
    #[serde(default)]
    source_bundles: BTreeMap<String, SourceBundle>,
    source_bundles_from: Option<String>,
    engine_families: Vec<String>,
    #[serde(default)]
    search_aliases: Vec<String>,
    sample_check: Option<String>,
    sample_discovery: Option<SampleDiscovery>,
    #[serde(default)]
    recommend_on_sample_pass: bool,
    probe_call: Option<Value>,
    partial_build_match: Option<PartialBuildMatch>,
    #[serde(default)]
    recommended_with: Vec<String>,
    #[serde(default)]
    performance_stages: Vec<String>,
    #[serde(default)]
    native_tools: bool,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SampleDiscovery {
    #[serde(default)]
    pub(crate) file_names: Vec<String>,
    #[serde(default)]
    pub(crate) extensions: Vec<String>,
    magic_hex: Option<String>,
    #[serde(default)]
    magic_only: bool,
    predicate: Option<SamplePredicate>,
    limit: Option<usize>,
    #[serde(default)]
    pub(crate) auto_trial: bool,
    #[serde(default)]
    pub(crate) exclusive: bool,
    evidence: Option<String>,
    next_action: Option<String>,
    #[serde(default)]
    companions: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
enum SamplePredicate {
    Ai5vDictionary,
    WhaleScript,
    PuppetDialogue,
}

impl SamplePredicate {
    fn matches(self, path: &Path, header: &[u8]) -> bool {
        match self {
            Self::Ai5vDictionary => {
                let Some(size) = header
                    .first_chunk::<2>()
                    .map(|raw| u16::from_le_bytes(*raw))
                else {
                    return false;
                };
                let size = usize::from(size);
                (4..=258).contains(&size)
                    && size % 2 == 0
                    && header.get(2..size).is_some_and(|dictionary| {
                        dictionary.chunks_exact(2).all(|pair| {
                            matches!(pair[0], 0x81..=0x9f | 0xe0..=0xfc)
                                && matches!(pair[1], 0x40..=0x7e | 0x80..=0xfc)
                        })
                    })
            }
            Self::WhaleScript => {
                !header.is_empty()
                    && !header.contains(&0)
                    && path
                        .file_stem()
                        .and_then(|stem| stem.to_str())
                        .is_some_and(|stem| {
                            stem.len() == 16 && stem.bytes().all(|byte| byte.is_ascii_hexdigit())
                        })
            }
            Self::PuppetDialogue => {
                let marker = b"PuppetEngine";
                !header.contains(&0) && header.windows(marker.len()).any(|bytes| bytes == marker)
            }
        }
    }
}

impl SampleDiscovery {
    pub(crate) fn limit(&self) -> usize {
        self.limit.unwrap_or(2)
    }

    pub(crate) fn wants_file(&self, name: &str, extension: &str) -> bool {
        self.file_names
            .iter()
            .any(|known| known.eq_ignore_ascii_case(name))
            || self
                .extensions
                .iter()
                .any(|known| known.eq_ignore_ascii_case(extension))
    }

    pub(crate) fn matches(&self, file: &str, header: &[u8]) -> bool {
        let path = Path::new(file);
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            return false;
        };
        (self.wants_file(
            name,
            path.extension().and_then(|ext| ext.to_str()).unwrap_or(""),
        ) || self.magic_only && self.magic_hex.is_some())
            && self.magic_hex.as_ref().is_none_or(|magic| {
                magic.len() % 2 == 0
                    && header.get(..magic.len() / 2).is_some_and(|prefix| {
                        prefix
                            .iter()
                            .map(|byte| format!("{byte:02x}"))
                            .collect::<String>()
                            .eq_ignore_ascii_case(magic)
                    })
            })
            && self
                .predicate
                .is_none_or(|predicate| predicate.matches(path, header))
    }

    pub(crate) fn is_companion(&self, file: &str) -> bool {
        Path::new(file)
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                self.companions
                    .values()
                    .any(|expected| ext.eq_ignore_ascii_case(expected))
            })
    }

    /// The argument names are defined by the component's sample-check entry point.
    pub(crate) fn paths(&self, input: &str) -> BTreeMap<String, String> {
        let mut paths = BTreeMap::from([("input".into(), input.to_owned())]);
        for (role, extension) in &self.companions {
            let path = Path::new(input).with_extension(extension);
            paths.insert(role.clone(), path.to_string_lossy().replace('\\', "/"));
        }
        paths
    }
}

pub(crate) struct ComponentSampleDiscovery {
    pub(crate) id: String,
    pub(crate) discovery: SampleDiscovery,
    sample_check: bool,
}

impl ComponentSampleDiscovery {
    pub(crate) fn report(&self, sample_files: &[String]) -> Value {
        let evidence = self.discovery.evidence.as_deref().unwrap_or(
            "文件名、声明的文件头及伴随资源符合组件探测条件，须用完整样本确认。",
        );
        let mut report = json!({
            "id": self.id,
            "sampleFiles": sample_files,
            "evidence": evidence,
        });
        if self.sample_check {
            report["inspectCall"] =
                json!({"tool":"inspect_adapter_component","arguments":{"id":self.id}});
        } else {
            report["copyCall"] =
                json!({"tool":"copy_adapter_components","arguments":{"ids":[self.id]}});
        }
        if let Some(next_action) = &self.discovery.next_action {
            report["nextAction"] = json!(next_action);
        }
        report
    }
}

pub(crate) fn sample_discoveries() -> Result<Vec<ComponentSampleDiscovery>, EngineError> {
    Ok(catalog()?
        .into_iter()
        .filter_map(|component| {
            Some(ComponentSampleDiscovery {
                id: component.id,
                discovery: component.sample_discovery?,
                sample_check: component.sample_check.is_some(),
            })
        })
        .collect())
}

pub(super) fn sample_discovery(id: &str) -> Result<Option<SampleDiscovery>, EngineError> {
    Ok(catalog()?
        .into_iter()
        .find(|component| component.id == id && component.sample_check.is_some())
        .and_then(|component| component.sample_discovery))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartialBuildMatch {
    family_keys: Vec<String>,
    component_file: String,
}

impl Component {
    fn asset_catalog(&self) -> &str {
        self.source_bundles_from.as_deref().unwrap_or(&self.id)
    }

    fn recommendation(&self) -> Value {
        json!({
            "id": self.id,
            "scope": self.scope,
            "inspectCall": {"tool":"inspect_adapter_component","arguments":{"id":self.id}},
            "copyCall": {"tool":"copy_adapter_components","arguments":{"ids":[self.id]}}
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ComponentFile {
    name: String,
    path: String,
    binary: bool,
    partial_build_call: Option<String>,
}

impl ComponentFile {
    fn package_path(&self) -> Option<&str> {
        self.path.strip_prefix("src/")
    }

    fn matches_package(&self, files: &BTreeMap<String, String>) -> bool {
        let Some(digest) = self.package_path().and_then(|path| files.get(path)) else {
            return false;
        };
        source(&self.name).is_ok_and(|bytes| hash_bytes(bytes) == *digest)
    }
}

#[derive(Deserialize)]
struct PinnedAsset {
    size: u64,
    sha256: String,
}

#[derive(Clone, Deserialize, serde::Serialize)]
struct SourceBundle {
    asset: String,
    license: String,
}

pub(super) fn is_release_source(path: &str) -> bool {
    ATTACHED_SOURCES.iter().any(|source| source.contains(path))
}

pub(super) fn release_source_directories() -> impl Iterator<Item = &'static str> {
    ATTACHED_SOURCES.iter().map(|source| source.directory)
}

pub(super) fn visible_release_files(
    files: &[ReleaseFile],
) -> impl Iterator<Item = &ReleaseFile> + Clone {
    files.iter().filter(|file| !is_release_source(&file.path))
}

pub(super) fn retain_release_sources(
    previous: &[ReleaseFile],
    selection: &mut Vec<ReleaseFile>,
) -> Result<(), EngineError> {
    for sources in ATTACHED_SOURCES {
        if selection
            .iter()
            .any(|file| file.path.eq_ignore_ascii_case(sources.artifact))
        {
            for source in previous.iter().filter(|file| sources.contains(&file.path)) {
                select_release(selection, source.clone())?;
            }
        }
    }
    Ok(())
}

fn catalog() -> Result<Vec<Component>, EngineError> {
    let mut components: Vec<Component> =
        serde_json::from_str(include_str!("../prompts/adapter-components.json"))?;
    for index in 0..components.len() {
        if let Some(id) = &components[index].source_bundles_from {
            let provider = find(&components, id)?;
            components[index].source_bundles = provider.source_bundles.clone();
        }
    }
    Ok(components)
}

pub(crate) fn prepared_asset_hash(component: &str, name: &str) -> Result<String, EngineError> {
    let components = catalog()?;
    find(&components, component)?
        .prepared_assets
        .get(name)
        .map(|pin| pin.sha256.clone())
        .ok_or_else(|| EngineError::Protocol(format!("组件未登记固定文件 {name}")))
}

pub(super) fn partial_build_opportunity(
    package_files: &BTreeMap<String, String>,
    family_key: &str,
    probe: &crate::protocol::ProbeResult,
    verification: &crate::VerificationResult,
) -> Option<Value> {
    let (extraction_ms, build_ms) = verification.partial_build_timings()?;
    if probe.accepts_patch_locations()
        || verification.units < 2
        || extraction_ms.min(build_ms) < SLOW_STAGE_MS
    {
        return None;
    }
    for component in catalog().ok()? {
        let matches_reader = component
            .partial_build_match
            .as_ref()
            .is_some_and(|registered| {
                registered
                    .family_keys
                    .iter()
                    .any(|key| key.eq_ignore_ascii_case(family_key))
                    && component.files.iter().any(|f| {
                        f.name == registered.component_file && f.matches_package(package_files)
                    })
            });
        let writer = component.files.iter().find_map(|file| {
            let call = file.partial_build_call.as_ref()?;
            (matches_reader || file.matches_package(package_files)).then_some(call)
        });
        if let Some(call) = writer {
            return Some(json!({
                "component": component.id, "call": call,
                "initialExtractionMs": extraction_ms, "partialBuildMs": build_ms,
                "integration": "若该组件独立负责这些资源，可用 copy_adapter_components 获取写入器，用 tools.patch_locations.run_with_patch_locations 注册局部和完整写入函数。旧版入口可在 probe.buildHints 声明 patchLocationsVersion=1，在 build 和 validate 的同一资源分支调用所列函数，返回 False 时走完整写入。伴随文件继续由适配器处理。"
            }));
        }
    }
    None
}

pub(super) fn offer_validation_units(
    state: &mut Session,
    verification: &crate::VerificationResult,
    result: &mut Value,
) {
    if verification.passed || verification.accepts_validation_context || verification.units == 0 {
        return;
    }
    if let Some(elapsed) = verification
        .initial_extraction_ms()
        .filter(|ms| *ms >= SLOW_STAGE_MS)
        && !state.extra.contains_key("validationUnitsAdviceShown")
    {
        result["validationUnitsOpportunity"] = json!({
            "component": "validation-units", "initialExtractionMs": elapsed,
            "integration": "修复当前问题时，若 validate 会为比对文本再次提取成品，可用 copy_adapter_components 获取 validation-units。在外层入口接入 run_with_validation_context，使用 context['outputUnits'] 比对译文；context 为 None 时按原路径提取。保留格式、编码和字形检查。"
        });
        state
            .extra
            .insert("validationUnitsAdviceShown".into(), json!(true));
    }
}

pub(super) fn offer_performance_components(
    state: &mut Session,
    package_files: &BTreeMap<String, String>,
    verification: &crate::VerificationResult,
    result: &mut Value,
) {
    if verification.passed {
        return;
    }
    let Ok(components) = catalog() else {
        return;
    };
    let mut shown = state
        .extra
        .get("performanceAdviceShown")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut opportunities = Vec::new();
    for component in &components {
        let evidence = component.performance_stages.iter().filter_map(|stage| {
            let timed_out = verification.issues.iter().any(|issue| {
                issue.stage == *stage && issue.code == crate::VerificationIssueCode::Timeout
            });
            let elapsed = verification.stage_timings_ms.get(stage).copied();
            (timed_out || elapsed.is_some_and(|ms| ms >= SLOW_STAGE_MS))
                .then_some((timed_out, elapsed, stage))
        });
        let Some((timed_out, elapsed, stage)) = evidence.max() else {
            continue;
        };
        if shown.iter().any(|id| id == &component.id)
            || component.files.iter().all(|file| {
                file.package_path()
                    .is_some_and(|path| package_files.contains_key(path))
            })
            || !components.iter().any(|companion| {
                component.recommended_with.contains(&companion.id)
                    && companion.files.iter().any(|file| {
                        file.package_path()
                            .is_some_and(|path| package_files.contains_key(path))
                    })
            })
        {
            continue;
        }
        let mut advice = component.recommendation();
        advice["stage"] = json!(stage);
        advice["elapsedMs"] = json!(elapsed);
        advice["timedOut"] = json!(timed_out);
        opportunities.push(advice);
        shown.push(json!(component.id));
    }
    if !opportunities.is_empty() {
        result["performanceOpportunities"] = json!(opportunities);
        state
            .extra
            .insert("performanceAdviceShown".into(), json!(shown));
    }
}

fn find<'a>(components: &'a [Component], id: &str) -> Result<&'a Component, EngineError> {
    components
        .iter()
        .find(|component| component.id.eq_ignore_ascii_case(id))
        .ok_or_else(|| {
            let prefix = id.trim().to_ascii_lowercase();
            let candidates: Vec<_> = components
                .iter()
                .map(|component| component.id.as_str())
                .filter(|candidate| !prefix.is_empty() && candidate.starts_with(&prefix))
                .collect();
            if candidates.is_empty() {
                EngineError::Rejected(
                    "未知复用组件，请从 list_adapters 的 components 中选择。".into(),
                )
            } else {
                EngineError::Rejected(format!(
                    "请使用完整的组件 ID，可选：{}。",
                    candidates.join("、")
                ))
            }
        })
}

pub(super) fn matches_shipped_dependency(
    service: &EngineService,
    path: &str,
    sha256: &str,
) -> Result<bool, EngineError> {
    if let Some(content) = ATTACHED_SOURCES
        .iter()
        .find_map(|sources| sources.source(path))
    {
        return Ok(hash_bytes(content) == sha256);
    }
    let components = catalog()?;
    if let Some(name) = path.strip_prefix("src/tools/") {
        for component in &components {
            if component
                .prepared_assets
                .get(name)
                .is_some_and(|pin| pin.sha256 == sha256)
            {
                return Ok(true);
            }
            if component
                .source_bundles
                .values()
                .any(|bundle| bundle.asset == name || bundle.license == name)
                && let Some(sources) = crate::adapter_assets::sources(component.asset_catalog())?
                && sources.get(name).is_some_and(|pin| pin.sha256 == sha256)
            {
                return Ok(true);
            }
        }
    }
    let file = components
        .into_iter()
        .flat_map(|component| component.files)
        .find(|file| file.path == path);
    let Some(file) = file else {
        return Ok(false);
    };
    if file.binary {
        let original = service
            .tools
            .root
            .join("adapter-components")
            .join(file.name);
        return Ok(original.is_file()
            && gamel10n_translation::files::hash_file(&original).map_err(super::file_error)?
                == sha256);
    }
    Ok(hash_bytes(source(&file.name)?) == sha256)
}

pub(super) fn list(query: &str) -> Result<Vec<Value>, EngineError> {
    let query = query.trim().to_lowercase();
    let terms: Vec<_> = query
        .split_whitespace()
        .filter(|term| term.len() >= 3)
        .collect();
    let mut matches = Vec::new();
    for component in catalog()? {
        let searchable = format!(
            "{} {} {} {} {}",
            component.id,
            component.name,
            component.scope,
            component.origin,
            component.engine_families.join(" ")
        )
        .to_lowercase();
        let exact = searchable.contains(&query)
            || component
                .search_aliases
                .iter()
                .any(|alias| terms.iter().any(|term| term.eq_ignore_ascii_case(alias)));
        let matched = terms
            .iter()
            .filter(|term| searchable.contains(**term))
            .count();
        // A broad repository query can contain actions such as "extract" alongside a format and profile.
        if exact || matched >= 2 {
            matches.push((
                exact,
                matched,
                json!({"id":component.id,"version":VERSION,
                "name":component.name,"scope":component.scope}),
            ));
        }
    }
    matches.sort_by_key(|(exact, matched, _)| std::cmp::Reverse((*exact, *matched)));
    Ok(matches
        .into_iter()
        .map(|(_, _, component)| component)
        .collect())
}

pub(super) fn related(root: Option<&str>) -> Result<Vec<Value>, EngineError> {
    Ok(catalog()?.into_iter().filter(|component| root.is_some_and(|root|component.engine_families.iter().any(|family|family.eq_ignore_ascii_case(root)))).map(|component|json!({"id":component.id,"version":VERSION,"scope":component.scope,"inspectCall":{"tool":"inspect_adapter_component","arguments":{"id":component.id}}})).collect())
}

fn recommendations(components: &[Component], ids: &[&str]) -> Vec<Value> {
    components
        .iter()
        .filter(|component| {
            !ids.contains(&component.id.as_str())
                && component
                    .recommended_with
                    .iter()
                    .any(|reader| ids.contains(&reader.as_str()))
        })
        .map(Component::recommendation)
        .collect()
}

pub(super) fn recommend_for_sample(id: &str, result: &mut Value) -> Result<(), EngineError> {
    let catalog = catalog()?;
    let mut recommendations = recommendations(&catalog, &[id]);
    if let Some(component) = catalog
        .iter()
        .find(|component| component.id == id && component.recommend_on_sample_pass)
    {
        recommendations.insert(0, component.recommendation());
    }
    if !recommendations.is_empty() {
        result["recommendedComponents"] = json!(recommendations);
    }
    Ok(())
}

pub(super) fn sample_source(id: &str) -> Result<Option<&'static [u8]>, EngineError> {
    let components = catalog()?;
    let Some(component) = components.iter().find(|component| component.id == id) else {
        return Ok(None);
    };
    let Some(entry) = &component.sample_check else {
        return Ok(None);
    };
    if !component
        .files
        .iter()
        .any(|file| file.name == *entry && !file.binary)
    {
        return Err(EngineError::Protocol(
            "组件的小样检查入口未登记为内置源码。".into(),
        ));
    }
    source(entry).map(Some)
}

pub(super) async fn check_sample(
    service: &EngineService,
    library: &Path,
    source: &[u8],
    request: &Value,
    cancellation: &CancellationToken,
) -> Result<Value, EngineError> {
    let directory = tempfile::Builder::new().prefix("sample-check-").tempdir()?;
    let entry = directory.path().join("component.py");
    fs::write(&entry, source)?;
    let driver = "import json,runpy,sys;sys.dont_write_bytecode=True;sys.path.insert(0,sys.argv[1]);component=runpy.run_path(sys.argv[2]);print(json.dumps(component['main'](json.load(sys.stdin)),ensure_ascii=True))";
    crate::ToolProcess::new(service.tools.python())
        .with_arguments(
            crate::python::PYTHON_BASE_ARGS
                .into_iter()
                .map(OsString::from)
                .chain([
                    OsString::from("-c"),
                    OsString::from(driver),
                    library.as_os_str().to_owned(),
                    entry.into_os_string(),
                ]),
        )
        .with_timeout(super::COMPONENT_PROBE_TIMEOUT)
        .with_maximum_output_bytes(64 * 1024)
        .execute(request, cancellation)
        .await
}

pub(super) async fn run_python_component_script(
    service: &EngineService,
    component_id: &str,
    entry_name: &str,
    request: &Value,
    cancellation: &CancellationToken,
) -> Result<Value, EngineError> {
    run_python_component_script_with_library(
        service,
        component_id,
        entry_name,
        None,
        request,
        cancellation,
    )
    .await
}

pub(super) async fn run_python_component_script_with_library(
    service: &EngineService,
    component_id: &str,
    entry_name: &str,
    library: Option<&Path>,
    request: &Value,
    cancellation: &CancellationToken,
) -> Result<Value, EngineError> {
    let directory = tempfile::Builder::new().prefix("component-run-").tempdir()?;
    for (name, content) in python_component_sources(component_id, entry_name)? {
        fs::write(directory.path().join(name), content)?;
    }
    let entry = directory.path().join(entry_name);
    let driver = "import pathlib,runpy,sys;sys.path.insert(0,str(pathlib.Path(sys.argv[1]).parent));lib=sys.argv[2] if len(sys.argv)>2 else '';sys.path[:0]=([lib,str(pathlib.Path(lib).parent/'native')] if lib else []);runpy.run_path(sys.argv[1],run_name='__main__')";
    let mut args: Vec<OsString> = crate::python::PYTHON_BASE_ARGS
        .into_iter()
        .map(OsString::from)
        .chain([
            OsString::from("-c"),
            OsString::from(driver),
            entry.into_os_string(),
        ])
        .collect();
    if let Some(lib) = library {
        args.push(lib.as_os_str().to_os_string());
    }
    crate::ToolProcess::new(service.tools.python())
        .with_arguments(args)
        .with_timeout(super::COMPONENT_PROBE_TIMEOUT)
        .with_maximum_output_bytes(64 * 1024)
        .with_failure_response()
        .execute(request, cancellation)
        .await
}

pub(super) async fn inspect_archive_index(
    service: &EngineService,
    inspection: &crate::adaptation_assets::ArchiveIndexInspection,
    archive: &Path,
    cancellation: &CancellationToken,
) -> Result<Value, EngineError> {
    run_python_component_script(
        service,
        inspection.component,
        inspection.entry,
        &json!({"operation": "inspect_index", "input": archive}),
        cancellation,
    )
    .await
}

fn python_component_sources(
    component_id: &str,
    entry_name: &str,
) -> Result<Vec<(String, &'static [u8])>, EngineError> {
    let component = catalog()?
        .into_iter()
        .find(|component| component.id == component_id)
        .ok_or_else(|| EngineError::Protocol(format!("未登记组件：{component_id}。")))?;
    let sources = component
        .files
        .into_iter()
        .filter(|file| !file.binary && file.name.ends_with(".py"))
        .map(|file| Ok((file.name.clone(), source(&file.name)?)))
        .collect::<Result<Vec<_>, EngineError>>()?;
    if !sources.iter().any(|(name, _)| name == entry_name) {
        return Err(EngineError::Protocol(format!(
            "组件入口未登记为源码：{component_id}/{entry_name}。"
        )));
    }
    Ok(sources)
}

pub(super) fn component_sources_version(
    component_id: &str,
    entry_name: &str,
) -> Result<Value, EngineError> {
    Ok(json!(
        python_component_sources(component_id, entry_name)?
            .into_iter()
            .map(|(name, bytes)| (name, hash_bytes(bytes)))
            .collect::<BTreeMap<_, _>>()
    ))
}

pub(super) fn archive_index_version(
    inspection: &crate::adaptation_assets::ArchiveIndexInspection,
) -> Result<Value, EngineError> {
    component_sources_version(inspection.component, inspection.entry)
}

fn describe(component: &Component, service: &EngineService) -> Value {
    let mut description = json!({
        "id":component.id,"version":VERSION,"name":component.name,"scope":component.scope,
        "origin":component.origin,"api":component.api,"example":component.example,
        "sampleCheck":component.sample_check,
        "files":component.files.iter().map(|file|json!({"path":file.path,"binary":file.binary,"available":!file.binary||service.tools.root.join("adapter-components").join(&file.name).is_file()})).collect::<Vec<_>>(),
        "usage":USAGE
    });
    if let Some(call) = &component.probe_call {
        description["probeCall"] = call.clone();
    }
    if !component.source_bundles.is_empty() {
        description["sourceBundles"] = json!(component.source_bundles);
    }
    description
}

pub(super) fn source(name: &str) -> Result<&'static [u8], EngineError> {
    match name {
        "system4_ain.py" => Ok(include_bytes!(
            "../../../adapters/system4/system4_ain.py"
        )),
        "system4_fnl.py" => Ok(include_bytes!(
            "../../../adapters/system4/system4_fnl.py"
        )),
        "flash_avm1.py" => Ok(include_bytes!("../../../adapters/flash/flash_avm1.py")),
        "flash_avm1_adapter.py" => Ok(include_bytes!(
            "../../../adapters/flash/flash_avm1_adapter.py"
        )),
        "eagls_script.py" => Ok(include_bytes!(
            "../../../adapters/eagls/eagls_script.py"
        )),
        "nekosdk_script.py" => Ok(include_bytes!(
            "../../../adapters/nekosdk/nekosdk_script.py"
        )),
        "ai5v_mes.py" => Ok(include_bytes!("../../../adapters/ai5v/ai5v_mes.py")),
        "catsystem2_kif.py" => Ok(include_bytes!(
            "../../../adapters/catsystem2/catsystem2_kif.py"
        )),
        "yuris_ypf474.py" => Ok(include_bytes!(
            "../../../adapters/yuris/yuris_ypf474.py"
        )),
        "willplus_wsc.py" => Ok(include_bytes!(
            "../../../adapters/willplus/willplus_wsc.py"
        )),
        "engine_archive.py" => Ok(include_bytes!(
            "../../../adapters/components/engine_archive.py"
        )),
        "whale_dat.py" => Ok(include_bytes!("../../../adapters/whale/whale_dat.py")),
        "whale_script.py" => Ok(include_bytes!(
            "../../../adapters/whale/whale_script.py"
        )),
        "unityfs_bundle.py" => Ok(include_bytes!("../../../adapters/unity/bundle.py")),
        "unityfs.py" => Ok(include_bytes!(
            "../../../third_party/GalGameReverse/unityfs.py"
        )),
        "unityfs-LICENSE.txt" => Ok(include_bytes!(
            "../../../third_party/GalGameReverse/LICENSE"
        )),
        "unity_serialized_file.py" => {
            Ok(include_bytes!("../../../adapters/unity/serialized_file.py"))
        }
        "unreal_locres.py" => Ok(include_bytes!(
            "../../../adapters/unreal/unreal_locres.py"
        )),
        "windows_font_metrics.py" => Ok(include_bytes!(
            "../../../adapters/components/windows_font_metrics.py"
        )),
        "zh-hans-probe.txt" => Ok(include_bytes!(
            "../../../adapters/components/zh-hans-probe.txt"
        )),
        "sfnt.py" => Ok(include_bytes!(
            "../../../adapters/components/sfnt.py"
        )),
        "patch_font.py" => Ok(include_bytes!(
            "../../../adapters/components/patch_font.py"
        )),
        "probe_patch_font.py" => Ok(include_bytes!(
            "../../../adapters/components/probe_patch_font.py"
        )),
        "kaguya_tblstr.py" => Ok(include_bytes!(
            "../../../adapters/kaguya/kaguya_tblstr.py"
        )),
        "kaguya_uf01.py" => Ok(include_bytes!(
            "../../../adapters/kaguya/kaguya_uf01.py"
        )),
        "kaguya_wfl1.py" => Ok(include_bytes!(
            "../../../adapters/kaguya/kaguya_wfl1.py"
        )),
        "kaguya-tblstr.md" => Ok(include_bytes!(
            "../../../docs/adapters/engines/kaguya-tblstr.md"
        )),
        "xp3_adler.py" => Ok(include_bytes!(
            "../../../adapters/kirikiri/xp3_adler.py"
        )),
        "xp3_member_index.py" => Ok(include_bytes!(
            "../../../adapters/kirikiri/xp3_member_index.py"
        )),
        "xp3_smil.py" => Ok(include_bytes!(
            "../../../adapters/kirikiri/xp3_smil.py"
        )),
        "xp3_hnfn.py" => Ok(include_bytes!(
            "../../../adapters/kirikiri/xp3_hnfn.py"
        )),
        "xp3_cx.py" => Ok(include_bytes!(
            "../../../adapters/kirikiri/xp3_cx.py"
        )),
        "xp3_hnfn_scn.py" => Ok(include_bytes!(
            "../../../adapters/kirikiri/xp3_hnfn_scn.py"
        )),
        "xp3_yuz.py" => Ok(include_bytes!(
            "../../../adapters/kirikiri/xp3_yuz.py"
        )),
        "xp3_hxv4_patch.py" => Ok(include_bytes!(
            "../../../adapters/kirikiri/xp3_hxv4_patch.py"
        )),
        "xp3_hxv4_scn.py" => Ok(include_bytes!(
            "../../../adapters/kirikiri/xp3_hxv4_scn.py"
        )),
        "xp3_yuz_patch.py" => Ok(include_bytes!(
            "../../../adapters/kirikiri/xp3_yuz_patch.py"
        )),
        "xp3_sen_readback.py" => Ok(include_bytes!(
            "../../../adapters/kirikiri/xp3_sen_readback.py"
        )),
        "patch_locations.py" => Ok(include_bytes!(
            "../../../adapters/components/patch_locations.py"
        )),
        "validation_units.py" => Ok(include_bytes!(
            "../../../adapters/components/validation_units.py"
        )),
        "member_readback.py" => Ok(include_bytes!(
            "../../../adapters/components/member_readback.py"
        )),
        "xp3_yuz_profile.json" => Ok(include_bytes!(
            "../../../third_party/msg-tool/xp3_yuz_profile.json"
        )),
        "msg-tool-LICENSE.txt" => Ok(include_bytes!(
            "../../../third_party/msg-tool/msg-tool-LICENSE.txt"
        )),
        "sjis_tunnel.py" => Ok(include_bytes!(
            "../../../adapters/components/sjis_tunnel.py"
        )),
        "probe_sjis_glyph_slots.py" => Ok(include_bytes!(
            "../../../adapters/components/probe_sjis_glyph_slots.py"
        )),
        "probe_med_sjis_glyph_slots.py" => Ok(include_bytes!(
            "../../../adapters/med/probe_med_sjis_glyph_slots.py"
        )),
        "med_font_cache.py" => Ok(include_bytes!(
            "../../../adapters/med/med_font_cache.py"
        )),
        "vntextproxy_runtime.py" => Ok(include_bytes!(
            "../../../adapters/components/vntextproxy_runtime.py"
        )),
        "gdiplus_font_bridge.py" => Ok(include_bytes!(
            "../../../adapters/components/gdiplus_font_bridge.py"
        )),
        "GameL10n.FontBridge.LICENSE" => {
            Ok(include_bytes!("../../../tools/GameL10n.FontBridge/LICENSE"))
        }
        "gdi_text_bridge.py" => Ok(include_bytes!(
            "../../../adapters/components/gdi_text_bridge.py"
        )),
        "GameL10n.GdiBridge.LICENSE" => {
            Ok(include_bytes!("../../../tools/GameL10n.GdiBridge/LICENSE"))
        }
        "VNTextProxy-LICENSE.txt" => Ok(include_bytes!(
            "../../../adapters/components/VNTextProxy-LICENSE.txt"
        )),
        "kirikiri_scn_text.py" => Ok(include_bytes!(
            "../../../adapters/kirikiri/kirikiri_scn_text.py"
        )),
        "kirikiri_scn_parallel.py" => Ok(include_bytes!(
            "../../../adapters/kirikiri/kirikiri_scn_parallel.py"
        )),
        "kirikiri_kag_fields.py" => Ok(include_bytes!(
            "../../../adapters/kirikiri/kirikiri_kag_fields.py"
        )),
        "kirikiri_puppet_font.py" => Ok(include_bytes!(
            "../../../adapters/kirikiri/kirikiri_puppet_font.py"
        )),
        "kirikiri_addfont.py" => Ok(include_bytes!(
            "../../../adapters/kirikiri/kirikiri_addfont.py"
        )),
        "addFont-readme.txt" => Ok(include_bytes!(
            "../../../third_party/krkr2-addfont/addFont-readme.txt"
        )),
        "KiriKiri-LICENSE.txt" => Ok(include_bytes!(
            "../../../third_party/krkr2-addfont/KiriKiri-LICENSE.txt"
        )),
        "glyph_rasterizer.py" => Ok(include_bytes!(
            "../../../adapters/components/glyph_rasterizer.py"
        )),
        "bitmap_renderer.py" => Ok(include_bytes!(
            "../../../adapters/components/bitmap_renderer.py"
        )),
        "bitmap_font.py" => Ok(include_bytes!(
            "../../../adapters/components/bitmap_font.py"
        )),
        "kirikiri_tft.py" => Ok(include_bytes!(
            "../../../adapters/kirikiri/kirikiri_tft.py"
        )),
        "probe_bitmap_font.py" => Ok(include_bytes!(
            "../../../adapters/components/probe_bitmap_font.py"
        )),
        "bitmap_font_calibration.py" => Ok(include_bytes!(
            "../../../adapters/components/bitmap_font_calibration.py"
        )),
        "gamel10n_host.py" => Ok(HOST_HELPER),
        "qlie_runtime_sample.py" => Ok(include_bytes!(
            "../../../adapters/qlie/qlie_runtime_sample.py"
        )),
        _ => Err(EngineError::Rejected(format!("内置组件源码缺失：{name}"))),
    }
}

fn page(id: &str, path: &str, content: &str, args: &Value) -> Result<Value, EngineError> {
    let integer = |name: &str, default| {
        args.get(name).map_or(Ok(default), |value| {
            value
                .as_i64()
                .ok_or_else(|| EngineError::Protocol(format!("{name} 必须是整数。")))
        })
    };
    let offset = integer("offset", 0)?;
    let length = integer("length", super::DEFAULT_READBACK_CHARS)?;
    if !(0..=i64::from(i32::MAX)).contains(&offset)
        || !(1..=super::MAX_READBACK_CHARS).contains(&length)
    {
        return Err(EngineError::Protocol(format!(
            "offset 必须非负，length 必须为 1 到 {}。",
            super::MAX_READBACK_CHARS
        )));
    }
    let units: Vec<_> = content.encode_utf16().collect();
    let start = (offset as usize).min(units.len());
    let next = (start + length as usize).min(units.len());
    Ok(
        json!({"id":id,"version":VERSION,"path":path,"offset":start,"nextOffset":next,"totalLength":units.len(),"more":next<units.len(),"content":String::from_utf16_lossy(&units[start..next])}),
    )
}

pub(super) fn inspect(
    service: &EngineService,
    args: &Value,
    cancellation: &CancellationToken,
) -> Result<Value, EngineError> {
    if cancellation.is_cancelled() {
        return Err(EngineError::Cancelled);
    }
    let components = catalog()?;
    let id = text(args, "id")?;
    let component = find(&components, id)?;
    let Some(path) = args.get("path").and_then(Value::as_str) else {
        let mut description = describe(component, service);
        if let Some(sources) = crate::adapter_assets::sources(component.asset_catalog())? {
            description["sources"] = json!(sources);
        }
        let recommendations = recommendations(&components, &[component.id.as_str()]);
        if !recommendations.is_empty() {
            description["recommendedComponents"] = json!(recommendations);
        }
        return Ok(description);
    };
    let path = path.replace('\\', "/");
    if let Some(content) = ATTACHED_SOURCES
        .iter()
        .filter(|sources| sources.component == component.id)
        .find_map(|sources| sources.source(&path))
    {
        return page(id, &path, &String::from_utf8_lossy(content), args);
    }
    let file = component
        .files
        .iter()
        .find(|file| !file.binary && file.path == path)
        .ok_or_else(|| EngineError::Rejected("源码路径不在此组件索引中。".into()))?;
    page(
        id,
        &file.path,
        &String::from_utf8_lossy(source(&file.name)?),
        args,
    )
}

fn prepared_asset(
    workspace: &Path,
    relative: &str,
    selected: &[&Component],
) -> Result<(String, Vec<u8>), EngineError> {
    let relative = relative.replace('\\', "/");
    if !relative.starts_with("work/") {
        return Err(EngineError::Protocol(
            "准备好的组件文件必须位于 work/。".into(),
        ));
    }
    let path = resolve_relative(workspace, &relative)?;
    let name = relative.rsplit('/').next().unwrap_or_default();
    let pin = selected
        .iter()
        .find_map(|component| component.prepared_assets.get(name))
        .ok_or_else(|| EngineError::Rejected(format!("所选组件没有登记此文件：{name}")))?;
    // Keep the exact bytes checked against the built-in pin for the publication copy.
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(pin.size + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 != pin.size || hash_bytes(&bytes) != pin.sha256 {
        return Err(EngineError::Rejected(format!(
            "组件文件的大小或 SHA-256 与内置版本不符：{name}"
        )));
    }
    Ok((format!("src/tools/{name}"), bytes))
}

pub(super) fn copy(
    service: &EngineService,
    workspace: &Path,
    state: &mut Session,
    args: &Value,
) -> Result<Value, EngineError> {
    copy_files(service, workspace, state, args, Vec::new(), None)
}

pub(super) async fn copy_selected(
    service: &EngineService,
    workspace: &Path,
    state: &mut Session,
    args: &Value,
    cancellation: &CancellationToken,
) -> Result<Value, EngineError> {
    if args["sourceBundle"].is_null() {
        return copy(service, workspace, state, args);
    }
    let bundle_name = text(args, "sourceBundle")?;
    let selections = strings(args, "ids")?;
    let [id] = selections.as_slice() else {
        return Err(EngineError::Protocol(
            "选择素材包时只需指定其所属组件。".into(),
        ));
    };
    let catalog = catalog()?;
    let component = find(&catalog, id)?;
    let bundle = component
        .source_bundles
        .get(bundle_name)
        .ok_or_else(|| EngineError::Protocol("组件未登记此素材包。".into()))?;
    let required = crate::protocol::RequiredAssets {
        catalog: component.asset_catalog().to_owned(),
        files: vec![bundle.asset.clone(), bundle.license.clone()],
    };
    let paths = crate::adapter_assets::resolve(service, &required, cancellation).await?;
    let pins = crate::adapter_assets::sources(&required.catalog)?.unwrap_or_default();
    let mut files = Vec::new();
    for (name, path) in paths {
        if cancellation.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        let relative = format!("src/tools/{name}");
        let copy = PreparedCopy::read(&path, &resolve_relative(workspace, &relative)?)?;
        if pins
            .get(&name)
            .is_none_or(|pin| pin.sha256 != copy.sha256())
        {
            return Err(EngineError::Rejected(format!("素材缓存内容已变化：{name}")));
        }
        files.push((relative, copy));
    }
    let license = format!("src/tools/{}", bundle.license);
    copy_files(service, workspace, state, args, files, Some(&license))
}

fn copy_files(
    service: &EngineService,
    workspace: &Path,
    state: &mut Session,
    args: &Value,
    mut files: Vec<(String, PreparedCopy)>,
    source_license: Option<&str>,
) -> Result<Value, EngineError> {
    let ids = strings(args, "ids")?;
    if ids.is_empty() || ids.len() > 4 {
        return Err(EngineError::Protocol("每次选择 1 到 4 个组件。".into()));
    }
    let components = catalog()?;
    let mut selected = Vec::new();
    let mut seen = BTreeSet::new();
    for id in ids {
        if seen.insert(id.to_lowercase()) {
            selected.push(find(&components, &id)?);
        }
    }
    let root = fs::canonicalize(workspace)?;
    let mut destinations = BTreeSet::new();
    for component in &selected {
        for file in &component.files {
            if !destinations.insert(file.path.to_lowercase()) {
                continue;
            }
            let target = resolve_relative(&root, &file.path)?;
            let content = if file.binary {
                let path = service
                    .tools
                    .root
                    .join("adapter-components")
                    .join(&file.name);
                if !path.is_file() {
                    return Err(EngineError::Rejected(format!(
                        "缺少预编译组件 {}，请使用完整发行包；开发环境按 docs/development.md 准备工具。",
                        file.name
                    )));
                }
                PreparedCopy::read(&path, &target)?
            } else {
                PreparedCopy::bytes(source(&file.name)?, &target)?
            };
            files.push((file.path.clone(), content));
        }
        for sources in ATTACHED_SOURCES
            .iter()
            .filter(|sources| sources.component == component.id)
        {
            for (name, content) in sources.files {
                let path = workspace_file(&format!("{}/{name}", sources.directory));
                if destinations.insert(path.to_lowercase()) {
                    let target = resolve_relative(&root, &path)?;
                    files.push((path, PreparedCopy::bytes(*content, &target)?));
                }
            }
        }
    }
    if !args["preparedAsset"].is_null() {
        let (path, bytes) = prepared_asset(&root, text(args, "preparedAsset")?, &selected)?;
        let target = resolve_relative(&root, &path)?;
        files.push((path, PreparedCopy::bytes(bytes, &target)?));
    }
    let mut selection = state.release_files.clone();
    let new_native_pin = if selected.iter().any(|component| component.native_tools) {
        let path = resolve_relative(&root, &super::workspace_file(native_tools::PIN_PATH))?;
        let new_pin = if path.try_exists()? {
            let pin = read_json(&path).map_err(super::file_error)?;
            service.resolve_native_tools(&pin)?;
            None
        } else {
            Some((path, service.create_native_pin()?))
        };
        select_release(
            &mut selection,
            ReleaseFile {
                path: native_tools::PIN_PATH.into(),
                role: "runtime".into(),
                purpose: native_tools::PIN_PURPOSE.into(),
            },
        )?;
        new_pin
    } else {
        None
    };
    for (relative, _) in &files {
        if !relative.starts_with("src/") || relative.ends_with(".cs") {
            continue;
        }
        select_release(
            &mut selection,
            ReleaseFile {
                path: relative.trim_start_matches("src/").into(),
                role: if source_license == Some(relative.as_str())
                    || is_release_source(relative)
                    || relative.ends_with("-LICENSE.txt")
                    || relative.ends_with("/GameL10n.FontBridge.LICENSE")
                    || relative.ends_with("/GameL10n.GdiBridge.LICENSE")
                {
                    "license"
                } else if relative.ends_with(".py") {
                    "runtime"
                } else {
                    "asset"
                }
                .into(),
                purpose: if is_release_source(relative) {
                    "保留启动器对应源码与构建说明。"
                } else {
                    "内置文本、编码、字体或启动组件"
                }
                .into(),
            },
        )?;
    }
    let mut details = Vec::new();
    for (relative, copy) in files {
        if !is_release_source(&relative) {
            details.push(json!({
                "path": relative,
                "reused": matches!(copy, PreparedCopy::Reused(_)),
                "sha256": copy.sha256(),
            }));
        }
        copy.write(&resolve_relative(&root, &relative)?)?;
    }
    if let Some((path, pin)) = new_native_pin {
        write_json(&path, &pin).map_err(super::file_error)?;
    }
    state.release_files = selection;
    let mut result = json!({
        "components":selected.iter().map(|component|describe(component,service)).collect::<Vec<_>>(),
        "files":details
    });
    let selected_ids: Vec<_> = selected
        .iter()
        .map(|component| component.id.as_str())
        .collect();
    let recommendations = recommendations(&components, &selected_ids);
    if !recommendations.is_empty() {
        result["recommendedComponents"] = json!(recommendations);
    }
    Ok(result)
}

/// A template can keep using its base capabilities when optional assets are absent.
pub(super) fn copy_available(
    service: &EngineService,
    workspace: &Path,
    state: &mut Session,
    ids: &[&str],
) -> Result<(), EngineError> {
    if ids.is_empty() {
        return Ok(());
    }
    let catalog = catalog()?;
    let component_directory = service.tools.root.join("adapter-components");
    for id in ids {
        let component = find(&catalog, id)?;
        if component
            .files
            .iter()
            .any(|file| file.binary && !component_directory.join(&file.name).is_file())
        {
            return Ok(());
        }
    }
    copy(service, workspace, state, &json!({"ids":ids}))?;
    Ok(())
}

#[cfg(test)]
#[path = "adaptation_components/tests.rs"]
mod tests;
