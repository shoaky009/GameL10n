//! Protects resource syntax before model calls and validates restored translations.

use crate::{TranslationUnit, ValidationIssue};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    fmt::Write as _,
    sync::LazyLock,
};

pub(crate) const DOUBLE_BRACKET_OPEN: &str = "[[";
pub(crate) const DOUBLE_BRACKET_CLOSE: &str = "]]";
pub const ISSUE_PLACEHOLDER_MISMATCH: &str = "placeholder-mismatch";
pub const ISSUE_UNENCODABLE_TRANSLATION: &str = "unencodable-translation";
const HEAVENLY_STEMS: [char; 10] = ['甲', '乙', '丙', '丁', '戊', '己', '庚', '辛', '壬', '癸'];

/// The character repertoire of a script writer with a fixed output encoding.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum FixedOutputEncoding {
    Cp932,
}

impl FixedOutputEncoding {
    pub fn label(self) -> &'static str {
        match self {
            Self::Cp932 => "CP932",
        }
    }

    fn can_encode_character(self, character: char) -> bool {
        // Each bit represents one BMP codepoint, least significant bit first.
        // The set contains the CP932 characters whose encoding round-trips exactly.
        // This excludes the six extra aliases accepted by Python's cp932 encoder
        // and matches the 9,402 characters accepted by .NET's strict CP932 encoder.
        // Regenerate with scripts/generate-cp932-repertoire.py.
        const CP932: &[u8; 8192] = include_bytes!("../resources/cp932-roundtrip.bin");
        match self {
            Self::Cp932 => {
                let codepoint = character as usize;
                codepoint <= 0xFFFF && CP932[codepoint / 8] & (1 << (codepoint % 8)) != 0
            }
        }
    }

    pub fn can_encode(self, text: &str) -> bool {
        text.chars()
            .all(|character| self.can_encode_character(character))
    }

    /// Returns true only for languages with a representative incompatible sample.
    pub fn incompatible_with_language(self, language: &str) -> bool {
        let language = language.trim().to_ascii_lowercase().replace('_', "-");
        let chinese = matches!(language.as_str(),
            "中文" | "简体中文" | "繁体中文" | "簡體中文" | "繁體中文"
            | "中文（简体）" | "中文（繁体）" | "中文(简体)" | "中文(繁体)"
            | "中文（簡體）" | "中文（繁體）" | "中文(簡體)" | "中文(繁體)"
            | "汉语" | "漢語" | "chinese" | "simplified chinese" | "traditional chinese"
            | "chinese (simplified)" | "chinese (traditional)" | "zh" | "zh-cn" | "zh-sg"
            | "zh-tw" | "zh-hk" | "zh-mo" | "zh-hans" | "zh-hant"
        ) || language.starts_with("zh-hans-") || language.starts_with("zh-hant-");
        chinese && !self.can_encode("这是一个中文翻译。這是一個中文譯文。")
    }

    pub fn validate(self, unit: &TranslationUnit, translated: &str) -> Option<ValidationIssue> {
        const MAX_EXAMPLES: usize = 8;
        let mut unsupported = Vec::new();
        for character in translated
            .chars()
            .filter(|&character| !self.can_encode_character(character))
        {
            if !unsupported.contains(&character) {
                unsupported.push(character);
                if unsupported.len() > MAX_EXAMPLES {
                    break;
                }
            }
        }
        if unsupported.is_empty() {
            return None;
        }
        let suffix = if unsupported.len() > MAX_EXAMPLES {
            "等"
        } else {
            ""
        };
        let samples = unsupported
            .into_iter()
            .take(MAX_EXAMPLES)
            .map(|character| format!("“{character}”（U+{:04X}）", character as u32))
            .collect::<Vec<_>>()
            .join("、");
        Some(ValidationIssue {
            code: ISSUE_UNENCODABLE_TRANSLATION.into(),
            message: format!(
                "译文含有 {} 无法编码的字符：{samples}{suffix}。请使用智能适配配置目标语言支持。",
                self.label()
            ),
            unit_id: Some(unit.id.clone()),
        })
    }
}

