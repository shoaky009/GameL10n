//! Reusable adapter component metadata and the component-specific source whitelist.
use super::{ReleaseFile, Session, select_release, strings, text, workspace_file};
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
    io::{Read, Write},
    path::Path,
};

const VERSION: &str = "2.31.0";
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

#[derive(Deserialize, serde::Serialize)]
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
    Ok(serde_json::from_str(include_str!(
        "../prompts/adapter-components.json"
    ))?)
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
                && let Some(sources) = crate::adapter_assets::sources(&component.id)?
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

pub(super) async fn inspect_archive_index(
    service: &EngineService,
    inspection: &crate::adaptation_assets::ArchiveIndexInspection,
    archive: &Path,
    cancellation: &CancellationToken,
) -> Result<Value, EngineError> {
    let directory = tempfile::Builder::new().prefix("archive-index-").tempdir()?;
    for (name, content) in archive_index_sources(inspection)? {
        fs::write(directory.path().join(name), content)?;
    }
    let entry = directory.path().join(inspection.entry);
    let driver = "import pathlib,runpy,sys;sys.path.insert(0,str(pathlib.Path(sys.argv[1]).parent));runpy.run_path(sys.argv[1],run_name='__main__')";
    crate::ToolProcess::new(service.tools.python())
        .with_arguments(crate::python::PYTHON_BASE_ARGS.into_iter().map(OsString::from).chain([
            OsString::from("-c"), OsString::from(driver), entry.into_os_string(),
        ]))
        .with_timeout(super::COMPONENT_PROBE_TIMEOUT)
        .with_maximum_output_bytes(64 * 1024)
        .with_failure_response()
        .execute(&json!({"operation":"inspect_index","input":archive}), cancellation)
        .await
}

fn archive_index_sources(inspection: &crate::adaptation_assets::ArchiveIndexInspection) -> Result<Vec<(String, &'static [u8])>, EngineError> {
    let component = catalog()?.into_iter().find(|component| component.id == inspection.component)
        .ok_or_else(|| EngineError::Protocol("未登记索引检查组件。".into()))?;
    let sources = component.files.into_iter().filter(|file| !file.binary && file.name.ends_with(".py"))
        .map(|file| Ok((file.name.clone(), source(&file.name)?)))
        .collect::<Result<Vec<_>, EngineError>>()?;
    if !sources.iter().any(|(name, _)| name == inspection.entry) {
        return Err(EngineError::Protocol("索引检查入口未登记为组件源码。".into()));
    }
    Ok(sources)
}

