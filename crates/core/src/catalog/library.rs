//! Library browsing, project adapter choices and on-demand version details.

use super::{
    AdapterVersion, ENGINE_KNOWLEDGE_SUBDIR, EngineCatalog, EngineLibraryFamily, EngineLibraryPage,
    EngineLibrarySource, EngineLibraryVersion, IndexFamily, LibraryFilter, LibrarySort,
    MAX_KNOWLEDGE_JSON_BYTES, MAX_METADATA_JSON_BYTES, PACKAGES_DIR, ProjectAdapterOption,
    SOURCE_BUILT_IN, SOURCE_EXTERNAL, SOURCE_HISTORY, invalid, package_path,
    package_version_directory, project_adapter, property, read_bounded_json,
};
use crate::{CoreError, MAX_PAGE_SIZE, patching::safe_path};
use gamel10n_engines::discovery::{
    PACKAGE_MANIFEST_FILE, PackageManifest, validate_identifier as validate_part,
};
use serde_json::Value;
use std::path::PathBuf;

impl EngineCatalog {
    pub fn snapshot(
        &self,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> Result<EngineLibraryPage, CoreError> {
        self.snapshot_with_options(query, LibraryFilter::All, LibrarySort::Name, offset, limit)
    }

    pub fn snapshot_with_options(
        &self,
        query: &str,
        filter: LibraryFilter,
        sort: LibrarySort,
        offset: usize,
        limit: usize,
    ) -> Result<EngineLibraryPage, CoreError> {
        self.snapshot_filtered(query, filter, None, sort, offset, limit)
    }

    pub fn snapshot_filtered(
        &self,
        query: &str,
        source: LibraryFilter,
        enabled: Option<bool>,
        sort: LibrarySort,
        offset: usize,
        limit: usize,
    ) -> Result<EngineLibraryPage, CoreError> {
        let cached = self.lock()?;
        let query = query.trim().to_lowercase();
        let mut matches: Vec<_> = cached
            .order
            .iter()
            .filter(|id| query.is_empty() || cached.search[*id].contains(&query))
            .filter(|id| {
                let family = &cached.index.families[*id];
                if enabled
                    .is_some_and(|enabled| family.versions.is_empty() || enabled != family.enabled)
                {
                    return false;
                }
                match source {
                    LibraryFilter::All => true,
                    LibraryFilter::Enabled => family.enabled,
                    LibraryFilter::Disabled => !family.enabled,
                    LibraryFilter::BuiltIn => family
                        .versions
                        .values()
                        .any(|version| version.source == SOURCE_BUILT_IN),
                    LibraryFilter::External => family
                        .versions
                        .values()
                        .any(|version| version.source == SOURCE_EXTERNAL),
                    LibraryFilter::History => {
                        !family.versions.is_empty()
                            && family
                                .versions
                                .values()
                                .all(|version| version.source == SOURCE_HISTORY)
                    }
                }
            })
            .collect();
        match sort {
            LibrarySort::Name => {}
            LibrarySort::Updated => matches.sort_by_cached_key(|id| {
                std::cmp::Reverse(
                    cached.index.families[*id]
                        .versions
                        .values()
                        .filter_map(|version| {
                            version
                                .published_at
                                .as_deref()
                                .and_then(|date| chrono::DateTime::parse_from_rfc3339(date).ok())
                        })
                        .max(),
                )
            }),
            LibrarySort::CompatibleGames => {
                matches.sort_by_key(|id| std::cmp::Reverse(cached.index.families[*id].games.len()))
            }
        }
        let offset = offset.min(matches.len());
        let families = matches
            .iter()
            .skip(offset)
            .take(limit.clamp(1, MAX_PAGE_SIZE))
            .map(|id| {
                let stored = &cached.index.families[*id];
                EngineLibraryFamily {
                    family: stored.family.clone(),
                    enabled: stored.enabled,
                    versions: self.versions(id, stored),
                    games: stored.games.clone(),
                    knowledge: cached
                        .index
                        .knowledge
                        .values()
                        .filter(|entry| entry.family.adapter_id() == **id)
                        .cloned()
                        .collect(),
                }
            })
            .collect();
        Ok(EngineLibraryPage {
            total: matches.len(),
            offset,
            families,
            diagnostics: cached.index.diagnostics.clone(),
        })
    }

    /// Position in the unfiltered name-sorted index, without reading package files.
    pub fn family_position(&self, adapter_id: &str) -> Result<Option<usize>, CoreError> {
        Ok(self.lock()?.order.iter().position(|id| id == adapter_id))
    }

    pub fn project_adapters(
        &self,
        project: &crate::GameProject,
    ) -> Result<Vec<ProjectAdapterOption>, CoreError> {
        let cached = self.lock()?;
        let current = project_adapter(project);
        let mut options = Vec::new();
        for id in &cached.order {
            let family = &cached.index.families[id];
            for version in family.versions.values() {
                let is_current = current
                    .as_ref()
                    .is_some_and(|p| p.adapter_id == *id && p.version == version.version);
                if !version.exists
                    || (!family.enabled && !is_current)
                    || version.source > SOURCE_EXTERNAL
                {
                    continue;
                }
                options.push(ProjectAdapterOption {
                    adapter: AdapterVersion {
                        adapter_id: id.clone(),
                        version: version.version.clone(),
                    },
                    name: family.family.name.clone(),
                    current: is_current,
                    source: EngineLibrarySource::from_number(version.source)?,
                });
            }
        }
        options.sort_by_key(|option| !option.current);
        Ok(options)
    }

    pub fn family(&self, adapter_id: &str) -> Result<EngineLibraryFamily, CoreError> {
        let cached = self.lock()?;
        let stored = cached
            .index
            .families
            .get(adapter_id)
            .ok_or_else(|| invalid("找不到引擎分类。"))?;
        Ok(EngineLibraryFamily {
            family: stored.family.clone(),
            enabled: stored.enabled,
            versions: self.versions(adapter_id, stored),
            games: stored.games.clone(),
            knowledge: cached
                .index
                .knowledge
                .values()
                .filter(|entry| entry.family.adapter_id() == adapter_id)
                .cloned()
                .collect(),
        })
    }

    fn versions(&self, id: &str, family: &IndexFamily) -> Vec<EngineLibraryVersion> {
        let mut versions: Vec<_> = family
            .versions
            .values()
            .map(|version| EngineLibraryVersion {
                adapter_id: id.into(),
                version: version.version.clone(),
                source: match version.source {
                    SOURCE_BUILT_IN => EngineLibrarySource::BuiltIn,
                    SOURCE_EXTERNAL => EngineLibrarySource::External,
                    _ => EngineLibrarySource::History,
                },
                exists: version.exists,
                directory_path: (version.source == SOURCE_EXTERNAL)
                    .then(|| self.root.join(PACKAGES_DIR).join(id).join(&version.version)),
                published_at: version.published_at.clone(),
                enabled: family.enabled,
                is_candidate: family.enabled && version.is_candidate,
                games: family
                    .games
                    .iter()
                    .filter(|game| game.adapter_version == version.version)
                    .cloned()
                    .collect(),
                references: Vec::new(),
                manifest: None,
                diagnostics: Vec::new(),
                lifecycle: version
                    .extra
                    .get("lifecycle")
                    .cloned()
                    .and_then(|value| serde_json::from_value(value).ok())
                    .unwrap_or_default(),
            })
            .collect();
        versions.sort_by(|left, right| {
            (left.source as u8)
                .cmp(&(right.source as u8))
                .then_with(|| right.published_at.cmp(&left.published_at))
                .then_with(|| left.version.cmp(&right.version))
        });
        versions
    }

    pub fn version_directory(&self, adapter_id: &str, version: &str) -> Result<PathBuf, CoreError> {
        package_version_directory(&self.root, adapter_id, version)
    }

    /// Checks only the selected manifest and required entry files; payload hashes are checked for execution.
    pub fn version_detail(
        &self,
        adapter_id: &str,
        version: &str,
    ) -> Result<EngineLibraryVersion, CoreError> {
        let mut detail = self
            .family(adapter_id)?
            .versions
            .into_iter()
            .find(|entry| entry.version == version)
            .ok_or_else(|| invalid("找不到引擎版本。"))?;
        if detail.source != EngineLibrarySource::External {
            return Ok(detail);
        }
        let directory = package_path(&self.root, adapter_id, version)?;
        let manifest = safe_path(&directory, PACKAGE_MANIFEST_FILE)
            .and_then(|path| read_bounded_json::<Value>(&path, MAX_METADATA_JSON_BYTES));
        match manifest {
            Ok(manifest) => {
                let id = property(&manifest, "id").and_then(Value::as_str);
                let actual_version = property(&manifest, "version").and_then(Value::as_str);
                if id != Some(adapter_id) || actual_version != Some(version) {
                    detail.exists = false;
                    detail
                        .diagnostics
                        .push("包清单与所选引擎版本不一致。".into());
                } else {
                    detail.exists = PackageManifest::entry_files_present(&manifest, |entry| {
                        safe_path(&directory, entry).is_ok_and(|path| path.is_file())
                    });
                }
                detail.manifest = Some(manifest);
            }
            Err(error) => {
                detail.exists = false;
                detail.diagnostics.push(format!(
                    "无法读取版本文件（{}）：{error}",
                    directory.display()
                ));
            }
        }
        detail.directory_path = Some(directory);
        Ok(detail)
    }

    pub fn knowledge_path(&self, id: &str) -> Result<PathBuf, CoreError> {
        validate_part(id)?;
        safe_path(&self.root, &format!("{ENGINE_KNOWLEDGE_SUBDIR}/{id}.json"))
    }

    pub fn knowledge_detail(&self, id: &str) -> Result<Value, CoreError> {
        read_bounded_json(&self.knowledge_path(id)?, MAX_KNOWLEDGE_JSON_BYTES)
    }
}
