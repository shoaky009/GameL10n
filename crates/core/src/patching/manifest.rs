//! Reads, builds and checks patch manifests against the files selected for installation.

use super::{
    MANIFEST_FILENAME, PAYLOAD_DIRECTORY, PatchFile, PatchManifest, check_path, directory_root,
    invalid, normalize_relative, relative_path_key, remove_file, safe_path, same_hash,
    same_relative, validate_hash,
};
use crate::CoreError;
use gamel10n_engines::protocol::{BuildMode, LaunchLocation};
use gamel10n_translation::files::{hash_file, read_json, write_json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::Path,
};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

const MANIFEST_SCHEMA_VERSION: u32 = 2;

const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;

/// Reads metadata only; installation additionally checks the payload bytes.
pub fn read_manifest(patch_directory: &Path) -> Result<PatchManifest, CoreError> {
    let path = safe_path(patch_directory, MANIFEST_FILENAME)?;
    if fs::metadata(&path)?.len() > MAX_MANIFEST_BYTES {
        return Err(invalid("补丁清单过大。"));
    }
    let mut manifest: PatchManifest = read_json(&path)?;
    validate_manifest(&mut manifest)?;
    Ok(manifest)
}

/// Hashes game-ready files in `files/`, keeping patch records outside the payload.
pub fn build_manifest(
    patch_directory: &Path,
    originals: &BTreeMap<String, String>,
) -> Result<PatchManifest, CoreError> {
    let root = directory_root(patch_directory)?;
    let payload = directory_root(&safe_path(&root, PAYLOAD_DIRECTORY)?)?;
    let mut paths = Vec::new();
    collect_files(&payload, &payload, &mut paths)?;
    paths.sort();
    let mut manifest = PatchManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        files: Vec::new(),
        mode: BuildMode::Replace,
        required_sources: BTreeMap::new(),
        launch: None,
    };
    let mut original_hashes = HashMap::with_capacity(originals.len());
    for (path, hash) in originals {
        // Legacy inputs may spell the same path twice. The first BTreeMap entry takes precedence.
        original_hashes
            .entry(relative_path_key(path))
            .or_insert(hash);
    }
    for relative in paths {
        let source = safe_path(&payload, &relative)?;
        manifest.files.push(PatchFile {
            sha256: hash_file(&source)?,
            #[cfg(unix)]
            unix_execute_bits: Some(fs::metadata(&source)?.permissions().mode() & 0o111),
            #[cfg(not(unix))]
            unix_execute_bits: None,
            expected_original_sha256: original_hashes
                .get(&relative_path_key(&relative))
                .map(|&hash| hash.clone()),
            relative_path: relative,
        });
    }
    validate_manifest(&mut manifest)?;
    write_json(&safe_path(&root, MANIFEST_FILENAME)?, &manifest)?;
    Ok(manifest)
}

/// Removes unchanged source copies from the payload and its install list.
pub(crate) fn remove_unchanged_files(
    patch_directory: &Path,
    manifest: &mut PatchManifest,
) -> Result<(), CoreError> {
    let payload = directory_root(&safe_path(patch_directory, PAYLOAD_DIRECTORY)?)?;
    for file in &manifest.files {
        if same_hash(Some(&file.sha256), file.expected_original_sha256.as_deref()) {
            remove_file(&safe_path(&payload, &file.relative_path)?)?;
            if let Some(launch) = &mut manifest.launch
                && launch.location == LaunchLocation::Patch
                && same_relative(&launch.configuration.executable, &file.relative_path)
            {
                launch.location = LaunchLocation::Game;
            }
        }
    }
    manifest
        .files
        .retain(|file| !same_hash(Some(&file.sha256), file.expected_original_sha256.as_deref()));
    validate_manifest(manifest)
}

pub(super) fn validate_manifest(manifest: &mut PatchManifest) -> Result<(), CoreError> {
    if let Some(launch) = &manifest.launch {
        launch.configuration.validate_relative()?;
        if launch.location == LaunchLocation::Patch
            && !manifest.files.iter().any(|file| {
                file.relative_path
                    .eq_ignore_ascii_case(&launch.configuration.executable)
            })
        {
            return Err(invalid("补丁启动程序必须包含在补丁文件清单中。"));
        }
    }
    if manifest.schema_version != MANIFEST_SCHEMA_VERSION {
        return Err(invalid("补丁清单版本不支持，请重新生成补丁。"));
    }
    let mut paths = HashSet::new();
    for file in &mut manifest.files {
        file.relative_path = normalize_relative(&file.relative_path)?;
        if file
            .unix_execute_bits
            .is_some_and(|bits| bits & !0o111 != 0)
        {
            return Err(invalid("补丁清单包含无效的执行权限。"));
        }
        validate_hash(&file.sha256)?;
        file.sha256.make_ascii_lowercase();
        if let Some(original) = &file.expected_original_sha256 {
            validate_hash(original)?;
        }
        if !paths.insert(file.relative_path.to_lowercase()) {
            return Err(invalid("补丁清单含重复目标。"));
        }
    }
    for path in &paths {
        let mut parent = Path::new(path).parent();
        while let Some(directory) = parent {
            if paths.contains(&directory.to_string_lossy().into_owned()) {
                return Err(invalid("补丁文件同时被用作目录。"));
            }
            parent = directory.parent();
        }
    }
    if manifest.mode == BuildMode::Overlay && manifest.required_sources.is_empty() {
        return Err(invalid("覆盖包缺少原资源版本信息。"));
    }
    let mut sources = BTreeMap::new();
    let mut source_paths = HashSet::new();
    for (relative, hash) in std::mem::take(&mut manifest.required_sources) {
        let relative = normalize_relative(&relative)?;
        validate_hash(&hash)?;
        let normalized = relative.to_lowercase();
        if !source_paths.insert(normalized.clone()) || paths.contains(&normalized) {
            return Err(invalid("补丁所需原资源重复或与输出路径重叠。"));
        }
        sources.insert(relative, hash.to_ascii_lowercase());
    }
    manifest.required_sources = sources;
    Ok(())
}

fn collect_files(root: &Path, directory: &Path, output: &mut Vec<String>) -> Result<(), CoreError> {
    check_path(directory)?;
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        check_path(&entry.path())?;
        if entry.file_type()?.is_dir() {
            collect_files(root, &entry.path(), output)?;
        } else if entry.file_type()?.is_file() {
            output.push(
                entry
                    .path()
                    .strip_prefix(root)
                    .map_err(|error| invalid(error.to_string()))?
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
        }
    }
    Ok(())
}