pub(super) fn archive_index_version(inspection: &crate::adaptation_assets::ArchiveIndexInspection) -> Result<Value, EngineError> {
    Ok(json!(archive_index_sources(inspection)?.into_iter().map(|(name, bytes)| (name, hash_bytes(bytes))).collect::<BTreeMap<_, _>>()))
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

fn source(name: &str) -> Result<&'static [u8], EngineError> {
    match name {
        "system4_ain.py" => Ok(include_bytes!(
            "../../../adapters/components/system4_ain.py"
        )),
        "system4_fnl.py" => Ok(include_bytes!(
            "../../../adapters/components/system4_fnl.py"
        )),
        "flash_avm1.py" => Ok(include_bytes!("../../../adapters/components/flash_avm1.py")),
        "flash_avm1_adapter.py" => Ok(include_bytes!(
            "../../../adapters/components/flash_avm1_adapter.py"
        )),
        "eagls_script.py" => Ok(include_bytes!(
            "../../../adapters/components/eagls_script.py"
        )),
        "nekosdk_script.py" => Ok(include_bytes!(
            "../../../adapters/components/nekosdk_script.py"
        )),
        "ai5v_mes.py" => Ok(include_bytes!("../../../adapters/components/ai5v_mes.py")),
        "catsystem2_kif.py" => Ok(include_bytes!(
            "../../../adapters/components/catsystem2_kif.py"
        )),
        "yuris_ypf474.py" => Ok(include_bytes!(
            "../../../adapters/components/yuris_ypf474.py"
        )),
        "willplus_wsc.py" => Ok(include_bytes!(
            "../../../adapters/components/willplus_wsc.py"
        )),
        "engine_archive.py" => Ok(include_bytes!(
            "../../../adapters/components/shared/engine_archive.py"
        )),
        "whale_dat.py" => Ok(include_bytes!("../../../adapters/components/whale_dat.py")),
        "whale_script.py" => Ok(include_bytes!(
            "../../../adapters/components/whale_script.py"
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
            "../../../adapters/components/unreal_locres.py"
        )),
        "windows_font_metrics.py" => Ok(include_bytes!(
            "../../../adapters/components/shared/windows_font_metrics.py"
        )),
        "zh-hans-probe.txt" => Ok(include_bytes!(
            "../../../adapters/components/shared/zh-hans-probe.txt"
        )),
        "sfnt.py" => Ok(include_bytes!(
            "../../../adapters/components/shared/sfnt.py"
        )),
        "patch_font.py" => Ok(include_bytes!(
            "../../../adapters/components/shared/patch_font.py"
        )),
        "probe_patch_font.py" => Ok(include_bytes!(
            "../../../adapters/components/shared/probe_patch_font.py"
        )),
        "kaguya_tblstr.py" => Ok(include_bytes!(
            "../../../adapters/components/kaguya_tblstr.py"
        )),
        "kaguya_uf01.py" => Ok(include_bytes!(
            "../../../adapters/components/kaguya_uf01.py"
        )),
        "kaguya_wfl1.py" => Ok(include_bytes!(
            "../../../adapters/components/kaguya_wfl1.py"
        )),
        "kaguya-tblstr.md" => Ok(include_bytes!(
            "../../../docs/adapters/engines/kaguya-tblstr.md"
        )),
        "xp3_adler.py" => Ok(include_bytes!(
            "../../../adapters/components/kirikiri/xp3_adler.py"
        )),
        "xp3_member_index.py" => Ok(include_bytes!(
            "../../../adapters/components/kirikiri/xp3_member_index.py"
        )),
        "xp3_smil.py" => Ok(include_bytes!(
            "../../../adapters/components/kirikiri/xp3_smil.py"
        )),
        "xp3_hnfn.py" => Ok(include_bytes!(
            "../../../adapters/components/kirikiri/xp3_hnfn.py"
        )),
        "xp3_cx.py" => Ok(include_bytes!(
            "../../../adapters/components/kirikiri/xp3_cx.py"
        )),
        "xp3_yuz.py" => Ok(include_bytes!(
            "../../../adapters/components/kirikiri/xp3_yuz.py"
        )),
        "xp3_hxv4_patch.py" => Ok(include_bytes!(
            "../../../adapters/components/kirikiri/xp3_hxv4_patch.py"
        )),
        "xp3_yuz_patch.py" => Ok(include_bytes!(
            "../../../adapters/components/kirikiri/xp3_yuz_patch.py"
        )),
        "xp3_sen_readback.py" => Ok(include_bytes!(
            "../../../adapters/components/kirikiri/xp3_sen_readback.py"
        )),
        "patch_locations.py" => Ok(include_bytes!(
            "../../../adapters/components/shared/patch_locations.py"
        )),
        "validation_units.py" => Ok(include_bytes!(
            "../../../adapters/components/shared/validation_units.py"
        )),
        "member_readback.py" => Ok(include_bytes!(
            "../../../adapters/components/shared/member_readback.py"
        )),
        "xp3_yuz_profile.json" => Ok(include_bytes!(
            "../../../third_party/msg-tool/xp3_yuz_profile.json"
        )),
        "msg-tool-LICENSE.txt" => Ok(include_bytes!(
            "../../../third_party/msg-tool/msg-tool-LICENSE.txt"
        )),
        "sjis_tunnel.py" => Ok(include_bytes!(
            "../../../adapters/components/shared/sjis_tunnel.py"
        )),
        "probe_sjis_glyph_slots.py" => Ok(include_bytes!(
            "../../../adapters/components/shared/probe_sjis_glyph_slots.py"
        )),
        "probe_med_sjis_glyph_slots.py" => Ok(include_bytes!(
            "../../../adapters/components/probe_med_sjis_glyph_slots.py"
        )),
        "med_font_cache.py" => Ok(include_bytes!(
            "../../../adapters/components/med_font_cache.py"
        )),
        "vntextproxy_runtime.py" => Ok(include_bytes!(
            "../../../adapters/components/shared/vntextproxy_runtime.py"
        )),
        "gdiplus_font_bridge.py" => Ok(include_bytes!(
            "../../../adapters/components/shared/gdiplus_font_bridge.py"
        )),
        "GameL10n.FontBridge.LICENSE" => {
            Ok(include_bytes!("../../../tools/GameL10n.FontBridge/LICENSE"))
        }
        "gdi_text_bridge.py" => Ok(include_bytes!(
            "../../../adapters/components/shared/gdi_text_bridge.py"
        )),
        "GameL10n.GdiBridge.LICENSE" => {
            Ok(include_bytes!("../../../tools/GameL10n.GdiBridge/LICENSE"))
        }
        "VNTextProxy-LICENSE.txt" => Ok(include_bytes!(
            "../../../adapters/components/shared/VNTextProxy-LICENSE.txt"
        )),
        "kirikiri_scn_text.py" => Ok(include_bytes!(
            "../../../adapters/components/kirikiri/kirikiri_scn_text.py"
        )),
        "kirikiri_scn_parallel.py" => Ok(include_bytes!(
            "../../../adapters/components/kirikiri/kirikiri_scn_parallel.py"
        )),
        "kirikiri_kag_fields.py" => Ok(include_bytes!(
            "../../../adapters/components/kirikiri/kirikiri_kag_fields.py"
        )),
        "kirikiri_puppet_font.py" => Ok(include_bytes!(
            "../../../adapters/components/kirikiri/kirikiri_puppet_font.py"
        )),
        "kirikiri_addfont.py" => Ok(include_bytes!(
            "../../../adapters/components/kirikiri/kirikiri_addfont.py"
        )),
        "addFont-readme.txt" => Ok(include_bytes!(
            "../../../third_party/krkr2-addfont/addFont-readme.txt"
        )),
        "KiriKiri-LICENSE.txt" => Ok(include_bytes!(
            "../../../third_party/krkr2-addfont/KiriKiri-LICENSE.txt"
        )),
        "glyph_rasterizer.py" => Ok(include_bytes!(
            "../../../adapters/components/shared/glyph_rasterizer.py"
        )),
        "bitmap_renderer.py" => Ok(include_bytes!(
            "../../../adapters/components/shared/bitmap_renderer.py"
        )),
        "kirikiri_tft.py" => Ok(include_bytes!(
            "../../../adapters/components/kirikiri/kirikiri_tft.py"
        )),
        "probe_bitmap_font.py" => Ok(include_bytes!(
            "../../../adapters/components/shared/probe_bitmap_font.py"
        )),
        "bitmap_font_calibration.py" => Ok(include_bytes!(
            "../../../adapters/components/shared/bitmap_font_calibration.py"
        )),
        "gamel10n_host.py" => Ok(include_bytes!(
            "../../../adapters/components/shared/gamel10n_host.py"
        )),
        "qlie_runtime_sample.py" => Ok(include_bytes!(
            "../../../adapters/components/qlie/qlie_runtime_sample.py"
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
        if let Some(sources) = crate::adapter_assets::sources(&component.id)? {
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
        catalog: component.id.clone(),
        files: vec![bundle.asset.clone(), bundle.license.clone()],
    };
    let paths = crate::adapter_assets::resolve(service, &required, cancellation).await?;
    let pins = crate::adapter_assets::sources(&component.id)?.unwrap_or_default();
    let mut files = Vec::new();
    for (name, path) in paths {
        if cancellation.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        let bytes = fs::read(&path)?;
        if pins
            .get(&name)
            .is_none_or(|pin| pin.sha256 != hash_bytes(&bytes))
        {
            return Err(EngineError::Rejected(format!("素材缓存内容已变化：{name}")));
        }
        files.push((format!("src/tools/{name}"), bytes));
    }
    let license = format!("src/tools/{}", bundle.license);
    copy_files(service, workspace, state, args, files, Some(&license))
}

fn copy_files(
    service: &EngineService,
    workspace: &Path,
    state: &mut Session,
    args: &Value,
    mut files: Vec<(String, Vec<u8>)>,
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
    let mut destinations = BTreeSet::new();
    for component in &selected {
        for file in &component.files {
            if !destinations.insert(file.path.to_lowercase()) {
                continue;
            }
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
                fs::read(path)?
            } else {
                source(&file.name)?.to_vec()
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
                    files.push((path, content.to_vec()));
                }
            }
        }
    }
    let root = fs::canonicalize(workspace)?;
    if !args["preparedAsset"].is_null() {
        files.push(prepared_asset(
            &root,
            text(args, "preparedAsset")?,
            &selected,
        )?);
    }
    let mut reused = BTreeSet::new();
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
    for (relative, content) in &files {
        let path = resolve_relative(&root, relative)?;
        if path.is_dir() {
            return Err(EngineError::Rejected(format!(
                "组件目标已是目录：{relative}"
            )));
        }
        let mut parent = path.parent();
        while let Some(directory) = parent.filter(|directory| directory.starts_with(&root)) {
            if directory.is_file() {
                return Err(EngineError::Rejected(format!(
                    "组件目录被文件占用：{relative}"
                )));
            }
            parent = directory.parent();
        }
        if path.is_file() {
            if fs::read(&path)? != *content {
                return Err(EngineError::Rejected(format!(
                    "组件文件已有不同内容，本次未写入文件：{relative}。请先检查已有实现，保留必要修改。"
                )));
            }
            reused.insert(relative.clone());
        }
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
    for (relative, content) in &files {
        if reused.contains(relative) {
            continue;
        }
        let path = resolve_relative(&root, relative)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?
            .write_all(content)?;
    }
    if let Some((path, pin)) = new_native_pin {
        write_json(&path, &pin).map_err(super::file_error)?;
    }
    state.release_files = selection;
    let mut result = json!({
        "components":selected.iter().map(|component|describe(component,service)).collect::<Vec<_>>(),
        "files":files.iter().filter(|(relative,_)| !is_release_source(relative))
            .map(|(relative,content)|json!({"path":relative,"reused":reused.contains(relative),"sha256":hash_bytes(content)}))
            .collect::<Vec<_>>()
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
mod tests {
    use super::*;
    use crate::ToolPaths;

    fn service(root: &Path) -> EngineService {
        EngineService::new(root, ToolPaths::new(root.join("tools")))
    }

    fn registered_partial_writer() -> (String, ComponentFile) {
        catalog()
            .unwrap()
            .into_iter()
            .find_map(|component| {
                let writer = component
                    .files
                    .into_iter()
                    .find(|file| file.partial_build_call.is_some())?;
                Some((component.id, writer))
            })
            .expect("registered partial writer")
    }

    #[test]
    fn slow_failed_extraction_offers_validation_units_once_for_an_unwired_adapter() {
        let mut state = Session::default();
        for (elapsed, units, passed, accepts_context, expected) in [
            (9_999, 20, false, false, false),
            (10_000, 0, false, false, false),
            (10_000, 20, true, false, false),
            (10_000, 20, false, true, false),
            (10_000, 20, false, false, true),
            (10_000, 20, false, false, false),
        ] {
            let verification = crate::VerificationResult {
                passed,
                units,
                accepts_validation_context: accepts_context,
                stage_timings_ms: BTreeMap::from([("initial-extraction".into(), elapsed)]),
                ..Default::default()
            };
            let mut result = json!({});
            offer_validation_units(&mut state, &verification, &mut result);
            assert_eq!(
                result["validationUnitsOpportunity"]["component"].as_str(),
                expected.then_some("validation-units")
            );
        }
    }

    #[test]
    fn performance_advice_uses_observed_stages_and_registered_companion_paths_once() {
        let component_id = "kirikiri-scn-parallel";
        let companion_name = "kirikiri_scn_text.py";
        let companion_path = format!("tools/{companion_name}");
        let companion_hash = hash_bytes(source(companion_name).unwrap());
        let companion = BTreeMap::from([(companion_path.clone(), companion_hash)]);
        let custom = BTreeMap::from([(companion_path, "custom".into())]);
        let mut installed = companion.clone();
        installed.insert("tools/kirikiri_scn_parallel.py".into(), "custom".into());
        let mut state = Session::default();
        let mut verification = crate::VerificationResult {
            stage_timings_ms: BTreeMap::from([
                ("initial-extraction".into(), SLOW_STAGE_MS - 1),
                ("resource-preparation".into(), SLOW_STAGE_MS * 100),
            ]),
            ..Default::default()
        };
        let mut result = json!({});
        verification.issues.push(crate::VerificationIssue::new(
            crate::VerificationIssueCode::AdapterOperation,
            "initial-extraction",
        ));
        offer_performance_components(&mut state, &companion, &verification, &mut result);
        assert_eq!(result, json!({}));

        verification
            .stage_timings_ms
            .insert("initial-extraction".into(), SLOW_STAGE_MS);
        verification.passed = true;
        offer_performance_components(&mut state, &companion, &verification, &mut result);
        assert_eq!(result, json!({}));

        verification.passed = false;
        verification.issues[0].stage = "resource-preparation".into();
        for files in [&BTreeMap::new(), &installed] {
            offer_performance_components(&mut state, files, &verification, &mut result);
            assert_eq!(result, json!({}));
        }
        offer_performance_components(&mut state, &custom, &verification, &mut result);
        let advice = &result["performanceOpportunities"][0];
        assert_eq!(advice["id"], component_id);
        assert_eq!(advice["stage"], "initial-extraction");
        assert_eq!(advice["elapsedMs"], SLOW_STAGE_MS);
        assert_eq!(advice["timedOut"], false);
        assert_eq!(advice["inspectCall"]["arguments"]["id"], component_id);
        assert_eq!(
            advice["copyCall"]["arguments"]["ids"],
            json!([component_id])
        );

        let mut result = json!({});
        offer_performance_components(&mut state, &companion, &verification, &mut result);
        assert_eq!(result, json!({}));

        let mut state = Session::default();
        verification.issues.push(crate::VerificationIssue::new(
            crate::VerificationIssueCode::Timeout,
            "full-translation-build",
        ));
        offer_performance_components(&mut state, &companion, &verification, &mut result);
        let advice = &result["performanceOpportunities"][0];
        assert_eq!(advice["stage"], "full-translation-build");
        assert_eq!(advice["timedOut"], true);
    }

    #[test]
    fn partial_build_offer_requires_observed_cost_and_a_matching_registered_writer() {
        let mut probe: crate::protocol::ProbeResult = serde_json::from_value(json!({
            "engineId":"fixture", "adapterId":"fixture", "adapterVersion":"1",
            "description":"fixture", "requiredFiles":["volume"]
        }))
        .unwrap();
        let mut verification = crate::VerificationResult {
            units: 100,
            stage_timings_ms: BTreeMap::from([
                ("initial-extraction".into(), 10_000),
                ("partial-translation-build".into(), 10_000),
            ]),
            ..Default::default()
        };
        let (id, writer) = registered_partial_writer();
        let path = writer.path.strip_prefix("src/").unwrap().to_owned();
        let mut files = BTreeMap::from([(path.clone(), "custom".into())]);
        assert!(partial_build_opportunity(&files, "fixture", &probe, &verification).is_none());
        let scene_reader = BTreeMap::from([(
            "tools/kirikiri_scn_text.py".into(),
            hash_bytes(source("kirikiri_scn_text.py").unwrap()),
        )]);
        assert!(
            partial_build_opportunity(&scene_reader, "fixture", &probe, &verification).is_none()
        );
        assert_eq!(
            partial_build_opportunity(&scene_reader, "kirikiri-hxv4-scn", &probe, &verification)
                .unwrap()["component"],
            "xp3-hxv4-scn"
        );
        files.insert(path, hash_bytes(source(&writer.name).unwrap()));
        assert_eq!(
            partial_build_opportunity(&files, "fixture", &probe, &verification).unwrap()["component"],
            id
        );
        probe.build_hints.insert(
            crate::protocol::PATCH_LOCATIONS_VERSION_HINT.into(),
            json!(1),
        );
        assert!(partial_build_opportunity(&files, "fixture", &probe, &verification).is_none());
        probe.build_hints.clear();
        for phase in ["initial-extraction", "partial-translation-build"] {
            verification.stage_timings_ms.insert(phase.into(), 9_999);
            assert!(partial_build_opportunity(&files, "fixture", &probe, &verification).is_none());
            verification.stage_timings_ms.insert(phase.into(), 10_000);
        }
        verification.units = 1;
        assert!(partial_build_opportunity(&files, "fixture", &probe, &verification).is_none());
    }

    #[tokio::test]
    async fn cached_full_verification_offers_a_registered_writer_once() {
        let root = tempfile::tempdir().unwrap();
        let (service, request, workspace, mut state) =
            crate::adaptation::tests::fixture(root.path());
        if !service.tools.python().is_file() {
            return;
        }
        let (id, _) = registered_partial_writer();
        copy(&service, &workspace, &mut state, &json!({"ids":[id]})).unwrap();
        let args =
            json!({"kind":"engine","key":"fixture","name":"Fixture","resourcePatterns":["*.json"]});
        let token = CancellationToken::new();
        let first = service
            .test_adapter(&request, &workspace, &mut state, &args, &token, None)
            .await
            .unwrap();
        assert_eq!(first["passed"], true, "{first}");
        state.extra.remove("partialBuildAdviceShown");
        let cache = state
            .extra
            .get_mut(crate::adaptation::VERIFICATION_CACHE_KEY)
            .unwrap();
        let timings = &mut cache["verification"]["stageTimingsMs"];
        timings["initial-extraction"] = json!(20_000);
        timings["partial-translation-build"] = json!(15_000);
        for expected in [Some(id.as_str()), None] {
            let result = service
                .test_adapter(&request, &workspace, &mut state, &args, &token, None)
                .await
                .unwrap();
            assert_eq!(result["reused"], true, "{result}");
            assert_eq!(result["passed"], true);
            assert_eq!(
                result["partialBuildOpportunity"]["component"].as_str(),
                expected
            );
        }
    }

    #[test]
    fn component_catalog_returns_unique_ids_and_preserves_search_fields() {
        let root = tempfile::tempdir().expect("fixture");
        let service = service(root.path());
        let components = list("").expect("catalog");
        let mut ids = BTreeSet::new();
        assert!(components.iter().all(|component| {
            component.as_object().expect("metadata").len() == 4
                && component["version"] == VERSION
                && component["id"]
                    .as_str()
                    .is_some_and(|id| !id.is_empty() && ids.insert(id))
                && component["name"]
                    .as_str()
                    .is_some_and(|name| !name.is_empty())
                && component["scope"]
                    .as_str()
                    .is_some_and(|scope| !scope.is_empty())
        }));
        assert_eq!(
            list("ARCUSMAXIMUS").expect("origin search")[0]["id"],
            "sjis-tunnel"
        );
        assert!(
            list("mappingInput")
                .expect("API is not a list search field")
                .is_empty()
        );
        let result = inspect(
            &service,
            &json!({"id":"XP3-ADLER"}),
            &CancellationToken::new(),
        )
        .expect("description");
        assert_eq!(result["id"], "xp3-adler");
        assert_eq!(result["name"], "XP3 Adler 派生过滤器检测");
        assert!(
            result["api"]
                .as_str()
                .expect("API")
                .contains("member_offset=...")
        );
        assert!(
            result["example"]
                .as_str()
                .expect("example")
                .starts_with("copy_adapter_components(ids=[\"xp3-adler\"])\n")
        );
        assert_eq!(
            result["files"],
            json!([{"path":"src/tools/xp3_adler.py","binary":false,"available":true}])
        );
        assert_eq!(result["usage"], USAGE);
        let related = related(Some("kirikiri")).expect("related components");
        assert_eq!(
            related
                .iter()
                .map(|item| item["id"].as_str().expect("id"))
                .collect::<Vec<_>>(),
            [
                "windows-font-metrics",
                "sfnt-patch-font",
                "xp3-adler",
                "xp3-member-index",
                "xp3-smil",
                "xp3-hnfn",
                "xp3-cx",
                "xp3-yuz-cx",
                "xp3-sen-readback",
                "xp3-hxv4-scn",
                "kirikiri-scn-text",
                "kirikiri-scn-parallel",
                "kirikiri-kag-fields",
                "kirikiri-puppet-dialogue-font",
                "kirikiri-addfont",
                "kirikiri-tft",
                "bitmap-font",
            ]
        );
        assert_eq!(
            related[2]["inspectCall"],
            json!({"tool":"inspect_adapter_component","arguments":{"id":"xp3-adler"}})
        );
    }

    #[test]
    fn addfont_registration_copies_offline_runtime_with_upstream_notices() {
        let root = tempfile::tempdir().unwrap();
        let service = service(root.path());
        let query = json!({"id":"kirikiri-addfont"});
        for term in ["addFont", "TVPGetPlacedPath"] {
            assert!(
                list(term)
                    .unwrap()
                    .iter()
                    .any(|item| item["id"] == query["id"])
            );
        }
        let source_dir =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../third_party/krkr2-addfont");
        let binaries = service.tools.root.join("adapter-components");
        fs::create_dir_all(&binaries).unwrap();
        fs::copy(source_dir.join("addFont.dll"), binaries.join("addFont.dll")).unwrap();
        let details = inspect(&service, &query, &CancellationToken::new()).unwrap();
        assert!(
            details["api"]
                .as_str()
                .unwrap()
                .contains("register_expression")
        );
        let workspace = tempfile::tempdir().unwrap();
        let mut state = Session::default();
        copy(
            &service,
            workspace.path(),
            &mut state,
            &json!({"ids":["kirikiri-addfont"]}),
        )
        .unwrap();
        for name in ["addFont.dll", "addFont-readme.txt", "KiriKiri-LICENSE.txt"] {
            let path = format!("src/tools/{name}");
            let content = fs::read(workspace.path().join(&path)).unwrap();
            assert_eq!(content, fs::read(source_dir.join(name)).unwrap());
            assert!(matches_shipped_dependency(&service, &path, &hash_bytes(&content)).unwrap());
        }
        assert!(
            state
                .release_files
                .iter()
                .any(|file| file.path == "tools/KiriKiri-LICENSE.txt" && file.role == "license")
        );
    }

    #[test]
    fn inspect_suggests_the_full_component_id_for_a_short_name() {
        let root = tempfile::tempdir().expect("fixture");
        let service = service(root.path());
        let cancellation = CancellationToken::new();
        let error = inspect(&service, &json!({"id":"vntextproxy"}), &cancellation)
            .expect_err("short name requires a full ID");
        assert!(error.to_string().contains("vntextproxy-runtime"));
        let description = inspect(
            &service,
            &json!({"id":"vntextproxy-runtime"}),
            &cancellation,
        )
        .expect("suggested component");
        assert_eq!(description["id"], "vntextproxy-runtime");
    }

    #[test]
    fn scn_reader_recommends_parallel_processing_before_build() {
        let root = tempfile::tempdir().unwrap();
        let service = service(root.path());
        let reader = "kirikiri-scn-text";
        let inspected =
            inspect(&service, &json!({"id": reader}), &CancellationToken::new()).unwrap();
        let mut state = Session::default();
        let copied = copy(&service, root.path(), &mut state, &json!({"ids":[reader]})).unwrap();
        let advice = &inspected["recommendedComponents"];
        assert_eq!(copied["recommendedComponents"], *advice);
        let call = &advice[0]["copyCall"];
        assert_eq!(call["tool"], "copy_adapter_components");
        let parallel = copy(&service, root.path(), &mut state, &call["arguments"]).unwrap();
        assert_eq!(parallel["components"][0]["id"], "kirikiri-scn-parallel");
        let pair = copy(
            &service,
            root.path(),
            &mut state,
            &json!({"ids":[reader, "kirikiri-scn-parallel"]}),
        )
        .unwrap();
        assert!(pair.get("recommendedComponents").is_none());
        assert!(!root.path().join("src/tools/xp3_sen_readback.py").exists());
    }

    #[test]
    fn copy_reports_ambiguous_ids_before_writing_any_components() {
        let root = tempfile::tempdir().expect("workspace");
        let mut state = Session::default();
        let error = copy(
            &service(root.path()),
            root.path(),
            &mut state,
            &json!({"ids":["eagls-script","XP3"]}),
        )
        .expect_err("ambiguous component");
        let message = error.to_string();
        assert!(message.contains("xp3-adler") && message.contains("xp3-smil"));
        assert!(!root.path().join("src").exists());
        assert!(state.release_files.is_empty());
    }

    #[test]
    fn locres_probe_call_uses_the_same_component_copied_for_release() {
        let root = tempfile::tempdir().unwrap();
        let service = service(root.path());
        let mut state = Session::default();
        let copied = copy(
            &service,
            root.path(),
            &mut state,
            &json!({"ids":["unreal-locres"]}),
        )
        .unwrap();
        let entry = copied["components"][0]["probeCall"]["arguments"]["script"]
            .as_str()
            .unwrap();
        assert_eq!(
            fs::read(root.path().join(entry)).unwrap(),
            include_bytes!("../../../adapters/components/unreal_locres.py")
        );
        assert_eq!(state.release_files[0].path, "tools/unreal_locres.py");
    }

    #[test]
    fn unity_components_copy_the_serialized_reader_and_licensed_bundle_reader() {
        let root = tempfile::tempdir().expect("fixture");
        let service = service(root.path());
        assert!(
            list("Unity")
                .expect("search")
                .iter()
                .any(|item| item["id"] == "unity-serialized-file")
        );
        assert!(
            related(Some("unity"))
                .expect("related")
                .iter()
                .any(|item| item["id"] == "unity-serialized-file")
        );
        let workspace = root.path().join("workspace");
        fs::create_dir_all(&workspace).expect("workspace");
        let mut state = Session::default();
        let copied = copy(
            &service,
            &workspace,
            &mut state,
            &json!({"ids":["unity-serialized-file","unityfs-bundle"]}),
        )
        .expect("copy");
        let path = "src/tools/unity_serialized_file.py";
        let content = fs::read(workspace.join(path)).expect("copied component");
        assert_eq!(
            content,
            include_bytes!("../../../adapters/unity/serialized_file.py")
        );
        assert!(
            matches_shipped_dependency(&service, path, &hash_bytes(&content))
                .expect("fixed dependency")
        );
        assert_eq!(
            state.release_files[0].path,
            "tools/unity_serialized_file.py"
        );
        let entry = copied["components"][1]["probeCall"]["arguments"]["script"]
            .as_str()
            .unwrap();
        assert!(workspace.join(entry).is_file());
        assert!(workspace.join("src/tools/unityfs.py").is_file());
        assert!(
            state
                .release_files
                .iter()
                .any(|file| file.role == "license" && file.path == "tools/unityfs-LICENSE.txt")
        );
    }

    #[test]
    fn component_source_reads_require_the_selected_components_exact_nonbinary_path() {
        let root = tempfile::tempdir().expect("fixture");
        let service = service(root.path());
        let cancellation = CancellationToken::new();
        for args in [
            json!({"id":"xp3-adler","path":"src/tools/sjis_tunnel.py"}),
            json!({"id":"xp3-adler","path":"xp3_adler.py"}),
            json!({"id":"xp3-adler","path":"src/tools/XP3_ADLER.py"}),
            json!({"id":"xp3-adler","path":"src/tools/../tools/xp3_adler.py"}),
            json!({"id":"qlie-japanese-font-launcher","path":"src/tools/QlieLauncher.exe"}),
            json!({"path":"src/tools/xp3_adler.py"}),
            json!({"id":"missing","path":"src/tools/xp3_adler.py"}),
        ] {
            assert!(
                inspect(&service, &args, &cancellation).is_err(),
                "accepted invalid source request: {args}"
            );
        }
        let result = inspect(
            &service,
            &json!({"id":"xp3-adler","path":"src\\tools\\xp3_adler.py","length":90}),
            &cancellation,
        )
        .expect("source read");
        assert_eq!(result["path"], "src/tools/xp3_adler.py");
        assert_eq!(result["nextOffset"], 90);
        assert_eq!(
            result["content"],
            String::from_utf8_lossy(source("xp3_adler.py").expect("embedded source"))
                .chars()
                .take(90)
                .collect::<String>()
        );
        cancellation.cancel();
        assert!(matches!(
            inspect(&service, &json!({"id":"xp3-adler"}), &cancellation),
            Err(EngineError::Cancelled)
        ));
    }

    #[test]
    fn component_source_paging_counts_utf16_units_and_clamps_at_end() {
        let result = page("id", "path", "a😀b中", &json!({"offset":1,"length":2})).expect("page");
        assert_eq!(
            result,
            json!({"id":"id","version":VERSION,"path":"path","offset":1,"nextOffset":3,"totalLength":5,"more":true,"content":"😀"})
        );
        let result =
            page("id", "path", "a😀b中", &json!({"offset":200,"length":1})).expect("clamped page");
        assert_eq!(
            result,
            json!({"id":"id","version":VERSION,"path":"path","offset":5,"nextOffset":5,"totalLength":5,"more":false,"content":""})
        );
        assert_eq!(
            page("id", "path", &"a".repeat(13000), &json!({})).expect("default page")["nextOffset"],
            12000
        );
        for args in [
            json!({"offset":-1}),
            json!({"offset":2147483648_i64}),
            json!({"offset":1.5}),
            json!({"length":0}),
            json!({"length":24001}),
            json!({"length":"2"}),
        ] {
            assert!(
                page("id", "path", "sample", &args).is_err(),
                "invalid page: {args}"
            );
        }
        assert!(page("id", "path", "sample", &json!({"length":24000})).is_ok());
    }

    #[test]
    fn component_copy_preflights_the_whole_selection_and_returns_hashes_for_reused_files() {
        let root = tempfile::tempdir().expect("fixture");
        let service = service(root.path());
        let workspace = root.path().join("workspace");
        fs::create_dir_all(workspace.join("src/tools")).expect("workspace");
        let target = workspace.join("src/tools/xp3_adler.py");
        fs::write(&target, "local edits").expect("local source");
        let mut state = Session::default();
        assert!(
            copy(
                &service,
                &workspace,
                &mut state,
                &json!({"ids":["windows-font-metrics","xp3-adler"]})
            )
            .is_err()
        );
        assert!(!workspace.join("work/windows_font_metrics.py").exists());
        assert!(state.release_files.is_empty());
        fs::write(&target, source("xp3_adler.py").expect("source")).expect("matching source");
        let result = copy(
            &service,
            &workspace,
            &mut state,
            &json!({"ids":["windows-font-metrics","xp3-adler","XP3-ADLER"]}),
        )
        .expect("copy");
        assert_eq!(
            result["components"].as_array().expect("components").len(),
            2
        );
        assert_eq!(result["files"][0]["reused"], false);
        assert_eq!(
            result["files"]
                .as_array()
                .unwrap()
                .iter()
                .find(|file| file["path"] == "src/tools/xp3_adler.py")
                .unwrap()
                .clone(),
            json!({"path":"src/tools/xp3_adler.py","reused":true,"sha256":hash_bytes(source("xp3_adler.py").expect("source"))})
        );
        let files: BTreeSet<_> = state
            .release_files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        assert_eq!(
            files,
            BTreeSet::from(["tools/glyph_rasterizer.py", "tools/xp3_adler.py"])
        );
    }

    #[test]
    fn patch_font_copies_the_probe_and_only_registers_build_dependencies_for_release() {
        let root = tempfile::tempdir().unwrap();
        let service = service(root.path());
        let description = inspect(
            &service,
            &json!({"id":"sfnt-patch-font"}),
            &CancellationToken::new(),
        )
        .unwrap();
        assert!(description["sources"]["NotoSerifSC-OFL.txt"]["sha256"].is_string());
        for bundle in description["sourceBundles"].as_object().unwrap().values() {
            for key in ["asset", "license"] {
                let name = bundle[key].as_str().unwrap();
                let path = format!("src/tools/{name}");
                let hash = description["sources"][name]["sha256"].as_str().unwrap();
                assert!(matches_shipped_dependency(&service, &path, hash).unwrap());
                assert!(!matches_shipped_dependency(&service, &path, "different").unwrap());
            }
        }
        let mut state = Session::default();
        copy(
            &service,
            root.path(),
            &mut state,
            &json!({"ids":["sfnt-patch-font","windows-font-metrics"]}),
        )
        .unwrap();
        let probe = description["probeCall"]["arguments"]["script"]
            .as_str()
            .unwrap();
        assert!(root.path().join(probe).is_file());
        assert!(root.path().join("work/windows_font_metrics.py").is_file());
        let files: BTreeSet<_> = state
            .release_files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        assert_eq!(
            files,
            BTreeSet::from([
                "tools/glyph_rasterizer.py",
                "tools/patch_font.py",
                "tools/sfnt.py",
                "tools/zh-hans-probe.txt"
            ])
        );
    }

    #[test]
    fn bitmap_font_is_searchable_and_shares_its_build_renderer_with_tft() {
        for query in [
            "bitmap-font",
            "位图字形",
            "位图字体",
            "图集",
            "raster",
            "font atlas",
        ] {
            let matches = list(query).unwrap();
            assert!(matches.iter().any(|entry| entry["id"] == "bitmap-font"));
        }
        let workspace = tempfile::tempdir().unwrap();
        let service = service(workspace.path());
        let mut state = Session::default();
        let bitmap_args = json!({"ids":["bitmap-font"]});
        let result = copy(&service, workspace.path(), &mut state, &bitmap_args).unwrap();
        let probe = result["components"][0]["probeCall"]["arguments"]["script"]
            .as_str()
            .unwrap();
        assert!(workspace.path().join(probe).is_file());
        assert!(!workspace.path().join("src/tools/kirikiri_tft.py").exists());
        let tft_args = json!({"ids":["kirikiri-tft"]});
        let tft = copy(&service, workspace.path(), &mut state, &tft_args).unwrap();
        assert_eq!(tft["files"][0]["reused"], true);
        let paths: BTreeSet<_> = state
            .release_files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        assert_eq!(
            paths,
            BTreeSet::from(["tools/bitmap_renderer.py", "tools/glyph_rasterizer.py", "tools/kirikiri_tft.py"])
        );
    }

    #[test]
    fn native_component_copy_registers_the_runtime_pin() {
        let root = tempfile::tempdir().unwrap();
        let service = service(root.path());
        let workspace = root.path().join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        let mut state = Session::default();
        let args = json!({"ids":["cp932-glyph-map"]});
        assert!(matches!(
            copy(&service, &workspace, &mut state, &args),
            Err(EngineError::ToolMissing(_))
        ));
        assert!(!workspace.join("src").exists());
        assert!(state.release_files.is_empty());

        let executable = service.tools.vntextpatch();
        let runtime = executable.parent().unwrap();
        fs::create_dir_all(runtime).unwrap();
        fs::write(&executable, b"native host").unwrap();
        fs::write(
            runtime.join(crate::native_tools::CAPSTONE_LIBRARY),
            b"native companion",
        )
        .unwrap();
        copy(&service, &workspace, &mut state, &args).unwrap();
        let pin = read_json(&workspace.join(super::super::workspace_file(native_tools::PIN_PATH)))
            .unwrap();
        assert_eq!(service.resolve_native_tools(&pin).unwrap(), executable);
        assert!(
            state
                .release_files
                .iter()
                .any(|file| { file.path == native_tools::PIN_PATH && file.role == "runtime" })
        );
    }

    #[test]
    fn proxy_runtime_component_is_inspectable_and_copies_helper_with_required_licenses() {
        let root = tempfile::tempdir().expect("fixture");
        let service = service(root.path());
        let cancellation = CancellationToken::new();
        let args = json!({"id":"vntextproxy-runtime","path":"src/tools/vntextproxy_runtime.py"});
        let inspected = inspect(&service, &args, &cancellation).expect("helper source");
        assert!(
            inspected["content"]
                .as_str()
                .expect("content")
                .contains("ARCHIVE_SHA256")
        );
        assert!(
            related(Some("yuris"))
                .expect("related")
                .iter()
                .any(|item| item["id"] == "vntextproxy-runtime")
        );
        assert!(
            related(Some("yuris"))
                .expect("related")
                .iter()
                .any(|item| item["id"] == "sjis-tunnel")
        );
        assert!(
            related(Some("system4"))
                .expect("related")
                .iter()
                .any(|item| item["id"] == "system4-fnl-glyph")
        );
        assert!(
            related(Some("system4"))
                .expect("related")
                .iter()
                .any(|item| item["id"] == "cp932-glyph-map")
        );
        let workspace = root.path().join("workspace");
        fs::create_dir_all(&workspace).expect("workspace");
        let mut state = Session::default();
        let copied = copy(
            &service,
            &workspace,
            &mut state,
            &json!({"ids":["vntextproxy-runtime"],"preparedAsset":null}),
        )
        .expect("copy");
        let probe = copied["components"][0]["probeCall"]["arguments"]["script"]
            .as_str()
            .unwrap();
        assert_eq!(
            fs::read(workspace.join(probe)).unwrap(),
            include_bytes!("../../../adapters/components/shared/windows_font_metrics.py")
        );
        assert!(workspace.join("src/tools/vntextproxy_runtime.py").is_file());
        let notice = fs::read_to_string(workspace.join("src/tools/VNTextProxy-LICENSE.txt"))
            .expect("licenses");
        assert!(notice.contains("Copyright (c) 2021 arcusmaximus"));
        assert!(notice.contains("Copyright (c) Microsoft Corporation"));
        assert!(
            state
                .release_files
                .iter()
                .any(|file| file.path == "tools/VNTextProxy-LICENSE.txt" && file.role == "license")
        );
        assert!(
            state
                .release_files
                .iter()
                .all(|file| !file.path.ends_with(".dll"))
        );
    }

    #[test]
    fn untrusted_prepared_assets_cannot_change_the_release_selection() {
        let root = tempfile::tempdir().unwrap();
        let service = service(root.path());
        fs::create_dir(root.path().join("work")).unwrap();
        fs::write(root.path().join("work/winmm.dll"), vec![0; 110_592]).unwrap();
        fs::write(root.path().join("work/unlisted.dll"), b"unlisted").unwrap();
        let mut state = Session::default();
        for (id, path) in [
            ("vntextproxy-runtime", "work/winmm.dll"),
            ("vntextproxy-runtime", "work/unlisted.dll"),
            ("vntextproxy-runtime", "work/../src/tools/winmm.dll"),
            ("vntextproxy-runtime", "src/tools/winmm.dll"),
            ("sjis-tunnel", "work/winmm.dll"),
        ] {
            let args = json!({"ids":[id],"preparedAsset":path});
            assert!(copy(&service, root.path(), &mut state, &args).is_err());
        }
        assert!(state.release_files.is_empty());
        assert!(!root.path().join("src").exists());
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "Requires the official v0.0.41 ZIP at GAMEL10N_VNTEXTPROXY_ARCHIVE and the development runtime"]
    async fn isolated_proxy_preparation_registers_the_pinned_dll_and_license() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path();
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let service =
            EngineService::new(repo, ToolPaths::development()).with_execution_isolation(true);
        let mut state = Session::default();
        let mut args = json!({"ids":["vntextproxy-runtime"]});
        copy(&service, workspace, &mut state, &args).unwrap();
        fs::create_dir_all(workspace.join("work")).unwrap();
        fs::copy(
            std::env::var_os("GAMEL10N_VNTEXTPROXY_ARCHIVE").unwrap(),
            workspace.join("work/official.zip"),
        )
        .unwrap();
        for (output, allowed) in [("src/tools/proxy", false), ("work/proxy", true)] {
            let input = json!({"operation":"prepare","archive":"work/official.zip","proxy":"winmm.dll","output":output});
            let request = json!({"operation":"run","workspace":workspace,"script":"src/tools/vntextproxy_runtime.py","stdin":input.to_string()});
            let result = service
                .helper(&request, &CancellationToken::new())
                .await
                .unwrap();
            assert_eq!(result["success"], allowed, "{result}");
        }
        assert!(!workspace.join("src/tools/proxy").exists());
        args["preparedAsset"] = json!("work/proxy/winmm.dll");
        for reused in [false, true] {
            let result = copy(&service, workspace, &mut state, &args).unwrap();
            let file = result["files"]
                .as_array()
                .unwrap()
                .iter()
                .find(|f| f["path"] == "src/tools/winmm.dll")
                .unwrap();
            assert_eq!(file["reused"], reused);
        }
        let published = fs::read(workspace.join("src/tools/winmm.dll")).unwrap();
        assert!(
            matches_shipped_dependency(&service, "src/tools/winmm.dll", &hash_bytes(&published))
                .unwrap()
        );
        for path in ["tools/winmm.dll", "tools/VNTextProxy-LICENSE.txt"] {
            assert_eq!(
                state
                    .release_files
                    .iter()
                    .filter(|entry| entry.path == path)
                    .count(),
                1
            );
        }
    }

    #[test]
    fn launcher_metadata_and_copy_preserve_the_native_binary_and_its_source_provenance() {
        let root = tempfile::tempdir().expect("fixture");
        let service = service(root.path());
        let args = json!({"id":"qlie-japanese-font-launcher"});
        let description = inspect(&service, &args, &CancellationToken::new()).expect("description");
        assert_eq!(
            description["files"],
            json!([{"path":"src/tools/QlieLauncher.exe","binary":true,"available":false}])
        );
        assert!(
            description["scope"]
                .as_str()
                .expect("scope")
                .contains("x64 Rust")
        );
        let workspace = root.path().join("workspace");
        fs::create_dir_all(&workspace).expect("workspace");
        let mut state = Session::default();
        assert!(
            copy(
                &service,
                &workspace,
                &mut state,
                &json!({"ids":["qlie-japanese-font-launcher"]})
            )
            .is_err()
        );
        assert!(!workspace.join("src").exists());
        fs::create_dir_all(service.tools.root.join("adapter-components")).expect("tools");
        fs::write(
            service
                .tools
                .root
                .join("adapter-components/QlieLauncher.exe"),
            b"native launcher fixture",
        )
        .expect("binary");
        let result = copy(
            &service,
            &workspace,
            &mut state,
            &json!({"ids":["qlie-japanese-font-launcher"]}),
        )
        .expect("copy");
        assert_eq!(result["components"][0]["files"][0]["available"], true);
        assert_eq!(result["files"].as_array().unwrap().len(), 1);
        assert_eq!(result["files"][0]["path"], "src/tools/QlieLauncher.exe");
        assert_eq!(
            result["components"][0]["probeCall"]["arguments"]["arguments"],
            json!(["--self-test"])
        );
        assert!(
            workspace
                .join("src/tools/launcher-source/Cargo.toml")
                .is_file()
        );
        assert!(
            workspace
                .join("src/tools/launcher-source/src/windows.rs")
                .is_file()
        );
        assert!(
            state
                .release_files
                .iter()
                .any(|file| file.path == "tools/QlieLauncher.exe" && file.role == "asset")
        );
        assert_eq!(
            state
                .release_files
                .iter()
                .filter(|file| file.role == "license")
                .count(),
            8
        );
        let mut selection: Vec<ReleaseFile> = state
            .release_files
            .iter()
            .filter(|file| file.role == "asset")
            .cloned()
            .collect();
        retain_release_sources(&state.release_files, &mut selection).unwrap();
        assert_eq!(selection.len(), state.release_files.len());
        let source = inspect(
            &service,
            &json!({"id":"qlie-japanese-font-launcher","path":"src/tools/launcher-source/src/config.rs","length":80}),
            &CancellationToken::new(),
        )
        .expect("targeted source inspection");
        assert_eq!(source["nextOffset"], 80);
        assert_eq!(source["more"], true);
        assert!(
            !state
                .release_files
                .iter()
                .any(|file| file.path.ends_with(".cs"))
        );
    }

    #[test]
    fn declared_sample_paths_match_names_or_extensions_before_checking_magic() {
        let discovery: SampleDiscovery = serde_json::from_value(json!({
            "fileNames":["STORY"],
            "extensions":["storydata"],
            "magicHex":"55463031",
        })).unwrap();
        assert!(discovery.wants_file("story", ""));
        assert!(discovery.wants_file("part.StoryData", "StoryData"));
        assert!(discovery.matches("nested/STORY", b"UF01payload"));
        assert!(discovery.matches("nested/part.StoryData", b"UF01payload"));
        assert!(!discovery.matches("nested/part.StoryData", b"other"));
        assert!(!discovery.matches("nested/other", b"UF01payload"));
    }

    #[test]
    fn component_catalog_references_bundled_sources() {
        let components = catalog().expect("valid adapter-components.json");
        for component in &components {
            for file in &component.files {
                if !file.binary {
                    source(&file.name).unwrap_or_else(|err| {
                        panic!(
                            "component {} references unbundled file {}: {err}",
                            component.id, file.name
                        )
                    });
                }
            }
            if let Some(sample) = &component.sample_check {
                let sample_bytes = sample_source(&component.id).unwrap_or_else(|err| {
                    panic!(
                        "component {} sampleCheck {sample} is invalid: {err}",
                        component.id
                    )
                });
                assert!(
                    sample_bytes.is_some(),
                    "missing sample source for {}",
                    component.id
                );
            }
        }
    }

    #[test]
    fn gdi_text_bridge_registers_runtime_asset_and_license() {
        let root = tempfile::tempdir().unwrap();
        let tools_dir = root.path().join("tools/adapter-components");
        fs::create_dir_all(&tools_dir).unwrap();
        fs::write(tools_dir.join("GameL10n.GdiBridge.dll"), b"MZstub").unwrap();
        let service = EngineService::new(
            root.path(),
            ToolPaths::new(root.path().join("tools")),
        );
        let workspace = root.path().join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        let mut state = Session::default();
        copy(
            &service,
            &workspace,
            &mut state,
            &json!({"ids": ["gdi-text-bridge"]}),
        )
        .unwrap();
        assert!(workspace.join("src/tools/gdi_text_bridge.py").is_file());
        assert!(workspace.join("src/tools/GameL10n.GdiBridge.dll").is_file());
        assert!(
            workspace
                .join("src/tools/GameL10n.GdiBridge.LICENSE")
                .is_file()
        );
        let roles: BTreeMap<_, _> = state
            .release_files
            .iter()
            .map(|f| (f.path.as_str(), f.role.as_str()))
            .collect();
        assert_eq!(roles.get("tools/gdi_text_bridge.py"), Some(&"runtime"));
        assert_eq!(roles.get("tools/GameL10n.GdiBridge.dll"), Some(&"asset"));
        assert_eq!(
            roles.get("tools/GameL10n.GdiBridge.LICENSE"),
            Some(&"license")
        );
    }
}
