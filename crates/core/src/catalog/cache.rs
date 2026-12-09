use super::{
    EXTENSIONS_DIR, EngineCatalog, LIBRARY_INDEX_FILE, LIBRARY_STATE_FILE,
};
use std::{
    path::Path,
    time::SystemTime,
};

#[derive(PartialEq)]
struct CatalogStamp {
    files: [Option<(SystemTime, u64)>; 2],
    revision: u64,
}

#[derive(Default)]
pub(crate) struct DiscoveryCatalogCache {
    saved: Option<(CatalogStamp, EngineCatalog)>,
}

impl DiscoveryCatalogCache {
    pub(crate) fn open(&mut self, root: &Path) -> Result<EngineCatalog, crate::CoreError> {
        let stamp = || CatalogStamp {
            files: [LIBRARY_INDEX_FILE, LIBRARY_STATE_FILE].map(|file| {
                let metadata = root.join(EXTENSIONS_DIR).join(file).metadata().ok()?;
                Some((metadata.modified().ok()?, metadata.len()))
            }),
            revision: super::CATALOG_REVISION.load(std::sync::atomic::Ordering::Acquire),
        };
        let before = stamp();
        if before.files[0].is_some()
            && let Some((saved, catalog)) = &self.saved
            && saved == &before
        {
            return Ok(catalog.clone());
        }
        let catalog = EngineCatalog::open(root)?;
        self.saved =
            (before.files[0].is_some() && before == stamp()).then(|| (before, catalog.clone()));
        Ok(catalog)
    }
}
