use crate::{
    CoreError, GameProject,
    application::{CachedAnalysis, EXTRACTION_DIR, NATIVE_EXTRACTION_FILE, load_analysis},
    patching::BACKUP_SUFFIX,
    workbench::{Workbench, page_file::Pages},
};
use gamel10n_translation::{
    execution::{MEMORY_DIR, TRANSLATION_ERRORS_FILE},
    files::hash_bytes,
    storage::{LEGACY_IMPORT_MARKER_FILE, TranslationPolicy},
};
use std::{collections::BTreeMap, fs, io, path::Path, sync::Arc, time::SystemTime};
pub(crate) type Stamp = Option<(u64, SystemTime)>;
pub(crate) fn stamp(path: &Path) -> io::Result<Stamp> {
    match fs::metadata(path) {
        Ok(m) => Ok(Some((m.len(), m.modified()?))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
pub(super) fn list(
    path: &Path,
    files: &mut BTreeMap<String, Stamp>,
    prefix: &str,
    recursive: bool,
) -> io::Result<()> {
    let entries = match fs::read_dir(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    for entry in entries {
        let entry = entry?;
        let p = entry.path();
        let name = format!("{prefix}/{}", entry.file_name().to_string_lossy());
        let kind = entry.file_type()?;
        if kind.is_file()
            && (name.ends_with(".json")
                || name.ends_with(BACKUP_SUFFIX)
                || name.ends_with(".sha256"))
        {
            match entry.metadata() {
                Ok(info) => {
                    files.insert(name, Some((info.len(), info.modified()?)));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            }
        } else if recursive && kind.is_dir() {
            list(&p, files, &name, false)?;
        }
    }
    Ok(())
}

pub(super) struct Inputs {
    pub key: String,
    native: Stamp,
}

pub(super) fn inputs(
    dir: &Path,
    legacy: &Path,
    project: &GameProject,
    policy: &TranslationPolicy,
) -> Result<Inputs, CoreError> {
    let mut files = BTreeMap::new();
    let native = stamp(&dir.join(NATIVE_EXTRACTION_FILE))?;
    if native.is_some() {
        files.insert("native".into(), native);
    } else {
        list(
            &dir.join(EXTRACTION_DIR),
            &mut files,
            EXTRACTION_DIR,
            true,
        )?;
    }
    files.insert(
        "failures".into(),
        stamp(&dir.join(TRANSLATION_ERRORS_FILE))?,
    );
    list(&dir.join(MEMORY_DIR), &mut files, MEMORY_DIR, false)?;
    if !dir
        .join(MEMORY_DIR)
        .join(LEGACY_IMPORT_MARKER_FILE)
        .is_file()
    {
        list(legacy, &mut files, "legacy", false)?;
    }
    let bytes = serde_json::to_vec(&(files, &project.id, project.extra.get("analysis"), policy))
        .map_err(|e| CoreError::InvalidData(e.to_string()))?;
    Ok(Inputs {
        key: hash_bytes(&bytes),
        native,
    })
}

fn extraction_stamp(analysis: &CachedAnalysis) -> Stamp {
    let CachedAnalysis::Native { data, stamp, .. } = analysis else {
        return None;
    };
    // Older extractions can derive the output encoding from the installed package.
    if matches!(
        data.adapter,
        Some(crate::ExtractionAdapter::Package {
            manifest_sha256: None,
            ..
        })
    ) {
        return None;
    }
    *stamp
}

/// Capture the inputs before loading translations. A later page build verifies the
/// same key under the migration lock, including the extraction that supplied the units.
pub(crate) fn workbench_key(
    dir: &Path,
    legacy: &Path,
    project: &GameProject,
    policy: &TranslationPolicy,
    analysis: &CachedAnalysis,
) -> Option<String> {
    let source = extraction_stamp(analysis)?;
    let files = inputs(dir, legacy, project, policy).ok()?;
    (files.native == Some(source)).then_some(files.key)
}

pub(super) fn ensure(
    dir: &Path,
    legacy: &Path,
    project: &GameProject,
    policy: &TranslationPolicy,
    root: &Path,
    repair: bool,
    cached: &super::PageSources,
) -> Result<Option<Pages>, CoreError> {
    let Inputs { mut key, native } = inputs(dir, legacy, project, policy)?;
    if !repair
        && let Some(pages) = super::recoverable(Pages::open(root, &key, &project.game_directory))?
    {
        return Ok(Some(pages));
    }
    if let Some(pages) = super::recoverable(Pages::reindex(root, &key, &project.game_directory))? {
        return Ok(Some(pages));
    }
    if !repair
        && let Some(state) = cached.workbench.as_ref().and_then(|wb| wb.try_lock().ok())
        && let Some(analysis) = state.page_source(&key)
        && let Some(pages) = super::recoverable(Pages::build(
            root,
            &key,
            &project.game_directory,
            &analysis,
            &state,
        ))?
    {
        return Ok(Some(pages));
    }
    // A policy change invalidates the translations, but the extraction may still be current.
    let mut source = cached
        .analysis
        .as_ref()
        .filter(|analysis| !repair && native.is_some() && extraction_stamp(analysis) == native);
    // Source files can be replaced by a translation or extraction in another process.
    // Publish only pages built from a stable set of committed inputs.
    loop {
        let reused = source.take();
        let analysis = if let Some(cached) = reused {
            Arc::clone(cached)
        } else if let Some(loaded) = load_analysis(dir, project)? {
            Arc::new(loaded)
        } else {
            return Ok(None);
        };
        let state = Workbench::load(dir.into(), legacy.into(), &analysis, policy.clone(), None)?;
        let latest = inputs(dir, legacy, project, policy)?.key;
        if latest == key {
            let result = Pages::build(root, &key, &project.game_directory, &analysis, &state);
            // The game's resource markers can change independently of the extraction file.
            if reused.is_some() && matches!(result, Err(CoreError::DamagedWorkbench(_))) {
                continue;
            }
            return result.map(Some);
        }
        key = latest;
    }
}
