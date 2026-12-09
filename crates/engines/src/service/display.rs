//! Registration and dispatch for independent display readback and related patch selections.
use super::*;
use crate::protocol::BuildResult;
use std::{future::Future, pin::Pin};

mod qlie;

type DisplayFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, EngineError>> + Send + 'a>>;

pub(super) trait DisplayCheck: Send + Sync {
    fn dependency_fingerprint(&self, service: &EngineService) -> Result<String, EngineError>;

    fn verify<'a>(
        &'a self,
        service: &'a EngineService,
        build: &'a BuildResult,
        request: &'a AdapterRequest,
        units: &'a [TranslationUnit],
        cancellation: &'a CancellationToken,
    ) -> DisplayFuture<'a, Vec<String>>;
}

type Detect = fn(
    &AdapterHandle,
    &Path,
    &[String],
    &crate::adaptation::AdaptationInputs,
) -> Result<Option<Box<dyn DisplayCheck>>, EngineError>;

#[derive(Default)]
pub struct PatchTranslationCopies {
    pub translations: BTreeMap<String, String>,
    pub warning: Option<String>,
}

type PatchCopies = for<'a> fn(
    &'a EngineService,
    &'a AdapterHandle,
    &'a Path,
    &'a [String],
    &'a [TranslationUnit],
    &'a BTreeMap<String, String>,
    &'a CancellationToken,
) -> Option<DisplayFuture<'a, PatchTranslationCopies>>;

struct DisplayExtension {
    detect: Detect,
    patch_copies: PatchCopies,
}

const EXTENSIONS: &[DisplayExtension] = &[qlie::EXTENSION];

pub(super) fn detect(
    adapter: &AdapterHandle,
    source: &Path,
    files: &[String],
    inputs: &crate::adaptation::AdaptationInputs,
) -> Result<Option<Box<dyn DisplayCheck>>, EngineError> {
    for extension in EXTENSIONS {
        if let Some(check) = (extension.detect)(adapter, source, files, inputs)? {
            return Ok(Some(check));
        }
    }
    Ok(None)
}

pub(super) fn verification_cache_key(
    extraction: String,
    display_dependencies: Option<&str>,
) -> String {
    match display_dependencies {
        Some(dependencies) => hash_text(
            &json!({
                "extraction": extraction,
                "displayDependencies": dependencies,
            })
            .to_string(),
        ),
        None => extraction,
    }
}

impl EngineService {
    pub(crate) fn display_verification_fingerprint(
        &self,
        adapter: &AdapterHandle,
        source: &Path,
        files: &[String],
        inputs: &crate::adaptation::AdaptationInputs,
    ) -> Result<Option<String>, EngineError> {
        detect(adapter, source, files, inputs)?
            .map(|check| check.dependency_fingerprint(self))
            .transpose()
    }

    /// Resolve additional physical copies for the user's patch selection against original archives.
    pub async fn patch_translation_copies(
        &self,
        adapter: &AdapterHandle,
        source: &Path,
        files: &[String],
        units: &[TranslationUnit],
        translations: &BTreeMap<String, String>,
        cancellation: &CancellationToken,
    ) -> Result<PatchTranslationCopies, EngineError> {
        for extension in EXTENSIONS {
            if let Some(copies) = (extension.patch_copies)(
                self,
                adapter,
                source,
                files,
                units,
                translations,
                cancellation,
            ) {
                return copies.await;
            }
        }
        Ok(PatchTranslationCopies::default())
    }

    pub(super) fn display_cache(&self, key: &str) -> PathBuf {
        self.shared_directory
            .join("verified-display")
            .join(format!("{key}.json"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registered_display_check_matches_qlie_templates() {
        let adapter = |id: &str| AdapterHandle::Python {
            entry: PathBuf::new(),
            package_directory: None,
            id: id.into(),
            version: "1".into(),
        };
        let inputs = crate::adaptation::AdaptationInputs::default();
        let source = Path::new(".");
        let check = |handle| detect(&handle, source, &[], &inputs).unwrap().is_some();
        assert!(check(adapter("template.qlie-pack3-imos")));
        assert!(check(adapter("template.qlie-pack31-imos")));
        assert!(!check(adapter("template.other")));
        assert!(!check(AdapterHandle::BuiltinSfa16));
    }

    #[test]
    fn display_cache_key_tracks_current_verifier_dependencies() {
        let root = tempfile::tempdir().unwrap();
        let service = EngineService::new(root.path(), ToolPaths::new(root.path().join("tools")));
        let adapter = AdapterHandle::Python {
            entry: PathBuf::new(),
            package_directory: None,
            id: "template.qlie-pack3-imos".into(),
            version: "1".into(),
        };
        let inputs = crate::adaptation::AdaptationInputs::default();
        let fingerprint =
            || service.display_verification_fingerprint(&adapter, root.path(), &[], &inputs);
        assert!(fingerprint().is_err());
        let revision = "a".repeat(40);
        let installed = service.tools.root.join(ENGINE_TOOLS_DIR);
        let library = installed.join(format!("references/{revision}/library.zip"));
        fs::create_dir_all(library.parent().unwrap()).unwrap();
        let set_library = |bytes: &[u8]| {
            fs::write(&library, bytes).unwrap();
            write_json(
                &installed.join("current.json"),
                &json!({
                    "revision": revision, "librarySha256": hash_file(&library).unwrap()
                }),
            )
            .unwrap();
        };
        set_library(b"old library");
        let original = fingerprint().unwrap().unwrap();
        assert_eq!(fingerprint().unwrap().as_deref(), Some(original.as_str()));
        set_library(b"new library contents");
        let updated_library = fingerprint().unwrap().unwrap();
        assert_ne!(original, updated_library);
        let component = root
            .path()
            .join(ADAPTER_COMPONENTS_DIR)
            .join("qlie/qlie_display.py");
        fs::create_dir_all(component.parent().unwrap()).unwrap();
        fs::write(component, "updated verifier").unwrap();
        let updated_component = fingerprint().unwrap().unwrap();
        assert_ne!(updated_library, updated_component);
        let extraction = "extraction-key".to_string();
        assert_ne!(
            verification_cache_key(extraction.clone(), Some(&original)),
            verification_cache_key(extraction.clone(), Some(&updated_component)),
        );
        assert_eq!(verification_cache_key(extraction.clone(), None), extraction);
    }
}