static MARKERS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\((?:\*|#?[+-]?xx?\d+(?:%?x\d+)?%?)\)|\{[^{}\r\n]+\}|</?[A-Za-z][A-Za-z0-9_-]*(?:[^<>"'\r\n]|"[^"\r\n]*"|'[^'\r\n]*')*>|%%|%(?:\d+\$)?[-+0 #]*\d*(?:\.\d+)?[sdifuxX]|\\[nrt]"#).expect("constant marker regex")
});
static GROUPS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\[\[[^\[\]\r\n]+\]\]|\[[^\[\]\r\n]+\]").expect("constant group regex")
});
static TAGS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<[^<>\r\n]*>").expect("constant tag regex"));
static EXPRESSIONS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"[=(){}]|\s[+*/%<>!&|?:-]\s|^(?:not|if)\s|\s(?:if|else)\s|^[\w.]+(?:\s+(?:and|or|in|is)\s+[\w.]+)+$|^[/@#]?[A-Za-z_][\w.-]*(?:\s+(?:[-+]?\d+(?:\.\d+)?|"[^"]*"|'[^']*'))+$"#).expect("constant expression regex")
});
static DELIMITERS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[+|\]+").expect("constant delimiter regex"));
static OPENING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\p{Ps}\p{Pi}]$").expect("constant punctuation regex"));
static CLOSING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\p{Pe}\p{Pf}]$").expect("constant punctuation regex"));

/// Builds synthetic Chinese text for adapter verification.
pub fn verification_text(unit: &TranslationUnit, index: usize, trial: bool) -> String {
    let spans = protected_spans(unit);
    let source = &unit.source_text;
    let mutate = |mut start: usize, mut end: usize| -> Option<String> {
        while start < end {
            let character = source[start..end].chars().next()?;
            if !(character.is_whitespace()
                || matches!(character, '\'' | '"')
                || OPENING.is_match(character.encode_utf8(&mut [0; 4])))
            {
                break;
            }
            start += character.len_utf8();
        }
        while end > start {
            let character = source[start..end].chars().next_back()?;
            if !(character.is_whitespace()
                || matches!(character, '\'' | '"')
                || CLOSING.is_match(character.encode_utf8(&mut [0; 4])))
            {
                break;
            }
            end -= character.len_utf8();
        }
        if start == end {
            return None;
        }
        let is_name = unit.kind.eq_ignore_ascii_case("name");
        if !is_name && spans.is_empty() && start == 0 && end == source.len() {
            return Some(format!(
                "{}{index}{}{}",
                if trial {
                    "L10N_TRIAL_"
                } else {
                    "L10N_TRANSLATION_"
                },
                if trial { "_译文 " } else { "_翻译 " },
                source
            ));
        }
        let mut marker = format!(
            "{}{}",
            if trial { "试" } else { "译" },
            chinese_index(index)
        );
        if !is_name {
            return Some(format!("{}{marker} {}", &source[..start], &source[start..]));
        }
        if source[start..end] == marker {
            marker = format!("测{}", chinese_index(index));
        }
        Some(format!("{}{marker}{}", &source[..start], &source[end..]))
    };
    let mut position = 0;
    for (start, end) in &spans {
        if let Some(text) = mutate(position, *start) {
            return text;
        }
        position = *end;
    }
    mutate(position, source.len()).unwrap_or_else(|| source.clone())
}
fn chinese_index(mut index: usize) -> String {
    let base = HEAVENLY_STEMS.len();
    let mut result = Vec::new();
    loop {
        result.push(HEAVENLY_STEMS[index % base]);
        if index < base {
            break;
        }
        index = index / base - 1;
    }
    result.into_iter().rev().collect()
}

fn prose(group: &str) -> bool {
    let doubled = group.starts_with(DOUBLE_BRACKET_OPEN) && group.ends_with(DOUBLE_BRACKET_CLOSE);
    let width = if doubled {
        DOUBLE_BRACKET_OPEN.len()
    } else {
        1
    };
    let stripped = TAGS.replace_all(&group[width..group.len() - width], "");
    let content = stripped.trim();
    !EXPRESSIONS.is_match(content)
        && (content.chars().any(char::is_whitespace)
            || doubled && !content.is_empty() && content.chars().all(char::is_alphabetic))
}

fn marker_spans(text: &str, tokens: Option<&[String]>) -> Vec<(usize, usize)> {
    let mut spans: Vec<_> = MARKERS
        .find_iter(text)
        .filter(|value| {
            !(value.as_str().starts_with("% ")
                && (text[..value.start()]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_ascii_digit())
                    || text[value.end()..]
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphabetic())))
        })
        .map(|value| (value.start(), value.end()))
        .collect();
    let tokens = tokens.unwrap_or_default();
    if tokens.is_empty() {
        return spans;
    }
    let mut distinct = std::collections::HashSet::new();
    for token in tokens {
        if token.is_empty() || tokens.len() > 1 && !distinct.insert(token) {
            continue;
        }
        spans.extend(
            text.match_indices(token)
                .map(|(start, _)| (start, start + token.len())),
        );
    }
    spans
}

