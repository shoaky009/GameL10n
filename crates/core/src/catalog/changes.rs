//! Registers, enables and retires adapter versions and knowledge entries.

use super::{
    AdapterFamily, AdapterVersion, CATALOG_DIR, ENGINE_KNOWLEDGE_SUBDIR, EngineCatalog,
    EngineDiscoveryDescriptor, EngineKnowledgeSummary, EngineLibraryDeleteResult,
    EngineLibraryReference, GAMES_COMPAT_FILE, GameCompatibility, IndexVersion, LIBRARY_STATE_FILE,
    MAX_KNOWLEDGE_JSON_BYTES, MAX_METADATA_JSON_BYTES, PACKAGES_DIR, SOURCE_BUILT_IN,
    SOURCE_EXTERNAL, SOURCE_HISTORY, directories,
    index::{empty_family, find_release, load_index, publication_date, read_knowledge_summary},
    invalid, json_files,
    lifecycle::{lifecycle, save_lifecycle},
    load_state, package_path, property, read_bounded_json, validate_tree, write_gate,
};
use crate::{
    CoreError,
    patching::{TEST_STATUS_PASSED, safe_path},
};
use gamel10n_engines::discovery::{
    PACKAGE_MANIFEST_FILE, RUNTIME_MIGRATIONS_FILE, remove_runtime_references, validate_family_id,
};
use gamel10n_translation::files::{hash_text, write_json};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

const ACTIVE_PIN_FILE: &str = "active.json";
const PREVIOUS_PIN_FILE: &str = "previous.json";

const MAX_PIN_JSON_BYTES: u64 = 4 * 1024;

impl EngineCatalog {
    pub fn set_family_enabled(&self, ids: &[String], enabled: bool) -> Result<(), CoreError> {
        let _write = write_gate()?;
        for id in ids {
            validate_family_id(id)?;
        }
        let mut cached = self.lock()?;
        let mut state = load_state(&self.root)?;
        let families = state
            .get_mut("families")
            .and_then(Value::as_object_mut)
            .ok_or_else(|| invalid("引擎启停状态无效。"))?;
        let mut index = load_index(&self.root)?;
        for id in ids {
            let setting = families
                .entry(id)
                .or_insert_with(|| json!({"enabled":true,"releases":[],"excludedVersions":[]}));
            setting
                .as_object_mut()
                .ok_or_else(|| invalid("引擎启停状态无效。"))?
                .insert("enabled".into(), Value::Bool(enabled));
            if let Some(family) = index.families.get_mut(id) {
                family.enabled = enabled;
            }
        }
        write_json(&safe_path(&self.root, LIBRARY_STATE_FILE)?, &state)?;
        self.commit_index(&mut cached, index)
    }

    /// Adds or updates one saved experience without scanning packages or other entries.
    pub fn register_knowledge(&self, id: &str) -> Result<(), CoreError> {
        let _write = write_gate()?;
        let summary = read_knowledge_summary(&self.knowledge_path(id)?)?;
        let mut cached = self.lock()?;
        let mut index = load_index(&self.root)?;
        index
            .families
            .entry(summary.family.adapter_id())
            .or_insert_with(|| empty_family(summary.family.clone()));
        index.knowledge.insert(summary.id.clone(), summary);
        self.commit_index(&mut cached, index)
    }

    pub fn set_knowledge_enabled(&self, id: &str, enabled: bool) -> Result<(), CoreError> {
        let _write = write_gate()?;
        let mut cached = self.lock()?;
        let path = self.knowledge_path(id)?;
        let mut entry: Value = read_bounded_json(&path, MAX_KNOWLEDGE_JSON_BYTES)?;
        let field = if entry.get("Enabled").is_some() {
            "Enabled"
        } else {
            "enabled"
        };
        entry
            .as_object_mut()
            .ok_or_else(|| invalid("引擎经验格式无效。"))?
            .insert(field.into(), Value::Bool(enabled));
        let mut index = load_index(&self.root)?;
        let summary = index
            .knowledge
            .get_mut(id)
            .ok_or_else(|| invalid("引擎经验已不存在，请刷新列表。"))?;
        summary.enabled = enabled;
        write_json(&path, &entry)?;
        self.commit_index(&mut cached, index)
    }

