//! Text-specific evidence from adapter failures, including legacy diagnostics.
use std::collections::{BTreeMap, HashSet};

use gamel10n_translation::ValidationIssue;

#[derive(Default)]
pub struct PatchFailureEvidence<'a> {
    failed_unit_ids: HashSet<&'a str>,
    rejected_characters: HashSet<char>,
}

impl<'a> PatchFailureEvidence<'a> {
    /// Collects text-specific evidence from adapter diagnostics and validation issues.
    pub fn from_diagnostics(
        message: &str,
        issues: &'a [ValidationIssue],
        translations: &'a BTreeMap<String, String>,
    ) -> Self {
        let mut evidence = Self::default();
        if issues.is_empty() {
            evidence.diagnostic(message, translations);
        } else {
            for issue in issues {
                if let Some(id) = &issue.unit_id {
                    evidence.failed_unit_ids.insert(id);
                } else {
                    evidence.diagnostic(&issue.message, translations);
                }
            }
        }
        evidence
    }

    pub fn is_empty(&self) -> bool {
        self.failed_unit_ids.is_empty() && self.rejected_characters.is_empty()
    }

    pub fn matches(&self, unit_id: &str, text: &str) -> bool {
        self.failed_unit_ids.contains(unit_id)
            || (!self.rejected_characters.is_empty()
                && text.chars().any(|c| self.rejected_characters.contains(&c)))
    }

    fn diagnostic(&mut self, message: &str, translations: &'a BTreeMap<String, String>) {
        let mut has_id = false;
        for value in message.split("unitId=").skip(1) {
            if let Some(Ok(id)) = serde_json::Deserializer::from_str(value.trim_start())
                .into_iter::<String>()
                .next()
            {
                has_id = true;
                if let Some((key, _)) = translations.get_key_value(&id) {
                    self.failed_unit_ids.insert(key);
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
                self.failed_unit_ids.insert(id);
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
                self.rejected_characters.insert(ch);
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
            self.rejected_characters.extend(ch);
        }
    }
}

fn hexadecimal_char(hex: &str) -> Option<char> {
    u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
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
            let evidence = PatchFailureEvidence::from_diagnostics(message, &[], &translations);
            assert_eq!(evidence.failed_unit_ids, HashSet::from(["scene:10"]));
            assert!(evidence.rejected_characters.is_empty());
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
            let evidence = PatchFailureEvidence::from_diagnostics(message, &[], &translations);
            assert_eq!(
                evidence.rejected_characters,
                expected.into_iter().collect(),
                "{message}"
            );
        }
    }
}