fn merge_spans(mut spans: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    // Prefer the longest marker at each start, then skip any overlapping matches.
    spans.sort_unstable_by_key(|&(start, end)| (start, std::cmp::Reverse(end)));
    let mut end = 0;
    spans.retain(|&(start, next_end)| {
        if start < end {
            return false;
        }
        end = next_end;
        true
    });
    spans
}

fn protected_spans(unit: &TranslationUnit) -> Vec<(usize, usize)> {
    let source = &unit.source_text;
    let mut spans = marker_spans(source, unit.protected_tokens.as_deref());
    for group in GROUPS.find_iter(source) {
        if !prose(group.as_str()) {
            spans.push((group.start(), group.end()));
        } else {
            let width = if group.as_str().starts_with(DOUBLE_BRACKET_OPEN) {
                DOUBLE_BRACKET_OPEN.len()
            } else {
                1
            };
            spans.push((group.start(), group.start() + width));
            spans.push((group.end() - width, group.end()));
        }
    }
    merge_spans(spans)
}

pub struct ProtectedText {
    pub text: String,
    pub counts: BTreeMap<String, usize>,
    originals: HashMap<String, String>,
    prefix: String,
}
impl ProtectedText {
    pub fn new(unit: &TranslationUnit, prefix: &str, index: usize) -> Self {
        let mut text = String::new();
        let mut names = HashMap::new();
        let mut offset = 0;
        for (start, end) in protected_spans(unit) {
            text.push_str(&unit.source_text[offset..start]);
            let original = &unit.source_text[start..end];
            let next = names.len();
            let (token, count) = names
                .entry(original)
                .or_insert_with(|| (format!("{prefix}{index}_{next}}}"), 0));
            *count += 1;
            text.push_str(token);
            offset = end;
        }
        text.push_str(&unit.source_text[offset..]);

        let mut counts = BTreeMap::new();
        let mut originals = HashMap::with_capacity(names.len());
        for (original, (token, count)) in names {
            originals.insert(token.clone(), original.to_owned());
            counts.insert(token, count);
        }
        Self {
            text,
            counts,
            originals,
            prefix: prefix.to_owned(),
        }
    }

    pub(crate) fn restore_owned(&self, translated: String) -> String {
        if self.originals.is_empty() {
            translated
        } else {
            self.restore(&translated)
        }
    }

    pub fn restore(&self, translated: &str) -> String {
        // Match in the wire text only; restored tokens may themselves resemble placeholders.
        let mut output = String::with_capacity(translated.len());
        let mut offset = 0;
        while let Some(start) = translated[offset..].find(&self.prefix) {
            let start = offset + start;
            output.push_str(&translated[offset..start]);
            let Some(end) = translated[start..].find('}') else {
                output.push_str(&translated[start..]);
                return output;
            };
            let end = start + end + 1;
            let token = &translated[start..end];
            output.push_str(self.originals.get(token).map_or(token, String::as_str));
            offset = end;
        }
        output.push_str(&translated[offset..]);
        output
    }
}

#[derive(Default)]
struct MarkerCounts {
    source: usize,
    translation: usize,
}

fn marker_counts<'a>(
    unit: &'a TranslationUnit,
    translated: &'a str,
) -> BTreeMap<&'a str, MarkerCounts> {
    let mut counts = BTreeMap::<_, MarkerCounts>::new();
    let mut has_prose = false;
    for group in GROUPS.find_iter(&unit.source_text) {
        if prose(group.as_str()) {
            has_prose = true;
        } else {
            counts.entry(group.as_str()).or_default().source += 1;
        }
    }
    // Visible bracketed prose can change. Only the source's fixed groups must
    // match in that case, independently of tokens declared by the adapter.
    for group in GROUPS.find_iter(translated) {
        let group = group.as_str();
        if !has_prose || counts.contains_key(group) {
            counts.entry(group).or_default().translation += 1;
        }
    }

    let tokens = unit.protected_tokens.as_deref();
    let source = &unit.source_text;
    for (start, end) in merge_spans(marker_spans(source, tokens)) {
        counts.entry(&source[start..end]).or_default().source += 1;
    }
    for (start, end) in merge_spans(marker_spans(translated, tokens)) {
        counts
            .entry(&translated[start..end])
            .or_default()
            .translation += 1;
    }
    counts
}