    /// Registers a committed, verified package after engine publication.
    pub fn register_package(
        &self,
        package_directory: &Path,
        game: Option<GameCompatibility>,
    ) -> Result<(), CoreError> {
        self.register_package_internal(package_directory, game, false, None)
    }

    pub(super) fn register_package_internal(
        &self,
        package_directory: &Path,
        game: Option<GameCompatibility>,
        trial: bool,
        replaces: Option<&AdapterVersion>,
    ) -> Result<(), CoreError> {
        let _write = write_gate()?;
        let package: Value = read_bounded_json(
            &safe_path(package_directory, PACKAGE_MANIFEST_FILE)?,
            MAX_METADATA_JSON_BYTES,
        )?;
        let id = property(&package, "id")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("发布包缺少标识。"))?;
        let version = property(&package, "version")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("发布包缺少版本。"))?;
        let expected = self.version_directory(id, version)?;
        if std::path::absolute(package_directory)? != expected {
            return Err(invalid("发布包不在当前引擎库。"));
        }
        let family: AdapterFamily = serde_json::from_value(
            property(&package, "family")
                .cloned()
                .ok_or_else(|| invalid("发布包缺少分类。"))?,
        )
        .map_err(|error| invalid(error.to_string()))?;
        family.validate()?;
        if family.adapter_id() != id {
            return Err(invalid("发布包分类与标识不一致。"));
        }
        if game
            .as_ref()
            .is_some_and(|game| game.adapter_version != version)
        {
            return Err(invalid("兼容记录与发布版本不一致。"));
        }
        let mut cached = self.lock()?;
        let mut state = load_state(&self.root)?;
        let predecessors = if let (Some(game), Some(previous)) = (&game, replaces) {
            let mut versions =
                lifecycle(&state["families"][&previous.adapter_id], &previous.version)?
                    .replaces
                    .remove(&game.game_id)
                    .unwrap_or_default();
            if !versions.contains(previous) {
                versions.push(previous.clone());
            }
            versions.retain(|previous| previous.adapter_id != id || previous.version != version);
            versions
        } else {
            Vec::new()
        };
        let setting = state
            .get_mut("families")
            .and_then(Value::as_object_mut)
            .ok_or_else(|| invalid("引擎库状态无效。"))?
            .entry(id)
            .or_insert_with(|| json!({"enabled":true,"releases":[],"excludedVersions":[]}));
        let releases = setting
            .get_mut("releases")
            .ok_or_else(|| invalid("引擎发布记录无效。"))?;
        if releases.is_null() {
            *releases = json!([]);
        }
        let releases = releases
            .as_array_mut()
            .ok_or_else(|| invalid("引擎发布记录无效。"))?;
        let published_at = if let Some(release) = find_release(releases, version) {
            publication_date(Some(release), package_directory)
        } else {
            let activated_at = chrono::Utc::now().to_rfc3339();
            releases.push(json!({"id":id,"version":version,"activatedAt":activated_at,"gameId":game.as_ref().map(|game| &game.game_id)}));
            Some(activated_at)
        };
        if let Some(excluded) = setting
            .get_mut("excludedVersions")
            .and_then(Value::as_array_mut)
        {
            excluded.retain(|excluded| excluded.as_str() != Some(version));
        }
        let enabled = setting
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let mut index = load_index(&self.root)?;
        let stored = index
            .families
            .entry(id.into())
            .or_insert_with(|| empty_family(family.clone()));
        stored.family = family.clone();
        stored.enabled = enabled;
        let mut extra = BTreeMap::new();
        let mut lifecycle = lifecycle(setting, version)?;
        if trial {
            lifecycle.requires_confirmation = true;
            if let Some(game) = &game
                && !predecessors.is_empty()
            {
                lifecycle
                    .replaces
                    .insert(game.game_id.clone(), predecessors);
            }
        }
        save_lifecycle(setting, version, &lifecycle)?;
        extra.insert("lifecycle".into(), json!(lifecycle));
        extra.insert("discoveryLoaded".into(), Value::Bool(true));
        extra.insert(
            "discovery".into(),
            EngineDiscoveryDescriptor::index_metadata(&package),
        );
        stored.versions.insert(
            version.into(),
            IndexVersion {
                version: version.into(),
                source: SOURCE_EXTERNAL,
                exists: true,
                published_at,
                is_candidate: lifecycle.can_reuse(),
                extra,
            },
        );
        if let Some(mut game) = game {
            game.updated_at = Some(chrono::Utc::now().to_rfc3339());
            if let Some(feedback) = lifecycle.feedback.get(&game.game_id) {
                game.runtime_status = feedback.status.clone();
            }
            stored.games.retain(|prior| prior.game_id != game.game_id);
            stored.games.push(game);
            let path = safe_path(
                &self.root,
                &format!("{CATALOG_DIR}/{id}/{GAMES_COMPAT_FILE}"),
            )?;
            write_json(&path, &json!({"family": family, "games":stored.games}))?;
        }
        write_json(&safe_path(&self.root, LIBRARY_STATE_FILE)?, &state)?;
        self.commit_index(&mut cached, index)
    }

    /// Releases a deleted project's pins while retaining its published engine capability and compatibility history.
    pub fn forget_game(&self, game_id: &str) -> Result<(), CoreError> {
        let _write = write_gate()?;
        if game_id.trim().is_empty() {
            return Err(invalid("游戏项目标识不能为空。"));
        }
        // The existing registry hashes the raw project identity, independently of its project-directory name.
        let directory = safe_path(&self.root, &format!("games/{}", hash_text(game_id)))?;
        let active = safe_path(&directory, ACTIVE_PIN_FILE)?;
        let previous = safe_path(&directory, PREVIOUS_PIN_FILE)?;
        let mut cached = self.lock()?;
        if active.is_file() {
            let activation: Value = read_bounded_json(&active, MAX_PIN_JSON_BYTES)?;
            let id = property(&activation, "id")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("引擎激活记录缺少标识。"))?;
            let version = property(&activation, "version")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("引擎激活记录缺少版本。"))?;
            let package = self.version_directory(id, version)?;
            if package.is_dir() {
                let mut state = load_state(&self.root)?;
                let families = state
                    .get_mut("families")
                    .and_then(Value::as_object_mut)
                    .ok_or_else(|| invalid("引擎库启停状态无效。"))?;
                let setting = families
                    .entry(id)
                    .or_insert_with(|| json!({"enabled":true,"releases":[],"excludedVersions":[]}));
                let setting = setting
                    .as_object_mut()
                    .ok_or_else(|| invalid("引擎发布记录无效。"))?;
                let releases = setting.entry("releases").or_insert_with(|| json!([]));
                if releases.is_null() {
                    *releases = json!([]);
                }
                let releases = releases
                    .as_array_mut()
                    .ok_or_else(|| invalid("引擎发布记录无效。"))?;
                let release = find_release(releases, version)
                    .cloned()
                    .unwrap_or_else(|| activation.clone());
                let published_at = publication_date(Some(&release), &package);
                releases.retain(|release| {
                    property(release, "version").and_then(Value::as_str) != Some(version)
                });
                releases.push(release);
                let enabled = setting
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let excluded = setting
                    .get("excludedVersions")
                    .and_then(Value::as_array)
                    .is_some_and(|versions| {
                        versions.iter().any(|item| item.as_str() == Some(version))
                    });
                let mut index = load_index(&self.root)?;
                let (kind, key) = id
                    .split_once('.')
                    .ok_or_else(|| invalid("引擎分类标识无效。"))?;
                let stored = index.families.entry(id.into()).or_insert_with(|| {
                    empty_family(AdapterFamily {
                        kind: kind.into(),
                        key: key.into(),
                        name: key.into(),
                    })
                });
                stored.enabled = enabled;
                let entry = stored
                    .versions
                    .entry(version.into())
                    .or_insert_with(|| IndexVersion {
                        version: version.into(),
                        source: SOURCE_EXTERNAL,
                        exists: true,
                        published_at: None,
                        is_candidate: false,
                        extra: BTreeMap::new(),
                    });
                entry.published_at = published_at;
                if entry.source == SOURCE_HISTORY {
                    entry.source = SOURCE_EXTERNAL;
                    entry.exists = true;
                }
                let lifecycle = lifecycle(&Value::Object(setting.clone()), version)?;
                entry.is_candidate = !excluded && lifecycle.can_reuse();
                entry.extra.insert("lifecycle".into(), json!(lifecycle));
                // Commit retention before removing either pin. Any failure leaves the project references available for retry.
                write_json(&safe_path(&self.root, LIBRARY_STATE_FILE)?, &state)?;
                self.commit_index(&mut cached, index)?;
            }
        }
        if active.is_file() {
            fs::remove_file(active)?;
        }
        if previous.is_file() {
            fs::remove_file(previous)?;
        }
        if directory.is_dir() && fs::read_dir(&directory)?.next().is_none() {
            fs::remove_dir(directory)?;
        }
        Ok(())
    }

    /// Removes registry records and attempts package deletion, retaining project data.
    /// Unavailable payloads are reported without blocking record cleanup. Running versions cannot be removed.
    pub fn delete_version(
        &self,
        adapter_id: &str,
        version: &str,
        runtime_references: &[EngineLibraryReference],
    ) -> Result<EngineLibraryDeleteResult, CoreError> {
        let used: Vec<_> = runtime_references
            .iter()
            .filter(|reference| {
                reference.adapter_id == adapter_id
                    && reference.version == version
                    && reference.kind.eq_ignore_ascii_case("running")
            })
            .cloned()
            .collect();
        if !used.is_empty() {
            return Ok(EngineLibraryDeleteResult {
                deleted: false,
                references: used,
                diagnostics: Vec::new(),
            });
        }
        let _write = write_gate()?;
        self.delete_version_locked(adapter_id, version, load_state(&self.root)?, None)
    }

    pub(crate) fn retire_project_version(
        &self,
        previous: &AdapterVersion,
        game_id: &str,
        in_use: bool,
    ) -> Result<Option<EngineLibraryDeleteResult>, CoreError> {
        let _write = write_gate()?;
        let state = load_state(&self.root)?;
        // Older queues included unrelated releases from the same family. Require
        // positive ownership evidence before removing any files or references.
        let family = &state["families"][&previous.adapter_id];
        let releases = family["releases"].as_array();
        let mut matching = releases
            .into_iter()
            .flatten()
            .filter(|release| release["version"].as_str() == Some(&previous.version))
            .peekable();
        if !lifecycle(family, &previous.version)?.requires_confirmation
            || matching.peek().is_none()
            || !matching.all(|r| r["gameId"].as_str() == Some(game_id))
        {
            return Ok(None);
        }
        if in_use {
            return Ok(Some(EngineLibraryDeleteResult::default()));
        }
        self.delete_version_locked(
            &previous.adapter_id,
            &previous.version,
            state,
            Some(game_id),
        )
        .map(Some)
    }

    fn delete_version_locked(
        &self,
        adapter_id: &str,
        version: &str,
        mut state: Value,
        retiring_project: Option<&str>,
    ) -> Result<EngineLibraryDeleteResult, CoreError> {
        let path = package_path(&self.root, adapter_id, version)?;
        let mut cached = self.lock()?;
        let mut index = load_index(&self.root)?;
        if index
            .families
            .get(adapter_id)
            .and_then(|family| family.versions.get(version))
            .is_some_and(|entry| entry.source == SOURCE_BUILT_IN)
        {
            return Err(invalid("内置引擎不能删除。"));
        }
        let mut writes: Vec<(PathBuf, Option<Value>)> = Vec::new();
        plan_reference_removal(&self.root, adapter_id, Some(version), &mut writes)?;
        if let Some(game_id) = retiring_project {
            let own_pins = self.root.join("games").join(hash_text(game_id));
            // A runtime migration or another game's legacy pin still needs this package.
            let shared_reference = writes
                .iter()
                .any(|(file, _)| file.parent() != Some(own_pins.as_path()));
            let used_by_other_game = index.families.get(adapter_id).is_some_and(|family| {
                family
                    .games
                    .iter()
                    .any(|g| g.game_id != game_id && g.adapter_version == version)
            }) || lifecycle(&state["families"][adapter_id], version)?
                .feedback
                .iter()
                .any(|(id, feedback)| id != game_id && feedback.status == TEST_STATUS_PASSED);
            if shared_reference || used_by_other_game {
                return Ok(EngineLibraryDeleteResult::default());
            }
        }
        let catalog_dir = safe_path(&self.root, &format!("{CATALOG_DIR}/{adapter_id}"))?;
        for file in json_files(&catalog_dir)? {
            let mut record: Value = read_bounded_json(&file, MAX_METADATA_JSON_BYTES)?;
            if let Some(games) = record.get_mut("games").and_then(Value::as_array_mut) {
                games.retain(|game| {
                    property(game, "adapterVersion").and_then(Value::as_str) != Some(version)
                });
                let empty = games.is_empty();
                writes.push((file, (!empty).then_some(record)));
            } else if record
                .get("game")
                .and_then(|game| property(game, "adapterVersion"))
                .and_then(Value::as_str)
                == Some(version)
            {
                writes.push((file, None));
            }
        }
        if let Some(family) = state
            .get_mut("families")
            .and_then(|value| value.get_mut(adapter_id))
        {
            if let Some(lifecycles) = family
                .get_mut("versionLifecycle")
                .and_then(Value::as_object_mut)
            {
                lifecycles.remove(version);
            }
            if let Some(releases) = family.get_mut("releases").and_then(Value::as_array_mut) {
                releases.retain(|release| {
                    property(release, "version").and_then(Value::as_str) != Some(version)
                });
            }
            if let Some(excluded) = family
                .get_mut("excludedVersions")
                .and_then(Value::as_array_mut)
            {
                excluded.retain(|item| item.as_str() != Some(version));
            }
        }
        // Deleted or inaccessible payloads must not prevent removal of their registry records.
        let payload_result = (|| -> Result<(), CoreError> {
            validate_tree(&path)?;
            match fs::remove_dir_all(&path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error.into()),
            }
        })();
        let mut diagnostics = Vec::new();
        if let Err(error) = payload_result {
            if retiring_project.is_some() {
                return Err(error);
            }
            diagnostics.push(format!(
                "版本文件未能删除，请关闭占用程序或检查目录权限后手动删除（{}）：{error}",
                path.display()
            ));
        }
        // Metadata is prepared before deleting payloads; retry finishes an interrupted cleanup.
        let result = (|| -> Result<(), CoreError> {
            apply_metadata_changes(writes)?;
            write_json(&safe_path(&self.root, LIBRARY_STATE_FILE)?, &state)?;
            if let Some(family) = index.families.get_mut(adapter_id) {
                family.versions.remove(version);
                family.games.retain(|game| game.adapter_version != version);
                if family.versions.is_empty()
                    && family.games.is_empty()
                    && !index
                        .knowledge
                        .values()
                        .any(|entry| entry.family.adapter_id() == adapter_id)
                {
                    index.families.remove(adapter_id);
                }
            }
            self.commit_index(&mut cached, index)
        })();
        if let Err(error) = result {
            diagnostics.insert(0, format!("版本关联记录清理未完成，请重试：{error}"));
            return Err(invalid(diagnostics.join("\n")));
        }
        Ok(EngineLibraryDeleteResult {
            deleted: true,
            references: Vec::new(),
            diagnostics,
        })
    }

    /// Removes the published packages and shared knowledge owned by one external family.
    pub fn delete_family(&self, adapter_id: &str) -> Result<(), CoreError> {
        validate_family_id(adapter_id)?;
        let _write = write_gate()?;
        let mut cached = self.lock()?;
        let mut index = load_index(&self.root)?;
        let family = index.families.get(adapter_id);
        if family.is_some_and(|f| {
            f.versions
                .values()
                .any(|version| version.source == SOURCE_BUILT_IN)
        }) {
            return Err(invalid("内置引擎随程序提供，不能删除。"));
        }
        let owns_knowledge =
            |entry: &EngineKnowledgeSummary| entry.family.adapter_id() == adapter_id;
        if family.is_none() && !index.knowledge.values().any(owns_knowledge) {
            return Err(invalid("找不到要删除的引擎。"));
        }

        let packages = safe_path(&self.root, &format!("{PACKAGES_DIR}/{adapter_id}"))?;
        let records = safe_path(&self.root, &format!("{CATALOG_DIR}/{adapter_id}"))?;
        validate_tree(&packages)?;
        validate_tree(&records)?;
        let mut writes = Vec::new();
        plan_reference_removal(&self.root, adapter_id, None, &mut writes)?;
        let prefix = format!("{adapter_id}.");
        for file in json_files(&safe_path(&self.root, ENGINE_KNOWLEDGE_SUBDIR)?)? {
            // Family and knowledge keys can both contain dots. Check ownership in the file.
            if file
                .file_stem()
                .and_then(|name| name.to_str())
                .is_some_and(|id| id.starts_with(&prefix))
                && owns_knowledge(&read_knowledge_summary(&file)?)
            {
                writes.push((file, None));
            }
        }
        let mut state = load_state(&self.root)?;
        if let Some(families) = state["families"].as_object_mut() {
            families.remove(adapter_id);
        }
        writes.push((safe_path(&self.root, LIBRARY_STATE_FILE)?, Some(state)));
        for directory in [packages, records] {
            if directory.try_exists()? {
                fs::remove_dir_all(&directory).map_err(|error| {
                    invalid(format!("无法删除 {}：{error}", directory.display()))
                })?;
            }
        }
        apply_metadata_changes(writes)?;
        index.families.remove(adapter_id);
        index.knowledge.retain(|_, entry| !owns_knowledge(entry));
        self.commit_index(&mut cached, index)
    }
}

