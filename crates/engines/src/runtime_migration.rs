//! Compatibility rules for runtime components that replace earlier patch runtimes.

use std::collections::{BTreeMap, HashSet};

use crate::{EngineError, adaptation::components::prepared_asset_hash};

const GDI_BRIDGE_DLL: &str = "gamel10n.gdibridge.dll";
const GDI_BRIDGE_COMPANIONS: &[&str] = &[
    "gamel10n.gdibridge.ini",
    "gamel10n.gdibridge.license",
    "sjis_ext.bin",
];
const VNTEXTPROXY_WINMM: &str = "winmm.dll";

/// Returns known incompatible runtime files by relative path and old SHA-256.
///
/// Targets are verified payload paths, normalized to lowercase and slash-separated.
/// Replacements are payload paths whose bytes differ from their recorded originals.
/// The caller must confirm ownership and live file identity before retiring a file.
pub fn retired_patch_runtime_files<'a>(
    targets: &HashSet<String>,
    replacements: impl Iterator<Item = &'a str> + Clone,
) -> Result<BTreeMap<String, String>, EngineError> {
    let mut retired = Vec::new();
    for directory in targets
        .iter()
        .filter_map(|path| path.strip_suffix(GDI_BRIDGE_DLL))
        .filter(|prefix| prefix.is_empty() || prefix.ends_with('/'))
    {
        let proxy_path = format!("{directory}{VNTEXTPROXY_WINMM}");
        if targets.contains(&proxy_path)
            || !GDI_BRIDGE_COMPANIONS
                .iter()
                .all(|name| targets.contains(&format!("{directory}{name}")))
            || !replacements.clone().any(|path| {
                let path = path.to_lowercase();
                path.strip_prefix(directory)
                    .is_some_and(|name| !name.contains('/') && name.ends_with(".exe"))
            })
        {
            continue;
        }
        retired.push(proxy_path);
    }
    if retired.is_empty() {
        return Ok(BTreeMap::new());
    }
    let sha256 = prepared_asset_hash("vntextproxy-runtime", VNTEXTPROXY_WINMM)?;
    Ok(retired
        .into_iter()
        .map(|path| (path, sha256.clone()))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gdi_bridge_retires_only_a_proxy_in_the_replaced_executable_directory() {
        let mut targets = HashSet::from([
            "engine/game.exe".into(),
            "engine/gamel10n.gdibridge.dll".into(),
            "engine/gamel10n.gdibridge.ini".into(),
            "engine/gamel10n.gdibridge.license".into(),
            "engine/sjis_ext.bin".into(),
        ]);
        let retired =
            retired_patch_runtime_files(&targets, ["Engine/GAME.EXE"].into_iter()).unwrap();
        assert_eq!(
            retired,
            BTreeMap::from([(
                "engine/winmm.dll".into(),
                "268f1c4b2fbddd3644cd3705e6bba79448c060ad890c3eb27001e76ac10a5c83".into(),
            )])
        );

        assert!(
            retired_patch_runtime_files(&targets, ["Other/GAME.EXE"].into_iter())
                .unwrap()
                .is_empty()
        );
        targets.insert("engine/winmm.dll".into());
        assert!(
            retired_patch_runtime_files(&targets, ["Engine/GAME.EXE"].into_iter())
                .unwrap()
                .is_empty()
        );
        targets.remove("engine/winmm.dll");
        targets.remove("engine/sjis_ext.bin");
        assert!(
            retired_patch_runtime_files(&targets, ["Engine/GAME.EXE"].into_iter())
                .unwrap()
                .is_empty()
        );
    }
}
