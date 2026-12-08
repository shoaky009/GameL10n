//! Resolve the shared catalog and separately versioned engine libraries.
use std::{future::Future, path::PathBuf, pin::Pin};

use serde_json::{Value, json};

use crate::{CancellationToken, EngineError};

use super::{EngineService, ResolvedEngineLibrary, builtins::REGISTERED};

type PrepareReference =
    for<'a> fn(
        &'a EngineService,
        &'a Value,
        bool,
        &'a CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<PathBuf, EngineError>> + Send + 'a>>;

pub(crate) struct IndependentReference {
    pub(in crate::service) kind: &'static str,
    pub(in crate::service) manifest: &'static str,
    pub(in crate::service) prepare: PrepareReference,
    pub(in crate::service) search_aliases: &'static [&'static str],
}

#[derive(Clone, Copy)]
pub(crate) enum ReferenceKind {
    Catalog,
    Independent(&'static IndependentReference),
}

impl ReferenceKind {
    pub(crate) fn of(pin: &Value) -> Result<Self, EngineError> {
        match pin.get("kind") {
            // Legacy GalTransl manifests omit the kind field.
            None => Ok(Self::Catalog),
            Some(Value::String(kind)) if kind == "galtransl" => Ok(Self::Catalog),
            Some(Value::String(kind)) => REGISTERED
                .iter()
                .filter_map(|adapter| adapter.independent_reference)
                .find(|reference| reference.kind == kind)
                .map(Self::Independent)
                .ok_or_else(|| EngineError::Protocol(format!("未知引擎依赖类型：{kind}"))),
            _ => Err(EngineError::Protocol("引擎依赖类型无效。".into())),
        }
    }

    pub(crate) fn is_catalog(self) -> bool {
        matches!(self, Self::Catalog)
    }

    pub(super) fn manifest_name(self) -> &'static str {
        match self {
            Self::Catalog => "current.json",
            Self::Independent(reference) => reference.manifest,
        }
    }
}

impl PartialEq for ReferenceKind {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Catalog, Self::Catalog) => true,
            (Self::Independent(left), Self::Independent(right)) => left.kind == right.kind,
            _ => false,
        }
    }
}

impl Eq for ReferenceKind {}

pub(crate) fn bundled_reference_aliases() -> Vec<Value> {
    REGISTERED
        .iter()
        .filter_map(|adapter| {
            let reference = adapter.independent_reference?;
            Some(json!({"capability": adapter.id, "aliases": reference.search_aliases}))
        })
        .collect()
}

impl EngineService {
    pub(super) async fn resolve_current_reference(
        &self,
        kind: ReferenceKind,
        force_rehash: bool,
        cancellation: &CancellationToken,
    ) -> Result<ResolvedEngineLibrary, EngineError> {
        let pin = self.current_reference_for_kind(kind)?;
        let path = match kind {
            ReferenceKind::Catalog => self.reference_library_checked(&pin, force_rehash).await?,
            ReferenceKind::Independent(reference) => {
                (reference.prepare)(self, &pin, force_rehash, cancellation).await?
            }
        };
        Ok(ResolvedEngineLibrary { pin, path })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reference_kind_accepts_legacy_catalog_pins_and_rejects_unknown_libraries() {
        assert!(ReferenceKind::of(&json!({})).unwrap().is_catalog());
        assert!(
            ReferenceKind::of(&json!({"kind":"galtransl"}))
                .unwrap()
                .is_catalog()
        );
        assert!(
            !ReferenceKind::of(&json!({"kind":"siglus"}))
                .unwrap()
                .is_catalog()
        );
        assert!(ReferenceKind::of(&json!({"kind":"other-library"})).is_err());
        assert!(ReferenceKind::of(&json!({"kind":42})).is_err());
        assert!(ReferenceKind::of(&json!({"kind":null})).is_err());
    }
}