fn plan_reference_removal(
    root: &Path,
    adapter_id: &str,
    version: Option<&str>,
    writes: &mut Vec<(PathBuf, Option<Value>)>,
) -> Result<(), CoreError> {
    let mapping_path = safe_path(root, RUNTIME_MIGRATIONS_FILE)?;
    if mapping_path.is_file() {
        let mut mappings: Value = read_bounded_json(&mapping_path, MAX_METADATA_JSON_BYTES)?;
        if remove_runtime_references(&mut mappings, adapter_id, version)? {
            writes.push((mapping_path, Some(mappings)));
        }
    }
    for directory in directories(&safe_path(root, "games")?)? {
        for name in [ACTIVE_PIN_FILE, PREVIOUS_PIN_FILE] {
            let pin = safe_path(&directory, name)?;
            if pin.is_file() {
                let activation: Value = read_bounded_json(&pin, MAX_PIN_JSON_BYTES)?;
                if property(&activation, "id").and_then(Value::as_str) == Some(adapter_id)
                    && version.is_none_or(|wanted| {
                        property(&activation, "version").and_then(Value::as_str) == Some(wanted)
                    })
                {
                    writes.push((pin, None));
                }
            }
        }
    }
    Ok(())
}

fn apply_metadata_changes(writes: Vec<(PathBuf, Option<Value>)>) -> Result<(), CoreError> {
    for (file, value) in writes {
        if let Some(value) = value {
            write_json(&file, &value)?;
        } else if file.exists() {
            fs::remove_file(file)?;
        }
    }
    Ok(())
}
