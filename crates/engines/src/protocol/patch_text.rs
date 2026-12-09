//! Text projection rules shared by adapter runtimes and patch metadata.
use std::{collections::BTreeMap, path::Path};

use gamel10n_translation::TranslationUnit;

use crate::{AdapterHandle, protocol::ProbeResult};

/// How editable text is projected onto the ranges written by an adapter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PatchTextPolicy {
    #[default]
    Verbatim,
    SourceBoundedWhitespace,
}

impl PatchTextPolicy {
    pub(crate) fn for_native_format(format: &str) -> Self {
        crate::vntextpatch::patch_text_policy(format)
    }

    /// Recover the text policy for a native worker's persisted adapter ID.
    pub fn for_adapter_id(id: &str) -> Option<Self> {
        crate::vntextpatch::parse_format(id).map(Self::for_native_format)
    }

    pub fn for_package(directory: &Path, engine_id: &str) -> Self {
        let policy = Self::for_native_format(engine_id);
        if policy != Self::Verbatim && directory.join(crate::native_tools::PIN_PATH).is_file() {
            policy
        } else {
            Self::Verbatim
        }
    }

    pub fn for_adapter(adapter: &AdapterHandle, probe: Option<&ProbeResult>) -> Self {
        if let AdapterHandle::Native { format } = adapter {
            return Self::for_native_format(format);
        }
        match (adapter.package_directory(), probe) {
            (Some(directory), Some(probe)) => Self::for_package(directory, &probe.engine_id),
            _ => Self::Verbatim,
        }
    }

    pub fn warning(self, changed: usize) -> Option<String> {
        match self {
            Self::Verbatim => None,
            Self::SourceBoundedWhitespace => (changed > 0)
                .then(|| format!("已按脚本文本范围规则处理 {changed} 条译文额外的首尾空白。")),
        }
    }

    pub fn effective<'a>(self, source: &str, mut text: &'a str) -> &'a str {
        if self == Self::SourceBoundedWhitespace {
            if !source.starts_with(char::is_whitespace) {
                text = text.trim_start();
            }
            if !source.ends_with(char::is_whitespace) {
                text = text.trim_end();
            }
        }
        text
    }

    pub fn apply(
        self,
        units: &[TranslationUnit],
        translations: &mut BTreeMap<String, String>,
    ) -> usize {
        if self == Self::Verbatim {
            return 0;
        }
        let mut changed = 0;
        for unit in units {
            if let Some(text) = translations.get_mut(&unit.id) {
                let normalized = self.effective(&unit.source_text, text);
                if normalized.len() != text.len() {
                    *text = normalized.to_owned();
                    changed += 1;
                }
            }
        }
        changed
    }
}

pub fn normalize_patch_translations(
    adapter: &AdapterHandle,
    probe: Option<&ProbeResult>,
    units: &[TranslationUnit],
    translations: &mut BTreeMap<String, String>,
) -> usize {
    PatchTextPolicy::for_adapter(adapter, probe).apply(units, translations)
}
