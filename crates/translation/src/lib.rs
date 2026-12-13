//! Shared text contracts and file primitives, independent of engines and desktop UI.
#![forbid(unsafe_code)]

pub mod compatibility;
pub mod edits;
pub mod execution;
pub mod files;
pub mod provider;
pub mod storage;
pub mod text;

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const DEFAULT_UNIT_KIND: &str = "dialogue";

/// Text identity and context shared by extraction, translation, and proofreading.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TranslationUnit {
    pub id: String,
    pub resource_path: String,
    pub locator: String,
    pub source_text: String,
    pub context: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
    #[serde(default = "dialogue")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protected_tokens: Option<Vec<String>>,
    /// Stable resource-local identity of a physical text field referenced by multiple units.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_text_group: Option<String>,
}

impl TranslationUnit {
    fn terminology_fields(&self) -> impl Iterator<Item = &str> {
        [self.source_text.as_str(), self.context.as_str()]
            .into_iter()
            .chain(self.speaker.as_deref())
    }

    /// Match each field separately using the same literal search as translation memory.
    /// Callers that exclude empty glossary keys must skip them before matching.
    pub fn contains_term(&self, term: &str) -> bool {
        self.terminology_fields().any(|field| field.contains(term))
    }
}

fn dialogue() -> String {
    DEFAULT_UNIT_KIND.into()
}

/// Provider-reported cache tokens are part of input tokens, never additional usage.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub estimated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_tokens: Option<u64>,
}

