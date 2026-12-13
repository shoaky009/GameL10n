use crate::{
    Context, UiInput, show_dialog,
    ui_contract::{NO_SELECTION, modal, page},
    view::{App, NamedRow},
};
use gamel10n_core::{
    CoreError,
    launch::GameLaunchSettings,
    settings::{
        ApiProfile, DEFAULT_TRANSLATION_STYLE, FORMAT_JSON_BATCH, FORMAT_PLAIN_TEXT,
        GlobalSettings, PROTOCOL_CHAT_COMPLETIONS, PROTOCOL_RESPONSES, project_settings_keys,
    },
};
use gamel10n_engines::adaptation::AdaptationLimits;
use gamel10n_translation::{
    execution::TranslationOptions, provider::ConnectionTestKind, storage::DEFAULT_TARGET_LANGUAGE,
};
use serde_json::{Value, json};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

const PROTOCOL_INDEX_CHAT_COMPLETIONS: i32 = 0;
const PROTOCOL_INDEX_RESPONSES: i32 = 1;
const FORMAT_INDEX_JSON_BATCH: i32 = 0;
const FORMAT_INDEX_PLAIN_TEXT: i32 = 1;
const REASONING_INDEX_DEFAULT: i32 = 0;
const MS_PER_SECOND: f64 = 1000.0;

pub struct PendingApiTest(Context);

impl PendingApiTest {
    pub fn start(ctx: &Context, ui: &crate::view::MainWindow) -> Option<Self> {
        let mut session = ctx
            .session
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if session.api_test.is_some() {
            return None;
        }
        session.api_test = Some(gamel10n_core::CancellationToken::new());
        let app = ui.global::<App>();
        app.set_api_testing(true);
        app.set_api_test_result("".into());
        app.set_api_test_failed(false);
        Some(Self(ctx.clone()))
    }
}

impl Drop for PendingApiTest {
    fn drop(&mut self) {
        let session = self.0.session.clone();
        let _ = self.0.window.upgrade_in_event_loop(move |ui| {
            session
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .api_test = None;
            ui.global::<App>().set_api_testing(false);
        });
    }
}

pub fn cancel_api_test(ctx: &Context) {
    if let Some(token) = ctx
        .session
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .api_test
        .as_ref()
    {
        token.cancel();
    }
}

const REASONING_PRESETS: [&str; 6] = ["", "low", "medium", "high", "xhigh", "max"];

fn profile_copy_name(original: &str, profiles: &[ApiProfile]) -> String {
    let mut number = 1;
    loop {
        let suffix = if number == 1 {
            "（副本）".to_owned()
        } else {
            format!("（副本 {number}）")
        };
        let mut name: String = original
            .chars()
            .take(ApiProfile::MAX_NAME_CHARS - suffix.chars().count())
            .collect();
        name.push_str(&suffix);
        if !profiles.iter().any(|p| p.name.eq_ignore_ascii_case(&name)) {
            return name;
        }
        number += 1;
    }
}

fn update_api_profile(profile: &mut ApiProfile, input: &UiInput) -> Result<(), CoreError> {
    profile.analysis_max_output_tokens = if input.api_output_tokens.trim().is_empty() {
        None
    } else {
        Some(
            input
                .api_output_tokens
                .trim()
                .parse()
                .map_err(|_| CoreError::InvalidData("分析输出上限应为整数。".into()))?,
        )
    };
    profile.analysis_output_limit()?;
    profile.max_concurrency = if input.api_concurrency <= 0 {
        None
    } else {
        Some(input.api_concurrency as usize)
    };
    profile.concurrency_limit()?;
    if input.api_copying {
        profile.id.clear();
    } else {
        profile.id.clone_from(&input.api_id);
    }
    profile.name = input.api_name.trim().into();
    profile.endpoint = input.api_endpoint.trim().trim_end_matches('/').into();
    profile.model = input.api_model.trim().into();
    profile.protocol = if input.api_protocol == PROTOCOL_INDEX_RESPONSES {
        PROTOCOL_RESPONSES
    } else {
        PROTOCOL_CHAT_COMPLETIONS
    }
    .into();
    profile.translation_format = if input.api_format == FORMAT_INDEX_PLAIN_TEXT {
        FORMAT_PLAIN_TEXT
    } else {
        FORMAT_JSON_BATCH
    }
    .into();
    let effort = REASONING_PRESETS
        .get(input.api_reasoning.max(0) as usize)
        .copied()
        .unwrap_or(&input.api_reasoning_custom)
        .trim();
    profile.analysis_reasoning_effort = (!effort.is_empty()).then(|| effort.to_owned());
    Ok(())
}

fn api_key_update(profile: &ApiProfile, input: &UiInput) -> Result<Option<String>, CoreError> {
    let remembered = !profile.requires_session_key;
    let storage_changed = input.api_remember_key != remembered;
    if !input.api_key_edited && !input.api_copying && !input.api_id.is_empty() && !storage_changed {
        return Ok(None);
    }
    let key = input.api_key.trim();
    if key.is_empty()
        && !input.api_key_edited
        && (profile.encrypted_api_key.is_some() || profile.requires_session_key)
    {
        return Err(CoreError::InvalidData(
            "请重新填写 API Key 以复制配置或更改密钥保存方式。".into(),
        ));
    }
    Ok(Some(key.to_owned()))
}