fn bracket_runs(text: &str) -> Vec<&str> {
    let mut runs: Vec<_> = DELIMITERS
        .find_iter(text)
        .map(|item| item.as_str())
        .collect();
    runs.sort_unstable();
    runs
}

pub fn validate(unit: &TranslationUnit, translated: &str) -> Vec<ValidationIssue> {
    let mut issues = Vec::new();
    let mut issue = |code: &str, message: String| {
        issues.push(ValidationIssue {
            code: code.into(),
            message,
            unit_id: Some(unit.id.clone()),
        })
    };
    if translated.trim().is_empty() {
        issue("empty-translation", "译文为空。".into());
    }
    if translated.contains('\0') {
        issue("nul-character", "译文含有空字符。".into());
    }
    if !unit.source_text.contains('\n') && translated.contains('\n') {
        issue(
            "unexpected-newline",
            "译文增加了脚本中不存在的换行。".into(),
        );
    }
    let mut message = String::new();
    for (marker, counts) in marker_counts(unit, translated)
        .into_iter()
        .filter(|(_, counts)| counts.source != counts.translation)
        .take(3)
    {
        if message.is_empty() {
            message.push_str("占位符或控制标记与原文不一致：");
        } else {
            message.push('；');
        }
        write!(
            message,
            "“{marker}”（原文 {} 次，译文 {} 次）",
            counts.source, counts.translation
        )
        .expect("writing marker counts to String");
    }
    if !message.is_empty() {
        message.push('。');
        issue(ISSUE_PLACEHOLDER_MISMATCH, message);
    } else if bracket_runs(&unit.source_text) != bracket_runs(translated) {
        issue(
            ISSUE_PLACEHOLDER_MISMATCH,
            "方括号结构与原文不一致，请保留每组括号的单双层数。".into(),
        );
    }
    issues
}

#[cfg(test)]
mod tests {
    use super::*;
    fn unit(text: &str) -> TranslationUnit {
        TranslationUnit {
            id: "id".into(),
            resource_path: "a".into(),
            locator: "1".into(),
            source_text: text.into(),
            context: String::new(),
            speaker: None,
            kind: "dialogue".into(),
            protected_tokens: None,
            shared_text_group: None,
        }
    }
    #[test]
    fn repeated_markers_share_a_name_and_only_wire_tokens_are_restored() {
        let source = unit("{v0_1} {name} {name} {v0_1}");
        let protected = ProtectedText::new(&source, "{v", 0);
        assert_eq!(protected.text, "{v0_0} {v0_1} {v0_1} {v0_0}");
        assert_eq!(protected.counts["{v0_0}"], 2);
        assert_eq!(protected.counts["{v0_1}"], 2);
        assert_eq!(
            protected.restore_owned("{v0_1} {v0_0} {v0_99} {v0_".into()),
            "{name} {v0_1} {v0_99} {v0_"
        );
        let plain = ProtectedText::new(&unit("Hello"), "{v", 1);
        assert_eq!(plain.restore_owned("你好 {v1_0}".into()), "你好 {v1_0}");
    }

