//! Persisted adapter identity, separate from the executable handle.
use std::path::{Path, PathBuf};

use crate::{AdapterHandle, EngineError, PackageManifest, discovery::PACKAGE_MANIFEST_FILE};
use gamel10n_translation::files::hash_file;
use serde::{Deserialize, Deserializer, Serialize};

use crate::protocol::ProbeResult;
use gamel10n_translation::text::FixedOutputEncoding;
use std::collections::BTreeSet;

#[derive(Debug, Serialize, Deserialize)]
#[serde(
    tag = "source",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum AdapterReference {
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

impl AdapterReference {
    pub fn capture(handle: &AdapterHandle) -> Result<Self, EngineError> {
        let manifest_sha256 = handle
            .package_directory()
            .map(manifest_digest)
            .transpose()?;
        Ok(Self::from_handle(handle, manifest_sha256))
    }

    /// The package locator is provided by the owning catalog, which checks its storage paths.
    pub fn resolve<E>(
        &self,
        locate_package: impl FnOnce(&str, &str) -> Result<PathBuf, E>,
    ) -> Result<AdapterHandle, E>
    where
        E: From<EngineError>,
    {
        match self {
            Self::Native { format } => Ok(AdapterHandle::Native {
                format: format.clone(),
            }),
            Self::Builtin { id } => AdapterHandle::builtin_from_id(id)
                .ok_or_else(|| EngineError::Protocol(format!("无法加载内置适配器：{id}")).into()),
            Self::Package {
                id,
                version,
                manifest_sha256,
            } => {
                let directory = locate_package(id, version)?;
                if let Some(expected) = manifest_sha256
                    && manifest_digest(&directory)? != *expected
                {
                    return Err(EngineError::Rejected(format!(
                        "适配器 {id} {version} 与提取时记录的清单不同，请恢复原发布包。"
                    ))
                    .into());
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

    /// Restore only encoding constraints that were not captured by older snapshots.
    pub fn legacy_output_encoding<E>(
        &self,
        probe: Option<&ProbeResult>,
        locate_package: impl FnOnce(&str, &str) -> Result<PathBuf, E>,
    ) -> Result<Option<FixedOutputEncoding>, E>
    where
        E: From<EngineError>,
    {
        match self {
            Self::Package {
                manifest_sha256: Some(_),
                ..
            } => Ok(None),
            Self::Package { id, version, .. } => {
                let directory = locate_package(id, version)?;
                Ok(super::python_output_encoding(
                    id,
                    version,
                    Some(&directory),
                    probe,
                )?)
            }
            _ => Ok(self.resolve(locate_package)?.fixed_output_encoding(probe)?),
        }
    }

    /// Recheck resource companion rules without requiring the runtime files to be present.
    pub fn incompatible_resources_with(
        &self,
        resources: &[String],
        exists: impl FnMut(&str) -> bool,
    ) -> BTreeSet<String> {
        match self {
            Self::Native { format } => {
                crate::vntextpatch::incompatible_resources_with(format, resources, exists)
            }
            Self::Builtin { .. } | Self::Package { .. } | Self::Script { .. } => BTreeSet::new(),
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
            builtin @ (AdapterHandle::BuiltinSiglus
            | AdapterHandle::BuiltinSfa16
            | AdapterHandle::BuiltinKirikiriSmil) => Self::Builtin {
                id: builtin.id().into(),
            },
        }
    }
}

fn manifest_digest(directory: &Path) -> Result<String, EngineError> {
    hash_file(&directory.join(PACKAGE_MANIFEST_FILE))
        .map_err(|error| EngineError::Protocol(error.to_string()))
}

pub fn read_reference<'de, D: Deserializer<'de>>(
    reader: D,
) -> Result<Option<AdapterReference>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Saved {
        Reference(AdapterReference),
        Legacy(AdapterHandle),
    }
    Ok(
        Option::<Saved>::deserialize(reader)?.map(|saved| match saved {
            Saved::Reference(reference) => reference,
            Saved::Legacy(handle) => AdapterReference::from_handle(&handle, None),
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
            .resolve(|_, _| -> Result<PathBuf, EngineError> { Ok(data.into()) })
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
        let native = restore(json!({"runtime": "native", "format": "Renpy"}), data);
        assert!(matches!(native, AdapterHandle::Native { format } if format == "Renpy"));
        let entry = data.join("external.py");
        let script = restore(
            json!({
                "runtime": "python",
                "id": "custom",
                "version": "1",
                "entry": entry,
                "package_directory": null,
            }),
            data,
        );
        assert!(matches!(
            script,
            AdapterHandle::Python { entry: saved, package_directory: None, .. } if saved == entry
        ));
        let old = read_reference(json!({
            "runtime": "python",
            "id": "engine.fixture",
            "version": "1",
            "entry": entry,
            "packageDirectory": "/old/package",
        }))
        .unwrap()
        .unwrap();
        assert!(matches!(
            old,
            AdapterReference::Package {
                manifest_sha256: None,
                ..
            }
        ));
    }
}
