//! Indexed engine and shared-knowledge management, independent of the host UI.

use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

pub(crate) use gamel10n_engines::discovery::DISCOVERY_INDEX_VERSION;
pub use gamel10n_engines::discovery::{
    AdapterFamily, DiscoveryDescriptor as EngineDiscoveryDescriptor,
};
use gamel10n_engines::discovery::{
    DiscoveryPackage, DiscoveryRoutes, validate_family_id, validate_identifier as validate_part,
};
use gamel10n_translation::files::{read_json, write_json};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    CoreError,
    patching::{TEST_STATUS_FAILED, TEST_STATUS_NOT_TESTED, TEST_STATUS_PASSED, safe_path},
};

mod cache;
mod changes;
mod index;
mod library;
mod lifecycle;

pub(crate) use cache::DiscoveryCatalogCache;
use index::{add_builtins, load_index};
pub use lifecycle::{AdapterVersion, VersionFeedback, VersionLifecycle};

pub const EXTENSIONS_DIR: &str = "extensions";
pub const ENGINE_TOOLS_DIR: &str = "extensions/engine-tools";
pub const ENGINE_KNOWLEDGE_DIR: &str = "extensions/engine-knowledge";
pub const PACKAGES_DIR: &str = "packages";

const LIBRARY_STATE_FILE: &str = "library-state.json";
const LIBRARY_INDEX_FILE: &str = "library-index.json";
const CATALOG_DIR: &str = "catalog";
const GAMES_COMPAT_FILE: &str = "games.json";
const ENGINE_KNOWLEDGE_SUBDIR: &str = "engine-knowledge";
const LIBRARY_SCHEMA_VERSION: u32 = 1;

const MAX_METADATA_JSON_BYTES: u64 = 16 * 1024 * 1024;
const MAX_KNOWLEDGE_JSON_BYTES: u64 = 512 * 1024;

const SOURCE_BUILT_IN: u8 = 0;
const SOURCE_EXTERNAL: u8 = 1;
const SOURCE_HISTORY: u8 = 2;

type MatchingVersions = BTreeMap<String, std::collections::BTreeSet<String>>;

// Catalog instances are opened independently by concurrent project tasks.
static WRITE_GATE: Mutex<()> = Mutex::new(());
static CATALOG_REVISION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn write_gate() -> Result<MutexGuard<'static, ()>, CoreError> {
    WRITE_GATE
        .lock()
        .map_err(|_| invalid("引擎库写入锁不可用。"))
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GameCompatibility {
    pub game_id: String,
    pub title: String,
    pub variant: String,
    pub adapter_version: String,
    pub structure_status: String,
    #[serde(default)]
    pub coverage_confirmed: bool,
    #[serde(default = "not_tested")]
    pub runtime_status: String,
    #[serde(default)]
    pub updated_at: Option<String>,
}

