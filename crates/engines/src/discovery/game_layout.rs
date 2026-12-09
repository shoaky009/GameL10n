//! Filename evidence for game selection and launch discovery.

use std::path::Path;

#[derive(Clone, Copy)]
enum ResourcePair {
    DirectorySuffix(&'static str),
    FileExtension(&'static str),
}

impl ResourcePair {
    fn path(self, executable: &Path) -> std::path::PathBuf {
        match self {
            Self::DirectorySuffix(suffix) => {
                let stem = executable.file_stem().unwrap_or_default().to_string_lossy();
                executable.with_file_name(format!("{stem}{suffix}"))
            }
            Self::FileExtension(extension) => executable.with_extension(extension),
        }
    }

    fn matches_name(self, name: &str, directory: bool) -> bool {
        match self {
            Self::DirectorySuffix(suffix) => {
                directory
                    && name
                        .to_ascii_lowercase()
                        .ends_with(&suffix.to_ascii_lowercase())
            }
            Self::FileExtension(extension) => {
                !directory
                    && Path::new(name)
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case(extension))
            }
        }
    }

    fn matches_resource(self, root: &Path, executable: &str, resources: &[String]) -> bool {
        let pair = self.path(Path::new(executable));
        let path = root.join(&pair);
        let directory = matches!(self, Self::DirectorySuffix(_));
        if !(if directory {
            path.is_dir()
        } else {
            path.is_file()
        }) {
            return false;
        }
        let pair = normalized(&pair.to_string_lossy());
        let prefix = format!("{pair}/");
        resources.iter().any(|resource| {
            let resource = normalized(resource);
            if directory {
                resource.starts_with(&prefix)
            } else {
                resource == pair
            }
        })
    }
}

// These layouts provide an executable/resource association even when multiple launchers exist.
const RESOURCE_PAIRS: &[ResourcePair] = &[
    ResourcePair::DirectorySuffix("_Data"), // Unity
    ResourcePair::FileExtension("pck"),     // Godot
];

// Advisory-only evidence. Generic extensions such as dat and bin need a matching basename.
const RESOURCE_EXTENSIONS: &[&str] = &[
    "xp3", "pfs", "aos", "ain", "arc", "ypf", "paz", "npa", "rpa", "nsa", "ns2", "cpk", "pak",
    "pack", "int",
];
const RESOURCE_DIRECTORIES: &[&str] = &["renpy", "www"];
const GENERIC_RESOURCE_PREFIXES: &[&str] = &["data", "script", "scenario"];
const RESOURCE_NAMES: &[&str] = &["gameexe.dat"];

/// Returns lightweight evidence that a directory contains game resources.
/// Callers control the scan budget and require independent executable evidence.
pub fn looks_like_game_resource(name: &str, directory: bool) -> bool {
    let name = name.to_ascii_lowercase();
    if RESOURCE_PAIRS
        .iter()
        .any(|pair| pair.matches_name(&name, directory))
    {
        return true;
    }
    if directory {
        return RESOURCE_DIRECTORIES.contains(&name.as_str());
    }
    let extension = Path::new(&name).extension().and_then(|ext| ext.to_str());
    extension.is_some_and(|extension| RESOURCE_EXTENSIONS.contains(&extension))
        || RESOURCE_NAMES.contains(&name.as_str())
        || matches!(extension, Some("dat" | "bin"))
            && GENERIC_RESOURCE_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(prefix))
}

fn normalized(path: &str) -> String {
    path.replace('\\', "/").to_ascii_lowercase()
}

/// Tests whether a candidate executable is paired with resources required by the adapter.
pub fn has_paired_game_resources(root: &Path, executable: &str, resources: &[String]) -> bool {
    RESOURCE_PAIRS
        .iter()
        .any(|pair| pair.matches_resource(root, executable, resources))
}

/// Recognizes engine helpers and conventional installation utilities.
pub fn is_auxiliary_program(path: &str) -> bool {
    let path = normalized(path);
    let name = path.rsplit('/').next().unwrap_or(&path);
    const PREFIXES: &[&str] = &[
        "unitycrashhandler",
        "unins",
        "crashreport",
        "dxsetup",
        "vcredist",
        "vc_redist",
    ];
    const NAMES: &[&str] = &[
        "setup.exe",
        "uninstall.exe",
        "config.exe",
        "configuration.exe",
        "update.exe",
        "updater.exe",
        "python.exe",
        "pythonw.exe",
    ];
    const DIRECTORIES: &[&str] = &["_commonredist", "redist", "directx"];
    PREFIXES.iter().any(|prefix| name.starts_with(prefix))
        || NAMES.contains(&name)
        || path.split('/').any(|part| DIRECTORIES.contains(&part))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_archive_and_directory_evidence() {
        for name in [
            "DATA.PACK",
            "scene.int",
            "game.pck",
            "gameexe.dat",
            "data00.bin",
        ] {
            assert!(looks_like_game_resource(name, false), "{name}");
        }
        assert!(looks_like_game_resource("Game_Data", true));
        assert!(!looks_like_game_resource("readme.dat", false));
        assert!(!looks_like_game_resource("assets.pack", true));
    }

    #[test]
    fn resource_pair_requires_existing_resource_and_probe_evidence() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("game.pck"), []).unwrap();
        assert!(has_paired_game_resources(
            root.path(),
            "game.exe",
            &["GAME.PCK".into()]
        ));
        assert!(!has_paired_game_resources(
            root.path(),
            "game.exe",
            &["other.pck".into()]
        ));
        assert!(!has_paired_game_resources(
            root.path(),
            "other.exe",
            &["other.pck".into()]
        ));
    }
}
