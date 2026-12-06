use std::collections::{BTreeMap, HashSet};

use gamel10n_translation::{TranslationUnit, ValidationIssue};

/// Limit the task record and the initial workbench selection for widespread errors.
const MAX_LOCATED_UNITS: usize = 100;

#[derive(Default)]
struct Evidence<'a> {
    ids: HashSet<&'a str>,
    characters: HashSet<char>,
}

impl<'a> Evidence<'a> {
    fn diagnostic(&mut self, message: &str, translations: &'a BTreeMap<String, String>) {
        let mut has_id = false;
        for value in message.split("unitId=").skip(1) {
            if let Some(Ok(id)) = serde_json::Deserializer::from_str(value.trim_start())
                .into_iter::<String>()
                .next()
            {
                has_id = true;
                if let Some((key, _)) = translations.get_key_value(&id) {
                    self.ids.insert(key);
                }
            }
        }
        if has_id {
            return;
        }
        // Legacy adapters often include a resource-qualified ID directly in the error.
        for token in message.split(|c: char| {
            c.is_whitespace() || "，。：；、！？「」【】()（）[]{}\"'=,;".contains(c)
        }) {
            let token = token.trim_end_matches(['.', ':']);
            if token.contains([':', '/', '#'])
                && let Some((id, _)) = translations.get_key_value(token)
            {
                has_id = true;
                self.ids.insert(id);
            }
        }
        if has_id {
            return;
        }
        for (pos, _) in message.match_indices("U+") {
            let tail = &message[pos + 2..];
            let end = tail.bytes().take_while(u8::is_ascii_hexdigit).count();
            let before = message[..pos].trim_end();
            let after = tail[end..].trim_start();
            if (4..=6).contains(&end)
                && !tail[end..].starts_with(|c: char| c.is_ascii_alphanumeric())
                && !["..", "-", "–", "—", "~", "～", "至"]
                    .iter()
                    .any(|sep| before.ends_with(sep) || after.starts_with(sep))
                && let Some(ch) = hexadecimal_char(&tail[..end])
            {
                self.characters.insert(ch);
            }
        }
        // Python repr uses \x, \u or \U for the rejected character in a codec error.
        if let Some((_, tail)) = message.split_once("can't encode character '")
            && let Some((repr, _)) = tail.split_once('\'')
        {
            let ch = if let Some(hex) = repr
                .strip_prefix("\\u")
                .or_else(|| repr.strip_prefix("\\U"))
                .or_else(|| repr.strip_prefix("\\x"))
            {
                hexadecimal_char(hex)
            } else {
                let mut chars = repr.chars();
                chars.next().filter(|_| chars.next().is_none())
            };
            self.characters.extend(ch);
        }
    }
}

fn hexadecimal_char(hex: &str) -> Option<char> {
    u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
}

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
    let mut evidence = Evidence::default();
    if issues.is_empty() {
        evidence.diagnostic(message, translations);
    } else {
        for issue in issues {
            if let Some(id) = &issue.unit_id {
                evidence.ids.insert(id);
            } else {
                evidence.diagnostic(&issue.message, translations);
            }
        }
    }
    let mut located = LocatedUnits::default();
    if evidence.ids.is_empty() && evidence.characters.is_empty() {
        return located;
    }
    for unit in units {
        let Some(text) = translations.get(&unit.id) else {
            continue;
        };
        if !evidence.ids.contains(unit.id.as_str())
            && (evidence.characters.is_empty()
                || !text.chars().any(|c| evidence.characters.contains(&c)))
        {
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
    fn unit_identifiers_take_precedence_over_shared_characters() {
        let translations = BTreeMap::from([
            ("scene:1".into(), "译직".into()),
            ("scene:10".into(), "另一句직".into()),
        ]);
        for message in [
            r#"length exceeded unitId="scene:10" U+C9C1"#,
            "回填失败：scene:10。缺字 U+C9C1",
        ] {
            let mut evidence = Evidence::default();
            evidence.diagnostic(message, &translations);
            assert_eq!(evidence.ids, HashSet::from(["scene:10"]));
            assert!(evidence.characters.is_empty());
        }
    }

    #[test]
    fn codec_diagnostics_locate_characters_without_matching_lengths_or_unicode_ranges() {
        let translations = BTreeMap::new();
        for (message, expected) in [
            (
                r"UnicodeEncodeError: 'cp932' codec can't encode character '\uc9c1' in position 1",
                Some('직'),
            ),
            ("字库缺字 U+1F600", Some('😀')),
            ("missing glyph U+C9C1 in font SimSun", Some('직')),
            ("字库码位 U+4E00 .. U+9FFF 已满", None),
            ("resource length 61727 exceeds capacity", None),
            ("unsupported codepoint U+110000", None),
        ] {
            let mut evidence = Evidence::default();
            evidence.diagnostic(message, &translations);
            assert_eq!(
                evidence.characters,
                expected.into_iter().collect(),
                "{message}"
            );
        }
    }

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
