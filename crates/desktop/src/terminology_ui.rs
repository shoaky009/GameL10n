//! Desktop bindings for background terminology extraction, review drafts, quick term addition, and impact selection.

use std::collections::BTreeMap;

use crate::{
    app::{Context, UiInput},
    state::{AppState, TermCandidateRow},
    ui_contract::{modal, page, page_arg, project_tab},
};
use gamel10n_core::{
    CancellationToken, CoreError, TerminologyTaskState,
    settings::project_settings_keys,
    terminology::{TerminologyExtraction, TerminologySaveResult},
    workbench::parse_terminology,
};
use serde_json::Value;

#[derive(Clone, Debug)]
pub struct TerminologyDraft {
    pub order: u64,
    pub entries: BTreeMap<String, (String, bool)>,
}

pub struct TerminologyStartGuard {
    ctx: Context,
    project_id: String,
}

impl TerminologyStartGuard {
    pub fn try_start(ctx: &Context, app: &AppState, project_id: &str) -> Option<Self> {
        if project_id.is_empty() {
            return None;
        }
        if app.project_id == project_id && app.terminology_extracting {
            return None;
        }
        let mut session = ctx.session.lock().unwrap_or_else(|e| e.into_inner());
        if !session.terminology_starting.insert(project_id.to_owned()) {
            return None;
        }
        Some(Self {
            ctx: ctx.clone(),
            project_id: project_id.to_owned(),
        })
    }
}

impl Drop for TerminologyStartGuard {
    fn drop(&mut self) {
        self.ctx
            .session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .terminology_starting
            .remove(&self.project_id);
    }
}

pub fn format_summary(extracted: &TerminologyExtraction) -> String {
    let total = extracted.candidates.len();
    if total == 0 {
        return "未提取到需要固定译名的新术语，可手动添加。".into();
    }
    let usage = crate::token_ui::usage(
        extracted.usage.input_tokens,
        extracted.usage.output_tokens,
        extracted.usage.cached_tokens.unwrap_or(0),
    );
    if usage.text.is_empty() {
        format!(
            "已提取 {total} 条候选术语（{} / {}）",
            extracted.provider_name, extracted.model
        )
    } else {
        format!(
            "已提取 {total} 条候选术语（{} / {} · {}）",
            extracted.provider_name, extracted.model, usage.text
        )
    }
}

pub fn format_modal_message(extracted: &TerminologyExtraction) -> String {
    if extracted.candidates.is_empty() {
        return "未提取到需要固定译名的新术语，可手动添加。".into();
    }
    format!(
        "{}。已有术语默认不勾选，可按需修改译文。",
        format_summary(extracted)
    )
}

pub fn apply_state(app: &mut AppState, state: Option<&TerminologyTaskState>) {
    let Some(state) = state else {
        app.terminology_extracting = false;
        app.terminology_extract_api.clear();
        app.terminology_ready_count = 0;
        app.terminology_extract_summary.clear();
        app.terminology_extract_message.clear();
        app.terminology_extract_failed = false;
        return;
    };
    app.terminology_extracting = state.running;
    app.terminology_extract_api.clone_from(&state.api_label);
    if state.running {
        app.terminology_ready_count = 0;
        app.terminology_extract_summary.clear();
        app.terminology_extract_message.clone_from(&state.message);
        app.terminology_extract_failed = false;
        return;
    }
    match state.succeeded {
        Some(true) => {
            app.terminology_extract_failed = false;
            if let Some(extracted) = &state.result {
                let count = extracted.candidates.len().min(i32::MAX as usize) as i32;
                app.terminology_ready_count = count;
                if count > 0 {
                    app.terminology_extract_summary = format_summary(extracted);
                    app.terminology_extract_message = format_modal_message(extracted);
                } else {
                    app.terminology_extract_summary.clear();
                    app.terminology_extract_message =
                        "未提取到需要固定译名的新术语，可手动添加。".into();
                }
            } else {
                app.terminology_ready_count = 0;
                app.terminology_extract_summary.clear();
                app.terminology_extract_message.clone_from(&state.message);
            }
        }
        Some(false) => {
            app.terminology_ready_count = 0;
            app.terminology_extract_summary.clear();
            app.terminology_extract_message.clone_from(&state.message);
            app.terminology_extract_failed = true;
        }
        None => {
            app.terminology_ready_count = 0;
            app.terminology_extract_summary.clear();
            app.terminology_extract_message.clear();
            app.terminology_extract_failed = false;
        }
    }
}

