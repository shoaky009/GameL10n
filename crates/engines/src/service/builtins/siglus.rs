use gamel10n_translation::files::hash_text;

use super::*;
use crate::{protocol::EXE_EXTENSION, service::ReferenceKind};

mod adaptation;
pub(crate) use adaptation::inspect_game;

const SCENE_PACK: &str = "scene.pck";
const GAMEEXE: &str = "gameexe.dat";

pub(crate) static REGISTRATION: BundledAdapter = BundledAdapter {
    id: "engine.siglus",
    name: "Siglus / Scene.pck",
    version: "1.0.0",
    handle: AdapterHandle::BuiltinSiglus,
    phase: DiscoveryPhase::Fallback,
    probe_mode: ProbeMode::Direct,
    required_files: &[SCENE_PACK, GAMEEXE],
    resource: |path| {
        matches!(path, SCENE_PACK | GAMEEXE)
            || (!path.contains('/')
                && (path.ends_with(EXE_EXTENSION)
                    || crate::launch_companions::is_executable_profile(path)))
            || (path.starts_with("g00/_moji_") && path.ends_with(".g00"))
    },
    failure_format: Some("Siglus"),
    checks_resource_scope: false,
    adaptation: Some(&adaptation::SUPPORT),
    independent_reference: Some(&REFERENCE),
    verification: &crate::service::verification_policy::DEFAULT,
    prepare,
    fingerprint: |service, cancellation| {
        Box::pin(async move {
            let prepared = service.siglus(cancellation).await?;
            Ok(hash_text(&prepared["librarySha256"].to_string()))
        })
    },
};

const REFERENCE_KIND: &str = "siglus";

static REFERENCE: IndependentReference = IndependentReference {
    kind: REFERENCE_KIND,
    manifest: "siglus.json",
    search_aliases: &["Siglus", "SiglusEngine", "Scene.pck"],
    prepare: |service, reference, force_rehash, cancellation| {
        Box::pin(async move {
            let prepared = service
                .prepare_siglus(reference, force_rehash, cancellation)
                .await?;
            prepared["library"]
                .as_str()
                .map(PathBuf::from)
                .ok_or_else(|| EngineError::Protocol("Siglus 工具路径无效。".into()))
        })
    },
};

fn prepare<'a>(
    service: &'a EngineService,
    cancellation: &'a CancellationToken,
) -> BuiltinFuture<'a, PreparedBuiltin> {
    Box::pin(async move {
        let prepared = service.siglus(cancellation).await?;
        let entry = PathBuf::from(
            prepared["entry"]
                .as_str()
                .ok_or_else(|| EngineError::Protocol("Siglus 入口无效。".into()))?,
        );
        Ok(PreparedBuiltin {
            entry,
            tool_paths: Some(library_paths(service, &prepared["library"])),
        })
    })
}

impl EngineService {
    pub(crate) async fn siglus(
        &self,
        cancellation: &CancellationToken,
    ) -> Result<Value, EngineError> {
        let reference = self.current_reference_for_kind(ReferenceKind::Independent(&REFERENCE))?;
        self.prepare_siglus(&reference, false, cancellation).await
    }

    async fn prepare_siglus(
        &self,
        reference: &Value,
        force_rehash: bool,
        cancellation: &CancellationToken,
    ) -> Result<Value, EngineError> {
        let library = self
            .reference_library_checked(reference, force_rehash)
            .await?;
        self.helper(
            &json!({
                "operation": "component_operation",
                "handler": "prepare_siglus_zip",
                "components": self.asset_root.join(crate::service::ADAPTER_COMPONENTS_DIR),
                "library": library,
                "shared": self.shared_directory,
                "reference": reference,
            }),
            cancellation,
        )
        .await
    }
}
