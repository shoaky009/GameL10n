//! Resolves original game files and prepares read-only inputs for extraction, adaptation and builds.

use super::SOURCES_DIR;
use crate::{
    Application, CancellationToken, CoreError,
    application::{ANALYSIS_SCHEMA_REFERENCE, CachedAnalysis, ResidentAnalysis, resolve_relative},
    catalog::{EXTENSIONS_DIR, PACKAGES_DIR},
    logs::FileProgress,
    patching::PatchInstaller,
    task_op,
};
use gamel10n_engines::{
    AdapterHandle, PackageManifest, ReadOnlySource, adaptation::AdaptationInputs,
    protocol::ProbeResult,
};
use gamel10n_translation::{
    files::{hash_file, read_json},
    storage::SHA256_HEX_LEN,
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    sync::Arc,
};

impl Application {
    pub(super) async fn build_source(
        &self,
        id: &str,
        cached: &Arc<CachedAnalysis>,
        cancellation: &CancellationToken,
    ) -> Result<
        (
            AdapterHandle,
            ReadOnlySource,
            Vec<String>,
            BTreeMap<String, String>,
            Option<ProbeResult>,
        ),
        CoreError,
    > {
        if let Ok(stored) = cached.native() {
            let project = self.store.get(id).await?;
            let root = self.project_directory(id)?;
            let baseline = Arc::clone(cached);
            let token = cancellation.clone();
            let operation = self
                .task_state(id)
                .await
                .map(|task| task.operation)
                .unwrap_or_else(|| task_op::BUILD.into());
            let data = self.data_directory().to_owned();
            let (adapter, source) = self
                .run_file_task(id, &operation, move |progress| {
                    let stored = baseline.native()?;
                    let adapter = stored.resolve_adapter(&data)?;
                    let inputs = source_inputs(
                        &root,
                        &project.game_directory,
                        Some(stored),
                        &token,
                        Some(progress.clone()),
                    )?;
                    let (source, _) = prepare_source(
                        &root,
                        &project.game_directory,
                        &stored.resource_files,
                        Some(&inputs),
                        &token,
                        Some(progress),
                    )?;
                    Ok((adapter, source))
                })
                .await?;
            return Ok((
                adapter,
                source,
                stored.resource_files.clone(),
                stored.source_hashes.clone(),
                stored.probe.clone(),
            ));
        }
        let root = self.project_directory(id)?;
        let record: Value = read_json(&root.join("source.json"))?;
        let directory = resolve_relative(
            &root,
            record
                .get("directory")
                .and_then(Value::as_str)
                .ok_or_else(|| CoreError::InvalidData("原文快照记录缺少目录。".into()))?,
        )?;
        crate::cleanup::require_source_materials(&directory)?;
        let probe: ProbeResult = serde_json::from_value(
            record
                .get("probe")
                .cloned()
                .ok_or_else(|| CoreError::InvalidData("缺少保存的资源探测记录。".into()))?,
        )
        .map_err(|e| CoreError::InvalidData(e.to_string()))?;
        let package = resolve_relative(
            &self
                .data_directory()
                .join(EXTENSIONS_DIR)
                .join(PACKAGES_DIR),
            &format!("{}/{}", probe.adapter_id, probe.adapter_version),
        )?;
        let adapter = if package.is_dir() {
            let adapter_id = probe.adapter_id.clone();
            let version = probe.adapter_version.clone();
            tokio::task::spawn_blocking(move || {
                PackageManifest::pinned_handle(&package, &adapter_id, &version)
            })
            .await??
        } else {
            AdapterHandle::builtin_from_id(&probe.adapter_id).ok_or_else(|| {
                CoreError::InvalidData(format!(
                    "适配器 {} {} 不存在或无法执行；已保存译文可继续校对和翻译。",
                    probe.adapter_id, probe.adapter_version
                ))
            })?
        };
        let mut hashes = BTreeMap::new();
        for item in record
            .get("files")
            .and_then(Value::as_array)
            .ok_or_else(|| CoreError::InvalidData("原文快照记录缺少文件。".into()))?
        {
            let path = item
                .get("relativePath")
                .and_then(Value::as_str)
                .ok_or_else(|| CoreError::InvalidData("无效的资源记录。".into()))?;
            let hash = item
                .get("sha256")
                .and_then(Value::as_str)
                .ok_or_else(|| CoreError::InvalidData("资源缺少哈希。".into()))?;
            hashes.insert(path.to_owned(), hash.to_owned());
        }
        let inputs = AdaptationInputs {
            files: hashes
                .keys()
                .map(|relative| Ok((relative.clone(), resolve_relative(&directory, relative)?)))
                .collect::<Result<_, CoreError>>()?,
            hashes,
            ..Default::default()
        };
        let (source, hashes) = prepare_source(
            &root,
            &directory,
            &inputs.hashes.keys().cloned().collect::<Vec<_>>(),
            Some(&inputs),
            cancellation,
            None,
        )?;
        Ok((
            adapter,
            source,
            probe.required_files.clone(),
            hashes,
            Some(probe),
        ))
    }
}

