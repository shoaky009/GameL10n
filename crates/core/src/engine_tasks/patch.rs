//! Builds and validates patches, retaining the translations needed to retry failed builds.

use super::{
    FAILED_BUILD_FILE, FailedPatchBuild, LATEST_PATCH_RESULT_FILE, PATCH_FINGERPRINT_VERSION,
    PATCH_RESULT_SUFFIX, PATCH_TEXTS_SUFFIX, PATCH_VALIDATION_SUFFIX, PatchFingerprint,
    PatchResult,
};
use crate::{
    Application, CancellationToken, CoreError,
    application::{CachedAnalysis, resolve_relative},
    catalog::AdapterVersion,
    patching::{
        MANIFEST_FILENAME, PATCHES_DIR, PAYLOAD_DIRECTORY, TEST_STATUS_NOT_TESTED, build_manifest,
        relative_path_key, remove_unchanged_files,
    },
    task_op,
};
use gamel10n_engines::protocol::{
    AdapterRequest, BuildMode, OP_BUILD, OP_VALIDATE, PatchTextPolicy, ProbeResult,
};
use gamel10n_translation::{
    SharedTextGroups, ValidationIssue,
    files::{hash_file, hash_json, read_json, write_json, write_json_compact},
};
use serde_json::json;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

fn records_failed_build(error: &gamel10n_engines::EngineError) -> bool {
    matches!(
        error,
        gamel10n_engines::EngineError::Incompatible { .. }
            | gamel10n_engines::EngineError::Rejected(_)
            | gamel10n_engines::EngineError::Protocol(_)
            | gamel10n_engines::EngineError::Json(_)
            | gamel10n_engines::EngineError::Timeout
    )
}

impl Application {
    pub async fn generate_patch(
        &self,
        id: &str,
        unit_ids: Option<Vec<String>>,
        reviewed_only: bool,
    ) -> Result<PathBuf, CoreError> {
        let cancellation = self
            .begin(id, task_op::BUILD, "正在检查原始资源和译文。")
            .await?;
        let result = self
            .generate_patch_in_task(id, unit_ids.as_deref(), reviewed_only, &cancellation)
            .await;
        self.finish(
            id,
            task_op::BUILD,
            result
                .as_ref()
                .map(|p| format!("补丁已生成：{}。尚未验证游戏内显示。", p.display()))
                .map_err(ToString::to_string),
        )
        .await?;
        result
    }

    /// Rebuilds a full patch from all currently saved valid translations and installs it in one task.
    pub async fn rebuild_and_install_patch(&self, id: &str) -> Result<PathBuf, CoreError> {
        let cancellation = self
            .begin(id, task_op::BUILD, "正在使用最新译文重新生成补丁。")
            .await?;
        let built = self
            .generate_patch_in_task(id, None, false, &cancellation)
            .await;
        let path = match built {
            Ok(path) => path,
            Err(error) => {
                self.finish(id, task_op::BUILD, Err(error.to_string()))
                    .await?;
                return Err(error);
            }
        };
        let installed = self
            .install_patch_in_task(id, Some(&path), &cancellation)
            .await;
        self.finish(
            id,
            task_op::INSTALL,
            installed
                .as_ref()
                .map(|r| {
                    format!(
                        "补丁已重新生成并安装：写入 {} 个文件，跳过 {} 个相同文件。",
                        r.installed_files, r.unchanged_files
                    )
                })
                .map_err(ToString::to_string),
        )
        .await?;
        installed.map(|_| path)
    }

    /// Builds under an already running project task, preserving its cancellation token.
    pub(crate) async fn generate_patch_in_task(
        &self,
        id: &str,
        unit_ids: Option<&[String]>,
        reviewed_only: bool,
        cancellation: &CancellationToken,
    ) -> Result<PathBuf, CoreError> {
        let result = self
            .build_patch(id, unit_ids, reviewed_only, cancellation)
            .await;
        if let Err(CoreError::PatchTextLocation { unit_ids, .. }) = &result {
            self.set_patch_failure_units(id, unit_ids.clone()).await;
        }
        result
    }

