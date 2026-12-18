//! Project terminology extraction, merging, and translated-unit impact lookup.

use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap},
    sync::{Arc, MutexGuard, atomic::Ordering},
};

use gamel10n_translation::{
    TokenUsage, TranslationUnit,
    provider::{SpeakerSample, TranslationFormat, diagnostic_codes},
    storage::DEFAULT_TARGET_LANGUAGE,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    AppEvent, Application, CancellationToken, CoreError,
    application::{TaskGuard, TaskKind},
    metrics::{STATUS_CANCELLED, STATUS_COMPLETED, STATUS_FAILED},
    settings::{DEFAULT_TRANSLATION_STYLE, FORMAT_PLAIN_TEXT, project_settings_keys},
    task_op,
    workbench::parse_terminology,
};

const MAX_SPEAKERS: usize = 60;
const MAX_SPEAKER_SAMPLES: usize = 2;
const MAX_SAMPLE_UNITS: usize = 160;
const MAX_SAMPLE_CHARS: usize = 9_000;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TerminologyCandidate {
    pub source: String,
    pub target: String,
    pub category: String,
    pub count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_target: Option<String>,
    pub selected: bool,
}

#[derive(Clone, Debug, Default)]
pub struct TerminologyExtraction {
    pub candidates: Vec<TerminologyCandidate>,
    pub usage: TokenUsage,
    pub provider_name: String,
    pub model: String,
}

#[derive(Clone, Debug, Default)]
pub struct TerminologyTaskState {
    pub running: bool,
    pub message: String,
    pub succeeded: Option<bool>,
    pub api_label: String,
    pub order: u64,
    pub result: Option<TerminologyExtraction>,
}

impl TerminologyTaskState {
    pub fn pending_candidate_count(&self) -> usize {
        if !self.running && self.succeeded == Some(true) {
            self.result
                .as_ref()
                .map_or(0, |extracted| extracted.candidates.len())
        } else {
            0
        }
    }
}

pub(crate) struct TerminologyTask {
    active: Option<Arc<()>>,
    pub(crate) state: TerminologyTaskState,
    pub(crate) cancellation: CancellationToken,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TerminologySaveResult {
    pub terminology: Value,
    pub term_count: usize,
    pub changed_terms: Vec<String>,
    pub affected_unit_ids: Vec<String>,
}

pub fn changed_terminology_keys(
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
) -> Vec<String> {
    let mut keys = Vec::new();
    for (source, target) in before {
        if after.get(source) != Some(target) {
            keys.push(source.clone());
        }
    }
    for source in after.keys() {
        if !before.contains_key(source) {
            keys.push(source.clone());
        }
    }
    keys.sort_unstable();
    keys
}

pub fn validate_term_entry(source: &str, target: &str) -> Result<(String, String), CoreError> {
    let (source, target) = validated_term(source, target)?;
    Ok((source.to_owned(), target.to_owned()))
}

fn validated_term<'a>(source: &'a str, target: &'a str) -> Result<(&'a str, &'a str), CoreError> {
    let source = source.trim();
    let target = target.trim();
    if source.is_empty() || target.is_empty() {
        return Err(CoreError::InvalidData("术语原文和译文不能为空。".into()));
    }
    if source.contains(['\r', '\n', '=']) {
        return Err(CoreError::InvalidData(
            "术语原文不能包含等号或换行。".into(),
        ));
    }
    if target.contains(['\r', '\n']) {
        return Err(CoreError::InvalidData("术语译文不能包含换行。".into()));
    }
    Ok((source, target))
}

pub fn merge_terminology_text(
    existing_raw: &str,
    entries: &[(String, String)],
) -> Result<String, CoreError> {
    use std::fmt::Write as _;
    // A repeated key keeps its first position but takes the last supplied value.
    let mut pending = BTreeMap::new();
    let mut order = Vec::new();
    for (source, target) in entries {
        let (source, target) = validated_term(source, target)?;
        if pending.insert(source, (target, false)).is_none() {
            order.push(source);
        }
    }
    let mut merged = String::with_capacity(existing_raw.len() + 1);
    for line in existing_raw.lines() {
        let key = line.split_once('=').map(|(left, _)| left.trim());
        if let Some(key) = key
            && let Some((target, replaced)) = pending.get_mut(key)
        {
            writeln!(merged, "{key}={target}").expect("writing terminology to String");
            *replaced = true;
        } else {
            merged.push_str(line);
            merged.push('\n');
        }
    }
    for key in order {
        if let Some((target, false)) = pending.get(key) {
            writeln!(merged, "{key}={target}").expect("writing terminology to String");
        }
    }
    merged.pop();
    Ok(merged)
}

fn clean_snippet(unit: &TranslationUnit, limit: usize) -> String {
    let mut text = Cow::Borrowed(unit.source_text.as_str());
    for token in unit.protected_tokens.iter().flatten() {
        text = Cow::Owned(text.replace(token, ""));
    }
    let mut chars = text
        .split_whitespace()
        .enumerate()
        .flat_map(|(i, word)| (i > 0).then_some(' ').into_iter().chain(word.chars()));
    let mut short: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        short.push('…');
    }
    short
}

