use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
};

use gamel10n_translation::TranslationUnit;
use gamel10n_translation::text::FixedOutputEncoding;
use serde_json::Value;

use crate::{
    AdapterHandle, CancellationToken, EngineError, ToolPaths, ToolProcess,
    discovery::{Inventory, is_documentation_file},
    protocol::{AdapterRequest, AdapterResponse, ProbeResult},
};

/// How editable text is projected onto the ranges written by an adapter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PatchTextPolicy {
    #[default]
    Verbatim,
    SourceBoundedWhitespace,
}

impl PatchTextPolicy {
    pub fn for_native_format(format: &str) -> Self {
        BUILTIN_FORMATS
            .iter()
            .find(|candidate| candidate.key.eq_ignore_ascii_case(format))
            .map_or(Self::Verbatim, |format| format.patch_text_policy)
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
        match (adapter, probe) {
            (AdapterHandle::Native { format }, _) => Self::for_native_format(format),
            (
                AdapterHandle::Python {
                    package_directory: Some(directory),
                    ..
                },
                Some(probe),
            ) => Self::for_package(directory, &probe.engine_id),
            _ => Self::Verbatim,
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

/// Version shared by the built-in VNTextPatch adapter families.
pub(crate) const ADAPTER_VERSION: &str = "1.0.1";

/// Native parser keys in discovery order, also exposed by the CLI.
pub const FORMATS: &[&str] = &{
    let mut keys = [""; BUILTIN_FORMATS.len()];
    let mut index = 0;
    while index < keys.len() {
        keys[index] = BUILTIN_FORMATS[index].key;
        index += 1;
    }
    keys
};

fn family_key(format: &str) -> String {
    format!("vntextpatch-{}", format.to_ascii_lowercase())
}

pub(crate) fn adapter_id(format: &str) -> String {
    format!("engine.{}", family_key(format))
}

fn adapter_format_key(id: &str) -> Option<&str> {
    let family = id.strip_prefix("engine.").unwrap_or(id);
    family
        .strip_prefix("vntextpatch-")
        .or_else(|| family.strip_prefix("vntextpatch."))
}

/// Resolve native worker IDs, catalog IDs and older dotted snapshot IDs.
pub fn parse_format(id: &str) -> Option<&'static str> {
    let key = adapter_format_key(id)?;
    FORMATS
        .iter()
        .copied()
        .find(|format| format.eq_ignore_ascii_case(key))
}

/// Normalize project evidence for catalog grouping, including unknown worker families.
pub fn normalize_adapter_id(id: &str) -> Option<String> {
    parse_format(id).map(adapter_id).or_else(|| {
        id.starts_with("vntextpatch-")
            .then(|| format!("engine.{id}"))
    })
}

pub(crate) fn catalog_format(id: &str) -> Option<&'static str> {
    parse_format(id).filter(|format| adapter_id(format) == id)
}

pub(crate) fn find_reference_format(query: &str) -> Option<&'static BuiltinFormat> {
    let key = adapter_format_key(query).unwrap_or(query);
    BUILTIN_FORMATS.iter().find(|format| {
        format.key.eq_ignore_ascii_case(key) || format.name.eq_ignore_ascii_case(key)
    })
}

/// Family keys and display names for the application's adapter catalog.
pub(crate) fn adapter_families() -> impl Iterator<Item = (String, &'static str)> {
    BUILTIN_FORMATS
        .iter()
        .map(|format| (family_key(format.key), format.name))
}

pub(crate) struct BuiltinFormat {
    pub key: &'static str,
    pub name: &'static str,
    pub extensions: &'static [&'static str],
    // Only formats whose native parser writes strict CP932 unconditionally
    // declare a fixed encoding. Others require resource-specific evidence.
    output_encoding: Option<FixedOutputEncoding>,
    companions: &'static [&'static str],
    resource_exclusion: Option<&'static ResourceExclusion>,
    patch_text_policy: PatchTextPolicy,
}

type ExcludeFromInventory = for<'a> fn(&Inventory, &mut Vec<&'a str>);
type ExcludeFromPaths = fn(&[String], &mut dyn FnMut(&str) -> bool) -> BTreeSet<String>;