pub fn save_open_draft(ctx: &Context, app: &AppState) {
    let mut session = ctx.session.lock().unwrap_or_else(|e| e.into_inner());
    let Some((project_id, order)) = session.terminology_open_review.take() else {
        return;
    };
    if app.project_id != project_id || app.terminology_candidates.is_empty() {
        return;
    }
    let entries = app
        .terminology_candidates
        .iter()
        .map(|row| (row.source.clone(), (row.target.clone(), row.selected)))
        .collect();
    session
        .terminology_drafts
        .insert(project_id, TerminologyDraft { order, entries });
}

pub fn clear_project_state(ctx: &Context, ids: &[String]) {
    let mut session = ctx.session.lock().unwrap_or_else(|e| e.into_inner());
    for id in ids {
        session.terminology_drafts.remove(id);
        session.terminology_affected.remove(id);
    }
    if session
        .terminology_open_review
        .as_ref()
        .is_some_and(|(id, _)| ids.contains(id))
    {
        session.terminology_open_review = None;
    }
}

pub fn sync_affected_count(ctx: &Context, id: &str) {
    let count = ctx
        .session
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .terminology_affected
        .get(id)
        .map_or(0, Vec::len);
    let id = id.to_owned();
    ctx.update(move |app| {
        if app.project_id == id {
            app.terminology_affected_count = count as i32;
        }
    });
}

pub(crate) fn load_terminology(app: &mut AppState, value: &serde_json::Value, count: usize) {
    let text = if value.is_object() {
        format!("{value:#}")
    } else {
        value.as_str().unwrap_or_default().to_owned()
    };
    app.terminology = text;
    app.terminology_is_object = value.is_object();
    app.terminology_edited = false;
    app.terminology_count = count as i32;
}

pub fn apply_save_result(ctx: &Context, id: &str, saved: TerminologySaveResult) {
    let affected_count = saved.affected_unit_ids.len();
    {
        let mut session = ctx.session.lock().unwrap_or_else(|e| e.into_inner());
        if affected_count > 0 {
            session
                .terminology_affected
                .insert(id.to_owned(), saved.affected_unit_ids);
        } else {
            session.terminology_affected.remove(id);
        }
    }
    let project_id = id.to_owned();
    let terminology = saved.terminology;
    let term_count = saved.term_count;
    let status = if affected_count > 0 {
        format!("术语表已保存（共 {term_count} 条），有 {affected_count} 条已译文本受影响")
    } else {
        format!("术语表已保存（共 {term_count} 条）")
    };
    ctx.update(move |app| {
        if app.project_id != project_id {
            return;
        }
        load_terminology(app, &terminology, term_count);
        app.terminology_affected_count = affected_count as i32;
        app.status = status;
        if app.page == page::PROJECT && app.tab == project_tab::WORKBENCH {
            app.invoke_action("texts", page_arg::REFRESH);
        }
    });
}

pub fn update_selected_count(app: &mut AppState) {
    app.terminology_selected_count = app
        .terminology_candidates
        .iter()
        .filter(|row| row.selected)
        .count() as i32;
}

fn clear_draft(ctx: &Context, id: &str) {
    let mut session = ctx.session.lock().unwrap_or_else(|e| e.into_inner());
    session.terminology_drafts.remove(id);
    if session
        .terminology_open_review
        .as_ref()
        .is_some_and(|(open_id, _)| open_id == id)
    {
        session.terminology_open_review = None;
    }
}

