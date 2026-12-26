//! Loads the library index and reconstructs it from package and compatibility metadata.

use super::{
    AdapterFamily, CATALOG_DIR, ENGINE_KNOWLEDGE_SUBDIR, EngineDiscoveryDescriptor,
    EngineKnowledgeSummary, EngineLibrarySource, GAMES_COMPAT_FILE, GameCompatibility, IndexFamily,
    IndexVersion, LIBRARY_INDEX_FILE, LIBRARY_SCHEMA_VERSION, LibraryIndex,
    MAX_KNOWLEDGE_JSON_BYTES, MAX_METADATA_JSON_BYTES, PACKAGES_DIR, SOURCE_BUILT_IN,
    SOURCE_EXTERNAL, SOURCE_HISTORY, directories, invalid, json_files, lifecycle::lifecycle,
    load_state, property, read_bounded_json,
};
use crate::{CoreError, patching::safe_path};
use gamel10n_engines::discovery::{
    PACKAGE_MANIFEST_FILE, validate_family_id, validate_identifier as validate_part,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
};

const MAX_INDEX_JSON_BYTES: u64 = 64 * 1024 * 1024;
const MAX_VERIFICATION_JSON_BYTES: u64 = 1024 * 1024;

pub(super) fn load_index(root: &Path) -> Result<LibraryIndex, CoreError> {
    let path = safe_path(root, LIBRARY_INDEX_FILE)?;
    let mut index = if path.is_file() {
        match read_bounded_json::<LibraryIndex>(&path, MAX_INDEX_JSON_BYTES).and_then(|index| {
            validate_index(&index)?;
            Ok(index)
        }) {
            Ok(index) => index,
            Err(error) => {
                let mut index = rebuild_index(root)?;
                index
                    .diagnostics
                    .push(format!("原索引无法读取，已从注册元数据重建：{error}"));
                index
            }
        }
    } else {
        rebuild_index(root)?
    };
    add_builtins(&mut index);
    // A family can have saved knowledge without any published versions.
    for summary in index.knowledge.values() {
        index
            .families
            .entry(summary.family.adapter_id())
            .or_insert_with(|| empty_family(summary.family.clone()));
    }
    let state = load_state(root)?;
    if let Some(families) = state.get("families").and_then(Value::as_object) {
        for (id, setting) in families {
            if let Some(family) = index.families.get_mut(id) {
                family.enabled = setting
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let releases: std::collections::HashMap<_, _> = setting["releases"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .rev() // The first recorded release owns the publication date.
                    .filter_map(|release| Some((property(release, "version")?.as_str()?, release)))
                    .collect();
                let excluded: HashSet<_> = setting["excludedVersions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                for (version, entry) in &mut family.versions {
                    let release = releases.get(version.as_str()).copied();
                    if let Some(release) = release {
                        let package = root.join(PACKAGES_DIR).join(id).join(version);
                        entry.published_at = publication_date(Some(release), &package);
                    }
                    let lifecycle = lifecycle(setting, version)?;
                    if setting
                        .get("versionLifecycle")
                        .and_then(|values| values.get(version))
                        .is_some()
                    {
                        entry.is_candidate = release.is_some()
                            && !excluded.contains(version.as_str())
                            && lifecycle.can_reuse();
                        entry.extra.insert("lifecycle".into(), json!(lifecycle));
                    }
                }
            }
        }
    }
    Ok(index)
}

fn validate_index(index: &LibraryIndex) -> Result<(), CoreError> {
    if index.schema_version != LIBRARY_SCHEMA_VERSION {
        return Err(invalid("引擎索引版本不支持。"));
    }
    for (id, family) in &index.families {
        family.family.validate()?;
        if family.family.adapter_id() != *id {
            return Err(invalid("引擎索引分类与标识不一致。"));
        }
        for (version, entry) in &family.versions {
            validate_part(version)?;
            EngineLibrarySource::from_number(entry.source)?;
            if entry.version != *version {
                return Err(invalid("引擎索引版本与标识不一致。"));
            }
        }
    }
    for (id, summary) in &index.knowledge {
        validate_part(id)?;
        summary.family.validate()?;
        if *id != summary.id {
            return Err(invalid("引擎经验索引标识不一致。"));
        }
    }
    Ok(())
}

pub(super) fn find_release<'a>(releases: &'a [Value], version: &str) -> Option<&'a Value> {
    releases
        .iter()
        .find(|release| property(release, "version").and_then(Value::as_str) == Some(version))
}