struct ResourceExclusion {
    from_inventory: ExcludeFromInventory,
    from_paths: ExcludeFromPaths,
}

const EXCLUDE_TYRANO_DATA: ResourceExclusion = ResourceExclusion {
    from_inventory: |inventory, resources| {
        let tyrano = crate::tyrano::TyranoData::from_inventory(inventory, resources);
        resources.retain(|path| !tyrano.contains(path));
    },
    from_paths: |resources, exists| {
        let tyrano =
            crate::tyrano::TyranoData::detect(resources.iter().map(String::as_str), exists);
        resources
            .iter()
            .filter(|path| tyrano.contains(path))
            .cloned()
            .collect()
    },
};

// Shared format metadata for native discovery and intelligent adaptation.
pub(crate) const BUILTIN_FORMATS: &[BuiltinFormat] = &[
    BuiltinFormat {
        key: "AdvHd",
        name: "WillPlus AdvHD / WS2",
        extensions: &["ws2"],
        output_encoding: Some(FixedOutputEncoding::Cp932),
        companions: &[],
        resource_exclusion: None,
        patch_text_policy: PatchTextPolicy::Verbatim,
    },
    BuiltinFormat {
        key: "ArtemisAsb",
        name: "Artemis / ASB",
        extensions: &["asb"],
        output_encoding: None,
        companions: &[],
        resource_exclusion: None,
        patch_text_policy: PatchTextPolicy::Verbatim,
    },
    BuiltinFormat {
        key: "ArtemisAst",
        name: "Artemis / AST",
        extensions: &["ast"],
        output_encoding: None,
        companions: &[],
        resource_exclusion: None,
        patch_text_policy: PatchTextPolicy::Verbatim,
    },
    BuiltinFormat {
        key: "ArtemisTxt",
        name: "Artemis / text",
        extensions: &["art", "txt"],
        output_encoding: Some(FixedOutputEncoding::Cp932),
        companions: &[],
        resource_exclusion: None,
        patch_text_policy: PatchTextPolicy::Verbatim,
    },
    BuiltinFormat {
        key: "Age",
        name: "ArcGameEngine / BIN",
        extensions: &["bin"],
        output_encoding: Some(FixedOutputEncoding::Cp932),
        companions: &["CHINIT.BIN"],
        resource_exclusion: None,
        patch_text_policy: PatchTextPolicy::Verbatim,
    },
    BuiltinFormat {
        key: "CatSystem",
        name: "CatSystem2 / CST",
        extensions: &["cst"],
        output_encoding: None,
        companions: &[],
        resource_exclusion: None,
        patch_text_policy: PatchTextPolicy::Verbatim,
    },
    BuiltinFormat {
        key: "CSystem",
        name: "Cyberworks C,system / A0",
        extensions: &["a0"],
        output_encoding: Some(FixedOutputEncoding::Cp932),
        companions: &[],
        resource_exclusion: None,
        patch_text_policy: PatchTextPolicy::Verbatim,
    },
    BuiltinFormat {
        key: "Ethornell",
        name: "Ethornell / BGI",
        extensions: &["bgi", ""],
        output_encoding: Some(FixedOutputEncoding::Cp932),
        companions: &[],
        resource_exclusion: None,
        patch_text_policy: PatchTextPolicy::Verbatim,
    },
    BuiltinFormat {
        key: "Kaguya",
        name: "KaGuYa / message.dat",
        extensions: &["dat"],
        output_encoding: Some(FixedOutputEncoding::Cp932),
        companions: &[],
        resource_exclusion: None,
        patch_text_policy: PatchTextPolicy::Verbatim,
    },
    BuiltinFormat {
        key: "KirikiriKs",
        name: "Kirikiri / KS",
        extensions: &["ks", "txt"],
        output_encoding: None,
        companions: &[],
        resource_exclusion: Some(&EXCLUDE_TYRANO_DATA),
        patch_text_policy: PatchTextPolicy::Verbatim,
    },
    BuiltinFormat {
        key: "KirikiriSoc",
        name: "Kirikiri / SOC",
        extensions: &["soc"],
        output_encoding: None,
        companions: &[],
        resource_exclusion: None,
        patch_text_policy: PatchTextPolicy::Verbatim,
    },
    BuiltinFormat {
        key: "KirikiriTjs",
        name: "Kirikiri / compiled TJS",
        extensions: &["tjs"],
        output_encoding: None,
        companions: &[],
        resource_exclusion: None,
        patch_text_policy: PatchTextPolicy::Verbatim,
    },
    BuiltinFormat {
        key: "Majiro",
        name: "Majiro / MJO",
        extensions: &["mjo"],
        output_encoding: Some(FixedOutputEncoding::Cp932),
        companions: &[],
        resource_exclusion: None,
        patch_text_policy: PatchTextPolicy::SourceBoundedWhitespace,
    },
    BuiltinFormat {
        key: "Musica",
        name: "Musica / SC",
        extensions: &["sc"],
        output_encoding: Some(FixedOutputEncoding::Cp932),
        companions: &[],
        resource_exclusion: None,
        patch_text_policy: PatchTextPolicy::Verbatim,
    },
    BuiltinFormat {
        key: "Mware",
        name: "Mware / NUT",
        extensions: &["nut"],
        output_encoding: None,
        companions: &[],
        resource_exclusion: None,
        patch_text_policy: PatchTextPolicy::Verbatim,
    },
    BuiltinFormat {
        key: "Propeller",
        name: "Propeller / Stuff Script Engine / MSC",
        extensions: &["msc"],
        output_encoding: Some(FixedOutputEncoding::Cp932),
        companions: &[],
        resource_exclusion: None,
        patch_text_policy: PatchTextPolicy::Verbatim,
    },
    BuiltinFormat {
        key: "Qlie",
        name: "QLIE / S",
        extensions: &["s"],
        output_encoding: None,
        companions: &[],
        resource_exclusion: None,
        patch_text_policy: PatchTextPolicy::Verbatim,
    },
    BuiltinFormat {
        key: "RealLive",
        name: "RealLive / scenario",
        extensions: &["rl", "txt"],
        output_encoding: Some(FixedOutputEncoding::Cp932),
        companions: &[],
        resource_exclusion: None,
        patch_text_policy: PatchTextPolicy::Verbatim,
    },
    BuiltinFormat {
        key: "Renpy",
        name: "Ren'Py / RPY",
        extensions: &["rpy"],
        output_encoding: None,
        companions: &[],
        resource_exclusion: None,
        patch_text_policy: PatchTextPolicy::Verbatim,
    },
    BuiltinFormat {
        key: "ShSystem",
        name: "ShSystem / HST",
        extensions: &["hst"],
        output_encoding: None,
        companions: &[],
        resource_exclusion: None,
        patch_text_policy: PatchTextPolicy::Verbatim,
    },
    BuiltinFormat {
        key: "SilkysMap",
        name: "Silky's / AI6WIN / MAP",
        extensions: &["map"],
        output_encoding: None,
        companions: &[],
        resource_exclusion: None,
        patch_text_policy: PatchTextPolicy::Verbatim,
    },
    BuiltinFormat {
        key: "SilkysMes",
        name: "Silky's / AI6WIN / MES",
        extensions: &["mes"],
        output_encoding: Some(FixedOutputEncoding::Cp932),
        companions: &[],
        resource_exclusion: None,
        patch_text_policy: PatchTextPolicy::Verbatim,
    },
    BuiltinFormat {
        key: "Softpal",
        name: "Softpal / SRC + DAT",
        extensions: &["src"],
        output_encoding: Some(FixedOutputEncoding::Cp932),
        companions: &["TEXT.DAT", "POINT.DAT"],
        resource_exclusion: None,
        patch_text_policy: PatchTextPolicy::Verbatim,
    },
    BuiltinFormat {
        key: "SystemNnnDev",
        name: "SystemNNN / NNN",
        extensions: &["nnn"],
        output_encoding: Some(FixedOutputEncoding::Cp932),
        companions: &[],
        resource_exclusion: None,
        patch_text_policy: PatchTextPolicy::Verbatim,
    },
    BuiltinFormat {
        key: "SystemNnnRelease",
        name: "SystemNNN / SPT",
        extensions: &["spt"],
        output_encoding: Some(FixedOutputEncoding::Cp932),
        companions: &[],
        resource_exclusion: None,
        patch_text_policy: PatchTextPolicy::Verbatim,
    },
    BuiltinFormat {
        key: "TmrHiroAdvSystemCode",
        name: "TmrHiroAdvSystem / SRP",
        extensions: &["srp"],
        output_encoding: Some(FixedOutputEncoding::Cp932),
        companions: &[],
        resource_exclusion: None,
        patch_text_policy: PatchTextPolicy::Verbatim,
    },
    BuiltinFormat {
        key: "TmrHiroAdvSystemText",
        name: "TmrHiroAdvSystem / text table",
        extensions: &["", "dat", "txt"],
        output_encoding: Some(FixedOutputEncoding::Cp932),
        companions: &[],
        resource_exclusion: None,
        patch_text_policy: PatchTextPolicy::Verbatim,
    },
    BuiltinFormat {
        key: "Whale",
        name: "Whale / text",
        extensions: &["txt", ""],
        output_encoding: Some(FixedOutputEncoding::Cp932),
        companions: &[],
        resource_exclusion: None,
        patch_text_policy: PatchTextPolicy::Verbatim,
    },
    BuiltinFormat {
        key: "Yuris",
        name: "YU-RIS / YBN",
        extensions: &["ybn"],
        output_encoding: Some(FixedOutputEncoding::Cp932),
        companions: &["ysc.ybn"],
        resource_exclusion: None,
        patch_text_policy: PatchTextPolicy::Verbatim,
    },
];