fn draft_matches(ui: &crate::view::MainWindow, input: &UiInput) -> bool {
    let app = ui.global::<App>();
    app.get_api_id().as_str() == input.api_id
        && app.get_api_name().as_str() == input.api_name
        && app.get_api_endpoint().as_str() == input.api_endpoint
        && app.get_api_model().as_str() == input.api_model
        && app.get_api_key().as_str() == input.api_key
        && app.get_api_key_edited() == input.api_key_edited
        && app.get_api_protocol() == input.api_protocol
        && app.get_api_format() == input.api_format
        && app.get_api_reasoning() == input.api_reasoning
        && app.get_api_reasoning_custom().as_str() == input.api_reasoning_custom
        && app.get_api_output_tokens().as_str() == input.api_output_tokens
        && app.get_api_concurrency() == input.api_concurrency
}

pub struct SettingsSnapshot {
    epoch: u64,
    project_id: Option<String>,
    apis: Vec<NamedRow>,
    names: Vec<slint::SharedString>,
    repair_names: Vec<slint::SharedString>,
    chain: Vec<NamedRow>,
    primary_count: usize,
    primary_concurrency: usize,
    inherited: bool,
    available_apis: Vec<NamedRow>,
    available_names: Vec<slint::SharedString>,
    analysis_index: i32,
    repair_index: i32,
    api_summary: Option<String>,
    budget: String,
    concurrency: i32,
    isolate_llm_execution: bool,
    default_launch_method: i32,
    locale_emulator_path: String,
    language: String,
    style: String,
    terminology: Value,
    terminology_count: usize,
    has_json_batch_api: bool,
    batch_size: i32,
}

pub fn build_snapshot(
    epoch: u64,
    settings: &GlobalSettings,
    project_id: Option<&str>,
    project_settings: Option<&Value>,
    api_summary: Option<String>,
) -> SettingsSnapshot {
    let default_ps = Value::Null;
    let ps = project_settings.unwrap_or(&default_ps);
    let config = &settings.api_configuration;
    let analysis = ps
        .get(project_settings_keys::ANALYSIS_PROFILE_ID)
        .and_then(Value::as_str)
        .or(config.analysis_profile_id.as_deref());
    let analysis_index = config
        .profiles
        .iter()
        .position(|p| Some(p.id.as_str()) == analysis)
        .map(|i| i as i32)
        .unwrap_or(NO_SELECTION);
    let repair = if project_id.is_some() {
        ps.get(project_settings_keys::REPAIR_PROFILE_ID)
            .and_then(Value::as_str)
    } else {
        config.repair_profile_id.as_deref()
    };
    let repair_index = config
        .profiles
        .iter()
        .position(|p| Some(p.id.as_str()) == repair)
        .map(|i| i as i32 + 1)
        .unwrap_or(0);
    let (ids, primary_count) = config.project_translation_groups(ps);
    let inherited = project_id.is_some()
        && !ps[project_settings_keys::TRANSLATION_PROFILE_IDS].is_array()
        && !ps[project_settings_keys::TRANSLATION_PROFILE_ID].is_string();
    let has_json_batch_api = ids.iter().any(|profile_id| {
        config
            .profiles
            .iter()
            .find(|profile| profile.id == *profile_id)
            .is_some_and(|profile| profile.translation_format != FORMAT_PLAIN_TEXT)
    });
    let chain = chain_rows(settings, &ids);
    let primary_concurrency: usize = ids[..primary_count]
        .iter()
        .filter_map(|id| config.profiles.iter().find(|profile| profile.id == *id))
        .filter_map(|profile| profile.concurrency_limit().ok())
        .sum();
    let apis = config
        .profiles
        .iter()
        .map(|p| NamedRow {
            id: p.id.clone().into(),
            name: p.name.clone().into(),
            detail: format!(
                "{} · {}{}{}",
                p.protocol,
                p.model,
                if p.translation_format == FORMAT_PLAIN_TEXT {
                    " · 逐条纯文本"
                } else {
                    ""
                },
                match p.max_concurrency {
                    Some(limit) if limit > 1 => format!(" · 并行 {limit}"),
                    _ => String::new(),
                }
            )
            .into(),
            enabled: true,
        })
        .collect::<Vec<_>>();
    let names: Vec<slint::SharedString> = config
        .profiles
        .iter()
        .map(|p| p.name.clone().into())
        .collect::<Vec<_>>();
    let mut repair_names = names.clone();
    repair_names.insert(
        0,
        if project_id.is_some() {
            "使用全局配置"
        } else {
            "跟随识别 API"
        }
        .into(),
    );
    let available_apis: Vec<_> = apis
        .iter()
        .filter(|row| !ids.iter().any(|id| id == row.id.as_str()))
        .cloned()
        .collect();
    let available_names: Vec<_> = available_apis.iter().map(|row| row.name.clone()).collect();
    let terminology = ps[project_settings_keys::TERMINOLOGY].clone();
    let terminology_count = gamel10n_core::workbench::parse_terminology(&terminology).len();
    SettingsSnapshot {
        epoch,
        project_id: project_id.map(str::to_owned),
        apis,
        names,
        repair_names,
        chain,
        primary_count,
        primary_concurrency,
        inherited,
        available_apis,
        available_names,
        analysis_index,
        repair_index,
        api_summary,
        budget: ps
            .get(project_settings_keys::ADAPTATION_TOKEN_BUDGET)
            .and_then(Value::as_u64)
            .unwrap_or(settings.adaptation_token_budget)
            .to_string(),
        concurrency: settings.maximum_translations as i32,
        isolate_llm_execution: cfg!(windows) && settings.isolate_llm_execution,
        default_launch_method: crate::launch_ui::method_index(settings.game_launch.default_method),
        locale_emulator_path: settings
            .game_launch
            .locale_emulator_path
            .display()
            .to_string(),
        language: ps
            .get(project_settings_keys::TARGET_LANGUAGE)
            .and_then(Value::as_str)
            .unwrap_or(DEFAULT_TARGET_LANGUAGE)
            .to_owned(),
        style: ps
            .get(project_settings_keys::STYLE)
            .and_then(Value::as_str)
            .unwrap_or(DEFAULT_TRANSLATION_STYLE)
            .to_owned(),
        terminology,
        terminology_count,
        has_json_batch_api,
        batch_size: ps
            .get(project_settings_keys::BATCH_SIZE)
            .and_then(Value::as_i64)
            .unwrap_or(TranslationOptions::DEFAULT_BATCH_SIZE as i64) as i32,
    }
}