fn not_tested() -> String {
    TEST_STATUS_NOT_TESTED.into()
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineKnowledgeSummary {
    pub id: String,
    pub family: AdapterFamily,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub conditions: String,
    pub summary: String,
    #[serde(default)]
    pub origins: Vec<Value>,
    #[serde(default)]
    pub revision: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub tool_count: usize,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// Numeric values match the existing library-index.json enum contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EngineLibrarySource {
    BuiltIn,
    External,
    History,
}

impl EngineLibrarySource {
    fn from_number(value: u8) -> Result<Self, CoreError> {
        match value {
            SOURCE_BUILT_IN => Ok(Self::BuiltIn),
            SOURCE_EXTERNAL => Ok(Self::External),
            SOURCE_HISTORY => Ok(Self::History),
            _ => Err(invalid("无效的引擎版本来源。")),
        }
    }
}

#[derive(Clone, Debug)]
pub struct EngineLibraryReference {
    pub adapter_id: String,
    pub version: String,
    pub game_id: Option<String>,
    pub game_title: Option<String>,
    pub kind: String,
    pub path: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct EngineLibraryVersion {
    pub adapter_id: String,
    pub version: String,
    pub source: EngineLibrarySource,
    pub exists: bool,
    pub directory_path: Option<PathBuf>,
    pub published_at: Option<String>,
    pub enabled: bool,
    pub is_candidate: bool,
    pub games: Vec<GameCompatibility>,
    pub references: Vec<EngineLibraryReference>,
    pub manifest: Option<Value>,
    pub diagnostics: Vec<String>,
    pub lifecycle: VersionLifecycle,
}

#[derive(Clone, Debug)]
pub struct EngineLibraryFamily {
    pub family: AdapterFamily,
    pub enabled: bool,
    pub versions: Vec<EngineLibraryVersion>,
    pub games: Vec<GameCompatibility>,
    pub knowledge: Vec<EngineKnowledgeSummary>,
}

#[derive(Clone, Debug)]
pub struct EngineLibraryPage {
    pub total: usize,
    pub offset: usize,
    pub families: Vec<EngineLibraryFamily>,
    pub diagnostics: Vec<String>,
}

pub struct ProjectAdapterOption {
    pub adapter: AdapterVersion,
    pub name: String,
    pub current: bool,
    pub source: EngineLibrarySource,
}

pub(crate) fn project_adapter(project: &crate::GameProject) -> Option<AdapterVersion> {
    let mut version = crate::adapter_feedback::current_adapter(&project.extra)?;
    version.adapter_id = gamel10n_engines::discovery::canonical_catalog_id(&version.adapter_id);
    Some(version)
}

#[derive(Clone, Copy, Debug, Default)]
pub enum LibraryFilter {
    #[default]
    All,
    Enabled,
    Disabled,
    BuiltIn,
    External,
    History,
}

#[derive(Clone, Copy, Debug, Default)]
pub enum LibrarySort {
    #[default]
    Name,
    Updated,
    CompatibleGames,
}

#[derive(Clone, Debug, Default)]
pub struct EngineLibraryDeleteResult {
    pub deleted: bool,
    pub references: Vec<EngineLibraryReference>,
    pub diagnostics: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct EngineDiscoveryCandidate {
    pub adapter_id: String,
    pub version: String,
    pub directory: PathBuf,
    pub published_at: Option<String>,
    pub descriptor: Option<EngineDiscoveryDescriptor>,
    pub is_pinned: bool,
    pub is_known_game: bool,
    pub coverage_confirmed: bool,
}

impl EngineDiscoveryCandidate {
    /// Definite name mismatches can be excluded without opening a package or reading game content.
    pub fn matches_inventory(&self, inventory: &gamel10n_engines::discovery::Inventory) -> bool {
        self.descriptor
            .as_ref()
            .is_none_or(|descriptor| descriptor.matches_inventory(inventory))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct IndexVersion {
    version: String,
    source: u8,
    exists: bool,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    is_candidate: bool,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct IndexFamily {
    family: AdapterFamily,
    #[serde(default = "yes")]
    enabled: bool,
    #[serde(default)]
    versions: BTreeMap<String, IndexVersion>,
    #[serde(default)]
    games: Vec<GameCompatibility>,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct LibraryIndex {
    schema_version: u32,
    #[serde(default)]
    families: BTreeMap<String, IndexFamily>,
    #[serde(default)]
    knowledge: BTreeMap<String, EngineKnowledgeSummary>,
    #[serde(default)]
    diagnostics: Vec<String>,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

impl Default for LibraryIndex {
    fn default() -> Self {
        Self {
            schema_version: LIBRARY_SCHEMA_VERSION,
            families: BTreeMap::new(),
            knowledge: BTreeMap::new(),
            diagnostics: Vec::new(),
            extra: BTreeMap::new(),
        }
    }
}

impl LibraryIndex {
    fn matching_families<'a>(
        &'a self,
        matching: Option<&'a MatchingVersions>,
    ) -> Box<dyn Iterator<Item = (&'a String, &'a IndexFamily)> + 'a> {
        match matching {
            Some(ids) => Box::new(ids.keys().filter_map(|id| self.families.get_key_value(id))),
            None => Box::new(self.families.iter()),
        }
    }
}

fn discovery_routes(index: &LibraryIndex) -> DiscoveryRoutes {
    let packages = index.families.iter().flat_map(|(id, family)| {
        family.versions.iter().filter_map(move |(version, entry)| {
            if entry.source != SOURCE_EXTERNAL {
                return None;
            }
            let descriptor = entry
                .extra
                .get("discovery")
                .filter(|value| EngineDiscoveryDescriptor::index_is_current(value))
                .and_then(EngineDiscoveryDescriptor::from_index);
            Some(DiscoveryPackage {
                family: id.clone(),
                version: version.clone(),
                descriptor,
            })
        })
    });
    DiscoveryRoutes::new(packages)
}

struct CachedIndex {
    index: LibraryIndex,
    routing: std::sync::OnceLock<Arc<DiscoveryRoutes>>,
    /// Search strings are built once per refresh, without opening package files.
    search: BTreeMap<String, String>,
    order: Vec<String>,
}

impl CachedIndex {
    fn new(mut index: LibraryIndex) -> Self {
        add_builtins(&mut index);
        for summary in index.knowledge.values() {
            index
                .families
                .entry(summary.family.adapter_id())
                .or_insert_with(|| IndexFamily {
                    family: summary.family.clone(),
                    enabled: true,
                    versions: BTreeMap::new(),
                    games: Vec::new(),
                    extra: BTreeMap::new(),
                });
        }
        let mut search: BTreeMap<String, String> = index
            .families
            .iter()
            .map(|(id, family)| {
                let mut text = format!("{id}\n{}", family.family.name);
                for game in &family.games {
                    text.push_str(&format!("\n{}\n{}", game.title, game.variant));
                }
                (id.clone(), text.to_lowercase())
            })
            .collect();
        for summary in index.knowledge.values() {
            if let Some(text) = search.get_mut(&summary.family.adapter_id()) {
                text.push_str(
                    &format!(
                        "\n{}\n{}\n{}",
                        summary.summary,
                        summary.conditions,
                        summary.aliases.join("\n")
                    )
                    .to_lowercase(),
                );
            }
        }
        let mut order: Vec<_> = index.families.keys().cloned().collect();
        order.sort_by_cached_key(|id| (index.families[id].family.name.to_lowercase(), id.clone()));
        Self {
            index,
            routing: Default::default(),
            search,
            order,
        }
    }
}

/// Open once and refresh after authoritative package changes. Browsing performs no filesystem checks.
#[derive(Clone)]
pub struct EngineCatalog {
    root: PathBuf,
    cached: Arc<Mutex<CachedIndex>>,
}

impl EngineCatalog {
    pub(crate) fn matching_packages(
        &self,
        inventory: &gamel10n_engines::discovery::Inventory,
        resolve: impl Fn(&str) -> Option<PathBuf>,
    ) -> Result<MatchingVersions, CoreError> {
        let routes = {
            let cached = self.lock()?;
            Arc::clone(
                cached
                    .routing
                    .get_or_init(|| Arc::new(discovery_routes(&cached.index))),
            )
        };
        Ok(routes.select(inventory, resolve))
    }

    pub fn open(data_directory: &Path) -> Result<Self, CoreError> {
        Self::from_extensions_root(&data_directory.join(EXTENSIONS_DIR))
    }

    pub fn from_extensions_root(root: &Path) -> Result<Self, CoreError> {
        let root = std::path::absolute(root)?;
        let index = load_index(&root)?;
        Ok(Self {
            root,
            cached: Arc::new(Mutex::new(CachedIndex::new(index))),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn adaptation_package_index(
        &self,
        matching: &MatchingVersions,
    ) -> Result<BTreeMap<PathBuf, gamel10n_engines::adaptation::IndexedPackage>, CoreError> {
        let cached = self.lock()?;
        let mut packages = BTreeMap::new();
        let base = self.root.join(PACKAGES_DIR);
        for (id, family) in &cached.index.families {
            let search_text = format!("{} {}", id, json!(family.family)).to_lowercase();
            for (version, entry) in &family.versions {
                if entry.source == SOURCE_EXTERNAL
                    && entry
                        .extra
                        .get("discovery")
                        .is_some_and(EngineDiscoveryDescriptor::index_is_current)
                {
                    packages.insert(
                        base.join(id).join(version),
                        gamel10n_engines::adaptation::IndexedPackage {
                            family: id.clone(),
                            version: version.clone(),
                            search_text: search_text.clone(),
                            matches_game: matching
                                .get(id)
                                .is_some_and(|versions| versions.contains(version)),
                        },
                    );
                }
            }
        }
        Ok(packages)
    }

    pub fn refresh(&self) -> Result<(), CoreError> {
        *self.lock()? = CachedIndex::new(load_index(&self.root)?);
        Ok(())
    }

    pub fn disabled_family_ids(&self) -> Result<HashSet<String>, CoreError> {
        Ok(self
            .lock()?
            .index
            .families
            .iter()
            .filter(|(_, family)| !family.enabled)
            .map(|(id, _)| id.clone())
            .collect())
    }

    pub fn candidate_package_directories(&self) -> Result<Vec<PathBuf>, CoreError> {
        Ok(self
            .discovery_candidates(None)?
            .into_iter()
            .map(|candidate| candidate.directory)
            .collect())
    }

    /// A project pin is explicitly supplied by its caller and remains usable when the family is disabled.
    pub fn discovery_candidates(
        &self,
        pinned: Option<(&str, &str)>,
    ) -> Result<Vec<EngineDiscoveryCandidate>, CoreError> {
        self.candidates_matching(pinned, None)
    }

    fn candidates_matching(
        &self,
        pinned: Option<(&str, &str)>,
        matching: Option<&MatchingVersions>,
    ) -> Result<Vec<EngineDiscoveryCandidate>, CoreError> {
        if let Some((id, version)) = pinned {
            validate_family_id(id)?;
            validate_part(version)?;
        }
        let cached = self.lock()?;
        let mut candidates = Vec::new();
        let mut pin_known = false;
        let families = cached.index.matching_families(matching);
        for (id, family) in families {
            let versions: Box<dyn Iterator<Item = _>> = match matching {
                Some(matching) => Box::new(
                    matching[id]
                        .iter()
                        .filter_map(|v| family.versions.get_key_value(v)),
                ),
                None => Box::new(family.versions.iter()),
            };
            for (version, entry) in versions {
                let is_pinned = pinned
                    .is_some_and(|(pin_id, pin_version)| pin_id == id && pin_version == version);
                pin_known |= is_pinned;
                if entry.source != SOURCE_EXTERNAL
                    || (!is_pinned && (!family.enabled || !entry.is_candidate))
                {
                    continue;
                }
                let descriptor = entry
                    .extra
                    .get("discovery")
                    .and_then(EngineDiscoveryDescriptor::from_index);
                candidates.push(EngineDiscoveryCandidate {
                    adapter_id: id.clone(),
                    version: version.clone(),
                    directory: self.root.join(PACKAGES_DIR).join(id).join(version),
                    published_at: entry.published_at.clone(),
                    descriptor,
                    is_pinned,
                    is_known_game: false,
                    coverage_confirmed: false,
                });
            }
        }
        if let Some((id, version)) = pinned
            && !pin_known
        {
            candidates.push(EngineDiscoveryCandidate {
                adapter_id: id.into(),
                version: version.into(),
                directory: self.root.join(PACKAGES_DIR).join(id).join(version),
                published_at: None,
                descriptor: None,
                is_pinned: true,
                is_known_game: false,
                coverage_confirmed: false,
            });
        }
        candidates.sort_by(|left, right| {
            right
                .is_pinned
                .cmp(&left.is_pinned)
                .then_with(|| left.adapter_id.cmp(&right.adapter_id))
                .then_with(|| right.published_at.cmp(&left.published_at))
                .then_with(|| left.version.cmp(&right.version))
        });
        Ok(candidates)
    }

    fn commit_index(&self, cached: &mut CachedIndex, index: LibraryIndex) -> Result<(), CoreError> {
        let path = safe_path(&self.root, LIBRARY_INDEX_FILE)?;
        let mut persisted = index.clone();
        for family in persisted.families.values_mut() {
            family
                .versions
                .retain(|_, version| version.source != SOURCE_BUILT_IN);
        }
        if let Err(error) = write_json(&path, &persisted) {
            if path.is_file() {
                fs::remove_file(path)?;
            }
            return Err(error.into());
        }
        CATALOG_REVISION.fetch_add(1, std::sync::atomic::Ordering::Release);
        *cached = CachedIndex::new(index);
        Ok(())
    }

    fn lock(&self) -> Result<MutexGuard<'_, CachedIndex>, CoreError> {
        self.cached
            .lock()
            .map_err(|_| invalid("引擎索引锁已失效，请重新打开。"))
    }
}

fn load_state(root: &Path) -> Result<Value, CoreError> {
    let path = safe_path(root, LIBRARY_STATE_FILE)?;
    if !path.is_file() {
        return Ok(json!({"schemaVersion":LIBRARY_SCHEMA_VERSION,"families":{}}));
    }
    let state: Value = read_bounded_json(&path, MAX_METADATA_JSON_BYTES)?;
    if state.get("schemaVersion").and_then(Value::as_u64) != Some(u64::from(LIBRARY_SCHEMA_VERSION))
        || !state.get("families").is_some_and(Value::is_object)
    {
        return Err(invalid("引擎库启停状态格式无效。"));
    }
    Ok(state)
}

fn property<'a>(value: &'a Value, name: &str) -> Option<&'a Value> {
    value.get(name).or_else(|| {
        value
            .as_object()?
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value)
    })
}

pub(crate) fn package_version_directory(
    extensions: &Path,
    id: &str,
    version: &str,
) -> Result<PathBuf, CoreError> {
    let path = package_path(extensions, id, version)?;
    crate::patching::check_path(&path)?;
    Ok(path)
}

fn package_path(extensions: &Path, id: &str, version: &str) -> Result<PathBuf, CoreError> {
    validate_family_id(id)?;
    validate_part(version)?;
    Ok(extensions.join(PACKAGES_DIR).join(id).join(version))
}

fn read_bounded_json<T: serde::de::DeserializeOwned>(
    path: &Path,
    maximum: u64,
) -> Result<T, CoreError> {
    crate::patching::check_path(path)?;
    if fs::metadata(path)?.len() > maximum {
        return Err(invalid("元数据文件超过大小限制。"));
    }
    Ok(read_json(path)?)
}

fn directories(root: &Path) -> Result<Vec<PathBuf>, CoreError> {
    crate::patching::check_path(root)?;
    if !root.exists() {
        return Ok(Vec::new());
    }
    let mut result = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        crate::patching::check_path(&entry.path())?;
        if entry.file_type()?.is_dir() {
            result.push(entry.path());
        }
    }
    result.sort();
    Ok(result)
}

fn json_files(root: &Path) -> Result<Vec<PathBuf>, CoreError> {
    crate::patching::check_path(root)?;
    if !root.exists() {
        return Ok(Vec::new());
    }
    let mut result = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        crate::patching::check_path(&entry.path())?;
        if entry.file_type()?.is_file()
            && entry
                .path()
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
        {
            result.push(entry.path());
        }
    }
    result.sort();
    Ok(result)
}

fn validate_tree(root: &Path) -> Result<(), CoreError> {
    crate::patching::check_path(root)?;
    if root.is_dir() {
        for entry in fs::read_dir(root)? {
            validate_tree(&entry?.path())?;
        }
    }
    Ok(())
}

fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::InvalidData(message.into())
}

#[cfg(test)]
mod tests;