    async fn build_patch(
        &self,
        id: &str,
        unit_ids: Option<&[String]>,
        reviewed_only: bool,
        cancellation: &CancellationToken,
    ) -> Result<PathBuf, CoreError> {
        if cancellation.is_cancelled() {
            return Err(gamel10n_engines::EngineError::Cancelled.into());
        }
        let (language, mut translations) = self
            .saved_translations_with_language(id, unit_ids, reviewed_only)
            .await?;
        if translations.is_empty() {
            return Err(CoreError::InvalidData(
                "所选范围没有可用于补丁的有效译文。".into(),
            ));
        }
        let analysis = self
            .cached_analysis(id)
            .await?
            .ok_or_else(|| CoreError::InvalidData("请先提取游戏文本。".into()))?;
        let units = &analysis.extraction().units;
        let shared_groups = SharedTextGroups::new(units)?;
        let expand = |translations: &mut BTreeMap<String, String>| {
            shared_groups
                .expand_translations(translations)
                .map_err(|error| {
                    let mut located = crate::patch_failure::LocatedUnits::default();
                    if let gamel10n_translation::TextError::ConflictingSharedText {
                        indices, ..
                    } = &error
                    {
                        for &index in indices {
                            let unit = &units[index];
                            located.add(unit, &translations[&unit.id]);
                        }
                    }
                    located.attach(error.into())
                })
        };
        let mut shared_unit_ids = expand(&mut translations)?;
        let (adapter, source_input, files, hashes, probe) =
            self.build_source(id, &analysis, cancellation).await?;
        let source = source_input.directory();
        let service = self.engine_service()?;
        let copies = service
            .patch_translation_copies(&adapter, source, &files, units, &translations, cancellation)
            .await?;
        let copy_count = copies.translations.len();
        let mut copied_unit_ids: Vec<String> = copies.translations.keys().cloned().collect();
        if copy_count > 0 {
            self.check_patch_copies(id, &copies.translations).await?;
            translations.extend(copies.translations);
            shared_unit_ids.extend(expand(&mut translations)?);
        }
        copied_unit_ids.extend(shared_unit_ids.iter().cloned());
        let text_policy = PatchTextPolicy::for_adapter(&adapter, probe.as_ref());
        let normalized_count = text_policy.apply(units, &mut translations);
        let translations = Arc::new(translations);
        let adapter_version = adapter
            .version_identity(probe.as_ref())
            .map(|(id, version)| AdapterVersion {
                adapter_id: id.into(),
                version: version.into(),
            });
        let root = self.project_directory(id)?;
        fs::create_dir_all(root.join(PATCHES_DIR))?;
        let failed_build_path = root.join(FAILED_BUILD_FILE);
        let record_failure = async |stage: &str, error: CoreError, issues: &[ValidationIssue]| {
            if cancellation.is_cancelled() {
                return error;
            }
            let error =
                crate::patch_failure::locate(&error.to_string(), issues, &translations, units)
                    .attach(error);
            let failed = FailedPatchBuild {
                source_hashes: hashes.clone(),
                target_language: language.clone(),
                translations: Arc::clone(&translations),
                stage: stage.into(),
                diagnostic: error.to_string(),
            };
            self.record_failed_patch(id, &failed_build_path, &failed)
                .await;
            error
        };
        let target_language = probe
            .as_ref()
            .filter(|p| p.uses_target_language())
            .map(|_| language.clone());
        let fingerprint = hash_json(&PatchFingerprint {
            adapter: adapter.patch_identity()?,
            sources: &hashes,
            texts: &translations,
            version: PATCH_FINGERPRINT_VERSION,
            builder: service
                .patch_builder_fingerprint(&adapter, cancellation)
                .await?,
            additional_text_copies: (copy_count != 0).then_some(copy_count),
            shared_text_aliases: (!shared_unit_ids.is_empty()).then_some(&shared_unit_ids),
            target_language: target_language.as_deref(),
            resource_order: (files.len() > 1).then_some(&files),
            context: probe
                .iter()
                .flat_map(ProbeResult::request_context)
                .filter(|(_, value)| !value.is_null())
                .collect(),
        })
        .map_err(|e| CoreError::InvalidData(e.to_string()))?;
        let destination = root.join(PATCHES_DIR).join(&fingerprint);
        let result_record = root
            .join(PATCHES_DIR)
            .join(format!("{fingerprint}{PATCH_RESULT_SUFFIX}"));
        if destination.is_dir() && result_record.is_file() {
            let mut previous: PatchResult = read_json(&result_record)?;
            let manifest = crate::patching::read_manifest(&destination)?;
            let payload = resolve_relative(&destination, PAYLOAD_DIRECTORY)?;
            for file in &manifest.files {
                if cancellation.is_cancelled() {
                    return Err(gamel10n_engines::EngineError::Cancelled.into());
                }
                if hash_file(&resolve_relative(&payload, &file.relative_path)?)? != file.sha256 {
                    return Err(CoreError::InvalidData(
                        "已有补丁内容发生变化，请移出这份补丁后重新生成。".into(),
                    ));
                }
            }
            if cancellation.is_cancelled() {
                return Err(gamel10n_engines::EngineError::Cancelled.into());
            }
            previous.is_trial = unit_ids.is_some();
            // Keep the per-build record intact when a new selection produces identical bytes.
            previous.text_policy.get_or_insert(text_policy);
            previous
                .extra
                .entry("adapterVersionRef".into())
                .or_insert_with(|| json!(adapter_version));
            write_json(&root.join(LATEST_PATCH_RESULT_FILE), &previous)?;
            self.clear_failed_patch_if_covered(
                id,
                &failed_build_path,
                &hashes,
                &language,
                &translations,
            )
            .await;
            return Ok(destination);
        }
        let patch = tempfile::Builder::new()
            .prefix("patch-")
            .tempdir_in(root.join(PATCHES_DIR))?;
        let payload = patch.path().join(PAYLOAD_DIRECTORY);
        fs::create_dir(&payload)?;
        let mut request = AdapterRequest::new(OP_BUILD, source);
        request.resource_files = Some(files);
        request.translations = Some(translations.clone());
        request.output_directory = Some(payload);
        if let Some(language) = target_language {
            request
                .extra
                .insert("targetLanguage".into(), language.into());
        }
        if let Some(p) = &probe {
            request.set_probe_context(p);
            if p.accepts_patch_locations()
                && analysis.native().is_ok()
                && adapter_version
                    .as_ref()
                    .is_some_and(|v| v.adapter_id == p.adapter_id && v.version == p.adapter_version)
            {
                request.set_patch_locations(units);
            }
        }
        self.progress(id, task_op::BUILD, "正在回填译文并验证补丁结构。")
            .await;
        let build_result = service
            .execute_with_hashes(&adapter, &request, Some(&hashes), None, cancellation)
            .await
            .and_then(|response| {
                response.build.ok_or_else(|| {
                    gamel10n_engines::EngineError::Protocol("适配器未返回补丁文件清单。".into())
                })
            });
        let mut built = match build_result {
            Ok(built) => built,
            Err(error) => {
                if records_failed_build(&error) {
                    return Err(record_failure(OP_BUILD, error.into(), &[]).await);
                }
                return Err(error.into());
            }
        };
        built.warnings.extend(copies.warning);
        built.warnings.extend(text_policy.warning(normalized_count));
        if !shared_unit_ids.is_empty() {
            built.warnings.push(format!(
                "已将译文同步到引用同一物理文本字段的 {} 个额外位置。",
                shared_unit_ids.len()
            ));
        }
        let validation = if built.files.is_empty() {
            // With no output structure, the selected texts must match the originals below.
            gamel10n_translation::ValidationResult {
                passed: true,
                issues: Vec::new(),
                runtime_status: TEST_STATUS_NOT_TESTED.into(),
            }
        } else {
            request.operation = OP_VALIDATE.into();
            built.set_output_context(&mut request);
            let result = service
                .execute_with_hashes(&adapter, &request, Some(&hashes), None, cancellation)
                .await
                .and_then(|response| {
                    response.validation.ok_or_else(|| {
                        gamel10n_engines::EngineError::Protocol("适配器未返回结构验证结果。".into())
                    })
                });
            match result {
                Ok(validation) => validation,
                Err(error) => {
                    if records_failed_build(&error) {
                        return Err(record_failure(OP_VALIDATE, error.into(), &[]).await);
                    }
                    return Err(error.into());
                }
            }
        };
        if !validation.passed || !validation.issues.is_empty() {
            let report =
                PathBuf::from(PATCHES_DIR).join(format!("{fingerprint}{PATCH_VALIDATION_SUFFIX}"));
            let error = CoreError::InvalidData(format!(
                "补丁结构验证失败：{}。完整校验报告：{}",
                validation.issue_summary(),
                report.display()
            ));
            let error = record_failure(OP_VALIDATE, error, &validation.issues).await;
            write_json(&root.join(&report), &validation)?;
            return Err(error);
        }
        let mut manifest = build_manifest(patch.path(), &hashes)?;
        if let Some(warning) = service
            .patch_font_warning(&request, &built, units, cancellation)
            .await
        {
            built.warnings.push(warning);
        }
        manifest.launch = built.launch_target()?;
        if built.mode == BuildMode::Overlay {
            manifest.mode = built.mode;
            manifest.required_sources.clone_from(&hashes);
        }
        let declared = built
            .files
            .iter()
            .map(|f| f.replace('\\', "/").to_lowercase())
            .collect::<std::collections::HashSet<_>>();
        manifest
            .files
            .retain(|f| declared.contains(&f.relative_path.replace('\\', "/").to_lowercase()));
        if manifest.files.len() != declared.len() {
            return Err(CoreError::InvalidData(
                "补丁文件与适配器声明不一致。".into(),
            ));
        }
        remove_unchanged_files(patch.path(), &mut manifest)?;
        if manifest.files.is_empty() {
            let matching_originals = units
                .iter()
                .filter(|unit| translations.get(&unit.id) == Some(&unit.source_text))
                .count();
            if matching_originals != translations.len() {
                return Err(CoreError::InvalidData(
                    "所选译文与原文有差异，但适配器没有生成相应的补丁文件。".into(),
                ));
            }
            // An empty overlay installs the verified originals, including over a previous patch.
            manifest.mode = BuildMode::Overlay;
            manifest.required_sources.clone_from(&hashes);
        } else if manifest.mode == BuildMode::Replace {
            // Some adapters omit original files entirely, others emit byte-identical copies.
            let mut selected_sources = BTreeMap::new();
            for unit in units {
                if let Some(text) = translations.get(&unit.id) {
                    let original = selected_sources
                        .entry(unit.resource_path.as_str())
                        .or_insert(true);
                    *original &= text == &unit.source_text;
                }
            }
            let mut originals = BTreeMap::new();
            for (path, original) in selected_sources {
                *originals.entry(relative_path_key(path)).or_insert(true) &= original;
            }
            for file in &manifest.files {
                originals.remove(&relative_path_key(&file.relative_path));
            }
            manifest.required_sources = hashes
                .iter()
                .filter(|(path, _)| originals.get(&relative_path_key(path)) == Some(&true))
                .map(|(path, hash)| (path.clone(), hash.clone()))
                .collect();
        }
        if let Some(launch) = &manifest.launch
            && launch.location == gamel10n_engines::protocol::LaunchLocation::Game
        {
            let game = self.store.get(id).await?;
            crate::launch::validate_configuration(&game.game_directory, &launch.configuration)?;
        }
        write_json(&patch.path().join(MANIFEST_FILENAME), &manifest)?;
        if destination.exists() {
            return Err(CoreError::InvalidData(
                "同一补丁目录已存在但缺少提交记录，已有文件已保留。".into(),
            ));
        }
        if cancellation.is_cancelled() {
            return Err(gamel10n_engines::EngineError::Cancelled.into());
        }
        let path = destination;
        let result = PatchResult {
            patch_directory: path
                .strip_prefix(&root)
                .map(Path::to_path_buf)
                .unwrap_or_else(|_| path.clone()),
            launch_executable: built.launch_executable.filter(|_| {
                manifest.launch.as_ref().is_some_and(|launch| {
                    launch.location == gamel10n_engines::protocol::LaunchLocation::Patch
                })
            }),
            total_units: units.len(),
            translated_units: translations.len(),
            is_trial: unit_ids.is_some(),
            text_policy: Some(text_policy),
            validation: serde_json::to_value(validation)
                .map_err(|e| CoreError::InvalidData(e.to_string()))?,
            warnings: built.warnings,
            source_fingerprint: hash_json(&hashes)
                .map_err(|e| CoreError::InvalidData(e.to_string()))?,
            extra: {
                let mut extra = BTreeMap::from([
                    ("adapterVersionRef".into(), json!(adapter_version)),
                    ("launch".into(), json!(manifest.launch)),
                ]);
                if !copied_unit_ids.is_empty() {
                    extra.insert("copiedUnitIds".into(), json!(copied_unit_ids));
                }
                extra
            },
        };
        // The selection is tied to this immutable patch, so later edits do not change its preview.
        write_json_compact(
            &root.join(PATCHES_DIR).join(format!(
                "{}{PATCH_TEXTS_SUFFIX}",
                path.file_name().unwrap_or_default().to_string_lossy()
            )),
            &translations,
        )?;
        write_json(&result_record, &result)?;
        fs::rename(patch.path(), &path)?;
        write_json(&root.join(LATEST_PATCH_RESULT_FILE), &result)?;
        self.clear_failed_patch_if_covered(
            id,
            &failed_build_path,
            &hashes,
            &language,
            &translations,
        )
        .await;
        Ok::<_, CoreError>(path)
    }

