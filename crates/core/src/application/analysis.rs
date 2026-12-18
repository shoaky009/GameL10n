//! Loads and caches project extractions and builds patches from native analyses.

use super::{
    ANALYSIS_SCHEMA_REFERENCE, ANALYSIS_SCHEMA_SNAPSHOT, AppEvent, Application, CachedAnalysis,
    MAX_CACHE_BYTES, MAX_CACHED_PROJECTS, NATIVE_EXTRACTION_FILE, ResidentAnalysis, StoredAnalysis,
    TextPage,
};
use crate::{
    CancellationToken, CoreError, GameProject, MAX_PAGE_SIZE, patching::PATCHES_DIR,
    project_migrations::PageSources, task_op,
};
use gamel10n_engines::{
    AdapterHandle,
    protocol::{AdapterRequest, ExtractionResult, OP_BUILD, OP_VALIDATE},
};
use gamel10n_translation::{
    SharedTextGroups, TranslationUnit,
    files::{hash_text, read_json},
    validate_units,
};
use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
};

impl<T> StoredAnalysis<T> {
    pub(crate) fn resolve_adapter(
        &self,
        data: &Path,
    ) -> Result<gamel10n_engines::AdapterHandle, CoreError> {
        match &self.adapter {
            Some(reference) => reference.resolve(|id, version| {
                crate::extraction_adapter::locate_package(data, id, version)
            }),
            None => Ok(gamel10n_engines::AdapterHandle::Native {
                format: self.format.clone(),
            }),
        }
    }

    fn restore_output_encoding(&mut self, data: &Path) -> Result<(), CoreError> {
        if self.fixed_output_encoding.is_some() {
            return Ok(());
        }
        self.fixed_output_encoding = match &self.adapter {
            Some(reference) => reference
                .legacy_output_encoding(self.probe.as_ref(), |id, version| {
                    crate::extraction_adapter::locate_package(data, id, version)
                })?,
            None => self
                .resolve_adapter(data)?
                .fixed_output_encoding(self.probe.as_ref())?,
        };
        Ok(())
    }

    pub(crate) fn output_encoding_warning(&self, target_language: &str) -> Option<String> {
        let encoding = self.fixed_output_encoding?;
        if encoding.incompatible_with_language(target_language) {
            Some(format!(
                "当前适配器仅能回填 {} 可表示的字符，无法完整支持目标语言（{target_language}）。建议先使用智能适配配置编码和字体支持，再进行全量翻译。",
                encoding.label()
            ))
        } else {
            None
        }
    }
}

pub(crate) fn load_analysis(
    directory: &Path,
    project: &GameProject,
) -> Result<Option<CachedAnalysis>, CoreError> {
    let path = directory.join(NATIVE_EXTRACTION_FILE);
    if path.is_file() {
        let stamp = crate::project_migrations::stamp(&path)?;
        let mut markers = BTreeMap::new();
        let mut native: ResidentAnalysis = read_json(&path)?;
        if !matches!(
            native.schema_version,
            ANALYSIS_SCHEMA_SNAPSHOT | ANALYSIS_SCHEMA_REFERENCE
        ) {
            return Err(CoreError::InvalidData(
                "不支持的提取缓存版本，请重新提取。".into(),
            ));
        }
        validate_units(&native.extraction.units)?;
        // The saved extraction remains browsable if its runtime package is unavailable.
        if let Some(data) = directory.parent().and_then(Path::parent) {
            let _ = native.restore_output_encoding(data);
        }
        if let Some(reference) = &native.adapter {
            let excluded = reference.incompatible_resources_with(&native.resource_files, |file| {
                let exists =
                    gamel10n_engines::discovery::resolve_relative(&project.game_directory, file)
                        .is_ok_and(|p| p.is_file());
                markers.insert(file.to_owned(), exists);
                exists
            });
            if !excluded.is_empty() {
                Arc::make_mut(&mut native.extraction)
                    .units
                    .retain(|unit| !excluded.contains(&unit.resource_path));
                if native.extraction.units.is_empty() {
                    return Ok(None);
                }
                native
                    .resource_files
                    .retain(|path| !excluded.contains(path));
                native
                    .source_hashes
                    .retain(|path, _| !excluded.contains(path));
                if let Some(probe) = &mut native.probe {
                    probe.required_files.retain(|path| !excluded.contains(path));
                }
            }
        }
        return Ok(Some(CachedAnalysis::Native {
            data: Box::new(native),
            stamp,
            markers,
        }));
    }
    Ok(crate::legacy::load(directory, project)?.map(CachedAnalysis::Legacy))
}

