//! Existing game-local translation memory and proofreading file contracts.

use crate::{
    TranslationUnit,
    compatibility::{append_legacy_strings, legacy_json},
    files::{self, hash_text, read_json, write_json, write_json_compact},
    text::{DOUBLE_BRACKET_CLOSE, DOUBLE_BRACKET_OPEN},
};
use aho_corasick::AhoCorasick;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};
use thiserror::Error;

pub const DEFAULT_TARGET_LANGUAGE: &str = "简体中文";
pub const EDITS_SNAPSHOT_FILE: &str = "translation-edits.json";
pub const EDITS_JOURNAL_FILE: &str = "translation-edits.jsonl";
pub const LEGACY_IMPORT_MARKER_FILE: &str = ".legacy-import.json";
pub const SHA256_HEX_LEN: usize = 64;

const SHARD_PREFIX_LEN: usize = 2;
const MEMORY_SHARD_SCHEMA_V1: u32 = 1;
const MEMORY_SHARD_SCHEMA_VERSION: u32 = 2;
const EDITS_SCHEMA_VERSION: u32 = 1;
const LEGACY_IMPORT_SCHEMA_VERSION: u32 = 1;
const JSON_EXTENSION: &str = "json";
const JSON_SUFFIX: &str = ".json";
const BACKUP_SUFFIX: &str = ".bak";
const JSON_BACKUP_SUFFIX: &str = ".json.bak";

#[derive(Debug, Error)]
pub enum StorageError {
    #[error(transparent)]
    File(#[from] files::FileError),
    #[error("文件操作失败：{0}")]
    Io(#[from] std::io::Error),
    #[error("翻译记录无效：{0}")]
    Invalid(String),
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TranslationPolicy {
    pub target_language: String,
    pub style: String,
    #[serde(default)]
    pub terminology: BTreeMap<String, String>,
    #[serde(default = "version")]
    pub version: String,
}
fn version() -> String {
    "1".into()
}
impl Default for TranslationPolicy {
    fn default() -> Self {
        Self {
            target_language: DEFAULT_TARGET_LANGUAGE.into(),
            style: String::new(),
            terminology: BTreeMap::new(),
            version: version(),
        }
    }
}

/// One immutable glossary and its optional search index for a run or workbench load.
pub struct PreparedPolicy {
    pub(crate) settings: TranslationPolicy,
    matcher: Option<AhoCorasick>,
}

impl TranslationPolicy {
    pub fn prepare(self, unit_count: usize) -> PreparedPolicy {
        // Small selections and short glossaries rarely amortize building an automaton.
        // Empty patterns have legacy cache semantics, so keep the literal matcher for them.
        let matcher = if unit_count >= 64
            && self.terminology.len() >= 32
            && !self.terminology.contains_key("")
        {
            AhoCorasick::new(self.terminology.keys()).ok()
        } else {
            None
        };
        PreparedPolicy {
            settings: self,
            matcher,
        }
    }
}

impl PreparedPolicy {
    pub fn into_policy(self) -> TranslationPolicy {
        self.settings
    }

    pub fn memory_key(&self, unit: &TranslationUnit) -> String {
        let Some(matcher) = &self.matcher else {
            return memory_key(unit, &self.settings);
        };
        let mut found = BTreeMap::new();
        self.collect_terms(matcher, unit, &mut found);
        let terms = found.into_iter().map(|(k, v)| [k, v]).collect();
        key_with_terms(
            unit,
            &self.settings,
            emphasis_groups(&unit.source_text).next().is_some(),
            terms,
        )
    }

    fn collect_terms<'a>(
        &'a self,
        matcher: &AhoCorasick,
        unit: &TranslationUnit,
        found: &mut BTreeMap<&'a str, &'a str>,
    ) {
        for field in unit.terminology_fields() {
            for (index, hit) in matcher.find_overlapping_iter(field).enumerate() {
                if found.len() == self.settings.terminology.len() {
                    return;
                }
                // Repeated prefixes can produce many overlapping hits for a single term.
                if index == self.settings.terminology.len() {
                    for (source, target) in &self.settings.terminology {
                        if unit.contains_term(source) {
                            found.insert(source, target);
                        }
                    }
                    return;
                }
                let term = &field[hit.range()];
                if let Some((source, target)) = self.settings.terminology.get_key_value(term) {
                    found.insert(source, target);
                }
            }
        }
    }

    pub(crate) fn batch_terms(
        &self,
        units: &[impl std::borrow::Borrow<TranslationUnit>],
    ) -> BTreeMap<&str, &str> {
        let mut found = BTreeMap::new();
        if let Some(matcher) = &self.matcher {
            for unit in units {
                self.collect_terms(matcher, unit.borrow(), &mut found);
            }
        } else {
            for (source, target) in &self.settings.terminology {
                if !source.is_empty()
                    && units.iter().any(|unit| unit.borrow().contains_term(source))
                {
                    found.insert(source.as_str(), target.as_str());
                }
            }
        }
        found
    }
}

fn hash_with_protected_tokens(unit: &TranslationUnit, mut payload: String) -> String {
    if let Some(tokens) = unit.protected_tokens.as_ref().filter(|v| !v.is_empty()) {
        let mut tokens: Vec<_> = tokens.iter().collect::<BTreeSet<_>>().into_iter().collect();
        tokens.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
        payload.push_str("\nprotected:");
        append_legacy_strings(&mut payload, &tokens);
    }
    hash_text(&payload)
}

pub fn source_signature(unit: &TranslationUnit) -> String {
    let payload = legacy_json(&json!({
        "SourceText":unit.source_text, "Context":unit.context,
        "Speaker":unit.speaker, "Kind":unit.kind,
    }));
    hash_with_protected_tokens(unit, payload)
}

fn emphasis_groups(mut source: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        loop {
            let group = &source[source.find(DOUBLE_BRACKET_OPEN)?..];
            let (name, rest) =
                group[DOUBLE_BRACKET_OPEN.len()..].split_once(DOUBLE_BRACKET_CLOSE)?;
            source = rest;
            if !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_alphabetic()) {
                return Some(&group[..group.len() - rest.len()]);
            }
        }
    })
}