    pub(super) fn patch_directory_by_id(
        &self,
        id: &str,
        patch_id: &str,
    ) -> Result<PathBuf, CoreError> {
        if Path::new(patch_id)
            .file_name()
            .and_then(|name| name.to_str())
            != Some(patch_id)
        {
            return Err(CoreError::InvalidData("补丁标识无效。".into()));
        }
        resolve_relative(&self.project_directory(id)?.join(PATCHES_DIR), patch_id)
    }

    pub(crate) fn patch_by_id(
        &self,
        id: &str,
        patch_id: &str,
    ) -> Result<Option<PatchResult>, CoreError> {
        let directory = self.patch_directory_by_id(id, patch_id)?;
        let result = directory.with_file_name(format!("{patch_id}{PATCH_RESULT_SUFFIX}"));
        if !directory.is_dir() || !result.is_file() {
            return Ok(None);
        }
        let mut patch: PatchResult = read_json(&result)?;
        patch.patch_directory = directory;
        Ok(Some(patch))
    }

    pub async fn latest_patch(&self, id: &str) -> Result<Option<PatchResult>, CoreError> {
        let root = self.project_directory(id)?;
        let path = root.join(LATEST_PATCH_RESULT_FILE);
        if !path.is_file() {
            return Ok(None);
        }
        let mut result: PatchResult = read_json(&path)?;
        if result.patch_directory.is_relative() {
            result.patch_directory =
                resolve_relative(&root, &result.patch_directory.to_string_lossy())?;
        }
        Ok(Some(result))
    }