/// Legacy packages may only retain the verification timestamp.
pub(super) fn publication_date(release: Option<&Value>, package: &Path) -> Option<String> {
    release
        .and_then(|release| property(release, "activatedAt"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            let path = safe_path(package, "verification.json")
                .ok()
                .filter(|path| path.is_file())?;
            let verification: Value = read_bounded_json(&path, MAX_VERIFICATION_JSON_BYTES).ok()?;
            Some(property(&verification, "verifiedAt")?.as_str()?.to_owned())
        })
}

fn rebuild_index(root: &Path) -> Result<LibraryIndex, CoreError> {
    let mut index = LibraryIndex::default();
    for directory in directories(&safe_path(root, CATALOG_DIR)?)? {
        let consolidated = safe_path(&directory, GAMES_COMPAT_FILE)?;
        let files = if consolidated.is_file() {
            vec![consolidated]
        } else {
            json_files(&directory)?
        };
        for path in files {
            let result = (|| -> Result<(), CoreError> {
                let record: Value = read_bounded_json(&path, MAX_METADATA_JSON_BYTES)?;
                let family: AdapterFamily = serde_json::from_value(
                    property(&record, "family")
                        .cloned()
                        .ok_or_else(|| invalid("兼容记录缺少分类。"))?,
                )
                .map_err(|error| invalid(error.to_string()))?;
                family.validate()?;
                if directory.file_name().and_then(|name| name.to_str())
                    != Some(&family.adapter_id())
                {
                    return Err(invalid("兼容记录与目录不一致。"));
                }
                let games = if let Some(games) = record.get("games") {
                    games.clone()
                } else {
                    json!([record
                        .get("game")
                        .cloned()
                        .ok_or_else(|| invalid("兼容记录缺少游戏。"))?])
                };
                let games: Vec<GameCompatibility> =
                    serde_json::from_value(games).map_err(|error| invalid(error.to_string()))?;
                let stored = index
                    .families
                    .entry(family.adapter_id())
                    .or_insert_with(|| empty_family(family));
                for game in games {
                    validate_part(&game.adapter_version)?;
                    stored
                        .versions
                        .entry(game.adapter_version.clone())
                        .or_insert_with(|| IndexVersion {
                            version: game.adapter_version.clone(),
                            source: SOURCE_HISTORY,
                            exists: false,
                            published_at: None,
                            is_candidate: false,
                            extra: BTreeMap::new(),
                        });
                    if let Some(prior) = stored
                        .games
                        .iter_mut()
                        .find(|prior| prior.game_id == game.game_id)
                    {
                        if game.updated_at >= prior.updated_at {
                            *prior = game;
                        }
                    } else {
                        stored.games.push(game);
                    }
                }
                Ok(())
            })();
            if let Err(error) = result {
                index
                    .diagnostics
                    .push(format!("无法读取兼容记录 {}：{error}", path.display()));
            }
        }
    }
    let state = load_state(root)?;
    for family_directory in directories(&safe_path(root, PACKAGES_DIR)?)? {
        let id = family_directory
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if validate_family_id(id).is_err() {
            continue;
        }
        for directory in directories(&family_directory)? {
            let version = directory
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            if version.contains(".pending-") || validate_part(version).is_err() {
                continue;
            }
            let package: Value = match read_bounded_json(
                &safe_path(&directory, PACKAGE_MANIFEST_FILE)?,
                MAX_METADATA_JSON_BYTES,
            ) {
                Ok(package) => package,
                Err(error) => {
                    index
                        .diagnostics
                        .push(format!("无法读取外置引擎 {id}/{version}：{error}"));
                    continue;
                }
            };
            let family: AdapterFamily = match property(&package, "family")
                .cloned()
                .and_then(|family| serde_json::from_value(family).ok())
            {
                Some(family) => family,
                None => continue,
            };
            if family.validate().is_err()
                || family.adapter_id() != id
                || property(&package, "version").and_then(Value::as_str) != Some(version)
            {
                continue;
            }
            let setting = state.get("families").and_then(|families| families.get(id));
            let release = setting
                .and_then(|setting| setting.get("releases"))
                .and_then(Value::as_array)
                .and_then(|releases| find_release(releases, version));
            let candidate = release.is_some()
                && !setting
                    .and_then(|setting| setting.get("excludedVersions"))
                    .and_then(Value::as_array)
                    .is_some_and(|excluded| {
                        excluded.iter().any(|item| item.as_str() == Some(version))
                    });
            let published_at = publication_date(release, &directory);
            let stored = index
                .families
                .entry(id.into())
                .or_insert_with(|| empty_family(family.clone()));
            stored.family = family;
            stored.versions.insert(
                version.into(),
                IndexVersion {
                    version: version.into(),
                    source: SOURCE_EXTERNAL,
                    exists: true,
                    published_at,
                    is_candidate: candidate,
                    extra: BTreeMap::from([
                        (
                            "discovery".into(),
                            EngineDiscoveryDescriptor::index_metadata(&package),
                        ),
                        ("discoveryLoaded".into(), Value::Bool(true)),
                    ]),
                },
            );
        }
    }
    for file in json_files(&safe_path(root, ENGINE_KNOWLEDGE_SUBDIR)?)? {
        match read_knowledge_summary(&file) {
            Ok(summary) => {
                index.knowledge.insert(summary.id.clone(), summary);
            }
            Err(error) => index.diagnostics.push(error.to_string()),
        }
    }
    Ok(index)
}