pub fn apply(ctx: &Context, a: &App<'_>, snapshot: SettingsSnapshot) {
    if ctx
        .root_generation
        .load(std::sync::atomic::Ordering::Relaxed)
        != snapshot.epoch
        || a.get_settings_project_id().as_str() != snapshot.project_id.as_deref().unwrap_or("")
    {
        return;
    }
    a.set_loaded_settings_project_id(a.get_settings_project_id());
    a.set_settings_loaded(true);
    a.set_apis(ModelRc::new(VecModel::from(snapshot.apis)));
    a.set_api_names(ModelRc::new(VecModel::from(snapshot.names)));
    a.set_repair_api_names(ModelRc::new(VecModel::from(snapshot.repair_names)));
    let previous_index = a.get_chain_index().max(0) as usize;
    let previous_primary = a.get_primary_chain();
    let previous_fallback = a.get_fallback_chain();
    let selected_api = if previous_index < previous_primary.row_count() {
        previous_primary.row_data(previous_index)
    } else {
        previous_fallback.row_data(previous_index - previous_primary.row_count())
    };
    let chain_index = selected_api
        .and_then(|api| snapshot.chain.iter().position(|row| row.id == api.id))
        .unwrap_or(previous_index);
    a.set_chain_index((chain_index as i32).min(snapshot.chain.len() as i32 - 1));
    let mut primary = snapshot.chain;
    let fallback = primary.split_off(snapshot.primary_count);
    a.set_primary_chain(ModelRc::new(VecModel::from(primary)));
    a.set_fallback_chain(ModelRc::new(VecModel::from(fallback)));
    a.set_primary_concurrency(snapshot.primary_concurrency as i32);
    a.set_translation_api_inherited(snapshot.inherited);
    a.set_available_translation_apis(ModelRc::new(VecModel::from(snapshot.available_apis)));
    a.set_available_translation_api_names(ModelRc::new(VecModel::from(snapshot.available_names)));
    a.set_analysis_index(snapshot.analysis_index);
    a.set_loaded_analysis_index(snapshot.analysis_index);
    a.set_repair_index(snapshot.repair_index);
    a.set_loaded_repair_index(snapshot.repair_index);
    if !a.get_busy()
        && let Some(api_summary) = snapshot.api_summary
    {
        a.set_task_api_summary(api_summary.into());
    }
    a.set_candidate_api_index(if a.get_available_translation_apis().row_count() == 0 {
        NO_SELECTION
    } else {
        0
    });
    a.set_budget(snapshot.budget.into());
    a.set_loaded_budget(a.get_budget());
    a.set_concurrency(snapshot.concurrency);
    a.set_isolation_supported(cfg!(windows));
    a.set_isolate_llm_execution(snapshot.isolate_llm_execution);
    let mut methods: Vec<slint::SharedString> = crate::launch_ui::METHODS
        .iter()
        .map(|m| m.label().into())
        .collect();
    a.set_launch_methods(ModelRc::new(VecModel::from(methods.clone())));
    methods.insert(0, "跟随全局设置".into());
    a.set_project_launch_methods(ModelRc::new(VecModel::from(methods)));
    a.set_default_launch_method(snapshot.default_launch_method);
    a.set_locale_emulator_path(snapshot.locale_emulator_path.into());
    a.set_language(snapshot.language.into());
    a.set_style(snapshot.style.into());
    crate::terminology_ui::load_terminology(a, &snapshot.terminology, snapshot.terminology_count);
    a.set_has_json_batch_api(snapshot.has_json_batch_api);
    a.set_batch_size(snapshot.batch_size);
}