impl BuiltinFormat {
    pub(crate) fn fixed_output_encoding(&self) -> Option<FixedOutputEncoding> {
        self.output_encoding
    }

    pub(crate) fn companions(&self) -> &'static [&'static str] {
        self.companions
    }
}

pub(crate) fn trial_diagnostic(diagnostic: &Value) -> Value {
    let mut cause = diagnostic;
    let mut resource = None;
    let mut offset = None;
    loop {
        if let Some(path) = cause["resourcePath"].as_str()
            && Some(path) != resource
        {
            resource = Some(path);
            offset = None;
        }
        offset = cause["offset"].as_u64().or(offset);
        match cause.get("inner").filter(|inner| inner.is_object()) {
            Some(inner) => cause = inner,
            None => break,
        }
    }
    let method = cause["stackTrace"].as_str().and_then(|trace| {
        trace.lines().find_map(|line| {
            let (name, _) = line.trim().strip_prefix("at ")?.split_once('(')?;
            name.starts_with("VNTextPatch.").then_some(name)
        })
    });
    let mut summary = serde_json::json!({});
    if let Some(offset) = offset {
        summary["offset"] = Value::from(offset);
    }
    // Reserve room in the 512-character diagnostic excerpt for each kind of evidence.
    for (key, text) in [
        ("errorType", cause["errorType"].as_str()),
        ("resourcePath", resource),
        ("method", method),
        ("message", cause["message"].as_str()),
    ] {
        if let Some(text) = text {
            let mut used = 0;
            let mut excerpt: String = text
                .chars()
                .take_while(|ch| {
                    used += match ch {
                        '"' | '\\' => 2,
                        c if c.is_control() => 6,
                        _ => 1,
                    };
                    used <= 100
                })
                .collect();
            if excerpt.len() < text.len() {
                excerpt.push('…');
            }
            summary[key] = Value::String(excerpt);
        }
    }
    summary
}