impl TokenUsage {
    /// Keep an unreported cache count distinct from an explicit zero.
    pub fn accumulate(&mut self, usage: &Self) {
        self.input_tokens = self.input_tokens.saturating_add(usage.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(usage.output_tokens);
        self.estimated |= usage.estimated;
        if let Some(cached) = usage.cached_tokens {
            self.cached_tokens = Some(self.cached_tokens.unwrap_or(0).saturating_add(cached));
        }
    }

    pub fn total_tokens(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidationIssue {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidationResult {
    pub passed: bool,
    pub issues: Vec<ValidationIssue>,
    pub runtime_status: String,
}

impl ValidationResult {
    /// Summarizes validation failures while retaining the complete issues in the report.
    pub fn issue_summary(&self) -> String {
        const SAMPLE_COUNT: usize = 3;
        const MESSAGE_CHARS: usize = 240;
        if self.issues.is_empty() {
            return "未提供具体失败原因。".into();
        }
        let samples = self
            .issues
            .iter()
            .take(SAMPLE_COUNT)
            .map(|issue| {
                let mut chars = issue.message.chars();
                let mut sample: String = chars
                    .by_ref()
                    .take(MESSAGE_CHARS)
                    .map(|c| if c.is_control() { ' ' } else { c })
                    .collect();
                if chars.next().is_some() {
                    sample.push('…');
                }
                sample
            })
            .collect::<Vec<_>>()
            .join("；");
        let truncated = if self.issues.len() > SAMPLE_COUNT {
            format!("（仅列前 {SAMPLE_COUNT} 项）")
        } else {
            String::new()
        };
        format!("共 {} 项问题{truncated}：{samples}", self.issues.len(),)
    }
}

#[derive(Debug, Error)]
pub enum TextError {
    #[error("提取结果没有可处理的文本。")]
    EmptyExtraction,
    #[error("提取结果包含空文本或缺少文本 ID：{0}")]
    EmptyUnit(String),
    #[error("提取结果包含重复的文本 ID：{0}")]
    DuplicateId(String),
    #[error("共享文本字段声明无效：{0}")]
    InvalidSharedText(String),
    #[error("共享文本字段的译文不一致：{message}")]
    ConflictingSharedText {
        /// Positions in the extraction used to construct the shared groups.
        indices: [usize; 2],
        message: String,
    },
}

/// Groups only explicit aliases of the same stored text field, scoped to each resource.
pub struct SharedTextGroups<'a> {
    units: &'a [TranslationUnit],
    canonical: Vec<usize>,
    groups: BTreeMap<usize, Vec<usize>>,
}

impl<'a> SharedTextGroups<'a> {
    pub fn new(units: &'a [TranslationUnit]) -> Result<Self, TextError> {
        let mut canonical = (0..units.len()).collect::<Vec<_>>();
        let mut first = HashMap::new();
        let mut groups = BTreeMap::<usize, Vec<usize>>::new();
        for (index, unit) in units.iter().enumerate() {
            let Some(group) = unit.shared_text_group.as_deref() else {
                continue;
            };
            if group.trim().is_empty() {
                return Err(TextError::InvalidSharedText(unit.id.clone()));
            }
            let representative = *first
                .entry((unit.resource_path.as_str(), group))
                .or_insert(index);
            canonical[index] = representative;
            if index != representative {
                let original = &units[representative];
                if unit.source_text != original.source_text
                    || unit.protected_tokens.as_deref().unwrap_or_default()
                        != original.protected_tokens.as_deref().unwrap_or_default()
                {
                    return Err(TextError::InvalidSharedText(format!(
                        "{} · {}（{} / {}）原文或保护标记不一致",
                        unit.resource_path, group, original.id, unit.id
                    )));
                }
                groups
                    .entry(representative)
                    .or_insert_with(|| vec![representative])
                    .push(index);
            }
        }
        Ok(Self {
            units,
            canonical,
            groups,
        })
    }

    pub fn canonical_index(&self, index: usize) -> usize {
        self.canonical[index]
    }

    pub fn members(&self, index: usize) -> &[usize] {
        let representative = self.canonical_index(index);
        self.groups.get(&representative).map_or_else(
            || std::slice::from_ref(&self.canonical[index]),
            Vec::as_slice,
        )
    }

    /// Applies an explicit translation to every alias, preserving existing values on conflict.
    pub fn expand_translations(
        &self,
        translations: &mut BTreeMap<String, String>,
    ) -> Result<Vec<String>, TextError> {
        let mut additions = Vec::new();
        for members in self.groups.values() {
            let mut chosen: Option<(usize, &String)> = None;
            for &index in members {
                let unit = &self.units[index];
                if let Some(text) = translations.get(&unit.id) {
                    if let Some((other, value)) = chosen {
                        if value != text {
                            let original = &self.units[other];
                            return Err(TextError::ConflictingSharedText {
                                indices: [other, index],
                                message: format!(
                                    "{} · {}（{}）与 {}（{}）",
                                    unit.resource_path, original.locator, original.id,
                                    unit.locator, unit.id
                                ),
                            });
                        }
                    } else {
                        chosen = Some((index, text));
                    }
                }
            }
            if let Some((_, text)) = chosen {
                additions.extend(
                    members
                        .iter()
                        .filter(|&&index| !translations.contains_key(&self.units[index].id))
                        .map(|&index| (index, text.clone())),
                );
            }
        }
        additions.sort_unstable_by_key(|(index, _)| *index);
        let mut inserted = Vec::with_capacity(additions.len());
        for (index, text) in additions {
            let id = &self.units[index].id;
            translations.insert(id.clone(), text);
            inserted.push(id.clone());
        }
        Ok(inserted)
    }
}

/// Rejects ambiguous identities before any translation or result is committed.
pub fn validate_units(units: &[TranslationUnit]) -> Result<(), TextError> {
    if units.is_empty() {
        return Err(TextError::EmptyExtraction);
    }
    let mut ids = HashSet::with_capacity(units.len());
    for unit in units {
        if unit.id.trim().is_empty() || unit.source_text.trim().is_empty() {
            return Err(TextError::EmptyUnit(unit.locator.clone()));
        }
        if !ids.insert(unit.id.as_str()) {
            return Err(TextError::DuplicateId(unit.id.clone()));
        }
    }
    if units.iter().any(|unit| unit.shared_text_group.is_some()) {
        SharedTextGroups::new(units)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_usage_preserves_missing_cache_counts_and_saturates_provider_totals() {
        let mut total = TokenUsage::default();
        total.accumulate(&TokenUsage {
            input_tokens: 3,
            estimated: true,
            ..Default::default()
        });
        assert_eq!(total.cached_tokens, None);
        total.accumulate(&TokenUsage {
            input_tokens: 7,
            output_tokens: 2,
            cached_tokens: Some(0),
            estimated: false,
        });
        total.accumulate(&TokenUsage::default());
        assert_eq!(total.cached_tokens, Some(0));
        assert_eq!(total.total_tokens(), 12);
        assert!(total.estimated);
        let maximum = TokenUsage {
            input_tokens: u64::MAX,
            output_tokens: u64::MAX,
            cached_tokens: Some(u64::MAX),
            estimated: false,
        };
        total.accumulate(&maximum);
        total.accumulate(&maximum);
        assert_eq!(total.input_tokens, u64::MAX);
        assert_eq!(total.output_tokens, u64::MAX);
        assert_eq!(total.cached_tokens, Some(u64::MAX));
        assert_eq!(total.total_tokens(), u64::MAX);
    }

    #[test]
    fn validation_issue_summary_bounds_individual_messages() {
        let validation = ValidationResult {
            passed: false,
            issues: vec![ValidationIssue {
                code: "invalid-data".into(),
                message: "错误\n".repeat(10000),
                unit_id: None,
            }],
            runtime_status: "not-tested".into(),
        };
        let summary = validation.issue_summary();
        assert!(summary.starts_with("共 1 项问题："));
        assert!(summary.ends_with('…'));
        assert!(summary.chars().count() < 300);
        assert_eq!(summary.lines().count(), 1);
        assert_eq!(validation.issues[0].message.chars().count(), 30000);
    }

    #[test]
    fn failed_validation_without_issues_has_a_reason() {
        let validation = ValidationResult {
            passed: false,
            issues: Vec::new(),
            runtime_status: "not-tested".into(),
        };
        assert_eq!(validation.issue_summary(), "未提供具体失败原因。");
    }
}