pub async fn refresh(ctx: &Context, project_id: Option<&str>) -> Result<(), CoreError> {
    let epoch = ctx
        .root_generation
        .load(std::sync::atomic::Ordering::Relaxed);
    let host = ctx.app().await;
    let settings = host.settings().await?;
    let project = if let Some(id) = project_id {
        Some(host.open_project(id).await?)
    } else {
        None
    };
    let api_summary = if let Some(id) = project_id {
        Some(host.task_api_summary(id).await?)
    } else {
        None
    };
    let snapshot = build_snapshot(
        epoch,
        &settings,
        project_id,
        project.as_ref().map(|p| &p.settings),
        api_summary,
    );
    let ctx_apply = ctx.clone();
    ctx.update(move |ui| {
        let a = ui.global::<App>();
        apply(&ctx_apply, &a, snapshot);
    });
    Ok(())
}

pub fn adaptation_budget_updates(input: &UiInput) -> Result<Value, CoreError> {
    let budget = input
        .budget
        .trim()
        .parse::<u64>()
        .map_err(|_| CoreError::InvalidData("Token 预算应为整数。".into()))?;
    if !(AdaptationLimits::MIN_TOKEN_BUDGET..=AdaptationLimits::MAX_TOKEN_BUDGET).contains(&budget)
    {
        return Err(CoreError::InvalidData(
            "Token 预算应为 1,000–20,000,000。".into(),
        ));
    }
    // Only an edited budget becomes a project override.
    let mut updates = json!({});
    if input.loaded_budget.trim().parse::<u64>().ok() != Some(budget) {
        updates[project_settings_keys::ADAPTATION_TOKEN_BUDGET] = json!(budget);
    }
    Ok(updates)
}

fn project_settings_updates(
    action: &str,
    input: &UiInput,
    analysis: Option<String>,
    repair: Option<String>,
    chain: Vec<String>,
    primary_count: usize,
) -> Result<Value, CoreError> {
    let mut updates = json!({});
    match action {
        "analysis-api" if input.analysis_index != input.loaded_analysis_index => {
            updates[project_settings_keys::ANALYSIS_PROFILE_ID] = json!(analysis);
        }
        "repair-api" if input.repair_index != input.loaded_repair_index => {
            updates[project_settings_keys::REPAIR_PROFILE_ID] = json!(repair);
        }
        "chain-add-primary" | "chain-add-fallback" | "chain-remove" | "chain-up" | "chain-down"
        | "chain-promote" | "chain-demote"
            if chain != input.chain || primary_count != input.primary_profile_count =>
        {
            updates[project_settings_keys::TRANSLATION_PROFILE_IDS] = json!(chain);
            updates[project_settings_keys::TRANSLATION_PRIMARY_PROFILE_COUNT] =
                json!(primary_count);
            updates[project_settings_keys::TRANSLATION_PROFILE_ID] = Value::Null;
        }
        "chain-inherit" => {
            updates[project_settings_keys::TRANSLATION_PROFILE_IDS] = Value::Null;
            updates[project_settings_keys::TRANSLATION_PRIMARY_PROFILE_COUNT] = Value::Null;
            updates[project_settings_keys::TRANSLATION_PROFILE_ID] = Value::Null;
        }
        "save-project-settings" => {
            updates = adaptation_budget_updates(input)?;
            updates[project_settings_keys::TARGET_LANGUAGE] = json!(input.language);
            updates[project_settings_keys::STYLE] = json!(input.style);
            if input.terminology_edited {
                updates[project_settings_keys::TERMINOLOGY] = if input.terminology_is_object {
                    let map: serde_json::Map<String, Value> =
                        serde_json::from_str(&input.terminology).map_err(|error| {
                            CoreError::InvalidData(format!("术语表应为 JSON 对象：{error}"))
                        })?;
                    Value::Object(map)
                } else {
                    Value::String(input.terminology.clone())
                };
            }
            updates[project_settings_keys::BATCH_SIZE] = json!(input.batch_size);
        }
        _ => {}
    }
    Ok(updates)
}

fn chain_rows(settings: &GlobalSettings, ids: &[String]) -> Vec<NamedRow> {
    ids.iter()
        .map(|id| {
            let profile = settings
                .api_configuration
                .profiles
                .iter()
                .find(|p| p.id == *id);
            NamedRow {
                id: id.clone().into(),
                name: profile
                    .map(|p| p.name.as_str())
                    .unwrap_or("已删除的 API，请重新选择")
                    .into(),
                detail: profile
                    .map(|p| match p.concurrency_limit() {
                        Ok(limit) => format!("{} · 并发上限 {}", p.model, limit),
                        Err(_) => format!("{} · 并发配置无效", p.model),
                    })
                    .unwrap_or_default()
                    .into(),
                enabled: profile.is_some(),
            }
        })
        .collect()
}