impl CachedAnalysis {
    pub(crate) fn extraction(&self) -> &ExtractionResult {
        match self {
            Self::Native { data, .. } => &data.extraction,
            Self::Legacy(extraction) => extraction,
            Self::Preview(extraction) => extraction,
        }
    }

    pub(crate) fn native(&self) -> Result<&ResidentAnalysis, CoreError> {
        match self {
            Self::Native { data, .. } => Ok(data),
            Self::Preview(_) => Err(CoreError::InvalidData(
                "补丁需要已完成识别的正式文本。".into(),
            )),
            Self::Legacy(_) => Err(CoreError::InvalidData(
                "已有旧版提取结果可浏览；对应引擎的补丁构建尚未迁入，不能改用通用脚本格式回填。"
                    .into(),
            )),
        }
    }

    fn retained_bytes(&self) -> usize {
        self.extraction()
            .units
            .iter()
            .map(|unit| {
                std::mem::size_of::<TranslationUnit>()
                    + unit.id.len()
                    + unit.resource_path.len()
                    + unit.locator.len()
                    + unit.source_text.len()
                    + unit.context.len()
                    + unit.kind.len()
                    + unit.speaker.as_ref().map_or(0, String::len)
                    + unit.shared_text_group.as_ref().map_or(0, String::len)
                    + unit
                        .protected_tokens
                        .as_ref()
                        .map_or(0, |tokens| tokens.iter().map(String::len).sum())
            })
            .sum()
    }
}

#[derive(Default)]
pub(super) struct AnalysisCache {
    entries: VecDeque<(String, Arc<CachedAnalysis>, usize)>,
    retained_bytes: usize,
}

impl AnalysisCache {
    fn get(&mut self, id: &str) -> Option<Arc<CachedAnalysis>> {
        let position = self.entries.iter().position(|(key, _, _)| key == id)?;
        let entry = self.entries.remove(position)?;
        let result = Arc::clone(&entry.1);
        self.entries.push_back(entry);
        Some(result)
    }

    fn remove(&mut self, id: &str) -> Option<Arc<CachedAnalysis>> {
        let position = self.entries.iter().position(|(key, _, _)| key == id)?;
        let (_, analysis, bytes) = self.entries.remove(position)?;
        self.retained_bytes -= bytes;
        Some(analysis)
    }

    fn insert(&mut self, id: &str, analysis: Arc<CachedAnalysis>) {
        self.remove(id);
        let bytes = analysis.retained_bytes();
        self.retained_bytes += bytes;
        self.entries.push_back((id.into(), analysis, bytes));
        // Keep the current large project, but do not retain every game ever opened.
        while self.entries.len() > 1
            && (self.entries.len() > MAX_CACHED_PROJECTS || self.retained_bytes > MAX_CACHE_BYTES)
        {
            if let Some((_, _, bytes)) = self.entries.pop_front() {
                self.retained_bytes -= bytes;
            }
        }
    }
}

enum Retention {
    Cached,
    TaskOnly,
}

impl Application {
    pub(crate) fn page_sources(&self) -> impl Fn(&str) -> PageSources + use<> {
        let analyses = Arc::clone(&self.analysis);
        let workbenches = Arc::clone(&self.workbenches);
        move |id| PageSources {
            workbench: workbenches
                .try_lock()
                .ok()
                .and_then(|cache| cache.get(id).cloned()),
            analysis: analyses.try_lock().ok().and_then(|mut cache| cache.get(id)),
        }
    }