pub(crate) fn build_extraction_inputs(
    units: &[TranslationUnit],
) -> (Vec<SpeakerSample>, Vec<String>) {
    let mut speaker_map: BTreeMap<&str, (usize, Vec<String>)> = BTreeMap::new();
    for unit in units {
        let Some(speaker) = unit.speaker.as_deref().map(str::trim) else {
            continue;
        };
        if speaker.is_empty()
            || speaker.contains(['\r', '\n', '='])
            || speaker.chars().count() > 32
            || !speaker.chars().any(char::is_alphanumeric)
        {
            continue;
        }
        let entry = speaker_map.entry(speaker).or_default();
        entry.0 += 1;
        if entry.1.len() < MAX_SPEAKER_SAMPLES {
            let snippet = clean_snippet(unit, 80);
            if !snippet.is_empty() && !entry.1.contains(&snippet) {
                entry.1.push(snippet);
            }
        }
    }
    let mut ranked: Vec<_> = speaker_map.into_iter().collect();
    ranked.sort_unstable_by_key(|&(name, (count, _))| (std::cmp::Reverse(count), name));
    let speakers = ranked
        .into_iter()
        .take(MAX_SPEAKERS)
        .map(|(name, (count, samples))| SpeakerSample {
            name: name.to_owned(),
            count,
            samples,
        })
        .collect();

    let mut samples = Vec::new();
    let mut total_chars = 0;
    if !units.is_empty() {
        let step = (units.len() / MAX_SAMPLE_UNITS).max(1);
        for unit in units.iter().step_by(step) {
            if samples.len() >= MAX_SAMPLE_UNITS || total_chars >= MAX_SAMPLE_CHARS {
                break;
            }
            let snippet = clean_snippet(unit, 120);
            if snippet.chars().count() < 2 {
                continue;
            }
            let line = match unit.speaker.as_deref().map(str::trim) {
                Some(speaker) if !speaker.is_empty() => ["[", speaker, "] ", &snippet].concat(),
                _ => snippet,
            };
            total_chars += line.chars().count();
            samples.push(line);
        }
    }
    (speakers, samples)
}

impl Application {
    pub(crate) fn terminology_tasks(&self) -> MutexGuard<'_, HashMap<String, TerminologyTask>> {
        self.terminology_tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn terminology_state(&self, id: &str) -> Option<TerminologyTaskState> {
        self.terminology_tasks()
            .get(id)
            .map(|task| task.state.clone())
    }

    pub fn terminology_running(&self, id: &str) -> bool {
        self.terminology_tasks()
            .get(id)
            .is_some_and(|task| task.state.running)
    }

    pub fn cancel_terminology_extraction(&self, id: &str) {
        if let Some(task) = self.terminology_tasks().get(id) {
            task.cancellation.cancel();
        }
    }

    pub fn dismiss_terminology_extraction(&self, id: &str) {
        let removed = {
            let mut tasks = self.terminology_tasks();
            if tasks.get(id).is_some_and(|task| !task.state.running) {
                tasks.remove(id).is_some()
            } else {
                false
            }
        };
        if removed {
            self.publish_terminology(id, None);
        }
    }

    fn publish_terminology(&self, id: &str, state: Option<&TerminologyTaskState>) {
        let _ = self.events.send(AppEvent::TerminologyChanged {
            project_id: id.into(),
            state: state.cloned(),
        });
    }

