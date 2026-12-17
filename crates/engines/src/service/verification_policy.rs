//! Adapter-specific expectations for comparing rebuilt resources.
use super::*;
use std::borrow::Cow;

pub(in crate::service) struct VerificationPolicy {
    pub(in crate::service) unit_key: fn(&TranslationUnit) -> Cow<'_, str>,
    pub(in crate::service) expected_text: for<'a> fn(&'a str, bool) -> Cow<'a, str>,
    pub(in crate::service) compare_speaker: bool,
    pub(in crate::service) original_executable: fn(&str) -> Option<&'static str>,
}

pub(in crate::service) static DEFAULT: VerificationPolicy = VerificationPolicy {
    unit_key: |unit| Cow::Borrowed(&unit.id),
    expected_text: |text, _| Cow::Borrowed(text),
    compare_speaker: true,
    original_executable: |_| None,
};

pub(super) fn for_adapter(adapter: &AdapterHandle) -> &'static VerificationPolicy {
    adapter
        .bundled_registration()
        .map_or(&DEFAULT, |registration| registration.verification)
}
