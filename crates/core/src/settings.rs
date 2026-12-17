//! Settings shared by the desktop and command line; unknown fields survive updates.
use crate::{AppEvent, Application, CoreError, projects::SHORT_ID_LEN};
use gamel10n_engines::{CancellationToken, ToolProcess, adaptation::AdaptationLimits};
use gamel10n_translation::{
    execution::TranslationOptions,
    files::{hash_text, read_json, write_json},
    provider::{ConnectionTestKind, RequestMetrics, diagnostic_codes},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Duration};

pub const SETTINGS_FILENAME: &str = "settings.json";
pub const PROTOCOL_CHAT_COMPLETIONS: &str = "ChatCompletions";
pub const PROTOCOL_RESPONSES: &str = "Responses";
pub const FORMAT_JSON_BATCH: &str = "JsonBatch";
pub const FORMAT_PLAIN_TEXT: &str = "PlainText";
pub const DEFAULT_CONCURRENT_TRANSLATIONS: usize = 2;
pub const MAX_CONCURRENT_TRANSLATIONS: usize = 8;
pub const DEFAULT_TRANSLATION_STYLE: &str = "自然流畅，保留人物语气、情绪和原文含义。";

/// JSON property names stored under `GameProject.settings`.
pub mod project_settings_keys {
    pub const ANALYSIS_PROFILE_ID: &str = "analysisProfileId";
    pub const REPAIR_PROFILE_ID: &str = "repairProfileId";
    pub const TRANSLATION_PROFILE_ID: &str = "translationProfileId";
    pub const TRANSLATION_PROFILE_IDS: &str = "translationProfileIds";
    pub const TRANSLATION_PRIMARY_PROFILE_COUNT: &str = "translationPrimaryProfileCount";
    pub const TARGET_LANGUAGE: &str = "targetLanguage";
    pub const STYLE: &str = "style";
    pub const TERMINOLOGY: &str = "terminology";
    pub const BATCH_SIZE: &str = "batchSize";
    pub const ADAPTATION_TOKEN_BUDGET: &str = "adaptationTokenBudget";
    pub const RECOGNITION_GOAL: &str = "recognitionGoal";
    pub const LAUNCH_METHOD: &str = "launchMethod";

    pub const INDEXED_API_SETTINGS: [&str; 5] = [
        ANALYSIS_PROFILE_ID,
        REPAIR_PROFILE_ID,
        TRANSLATION_PROFILE_IDS,
        TRANSLATION_PROFILE_ID,
        TRANSLATION_PRIMARY_PROFILE_COUNT,
    ];
}

const SETTINGS_SCHEMA_VERSION: u32 = 2;
const API_TEST_TIMEOUT: Duration = Duration::from_secs(45);
const KEY_TRANSFORM_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(not(unix))]
const CREDENTIALS_HELPER_PATH: &str = "host/credentials.py";
const KEY_OP_PROTECT: &str = "protect";
const KEY_OP_UNPROTECT: &str = "unprotect";