    async fn begin_terminology_extraction(
        &self,
        id: &str,
        cancellation: CancellationToken,
        api_label: String,
    ) -> Result<TaskGuard<'_>, CoreError> {
        let _project = self.lock_project(id).await?;
        let _lifecycle = self.project_lifecycle.lock().await;
        if self.store.get(id).await?.is_removed {
            return Err(CoreError::ProjectMissing(id.into()));
        }
        self.ensure_writable().await?;
        if self.terminology_running(id) {
            return Err(CoreError::InvalidData("此项目正在提取术语。".into()));
        }
        let state = TerminologyTaskState {
            running: true,
            message: "正在统计高频角色名与代表性文本，并调用批量 JSON 翻译 API 提取术语…".into(),
            succeeded: None,
            api_label,
            order: self.next_task_order.fetch_add(1, Ordering::Relaxed),
            result: None,
        };
        let active = Arc::new(());
        let guard = TaskGuard::new(
            self,
            id,
            TaskKind::Terminology,
            &active,
            cancellation.clone(),
        );
        self.terminology_tasks().insert(
            id.into(),
            TerminologyTask {
                active: Some(active),
                state: state.clone(),
                cancellation,
            },
        );
        self.publish_terminology(id, Some(&state));
        drop(_lifecycle);
        drop(_project);
        let log_line = if state.api_label.is_empty() {
            "正在提取术语。".to_owned()
        } else {
            format!("正在提取术语（{}）。", state.api_label)
        };
        self.log_task_message(id, &log_line).await;
        Ok(guard)
    }

    pub(crate) async fn finish_terminology_extraction(
        &self,
        id: &str,
        result: Result<&TerminologyExtraction, String>,
    ) -> Result<(), CoreError> {
        let _project = self.lock_project(id).await?;
        let cancelled = self
            .terminology_tasks()
            .get(id)
            .is_some_and(|task| task.cancellation.is_cancelled());
        if cancelled && result.is_err() {
            let removed = self.terminology_tasks().remove(id).is_some();
            if removed {
                self.publish_terminology(id, None);
            }
            drop(_project);
            self.log_task_message(id, "术语提取已停止。").await;
            return Ok(());
        }
        let message = match &result {
            Ok(extracted) if extracted.candidates.is_empty() => {
                "未提取到需要固定译名的新术语，可手动添加。".into()
            }
            Ok(extracted) => format!(
                "已提取 {} 条候选术语（{} / {}）。",
                extracted.candidates.len(),
                extracted.provider_name,
                extracted.model
            ),
            Err(error) => error.clone(),
        };
        if let Some(task) = self.terminology_tasks().get_mut(id) {
            task.active = None;
            task.state.running = false;
            task.state.succeeded = Some(result.is_ok());
            task.state.message.clone_from(&message);
            task.state.result = result.ok().cloned();
            self.publish_terminology(id, Some(&task.state));
        }
        let _ = self
            .events
            .send(AppEvent::OperationEnded(task_op::TERMINOLOGY));
        drop(_project);
        self.log_task_message(id, &message).await;
        Ok(())
    }

    /// Reports whether a selected primary or backup supports JsonBatch.
    pub async fn has_batch_translation_api(&self, id: &str) -> Result<bool, CoreError> {
        let project = self.store.get(id).await?;
        let settings = self.settings().await?;
        let (profiles, _) = settings
            .api_configuration
            .project_translation_profiles(&project.settings);
        Ok(profiles
            .iter()
            .any(|profile| profile.translation_format != FORMAT_PLAIN_TEXT))
    }

    /// Uses the first selected JsonBatch API, checking primaries before backups.
    pub async fn extract_project_terminology(
        &self,
        id: &str,
        cancellation: &CancellationToken,
    ) -> Result<TerminologyExtraction, CoreError> {
        if self.terminology_running(id) {
            return Err(CoreError::InvalidData("此项目正在提取术语。".into()));
        }
        let analysis = self
            .workbench_snapshot(id)
            .await?
            .ok_or_else(|| CoreError::InvalidData("请先识别并提取游戏文本。".into()))?;
        let providers = self.translation_providers(id).await?;
        let provider = providers
            .into_iter()
            .find(|provider| provider.translation_format() == TranslationFormat::JsonBatch)
            .ok_or_else(|| {
                CoreError::InvalidData(
                    "当前项目未配置批量 JSON 格式的翻译 API，无法自动提取术语；可手动添加术语。"
                        .into(),
                )
            })?;
        let project = self.store.get(id).await?;
        let target_language = project
            .settings
            .get(project_settings_keys::TARGET_LANGUAGE)
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .unwrap_or(DEFAULT_TARGET_LANGUAGE)
            .to_owned();
        let style = project
            .settings
            .get(project_settings_keys::STYLE)
            .and_then(Value::as_str)
            .unwrap_or(DEFAULT_TRANSLATION_STYLE)
            .to_owned();
        let existing = parse_terminology(
            project
                .settings
                .get(project_settings_keys::TERMINOLOGY)
                .unwrap_or(&Value::Null),
        );
        let sample_analysis = Arc::clone(&analysis);
        let (speakers, samples) = tokio::task::spawn_blocking(move || {
            build_extraction_inputs(&sample_analysis.extraction().units)
        })
        .await?;
        if speakers.is_empty() && samples.is_empty() {
            return Err(CoreError::InvalidData("没有可用于提取术语的文本。".into()));
        }
        if cancellation.is_cancelled() {
            return Err(CoreError::Engine(gamel10n_engines::EngineError::Cancelled));
        }
        let api_label = if provider.display_name() == provider.model() {
            provider.display_name().to_owned()
        } else {
            format!("{}（{}）", provider.display_name(), provider.model())
        };
        let task_cancellation = self
            .begin_terminology_extraction(id, cancellation.child_token(), api_label)
            .await?;
        let result = async {
            let started_at = chrono::Utc::now();
            let started = std::time::Instant::now();
            let raw_result = provider
                .extract_terminology(
                    &target_language,
                    &style,
                    &existing,
                    &speakers,
                    &samples,
                    &task_cancellation,
                )
                .await;
            let metrics_status = match &raw_result {
                Ok(_) => STATUS_COMPLETED,
                Err(error) if error.is_cancelled() => STATUS_CANCELLED,
                Err(_) => STATUS_FAILED,
            };
            self.record_single_provider_metrics(
                id,
                task_op::TERMINOLOGY,
                &provider,
                false,
                started_at,
                started.elapsed(),
                metrics_status,
            )
            .await;
            let result = raw_result.map_err(|error| {
                if error.is_cancelled() {
                    CoreError::Engine(gamel10n_engines::EngineError::Cancelled)
                } else if error.diagnostic.code == diagnostic_codes::OUTPUT_TOKEN_LIMIT {
                    CoreError::InvalidData(
                        "术语提取失败：模型输出达到长度上限，结果被截断（常见于推理模型思考过长），请重试，或将支持批量 JSON 的非推理模型设为第一个主力翻译 API。"
                            .into(),
                    )
                } else {
                    CoreError::InvalidData(format!("术语提取失败：{}", error.failure_summary()))
                }
            })?;
            let entries = result.entries;
            let usage = result.usage;
            let candidates = tokio::task::spawn_blocking(move || {
                let units = &analysis.extraction().units;
                let mut candidates: Vec<TerminologyCandidate> = entries
                    .into_iter()
                    .map(|entry| {
                        let count = units
                            .iter()
                            .filter(|unit| unit.contains_term(&entry.source))
                            .count();
                        let existing_target = existing.get(&entry.source).cloned();
                        let selected = existing_target.is_none();
                        TerminologyCandidate {
                            source: entry.source,
                            target: entry.target,
                            category: entry.category,
                            count,
                            existing_target,
                            selected,
                        }
                    })
                    .collect();
                candidates.sort_by(|left, right| {
                    right
                        .selected
                        .cmp(&left.selected)
                        .then_with(|| right.count.cmp(&left.count))
                        .then_with(|| left.source.cmp(&right.source))
                });
                candidates
            })
            .await?;
            Ok::<_, CoreError>(TerminologyExtraction {
                candidates,
                usage,
                provider_name: provider.display_name().to_owned(),
                model: provider.model().to_owned(),
            })
        }
        .await;
        self.finish_terminology_extraction(id, result.as_ref().map_err(ToString::to_string))
            .await?;
        result
    }

    /// Merges new or updated glossary entries into project settings and reports impacted translations.
    pub async fn merge_project_terminology(
        &self,
        id: &str,
        entries: &[(String, String)],
    ) -> Result<TerminologySaveResult, CoreError> {
        if entries.is_empty() {
            return Err(CoreError::InvalidData("请至少选择一条术语。".into()));
        }
        let guard = self.lock_project(id).await?;
        self.ensure_writable().await?;
        let project = self.store.get(id).await?;
        let existing = &project.settings[project_settings_keys::TERMINOLOGY];
        let merged = if let Some(map) = existing.as_object() {
            let mut map = map.clone();
            for (source, target) in entries {
                let (source, target) = validate_term_entry(source, target)?;
                map.insert(source, Value::String(target));
            }
            Value::Object(map)
        } else {
            Value::String(merge_terminology_text(
                existing.as_str().unwrap_or(""),
                entries,
            )?)
        };
        self.save_with_terminology(
            id,
            project,
            json!({project_settings_keys::TERMINOLOGY: merged}),
            guard,
        )
        .await
    }

    /// Saves raw terminology text and computes translated units affected before cache invalidation.
    pub async fn save_project_terminology_with_impact(
        &self,
        id: &str,
        terminology: String,
    ) -> Result<TerminologySaveResult, CoreError> {
        let guard = self.lock_project(id).await?;
        self.ensure_writable().await?;
        let project = self.store.get(id).await?;
        self.save_with_terminology(
            id,
            project,
            json!({project_settings_keys::TERMINOLOGY: terminology}),
            guard,
        )
        .await
    }

    /// Computes affected translated units for an arbitrary settings save before persisting it.
    pub async fn save_project_settings_with_terminology_impact(
        &self,
        id: &str,
        updates: Value,
    ) -> Result<Option<TerminologySaveResult>, CoreError> {
        if updates.get(project_settings_keys::TERMINOLOGY).is_none() {
            self.save_project_settings(id, updates).await?;
            return Ok(None);
        }
        let guard = self.lock_project(id).await?;
        self.ensure_writable().await?;
        let project = self.store.get(id).await?;
        self.save_with_terminology(id, project, updates, guard)
            .await
            .map(Some)
    }

    async fn save_with_terminology(
        &self,
        id: &str,
        project: crate::GameProject,
        updates: Value,
        guard: tokio::sync::OwnedMutexGuard<()>,
    ) -> Result<TerminologySaveResult, CoreError> {
        let terminology = &updates[project_settings_keys::TERMINOLOGY];
        let (term_count, changed_terms) = {
            let before = parse_terminology(&project.settings[project_settings_keys::TERMINOLOGY]);
            let after = parse_terminology(terminology);
            (after.len(), changed_terminology_keys(&before, &after))
        };
        let guard = Arc::new(guard);
        let affected_unit_ids = self
            .translated_unit_ids_matching_terms(project, &changed_terms, Arc::clone(&guard))
            .await?;
        let terminology = terminology.clone();
        self.save_project_settings_locked(id, updates, guard)
            .await?;
        Ok(TerminologySaveResult {
            terminology,
            term_count,
            changed_terms,
            affected_unit_ids,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{StoredAnalysis, ToolPaths, settings::ApiProfile};
    use gamel10n_engines::protocol::ExtractionResult;
    use gamel10n_translation::files::write_json;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    async fn mock_terminology_api(app: &Application, body: String) -> tokio::task::JoinHandle<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 65536];
            let _ = socket.read(&mut buf).await;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = socket.write_all(response.as_bytes()).await;
        });
        let endpoint = format!("http://{addr}/v1");
        app.save_api_profile(
            ApiProfile {
                id: "batch".into(),
                name: "Batch API".into(),
                endpoint,
                model: "fast-model".into(),
                protocol: "ChatCompletions".into(),
                translation_format: "JsonBatch".into(),
                ..Default::default()
            },
            None,
            false,
        )
        .await
        .unwrap();
        handle
    }

    async fn fixture() -> (tempfile::TempDir, Application, String) {
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        std::fs::create_dir(&game).unwrap();
        let app = Application::open(
            root.path().join("data"),
            &ToolPaths::new(root.path().join("tools")),
        )
        .await
        .unwrap();
        let id = app.add_project(&game).await.unwrap().id;
        let units = vec![
            TranslationUnit {
                id: "u0".into(),
                source_text: "アリスは王都へ旅立った。".into(),
                resource_path: "ch01.txt".into(),
                locator: "0".into(),
                context: String::new(),
                speaker: Some("アリス".into()),
                kind: "dialogue".into(),
                protected_tokens: None,
                shared_text_group: None,
            },
            TranslationUnit {
                id: "u1".into(),
                source_text: "ボブは静かに微笑んだ。".into(),
                resource_path: "ch01.txt".into(),
                locator: "1".into(),
                context: String::new(),
                speaker: Some("ボブ".into()),
                kind: "dialogue".into(),
                protected_tokens: None,
                shared_text_group: None,
            },
            TranslationUnit {
                id: "u2".into(),
                source_text: "王都の鐘が鳴る。".into(),
                resource_path: "ch02.txt".into(),
                locator: "0".into(),
                context: String::new(),
                speaker: None,
                kind: "narration".into(),
                protected_tokens: None,
                shared_text_group: None,
            },
        ];
        write_json(
            &app.project_directory(&id)
                .unwrap()
                .join("extraction/native.json"),
            &StoredAnalysis {
                schema_version: 2,
                coverage_pending: false,
                fixed_output_encoding: None,
                format: "fixture".into(),
                source_directory: game,
                resource_files: vec!["ch01.txt".into(), "ch02.txt".into()],
                source_hashes: BTreeMap::new(),
                adapter: None,
                probe: None,
                extraction: ExtractionResult {
                    units,
                    warnings: vec![],
                },
            },
        )
        .unwrap();
        (root, app, id)
    }

    #[test]
    fn terminology_samples_preserve_whitespace_token_and_unicode_boundaries() {
        let mut unit = TranslationUnit {
            id: "line".into(),
            resource_path: "story".into(),
            locator: "1".into(),
            source_text: " \t甲[br]\n\u{3000}乙😃 \r\n".into(),
            context: String::new(),
            speaker: Some(" 张三 ".into()),
            kind: "dialogue".into(),
            protected_tokens: Some(vec!["[br]".into()]),
            shared_text_group: None,
        };
        assert_eq!(clean_snippet(&unit, 4), "甲 乙😃");
        assert_eq!(clean_snippet(&unit, 3), "甲 乙…");
        assert_eq!(clean_snippet(&unit, 2), "甲 …");
        assert_eq!(clean_snippet(&unit, 0), "…");
        let first = unit.clone();
        unit.protected_tokens = None;
        unit.source_text = " \n\t".into();
        assert!(clean_snippet(&unit, 0).is_empty());
        unit.source_text = "文".repeat(121);
        let mut units = vec![first.clone(), first, unit];
        for speaker in ["Bob", "Alice"] {
            units.push(TranslationUnit {
                speaker: Some(speaker.into()),
                ..units[0].clone()
            });
        }
        let (speakers, samples) = build_extraction_inputs(&units);
        assert_eq!(speakers.len(), 3);
        assert_eq!(speakers[1].name, "Alice");
        assert_eq!(speakers[2].name, "Bob");
        assert_eq!(speakers[0].name, "张三");
        assert_eq!(speakers[0].count, 3);
        assert_eq!(
            speakers[0].samples,
            ["甲 乙😃".to_owned(), format!("{}…", "文".repeat(80))]
        );
        assert_eq!(samples[0], "[张三] 甲 乙😃");
        assert_eq!(samples[2], format!("[张三] {}…", "文".repeat(120)));
    }

    #[test]
    fn terminology_changes_report_edits_additions_and_deletions_once_in_key_order() {
        let before = parse_terminology(&json!({"B": "原文", "C": "保留", "D": "删除"}));
        let after = parse_terminology(&json!({"C": "保留", "B": "改动", "A": "新增"}));
        assert_eq!(changed_terminology_keys(&before, &after), ["A", "B", "D"]);
        assert!(changed_terminology_keys(&before, &before).is_empty());
    }

    #[test]
    fn merge_terminology_updates_in_place_and_appends_new_entries() {
        let merged = merge_terminology_text(
            "Alice=艾丽丝\nBob=鲍勃",
            &[
                ("Alice".into(), "爱丽丝".into()),
                ("Guild".into(), "公会".into()),
            ],
        )
        .unwrap();
        assert_eq!(merged, "Alice=爱丽丝\nBob=鲍勃\nGuild=公会");
        assert!(merge_terminology_text("", &[("a=b".into(), "c".into())]).is_err());
    }

    #[test]
    fn merge_terminology_preserves_lines_and_uses_the_last_value_in_first_seen_order() {
        let entries = [
            (" Z ".into(), " 最初 ".into()),
            ("A".into(), "甲=乙".into()),
            ("B".into(), "丙".into()),
            ("Z".into(), "最后".into()),
        ];
        assert_eq!(
            merge_terminology_text("\r\n A = 旧 \r\n保持原样\r\nA=早期\r\n\r\n", &entries).unwrap(),
            "\nA=甲=乙\n保持原样\nA=甲=乙\n\nZ=最后\nB=丙"
        );
        assert_eq!(
            merge_terminology_text("", &entries).unwrap(),
            "Z=最后\nA=甲=乙\nB=丙"
        );
        assert_eq!(merge_terminology_text("\n\n", &[]).unwrap(), "\n");
        assert_eq!(merge_terminology_text("", &[]).unwrap(), "");
    }

    #[tokio::test]
    async fn merging_into_an_object_glossary_preserves_existing_entries_and_format() {
        let (_root, app, id) = fixture().await;
        let original = json!({"Alice": "爱丽丝", "A=B": "带\n换行", "extra": null});
        app.save_project_settings(&id, json!({"terminology": original}))
            .await
            .unwrap();
        let result = app
            .merge_project_terminology(&id, &[("Bob".into(), "鲍勃".into())])
            .await
            .unwrap();
        let expected = json!({"Alice": "爱丽丝", "A=B": "带\n换行", "extra": null, "Bob": "鲍勃"});
        assert_eq!(result.changed_terms, ["Bob"]);
        assert_eq!(result.term_count, 3);
        assert_eq!(result.terminology, expected);
        assert_eq!(
            app.open_project(&id).await.unwrap().settings["terminology"],
            expected
        );
    }

    #[tokio::test]
    async fn concurrent_quick_adds_keep_both_terms() {
        let (_root, app, id) = fixture().await;
        let first = [("Alice".into(), "爱丽丝".into())];
        let second = [("Bob".into(), "鲍勃".into())];
        let (alice, bob) = tokio::join!(
            app.merge_project_terminology(&id, &first),
            app.merge_project_terminology(&id, &second),
        );
        assert_eq!(alice.unwrap().changed_terms, ["Alice"]);
        assert_eq!(bob.unwrap().changed_terms, ["Bob"]);
        let saved = app.open_project(&id).await.unwrap();
        assert_eq!(parse_terminology(&saved.settings["terminology"]).len(), 2);
    }

    #[tokio::test]
    async fn extraction_requires_json_batch_and_merge_tracks_affected_translated_units() {
        let (_root, app, id) = fixture().await;

        // PlainText-only translation chain cannot auto-extract terminology.
        app.save_api_profile(
            ApiProfile {
                id: "plain".into(),
                name: "Local Plain".into(),
                endpoint: "http://127.0.0.1:9/v1".into(),
                model: "local".into(),
                protocol: "ChatCompletions".into(),
                translation_format: "PlainText".into(),
                ..Default::default()
            },
            None,
            false,
        )
        .await
        .unwrap();
        assert!(!app.has_batch_translation_api(&id).await.unwrap());
        let error = app
            .extract_project_terminology(&id, &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("批量 JSON"));
        assert!(app.resident_analysis(&id).await.is_none());

        // Configure JsonBatch translation API and an existing manual term.
        let body = json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {
                    "content": r#"{"terms":[
                        {"source":"アリス","target":"爱丽丝","category":"character"},
                        {"source":"王都","target":"王都城","category":"place"}
                    ]}"#
                }
            }],
            "usage": {"prompt_tokens": 120, "completion_tokens": 40}
        })
        .to_string();
        let server = mock_terminology_api(&app, body).await;
        app.save_project_settings(
            &id,
            json!({
                "translationProfileIds": ["batch"],
                "terminology": "アリス=艾丽丝"
            }),
        )
        .await
        .unwrap();
        assert!(app.has_batch_translation_api(&id).await.unwrap());

        // Translate u0 and u1 (leave u2 untranslated).
        app.save_translation_edit(&id, "u0", "艾丽丝前往王都。".into(), true)
            .await
            .unwrap();
        app.save_translation_edit(&id, "u1", "鲍勃静静微笑。".into(), true)
            .await
            .unwrap();

        let extracted = app
            .extract_project_terminology(&id, &CancellationToken::new())
            .await
            .unwrap();
        server.await.unwrap();
        assert_eq!(extracted.candidates.len(), 2);
        // New term "王都" is sorted first and selected by default; existing "アリス" is unselected.
        assert_eq!(extracted.candidates[0].source, "王都");
        assert!(extracted.candidates[0].selected);
        assert_eq!(extracted.candidates[0].count, 2);
        assert_eq!(extracted.candidates[1].source, "アリス");
        assert!(!extracted.candidates[1].selected);
        assert_eq!(
            extracted.candidates[1].existing_target.as_deref(),
            Some("艾丽丝")
        );

        // Merging "王都=王都城" affects only translated unit u0 (u2 is untranslated, u1 doesn't contain 王都).
        let saved = app
            .merge_project_terminology(&id, &[("王都".into(), "王都城".into())])
            .await
            .unwrap();
        assert_eq!(saved.term_count, 2);
        assert_eq!(saved.affected_unit_ids, vec!["u0"]);
    }

    #[tokio::test]
    async fn failed_extraction_neither_populates_nor_evicts_the_project_cache() {
        let (_root, app, id) = fixture().await;
        for warm in [false, true] {
            let server = mock_terminology_api(
                &app,
                json!({"choices": [{"finish_reason": "length", "message": {"content": "{"}}]})
                    .to_string(),
            )
            .await;
            let cached = if warm {
                app.cached_analysis(&id).await.unwrap()
            } else {
                None
            };
            let error = app
                .extract_project_terminology(&id, &CancellationToken::new())
                .await
                .unwrap_err();
            assert!(error.to_string().contains("长度上限"), "{error}");
            server.await.unwrap();
            assert_eq!(app.terminology_state(&id).unwrap().succeeded, Some(false));
            let resident = app.resident_analysis(&id).await;
            if warm {
                assert!(Arc::ptr_eq(&cached.unwrap(), &resident.unwrap()));
            } else {
                assert!(resident.is_none());
            }
        }
    }

    #[tokio::test]
    async fn extraction_uses_live_translation_preview_during_adaptation() {
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        std::fs::create_dir(&game).unwrap();
        let app = Application::open(
            root.path().join("data"),
            &ToolPaths::new(root.path().join("tools")),
        )
        .await
        .unwrap();
        let id = app.add_project(&game).await.unwrap().id;
        let body = json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {
                    "content": r#"{"terms":[{"source":"アリス","target":"爱丽丝","category":"character"}]}"#
                }
            }],
            "usage": {"prompt_tokens": 80, "completion_tokens": 20}
        })
        .to_string();
        let server = mock_terminology_api(&app, body).await;
        app.save_project_settings(&id, json!({ "translationProfileIds": ["batch"] }))
            .await
            .unwrap();

        let _task = app.begin(&id, "adapt", "正在智能识别。").await.unwrap();
        // Before any extracted text is published, terminology extraction is rejected.
        let error = app
            .extract_project_terminology(&id, &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("识别并提取游戏文本"));

        // Once adaptation publishes a non-empty translation preview, extraction uses it.
        app.publish_translation_preview(
            &id,
            std::sync::Arc::new(ExtractionResult {
                units: vec![TranslationUnit {
                    id: "preview-0".into(),
                    source_text: "アリスは微笑んだ。".into(),
                    resource_path: "script.rpy".into(),
                    locator: "0".into(),
                    context: String::new(),
                    speaker: Some("アリス".into()),
                    kind: "dialogue".into(),
                    protected_tokens: None,
                    shared_text_group: None,
                }],
                warnings: vec![],
            }),
        )
        .await;
        let extracted = app
            .extract_project_terminology(&id, &CancellationToken::new())
            .await
            .unwrap();
        server.await.unwrap();
        assert_eq!(extracted.candidates.len(), 1);
        assert_eq!(extracted.candidates[0].source, "アリス");
        assert_eq!(extracted.candidates[0].target, "爱丽丝");
        assert_eq!(extracted.candidates[0].count, 1);

        // Merging extracted terms during adaptation also succeeds without blocking.
        let saved = app
            .merge_project_terminology(&id, &[("アリス".into(), "爱丽丝".into())])
            .await
            .unwrap();
        assert_eq!(saved.term_count, 1);
    }

    async fn gated_terminology_server(
        body: String,
    ) -> (
        String,
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let handle = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 65536];
            let _ = socket.read(&mut buf).await;
            let _ = started_tx.send(());
            let _ = release_rx.await;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = socket.write_all(response.as_bytes()).await;
        });
        (format!("http://{addr}/v1"), started_rx, release_tx, handle)
    }

    #[tokio::test]
    async fn background_terminology_extraction_tracks_per_project_state_and_cancels_cleanly() {
        let (root, app, id_a) = fixture().await;
        let game_b = root.path().join("game-b");
        std::fs::create_dir(&game_b).unwrap();
        let id_b = app.add_project(&game_b).await.unwrap().id;
        write_json(
            &app.project_directory(&id_b)
                .unwrap()
                .join("extraction/native.json"),
            &StoredAnalysis {
                schema_version: 2,
                coverage_pending: false,
                fixed_output_encoding: None,
                format: "fixture".into(),
                source_directory: game_b,
                resource_files: vec!["ch01.txt".into()],
                source_hashes: BTreeMap::new(),
                adapter: None,
                probe: None,
                extraction: ExtractionResult {
                    units: vec![TranslationUnit {
                        id: "b0".into(),
                        source_text: "シャルロットは剣を掲げた。".into(),
                        resource_path: "ch01.txt".into(),
                        locator: "0".into(),
                        context: String::new(),
                        speaker: Some("シャルロット".into()),
                        kind: "dialogue".into(),
                        protected_tokens: None,
                        shared_text_group: None,
                    }],
                    warnings: vec![],
                },
            },
        )
        .unwrap();

        let body_a = json!({
            "choices": [{
                "finish_reason": "stop",
                "message": { "content": r#"{"terms":[{"source":"王都","target":"王都城","category":"place"}]}"# }
            }],
            "usage": {"prompt_tokens": 90, "completion_tokens": 25}
        })
        .to_string();
        let body_b = json!({
            "choices": [{
                "finish_reason": "stop",
                "message": { "content": r#"{"terms":[{"source":"シャルロット","target":"夏洛特","category":"character"}]}"# }
            }]
        })
        .to_string();
        let (endpoint_a, started_a, release_a, server_a) = gated_terminology_server(body_a).await;
        let (endpoint_b, started_b, release_b, server_b) = gated_terminology_server(body_b).await;

        for (profile_id, endpoint) in [("batch-a", endpoint_a), ("batch-b", endpoint_b)] {
            app.save_api_profile(
                ApiProfile {
                    id: profile_id.into(),
                    name: profile_id.into(),
                    endpoint,
                    model: "fast-model".into(),
                    protocol: "ChatCompletions".into(),
                    translation_format: "JsonBatch".into(),
                    ..Default::default()
                },
                None,
                false,
            )
            .await
            .unwrap();
        }
        app.save_project_settings(&id_a, json!({ "translationProfileIds": ["batch-a"] }))
            .await
            .unwrap();
        app.save_project_settings(&id_b, json!({ "translationProfileIds": ["batch-b"] }))
            .await
            .unwrap();

        let app_a = app.clone();
        let project_a = id_a.clone();
        let task_a = tokio::spawn(async move {
            app_a
                .extract_project_terminology(&project_a, &CancellationToken::new())
                .await
        });
        started_a.await.unwrap();

        assert!(app.terminology_running(&id_a));
        let running_a = app.terminology_state(&id_a).unwrap();
        assert!(running_a.running);
        assert_eq!(running_a.api_label, "batch-a（fast-model）");
        assert_eq!(running_a.pending_candidate_count(), 0);

        // Same project refuses duplicate extraction and removal while active.
        let duplicate = app
            .extract_project_terminology(&id_a, &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(duplicate.to_string().contains("正在提取术语"));
        assert!(matches!(
            app.remove_projects(std::slice::from_ref(&id_a), false)
                .await,
            Err(CoreError::ProjectBusy)
        ));

        // Another project can run terminology extraction concurrently.
        let app_b = app.clone();
        let project_b = id_b.clone();
        let task_b = tokio::spawn(async move {
            app_b
                .extract_project_terminology(&project_b, &CancellationToken::new())
                .await
        });
        started_b.await.unwrap();
        assert!(app.terminology_running(&id_a));
        assert!(app.terminology_running(&id_b));
        assert!(app.resident_analysis(&id_a).await.is_none());
        assert!(app.resident_analysis(&id_b).await.is_none());

        // Cancelling project B clears its task state without affecting project A.
        app.cancel_terminology_extraction(&id_b);
        let result_b = task_b.await.unwrap();
        assert!(matches!(
            result_b,
            Err(CoreError::Engine(gamel10n_engines::EngineError::Cancelled))
        ));
        assert!(!app.terminology_running(&id_b));
        assert!(app.terminology_state(&id_b).is_none());
        assert!(app.resident_analysis(&id_b).await.is_none());
        assert!(app.terminology_running(&id_a));

        // Finishing project A retains pending candidates until explicitly dismissed.
        let _ = release_a.send(());
        let extracted = task_a.await.unwrap().unwrap();
        assert_eq!(extracted.candidates.len(), 1);
        assert!(!app.terminology_running(&id_a));
        let ready = app.terminology_state(&id_a).unwrap();
        assert_eq!(ready.succeeded, Some(true));
        assert_eq!(ready.pending_candidate_count(), 1);
        assert!(app.resident_analysis(&id_a).await.is_none());
        app.dismiss_terminology_extraction(&id_a);
        assert!(app.terminology_state(&id_a).is_none());

        let _ = release_b.send(());
        server_a.await.unwrap();
        let _ = server_b.await;
    }
}