fn edit_translation_chain(
    action: &str,
    input: &UiInput,
    settings: &GlobalSettings,
) -> (Vec<String>, usize) {
    let mut chain = input.chain.clone();
    let mut count = input.primary_profile_count;
    let index = usize::try_from(input.chain_index).unwrap_or(usize::MAX);
    match action {
        "chain-add-primary" | "chain-add-fallback" => {
            if settings
                .api_configuration
                .profiles
                .iter()
                .any(|profile| profile.id == input.candidate_api_id)
                && !chain.contains(&input.candidate_api_id)
            {
                if action == "chain-add-primary" {
                    chain.insert(count, input.candidate_api_id.clone());
                    count += 1;
                } else if count > 0 {
                    chain.push(input.candidate_api_id.clone());
                }
            }
        }
        "chain-remove" if index < chain.len() => {
            chain.remove(index);
            if index < count {
                count -= 1;
            }
            if count == 0 && !chain.is_empty() {
                count = 1;
            }
        }
        "chain-promote" if index >= count && index < chain.len() => {
            let id = chain.remove(index);
            chain.insert(count, id);
            count += 1;
        }
        "chain-demote" if count > 1 && index < count => {
            let id = chain.remove(index);
            count -= 1;
            chain.push(id);
        }
        "chain-up" if index > count && index < chain.len() => {
            chain.swap(index, index - 1);
        }
        "chain-down" if index >= count && index < chain.len().saturating_sub(1) => {
            chain.swap(index, index + 1);
        }
        _ => {}
    }
    (chain, count)
}