async fn open_review_modal(
    ctx: &Context,
    host: &gamel10n_core::Application,
    id: &str,
    auto_open: bool,
) {
    if auto_open && !ctx.is_requested_project(id) {
        return;
    }
    let Some(state) = host.terminology_state(id) else {
        return;
    };
    if state.running {
        return;
    }
    let id = id.to_owned();
    if state.succeeded == Some(false) {
        if auto_open {
            return;
        }
        let message = state.message;
        ctx.update(move |app| {
            if app.project_id != id {
                return;
            }
            app.terminology_candidates.clear();
            app.terminology_selected_count = 0;
            app.terminology_extract_message = message;
            app.terminology_extract_failed = true;
            app.error.clear();
            app.modal = modal::TERMINOLOGY_EXTRACT.into();
        });
        return;
    }
    let Some(extracted) = state.result.as_ref() else {
        return;
    };
    if auto_open && extracted.candidates.is_empty() {
        return;
    }
    let current_terms = host.open_project(&id).await.ok().map(|project| {
        parse_terminology(
            project
                .settings
                .get(project_settings_keys::TERMINOLOGY)
                .unwrap_or(&Value::Null),
        )
    });
    if !host
        .terminology_state(&id)
        .is_some_and(|current| !current.running && current.order == state.order)
    {
        return;
    }
    let draft = ctx
        .session
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .terminology_drafts
        .get(&id)
        .filter(|draft| draft.order == state.order)
        .cloned();
    let message = format_modal_message(extracted);
    let rows: Vec<TermCandidateRow> = extracted
        .candidates
        .iter()
        .map(|item| {
            let existing = match &current_terms {
                Some(terms) => terms.get(&item.source).cloned(),
                None => item.existing_target.clone(),
            };
            let (target, selected) = if let Some((draft_target, draft_selected)) = draft
                .as_ref()
                .and_then(|draft| draft.entries.get(&item.source))
            {
                (draft_target.clone(), *draft_selected)
            } else {
                (item.target.clone(), existing.is_none())
            };
            TermCandidateRow {
                source: item.source.clone(),
                target,
                category: item.category.clone(),
                count: item.count as i32,
                existing: existing.unwrap_or_default(),
                selected,
            }
        })
        .collect();
    let selected_count = rows.iter().filter(|row| row.selected).count() as i32;
    let order = state.order;
    let session = ctx.session.clone();
    ctx.update(move |app| {
        let mut session = session.lock().unwrap_or_else(|e| e.into_inner());
        if app.project_id != id
            || (auto_open
                && (app.page != page::PROJECT
                    || !app.modal.is_empty()
                    || session.requested_project != id))
        {
            return;
        }
        apply_state(app, Some(&state));
        session.terminology_open_review = Some((id, order));
        app.terminology_candidates = rows;
        app.terminology_selected_count = selected_count;
        app.terminology_extract_message = message;
        app.terminology_extract_failed = false;
        app.error.clear();
        app.modal = modal::TERMINOLOGY_EXTRACT.into();
    });
}