    pub(crate) async fn resident_analysis(&self, id: &str) -> Option<Arc<CachedAnalysis>> {
        self.analysis.lock().await.get(id)
    }

    pub(crate) async fn cached_analysis(
        &self,
        id: &str,
    ) -> Result<Option<Arc<CachedAnalysis>>, CoreError> {
        self.committed_analysis(id, Retention::Cached).await
    }

    async fn committed_analysis(
        &self,
        id: &str,
        retention: Retention,
    ) -> Result<Option<Arc<CachedAnalysis>>, CoreError> {
        let revision = self.workbench_revision.load(Ordering::Relaxed);
        if let Some(cached) = self.resident_analysis(id).await {
            return Ok(Some(cached));
        }
        let directory = self.store.directory(id)?;
        let project = self.store.get(id).await?;
        let stored =
            tokio::task::spawn_blocking(move || load_analysis(&directory, &project)).await??;
        let Some(stored) = stored else {
            return Ok(None);
        };
        let stored = Arc::new(stored);
        let mut cache = self.analysis.lock().await;
        if let Some(current) = cache.get(id) {
            return Ok(Some(current));
        }
        if matches!(retention, Retention::Cached)
            && self.workbench_revision.load(Ordering::Relaxed) == revision
        {
            cache.insert(id, Arc::clone(&stored));
        }
        Ok(Some(stored))
    }

    pub(crate) async fn live_workbench(&self, id: &str) -> bool {
        self.tasks.lock().await.get(id).is_some_and(|t| {
            t.preview.is_some() || t.visible_state().running || t.translation.is_some()
        })
    }

    pub(crate) async fn workbench_analysis(
        &self,
        id: &str,
    ) -> Result<Option<Arc<CachedAnalysis>>, CoreError> {
        self.read_workbench_analysis(id, Retention::Cached).await
    }

    /// Share a live preview or resident analysis, but keep a cold load local
    /// to the caller so a background read cannot pin the entire project.
    pub(crate) async fn workbench_snapshot(
        &self,
        id: &str,
    ) -> Result<Option<Arc<CachedAnalysis>>, CoreError> {
        self.read_workbench_analysis(id, Retention::TaskOnly).await
    }

    async fn read_workbench_analysis(
        &self,
        id: &str,
        retention: Retention,
    ) -> Result<Option<Arc<CachedAnalysis>>, CoreError> {
        if let Some(preview) = self
            .tasks
            .lock()
            .await
            .get(id)
            .and_then(|task| task.preview.clone())
        {
            return Ok(Some(preview));
        }
        self.committed_analysis(id, retention).await
    }

