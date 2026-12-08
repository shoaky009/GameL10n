//! Sources shipped alongside a registered binary component.
use crate::adaptation_assets::QLIE_LAUNCHER_COMPONENT;

pub(super) struct AttachedSources {
    pub component: &'static str,
    pub artifact: &'static str,
    pub directory: &'static str,
    pub files: &'static [(&'static str, &'static [u8])],
}

impl AttachedSources {
    pub fn contains(&self, path: &str) -> bool {
        let path = path.to_ascii_lowercase();
        let path = path.strip_prefix("src/").unwrap_or(&path);
        path.strip_prefix(self.directory)
            .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('/'))
    }

    pub fn source(&self, path: &str) -> Option<&'static [u8]> {
        let relative = path
            .strip_prefix("src/")?
            .strip_prefix(self.directory)?
            .strip_prefix('/')?;
        self.files
            .iter()
            .find_map(|(name, bytes)| (*name == relative).then_some(*bytes))
    }
}

pub(super) const REGISTRATIONS: &[AttachedSources] = &[AttachedSources {
    component: QLIE_LAUNCHER_COMPONENT,
    artifact: "tools/QlieLauncher.exe",
    directory: "tools/launcher-source",
    files: QLIE_LAUNCHER_SOURCES,
}];

const QLIE_LAUNCHER_SOURCES: &[(&str, &[u8])] = &[
    ("LICENSE", include_bytes!("../../../../LICENSE")),
    (
        "Cargo.toml",
        include_bytes!("../../../../tools/GameL10n.QlieLauncher/Cargo.toml"),
    ),
    (
        "Cargo.lock",
        include_bytes!("../../../../tools/GameL10n.QlieLauncher/Cargo.lock"),
    ),
    (
        "src/main.rs",
        include_bytes!("../../../../tools/GameL10n.QlieLauncher/src/main.rs"),
    ),
    (
        "src/config.rs",
        include_bytes!("../../../../tools/GameL10n.QlieLauncher/src/config.rs"),
    ),
    (
        "src/font.rs",
        include_bytes!("../../../../tools/GameL10n.QlieLauncher/src/font.rs"),
    ),
    (
        "src/windows.rs",
        include_bytes!("../../../../tools/GameL10n.QlieLauncher/src/windows.rs"),
    ),
    (
        "src/self_test.rs",
        include_bytes!("../../../../tools/GameL10n.QlieLauncher/src/self_test.rs"),
    ),
];