pub(super) fn read_knowledge_summary(file: &Path) -> Result<EngineKnowledgeSummary, CoreError> {
    let entry: Value = read_bounded_json(file, MAX_KNOWLEDGE_JSON_BYTES)?;
    let family: AdapterFamily = serde_json::from_value(
        property(&entry, "family")
            .cloned()
            .ok_or_else(|| invalid("经验缺少分类。"))?,
    )
    .map_err(|error| invalid(error.to_string()))?;
    family.validate()?;
    let key = property(&entry, "key")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("经验缺少标识。"))?;
    let id = format!("{}.{key}", family.adapter_id());
    validate_part(&id)?;
    if file.file_stem().and_then(|name| name.to_str()) != Some(&id) {
        return Err(invalid("经验标识与文件不一致。"));
    }
    Ok(EngineKnowledgeSummary {
        id,
        family,
        aliases: serde_json::from_value(property(&entry, "aliases").cloned().unwrap_or(json!([])))
            .map_err(|error| invalid(error.to_string()))?,
        conditions: property(&entry, "conditions")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .into(),
        summary: property(&entry, "summary")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .into(),
        origins: property(&entry, "origins")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        revision: property(&entry, "revision")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .into(),
        enabled: property(&entry, "enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        tool_count: property(&entry, "tools")
            .and_then(Value::as_array)
            .map_or(0, Vec::len),
        extra: BTreeMap::new(),
    })
}

pub(super) fn empty_family(family: AdapterFamily) -> IndexFamily {
    IndexFamily {
        family,
        enabled: true,
        versions: BTreeMap::new(),
        games: Vec::new(),
        extra: BTreeMap::new(),
    }
}

fn add_builtins(index: &mut LibraryIndex) {
    for family in gamel10n_engines::discovery::builtin_families() {
        insert_builtin(
            index,
            AdapterFamily {
                kind: family.kind.into(),
                key: family.key,
                name: family.name.into(),
            },
            family.version,
        );
    }
}

fn insert_builtin(index: &mut LibraryIndex, family: AdapterFamily, version: &str) {
    let stored = index
        .families
        .entry(family.adapter_id())
        .or_insert_with(|| empty_family(family));
    stored.versions.insert(
        version.into(),
        IndexVersion {
            version: version.into(),
            source: SOURCE_BUILT_IN,
            exists: true,
            published_at: None,
            is_candidate: true,
            extra: BTreeMap::new(),
        },
    );
}
