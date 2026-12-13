use super::{
    RowState, TranslationOrigin, TranslationUnit, WorkbenchFilter, WorkbenchSummary,
    page_file::Record,
};
use memchr::memmem::Finder;
use std::collections::HashSet;

#[derive(Default, Clone, Copy)]
pub(super) struct Status {
    translated: bool,
    reviewed: bool,
    edited: bool,
    pub(super) invalid: bool,
    failed: bool,
    candidate: bool,
    origin: TranslationOrigin,
}
impl Status {
    fn base(r: &Record) -> Self {
        Self {
            translated: r.has_model,
            invalid: r.invalid,
            failed: r.failed,
            origin: if r.has_model {
                TranslationOrigin::Automatic
            } else {
                TranslationOrigin::Unknown
            },
            ..Default::default()
        }
    }
    pub(super) fn effective(r: &RowState) -> Self {
        Self {
            translated: r.text().is_some(),
            reviewed: r.reviewed(),
            edited: r.edited(),
            invalid: !r.issues.is_empty(),
            failed: r.failure.is_some(),
            candidate: r.candidate.is_some(),
            origin: r.origin(),
        }
    }
    fn matches(self, filter: &str) -> bool {
        match filter {
            "missing" => !self.translated,
            "translated" => self.translated,
            "failed" => self.failed,
            "pending" => self.translated && !self.reviewed,
            "edited" => self.edited,
            "automatic" => self.translated && self.origin == TranslationOrigin::Automatic,
            "manual" => self.translated && self.origin == TranslationOrigin::Manual,
            "unknown" => self.translated && self.origin == TranslationOrigin::Unknown,
            "reviewed" => self.reviewed,
            "invalid" => self.invalid,
            "candidate" => self.candidate,
            _ => true,
        }
    }
    pub(super) fn replace(self, new: Self, s: &mut WorkbenchSummary) {
        for (n, old, new) in [
            (&mut s.translated, self.translated, new.translated),
            (&mut s.edited, self.edited, new.edited),
            (&mut s.reviewed, self.reviewed, new.reviewed),
            (&mut s.invalid, self.invalid, new.invalid),
            (&mut s.failed, self.failed, new.failed),
        ] {
            *n = *n - usize::from(old) + usize::from(new);
        }
    }
}
pub(super) struct Overlay {
    pub(super) status: Status,
    pub(super) text: Option<String>,
}

struct Keywords(Vec<Finder<'static>>);

impl Keywords {
    fn new(mut input: &str) -> Self {
        let mut terms = Vec::new();
        loop {
            input = input.trim_start();
            if input.is_empty() {
                break;
            }
            let (term, rest) =
                if let Some(quoted) = input.strip_prefix('"').and_then(|s| s.split_once('"')) {
                    quoted
                } else {
                    let end = input.find(char::is_whitespace).unwrap_or(input.len());
                    input.split_at(end)
                };
            if !term.is_empty() {
                terms.push(Finder::new(term.to_lowercase().as_bytes()).into_owned());
            }
            input = rest;
        }
        Self(terms)
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn matches(&self, lower: &[u8]) -> bool {
        self.0.iter().all(|f| f.find(lower).is_some())
    }
}

pub(super) struct Query<'a> {
    filter: &'a WorkbenchFilter,
    query: Keywords,
    source: Option<Finder<'static>>,
    translation: Option<Finder<'static>>,
    selected: Option<HashSet<&'a str>>,
}
impl<'a> Query<'a> {
    pub(super) fn new(f: &'a WorkbenchFilter) -> Self {
        let finder = |s: &str| {
            (!s.is_empty()).then(|| Finder::new(s.to_lowercase().as_bytes()).into_owned())
        };
        Self {
            filter: f,
            query: Keywords::new(&f.query),
            source: finder(&f.source_query),
            translation: finder(&f.translation_query),
            selected: f
                .selected_ids
                .as_ref()
                .map(|v| v.iter().map(String::as_str).collect()),
        }
    }
    pub(super) fn may_match_block(&self, block: &[u8], contains_edits: bool) -> bool {
        // An edit can introduce a match absent from the immutable search block.
        self.source.as_ref().is_none_or(|f| f.find(block).is_some())
            && (contains_edits
                || self.query.matches(block)
                    && self
                        .translation
                        .as_ref()
                        .is_none_or(|f| f.find(block).is_some()))
    }
    fn matches_unit(&self, id: &str, path: &str, kind: &str) -> bool {
        self.filter
            .resource_path
            .as_deref()
            .is_none_or(|p| p == path)
            && self.filter.matches_kind(kind)
            && self.selected.as_ref().is_none_or(|ids| ids.contains(id))
    }

    pub(super) fn matches_live(&self, unit: &TranslationUnit, row: &RowState) -> bool {
        if !self.matches_unit(&unit.id, &unit.resource_path, &unit.kind)
            || !Status::effective(row).matches(&self.filter.status)
        {
            return false;
        }

        if self.source.is_none() && self.translation.is_none() && self.query.is_empty() {
            return true;
        }

        // A field-specific filter is required even when another field matches all keywords.
        let mut found = self.query.is_empty();
        for (text, required) in [
            (unit.source_text.as_str(), &self.source),
            (row.text().unwrap_or_default(), &self.translation),
        ] {
            if found && required.is_none() {
                continue;
            }
            let lower = text.to_lowercase();
            if required
                .as_ref()
                .is_some_and(|f| f.find(lower.as_bytes()).is_none())
            {
                return false;
            }
            found = found || self.query.matches(lower.as_bytes());
        }
        let contains = |text: &str| self.query.matches(text.to_lowercase().as_bytes());
        found
            || contains(&unit.resource_path)
            || contains(&unit.locator)
            || unit.speaker.as_deref().is_some_and(contains)
    }

    pub(super) fn matches(&self, r: &Record, edit: Option<&Overlay>) -> bool {
        let status = edit.map_or_else(|| Status::base(r), |e| e.status);
        let translated = edit
            .and_then(|e| e.text.as_deref())
            .unwrap_or(r.model.lower);
        self.matches_unit(r.id, r.path.raw, r.kind)
            && status.matches(&self.filter.status)
            && self
                .source
                .as_ref()
                .is_none_or(|f| f.find(r.source.lower.as_bytes()).is_some())
            && self
                .translation
                .as_ref()
                .is_none_or(|f| status.translated && f.find(translated.as_bytes()).is_some())
            && (self.query.is_empty()
                || [
                    r.source.lower,
                    translated,
                    r.path.lower,
                    r.locator.lower,
                    r.speaker.lower,
                ]
                .iter()
                .any(|s| self.query.matches(s.as_bytes())))
    }
}