    pub(super) async fn failed_patch_translations(
        &self,
        id: &str,
        directory: &Path,
        baseline: &Arc<CachedAnalysis>,
        target_language: &str,
        previous_failure: Option<&str>,
    ) -> Result<Option<FailedPatchBuild>, CoreError> {
        let stored = baseline.native()?;
        let path = directory.join(FAILED_BUILD_FILE);
        if path.try_exists()? {
            match read_json::<FailedPatchBuild>(&path) {
                Ok(failed)
                    if failed.source_hashes == stored.source_hashes
                        && failed.target_language == target_language =>
                {
                    return Ok(Some(failed));
                }
                Ok(_) => return Ok(None),
                Err(error) => {
                    self.log_task_message(id, &format!("无法读取上次失败构建的复测译文：{error}"))
                        .await;
                }
            }
        }
        let Some(diagnostic) = previous_failure else {
            return Ok(None);
        };
        let (language, mut translations) = match self
            .saved_translations_with_language(id, None, false)
            .await
        {
            Ok(saved) => saved,
            Err(error) => {
                self.log_task_message(id, &format!("未能从旧版构建记录恢复可复测译文：{error}"))
                    .await;
                return Ok(None);
            }
        };
        if language != target_language || translations.is_empty() {
            return Ok(None);
        }
        let units = &stored.extraction.units;
        SharedTextGroups::new(units)?.expand_translations(&mut translations)?;
        let data = self.data_directory().to_owned();
        let snapshot = Arc::clone(baseline);
        match tokio::task::spawn_blocking(move || snapshot.native()?.resolve_adapter(&data)).await?
        {
            Ok(adapter) => {
                gamel10n_engines::protocol::normalize_patch_translations(
                    &adapter,
                    stored.probe.as_ref(),
                    units,
                    &mut translations,
                );
            }
            Err(error) => {
                self.log_task_message(
                    id,
                    &format!("无法用原适配器规范化旧版构建记录，保留已保存译文：{error}"),
                )
                .await;
            }
        }
        let failed = FailedPatchBuild {
            source_hashes: stored.source_hashes.clone(),
            target_language: language,
            translations: Arc::new(translations),
            stage: OP_BUILD.into(),
            diagnostic: diagnostic.into(),
        };
        self.record_failed_patch(id, &path, &failed).await;
        Ok(Some(failed))
    }

    async fn record_failed_patch(&self, id: &str, path: &Path, failed: &FailedPatchBuild) {
        if let Err(error) = write_json_compact(path, failed) {
            self.log_task_message(id, &format!("无法保存本次失败构建的复测译文：{error}"))
                .await;
        }
    }

    async fn clear_failed_patch_if_covered(
        &self,
        id: &str,
        path: &Path,
        source_hashes: &BTreeMap<String, String>,
        target_language: &str,
        translations: &BTreeMap<String, String>,
    ) {
        if !path.is_file() {
            return;
        }
        let result = (|| -> Result<(), CoreError> {
            let failed: FailedPatchBuild = read_json(path)?;
            if failed.source_hashes != *source_hashes
                || failed.target_language != target_language
                || failed
                    .translations
                    .keys()
                    .all(|key| translations.contains_key(key))
            {
                fs::remove_file(path)?;
            }
            Ok(())
        })();
        if let Err(error) = result {
            self.log_task_message(id, &format!("无法清理已失效的构建失败记录：{error}"))
                .await;
        }
    }
}
