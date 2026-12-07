//! Identity of the adapter that produced the stored project texts.
use std::path::{Path, PathBuf};

use gamel10n_engines::{AdapterHandle, PackageManifest, discovery::PACKAGE_MANIFEST_FILE};
use gamel10n_translation::files::hash_file;
use serde::{Deserialize, Deserializer, Serialize};

use crate::{
    CoreError,
    catalog::{EXTENSIONS_DIR, package_version_directory},
};

#[derive(Debug, Serialize, Deserialize)]
#[serde(
    tag = "source",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ExtractionAdapter {
    Native {
        format: String,
    },
    Builtin {
        id: String,
    },
    Package {
        id: String,
        version: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        manifest_sha256: Option<String>,
    },
    Script {
        entry: PathBuf,
        id: String,
        version: String,
    },
}

impl ExtractionAdapter {
    pub(crate) fn capture(handle: &AdapterHandle) -> Result<Self, CoreError> {
        let manifest_sha256 = match handle {
            AdapterHandle::Python {
                package_directory: Some(dir),
                ..
            } => Some(hash_file(&dir.join(PACKAGE_MANIFEST_FILE))?),
            _ => None,
        };
        Ok(Self::from_handle(handle, manifest_sha256))
    }

    pub(crate) fn resolve(&self, data: &Path) -> Result<AdapterHandle, CoreError> {
        match self {
            Self::Native { format } => Ok(AdapterHandle::Native {
                format: format.clone(),
            }),
            Self::Builtin { id } => AdapterHandle::builtin_from_id(id)
                .ok_or_else(|| CoreError::InvalidData(format!("无法加载内置适配器：{id}"))),
            Self::Package {
                id,
                version,
                manifest_sha256,
            } => {
                let directory = package_version_directory(&data.join(EXTENSIONS_DIR), id, version)?;
                if let Some(expected) = manifest_sha256
                    && hash_file(&directory.join(PACKAGE_MANIFEST_FILE))? != *expected
                {
                    return Err(CoreError::InvalidData(format!(
                        "适配器 {id} {version} 与提取时记录的清单不同，请恢复原发布包。"
                    )));
                }
                Ok(PackageManifest::pinned_handle(&directory, id, version)?)
            }
            Self::Script { entry, id, version } => Ok(AdapterHandle::Python {
                entry: entry.clone(),
                package_directory: None,
                id: id.clone(),
                version: version.clone(),
            }),
        }
    }

    fn from_handle(handle: &AdapterHandle, manifest_sha256: Option<String>) -> Self {
        match handle {
            AdapterHandle::Native { format } => Self::Native {
                format: format.clone(),
            },
            AdapterHandle::Python {
                package_directory: Some(_),
                id,
                version,
                ..
            } => Self::Package {
                id: id.clone(),
                version: version.clone(),
                manifest_sha256,
            },
            AdapterHandle::Python {
                package_directory: None,
                entry,
                id,
                version,
            } => Self::Script {
                entry: entry.clone(),
                id: id.clone(),
                version: version.clone(),
            },
            builtin => Self::Builtin {
                id: builtin.id().into(),
            },
        }
    }
}

pub(crate) fn read_reference<'de, D: Deserializer<'de>>(
    reader: D,
) -> Result<Option<ExtractionAdapter>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Saved {
        Reference(ExtractionAdapter),
        Legacy(AdapterHandle),
    }
    Ok(
        Option::<Saved>::deserialize(reader)?.map(|saved| match saved {
            Saved::Reference(reference) => reference,
            Saved::Legacy(handle) => ExtractionAdapter::from_handle(&handle, None),
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn restore(value: Value, data: &Path) -> AdapterHandle {
        read_reference(value)
            .unwrap()
            .unwrap()
            .resolve(data)
            .unwrap()
    }

    #[test]
    fn legacy_builtins_and_direct_scripts_keep_their_execution_source() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path();
        assert!(matches!(
            restore(json!({"runtime":"builtinSiglus"}), data),
            AdapterHandle::BuiltinSiglus
        ));
        assert!(
            matches!(restore(json!({"runtime":"native","format":"Renpy"}), data), AdapterHandle::Native { format } if format == "Renpy")
        );
        let entry = data.join("external.py");
        assert!(
            matches!(restore(json!({"runtime":"python","id":"custom","version":"1","entry":entry,"package_directory":null}), data),
            AdapterHandle::Python { entry: saved, package_directory: None, .. } if saved == entry)
        );
        let old = read_reference(json!({"runtime":"python","id":"engine.fixture","version":"1","entry":entry,"packageDirectory":"/old/package"})).unwrap().unwrap();
        assert!(matches!(
            old,
            ExtractionAdapter::Package {
                manifest_sha256: None,
                ..
            }
        ));
    }
}