fn split_file_path(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

fn native_extension(path: &str) -> Cow<'_, str> {
    let (_, name) = split_file_path(path);
    // Match the worker's Path.GetExtension, including names such as ".txt".
    let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension);
    if extension.bytes().any(|byte| byte.is_ascii_uppercase()) {
        Cow::Owned(extension.to_ascii_lowercase())
    } else {
        Cow::Borrowed(extension)
    }
}

pub(crate) fn native_candidates(
    inventory: &Inventory,
) -> impl Iterator<Item = (&'static str, Vec<&str>)> {
    let mut files_by_extension: HashMap<_, Vec<_>> = BUILTIN_FORMATS
        .iter()
        .flat_map(|format| {
            format
                .extensions
                .iter()
                .map(|&extension| Cow::Borrowed(extension))
                .chain(
                    format
                        .companions()
                        .iter()
                        .map(|name| native_extension(name)),
                )
        })
        .map(|extension| (extension, Vec::new()))
        .collect();
    for file in &inventory.files {
        if let Some(files) = files_by_extension.get_mut(native_extension(&file.path).as_ref())
            && !is_documentation_file(&file.path)
        {
            files.push(file.path.as_str());
        }
    }

    BUILTIN_FORMATS.iter().filter_map(move |format| {
        let mut resources: Vec<_> = format
            .extensions
            .iter()
            .flat_map(|&extension| files_by_extension[extension].iter().copied())
            .collect();
        if let Some(exclusion) = format.resource_exclusion {
            (exclusion.from_inventory)(inventory, &mut resources);
        }
        if resources.is_empty() {
            return None;
        }
        if !format.companions().is_empty() {
            let script_directories: BTreeSet<_> = resources
                .iter()
                .copied()
                .map(|file| split_file_path(file).0)
                .collect();
            for companion in format.companions() {
                resources.extend(
                    files_by_extension[native_extension(companion).as_ref()]
                        .iter()
                        .copied()
                        .filter(|path| {
                            let (directory, name) = split_file_path(path);
                            name.eq_ignore_ascii_case(companion)
                                && script_directories.contains(directory)
                        }),
                );
            }
        }
        resources.sort_unstable();
        resources.dedup();
        Some((format.key, resources))
    })
}