#[derive(Clone, Debug)]
pub struct ApiConnectionTest {
    pub passed: bool,
    pub message: String,
    pub elapsed_ms: u64,
    pub usage: RequestMetrics,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ApiProfile {
    pub id: String,
    pub name: String,
    pub endpoint: String,
    pub model: String,
    pub protocol: String,
    pub encrypted_api_key: Option<String>,
    pub requires_session_key: bool,
    pub analysis_reasoning_effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub analysis_max_output_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_concurrency: Option<usize>,
    pub translation_format: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl ApiProfile {
    pub const MAX_NAME_CHARS: usize = 80;
    pub const DEFAULT_MAX_CONCURRENCY: usize =
        gamel10n_translation::provider::OpenAiProvider::DEFAULT_MAX_CONCURRENCY;
    pub const MAX_CONCURRENCY: usize =
        gamel10n_translation::provider::OpenAiProvider::MAX_CONCURRENCY;

    pub(crate) fn translation_provider(
        &self,
        key: String,
    ) -> Result<gamel10n_translation::provider::OpenAiProvider, CoreError> {
        use gamel10n_translation::provider::{
            ApiProtocol, OpenAiProvider, ProviderSettings, TranslationFormat,
        };
        OpenAiProvider::new(ProviderSettings {
            endpoint: self.endpoint.clone(),
            api_key: key,
            model: self.model.clone(),
            protocol: if self.protocol == PROTOCOL_RESPONSES {
                ApiProtocol::Responses
            } else {
                ApiProtocol::ChatCompletions
            },
            translation_format: if self.translation_format == FORMAT_PLAIN_TEXT {
                TranslationFormat::PlainText
            } else {
                TranslationFormat::JsonBatch
            },
            analysis_reasoning_effort: self.analysis_reasoning_effort.clone(),
            max_concurrency: Some(self.concurrency_limit()?),
        })
        .map(|provider| provider.with_display_name(self.name.clone()))
        .map_err(|error| CoreError::InvalidData(error.to_string()))
    }

    /// Global maximum concurrent requests allowed for this API profile across all projects.
    pub fn concurrency_limit(&self) -> Result<usize, CoreError> {
        let limit = self
            .max_concurrency
            .unwrap_or(Self::DEFAULT_MAX_CONCURRENCY);
        if !(1..=Self::MAX_CONCURRENCY).contains(&limit) {
            return Err(CoreError::InvalidData(format!(
                "API 最大并行请求数应为 1–{}。",
                Self::MAX_CONCURRENCY
            )));
        }
        Ok(limit)
    }

    /// Maximum output tokens for each intelligent adaptation request.
    pub fn analysis_output_limit(&self) -> Result<u32, CoreError> {
        let limit = self
            .analysis_max_output_tokens
            .unwrap_or(AdaptationLimits::DEFAULT_OUTPUT_TOKENS);
        if !(AdaptationLimits::MIN_OUTPUT_TOKENS..=AdaptationLimits::MAX_OUTPUT_TOKENS)
            .contains(&limit)
        {
            return Err(CoreError::InvalidData(format!(
                "分析输出上限应为 {}–{} Token。",
                AdaptationLimits::MIN_OUTPUT_TOKENS,
                AdaptationLimits::MAX_OUTPUT_TOKENS
            )));
        }
        Ok(limit)
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ApiConfiguration {
    pub profiles: Vec<ApiProfile>,
    pub analysis_profile_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repair_profile_id: Option<String>,
    pub translation_profile_id: Option<String>,
    pub translation_profile_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub translation_primary_profile_count: Option<usize>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}
impl ApiConfiguration {
    pub fn project_analysis_profile_id<'a>(&'a self, settings: &'a Value) -> Option<&'a str> {
        settings[project_settings_keys::ANALYSIS_PROFILE_ID]
            .as_str()
            .or(self.analysis_profile_id.as_deref())
    }

    pub fn project_repair_profile_id<'a>(&'a self, settings: &'a Value) -> Option<&'a str> {
        [
            settings[project_settings_keys::REPAIR_PROFILE_ID].as_str(),
            self.repair_profile_id.as_deref(),
        ]
        .into_iter()
        .flatten()
        .find(|id| self.profiles.iter().any(|p| p.id == *id))
        .or_else(|| self.project_analysis_profile_id(settings))
    }

    pub fn chain(&self) -> Vec<String> {
        self.translation_profile_ids
            .clone()
            .unwrap_or_else(|| self.translation_profile_id.clone().into_iter().collect())
    }

    /// Returns the selected IDs and the boundary between parallel primaries and ordered backups.
    /// An explicit empty project list disables translation. Old lists have one primary.
    pub fn project_translation_groups(&self, settings: &Value) -> (Vec<String>, usize) {
        let (configured, primary_count): (Vec<&str>, _) = if let Some(ids) =
            settings[project_settings_keys::TRANSLATION_PROFILE_IDS].as_array()
        {
            let count = settings[project_settings_keys::TRANSLATION_PRIMARY_PROFILE_COUNT]
                .as_u64()
                .and_then(|count| usize::try_from(count).ok());
            (
                ids.iter().map(|id| id.as_str().unwrap_or("")).collect(),
                count,
            )
        } else if let Some(id) = settings[project_settings_keys::TRANSLATION_PROFILE_ID].as_str() {
            (vec![id], None)
        } else {
            let ids = match &self.translation_profile_ids {
                Some(ids) => ids.iter().map(String::as_str).collect(),
                None => self.translation_profile_id.as_deref().into_iter().collect(),
            };
            (ids, self.translation_primary_profile_count)
        };
        let primary_count = primary_count.unwrap_or(1);
        let mut selected = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut primaries = 0;
        for (index, id) in configured.into_iter().enumerate() {
            if !id.is_empty() && seen.insert(id) {
                selected.push(id.to_owned());
                primaries += usize::from(index < primary_count);
            }
        }
        let primaries = primaries.max(usize::from(!selected.is_empty()));
        (selected, primaries)
    }

    pub(crate) fn project_translation_profiles(
        &self,
        settings: &Value,
    ) -> (Vec<&ApiProfile>, usize) {
        let (selected, primary_count) = self.project_translation_groups(settings);
        let mut available = Vec::new();
        let mut primaries = 0;
        for (index, id) in selected.iter().enumerate() {
            if let Some(profile) = self.profiles.iter().find(|profile| profile.id == *id) {
                available.push(profile);
                primaries += usize::from(index < primary_count);
            }
        }
        let primaries = primaries.max(usize::from(!available.is_empty()));
        (available, primaries)
    }

    fn set_translation_groups(&mut self, ids: Vec<String>, primary_count: usize) {
        self.translation_profile_id = ids.first().cloned();
        self.translation_profile_ids = Some(ids);
        self.translation_primary_profile_count = Some(primary_count);
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GlobalSettings {
    pub schema_version: u32,
    pub last_game_id: Option<String>,
    pub maximum_translations: usize,
    pub adaptation_token_budget: u64,
    pub isolate_llm_execution: bool,
    pub api_configuration: ApiConfiguration,
    pub game_launch: crate::launch::GameLaunchSettings,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}
impl Default for GlobalSettings {
    fn default() -> Self {
        Self {
            schema_version: SETTINGS_SCHEMA_VERSION,
            last_game_id: None,
            maximum_translations: DEFAULT_CONCURRENT_TRANSLATIONS,
            adaptation_token_budget: AdaptationLimits::DEFAULT_TOKEN_BUDGET,
            isolate_llm_execution: cfg!(windows),
            api_configuration: ApiConfiguration::default(),
            game_launch: Default::default(),
            extra: BTreeMap::new(),
        }
    }
}

impl Application {
    /// Tests an existing profile or unsaved draft without updating settings or projects.
    pub async fn test_api_connection(
        &self,
        profile: &ApiProfile,
        key: Option<String>,
        kind: ConnectionTestKind,
        cancellation: &crate::CancellationToken,
    ) -> Result<ApiConnectionTest, CoreError> {
        let key = match key {
            Some(key) => key,
            None => self.decrypt_key(profile).await?,
        };
        if !matches!(
            profile.protocol.as_str(),
            PROTOCOL_CHAT_COMPLETIONS | PROTOCOL_RESPONSES
        ) {
            return Err(CoreError::InvalidData("API 协议无效。".into()));
        }
        let provider = profile.translation_provider(key)?;
        let started = std::time::Instant::now();
        let result = tokio::time::timeout(
            API_TEST_TIMEOUT,
            provider.test_connection(kind, cancellation),
        )
        .await;
        let (passed, message) = match result {
            Ok(Ok(())) => (
                true,
                match kind {
                    ConnectionTestKind::Translation => "翻译测试通过：响应格式正常。".into(),
                    ConnectionTestKind::Analysis => "分析测试通过：工具调用返回正常。".into(),
                },
            ),
            Ok(Err(error)) => (
                false,
                if matches!(
                    error.diagnostic.code.as_str(),
                    diagnostic_codes::CONNECTION_TOOL_CALL | diagnostic_codes::CONFIGURATION
                ) {
                    error.to_string()
                } else if error.diagnostic.code == diagnostic_codes::OUTPUT_TOKEN_LIMIT {
                    "响应达到测试长度上限，未能确认测试结果。".into()
                } else {
                    error.failure_summary()
                },
            ),
            Err(_) => (
                false,
                if provider.request_metrics().requests == 0 {
                    "等待执行超时（45 秒），可在其他模型任务结束后重试。".into()
                } else {
                    "接口响应超时（45 秒），请检查网络或模型响应速度。".into()
                },
            ),
        };
        Ok(ApiConnectionTest {
            passed,
            message,
            elapsed_ms: started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
            usage: provider.request_metrics(),
        })
    }

    pub async fn remember_project(&self, id: &str) -> Result<(), CoreError> {
        if self.settings().await?.last_game_id.as_deref() == Some(id) {
            return Ok(());
        }
        self.update_settings(|settings| {
            settings.last_game_id = Some(id.into());
            Ok(())
        })
        .await?;
        Ok(())
    }
    pub async fn settings(&self) -> Result<GlobalSettings, CoreError> {
        let _guard = self.settings_gate.lock().await;
        self.read_settings()
    }

    pub(crate) fn read_settings(&self) -> Result<GlobalSettings, CoreError> {
        let path = self.data_directory().join(SETTINGS_FILENAME);
        if !path.is_file() {
            return Ok(GlobalSettings::default());
        }
        let mut value: Value = read_json(&path)?;
        if !value.is_object() {
            return Err(CoreError::InvalidData(format!(
                "设置文件 {} 的顶层必须是 JSON 对象。",
                path.display()
            )));
        }
        if value.get("apiConfiguration").is_none_or(Value::is_null) {
            let endpoint = value.get("endpoint").and_then(Value::as_str).unwrap_or("");
            let model = value.get("model").and_then(Value::as_str).unwrap_or("");
            value["apiConfiguration"] = if endpoint.is_empty() && model.is_empty() {
                json!({})
            } else {
                json!({"profiles":[{"id":"default","name":"默认 API","endpoint":endpoint,"model":model,"protocol":value.get("protocol").cloned().unwrap_or(json!(PROTOCOL_CHAT_COMPLETIONS))}],"analysisProfileId":"default","translationProfileId":"default"})
            };
        }
        serde_json::from_value(value).map_err(|e| CoreError::InvalidData(e.to_string()))
    }

    async fn update_settings(
        &self,
        change: impl FnOnce(&mut GlobalSettings) -> Result<(), CoreError>,
    ) -> Result<GlobalSettings, CoreError> {
        self.ensure_writable().await?;
        let _guard = self.settings_gate.lock().await;
        let mut settings = self.read_settings()?;
        change(&mut settings)?;
        write_json(&self.data_directory().join(SETTINGS_FILENAME), &settings)?;
        Ok(settings)
    }

    pub async fn save_defaults(
        &self,
        analysis: Option<String>,
        chain: Vec<String>,
        budget: u64,
    ) -> Result<(), CoreError> {
        let primary_count = usize::from(!chain.is_empty());
        self.save_grouped_defaults(analysis, chain, primary_count, budget)
            .await
    }

    pub async fn save_grouped_defaults(
        &self,
        analysis: Option<String>,
        ids: Vec<String>,
        primary_count: usize,
        budget: u64,
    ) -> Result<(), CoreError> {
        self.save_grouped_defaults_inner(analysis, None, ids, primary_count, budget)
            .await
    }

    pub async fn save_grouped_api_defaults(
        &self,
        analysis: Option<String>,
        repair: Option<String>,
        ids: Vec<String>,
        primary_count: usize,
        budget: u64,
    ) -> Result<(), CoreError> {
        self.save_grouped_defaults_inner(analysis, Some(repair), ids, primary_count, budget)
            .await
    }

    async fn save_grouped_defaults_inner(
        &self,
        analysis: Option<String>,
        repair_update: Option<Option<String>>,
        ids: Vec<String>,
        primary_count: usize,
        budget: u64,
    ) -> Result<(), CoreError> {
        validate_token_budget(budget)?;
        self.update_settings(|s| {
            validate_profiles(&s.api_configuration, analysis.as_deref(), &ids)?;
            validate_primary_count(ids.len(), primary_count)?;
            if let Some(repair) = repair_update {
                validate_repair_profile(&s.api_configuration, repair.as_deref())?;
                s.api_configuration.repair_profile_id = repair;
            }
            s.api_configuration.analysis_profile_id = analysis;
            s.api_configuration
                .set_translation_groups(ids, primary_count);
            s.adaptation_token_budget = budget;
            Ok(())
        })
        .await?;
        Ok(())
    }

    pub async fn save_concurrency(&self, count: usize) -> Result<(), CoreError> {
        Self::validate_concurrency(count)?;
        self.update_settings(|s| {
            s.maximum_translations = count;
            Ok(())
        })
        .await?;
        Ok(())
    }

    fn validate_concurrency(count: usize) -> Result<(), CoreError> {
        if !(1..=MAX_CONCURRENT_TRANSLATIONS).contains(&count) {
            return Err(CoreError::InvalidData(format!(
                "并行项目数应为 1–{MAX_CONCURRENT_TRANSLATIONS}。"
            )));
        }
        Ok(())
    }

    pub async fn save_application_settings(
        &self,
        count: usize,
        isolate: bool,
        game_launch: crate::launch::GameLaunchSettings,
    ) -> Result<(), CoreError> {
        Self::validate_concurrency(count)?;
        game_launch.program(game_launch.default_method)?;
        self.update_settings(|s| {
            s.maximum_translations = count;
            s.isolate_llm_execution = isolate && cfg!(windows);
            s.game_launch = game_launch;
            Ok(())
        })
        .await?;
        Ok(())
    }

    pub async fn save_execution_isolation(&self, enabled: bool) -> Result<(), CoreError> {
        self.update_settings(|settings| {
            settings.isolate_llm_execution = enabled && cfg!(windows);
            Ok(())
        })
        .await?;
        Ok(())
    }

    pub async fn save_api_profile(
        &self,
        mut profile: ApiProfile,
        new_key: Option<String>,
        remember_key: bool,
    ) -> Result<String, CoreError> {
        if profile.name.trim().is_empty()
            || profile.name.chars().count() > ApiProfile::MAX_NAME_CHARS
            || profile.name.chars().any(char::is_control)
            || profile.model.trim().is_empty()
        {
            return Err(CoreError::InvalidData(
                "请填写有效的 API 名称和模型。".into(),
            ));
        }
        if !profile.endpoint.starts_with("http://") && !profile.endpoint.starts_with("https://") {
            return Err(CoreError::InvalidData(
                "API 地址应以 http:// 或 https:// 开头。".into(),
            ));
        }
        if !matches!(
            profile.protocol.as_str(),
            PROTOCOL_CHAT_COMPLETIONS | PROTOCOL_RESPONSES
        ) {
            return Err(CoreError::InvalidData("API 协议无效。".into()));
        }
        profile.analysis_output_limit()?;
        profile.translation_provider(new_key.clone().unwrap_or_default())?;
        if profile.id.is_empty() {
            profile.id = hash_text(&format!(
                "{}{}",
                profile.name,
                chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
            ))[..SHORT_ID_LEN]
                .to_string();
        }
        let profile_id = profile.id.clone();
        let mut session_key = None;
        if let Some(key) = &new_key {
            profile.encrypted_api_key = if key.is_empty() || !remember_key {
                None
            } else {
                Some(self.transform_key(KEY_OP_PROTECT, key).await?)
            };
            profile.requires_session_key = !remember_key && !key.is_empty();
            if profile.requires_session_key {
                session_key = Some(key.clone());
            }
        }
        self.update_settings(|s| {
            let config = &mut s.api_configuration;
            if config
                .profiles
                .iter()
                .any(|p| p.id != profile.id && p.name.eq_ignore_ascii_case(&profile.name))
            {
                return Err(CoreError::InvalidData("已有同名 API 配置。".into()));
            }
            if config.profiles.is_empty() {
                config.analysis_profile_id = Some(profile.id.clone());
                config.set_translation_groups(vec![profile.id.clone()], 1);
            }
            if let Some(existing) = config.profiles.iter_mut().find(|p| p.id == profile.id) {
                *existing = profile;
            } else {
                config.profiles.push(profile);
            }
            Ok(())
        })
        .await?;
        if new_key.is_some() {
            let mut keys = self.session_keys.lock().await;
            if let Some(key) = session_key {
                keys.insert(profile_id.clone(), key);
            } else {
                keys.remove(&profile_id);
            }
        }
        Ok(profile_id)
    }

    pub async fn delete_api_profile(&self, id: &str) -> Result<(), CoreError> {
        self.update_settings(|s| {
            let c = &mut s.api_configuration;
            c.profiles.retain(|p| p.id != id);
            if c.analysis_profile_id.as_deref() == Some(id) {
                c.analysis_profile_id = None;
            }
            if c.repair_profile_id.as_deref() == Some(id) {
                c.repair_profile_id = None;
            }
            let (profiles, primary_count) = c.project_translation_profiles(&Value::Null);
            let ids = profiles
                .into_iter()
                .map(|profile| profile.id.clone())
                .collect();
            c.set_translation_groups(ids, primary_count);
            Ok(())
        })
        .await?;
        self.session_keys.lock().await.remove(id);
        Ok(())
    }

    pub async fn decrypt_key(&self, profile: &ApiProfile) -> Result<String, CoreError> {
        if profile.requires_session_key {
            return self
                .session_keys
                .lock()
                .await
                .get(&profile.id)
                .cloned()
                .ok_or_else(|| {
                    CoreError::InvalidData(format!(
                        "“{}”的密钥只保留在上次运行中，请编辑配置重新填写。",
                        profile.name
                    ))
                });
        }
        match profile.encrypted_api_key.as_deref() {
            Some(value) if !value.is_empty() => self.transform_key(KEY_OP_UNPROTECT, value).await,
            _ => Ok(String::new()),
        }
    }
    async fn transform_key(&self, operation: &str, value: &str) -> Result<String, CoreError> {
        #[cfg(unix)]
        let helper = ToolProcess::new(self.tools.root.join("host/gamel10n-credentials"));
        #[cfg(not(unix))]
        let helper = ToolProcess::new(self.tools.python()).with_arguments([self
            .tools
            .root
            .join(CREDENTIALS_HELPER_PATH)
            .into_os_string()]);
        let response: Value = helper
            .with_timeout(KEY_TRANSFORM_TIMEOUT)
            .execute(
                &json!({"operation":operation,"value":value}),
                &CancellationToken::new(),
            )
            .await?;
        response
            .get("value")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| CoreError::InvalidData("无法读取 API 密钥，请重新填写。".into()))
    }

    pub async fn save_project_settings(&self, id: &str, updates: Value) -> Result<(), CoreError> {
        // Keep the metadata read/modify/write atomic with task-summary recovery and removal.
        let project_guard = self.lock_project(id).await?;
        self.save_project_settings_locked(id, updates, std::sync::Arc::new(project_guard))
            .await
    }

    pub(crate) async fn save_project_settings_locked(
        &self,
        id: &str,
        updates: Value,
        project_guard: std::sync::Arc<tokio::sync::OwnedMutexGuard<()>>,
    ) -> Result<(), CoreError> {
        let _lifecycle = self.project_lifecycle.lock().await;
        self.ensure_writable().await?;
        let mut project = self.store.get(id).await?;
        let Value::Object(updates) = updates else {
            return Err(CoreError::InvalidData("项目设置无效。".into()));
        };
        let mut settings = project.settings.as_object().cloned().unwrap_or_default();
        let primary_count_supplied =
            updates.contains_key(project_settings_keys::TRANSLATION_PRIMARY_PROFILE_COUNT);
        let repair_supplied = updates.contains_key(project_settings_keys::REPAIR_PROFILE_ID);
        if !primary_count_supplied
            && let Some(ids) = updates.get(project_settings_keys::TRANSLATION_PROFILE_IDS)
            && settings.get(project_settings_keys::TRANSLATION_PROFILE_IDS) != Some(ids)
        {
            // A legacy writer supplies a new ordered chain without a primary boundary.
            settings.remove(project_settings_keys::TRANSLATION_PRIMARY_PROFILE_COUNT);
        }
        for (key, value) in updates {
            if value.is_null() {
                settings.remove(&key);
            } else {
                settings.insert(key, value);
            }
        }
        if primary_count_supplied
            && let Some(count) =
                settings.get(project_settings_keys::TRANSLATION_PRIMARY_PROFILE_COUNT)
        {
            let count = count
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(|| CoreError::InvalidData("主力翻译 API 数量无效。".into()))?;
            let ids = settings
                .get(project_settings_keys::TRANSLATION_PROFILE_IDS)
                .and_then(Value::as_array)
                .ok_or_else(|| CoreError::InvalidData("请同时设置项目的翻译 API 列表。".into()))?;
            validate_primary_count(ids.len(), count)?;
        }
        if settings
            .get(project_settings_keys::TARGET_LANGUAGE)
            .and_then(Value::as_str)
            .is_some_and(|v| v.trim().is_empty())
        {
            return Err(CoreError::InvalidData("目标语言不能为空。".into()));
        }
        if let Some(batch) = settings
            .get(project_settings_keys::BATCH_SIZE)
            .and_then(Value::as_u64)
            && !(1..=TranslationOptions::MAX_BATCH_SIZE as u64).contains(&batch)
        {
            return Err(CoreError::InvalidData(format!(
                "每批文本数应为 1–{}。",
                TranslationOptions::MAX_BATCH_SIZE
            )));
        }
        let defaults = self.settings().await?;
        if repair_supplied
            && let Some(repair) = settings.get(project_settings_keys::REPAIR_PROFILE_ID)
        {
            let profile_id = repair
                .as_str()
                .ok_or_else(|| CoreError::InvalidData("修复 API 配置无效。".into()))?;
            validate_repair_profile(&defaults.api_configuration, Some(profile_id))?;
        }
        validate_token_budget(
            settings
                .get(project_settings_keys::ADAPTATION_TOKEN_BUDGET)
                .and_then(Value::as_u64)
                .unwrap_or(defaults.adaptation_token_budget),
        )?;
        let settings = Value::Object(settings);
        if settings == project.settings {
            return Ok(());
        }
        let policy_changed =
            crate::workbench::policy(&project.settings) != crate::workbench::policy(&settings);
        project.settings = settings;
        project.mark_updated();
        self.store.save(&project).await?;
        drop(_lifecycle);
        if policy_changed {
            // The summary can rebuild every row under the new policy. Release the old rows first.
            self.workbenches.lock().await.remove(id);
            if let Err(error) = self
                .refresh_library(
                    id,
                    project_guard,
                    None,
                    crate::library::LibraryRefresh::Workbench,
                )
                .await
            {
                self.report_task_warning(id, &format!("设置已保存，项目列表摘要暂未刷新：{error}"));
            }
        }
        let _ = self.events.send(AppEvent::ProjectsChanged);
        Ok(())
    }

    pub async fn remove_projects(
        &self,
        ids: &[String],
        delete_data: bool,
    ) -> Result<(), CoreError> {
        // Stable ordering avoids deadlocks between overlapping multi-project removals.
        let mut ids: Vec<_> = ids.iter().collect();
        ids.sort();
        ids.dedup();
        let mut guards = Vec::with_capacity(ids.len());
        for id in &ids {
            guards.push(self.lock_project(id).await?);
        }
        {
            let _lifecycle = self.project_lifecycle.lock().await;
            for id in &ids {
                if self.task_state(id).await.is_some_and(|s| s.running)
                    || self.review_running(id)
                    || self.terminology_running(id)
                {
                    return Err(CoreError::ProjectBusy);
                }
            }
        }
        if self
            .settings()
            .await?
            .last_game_id
            .as_ref()
            .is_some_and(|id| ids.contains(&id))
        {
            self.update_settings(|settings| {
                settings.last_game_id = None;
                Ok(())
            })
            .await?;
        }
        self.ensure_writable().await?;
        for id in ids {
            self.invalidate_project_cache(id).await;
            self.terminology_tasks().remove(id);
            self.store.remove(id, delete_data).await?;
            let _ = self.events.send(AppEvent::ProjectsChanged);
            if delete_data {
                let root = self.data_directory().to_path_buf();
                let game_id = id.clone();
                tokio::task::spawn_blocking(move || {
                    crate::catalog::EngineCatalog::open(&root)?.forget_game(&game_id)
                })
                .await?
                .map_err(|error| {
                    CoreError::InvalidData(format!(
                        "项目数据已删除，但引擎版本引用记录未能移除：{error}"
                    ))
                })?;
            }
        }
        Ok(())
    }
}

fn validate_token_budget(budget: u64) -> Result<(), CoreError> {
    if !(AdaptationLimits::MIN_TOKEN_BUDGET..=AdaptationLimits::MAX_TOKEN_BUDGET).contains(&budget)
    {
        return Err(CoreError::InvalidData(
            "Token 预算应为 1,000–20,000,000。".into(),
        ));
    }
    Ok(())
}
fn validate_profiles(
    c: &ApiConfiguration,
    analysis: Option<&str>,
    chain: &[String],
) -> Result<(), CoreError> {
    let mut seen = std::collections::HashSet::new();
    if chain
        .iter()
        .any(|id| !seen.insert(id) || !c.profiles.iter().any(|p| p.id == *id))
        || analysis.is_some_and(|id| !c.profiles.iter().any(|p| p.id == id))
    {
        return Err(CoreError::InvalidData(
            "API 配置不存在或翻译 API 有重复项。".into(),
        ));
    }
    Ok(())
}

fn validate_primary_count(total: usize, primary_count: usize) -> Result<(), CoreError> {
    if primary_count > total || (total > 0 && primary_count == 0) {
        return Err(CoreError::InvalidData(
            "请至少选择一个主力翻译 API，或清空翻译 API 列表。".into(),
        ));
    }
    Ok(())
}

fn validate_repair_profile(c: &ApiConfiguration, repair: Option<&str>) -> Result<(), CoreError> {
    if repair.is_some_and(|id| !c.profiles.iter().any(|p| p.id == id)) {
        return Err(CoreError::InvalidData("修复 API 配置不存在。".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_settings_use_the_platform_isolation_default() {
        let settings: GlobalSettings = serde_json::from_value(json!({"schemaVersion":2})).unwrap();
        assert_eq!(settings.isolate_llm_execution, cfg!(windows));
    }

    #[tokio::test]
    async fn non_object_settings_return_an_error_without_overwriting_the_file() {
        let root = tempfile::tempdir().unwrap();
        let app = Application::open(root.path().into(), &crate::ToolPaths::new("missing"))
            .await
            .unwrap();
        let path = root.path().join(SETTINGS_FILENAME);
        for input in ["[]", "true", "42", r#""text""#, "null"] {
            fs::write(&path, input).unwrap();
            assert!(matches!(
                app.settings().await,
                Err(CoreError::InvalidData(message)) if message.contains(SETTINGS_FILENAME)
            ));
            assert!(app.save_concurrency(3).await.is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), input);
        }
    }

    #[test]
    fn project_translation_groups_inherit_the_list_and_roles_together() {
        let config: ApiConfiguration = serde_json::from_value(json!({
            "translationProfileIds": ["a", "b", "c"],
            "translationPrimaryProfileCount": 2
        }))
        .unwrap();
        let global = config.project_translation_groups(&Value::Null);
        assert_eq!(global.0, ["a", "b", "c"]);
        assert_eq!(global.1, 2);
        for (settings, count) in [
            (json!({"translationProfileIds": ["c", "a"]}), 1),
            (json!({"translationProfileId": "c"}), 1),
            (json!({"translationProfileIds": []}), 0),
            (json!({"translationPrimaryProfileCount": 1}), 2),
        ] {
            assert_eq!(config.project_translation_groups(&settings).1, count);
        }
        let old: ApiConfiguration = serde_json::from_value(json!({
            "translationProfileIds": ["a", "b"]
        }))
        .unwrap();
        assert_eq!(old.project_translation_groups(&Value::Null).1, 1);
    }

    #[tokio::test]
    async fn project_settings_preserve_unknown_fields_and_only_validate_supplied_overrides() {
        let root = tempfile::tempdir().unwrap();
        let app = Application::open(root.path().join("data"), &crate::ToolPaths::new("missing"))
            .await
            .unwrap();
        let game = root.path().join("game");
        fs::create_dir(&game).unwrap();
        let mut project = app.add_project(&game).await.unwrap();
        project.settings = json!({
            "custom": {"array": [true, null, "旧配置"]},
            "repairProfileId": "removed",
            "translationProfileIds": ["first", "second"],
            "translationPrimaryProfileCount": 2
        });
        app.store.save(&project).await.unwrap();
        let id = &project.id;
        app.save_project_settings(
            id,
            json!({
                "style": "自然",
                "translationProfileIds": ["first", "second"]
            }),
        )
        .await
        .unwrap();
        let saved = app.open_project(id).await.unwrap().settings;
        assert_eq!(saved["custom"], project.settings["custom"]);
        assert_eq!(saved["repairProfileId"], "removed");
        assert_eq!(saved["translationPrimaryProfileCount"], 2);
        assert!(
            app.save_project_settings(id, json!({"repairProfileId": "removed"}))
                .await
                .is_err()
        );
        assert!(
            app.save_project_settings(
                id,
                json!({"translationProfileIds":null, "translationPrimaryProfileCount":1})
            )
            .await
            .is_err()
        );
        assert_eq!(app.open_project(id).await.unwrap().settings, saved);
        app.save_project_settings(
            id,
            json!({"repairProfileId": null, "translationPrimaryProfileCount":null}),
        )
        .await
        .unwrap();
        let saved = app.open_project(id).await.unwrap().settings;
        assert!(saved.get("repairProfileId").is_none());
        assert!(saved.get("translationPrimaryProfileCount").is_none());
    }

    #[tokio::test]
    async fn deleting_primary_profiles_preserves_roles_until_only_backups_remain() {
        let root = tempfile::tempdir().unwrap();
        let app = Application::open(root.path().join("data"), &crate::ToolPaths::new("missing"))
            .await
            .unwrap();
        let game = root.path().join("game");
        fs::create_dir(&game).unwrap();
        let project = app.add_project(&game).await.unwrap();
        for id in ["a", "b", "c", "d"] {
            app.save_api_profile(
                ApiProfile {
                    id: id.into(),
                    name: id.into(),
                    model: id.into(),
                    protocol: PROTOCOL_CHAT_COMPLETIONS.into(),
                    endpoint: "http://127.0.0.1:9/v1".into(),
                    ..Default::default()
                },
                None,
                false,
            )
            .await
            .unwrap();
        }
        let ids = ["a", "b", "c", "d"].map(str::to_owned).to_vec();
        let budget = app.settings().await.unwrap().adaptation_token_budget;
        app.save_grouped_defaults(None, ids, 2, budget)
            .await
            .unwrap();
        let project_settings = json!({
            "translationProfileIds": ["b", "b", "a", "d", "c"],
            "translationPrimaryProfileCount": 3
        });
        app.save_project_settings(&project.id, project_settings.clone())
            .await
            .unwrap();
        for (removed, expected_global, expected_project) in [
            ("a", vec!["b", "c", "d"], vec!["b", "d", "c"]),
            ("b", vec!["c", "d"], vec!["d", "c"]),
        ] {
            app.delete_api_profile(removed).await.unwrap();
            let config = app.settings().await.unwrap().api_configuration;
            let (ids, count) = config.project_translation_groups(&Value::Null);
            assert_eq!(ids, expected_global);
            assert_eq!(count, 1);
            let (profiles, count) = config.project_translation_profiles(&project_settings);
            assert_eq!(
                profiles.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
                expected_project
            );
            assert_eq!(count, 1);
        }
        app.save_project_settings(&project.id, json!({"translationProfileIds": ["d", "c"]}))
            .await
            .unwrap();
        let saved = app.open_project(&project.id).await.unwrap();
        assert!(
            saved
                .settings
                .get(project_settings_keys::TRANSLATION_PRIMARY_PROFILE_COUNT)
                .is_none()
        );
    }

    #[tokio::test]
    async fn execution_isolation_preference_survives_other_settings_updates() {
        let root = tempfile::tempdir().unwrap();
        let app = Application::open(root.path().join("data"), &crate::ToolPaths::new("missing"))
            .await
            .unwrap();
        app.save_execution_isolation(false).await.unwrap();
        app.save_concurrency(3).await.unwrap();
        assert!(!app.settings().await.unwrap().isolate_llm_execution);
        app.save_execution_isolation(true).await.unwrap();
        assert_eq!(
            app.settings().await.unwrap().isolate_llm_execution,
            cfg!(windows)
        );
    }

    #[test]
    fn legacy_profiles_use_the_larger_analysis_limit_and_preserve_custom_fields() {
        let mut profile: ApiProfile =
            serde_json::from_value(json!({"id":"legacy","customOption":true})).unwrap();
        assert_eq!(profile.analysis_output_limit().unwrap(), 64_000);
        assert_eq!(profile.extra["customOption"], true);
        profile.analysis_max_output_tokens = Some(128_000);
        let restored: ApiProfile =
            serde_json::from_value(serde_json::to_value(profile).unwrap()).unwrap();
        assert_eq!(restored.analysis_output_limit().unwrap(), 128_000);
        assert_eq!(restored.extra["customOption"], true);
    }

    #[tokio::test]
    async fn selected_profile_output_limit_reaches_analysis_requests() {
        let root = tempfile::tempdir().unwrap();
        let app = Application::open(root.path().join("data"), &crate::ToolPaths::new("missing"))
            .await
            .unwrap();
        let game = root.path().join("game");
        std::fs::create_dir_all(&game).unwrap();
        let project = app.add_project(&game).await.unwrap();
        for (configured, expected) in [
            (Some(16_000), 16_000),
            (Some(128_000), 128_000),
            (None, 64_000),
        ] {
            app.save_api_profile(
                ApiProfile {
                    id: "analysis".into(),
                    name: "Analysis".into(),
                    endpoint: "http://127.0.0.1:9/v1".into(),
                    model: "fixture".into(),
                    protocol: "ChatCompletions".into(),
                    analysis_max_output_tokens: configured,
                    ..Default::default()
                },
                None,
                false,
            )
            .await
            .unwrap();
            let (_, limits) = app.analysis_provider(&project.id).await.unwrap();
            assert_eq!(limits.maximum_output_tokens, expected);
        }
        let mut invalid = app
            .settings()
            .await
            .unwrap()
            .api_configuration
            .profiles
            .remove(0);
        invalid.analysis_max_output_tokens = Some(128_001);
        assert!(app.save_api_profile(invalid, None, false).await.is_err());
        assert_eq!(
            app.settings().await.unwrap().api_configuration.profiles[0]
                .analysis_output_limit()
                .unwrap(),
            64_000
        );
    }

    #[tokio::test]
    async fn repair_api_inherits_analysis_and_respects_global_and_project_choices() {
        use crate::engine_tasks::AdaptationObjective;

        let root = tempfile::tempdir().unwrap();
        let app = Application::open(root.path().join("data"), &crate::ToolPaths::new("missing"))
            .await
            .unwrap();
        let game = root.path().join("game");
        std::fs::create_dir_all(&game).unwrap();
        let project = app.add_project(&game).await.unwrap();
        for (id, output, effort) in [
            ("analysis", 16000, None),
            ("repair", 64000, Some("high")),
            ("override", 128000, Some("medium")),
        ] {
            app.save_api_profile(
                ApiProfile {
                    id: id.into(),
                    name: id.into(),
                    model: id.into(),
                    endpoint: "http://127.0.0.1:9/v1".into(),
                    protocol: PROTOCOL_CHAT_COMPLETIONS.into(),
                    analysis_max_output_tokens: Some(output),
                    analysis_reasoning_effort: effort.map(str::to_owned),
                    ..Default::default()
                },
                None,
                false,
            )
            .await
            .unwrap();
        }
        let id = &project.id;
        let budget = app.settings().await.unwrap().adaptation_token_budget;
        let (provider, _, _) = app
            .adaptation_provider(id, AdaptationObjective::Repair)
            .await
            .unwrap();
        assert_eq!(provider.model(), "analysis");

        app.save_grouped_api_defaults(
            Some("analysis".into()),
            Some("repair".into()),
            vec![],
            0,
            budget,
        )
        .await
        .unwrap();
        let (provider, limits, _) = app
            .adaptation_provider(id, AdaptationObjective::Repair)
            .await
            .unwrap();
        assert_eq!(provider.model(), "repair");
        assert_eq!(provider.analysis_reasoning_effort(), Some("high"));
        assert_eq!(limits.maximum_output_tokens, 64_000);
        for objective in [
            AdaptationObjective::Develop,
            AdaptationObjective::ExpandCoverage,
        ] {
            assert_eq!(
                app.adaptation_provider(id, objective)
                    .await
                    .unwrap()
                    .0
                    .model(),
                "analysis"
            );
        }
        assert_eq!(
            app.analysis_provider(id).await.unwrap().0.model(),
            "analysis"
        );

        app.save_project_settings(id, json!({"repairProfileId":"override"}))
            .await
            .unwrap();
        let (provider, limits, _) = app
            .adaptation_provider(id, AdaptationObjective::Repair)
            .await
            .unwrap();
        assert_eq!(provider.model(), "override");
        assert_eq!(limits.maximum_output_tokens, 128_000);
        assert!(
            app.task_api_summary(id)
                .await
                .unwrap()
                .contains("修复 API：override")
        );
        assert!(
            app.save_project_settings(id, json!({"repairProfileId":"missing"}))
                .await
                .is_err()
        );
        assert!(
            app.save_grouped_api_defaults(
                Some("analysis".into()),
                Some("missing".into()),
                vec![],
                0,
                budget
            )
            .await
            .is_err()
        );
        app.save_defaults(Some("analysis".into()), vec![], budget)
            .await
            .unwrap();
        app.delete_api_profile("override").await.unwrap();
        assert_eq!(
            app.adaptation_provider(id, AdaptationObjective::Repair)
                .await
                .unwrap()
                .0
                .model(),
            "repair"
        );

        app.save_project_settings(id, json!({"repairProfileId":null}))
            .await
            .unwrap();
        app.delete_api_profile("repair").await.unwrap();
        assert!(
            app.settings()
                .await
                .unwrap()
                .api_configuration
                .repair_profile_id
                .is_none()
        );
        assert_eq!(
            app.adaptation_provider(id, AdaptationObjective::Repair)
                .await
                .unwrap()
                .0
                .model(),
            "analysis"
        );
    }

    #[tokio::test]
    async fn api_tests_keep_drafts_unsaved_and_use_saved_session_keys_without_changing_settings() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            for key in [None, Some("session-key-fixture")] {
                let (mut connection, _) = listener.accept().unwrap();
                connection
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut bytes = Vec::new();
                let mut chunk = [0_u8; 4096];
                loop {
                    let count = connection.read(&mut chunk).unwrap();
                    assert!(count > 0);
                    bytes.extend_from_slice(&chunk[..count]);
                    if let Some(split) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&bytes[..split]);
                        let length = headers
                            .lines()
                            .find_map(|line| {
                                line.to_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|length| length.trim().parse::<usize>().unwrap())
                            })
                            .unwrap();
                        if bytes.len() >= split + 4 + length {
                            break;
                        }
                    }
                }
                let headers = String::from_utf8_lossy(&bytes).to_lowercase();
                if let Some(key) = key {
                    assert!(headers.contains(&format!("authorization: bearer {key}")));
                } else {
                    assert!(!headers.contains("authorization:"));
                }
                let body = json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"{\"0\":\"你好。\"}"}}],"usage":{"prompt_tokens":16,"completion_tokens":5}}).to_string();
                write!(connection,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        let root = tempfile::tempdir().unwrap();
        let app = Application::open(root.path().join("data"), &crate::ToolPaths::new("missing"))
            .await
            .unwrap();
        let profile = ApiProfile {
            name: "Unsaved profile".into(),
            model: "fixture".into(),
            endpoint,
            protocol: "ChatCompletions".into(),
            ..Default::default()
        };
        let result = app
            .test_api_connection(
                &profile,
                Some(String::new()),
                ConnectionTestKind::Translation,
                &crate::CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(result.passed);
        assert_eq!(
            (
                result.usage.requests,
                result.usage.input_tokens,
                result.usage.output_tokens
            ),
            (1, 16, 5)
        );
        assert!(!app.data_directory().join("settings.json").exists());
        assert!(app.list_projects("").await.is_empty());
        assert!(app.consumption_history().await.unwrap().records.is_empty());
        app.save_api_profile(profile, Some("session-key-fixture".into()), false)
            .await
            .unwrap();
        let saved = app
            .settings()
            .await
            .unwrap()
            .api_configuration
            .profiles
            .remove(0);
        let settings_path = app.data_directory().join("settings.json");
        let settings_before = std::fs::read(&settings_path).unwrap();
        let saved_result = app
            .test_api_connection(
                &saved,
                None,
                ConnectionTestKind::Translation,
                &crate::CancellationToken::new(),
            )
            .await
            .unwrap();
        server.join().unwrap();
        assert!(saved_result.passed);
        assert_eq!(saved_result.usage.requests, 1);
        assert_eq!(std::fs::read(&settings_path).unwrap(), settings_before);
    }

    #[tokio::test]
    async fn queued_removal_only_excludes_the_target_project() {
        let root = tempfile::tempdir().unwrap();
        let app = Application::open(root.path().join("data"), &crate::ToolPaths::new("missing"))
            .await
            .unwrap();
        let game = root.path().join("game");
        let other_game = root.path().join("other");
        std::fs::create_dir(&game).unwrap();
        std::fs::create_dir(&other_game).unwrap();
        let project = app.add_project(&game).await.unwrap();
        let other = app.add_project(&other_game).await.unwrap();
        let guard = app.lock_project(&project.id).await.unwrap();
        let deleting = app.clone();
        let id = project.id.clone();
        let removal = tokio::spawn(async move { deleting.remove_projects(&[id], true).await });
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            assert_eq!(app.list_projects("").await.len(), 2);
            app.open_project(&other.id).await.unwrap();
            let _task = app.begin(&other.id, "translate", "test").await.unwrap();
            app.finish(&other.id, "translate", Ok("done".into()))
                .await
                .unwrap();
        })
        .await
        .unwrap();
        drop(guard);
        removal.await.unwrap().unwrap();
        assert_eq!(app.list_projects("").await.len(), 1);
        assert!(!app.project_directory(&project.id).unwrap().exists());
        app.add_project(&game).await.unwrap();
    }
    use crate::{ToolPaths, catalog::EngineCatalog};
    use std::fs;

    #[tokio::test]
    async fn removing_project_keeps_pins_until_its_data_is_explicitly_deleted() {
        let temporary = tempfile::tempdir().unwrap();
        let game = temporary.path().join("game");
        fs::create_dir(&game).unwrap();
        let data = temporary.path().join("data");
        let app = Application::open(data.clone(), &ToolPaths::new("missing"))
            .await
            .unwrap();
        let project = app.add_project(&game).await.unwrap();
        app.remember_project(&project.id).await.unwrap();
        let package = data.join("extensions/packages/engine.fixture/v1");
        fs::create_dir_all(&package).unwrap();
        let pin = data
            .join("extensions/games")
            .join(hash_text(&project.id))
            .join("active.json");
        write_json(
            &pin,
            &json!({"id":"engine.fixture","version":"v1","gameId":project.id}),
        )
        .unwrap();

        app.remove_projects(std::slice::from_ref(&project.id), false)
            .await
            .unwrap();
        assert!(pin.is_file());
        assert!(app.project_directory(&project.id).unwrap().is_dir());
        assert!(app.settings().await.unwrap().last_game_id.is_none());
        assert!(app.list_projects("").await.is_empty());

        app.add_project(&game).await.unwrap();
        app.remove_projects(std::slice::from_ref(&project.id), true)
            .await
            .unwrap();
        assert!(!pin.exists());
        assert!(!app.project_directory(&project.id).unwrap().exists());
        assert_eq!(
            EngineCatalog::open(&data)
                .unwrap()
                .candidate_package_directories()
                .unwrap(),
            [package]
        );
        assert!(game.is_dir());
    }

    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "requires the prepared credential helper and an unlocked account keyring"]
    async fn remembered_api_key_survives_restart_and_authenticates_the_saved_value() {
        let temporary = tempfile::tempdir().unwrap();
        let tools = ToolPaths::development();
        let data = temporary.path().to_path_buf();
        let app = Application::open(data.clone(), &tools).await.unwrap();
        let key = "credential-fixture-中文";
        let profile = ApiProfile {
            name: "Keyring fixture".into(),
            endpoint: "https://example.invalid/v1".into(),
            model: "fixture".into(),
            protocol: PROTOCOL_CHAT_COMPLETIONS.into(),
            ..ApiProfile::default()
        };
        app.save_api_profile(profile, Some(key.into()), true)
            .await
            .unwrap();
        drop(app);
        assert!(
            !fs::read_to_string(data.join(SETTINGS_FILENAME))
                .unwrap()
                .contains(key)
        );
        let app = Application::open(data, &tools).await.unwrap();
        let mut saved = app
            .settings()
            .await
            .unwrap()
            .api_configuration
            .profiles
            .remove(0);
        assert_eq!(app.decrypt_key(&saved).await.unwrap(), key);
        let sealed = saved.encrypted_api_key.as_mut().unwrap();
        sealed.replace_range(sealed.len() - 4.., "AAAA");
        assert!(app.decrypt_key(&saved).await.is_err());
    }

    #[tokio::test]
    async fn session_api_keys_survive_profile_edits_but_are_never_persisted() {
        let temporary = tempfile::tempdir().unwrap();
        let tools = ToolPaths::new("missing");
        let app = Application::open(temporary.path().into(), &tools)
            .await
            .unwrap();
        let profile = ApiProfile {
            name: "Session profile".into(),
            endpoint: "https://example.invalid/v1".into(),
            model: "fixture".into(),
            protocol: "ChatCompletions".into(),
            translation_format: "JsonBatch".into(),
            ..ApiProfile::default()
        };
        app.save_api_profile(profile, Some("session-secret-fixture".into()), false)
            .await
            .unwrap();
        let mut profile = app
            .settings()
            .await
            .unwrap()
            .api_configuration
            .profiles
            .remove(0);
        profile.name = "Renamed profile".into();
        app.save_api_profile(profile, None, false).await.unwrap();
        let profile = app
            .settings()
            .await
            .unwrap()
            .api_configuration
            .profiles
            .remove(0);
        assert_eq!(
            app.decrypt_key(&profile).await.unwrap(),
            "session-secret-fixture"
        );
        assert!(profile.encrypted_api_key.is_none());
        assert!(
            !fs::read_to_string(temporary.path().join("settings.json"))
                .unwrap()
                .contains("session-secret-fixture")
        );
        drop(app);
        let reopened = Application::open(temporary.path().into(), &tools)
            .await
            .unwrap();
        assert!(reopened.decrypt_key(&profile).await.is_err());
    }
}
