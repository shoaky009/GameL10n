//! Connect persisted adapter identities to the project's package catalog.
use std::path::{Path, PathBuf};

pub use gamel10n_engines::discovery::AdapterReference as ExtractionAdapter;

use crate::{
    CoreError,
    catalog::{EXTENSIONS_DIR, package_version_directory},
};

pub(crate) fn locate_package(data: &Path, id: &str, version: &str) -> Result<PathBuf, CoreError> {
    package_version_directory(&data.join(EXTENSIONS_DIR), id, version)
}
