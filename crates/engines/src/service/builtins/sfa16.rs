use std::{borrow::Cow, fs};

use gamel10n_translation::files::hash_bytes;

use super::*;

const ARCHIVE: &str = "scr.aos";
const SFA16_EXE: &str = "sfa16.exe";
const SFA16_PATCHED_EXE: &str = "sfa16.zh.exe";
const SOURCE: &str = include_str!("../../../python/sfa16.py");

pub(super) static REGISTRATION: BundledAdapter = BundledAdapter {
    id: "engine.sfa16.aos-v2",
    name: "LiLiM SFA16 / AOS v2 / SCR",
    version: "2.0.4",
    handle: AdapterHandle::BuiltinSfa16,
    phase: DiscoveryPhase::Fallback,
    probe_mode: ProbeMode::Direct,
    required_files: &[ARCHIVE, SFA16_EXE],
    resource: |path| {
        matches!(path, ARCHIVE | SFA16_EXE)
            || path.strip_suffix(crate::protocol::LOCALE_CONFIG_SUFFIX) == Some(SFA16_EXE)
    },
    failure_format: None,
    checks_resource_scope: false,
    adaptation: None,
    independent_reference: None,
    verification: &POLICY,
    prepare,
    fingerprint: |_, _| Box::pin(async { Ok(hash_bytes(SOURCE.as_bytes())) }),
};

fn prepare<'a>(
    service: &'a EngineService,
    _: &'a CancellationToken,
) -> BuiltinFuture<'a, PreparedBuiltin> {
    Box::pin(async move {
        let root = service.shared_directory.join("builtins/sfa16-v2");
        fs::create_dir_all(&root)?;
        let entry = root.join("adapter.py");
        if fs::read_to_string(&entry).ok().as_deref() != Some(SOURCE) {
            fs::write(&entry, SOURCE)?;
        }
        Ok(PreparedBuiltin {
            entry,
            tool_paths: None,
        })
    })
}

static POLICY: VerificationPolicy = VerificationPolicy {
    // Re-extracted IDs depend on the decoded text and speaker in this adapter.
    unit_key: |unit| {
        Cow::Owned(format!(
            "{}\n{}\n{}",
            unit.resource_path, unit.locator, unit.kind
        ))
    },
    expected_text: |text, changed| {
        if changed {
            Cow::Owned(text.replace('・', "·").replace('♪', "～"))
        } else {
            Cow::Borrowed(text)
        }
    },
    compare_speaker: false,
    original_executable: |path| {
        path.eq_ignore_ascii_case(SFA16_PATCHED_EXE)
            .then_some(SFA16_EXE)
    },
};