/// A paged extraction can retain the observed marker files and recheck them on reopen.
pub fn incompatible_resources_with(
    format: &str,
    resources: &[String],
    mut exists: impl FnMut(&str) -> bool,
) -> BTreeSet<String> {
    let Some(exclusion) = BUILTIN_FORMATS
        .iter()
        .find(|candidate| candidate.key == format)
        .and_then(|candidate| candidate.resource_exclusion)
    else {
        return BTreeSet::new();
    };
    (exclusion.from_paths)(resources, &mut exists)
}

#[derive(Clone, Debug)]
pub struct VnTextPatch {
    process: ToolProcess,
}

impl VnTextPatch {
    pub fn new(paths: &ToolPaths) -> Self {
        Self {
            process: ToolProcess::new(paths.vntextpatch()),
        }
    }

    pub async fn execute(
        &self,
        request: &AdapterRequest,
        cancellation: &CancellationToken,
    ) -> Result<AdapterResponse, EngineError> {
        let format = request
            .format
            .as_deref()
            .ok_or_else(|| EngineError::Protocol("缺少脚本格式。".into()))?;
        if !FORMATS.contains(&format) {
            return Err(EngineError::Protocol(format!("不支持的脚本格式：{format}")));
        }
        if cancellation.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        let implicit = if request.resource_files.is_none() {
            let mut request = request.clone();
            request.resource_files =
                Some(Inventory::scan(&request.source_directory)?.candidate_resources()?);
            Some(request)
        } else {
            None
        };
        let request = implicit.as_ref().unwrap_or(request);
        self.process
            .execute::<_, AdapterResponse>(request, cancellation)
            .await?
            .checked_for_operation(&request.operation)
    }

