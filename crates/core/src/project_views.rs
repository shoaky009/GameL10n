//! Saved project details shared by desktop and command-line callers.
use std::{
    collections::HashMap,
    fmt,
    fs::File,
    io::BufReader,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use gamel10n_translation::files::{FileError, io_error, read_json};
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, Visitor};
use serde_json::Value;

use crate::{
    Application, CoreError, DEFAULT_PAGE_SIZE, GameProject, TaskState,
    engine_review::ENGINE_REVIEW_RESULT_FILE,
    engine_tasks::{ADAPTATION_PROGRESS_FILE, ADAPTATION_RESULT_FILE, PATCH_TEXTS_SUFFIX},
    workbench::WorkbenchFilter,
};

pub struct ProjectSnapshot {
    pub project: GameProject,
    pub task: Option<TaskState>,
    pub translation_progress: Option<crate::LiveTranslationProgress>,
    pub translation_preview: bool,
    pub preview_translation: Option<crate::PreviewTranslationStatus>,
    pub preview_translation_resumable: bool,
    pub has_preview_translated: bool,
    pub auto_install_after_adapt: bool,
    pub progress: Value,
    pub adaptation: Value,
    pub can_resume_adaptation: bool,
    pub can_review_engine: bool,
    pub review: Value,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FontSampleRow {
    pub unit_id: String,
    pub text: String,
    pub resource_path: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FontSamplePage {
    pub from_patch: bool,
    pub total: usize,
    pub unfiltered_total: usize,
    pub offset: usize,
    pub rows: Vec<FontSampleRow>,
}

/// Browses an immutable patch snapshot in extraction order.
pub struct PatchFontSamples(Mutex<FontSampleIndex>);

struct FontSampleIndex {
    analysis: Option<Arc<crate::application::CachedAnalysis>>,
    entries: Vec<SampleEntry>,
    filter: Option<(String, String)>,
    matches: Vec<usize>,
}

struct SampleEntry {
    id: String,
    text: String,
    unit_index: Option<usize>,
}

impl FontSampleIndex {
    fn unit(&self, entry: &SampleEntry) -> Option<&crate::TranslationUnit> {
        self.analysis
            .as_ref()?
            .extraction()
            .units
            .get(entry.unit_index?)
    }

    fn page(&mut self, filter: (String, String), offset: usize, limit: usize) -> FontSamplePage {
        if self.filter.as_ref() != Some(&filter) {
            let (query, preferred) = &filter;
            let contains = |text: &str| text.to_lowercase().contains(query);
            let mut matches = Vec::new();
            let mut preferred_index = None;
            for (index, entry) in self.entries.iter().enumerate() {
                if query.is_empty()
                    || contains(&entry.text)
                    || self.unit(entry).is_some_and(|unit| {
                        contains(&unit.resource_path)
                            || contains(&unit.source_text)
                            || unit.speaker.as_deref().is_some_and(contains)
                    })
                {
                    if entry.id == *preferred {
                        preferred_index = Some(matches.len());
                    }
                    matches.push(index);
                }
            }
            if let Some(index) = preferred_index {
                matches[..=index].rotate_right(1);
            }
            self.filter = Some(filter);
            self.matches = matches;
        }
        let total = self.matches.len();
        let offset = clamp_page_offset(offset, total, limit);
        let rows = self.matches[offset..total.min(offset + limit)]
            .iter()
            .map(|&index| {
                let entry = &self.entries[index];
                FontSampleRow {
                    unit_id: entry.id.clone(),
                    text: entry.text.clone(),
                    resource_path: self
                        .unit(entry)
                        .map(|u| u.resource_path.clone())
                        .unwrap_or_default(),
                }
            })
            .collect();
        FontSamplePage {
            from_patch: true,
            total,
            unfiltered_total: self.entries.len(),
            offset,
            rows,
        }
    }
}

impl PatchFontSamples {
    pub async fn page(
        self: &Arc<Self>,
        preferred: Option<&str>,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> Result<FontSamplePage, CoreError> {
        let samples = Arc::clone(self);
        let filter = (
            query.trim().to_lowercase(),
            preferred.unwrap_or_default().trim().to_owned(),
        );
        Ok(tokio::task::spawn_blocking(move || {
            samples.0.lock().unwrap_or_else(|e| e.into_inner()).page(
                filter,
                offset,
                limit.clamp(1, 50),
            )
        })
        .await?)
    }
}

#[derive(Default)]
pub struct PatchTextPage {
    pub texts: serde_json::Map<String, Value>,
    pub total: usize,
}

struct PatchTextMapReader {
    legacy: bool,
    skip_blank: bool,
}

impl<'de> DeserializeSeed<'de> for PatchTextMapReader {
    type Value = HashMap<String, String>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for PatchTextMapReader {
    type Value = HashMap<String, String>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an object containing patch translations")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
        let mut texts = HashMap::new();
        while let Some(id) = map.next_key::<String>()? {
            if self.legacy && id == "texts" {
                texts = map.next_value_seed(Self {
                    legacy: false,
                    skip_blank: self.skip_blank,
                })?;
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                return Ok(texts);
            }
            if let Value::String(text) = map.next_value::<Value>()?
                && (!self.skip_blank || !text.trim().is_empty())
            {
                texts.insert(id, text);
            }
        }
        Ok(texts)
    }
}

struct PatchTextPageReader {
    offset: usize,
    legacy: bool,
}

impl<'de> DeserializeSeed<'de> for PatchTextPageReader {
    type Value = PatchTextPage;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for PatchTextPageReader {
    type Value = PatchTextPage;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an object containing patch translations")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
        let mut page = PatchTextPage::default();
        while let Some(id) = map.next_key::<String>()? {
            if self.legacy && id == "texts" {
                drop(page);
                let page = map.next_value_seed(Self {
                    offset: self.offset,
                    legacy: false,
                })?;
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                return Ok(page);
            }
            if page.total >= self.offset && page.texts.len() < DEFAULT_PAGE_SIZE {
                page.texts.insert(id, map.next_value()?);
            } else {
                map.next_value::<IgnoredAny>()?;
            }
            page.total += 1;
        }
        Ok(page)
    }
}

impl Application {
    /// Optional diagnostic details cannot prevent opening valid project data.
    pub async fn project_snapshot(&self, id: &str) -> Result<ProjectSnapshot, CoreError> {
        let project = self.open_project(id).await?;
        let (task, translation_preview, preview_translation) = self.project_task_snapshot(id).await;
        let (has_preview_translated, auto_install_after_adapt) =
            self.preview_auto_install_state(id).await;
        let translation_progress = self.running_translation_progress(id).await;
        let live_progress = self.running_engine_progress(id).await;
        let directory = self.project_directory(id)?;
        tokio::task::spawn_blocking(move || {
            let mut warnings = Vec::new();
            let mut optional = |name: &str, label: &str| {
                let path = directory.join(name);
                match read_json::<Value>(&path) {
                    Ok(value) => value,
                    Err(gamel10n_translation::files::FileError::Io { source, .. })
                        if source.kind() == std::io::ErrorKind::NotFound =>
                    {
                        Value::Null
                    }
                    Err(error) => {
                        warnings.push(format!("{label}暂时无法读取：{error}"));
                        Value::Null
                    }
                }
            };
            let progress = if task.as_ref().is_some_and(|task| task.running) {
                live_progress.unwrap_or(Value::Null)
            } else {
                live_progress.unwrap_or_else(|| optional(ADAPTATION_PROGRESS_FILE, "适配进度"))
            };
            let mut adaptation = optional(ADAPTATION_RESULT_FILE, "适配详情");
            let review = optional(ENGINE_REVIEW_RESULT_FILE, "经验总结");
            let session = if task.as_ref().is_some_and(|task| task.running) {
                None
            } else {
                match crate::engine_tasks::resumable_adaptation(&directory, task.as_ref()) {
                    Ok(saved) => saved,
                    Err(error) => {
                        warnings.push(format!("无法读取智能识别会话：{error}"));
                        None
                    }
                }
            };
            // The session is checkpointed before the result file is replaced.
            if adaptation["blocker"]["kind"] == "needs_input"
                && session.as_ref().is_none_or(|saved| !saved.waiting_for_user())
                && let Some(report) = adaptation.as_object_mut()
            {
                report.remove("blocker");
            }
            let can_review_engine = if task.as_ref().is_some_and(|task| {
                task.running
                    && matches!(
                        task.operation.as_str(),
                        crate::task_op::ADAPT | crate::task_op::RECOGNIZE
                    )
            }) {
                false
            } else {
                crate::engine_review::review_evidence_ready(
                    &directory,
                    &project.extra,
                    task.as_ref(),
                )
                .is_ok()
            };
            let preview_translation_resumable = preview_translation.is_none()
                && crate::translation_tasks::saved_preview_slot(&directory).is_some();
            let task = if task.as_ref().is_some_and(|task| task.running) {
                task
            } else {
                preview_translation
                    .as_ref()
                    .map(|run| run.task.clone())
                    .or(task)
            };
            Ok(ProjectSnapshot {
                translation_progress,
                translation_preview,
                preview_translation,
                preview_translation_resumable,
                has_preview_translated,
                auto_install_after_adapt,
                project,
                task,
                progress,
                adaptation,
                can_resume_adaptation: session.is_some(),
                can_review_engine,
                review,
                warnings,
            })
        })
        .await?
    }

    /// Reads up to 100 records from the current or legacy snapshot without loading the full map.
    pub async fn latest_patch_texts(
        &self,
        id: &str,
        offset: usize,
    ) -> Result<PatchTextPage, CoreError> {
        let patch = self
            .latest_patch(id)
            .await?
            .ok_or_else(|| CoreError::InvalidData("尚未生成补丁。".into()))?;
        Self::patch_text_page(patch.patch_directory, offset).await
    }

    pub(crate) fn patch_text_source(
        directory: &std::path::Path,
    ) -> Result<(std::path::PathBuf, bool), CoreError> {
        let name = directory.file_name().unwrap_or_default().to_string_lossy();
        let path = directory.with_file_name(format!("{name}{PATCH_TEXTS_SUFFIX}"));
        if path.try_exists()? {
            return Ok((path, false));
        }
        let legacy = directory.join("translation-snapshot.json");
        if legacy.try_exists()? {
            return Ok((legacy, true));
        }
        Err(CoreError::InvalidData(
            "这份旧补丁没有保存可浏览的译文快照。".into(),
        ))
    }

    pub(crate) fn read_patch_text_map(
        directory: &Path,
        skip_blank: bool,
    ) -> Result<Option<HashMap<String, String>>, CoreError> {
        let Ok((path, legacy)) = Self::patch_text_source(directory) else {
            return Ok(None);
        };
        let file = File::open(&path).map_err(|error| io_error(&path, error))?;
        let mut input = serde_json::Deserializer::from_reader(BufReader::new(file));
        let texts = PatchTextMapReader { legacy, skip_blank }
            .deserialize(&mut input)
            .and_then(|map| {
                input.end()?;
                Ok(map)
            })
            .map_err(|source| FileError::Json {
                path: path.display().to_string(),
                source,
            })?;
        Ok(Some(texts))
    }

    pub(crate) async fn patch_text_page(
        directory: std::path::PathBuf,
        offset: usize,
    ) -> Result<PatchTextPage, CoreError> {
        tokio::task::spawn_blocking(move || {
            let (path, legacy) = Self::patch_text_source(&directory)?;
            let file = File::open(&path).map_err(|error| io_error(&path, error))?;
            let mut input = serde_json::Deserializer::from_reader(BufReader::new(file));
            PatchTextPageReader { offset, legacy }
                .deserialize(&mut input)
                .and_then(|page| {
                    input.end()?;
                    Ok(page)
                })
                .map_err(|source| {
                    FileError::Json {
                        path: path.display().to_string(),
                        source,
                    }
                    .into()
                })
        })
        .await?
    }

    /// Lists translated sample lines for font issue reporting.
    ///
    /// Prefers the selected/installed/latest patch snapshot in extraction order so opening lines
    /// appear first, and falls back to translated workbench entries when no snapshot is available.
    pub async fn font_feedback_samples(
        &self,
        id: &str,
        patch_directory: Option<&Path>,
        preferred_unit_id: Option<&str>,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> Result<FontSamplePage, CoreError> {
        if let Some(samples) = self.patch_font_samples(id, patch_directory).await? {
            return samples.page(preferred_unit_id, query, offset, limit).await;
        }
        self.workbench_font_samples(id, query, offset, limit).await
    }

    pub async fn patch_font_samples(
        &self,
        id: &str,
        patch_directory: Option<&Path>,
    ) -> Result<Option<Arc<PatchFontSamples>>, CoreError> {
        let Some(directory) = self.resolve_font_sample_patch(id, patch_directory).await? else {
            return Ok(None);
        };
        let Ok((path, legacy)) = Self::patch_text_source(&directory) else {
            return Ok(None);
        };
        let analysis = self.cached_analysis(id).await.ok().flatten();
        tokio::task::spawn_blocking(move || {
            let file = File::open(&path).map_err(|error| io_error(&path, error))?;
            let mut input = serde_json::Deserializer::from_reader(BufReader::new(file));
            let mut texts = PatchTextMapReader {
                legacy,
                skip_blank: true,
            }
                .deserialize(&mut input)
                .and_then(|map| {
                    input.end()?;
                    Ok(map)
                })
                .map_err(|source| FileError::Json {
                    path: path.display().to_string(),
                    source,
                })?;
            if texts.is_empty() {
                return Ok(None);
            }
            let mut entries = Vec::with_capacity(texts.len());
            if let Some(analysis) = &analysis {
                for (index, unit) in analysis.extraction().units.iter().enumerate() {
                    if let Some((id, text)) = texts.remove_entry(&unit.id) {
                        entries.push(SampleEntry {
                            id,
                            text,
                            unit_index: Some(index),
                        });
                    }
                }
            }
            let known = entries.len();
            entries.extend(texts.into_iter().map(|(id, text)| SampleEntry {
                id,
                text,
                unit_index: None,
            }));
            entries[known..].sort_unstable_by(|a, b| a.id.cmp(&b.id));
            let index = FontSampleIndex {
                analysis,
                entries,
                filter: None,
                matches: Vec::new(),
            };
            Ok(Some(Arc::new(PatchFontSamples(Mutex::new(index)))))
        })
        .await?
    }

    pub async fn workbench_font_samples(
        &self,
        id: &str,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> Result<FontSamplePage, CoreError> {
        let limit = limit.clamp(1, 50);
        let filter = WorkbenchFilter {
            query: query.trim().to_owned(),
            status: "translated".into(),
            ..Default::default()
        };
        let mut page = self.workbench_page(id, &filter, offset, limit).await?;
        if page.rows.is_empty() && page.total > 0 && offset >= page.total {
            let clamped = clamp_page_offset(offset, page.total, limit);
            page = self.workbench_page(id, &filter, clamped, limit).await?;
        }
        let rows = page
            .rows
            .into_iter()
            .filter_map(|row| {
                let text = row.text?;
                if text.trim().is_empty() {
                    return None;
                }
                Some(FontSampleRow {
                    unit_id: row.unit.id,
                    text,
                    resource_path: row.unit.resource_path,
                })
            })
            .collect();
        Ok(FontSamplePage {
            from_patch: false,
            total: page.total,
            unfiltered_total: page.summary.translated,
            offset: page.offset,
            rows,
        })
    }

    async fn resolve_font_sample_patch(
        &self,
        id: &str,
        expected_patch: Option<&Path>,
    ) -> Result<Option<PathBuf>, CoreError> {
        let installed = self.installed_feedback_patch(id).await.ok().flatten();
        let latest = self.latest_patch(id).await.ok().flatten();
        if let Some(expected) = expected_patch.filter(|path| !path.as_os_str().is_empty())
            && (installed
                .as_ref()
                .is_some_and(|patch| patch.patch_directory == expected)
                || latest
                    .as_ref()
                    .is_some_and(|patch| patch.patch_directory == expected))
        {
            return Ok(Some(expected.to_path_buf()));
        }
        Ok(installed.or(latest).map(|patch| patch.patch_directory))
    }
}

fn clamp_page_offset(offset: usize, total: usize, limit: usize) -> usize {
    if total == 0 {
        0
    } else if offset >= total {
        ((total - 1) / limit) * limit
    } else {
        offset
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn damaged_optional_details_do_not_block_valid_project_metadata() {
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        std::fs::create_dir(&game).unwrap();
        let app = Application::open(root.path().join("data"), &crate::ToolPaths::new("missing"))
            .await
            .unwrap();
        let project = app.add_project(&game).await.unwrap();
        std::fs::write(
            app.project_directory(&project.id)
                .unwrap()
                .join("adaptation-result.json"),
            "broken json",
        )
        .unwrap();
        let snapshot = app.project_snapshot(&project.id).await.unwrap();
        assert_eq!(snapshot.project.id, project.id);
        assert_eq!(snapshot.warnings.len(), 1);
        assert!(snapshot.adaptation.is_null());
    }

    #[tokio::test]
    async fn a_saved_result_cannot_reopen_a_consumed_or_removed_question() {
        use gamel10n_engines::adaptation::ADAPTATION_SESSION_PATH;
        use gamel10n_translation::files::write_json;
        use serde_json::json;

        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        std::fs::create_dir(&game).unwrap();
        let app = Application::open(root.path().join("data"), &crate::ToolPaths::new("missing"))
            .await
            .unwrap();
        let id = app.add_project(&game).await.unwrap().id;
        let directory = app.project_directory(&id).unwrap();
        let session = directory.join(ADAPTATION_SESSION_PATH);
        let result = directory.join(ADAPTATION_RESULT_FILE);
        let blocker = json!({"kind":"needs_input","nextAction":"请描述游戏画面。"});
        write_json(
            &session,
            &json!({"lastStatus":"WaitingForUser","blocker":blocker}),
        )
        .unwrap();
        write_json(
            &result,
            &json!({"status":"WaitingForUser","blocker":blocker}),
        )
        .unwrap();
        let waiting = app.project_snapshot(&id).await.unwrap();
        assert!(waiting.can_resume_adaptation);
        assert_eq!(waiting.adaptation["blocker"], blocker);

        write_json(&session, &json!({"lastStatus":"Incomplete"})).unwrap();
        let interrupted = app.project_snapshot(&id).await.unwrap();
        assert!(interrupted.can_resume_adaptation);
        assert!(interrupted.adaptation["blocker"].is_null());
        let error = app
            .resume_adaptation_with_instruction(&id, Some("是".into()))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("没有待回答的问题"));

        app.cleanup_materials(&id, &[crate::cleanup::CleanupCategory::Adaptation], None)
            .await
            .unwrap();
        let cleared = app.project_snapshot(&id).await.unwrap();
        assert!(!cleared.can_resume_adaptation);
        assert!(cleared.adaptation["blocker"].is_null());
        assert_eq!(read_json::<Value>(&result).unwrap()["blocker"], blocker);
    }

    #[tokio::test]
    async fn stopping_waiting_adaptation_ends_resume_and_preserves_reason() {
        use gamel10n_engines::adaptation::ADAPTATION_SESSION_PATH;
        use gamel10n_translation::files::write_json;
        use serde_json::json;

        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        std::fs::create_dir(&game).unwrap();
        let app = Application::open(root.path().join("data"), &crate::ToolPaths::new("missing"))
            .await
            .unwrap();
        let id = app.add_project(&game).await.unwrap().id;
        let directory = app.project_directory(&id).unwrap();
        let session = directory.join(ADAPTATION_SESSION_PATH);
        let result = directory.join(ADAPTATION_RESULT_FILE);
        let blocker = json!({
            "kind": "needs_input",
            "reason": "现有 XP3 适配器读取脚本时过滤器校验失败。",
            "nextAction": "请提供未加密脚本。",
            "question": {"type": "text", "prompt": "是否有未加密脚本？", "required": true}
        });
        write_json(
            &session,
            &json!({"lastStatus":"WaitingForUser","blocker":blocker}),
        )
        .unwrap();
        write_json(
            &result,
            &json!({
                "status": "WaitingForUser",
                "summary": "尚未生成适配器。",
                "nextAction": "请提供未加密脚本。",
                "blocker": blocker
            }),
        )
        .unwrap();

        assert!(app.stop_adaptation_session(&id).await.unwrap());
        // Calling stop again is an idempotent no-op.
        assert!(!app.stop_adaptation_session(&id).await.unwrap());

        let snapshot = app.project_snapshot(&id).await.unwrap();
        assert!(!snapshot.can_resume_adaptation);
        assert_eq!(snapshot.adaptation["status"], "Cancelled");
        assert_eq!(snapshot.adaptation["stoppedByUser"], true);
        assert_eq!(
            snapshot.adaptation["blocker"]["reason"],
            "现有 XP3 适配器读取脚本时过滤器校验失败。"
        );
        assert!(snapshot.adaptation["blocker"].get("question").is_none());
        assert_eq!(
            snapshot.project.extra["taskSummary"]["stoppedByUser"],
            json!(true)
        );
        assert!(session.is_file());
        let error = app
            .resume_adaptation_with_instruction(&id, Some("没有".into()))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("没有可继续"));
    }

    #[tokio::test]
    async fn running_task_progress_is_served_from_memory_without_reading_progress_file() {
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        std::fs::create_dir(&game).unwrap();
        let app = Application::open(root.path().join("data"), &crate::ToolPaths::new("missing"))
            .await
            .unwrap();
        let project = app.add_project(&game).await.unwrap();
        let progress_path = app
            .project_directory(&project.id)
            .unwrap()
            .join("adaptation-progress.json");
        std::fs::write(&progress_path, "broken json").unwrap();

        let _guard = app.begin(&project.id, "adapt", "正在适配").await.unwrap();
        // Before any live progress arrives, a running task must not surface stale disk progress.
        let before_live = app.project_snapshot(&project.id).await.unwrap();
        assert!(before_live.progress.is_null());
        assert!(before_live.warnings.is_empty());
        assert!(!before_live.can_review_engine);
        app.set_task_engine_progress(
            &project.id,
            serde_json::json!({"stage": "验收原文回填", "message": "正在检查原文回填。", "operation": "adapt"}),
        )
        .await;

        let snapshot = app.project_snapshot(&project.id).await.unwrap();
        assert_eq!(snapshot.progress["stage"], "验收原文回填");
        assert!(snapshot.warnings.is_empty());

        app.finish(&project.id, "adapt", Ok("完成".into()))
            .await
            .unwrap();
        std::fs::write(&progress_path, r#"{"stage":"已完成","operation":"adapt"}"#).unwrap();
        let after = app.project_snapshot(&project.id).await.unwrap();
        assert_eq!(after.progress["stage"], "已完成");
        assert!(!after.can_review_engine);

        // Completing adaptation enables review (even while translating), whereas coveragePending/incomplete blocks it.
        let session_path = app
            .project_directory(&project.id)
            .unwrap()
            .join(gamel10n_engines::review::ADAPTATION_SESSION_PATH);
        std::fs::create_dir_all(session_path.parent().unwrap()).unwrap();
        std::fs::write(&session_path, r#"{"lastStatus":"Incomplete"}"#).unwrap();
        let mut stored = app.open_project(&project.id).await.unwrap();
        stored
            .extra
            .insert("analysis".into(), serde_json::json!({"unitCount": 10}));
        app.store.save(&stored).await.unwrap();
        assert!(!app.project_snapshot(&project.id).await.unwrap().can_review_engine);

        std::fs::write(&session_path, r#"{"lastStatus":"Activated"}"#).unwrap();
        assert!(app.project_snapshot(&project.id).await.unwrap().can_review_engine);

        let _translate = app
            .begin(&project.id, crate::task_op::TRANSLATE, "正在翻译")
            .await
            .unwrap();
        assert!(app.project_snapshot(&project.id).await.unwrap().can_review_engine);
        app.finish(&project.id, crate::task_op::TRANSLATE, Ok("完成".into()))
            .await
            .unwrap();

        stored.extra.insert(
            "analysis".into(),
            serde_json::json!({"unitCount": 10, "coveragePending": true}),
        );
        app.store.save(&stored).await.unwrap();
        assert!(!app.project_snapshot(&project.id).await.unwrap().can_review_engine);
    }

    #[tokio::test]
    async fn font_feedback_samples_orders_patch_snapshot_filters_and_falls_back_to_workbench() {
        use gamel10n_engines::protocol::ExtractionResult;
        use gamel10n_translation::{TranslationUnit, files::write_json};
        use std::collections::BTreeMap;

        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        std::fs::create_dir(&game).unwrap();
        let app = Application::open(root.path().join("data"), &crate::ToolPaths::new("missing"))
            .await
            .unwrap();
        let project = app.add_project(&game).await.unwrap();
        let project_dir = app.project_directory(&project.id).unwrap();
        let units = vec![
            TranslationUnit {
                id: "z-opening".into(),
                resource_path: "scn/001.ks".into(),
                locator: "0".into(),
                source_text: "最初の一行".into(),
                context: String::new(),
                speaker: Some("主人公".into()),
                kind: "dialogue".into(),
                protected_tokens: None,
                shared_text_group: None,
            },
            TranslationUnit {
                id: "a-second".into(),
                resource_path: "scn/002.ks".into(),
                locator: "1".into(),
                source_text: "二行目".into(),
                context: String::new(),
                speaker: None,
                kind: "dialogue".into(),
                protected_tokens: None,
                shared_text_group: None,
            },
            TranslationUnit {
                id: "m-untranslated".into(),
                resource_path: "ui/menu.json".into(),
                locator: "2".into(),
                source_text: "未翻訳".into(),
                context: String::new(),
                speaker: None,
                kind: "ui".into(),
                protected_tokens: None,
                shared_text_group: None,
            },
        ];
        write_json(
            &project_dir.join("extraction/native.json"),
            &crate::StoredAnalysis {
                schema_version: 1,
                coverage_pending: false,
                fixed_output_encoding: None,
                format: "test".into(),
                source_directory: game,
                resource_files: vec!["scn/001.ks".into(), "scn/002.ks".into()],
                source_hashes: BTreeMap::new(),
                extraction: ExtractionResult {
                    units,
                    warnings: Vec::new(),
                },
                adapter: None,
                probe: None,
            },
        )
        .unwrap();

        // Without any patch snapshot, fall back to translated workbench rows only.
        app.save_translation_edit(&project.id, "a-second", "第二句译文".into(), false)
            .await
            .unwrap();
        let fallback = app
            .font_feedback_samples(&project.id, None, None, "", 0, 4)
            .await
            .unwrap();
        assert!(!fallback.from_patch);
        assert_eq!(fallback.total, 1);
        assert_eq!(fallback.unfiltered_total, 1);
        assert_eq!(fallback.rows[0].unit_id, "a-second");
        assert_eq!(fallback.rows[0].text, "第二句译文");

        // With a patch snapshot, follow extraction order (z-opening before a-second) rather than ID order.
        let patch_dir = project_dir.join("patches/trial-1");
        std::fs::create_dir_all(&patch_dir).unwrap();
        write_json(
            &project_dir.join("latest-result.json"),
            &serde_json::json!({
                "patchDirectory": "patches/trial-1",
                "totalUnits": 3,
                "translatedUnits": 2,
                "isTrial": true,
                "validation": {"passed": true},
                "warnings": [],
                "sourceFingerprint": "fp"
            }),
        )
        .unwrap();
        write_json(
            &project_dir.join(format!("patches/trial-1{PATCH_TEXTS_SUFFIX}")),
            &serde_json::json!({
                "a-second": "请确认存档。",
                "z-opening": "今天天气真好吗？"
            }),
        )
        .unwrap();
        let from_patch = app
            .font_feedback_samples(&project.id, Some(&patch_dir), None, "", 0, 4)
            .await
            .unwrap();
        assert!(from_patch.from_patch);
        assert_eq!(from_patch.total, 2);
        assert_eq!(from_patch.rows[0].unit_id, "z-opening");
        assert_eq!(from_patch.rows[0].resource_path, "scn/001.ks");
        assert_eq!(from_patch.rows[1].unit_id, "a-second");

        let snapshot = app
            .patch_font_samples(&project.id, Some(&patch_dir))
            .await
            .unwrap()
            .unwrap();
        std::fs::remove_file(project_dir.join(format!("patches/trial-1{PATCH_TEXTS_SUFFIX}")))
            .unwrap();
        // Preferred workbench unit floats to index 0, and query matches resource paths too.
        let preferred = snapshot.page(Some("a-second"), "", 0, 1).await.unwrap();
        assert_eq!(preferred.rows[0].unit_id, "a-second");

        let next = snapshot.page(Some("a-second"), "", 1, 1).await.unwrap();
        assert_eq!(next.rows[0].unit_id, "z-opening");
        let filtered = snapshot.page(None, "002.ks", 0, 4).await.unwrap();
        assert_eq!(filtered.total, 1);
        assert_eq!(filtered.unfiltered_total, 2);
        assert_eq!(filtered.rows[0].unit_id, "a-second");
    }
}