    pub async fn text_page(
        &self,
        id: &str,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> Result<TextPage, CoreError> {
        let Some(analysis) = self.workbench_analysis(id).await? else {
            return Ok(TextPage {
                total: 0,
                offset: 0,
                units: Vec::new(),
            });
        };
        if query.is_empty() {
            let all = &analysis.extraction().units;
            let offset = offset.min(all.len());
            let end = offset
                .saturating_add(limit.clamp(1, MAX_PAGE_SIZE))
                .min(all.len());
            return Ok(TextPage {
                total: all.len(),
                offset,
                units: all[offset..end].to_vec(),
            });
        }
        let query = query.to_lowercase();
        let mut total = 0;
        let mut units = Vec::new();
        for unit in &analysis.extraction().units {
            if !query.is_empty()
                && !unit.source_text.to_lowercase().contains(&query)
                && !unit.resource_path.to_lowercase().contains(&query)
            {
                continue;
            }
            if total >= offset && units.len() < limit.clamp(1, MAX_PAGE_SIZE) {
                units.push(unit.clone());
            }
            total += 1;
        }
        Ok(TextPage {
            total,
            offset,
            units,
        })
    }

    pub async fn extract_native(&self, id: &str, format: &str) -> Result<usize, CoreError> {
        let project = self.store.get(id).await?;
        let cancellation = self
            .begin(id, task_op::EXTRACT, "正在检查脚本格式。")
            .await?;
        let result = self
            .extract_native_adapter(&project, format, &cancellation)
            .await;
        self.finish(
            id,
            task_op::EXTRACT,
            result
                .as_ref()
                .map(|count| format!("提取完成，共 {count} 条文本。"))
                .map_err(ToString::to_string),
        )
        .await?;
        result
    }

    pub async fn build_native(
        &self,
        id: &str,
        translations: BTreeMap<String, String>,
    ) -> Result<PathBuf, CoreError> {
        let cancellation = self
            .begin(id, task_op::BUILD, "正在检查原始脚本和译文。")
            .await?;
        let result = self.build_inner(id, translations, &cancellation).await;
        self.finish(
            id,
            task_op::BUILD,
            result
                .as_ref()
                .map(|path| format!("补丁已生成：{}", path.display()))
                .map_err(ToString::to_string),
        )
        .await?;
        result
    }

    async fn build_inner(
        &self,
        id: &str,
        mut translations: BTreeMap<String, String>,
        cancellation: &CancellationToken,
    ) -> Result<PathBuf, CoreError> {
        let cached = self
            .cached_analysis(id)
            .await?
            .ok_or_else(|| CoreError::InvalidData("请先提取脚本文本。".into()))?;
        let analysis = cached.native()?;
        let adapter = AdapterHandle::Native {
            format: analysis.format.clone(),
        };
        let service = self.engine_service()?;
        SharedTextGroups::new(&analysis.extraction.units)?
            .expand_translations(&mut translations)?;
        gamel10n_engines::protocol::normalize_patch_translations(
            &adapter,
            analysis.probe.as_ref(),
            &analysis.extraction.units,
            &mut translations,
        );
        let project = self.store.get(id).await?;
        let root = self.store.directory(id)?;
        let baseline = Arc::clone(&cached);
        let token = cancellation.clone();
        let (source, _) = self
            .run_file_task(id, task_op::BUILD, move |progress| {
                let baseline = baseline.native()?;
                let inputs = crate::engine_tasks::source_inputs(
                    &root,
                    &project.game_directory,
                    Some(baseline),
                    &token,
                    Some(progress.clone()),
                )?;
                crate::engine_tasks::prepare_source(
                    &root,
                    &project.game_directory,
                    &baseline.resource_files,
                    Some(&inputs),
                    &token,
                    Some(progress),
                )
            })
            .await?;
        let patch_root = self.store.directory(id)?.join(PATCHES_DIR);
        fs::create_dir_all(&patch_root)?;
        let patch = tempfile::Builder::new()
            .prefix("native-")
            .tempdir_in(&patch_root)?;
        let mut request = AdapterRequest::new(OP_BUILD, source.directory());
        request.resource_files = Some(analysis.resource_files.clone());
        request.output_directory = Some(patch.path().to_path_buf());
        request.translations = Some(translations.into());
        self.progress(id, task_op::BUILD, "正在回填译文并检查脚本结构。")
            .await;
        service.execute(&adapter, &request, cancellation).await?;
        request.operation = OP_VALIDATE.into();
        let response = service.execute(&adapter, &request, cancellation).await?;
        let validation = response
            .validation
            .ok_or_else(|| CoreError::InvalidData("解析器未返回验证结果。".into()))?;
        if !validation.passed || !validation.issues.is_empty() {
            return Err(CoreError::InvalidData("补丁未通过脚本结构验证。".into()));
        }
        Ok(patch.keep())
    }

    pub(crate) async fn commit_analysis(
        &self,
        id: &str,
        mut stored: ResidentAnalysis,
    ) -> Result<(), CoreError> {
        let count = stored.extraction.units.len();
        let _project = self.lock_project(id).await?;
        let previous = self.store.get(id).await?;
        let mut project = previous.clone();
        stored.restore_output_encoding(self.data_directory())?;
        let encoding_warning = stored
            .output_encoding_warning(&crate::workbench::policy(&project.settings).target_language);
        if let Some(warning) = &encoding_warning
            && !stored.extraction.warnings.contains(warning)
        {
            Arc::make_mut(&mut stored.extraction)
                .warnings
                .push(warning.clone());
        }
        let probe = stored.probe.as_ref();
        project.extra.remove("materialsCleanup");
        project.extra.insert(
            "analysis".into(),
            serde_json::json!({
                "adapterId": probe.map(|p| p.adapter_id.as_str()).unwrap_or(&stored.format),
                "adapterVersion": probe.map(|p| p.adapter_version.as_str()).unwrap_or("native-v1"),
                "sourceFingerprint": hash_text(&serde_json::to_string(&stored.source_hashes)
                    .map_err(|e| CoreError::InvalidData(e.to_string()))?),
                "unitCount": count,
                "resourceCount": stored.resource_files.len(),
                "engineId": probe.map(|p| p.engine_id.as_str()).unwrap_or(&stored.format),
                "completedAt": chrono::Utc::now().to_rfc3339(),
                "warnings": stored.extraction.warnings,
                "fixedOutputEncoding": stored.fixed_output_encoding,
                "coveragePending": stored.coverage_pending,
                "sourceMode": if stored.schema_version == ANALYSIS_SCHEMA_REFERENCE { "reference" } else { "snapshot" },
            }),
        );
        if let Some(probe) = probe {
            project
                .extra
                .insert("adapterId".into(), serde_json::json!(probe.adapter_id));
            project.extra.insert(
                "adapterVersion".into(),
                serde_json::json!(probe.adapter_version),
            );
        }
        let (stored, project) = tokio::task::spawn_blocking(move || -> Result<_, CoreError> {
            crate::launch::discover(&mut project, stored.probe.as_ref())?;
            Ok((stored, project))
        })
        .await??;
        let stored = self
            .store
            .write_extraction(previous, &project, stored)
            .await?;
        // The extraction file is the commit point. Even if the lightweight summary
        // cannot be saved, subsequent operations must use these committed texts.
        self.analysis.lock().await.insert(
            id,
            Arc::new(CachedAnalysis::Native {
                data: Box::new(stored),
                // Only a disk load captures the resource markers used to filter these units.
                stamp: None,
                markers: BTreeMap::new(),
            }),
        );
        if let Some(entry) = self.tasks.lock().await.get_mut(id) {
            entry.clear_preview(&self.events);
        }
        self.workbenches.lock().await.remove(id);
        self.invalidate_paged_workbench(id);
        self.store.save(&project).await?;
        if let Some(warning) = encoding_warning {
            self.log_task_message(id, &warning).await;
        }
        let _ = self.events.send(AppEvent::ProjectsChanged);
        Ok(())
    }

    // A fresh extraction lacks the disk stamp and resource markers required by
    // the page builder. Release it before the library refresh loads its own copy.
    pub(super) async fn release_unindexed_workbench(&self, id: &str) {
        if !self.live_workbench(id).await
            && matches!(
                self.resident_analysis(id).await.as_deref(),
                Some(CachedAnalysis::Native { stamp: None, .. })
            )
        {
            self.release_full_workbench(id).await;
        }
    }

    // Recognition and preview translation may finish in either order. The
    // last task hands browsing back to the committed pages under the project lock.
    pub(super) async fn release_idle_workbench(&self, id: &str) {
        if !self.live_workbench(id).await {
            self.release_full_workbench(id).await;
        }
    }

    async fn release_full_workbench(&self, id: &str) {
        // Exclude in-flight cache fills and drop the large values outside both locks.
        let _released = {
            let mut analyses = self.analysis.lock().await;
            let mut workbenches = self.workbenches.lock().await;
            self.workbench_revision.fetch_add(1, Ordering::Relaxed);
            (analyses.remove(id), workbenches.remove(id))
        };
    }

    pub(crate) async fn invalidate_project_cache(&self, id: &str) {
        self.release_full_workbench(id).await;
        self.invalidate_paged_workbench(id);
        self.tasks.lock().await.remove(id);
        self.review_tasks().remove(id);
    }
}
