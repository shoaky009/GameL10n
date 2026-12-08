//! Registration and dispatch for independent display readback and related patch selections.
use super::*;
use crate::protocol::BuildResult;
use std::{future::Future, pin::Pin};

mod qlie;

type DisplayFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, EngineError>> + Send + 'a>>;

pub(super) trait DisplayCheck: Send + Sync {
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

type PatchCopies = for<'a> fn(
    &'a EngineService,
    &'a AdapterHandle,
    &'a Path,
    &'a [String],
    &'a [TranslationUnit],
    &'a BTreeMap<String, String>,
    &'a CancellationToken,
) -> Option<DisplayFuture<'a, BTreeMap<String, String>>>;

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

impl EngineService {
    /// Resolve additional physical copies for the user's patch selection against original archives.
    pub async fn patch_translation_copies(
        &self,
        adapter: &AdapterHandle,
        source: &Path,
        files: &[String],
        units: &[TranslationUnit],
        translations: &BTreeMap<String, String>,
        cancellation: &CancellationToken,
    ) -> Result<BTreeMap<String, String>, EngineError> {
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
        Ok(BTreeMap::new())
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
}