/// Binds baseline text identities to their recorded bytes without changing any source files.
pub(super) fn adaptation_inputs(
    project: &Path,
    game: &Path,
    baseline: Option<&ResidentAnalysis>,
    cancellation: &CancellationToken,
    progress: Option<FileProgress>,
) -> Result<AdaptationInputs, CoreError> {
    let mut inputs = source_inputs(project, game, baseline, cancellation, progress)?;
    if let Some(analysis) = baseline {
        inputs.baseline_extraction = Arc::downgrade(&analysis.extraction);
    }
    for (relative, expected) in baseline
        .into_iter()
        .flat_map(|baseline| &baseline.source_hashes)
    {
        if cancellation.is_cancelled() {
            return Err(gamel10n_engines::EngineError::Cancelled.into());
        }
        if !hash_file(&inputs.file(game, relative)?)?.eq_ignore_ascii_case(expected) {
            return Err(CoreError::InvalidData(format!(
                "适配输入与已有提取资源的哈希不一致：{relative}"
            )));
        }
    }
    Ok(inputs)
}

/// Resolves baseline paths; callers validate their bytes before using them.
pub(crate) fn source_inputs(
    project: &Path,
    game: &Path,
    baseline: Option<&ResidentAnalysis>,
    cancellation: &CancellationToken,
    progress: Option<FileProgress>,
) -> Result<AdaptationInputs, CoreError> {
    let mut installer = PatchInstaller::new(project);
    if let Some(progress) = &progress {
        installer = installer.with_progress(progress.clone());
    }
    let mut inputs = AdaptationInputs::default();
    let mut bound = BTreeSet::new();
    if let Some(baseline) = baseline {
        if baseline
            .source_directory
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
        {
            return Err(CoreError::InvalidData(
                "已有资源快照路径包含上级目录。".into(),
            ));
        }
        let sources = std::path::absolute(project.join(SOURCES_DIR))?;
        let source = std::path::absolute(&baseline.source_directory)?;
        crate::patching::check_path(&source)?;
        let reference = baseline.schema_version == ANALYSIS_SCHEMA_REFERENCE;
        if (reference && source != std::path::absolute(game)?)
            || (!reference && (source == sources || !source.starts_with(&sources)))
        {
            return Err(CoreError::InvalidData(
                "已有提取结果的资源快照不属于当前项目。".into(),
            ));
        }
        let mut resources = BTreeMap::new();
        for relative in &baseline.resource_files {
            let relative = crate::patching::normalize_relative(relative)?;
            if resources
                .insert(relative.to_lowercase(), relative)
                .is_some()
            {
                return Err(CoreError::InvalidData("已有资源清单包含重复路径。".into()));
            }
        }
        let mut hashes = BTreeMap::new();
        for (relative, hash) in &baseline.source_hashes {
            let relative = crate::patching::normalize_relative(relative)?;
            if hash.len() != SHA256_HEX_LEN || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(CoreError::InvalidData(format!(
                    "已有资源的 SHA-256 无效：{relative}"
                )));
            }
            if hashes.insert(relative.to_lowercase(), hash).is_some() {
                return Err(CoreError::InvalidData("已有资源哈希包含重复路径。".into()));
            }
        }
        if !resources.keys().eq(hashes.keys()) {
            return Err(CoreError::InvalidData(
                "已有资源清单与快照哈希不一致。".into(),
            ));
        }
        for (key, relative) in resources {
            if cancellation.is_cancelled() {
                return Err(gamel10n_engines::EngineError::Cancelled.into());
            }
            let path = if reference {
                installer.resolve_source_file(game, &relative, Some(hashes[&key]))?
            } else {
                crate::patching::safe_path(&source, &relative)?
            };
            if let Some(progress) = &progress {
                progress.file("正在查找已有提取资源", &path, &relative);
            }
            let path = match fs::metadata(&path) {
                Ok(metadata) if metadata.is_file() => path,
                Ok(_) => {
                    return Err(CoreError::InvalidData(format!(
                        "已有资源快照不是普通文件：{relative}"
                    )));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    installer.resolve_original_file(game, &relative)?
                }
                Err(error) => return Err(error.into()),
            };
            inputs
                .hashes
                .insert(relative.clone(), hashes[&key].to_ascii_lowercase());
            inputs.files.insert(relative, path);
            bound.insert(key);
        }
    }
    for entry in installer.read_journal(game)?.entries {
        if cancellation.is_cancelled() {
            return Err(gamel10n_engines::EngineError::Cancelled.into());
        }
        if let Some(backup) = entry.backup_relative_path {
            inputs
                .excluded
                .insert(crate::patching::normalize_relative(&backup)?);
        }
        let relative = crate::patching::normalize_relative(&entry.relative_path)?;
        if !entry.original_existed {
            inputs.excluded.insert(relative);
        } else if !bound.contains(&relative.to_lowercase()) {
            let source = installer.resolve_original_file(game, &relative)?;
            inputs.hashes.insert(relative.clone(), hash_file(&source)?);
            inputs.files.insert(relative, source);
        }
    }
    Ok(inputs)
}

