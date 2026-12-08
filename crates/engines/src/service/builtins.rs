//! Bundled parser registrations and shared execution.
use std::{future::Future, path::PathBuf, pin::Pin};

use serde_json::{Value, json};

use crate::{
    AdapterHandle, CancellationToken, EngineError,
    discovery::Inventory,
    protocol::{AdapterRequest, AdapterResponse},
    python::PythonAdapter,
};

use super::{
    EngineService, reference_libraries::IndependentReference,
    verification_policy::VerificationPolicy,
};

mod kirikiri_smil;
mod sfa16;
mod siglus;

pub(crate) use siglus::{REGISTRATION as SIGLUS, inspect_game as inspect_siglus_game};

pub(crate) static REGISTERED: &[&BundledAdapter] =
    &[&sfa16::REGISTRATION, &SIGLUS, &kirikiri_smil::REGISTRATION];

type BuiltinFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, EngineError>> + Send + 'a>>;
type Prepare =
    for<'a> fn(&'a EngineService, &'a CancellationToken) -> BuiltinFuture<'a, PreparedBuiltin>;
type Fingerprint =
    for<'a> fn(&'a EngineService, &'a CancellationToken) -> BuiltinFuture<'a, String>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DiscoveryPhase {
    BeforePackages,
    Fallback,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ProbeMode {
    Bounded,
    Direct,
}

pub(crate) struct BundledAdapter {
    pub(crate) id: &'static str,
    pub(crate) name: &'static str,
    pub(crate) version: &'static str,
    pub(crate) handle: AdapterHandle,
    pub(super) phase: DiscoveryPhase,
    pub(super) probe_mode: ProbeMode,
    required_files: &'static [&'static str],
    resource: fn(&str) -> bool,
    pub(super) failure_format: Option<&'static str>,
    pub(super) checks_resource_scope: bool,
    pub(crate) adaptation: Option<&'static BundledAdaptation>,
    pub(super) independent_reference: Option<&'static IndependentReference>,
    pub(super) verification: &'static VerificationPolicy,
    prepare: Prepare,
    pub(super) fingerprint: Fingerprint,
}

// Bundled adapters can expose reusable references independently of discovery/execution.
pub(crate) struct BundledAdaptation {
    pub(crate) format: &'static str,
    pub(crate) list_key: &'static str,
    pub(crate) list_search: &'static str,
    pub(crate) description: fn() -> Value,
    pub(crate) source_document: (&'static str, &'static str),
    read_source: for<'a> fn(
        &'a EngineService,
        &'a str,
        &'a Value,
        &'a CancellationToken,
    ) -> BuiltinFuture<'a, Value>,
    pub(crate) files: &'static [BundledCopyFile],
    reference: for<'a> fn(&'a EngineService, &'a CancellationToken) -> BuiltinFuture<'a, Value>,
    pub(crate) next_action: &'static str,
}

pub(crate) struct BundledCopyFile {
    pub(crate) path: &'static str,
    pub(crate) content: &'static str,
    pub(crate) role: &'static str,
    pub(crate) purpose: &'static str,
}

pub(crate) fn adaptation_support()
-> impl Iterator<Item = (&'static BundledAdapter, &'static BundledAdaptation)> {
    REGISTERED
        .iter()
        .filter_map(|adapter| Some((*adapter, adapter.adaptation?)))
}

impl BundledAdaptation {
    pub(crate) async fn inspect(
        &self,
        service: &EngineService,
        args: &Value,
        cancellation: &CancellationToken,
    ) -> Result<Value, EngineError> {
        match args["path"].as_str() {
            Some(path) => (self.read_source)(service, path, args, cancellation).await,
            None => Ok((self.description)()),
        }
    }

    pub(crate) async fn prepare_reference(
        &self,
        service: &EngineService,
        cancellation: &CancellationToken,
    ) -> Result<Value, EngineError> {
        (self.reference)(service, cancellation).await
    }
}

struct PreparedBuiltin {
    entry: PathBuf,
    tool_paths: Option<Value>,
}

impl BundledAdapter {
    pub(super) fn candidate_resources<'a>(&self, inventory: &'a Inventory) -> Option<Vec<&'a str>> {
        if !self.required_files.iter().all(|name| {
            inventory
                .files
                .iter()
                .any(|file| file.path.eq_ignore_ascii_case(name))
        }) {
            return None;
        }
        let resources: Vec<_> = inventory
            .files
            .iter()
            .map(|file| file.path.as_str())
            .filter(|path| (self.resource)(&path.to_lowercase()))
            .collect();
        (!resources.is_empty()).then_some(resources)
    }

    pub(super) async fn execute(
        &self,
        service: &EngineService,
        request: &mut AdapterRequest,
        cancellation: &CancellationToken,
    ) -> Result<AdapterResponse, EngineError> {
        let prepared = (self.prepare)(service, cancellation).await?;
        if let Some(paths) = prepared.tool_paths {
            request.extra.insert("toolPaths".into(), paths);
        }
        PythonAdapter::new(&service.tools, &prepared.entry)?
            .with_execution_isolation(false)
            .execute(request, cancellation)
            .await
    }
}

impl AdapterHandle {
    pub(crate) fn bundled_registration(&self) -> Option<&'static BundledAdapter> {
        match self {
            Self::BuiltinSfa16 => Some(&sfa16::REGISTRATION),
            Self::BuiltinSiglus => Some(&SIGLUS),
            Self::BuiltinKirikiriSmil => Some(&kirikiri_smil::REGISTRATION),
            Self::Native { .. } | Self::Python { .. } => None,
        }
    }
}

pub(super) fn checks_resource_scope(adapter: &AdapterHandle) -> bool {
    matches!(adapter, AdapterHandle::Python { .. })
        || adapter
            .bundled_registration()
            .is_some_and(|registration| registration.checks_resource_scope)
}

fn library_paths(service: &EngineService, library: impl serde::Serialize) -> Value {
    let mut paths = service.host_tool_paths();
    paths["engineLibrary"] = json!(library);
    paths
}