pub async fn handle(ctx: &Context, action: &str, input: &UiInput) -> Result<bool, CoreError> {
    match action {
        "terminology-extract-cancel" => {
            ctx.app()
                .await
                .cancel_terminology_extraction(&input.project_id);
        }
        "terminology-extract" => {
            clear_draft(ctx, &input.project_id);
            let host = ctx.app().await;
            match host
                .extract_project_terminology(&input.project_id, &CancellationToken::new())
                .await
            {
                Ok(_) => {
                    open_review_modal(ctx, &host, &input.project_id, true).await;
                }
                Err(error) => {
                    if matches!(
                        &error,
                        CoreError::Engine(gamel10n_engines::EngineError::Cancelled)
                    ) {
                        return Ok(true);
                    }
                    let message = error.to_string();
                    let recorded = host.terminology_state(&input.project_id).is_some_and(|s| {
                        !s.running && s.succeeded == Some(false) && s.message == message
                    });
                    if !recorded {
                        return Err(error);
                    }
                }
            }
        }
        "terminology-review" => {
            let host = ctx.app().await;
            open_review_modal(ctx, &host, &input.project_id, false).await;
        }
        "terminology-dismiss" => {
            clear_draft(ctx, &input.project_id);
            ctx.app()
                .await
                .dismiss_terminology_extraction(&input.project_id);
        }
        "terminology-selection-changed" => {
            ctx.update(update_selected_count);
        }
        "terminology-select-new" | "terminology-select-all" | "terminology-select-none" => {
            let mode = action.to_owned();
            ctx.update(move |app| {
                for row in &mut app.terminology_candidates {
                    row.selected = match mode.as_str() {
                        "terminology-select-all" => true,
                        "terminology-select-new" => row.existing.is_empty(),
                        _ => false,
                    };
                }
                update_selected_count(app);
            });
        }
        "terminology-apply" => {
            if input.terminology_selected.is_empty() {
                return Err(CoreError::InvalidData("请至少选择一条候选术语。".into()));
            }
            let host = ctx.app().await;
            let saved = host
                .merge_project_terminology(&input.project_id, &input.terminology_selected)
                .await?;
            clear_draft(ctx, &input.project_id);
            host.dismiss_terminology_extraction(&input.project_id);
            apply_save_result(ctx, &input.project_id, saved);
            let id = input.project_id.clone();
            ctx.update(move |app| {
                if app.project_id == id && app.modal == modal::TERMINOLOGY_EXTRACT {
                    app.modal.clear();
                }
            });
        }
        "add-term-dialog" => {
            ctx.update(|app| {
                app.term_draft_source.clear();
                app.term_draft_target.clear();
                app.error.clear();
                app.modal = modal::ADD_TERM.into();
            });
        }
        "add-term-save" => {
            let saved = ctx
                .app()
                .await
                .merge_project_terminology(
                    &input.project_id,
                    &[(
                        input.term_draft_source.clone(),
                        input.term_draft_target.clone(),
                    )],
                )
                .await?;
            apply_save_result(ctx, &input.project_id, saved);
            let id = input.project_id.clone();
            ctx.update(move |app| {
                if app.project_id == id && app.modal == modal::ADD_TERM {
                    app.modal.clear();
                }
            });
        }
        "terminology-select-affected" => {
            let ids = ctx
                .session
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .terminology_affected
                .remove(&input.project_id)
                .unwrap_or_default();
            if ids.is_empty() {
                sync_affected_count(ctx, &input.project_id);
                return Ok(true);
            }
            ctx.app()
                .await
                .save_text_selection(&input.project_id, &ids)
                .await?;
            let count = ids.len() as i32;
            ctx.set_selection(&input.project_id, ids);
            let id = input.project_id.clone();
            ctx.update(move |app| {
                if app.project_id != id {
                    return;
                }
                app.terminology_affected_count = 0;
                app.selected_texts = count;
                app.text_query.clear();
                app.resource_filter = 0;
                app.kind_filter = 0;
                app.status_filter = 0;
                app.only_selected = true;
                app.tab = project_tab::WORKBENCH;
                app.invoke_action("texts", page_arg::FIRST);
            });
        }
        "terminology-dismiss-affected" => {
            ctx.session
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .terminology_affected
                .remove(&input.project_id);
            sync_affected_count(ctx, &input.project_id);
        }
        _ => return Ok(false),
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gamel10n_core::terminology::TerminologyCandidate;
    use gamel10n_translation::TokenUsage;

    #[test]
    fn apply_state_transitions_between_running_ready_empty_failed_and_idle() {
        let mut app = AppState::default();

        apply_state(
            &mut app,
            Some(&TerminologyTaskState {
                running: true,
                message: "正在统计高频角色名…".into(),
                succeeded: None,
                api_label: "Batch（fast）".into(),
                order: 1,
                result: None,
            }),
        );
        assert!(app.terminology_extracting);
        assert_eq!(app.terminology_extract_api, "Batch（fast）");
        assert_eq!(app.terminology_ready_count, 0);
        assert!(!app.terminology_extract_failed);

        apply_state(
            &mut app,
            Some(&TerminologyTaskState {
                running: false,
                message: "已提取 1 条候选术语（Batch / fast）。".into(),
                succeeded: Some(true),
                api_label: "Batch（fast）".into(),
                order: 1,
                result: Some(TerminologyExtraction {
                    candidates: vec![TerminologyCandidate {
                        source: "アリス".into(),
                        target: "爱丽丝".into(),
                        category: "character".into(),
                        count: 12,
                        existing_target: None,
                        selected: true,
                    }],
                    usage: TokenUsage {
                        input_tokens: 1200,
                        output_tokens: 300,
                        ..TokenUsage::default()
                    },
                    provider_name: "Batch".into(),
                    model: "fast".into(),
                }),
            }),
        );
        assert!(!app.terminology_extracting);
        assert_eq!(app.terminology_ready_count, 1);
        assert!(
            app.terminology_extract_summary
                .contains("已提取 1 条候选术语")
        );
        assert!(!app.terminology_extract_failed);

        apply_state(
            &mut app,
            Some(&TerminologyTaskState {
                running: false,
                message: "未提取到需要固定译名的新术语，可手动添加。".into(),
                succeeded: Some(true),
                api_label: "Batch（fast）".into(),
                order: 2,
                result: Some(TerminologyExtraction {
                    candidates: Vec::new(),
                    usage: TokenUsage::default(),
                    provider_name: "Batch".into(),
                    model: "fast".into(),
                }),
            }),
        );
        assert_eq!(app.terminology_ready_count, 0);
        assert!(app.terminology_extract_summary.is_empty());
        assert!(app.terminology_extract_message.contains("未提取到"));
        assert!(!app.terminology_extract_failed);

        apply_state(
            &mut app,
            Some(&TerminologyTaskState {
                running: false,
                message: "术语提取失败：网络超时".into(),
                succeeded: Some(false),
                api_label: "Batch（fast）".into(),
                order: 3,
                result: None,
            }),
        );
        assert_eq!(app.terminology_ready_count, 0);
        assert!(app.terminology_extract_failed);
        assert_eq!(app.terminology_extract_message, "术语提取失败：网络超时");

        apply_state(&mut app, None);
        assert!(!app.terminology_extracting);
        assert_eq!(app.terminology_ready_count, 0);
        assert!(app.terminology_extract_message.is_empty());
        assert!(app.terminology_extract_summary.is_empty());
        assert!(!app.terminology_extract_failed);
    }
}
