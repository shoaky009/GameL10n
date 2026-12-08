use std::{collections::BTreeMap, fs};

use gamel10n_translation::files::{hash_bytes, hash_text};

use super::*;

const ADAPTER_ENTRY_FILE: &str = "adapter.py";
const FILES: &[(&str, &[u8])] = &[
    (
        ADAPTER_ENTRY_FILE,
        include_bytes!("../../../../../adapters/kirikiri/smil_adapter.py"),
    ),
    (
        "xp3_adler.py",
        include_bytes!("../../../../../adapters/components/kirikiri/xp3_adler.py"),
    ),
    (
        "xp3_smil.py",
        include_bytes!("../../../../../adapters/components/kirikiri/xp3_smil.py"),
    ),
    (
        "kirikiri_scn_text.py",
        include_bytes!("../../../../../adapters/components/kirikiri/kirikiri_scn_text.py"),
    ),
    (
        "kirikiri_text.py",
        include_bytes!("../../../../../adapters/kirikiri/kirikiri_text.py"),
    ),
    (
        "gamel10n_host.py",
        include_bytes!("../../../../../adapters/components/shared/gamel10n_host.py"),
    ),
];

pub(super) static REGISTRATION: BundledAdapter = BundledAdapter {
    id: "engine.kirikiri-smil-smile",
    name: "KiriKiri / SMIL / SmileCrypt / PSB SCN",
    version: "1",
    handle: AdapterHandle::BuiltinKirikiriSmil,
    phase: DiscoveryPhase::BeforePackages,
    probe_mode: ProbeMode::Bounded,
    required_files: &[],
    resource: |path| path.ends_with(".xp3"),
    failure_format: None,
    checks_resource_scope: true,
    adaptation: None,
    independent_reference: None,
    verification: &crate::service::verification_policy::DEFAULT,
    prepare,
    fingerprint: |service, _| {
        Box::pin(async move {
            let components: BTreeMap<_, _> = FILES
                .iter()
                .map(|(name, bytes)| (*name, hash_bytes(bytes)))
                .collect();
            let reference = service.current_reference()?;
            service.reference_library(&reference)?;
            Ok(hash_text(
                &json!([components, reference["librarySha256"]]).to_string(),
            ))
        })
    },
};

fn prepare<'a>(
    service: &'a EngineService,
    _: &'a CancellationToken,
) -> BuiltinFuture<'a, PreparedBuiltin> {
    Box::pin(async move {
        let root = service.shared_directory.join("builtins/kirikiri-smil-v1");
        fs::create_dir_all(&root)?;
        for (name, source) in FILES {
            let path = root.join(name);
            if fs::read(&path).ok().as_deref() != Some(*source) {
                fs::write(path, source)?;
            }
        }
        let reference = service.current_reference()?;
        let library = service.reference_library(&reference)?;
        Ok(PreparedBuiltin {
            entry: root.join(ADAPTER_ENTRY_FILE),
            tool_paths: Some(library_paths(service, library)),
        })
    })
}
