use std::collections::BTreeMap;

use gamel10n_engines::PatchFailureEvidence;

use gamel10n_translation::{TranslationUnit, ValidationIssue};

/// Limit the task record and the initial workbench selection for widespread errors.
const MAX_LOCATED_UNITS: usize = 100;

#[derive(Default)]
pub(crate) struct LocatedUnits {
    ids: Vec<String>,
    count: usize,
    example: String,
}

impl LocatedUnits {
    pub fn count(&self) -> usize {
        self.count
    }

    pub fn add(&mut self, unit: &TranslationUnit, text: &str) {
        if self.ids.is_empty() {
            self.example = format!(
                "{}　原文「{}」　译文「{}」",
                unit.id,
                excerpt(&unit.source_text),
                excerpt(text)
            );
        }
        self.count += 1;
        if self.ids.len() < MAX_LOCATED_UNITS {
            self.ids.push(unit.id.clone());
        }
    }

    pub fn attach(self, source: crate::CoreError) -> crate::CoreError {
        if self.ids.is_empty() {
            return source;
        }
        let limit = if self.count > self.ids.len() {
            format!("（可定位前 {} 条）", self.ids.len())
        } else {
            String::new()
        };
        crate::CoreError::PatchTextLocation {
            source: Box::new(source),
            location: format!(
                "本次补丁中与报错关联的译文共 {} 条{limit}。{}",
                self.count, self.example
            ),
            unit_ids: self.ids,
        }
    }
}

pub(crate) fn locate(
    message: &str,
    issues: &[ValidationIssue],
    translations: &BTreeMap<String, String>,
    units: &[TranslationUnit],
) -> LocatedUnits {
    let evidence = PatchFailureEvidence::from_diagnostics(message, issues, translations);
    let mut located = LocatedUnits::default();
    if evidence.is_empty() {
        return located;
    }
    for unit in units {
        let Some(text) = translations.get(&unit.id) else {
            continue;
        };
        if !evidence.matches(&unit.id, text) {
            continue;
        }
        located.add(unit, text);
    }
    located
}

fn excerpt(text: &str) -> String {
    let mut chars = text.chars();
    let mut sample: String = chars
        .by_ref()
        .take(64)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if chars.next().is_some() {
        sample.push('…');
    }
    sample
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glyph_matches_only_count_submitted_units_and_bound_the_task_record() {
        let units: Vec<_> = (0..MAX_LOCATED_UNITS + 2)
            .map(|i| TranslationUnit {
                id: i.to_string(),
                source_text: "직".into(),
                resource_path: "story".into(),
                locator: i.to_string(),
                context: String::new(),
                speaker: None,
                kind: "dialogue".into(),
                protected_tokens: None,
                shared_text_group: None,
            })
            .collect();
        let translations = units
            .iter()
            .skip(1)
            .map(|unit| (unit.id.clone(), "译직".into()))
            .collect();
        let located = locate("missing glyph U+C9C1", &[], &translations, &units);
        assert_eq!(located.count(), MAX_LOCATED_UNITS + 1);
        assert_eq!(located.ids.len(), MAX_LOCATED_UNITS);
        assert_eq!(located.ids[0], "1");
    }
}