    pub async fn probe(
        &self,
        source: &Path,
        format: &str,
        cancellation: &CancellationToken,
    ) -> Result<AdapterResponse, EngineError> {
        let mut request = AdapterRequest::new("probe", source);
        request.format = Some(format.into());
        self.execute(&request, cancellation).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn stored_native_ids_and_public_catalog_ids_resolve_in_their_own_context() {
        for id in [
            "vntextpatch-kirikiriks",
            "vntextpatch.KirikiriKs",
            "engine.vntextpatch.KirikiriKs",
        ] {
            assert_eq!(parse_format(id), Some("KirikiriKs"));
            assert_eq!(
                normalize_adapter_id(id).as_deref(),
                Some("engine.vntextpatch-kirikiriks")
            );
            assert_eq!(catalog_format(id), None);
        }
        assert_eq!(
            catalog_format("engine.vntextpatch-kirikiriks"),
            Some("KirikiriKs")
        );
        assert_eq!(catalog_format("engine.vntextpatch-KirikiriKs"), None);
        assert_eq!(parse_format("engine.other"), None);
        assert_eq!(parse_format("vntextpatch-future"), None);
        assert_eq!(
            normalize_adapter_id("vntextpatch-future").as_deref(),
            Some("engine.vntextpatch-future")
        );
    }

    #[test]
    fn majiro_patch_normalizes_added_boundary_whitespace_for_native_and_wrapped_parsers() {
        let root = tempfile::tempdir().unwrap();
        let pin = root.path().join(crate::native_tools::PIN_PATH);
        fs::create_dir_all(pin.parent().unwrap()).unwrap();
        fs::write(pin, "{}").unwrap();
        let probe = ProbeResult {
            engine_id: "majiro".into(),
            adapter_id: "engine.majiro-arc".into(),
            adapter_version: "1".into(),
            description: String::new(),
            required_files: vec![],
            warnings: vec![],
            original_executable: None,
            launch: None,
            build_hints: BTreeMap::new(),
        };
        let unit = |id: &str, source: &str| TranslationUnit {
            id: id.into(),
            source_text: source.into(),
            resource_path: "scene.mjo".into(),
            locator: id.into(),
            context: String::new(),
            speaker: None,
            kind: "dialogue".into(),
            protected_tokens: None,
            shared_text_group: None,
        };
        let units = vec![unit("dialogue", "原文\r\n次行"), unit("literal", " 原文 ")];
        let translations = BTreeMap::from([
            ("dialogue".into(), " 译文\r\n第二行\r\n".into()),
            ("literal".into(), " 译文 ".into()),
        ]);
        let native = AdapterHandle::Native {
            format: "Majiro".into(),
        };
        let wrapped = AdapterHandle::Python {
            entry: root.path().join("adapter.py"),
            package_directory: Some(root.path().into()),
            id: probe.adapter_id.clone(),
            version: "1".into(),
        };
        for adapter in [native, wrapped] {
            let mut effective = translations.clone();
            assert_eq!(
                normalize_patch_translations(&adapter, Some(&probe), &units, &mut effective),
                1
            );
            assert_eq!(effective["dialogue"], "译文\r\n第二行");
            assert_eq!(effective["literal"], " 译文 ");
        }
        let mut unrelated = translations.clone();
        assert_eq!(
            normalize_patch_translations(
                &AdapterHandle::Native {
                    format: "Yuris".into()
                },
                None,
                &units,
                &mut unrelated
            ),
            0
        );
        assert_eq!(unrelated, translations);
    }

    #[tokio::test]
    async fn implicit_probe_and_extraction_exclude_documents_while_explicit_resources_remain_valid()
    {
        let paths = ToolPaths::development();
        if !paths.vntextpatch().is_file() {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let script = "\u{feff}*start\nこれは物語の台詞です。[p]\n";
        fs::write(root.path().join("story.txt"), script).unwrap();
        fs::write(root.path().join("ReAdMe.TxT"), script).unwrap();
        let worker = VnTextPatch::new(&paths);
        let token = CancellationToken::new();
        let probe = worker
            .probe(root.path(), "KirikiriKs", &token)
            .await
            .unwrap()
            .probe
            .unwrap();
        assert_eq!(probe.required_files, ["story.txt"]);
        let mut request = AdapterRequest::new("extract", root.path());
        request.format = Some("KirikiriKs".into());
        let extraction = worker
            .execute(&request, &token)
            .await
            .unwrap()
            .extraction
            .unwrap();
        assert!(!extraction.units.is_empty());
        assert!(
            extraction
                .units
                .iter()
                .all(|unit| unit.resource_path == "story.txt")
        );
        request.resource_files = Some(vec!["ReAdMe.TxT".into()]);
        let explicit = worker
            .execute(&request, &token)
            .await
            .unwrap()
            .extraction
            .unwrap();
        assert!(!explicit.units.is_empty());
        assert!(
            explicit
                .units
                .iter()
                .all(|unit| unit.resource_path == "ReAdMe.TxT")
        );
        assert_eq!(
            fs::read_to_string(root.path().join("ReAdMe.TxT")).unwrap(),
            script
        );
    }
}