pub fn memory_key(unit: &TranslationUnit, policy: &TranslationPolicy) -> String {
    key_with_emphasis(
        unit,
        policy,
        emphasis_groups(&unit.source_text).next().is_some(),
    )
}

fn key_with_emphasis(unit: &TranslationUnit, policy: &TranslationPolicy, emphasis: bool) -> String {
    let terms = policy
        .terminology
        .iter()
        .filter(|(term, _)| unit.contains_term(term))
        .map(|(source, target)| [source.as_str(), target.as_str()])
        .collect();
    key_with_terms(unit, policy, emphasis, terms)
}

fn key_with_terms(
    unit: &TranslationUnit,
    policy: &TranslationPolicy,
    emphasis: bool,
    mut terms: Vec<[&str; 2]>,
) -> String {
    terms.sort_by(|left, right| left[0].encode_utf16().cmp(right[0].encode_utf16()));
    let emphasis_version = emphasis.then(|| format!("{}\nbracket-emphasis-1", policy.version));
    let payload = legacy_json(&json!({
        "SourceText":unit.source_text, "Context":unit.context, "Speaker":unit.speaker,
        "Kind":unit.kind, "TargetLanguage":policy.target_language, "Style":policy.style,
        "Version":emphasis_version.as_ref().unwrap_or(&policy.version), "Terms":terms,
    }));
    hash_with_protected_tokens(unit, payload)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub source_text: String,
    pub context: String,
    pub translation: String,
    pub provider: String,
    pub created_at: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct MemoryShard {
    schema_version: u32,
    entries: BTreeMap<String, MemoryEntry>,
}

pub struct TranslationMemory {
    directory: PathBuf,
    legacy_directory: Option<PathBuf>,
    legacy_keys: BTreeMap<String, Vec<String>>,
    cached_prefix: String,
    entries: BTreeMap<String, MemoryEntry>,
}
impl TranslationMemory {
    /// Opens read-only history, loading at most one shard at a time until a batch is committed.
    pub fn load(directory: PathBuf, legacy_directory: Option<&Path>) -> Result<Self, StorageError> {
        let marker: Option<Value> = read_recoverable(&directory.join(LEGACY_IMPORT_MARKER_FILE))?;
        if marker.as_ref().is_some_and(|value| {
            value.get("schemaVersion") != Some(&json!(LEGACY_IMPORT_SCHEMA_VERSION))
                || value.get("entryCount").and_then(Value::as_u64).is_none()
        }) {
            return Err(StorageError::Invalid("旧版缓存导入记录无效".into()));
        }
        let legacy_directory = legacy_directory
            .filter(|path| path.is_dir() && marker.is_none())
            .map(Path::to_path_buf);
        let mut legacy_keys = BTreeMap::<String, Vec<String>>::new();
        if let Some(legacy) = &legacy_directory {
            for entry in fs::read_dir(legacy)? {
                let path = entry?.path();
                let Some(key) = path
                    .file_stem()
                    .and_then(|name| name.to_str())
                    .filter(|key| valid_key(key))
                else {
                    continue;
                };
                if path
                    .extension()
                    .is_some_and(|extension| extension == JSON_EXTENSION)
                {
                    legacy_keys
                        .entry(key[..SHARD_PREFIX_LEN].into())
                        .or_default()
                        .push(key.into());
                }
            }
        }
        Ok(Self {
            directory,
            legacy_directory,
            legacy_keys,
            cached_prefix: String::new(),
            entries: BTreeMap::new(),
        })
    }

    fn read_shard(&self, prefix: &str) -> Result<BTreeMap<String, MemoryEntry>, StorageError> {
        let mut entries = BTreeMap::new();
        if let Some(legacy) = &self.legacy_directory
            && let Some(keys) = self.legacy_keys.get(prefix)
        {
            for key in keys {
                let mut entry: MemoryEntry =
                    read_json(&legacy.join(format!("{key}{JSON_SUFFIX}")))?;
                if entry.key.as_ref() != Some(key) {
                    return Err(StorageError::Invalid("旧版缓存键不一致".into()));
                }
                entry.key = None;
                entries.insert(key.clone(), entry);
            }
        }
        if let Some(shard) = read_recoverable::<MemoryShard>(
            &self.directory.join(format!("{prefix}{JSON_SUFFIX}")),
        )? {
            if !matches!(
                shard.schema_version,
                MEMORY_SHARD_SCHEMA_V1 | MEMORY_SHARD_SCHEMA_VERSION
            ) {
                return Err(StorageError::Invalid("不支持的缓存分片版本".into()));
            }
            for (key, mut entry) in shard.entries {
                if !valid_key(&key)
                    || !key.starts_with(prefix)
                    || entry.key.as_ref().is_some_and(|stored| stored != &key)
                    || (shard.schema_version == MEMORY_SHARD_SCHEMA_V1 && entry.key.is_none())
                {
                    return Err(StorageError::Invalid("缓存分片键不一致".into()));
                }
                entry.key = None;
                entries.insert(key, entry);
            }
        }
        Ok(entries)
    }

    fn shard(&mut self, prefix: &str) -> Result<&BTreeMap<String, MemoryEntry>, StorageError> {
        if self.cached_prefix != prefix {
            self.entries = self.read_shard(prefix)?;
            self.cached_prefix = prefix.into();
        }
        Ok(&self.entries)
    }

    /// Drops loaded text before a long API wait; subsequent lookups reopen the required shard.
    pub fn clear_cache(&mut self) {
        self.entries.clear();
        self.cached_prefix.clear();
    }

    pub fn find(
        &mut self,
        unit: &TranslationUnit,
        policy: &TranslationPolicy,
    ) -> Result<Option<&str>, StorageError> {
        self.find_with_key(unit, policy, memory_key(unit, policy))
    }

    /// Uses the primary key already computed for this unit and policy during shard ordering.
    pub fn find_with_key(
        &mut self,
        unit: &TranslationUnit,
        policy: &TranslationPolicy,
        mut key: String,
    ) -> Result<Option<&str>, StorageError> {
        if !valid_key(&key) {
            return Err(StorageError::Invalid("缓存键无效".into()));
        }
        let mut emphasis = emphasis_groups(&unit.source_text).peekable();
        let primary = self.shard(&key[..SHARD_PREFIX_LEN])?.contains_key(&key);
        if !primary {
            if emphasis.peek().is_none() {
                return Ok(None);
            }
            key = key_with_emphasis(unit, policy, false);
        }
        let Some(entry) = self.shard(&key[..SHARD_PREFIX_LEN])?.get(&key) else {
            return Ok(None);
        };
        if entry.source_text != unit.source_text || entry.context != unit.context {
            return Err(StorageError::Invalid("缓存原文与上下文不一致".into()));
        }
        if !primary && emphasis.any(|group| entry.translation.contains(group)) {
            return Ok(None);
        }
        Ok(Some(&entry.translation))
    }

    pub fn store_batch(&mut self, entries: Vec<(String, MemoryEntry)>) -> Result<(), StorageError> {
        let mut pending = BTreeMap::<String, BTreeMap<String, MemoryEntry>>::new();
        for (key, mut entry) in entries {
            if !valid_key(&key) {
                return Err(StorageError::Invalid("缓存键无效".into()));
            }
            entry.key = None;
            pending
                .entry(key[..SHARD_PREFIX_LEN].into())
                .or_default()
                .insert(key, entry);
        }
        let importing = self.legacy_directory.is_some();
        let mut prefixes: BTreeSet<_> = pending.keys().cloned().collect();
        if importing {
            prefixes.extend(self.legacy_keys.keys().cloned());
            if self.directory.is_dir() {
                for entry in fs::read_dir(&self.directory)? {
                    let name = entry?.file_name().to_string_lossy().into_owned();
                    if (name.len() == SHARD_PREFIX_LEN + JSON_SUFFIX.len()
                        && name.ends_with(JSON_SUFFIX)
                        || name.len() == SHARD_PREFIX_LEN + JSON_BACKUP_SUFFIX.len()
                            && name.ends_with(JSON_BACKUP_SUFFIX))
                        && name.as_bytes()[..SHARD_PREFIX_LEN]
                            .iter()
                            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
                    {
                        prefixes.insert(name[..SHARD_PREFIX_LEN].to_owned());
                    }
                }
            }
        }
        self.clear_cache();
        let mut entry_count = 0;
        for prefix in prefixes {
            let mut values = self.read_shard(&prefix)?;
            values.extend(pending.remove(&prefix).unwrap_or_default());
            let shard = MemoryShard {
                schema_version: MEMORY_SHARD_SCHEMA_VERSION,
                entries: values,
            };
            write_json_compact(
                &self.directory.join(format!("{prefix}{JSON_SUFFIX}")),
                &shard,
            )?;
            entry_count += shard.entries.len();
        }
        if importing {
            write_json(
                &self.directory.join(LEGACY_IMPORT_MARKER_FILE),
                &json!({"schemaVersion":LEGACY_IMPORT_SCHEMA_VERSION,"entryCount":entry_count}),
            )?;
            self.legacy_directory = None;
            self.legacy_keys.clear();
        }
        Ok(())
    }
}

pub fn valid_key(value: &str) -> bool {
    value.len() == SHA256_HEX_LEN
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum TranslationOrigin {
    Automatic,
    Manual,
    #[default]
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TranslationEdit {
    pub source_signature: String,
    pub language: String,
    pub text: String,
    pub reviewed: bool,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retranslation_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_generated: bool,
    #[serde(default)]
    pub origin: TranslationOrigin,
}
impl TranslationEdit {
    pub fn new(unit: &TranslationUnit, language: &str, text: String, reviewed: bool) -> Self {
        Self {
            source_signature: source_signature(unit),
            language: language.into(),
            text,
            reviewed,
            updated_at: now(),
            retranslation_id: None,
            is_generated: false,
            origin: TranslationOrigin::Manual,
        }
    }
    pub fn matches(&self, unit: &TranslationUnit, language: &str) -> bool {
        self.language == language && self.source_signature == source_signature(unit)
    }
    /// Generated records predate explicit origin metadata and have known automatic provenance.
    pub fn origin(&self) -> TranslationOrigin {
        if self.is_generated {
            TranslationOrigin::Automatic
        } else {
            self.origin
        }
    }
}

pub(crate) fn valid_edit(id: &str, edit: &TranslationEdit) -> bool {
    !id.trim().is_empty() && valid_key(&edit.source_signature) && !edit.language.trim().is_empty()
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranslationEdits {
    #[serde(default, skip_serializing_if = "is_zero")]
    pub revision: u64,
    pub schema_version: u32,
    pub entries: BTreeMap<String, TranslationEdit>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub candidates: BTreeMap<String, TranslationEdit>,
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, Value>,
}
impl Default for TranslationEdits {
    fn default() -> Self {
        Self {
            revision: 0,
            schema_version: EDITS_SCHEMA_VERSION,
            entries: BTreeMap::new(),
            candidates: BTreeMap::new(),
            extra: BTreeMap::new(),
        }
    }
}
impl TranslationEdits {
    pub fn load(directory: &Path) -> Result<Self, StorageError> {
        crate::edits::load_edits(directory).map(|(edits, _)| edits)
    }
    pub(crate) fn load_snapshot(directory: &Path) -> Result<Self, StorageError> {
        let path = directory.join(EDITS_SNAPSHOT_FILE);
        let value = if path.exists() {
            read_json(&path)?
        } else {
            Self::default()
        };
        if value.schema_version != EDITS_SCHEMA_VERSION
            || value
                .entries
                .iter()
                .chain(&value.candidates)
                .any(|(key, entry)| !valid_edit(key, entry))
        {
            return Err(StorageError::Invalid(
                format!("校对记录格式无效，请保留 {EDITS_SNAPSHOT_FILE} 检查"),
            ));
        }
        Ok(value)
    }
    pub fn find(&self, unit: &TranslationUnit, language: &str) -> Option<&TranslationEdit> {
        self.entries
            .get(&unit.id)
            .filter(|edit| edit.matches(unit, language))
    }
    pub fn candidate(&self, unit: &TranslationUnit, language: &str) -> Option<&TranslationEdit> {
        self.candidates
            .get(&unit.id)
            .filter(|edit| edit.matches(unit, language))
    }
    pub fn save(&self, directory: &Path) -> Result<(), StorageError> {
        Ok(write_json_compact(
            &directory.join(EDITS_SNAPSHOT_FILE),
            self,
        )?)
    }
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

pub fn read_recoverable<T: serde::de::DeserializeOwned>(
    path: &Path,
) -> Result<Option<T>, StorageError> {
    let backup = PathBuf::from(format!("{}{BACKUP_SUFFIX}", path.display()));
    if path.is_file() {
        match read_json(path) {
            Ok(value) => return Ok(Some(value)),
            Err(error) => {
                if backup.is_file() {
                    return Ok(Some(read_json(&backup)?));
                }
                return Err(error.into());
            }
        }
    }
    if backup.is_file() {
        return Ok(Some(read_json(&backup)?));
    }
    Ok(None)
}

/// RFC3339 UTC timestamps remain readable by the existing DateTimeOffset contracts.
pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn unit(source: &str, context: &str) -> TranslationUnit {
        TranslationUnit {
            id: "1".into(),
            resource_path: "story".into(),
            locator: "1".into(),
            source_text: source.into(),
            context: context.into(),
            speaker: None,
            kind: "dialogue".into(),
            protected_tokens: None,
            shared_text_group: None,
        }
    }
    #[test]
    fn indexed_terms_preserve_overlaps_field_boundaries_and_utf16_key_order() {
        let mut policy = TranslationPolicy::default();
        for i in 0..100 {
            policy
                .terminology
                .insert(format!("unused-{i}"), i.to_string());
        }
        for source in [
            "朝",
            "明日の朝",
            "明日",
            "美咲",
            "美",
            "ab",
            "AB",
            "𐀀",
            "\u{e000}",
            "朝駅",
            "駅美",
            "story",
        ] {
            policy
                .terminology
                .insert(source.into(), format!("訳 {source}"));
        }
        let mut first = unit("[[LOUD]]明日の朝、明日の朝", "駅");
        first.speaker = Some("美咲".into());
        first.protected_tokens = Some(vec!["[[LOUD]]".into()]);
        for term in ["朝", "駅", "美咲", ""] {
            assert!(first.contains_term(term));
        }
        for term in ["朝駅", "駅美", "story", "loud"] {
            assert!(!first.contains_term(term));
        }
        let units = [
            first,
            unit("ab 𐀀、\u{e000}", "明日"),
            unit("none", ""),
            unit(&format!("{}美咲", "朝".repeat(1000)), "明日"),
        ];
        let indexed = policy.clone().prepare(1000);
        let literal = policy.clone().prepare(1);
        assert!(indexed.matcher.is_some());
        assert!(literal.matcher.is_none());
        for unit in &units {
            assert_eq!(indexed.memory_key(unit), memory_key(unit, &policy));
        }
        let found = indexed.batch_terms(&units);
        assert_eq!(found, literal.batch_terms(&units));
        assert_eq!(found.len(), 8);
        for missing in ["AB", "朝駅", "駅美", "story"] {
            assert!(!found.contains_key(missing));
        }

        policy.terminology.insert(String::new(), "legacy".into());
        let empty_term = policy.clone().prepare(1000);
        assert!(empty_term.matcher.is_none());
        assert!(!empty_term.batch_terms(&units).contains_key(""));
        assert_eq!(
            empty_term.memory_key(&units[0]),
            memory_key(&units[0], &policy)
        );
    }

    #[test]
    fn identity_hashes_append_distinct_tokens_in_legacy_utf16_order() {
        let mut row = unit("[[LOUD]] hello", "scene");
        let policy = TranslationPolicy::default();
        let source = source_signature(&row);
        let key = memory_key(&row, &policy);
        row.protected_tokens = Some(vec![]);
        assert_eq!(source_signature(&row), source);
        assert_eq!(memory_key(&row, &policy), key);

        row.protected_tokens = Some(["\u{e000}", "𐀀", "\"\\\n", "𐀀"].map(str::to_owned).to_vec());
        let suffix = r#""\u0022\\\n","\uD800\uDC00","\uE000""#;
        let protected =
            |value: Value| hash_text(&format!("{}\nprotected:[{suffix}]", legacy_json(&value)));
        assert_eq!(
            source_signature(&row),
            protected(
                json!({"SourceText":"[[LOUD]] hello","Context":"scene","Speaker":null,"Kind":"dialogue"})
            )
        );
        assert_eq!(
            memory_key(&row, &policy),
            protected(json!({
                "SourceText":"[[LOUD]] hello","Context":"scene","Speaker":null,"Kind":"dialogue",
                "TargetLanguage":policy.target_language,"Style":"","Version":"1\nbracket-emphasis-1","Terms":[],
            }))
        );
    }

    #[test]
    fn source_signature_matches_dotnet_fixture() {
        assert_eq!(
            source_signature(&unit("He said \"你好\" + <b>x</b> 😀", "场景")),
            "e7222a0c4862a9f7e1c277d8f976d5ac759da7275898e5814b63bb5d975bce2a"
        );
    }
    fn memory_entry(unit: &TranslationUnit, translation: &str) -> MemoryEntry {
        MemoryEntry {
            key: None,
            source_text: unit.source_text.clone(),
            context: unit.context.clone(),
            translation: translation.into(),
            provider: "fixture".into(),
            created_at: now(),
        }
    }

    #[test]
    fn batch_commit_preserves_unloaded_records_and_recovers_backup_shards() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("memory");
        let policy = TranslationPolicy::default();
        let first = unit("hello", "scene");
        let key = memory_key(&first, &policy);
        let other_key = format!("{}{}", &key[..2], "0".repeat(62));
        let path = directory.join(format!("{}.json", &key[..2]));
        let backup = path.with_extension("json.bak");
        write_json(
            &backup,
            &MemoryShard {
                schema_version: 2,
                entries: BTreeMap::from([
                    (key.clone(), memory_entry(&first, "旧译文")),
                    (
                        other_key.clone(),
                        memory_entry(&unit("other", "scene"), "其他译文"),
                    ),
                ]),
            },
        )
        .unwrap();
        let mut memory = TranslationMemory::load(directory, None).unwrap();
        memory
            .store_batch(vec![(key.clone(), memory_entry(&first, "新译文"))])
            .unwrap();
        let saved: MemoryShard = read_json(&path).unwrap();
        assert_eq!(saved.entries[&other_key].translation, "其他译文");
        assert_eq!(memory.find(&first, &policy).unwrap(), Some("新译文"));

        // A writer must merge the latest file even if this reader has already cached the prefix.
        let mut changed = saved;
        changed.entries.get_mut(&other_key).unwrap().translation = "外部更新".into();
        write_json(&path, &changed).unwrap();
        memory
            .store_batch(vec![(key, memory_entry(&first, "再次更新"))])
            .unwrap();
        let saved: MemoryShard = read_json(&path).unwrap();
        assert_eq!(saved.entries[&other_key].translation, "外部更新");
    }

    #[test]
    fn lazy_legacy_import_keeps_modern_values_and_migrates_unread_records() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("memory");
        let legacy = root.path().join("legacy");
        let policy = TranslationPolicy::default();
        let units = [unit("hello", "scene"), unit("bye", "scene")];
        let keys: Vec<_> = units.iter().map(|unit| memory_key(unit, &policy)).collect();
        for (unit, key) in units.iter().zip(&keys) {
            let mut entry = memory_entry(unit, "旧版译文");
            entry.key = Some(key.clone());
            write_json(&legacy.join(format!("{key}.json")), &entry).unwrap();
        }
        let mut modern = TranslationMemory::load(directory.clone(), None).unwrap();
        modern
            .store_batch(vec![(keys[0].clone(), memory_entry(&units[0], "新版译文"))])
            .unwrap();
        let mut memory = TranslationMemory::load(directory.clone(), Some(&legacy)).unwrap();
        assert_eq!(memory.find(&units[0], &policy).unwrap(), Some("新版译文"));
        assert!(!directory.join(".legacy-import.json").exists());
        memory.store_batch(vec![]).unwrap();
        fs::remove_dir_all(&legacy).unwrap();
        let mut reopened = TranslationMemory::load(directory.clone(), Some(&legacy)).unwrap();
        assert_eq!(reopened.find(&units[1], &policy).unwrap(), Some("旧版译文"));
        let marker: Value = read_json(&directory.join(".legacy-import.json")).unwrap();
        assert_eq!(marker["entryCount"], 2);
    }

    #[test]
    fn emphasis_keys_only_consider_complete_ascii_letter_groups() {
        let policy = TranslationPolicy::default();
        for (text, expected) in [
            ("[LOUD] [通用] [[]] [[A1]] [[a b]] [[x", false),
            ("[[outer[[INNER]]", false),
            ("前[[A1]][[LOUD]]後", true),
            ("[[a]][[B]][[c]]", true),
        ] {
            let row = unit(text, "scene");
            assert_eq!(
                memory_key(&row, &policy),
                key_with_emphasis(&row, &policy, expected),
                "{text}"
            );
        }
    }

    #[test]
    fn lazy_lookup_preserves_emphasis_fallback_and_reports_requested_corruption() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("memory");
        let policy = TranslationPolicy::default();
        let unit = unit("[[LOUD]] hello [[there]]", "scene");
        let old_key = key_with_emphasis(&unit, &policy, false);
        let new_key = memory_key(&unit, &policy);
        let mut memory = TranslationMemory::load(directory.clone(), None).unwrap();
        memory
            .store_batch(vec![(old_key.clone(), memory_entry(&unit, "大声：你好"))])
            .unwrap();
        assert_eq!(memory.find(&unit, &policy).unwrap(), Some("大声：你好"));
        for untranslated in ["[[LOUD]]你好", "大声：你好[[there]]"] {
            memory
                .store_batch(vec![(old_key.clone(), memory_entry(&unit, untranslated))])
                .unwrap();
            assert_eq!(memory.find(&unit, &policy).unwrap(), None);
        }
        memory
            .store_batch(vec![(new_key.clone(), memory_entry(&unit, "新规则译文"))])
            .unwrap();
        assert_eq!(memory.find(&unit, &policy).unwrap(), Some("新规则译文"));
        fs::write(
            directory.join(format!("{}.json", &new_key[..2])),
            b"invalid JSON",
        )
        .unwrap();
        let mut reopened = TranslationMemory::load(directory, None).unwrap();
        assert!(reopened.find(&unit, &policy).is_err());
    }

    #[test]
    fn reads_v1_v2_shards_and_legacy_edits_without_changing_identity() {
        let directory = tempfile::tempdir().unwrap();
        let unit = unit("hello", "scene");
        let policy = TranslationPolicy {
            style: "natural".into(),
            ..Default::default()
        };
        let key = "e8fcbdd30f06267f147df4305bb2e15db671a429d9b977ff5fa8b1677887ffe8";
        let entry = MemoryEntry {
            key: Some(key.into()),
            source_text: unit.source_text.clone(),
            context: unit.context.clone(),
            translation: "你好".into(),
            provider: "old".into(),
            created_at: "2026-01-01T00:00:00Z".into(),
        };
        write_json(
            &directory
                .path()
                .join("memory")
                .join(format!("{}.json", &key[..2])),
            &MemoryShard {
                schema_version: 1,
                entries: BTreeMap::from([(key.into(), entry)]),
            },
        )
        .unwrap();
        let mut memory = TranslationMemory::load(directory.path().join("memory"), None).unwrap();
        assert_eq!(memory.find(&unit, &policy).unwrap(), Some("你好"));
        let mut edits = TranslationEdits::default();
        edits.entries.insert(
            unit.id.clone(),
            TranslationEdit::new(&unit, &policy.target_language, "您好".into(), true),
        );
        edits.save(directory.path()).unwrap();
        assert_eq!(
            TranslationEdits::load(directory.path())
                .unwrap()
                .find(&unit, &policy.target_language)
                .unwrap()
                .text,
            "您好"
        );
    }
}