    #[test]
    fn restores_markers_without_freezing_visible_emphasis() {
        let source = unit("Hi [name] [[also]] 25% increased <b>damage</b> {count}");
        let protected = ProtectedText::new(&source, "{v", 0);
        assert!(protected.text.contains("also"));
        assert!(protected.text.contains("25% increased"));
        let text = protected.restore(&protected.text.replace("Hi", "你好").replace("also", "也"));
        assert!(validate(&source, &text).is_empty());
        assert!(!validate(&source, &text.replace("[name]", "")).is_empty());
    }
    #[test]
    fn cp932_repertoire_matches_strict_encoding() {
        let encoding = FixedOutputEncoding::Cp932;
        assert!(encoding.can_encode("日本語・中文・英語 123"));
        for character in [
            '这', '你', '们', '😀', '\u{00a2}', '\u{00a3}', '\u{00ac}', '\u{2016}', '\u{2212}',
            '\u{301c}',
        ] {
            assert!(!encoding.can_encode(&character.to_string()), "{character}");
        }
        assert!(encoding.can_encode("￠￡￢∥－～"));
        assert_eq!(serde_json::to_string(&encoding).unwrap(), "\"cp932\"");
    }
    #[test]
    fn fixed_encoding_issue_identifies_distinct_unsupported_characters() {
        let encoding = FixedOutputEncoding::Cp932;
        let source = unit("日本語");
        assert!(encoding.validate(&source, "中文").is_none());
        let issue = encoding.validate(&source, "这是这你").unwrap();
        assert_eq!(issue.code, ISSUE_UNENCODABLE_TRANSLATION);
        assert_eq!(issue.unit_id.as_deref(), Some("id"));
        assert_eq!(issue.message.matches("“这”").count(), 1);
        assert!(issue.message.contains("“你”"));
        assert!(issue.message.contains("U+8FD9"));
    }
    #[test]
    fn verification_text_preserves_wrappers_tags_and_short_names() {
        for (source, kind) in [
            ("【？？？】", "name"),
            ("[font face=serif]【Alice】[resetfont]", "name"),
            ("<color=red>Hello {player}</color>", "dialogue"),
            ("[[Danger ahead]] %s", "dialogue"),
        ] {
            let mut unit = unit(source);
            unit.kind = kind.into();
            unit.protected_tokens = Some(
                ["【", "】", "[font face=serif]", "[resetfont]"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
            );
            let translated = verification_text(&unit, 19415, false);
            assert_ne!(translated, source);
            assert!(validate(&unit, &translated).is_empty());
            assert_ne!(translated, verification_text(&unit, 19416, false));
            assert_ne!(translated, verification_text(&unit, 19415, true));
            if source.starts_with('<') {
                assert!(translated.starts_with("<color=red>"));
            }
        }
        let source = unit("[wait]{player}<br>");
        assert_eq!(verification_text(&source, 0, false), source.source_text);
    }
    #[test]
    fn overlapping_markers_keep_the_longest_then_the_next_disjoint_span() {
        let mut source = unit("甲{x}Y{z}乙{x}Y");
        source.protected_tokens = Some(["", "{x}Y", "Y{z}", "{x}Y"].map(str::to_owned).to_vec());
        let protected = ProtectedText::new(&source, "{v", 7);
        assert_eq!(protected.text, "甲{v7_0}{v7_1}乙{v7_0}");
        assert_eq!(protected.counts["{v7_0}"], 2);
        assert_eq!(protected.counts["{v7_1}"], 1);
        assert_eq!(protected.restore(&protected.text), source.source_text);
        assert!(validate(&source, "{z}{x}Y译文{x}Y").is_empty());
        assert_eq!(
            validate(&source, "{z}{x}译文{x}Y")[0].code,
            ISSUE_PLACEHOLDER_MISMATCH
        );
    }

    #[test]
    fn marker_validation_separates_visible_groups_from_declared_tokens() {
        let mut source = unit("[name] [[LOUD]] {b} {a} {d} {c}");
        let issue = &validate(&source, "[name] [[喊]]")[0];
        assert_eq!(
            issue.message,
            "占位符或控制标记与原文不一致：“{a}”（原文 1 次，译文 0 次）；“{b}”（原文 1 次，译文 0 次）；“{c}”（原文 1 次，译文 0 次）。"
        );
        assert!(validate(&source, "[name] [[喊]] {d} {a} {b} {c}").is_empty());
        let issues = validate(&source, "[name] [喊] {d} {a} {b} {c}");
        assert!(issues[0].message.contains("方括号结构"));
        source.protected_tokens = Some(vec!["[[LOUD]]".into()]);
        assert!(validate(&source, &source.source_text).is_empty());
        let issues = validate(&source, "[name] [[喊]] {d} {a} {b} {c}");
        assert!(
            issues[0]
                .message
                .contains("“[[LOUD]]”（原文 1 次，译文 0 次）")
        );
    }

    #[test]
    fn validate_deduplicates_declared_tokens_overlapping_common_markers() {
        let mut source = unit(r"前段\r中段\r后段");
        source.protected_tokens = Some(vec![r"\r".into()]);
        assert!(validate(&source, r"前\r中\r后").is_empty());
        let issues = validate(&source, r"前\r中后");
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].code, "placeholder-mismatch");
        assert!(
            issues[0].message.contains("原文 2 次，译文 1 次"),
            "unexpected message: {}",
            issues[0].message
        );
    }
}