/// Resolves original inputs and holds them for one operation without retaining copies.
pub(crate) fn prepare_source(
    project: &Path,
    game: &Path,
    files: &[String],
    inputs: Option<&AdaptationInputs>,
    cancellation: &CancellationToken,
    progress: Option<FileProgress>,
) -> Result<(ReadOnlySource, BTreeMap<String, String>), CoreError> {
    let bound_hashes: BTreeMap<_, _> = inputs
        .into_iter()
        .flat_map(|inputs| &inputs.hashes)
        .map(|(relative, hash)| (relative.replace('\\', "/").to_lowercase(), hash))
        .collect();
    let installer = PatchInstaller::new(project);
    let mut originals = BTreeMap::new();
    for relative in files {
        if cancellation.is_cancelled() {
            return Err(gamel10n_engines::EngineError::Cancelled.into());
        }
        let source = match inputs {
            Some(inputs) => inputs.file(game, relative)?,
            None => installer.resolve_original_file(game, relative)?,
        };
        originals.insert(relative.clone(), source);
    }
    let excluded = match inputs {
        Some(inputs) => inputs.excluded.clone(),
        None => installer
            .read_journal(game)?
            .entries
            .into_iter()
            .flat_map(|entry| {
                entry
                    .backup_relative_path
                    .into_iter()
                    .chain((!entry.original_existed).then_some(entry.relative_path))
            })
            .collect(),
    };
    let source = ReadOnlySource::open_excluding(game, &originals, &excluded, cancellation)?;
    let mut hashes = BTreeMap::new();
    for relative in files {
        if cancellation.is_cancelled() {
            return Err(gamel10n_engines::EngineError::Cancelled.into());
        }
        let path = resolve_relative(source.directory(), relative)?;
        if let Some(progress) = &progress {
            progress.file("正在校验原始资源", &path, relative);
        }
        let digest = hash_file(&path)?;
        if let Some(expected) = bound_hashes.get(&relative.replace('\\', "/").to_lowercase())
            && !digest.eq_ignore_ascii_case(expected)
        {
            return Err(CoreError::InvalidData(format!(
                "已绑定的原始资源发生变化：{relative}"
            )));
        }
        hashes.insert(relative.clone(), digest);
    }
    Ok((source, hashes))
}