pub async fn handle(ctx: &Context, action: &str, input: &UiInput) -> Result<bool, CoreError> {
    match action {
        "api-test-cancel" => cancel_api_test(ctx),
        "api-test" => {
            let host = ctx.app().await;
            let kind = match input.argument.as_str() {
                "translation" => ConnectionTestKind::Translation,
                "analysis" => ConnectionTestKind::Analysis,
                _ => return Err(CoreError::InvalidData("未知的接口测试类型。".into())),
            };
            let mut profile = host
                .settings()
                .await?
                .api_configuration
                .profiles
                .into_iter()
                .find(|profile| profile.id == input.api_id)
                .unwrap_or_default();
            let key = if input.api_test_draft {
                let key = api_key_update(&profile, input)?;
                update_api_profile(&mut profile, input)?;
                key
            } else if profile.id.is_empty() {
                return Err(CoreError::InvalidData("请先选择模型配置。".into()));
            } else {
                None
            };
            let cancellation = ctx
                .session
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .api_test
                .clone()
                .unwrap_or_default();
            let result = host
                .test_api_connection(&profile, key, kind, &cancellation)
                .await;
            let label = format!(
                "{} / {} · {}",
                if profile.name.is_empty() {
                    "未命名配置"
                } else {
                    &profile.name
                },
                profile.model,
                if kind == ConnectionTestKind::Analysis {
                    "分析测试"
                } else {
                    "翻译测试"
                }
            );
            let (failed, message) = match result {
                Ok(report) => {
                    let usage = if report.usage.requests == 0 {
                        "未发起请求".into()
                    } else if report.usage.usage_requests == 0 {
                        format!("{} 次请求 · Token 未返回", report.usage.requests)
                    } else {
                        format!(
                            "{} 次请求 · 输入 {} / 输出 {} Token",
                            report.usage.requests,
                            report.usage.input_tokens,
                            report.usage.output_tokens
                        )
                    };
                    (
                        !report.passed,
                        format!(
                            "{label}\n{}\n{:.1} 秒 · {usage}",
                            report.message,
                            report.elapsed_ms as f64 / MS_PER_SECOND
                        ),
                    )
                }
                Err(error) => (true, format!("{label}\n{error}")),
            };
            let input = input.clone();
            ctx.update(move |ui| {
                let app = ui.global::<App>();
                if input.api_test_draft {
                    if app.get_modal() != modal::API || !draft_matches(&ui, &input) {
                        return;
                    }
                } else if app.get_page() != page::APIS || app.get_api_id().as_str() != input.api_id
                {
                    return;
                }
                app.set_api_test_failed(failed);
                app.set_api_test_result(message.into());
            });
        }
        "api-add" => {
            ctx.update(|ui| {
                let a = ui.global::<App>();
                a.set_api_id("".into());
                a.set_api_copying(false);
                a.set_api_test_result("".into());
                a.set_api_name("".into());
                a.set_api_endpoint("".into());
                a.set_api_model("".into());
                a.set_api_key("".into());
                a.set_api_key_edited(false);
                a.set_api_protocol(PROTOCOL_INDEX_CHAT_COMPLETIONS);
                a.set_api_format(FORMAT_INDEX_JSON_BATCH);
                a.set_api_reasoning(REASONING_INDEX_DEFAULT);
                a.set_api_reasoning_custom("".into());
                a.set_api_output_tokens("".into());
                a.set_api_concurrency(ApiProfile::DEFAULT_MAX_CONCURRENCY as i32);
                a.set_api_remember_key(true);
                a.set_error("".into());
                a.set_modal(modal::API.into());
            });
        }
        "api-edit" | "api-copy" => {
            let host = ctx.app().await;
            let profiles = host.settings().await?.api_configuration.profiles;
            let mut p = profiles
                .iter()
                .find(|p| p.id == input.argument)
                .cloned()
                .ok_or_else(|| CoreError::InvalidData("API 配置不存在。".into()))?;
            let key = host.decrypt_key(&p).await;
            let copying = action == "api-copy";
            if copying {
                p.name = profile_copy_name(&p.name, &profiles);
            }
            ctx.update(move |ui| {
                let a = ui.global::<App>();
                a.set_api_id(p.id.into());
                a.set_api_copying(copying);
                a.set_api_test_result("".into());
                a.set_api_name(p.name.into());
                a.set_api_endpoint(p.endpoint.into());
                a.set_api_model(p.model.into());
                match key {
                    Ok(key) => {
                        a.set_api_key(key.into());
                        a.set_error("".into());
                    }
                    Err(error) => {
                        a.set_api_key("".into());
                        a.set_error(error.to_string().into());
                    }
                }
                a.set_api_remember_key(!p.requires_session_key);
                a.set_api_key_edited(false);
                a.set_api_protocol(if p.protocol == PROTOCOL_RESPONSES {
                    PROTOCOL_INDEX_RESPONSES
                } else {
                    PROTOCOL_INDEX_CHAT_COMPLETIONS
                });
                a.set_api_format(if p.translation_format == FORMAT_PLAIN_TEXT {
                    FORMAT_INDEX_PLAIN_TEXT
                } else {
                    FORMAT_INDEX_JSON_BATCH
                });
                let effort = p.analysis_reasoning_effort.as_deref().unwrap_or("");
                a.set_api_reasoning(
                    REASONING_PRESETS
                        .iter()
                        .position(|s| *s == effort)
                        .unwrap_or(REASONING_PRESETS.len()) as i32,
                );
                a.set_api_reasoning_custom(effort.into());
                a.set_api_output_tokens(
                    p.analysis_max_output_tokens
                        .map(|value| value.to_string())
                        .unwrap_or_default()
                        .into(),
                );
                a.set_api_concurrency(
                    p.max_concurrency
                        .unwrap_or(ApiProfile::DEFAULT_MAX_CONCURRENCY) as i32,
                );
                a.set_modal(modal::API.into());
            });
        }
        "api-save" => {
            let host = ctx.app().await;
            let settings = host.settings().await?;
            let old = settings
                .api_configuration
                .profiles
                .into_iter()
                .find(|p| p.id == input.api_id);
            let mut p = old.unwrap_or_else(ApiProfile::default);
            let saved = async {
                let key = api_key_update(&p, input)?;
                update_api_profile(&mut p, input)?;
                host.save_api_profile(p, key, input.api_remember_key).await
            }
            .await;
            let id = match saved {
                Ok(id) => id,
                Err(error) => {
                    ctx.update(|ui| ui.global::<App>().set_modal(modal::API.into()));
                    return Err(error);
                }
            };
            ctx.update(move |ui| {
                let a = ui.global::<App>();
                a.set_api_id(id.into());
                a.set_api_copying(false);
                a.set_api_key("".into());
                a.set_api_test_result("".into());
                a.set_error("".into());
            });
            refresh(ctx, None).await?;
        }
        "api-delete-dialog" => show_dialog(
            ctx,
            modal::API_DELETE,
            "删除模型配置",
            "项目中已选的该接口将显示为不可用。翻译会使用其他可用主力接口或顺序备用接口。".into(),
        ),
        "api-delete" => {
            ctx.app().await.delete_api_profile(&input.api_id).await?;
            ctx.update(|ui| {
                let app = ui.global::<App>();
                app.set_api_id("".into());
                app.set_api_test_result("".into());
            });
            refresh(ctx, None).await?;
        }
        "analysis-api"
        | "repair-api"
        | "chain-add-primary"
        | "chain-add-fallback"
        | "chain-remove"
        | "chain-up"
        | "chain-down"
        | "chain-promote"
        | "chain-demote"
        | "chain-inherit"
        | "save-defaults"
        | "save-project-settings" => {
            let host = ctx.app().await;
            let settings = host.settings().await?;
            let (chain, primary_count) = edit_translation_chain(action, input, &settings);
            let analysis = settings
                .api_configuration
                .profiles
                .get(input.analysis_index as usize)
                .map(|p| p.id.clone());
            let repair = settings
                .api_configuration
                .profiles
                .get((input.repair_index - 1) as usize)
                .map(|p| p.id.clone());
            let edits_budget = action == "save-defaults" || action == "save-project-settings";
            let budget = if edits_budget && input.page == page::APIS {
                input
                    .budget
                    .trim()
                    .parse::<u64>()
                    .map_err(|_| CoreError::InvalidData("Token 预算应为整数。".into()))?
            } else {
                settings.adaptation_token_budget
            };
            if input.page == page::APIS {
                host.save_grouped_api_defaults(analysis, repair, chain, primary_count, budget)
                    .await?;
                refresh(ctx, None).await?;
            } else {
                let updates = project_settings_updates(
                    action,
                    input,
                    analysis,
                    repair,
                    chain,
                    primary_count,
                )?;
                let saved = host
                    .save_project_settings_with_terminology_impact(&input.project_id, updates)
                    .await?;
                refresh(ctx, Some(&input.project_id)).await?;
                if let Some(saved) = saved
                    && !saved.changed_terms.is_empty()
                {
                    crate::terminology_ui::apply_save_result(ctx, &input.project_id, saved);
                }
            }
            if action != "save-project-settings" {
                let original = input.clone();
                ctx.update(move |ui| {
                    let a = ui.global::<App>();
                    if a.get_page() != original.page
                        || a.get_project_id().as_str() != original.project_id
                    {
                        return;
                    }
                    a.set_language(original.language.into());
                    a.set_style(original.style.into());
                    a.set_terminology(original.terminology.into());
                    a.set_terminology_edited(original.terminology_edited);
                    a.set_batch_size(original.batch_size);
                    if !edits_budget {
                        a.set_budget(original.budget.into());
                        a.set_loaded_budget(original.loaded_budget.into());
                    }
                });
            }
        }
        "browse-locale-emulator" => {
            if let Some(file) = rfd::AsyncFileDialog::new()
                .set_title("选择 Locale Emulator 的 LEProc.exe")
                .add_filter("Locale Emulator", &["exe"])
                .pick_file()
                .await
            {
                let selected = file.path().display().to_string();
                ctx.update(move |ui| {
                    let app = ui.global::<App>();
                    if app.get_page() == page::SETTINGS {
                        app.set_locale_emulator_path(selected.into());
                    }
                });
            }
        }
        "save-application" => {
            let host = ctx.app().await;
            let game_launch = GameLaunchSettings {
                default_method: crate::launch_ui::method_at(input.default_launch_method)?,
                locale_emulator_path: input.locale_emulator_path.trim().into(),
            };
            host.save_application_settings(
                input.concurrency.max(0) as usize,
                input.isolate_llm_execution,
                game_launch,
            )
            .await?;
            if !input.project_id.is_empty() {
                crate::launch_ui::refresh(ctx, &input.project_id, false).await?;
            }
            ctx.update(|ui| ui.global::<App>().set_activity("程序设置已保存。".into()));
        }
        _ => return Ok(false),
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analysis_output_limit_preserves_defaults_and_rejects_invalid_drafts() {
        let mut profile = ApiProfile::default();
        let mut input = UiInput::default();
        update_api_profile(&mut profile, &input).unwrap();
        assert_eq!(profile.analysis_max_output_tokens, None);
        assert_eq!(profile.analysis_output_limit().unwrap(), 64_000);
        input.api_output_tokens = " 128000 ".into();
        update_api_profile(&mut profile, &input).unwrap();
        assert_eq!(profile.analysis_output_limit().unwrap(), 128_000);
        for value in ["not a number", "0", "128001"] {
            input.api_output_tokens = value.into();
            assert!(update_api_profile(&mut profile, &input).is_err());
        }
    }

    #[test]
    fn api_concurrency_defaults_to_one_and_validates_bounds() {
        let mut profile = ApiProfile::default();
        let mut input = UiInput::default();
        update_api_profile(&mut profile, &input).unwrap();
        assert_eq!(profile.max_concurrency, None);
        assert_eq!(profile.concurrency_limit().unwrap(), 1);
        input.api_concurrency = 4;
        update_api_profile(&mut profile, &input).unwrap();
        assert_eq!(profile.max_concurrency, Some(4));
        assert_eq!(profile.concurrency_limit().unwrap(), 4);
        input.api_concurrency = 32;
        update_api_profile(&mut profile, &input).unwrap();
        assert_eq!(profile.concurrency_limit().unwrap(), 32);
        input.api_concurrency = 33;
        assert!(update_api_profile(&mut profile, &input).is_err());
    }

    fn loaded_input() -> UiInput {
        UiInput {
            analysis_index: 0,
            loaded_analysis_index: 0,
            chain: vec!["translation-default".into()],
            primary_profile_count: 1,
            budget: "1000000".into(),
            loaded_budget: "1000000".into(),
            language: "简体中文".into(),
            batch_size: 50,
            ..UiInput::default()
        }
    }

    #[test]
    fn an_unavailable_saved_key_survives_unrelated_edits() {
        let profile = ApiProfile {
            encrypted_api_key: Some("fixture".into()),
            ..Default::default()
        };
        let mut input = UiInput {
            api_id: "existing".into(),
            api_remember_key: true,
            ..Default::default()
        };
        assert_eq!(api_key_update(&profile, &input).unwrap(), None);
        input.api_remember_key = false;
        assert!(api_key_update(&profile, &input).is_err());
        input.api_copying = true;
        assert!(api_key_update(&profile, &input).is_err());
        input.api_key_edited = true;
        assert_eq!(
            api_key_update(&profile, &input).unwrap().as_deref(),
            Some("")
        );
        input.api_key = "replacement".into();
        assert_eq!(
            api_key_update(&profile, &input).unwrap().as_deref(),
            Some("replacement")
        );
    }

    #[test]
    fn switching_scope_disables_the_previous_settings_form_until_loaded() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = crate::view::MainWindow::new().unwrap();
        let app = ui.global::<App>();
        app.set_project_id("project".into());
        app.set_page(page::PROJECT);
        app.set_loaded_settings_project_id(app.get_settings_project_id());
        app.set_settings_loaded(true);
        assert!(app.get_settings_ready());
        app.set_page(page::APIS);
        assert!(!app.get_settings_ready());
        assert_eq!(app.get_settings_project_id(), "");
        app.set_loaded_settings_project_id(app.get_settings_project_id());
        assert!(app.get_settings_ready());
        app.set_page(page::PROJECT);
        assert!(!app.get_settings_ready());
    }

    #[test]
    fn object_glossary_edits_preserve_json_and_unedited_forms_skip_the_field() {
        let object = json!({"a=b": "value\ncontinued"});
        let mut input = UiInput {
            terminology_is_object: true,
            terminology: object.to_string(),
            ..loaded_input()
        };
        let save = |input: &UiInput| {
            project_settings_updates("save-project-settings", input, None, None, Vec::new(), 0)
        };
        assert!(save(&input).unwrap().get("terminology").is_none());
        input.terminology_edited = true;
        assert_eq!(save(&input).unwrap()["terminology"], object);
        input.terminology = "incomplete".into();
        assert!(save(&input).is_err());
    }

    #[test]
    fn saving_translation_options_does_not_pin_global_defaults() {
        let input = UiInput {
            style: "保留原文语气".into(),
            ..loaded_input()
        };
        let updates = project_settings_updates(
            "save-project-settings",
            &input,
            Some("analysis-default".into()),
            None,
            input.chain.clone(),
            input.primary_profile_count,
        )
        .unwrap();

        assert_eq!(
            updates,
            json!({
                "targetLanguage": "简体中文", "style": "保留原文语气",
                "batchSize": 50
            })
        );
    }

    #[test]
    fn budget_updates_only_save_changed_values() {
        for (budget, expected) in [
            ("2000000", json!({"adaptationTokenBudget": 2_000_000})),
            ("01000000", json!({})),
        ] {
            let input = UiInput {
                budget: budget.into(),
                ..loaded_input()
            };
            assert_eq!(adaptation_budget_updates(&input).unwrap(), expected);
        }
    }

    #[test]
    fn api_edits_only_save_the_changed_selection() {
        let mut input = loaded_input();
        assert_eq!(
            project_settings_updates(
                "analysis-api",
                &input,
                Some("analysis-default".into()),
                None,
                input.chain.clone(),
                input.primary_profile_count
            )
            .unwrap(),
            json!({})
        );
        assert_eq!(
            project_settings_updates(
                "chain-add-primary",
                &input,
                None,
                None,
                input.chain.clone(),
                input.primary_profile_count,
            )
            .unwrap(),
            json!({})
        );
        input.analysis_index = 1;
        assert_eq!(
            project_settings_updates(
                "analysis-api",
                &input,
                Some("analysis-custom".into()),
                None,
                input.chain.clone(),
                input.primary_profile_count
            )
            .unwrap(),
            json!({"analysisProfileId": "analysis-custom"})
        );
        assert_eq!(
            project_settings_updates("chain-remove", &input, None, None, Vec::new(), 0).unwrap(),
            json!({"translationProfileIds": [], "translationPrimaryProfileCount": 0, "translationProfileId": null})
        );
        assert_eq!(
            project_settings_updates("chain-inherit", &input, None, None, input.chain.clone(), 1)
                .unwrap(),
            json!({"translationProfileIds": null, "translationPrimaryProfileCount": null, "translationProfileId": null})
        );
    }

    #[test]
    fn repair_api_edits_preserve_project_inheritance() {
        let mut input = loaded_input();
        assert_eq!(
            project_settings_updates("repair-api", &input, None, None, input.chain.clone(), 1)
                .unwrap(),
            json!({})
        );
        input.repair_index = 2;
        assert_eq!(
            project_settings_updates(
                "repair-api",
                &input,
                None,
                Some("repair-custom".into()),
                input.chain.clone(),
                1
            )
            .unwrap(),
            json!({"repairProfileId": "repair-custom"})
        );
        input.loaded_repair_index = 2;
        input.repair_index = 0;
        assert_eq!(
            project_settings_updates("repair-api", &input, None, None, input.chain.clone(), 1)
                .unwrap(),
            json!({"repairProfileId": null})
        );
    }
}
