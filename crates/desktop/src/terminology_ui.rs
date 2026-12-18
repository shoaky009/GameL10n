//! Desktop bindings for background terminology extraction, review drafts, quick term addition, and impact selection.

use std::collections::BTreeMap;

use crate::{
    Context, UiInput,
    ui_contract::{modal, page, page_arg, project_tab},
    view::{App, MainWindow, TermCandidateRow},
};
use gamel10n_core::{
    CancellationToken, CoreError, TerminologyTaskState,
    settings::project_settings_keys,
    terminology::{TerminologyExtraction, TerminologySaveResult},
    workbench::parse_terminology,
};
use serde_json::Value;
use slint::{ComponentHandle, Model, ModelRc, VecModel};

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
    pub fn try_start(ctx: &Context, ui: &MainWindow, project_id: &str) -> Option<Self> {
        if project_id.is_empty() {
            return None;
        }
        let app = ui.global::<App>();
        if app.get_project_id().as_str() == project_id && app.get_terminology_extracting() {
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

pub fn apply_state(app: &App<'_>, state: Option<&TerminologyTaskState>) {
    let Some(state) = state else {
        app.set_terminology_extracting(false);
        app.set_terminology_extract_api("".into());
        app.set_terminology_ready_count(0);
        app.set_terminology_extract_summary("".into());
        app.set_terminology_extract_message("".into());
        app.set_terminology_extract_failed(false);
        return;
    };
    app.set_terminology_extracting(state.running);
    app.set_terminology_extract_api(state.api_label.as_str().into());
    if state.running {
        app.set_terminology_ready_count(0);
        app.set_terminology_extract_summary("".into());
        app.set_terminology_extract_message(state.message.as_str().into());
        app.set_terminology_extract_failed(false);
        return;
    }
    match state.succeeded {
        Some(true) => {
            app.set_terminology_extract_failed(false);
            if let Some(extracted) = &state.result {
                let count = extracted.candidates.len().min(i32::MAX as usize) as i32;
                app.set_terminology_ready_count(count);
                if count > 0 {
                    app.set_terminology_extract_summary(format_summary(extracted).into());
                    app.set_terminology_extract_message(format_modal_message(extracted).into());
                } else {
                    app.set_terminology_extract_summary("".into());
                    app.set_terminology_extract_message(
                        "未提取到需要固定译名的新术语，可手动添加。".into(),
                    );
                }
            } else {
                app.set_terminology_ready_count(0);
                app.set_terminology_extract_summary("".into());
                app.set_terminology_extract_message(state.message.as_str().into());
            }
        }
        Some(false) => {
            app.set_terminology_ready_count(0);
            app.set_terminology_extract_summary("".into());
            app.set_terminology_extract_message(state.message.as_str().into());
            app.set_terminology_extract_failed(true);
        }
        None => {
            app.set_terminology_ready_count(0);
            app.set_terminology_extract_summary("".into());
            app.set_terminology_extract_message("".into());
            app.set_terminology_extract_failed(false);
        }
    }
}

pub fn save_open_draft(ctx: &Context, ui: &MainWindow) {
    let app = ui.global::<App>();
    let mut session = ctx.session.lock().unwrap_or_else(|e| e.into_inner());
    let Some((project_id, order)) = session.terminology_open_review.take() else {
        return;
    };
    if app.get_project_id().as_str() != project_id {
        return;
    }
    let candidates = app.get_terminology_candidates();
    if candidates.row_count() == 0 {
        return;
    }
    let entries = candidates
        .iter()
        .map(|row| {
            (
                row.source.to_string(),
                (row.target.to_string(), row.selected),
            )
        })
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
    ctx.update(move |ui| {
        let app = ui.global::<App>();
        if app.get_project_id().as_str() == id {
            app.set_terminology_affected_count(count as i32);
        }
    });
}

pub(super) fn load_terminology(app: &App<'_>, value: &serde_json::Value, count: usize) {
    let text = if value.is_object() {
        format!("{value:#}")
    } else {
        value.as_str().unwrap_or_default().to_owned()
    };
    app.set_terminology(text.into());
    app.set_terminology_is_object(value.is_object());
    app.set_terminology_edited(false);
    app.set_terminology_count(count as i32);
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
    ctx.update(move |ui| {
        let app = ui.global::<App>();
        if app.get_project_id().as_str() != project_id {
            return;
        }
        load_terminology(&app, &terminology, term_count);
        app.set_terminology_affected_count(affected_count as i32);
        app.set_status(status.into());
        if app.get_page() == page::PROJECT && app.get_tab() == project_tab::WORKBENCH {
            app.invoke_action("texts".into(), page_arg::REFRESH.into());
        }
    });
}

fn update_selected_count(app: &App<'_>) {
    let count = app
        .get_terminology_candidates()
        .iter()
        .filter(|row| row.selected)
        .count();
    app.set_terminology_selected_count(count as i32);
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
        ctx.update(move |ui| {
            let app = ui.global::<App>();
            if app.get_project_id().as_str() != id {
                return;
            }
            app.set_terminology_candidates(ModelRc::new(VecModel::default()));
            app.set_terminology_selected_count(0);
            app.set_terminology_extract_message(message.into());
            app.set_terminology_extract_failed(true);
            app.set_error("".into());
            app.set_modal(modal::TERMINOLOGY_EXTRACT.into());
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
                source: item.source.as_str().into(),
                target: target.into(),
                category: item.category.as_str().into(),
                count: item.count as i32,
                existing: existing.unwrap_or_default().into(),
                selected,
            }
        })
        .collect();
    let selected_count = rows.iter().filter(|row| row.selected).count() as i32;
    let order = state.order;
    let session = ctx.session.clone();
    ctx.update(move |ui| {
        let app = ui.global::<App>();
        let mut session = session.lock().unwrap_or_else(|e| e.into_inner());
        if app.get_project_id().as_str() != id
            || (auto_open
                && (app.get_page() != page::PROJECT
                    || !app.get_modal().is_empty()
                    || session.requested_project != id))
        {
            return;
        }
        apply_state(&app, Some(&state));
        session.terminology_open_review = Some((id, order));
        app.set_terminology_candidates(ModelRc::new(VecModel::from(rows)));
        app.set_terminology_selected_count(selected_count);
        app.set_terminology_extract_message(message.into());
        app.set_terminology_extract_failed(false);
        app.set_error("".into());
        app.set_modal(modal::TERMINOLOGY_EXTRACT.into());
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
            ctx.update(|ui| update_selected_count(&ui.global::<App>()));
        }
        "terminology-select-new" | "terminology-select-all" | "terminology-select-none" => {
            let mode = action.to_owned();
            ctx.update(move |ui| {
                let app = ui.global::<App>();
                let model = app.get_terminology_candidates();
                for index in 0..model.row_count() {
                    if let Some(mut row) = model.row_data(index) {
                        row.selected = match mode.as_str() {
                            "terminology-select-all" => true,
                            "terminology-select-new" => row.existing.is_empty(),
                            _ => false,
                        };
                        model.set_row_data(index, row);
                    }
                }
                update_selected_count(&app);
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
            ctx.update(move |ui| {
                let app = ui.global::<App>();
                if app.get_project_id().as_str() == id
                    && app.get_modal().as_str() == modal::TERMINOLOGY_EXTRACT
                {
                    app.set_modal("".into());
                }
            });
        }
        "add-term-dialog" => {
            ctx.update(|ui| {
                let app = ui.global::<App>();
                app.set_term_draft_source("".into());
                app.set_term_draft_target("".into());
                app.set_error("".into());
                app.set_modal(modal::ADD_TERM.into());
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
            ctx.update(move |ui| {
                let app = ui.global::<App>();
                if app.get_project_id().as_str() == id
                    && app.get_modal().as_str() == modal::ADD_TERM
                {
                    app.set_modal("".into());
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
            ctx.update(move |ui| {
                let app = ui.global::<App>();
                if app.get_project_id().as_str() != id {
                    return;
                }
                app.set_terminology_affected_count(0);
                app.set_selected_texts(count);
                app.set_text_query("".into());
                app.set_resource_filter(0);
                app.set_kind_filter(0);
                app.set_status_filter(0);
                app.set_only_selected(true);
                app.set_tab(project_tab::WORKBENCH);
                app.invoke_action("texts".into(), page_arg::FIRST.into());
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
        i_slint_backend_testing::init_no_event_loop();
        let ui = MainWindow::new().unwrap();
        let app = ui.global::<App>();

        apply_state(
            &app,
            Some(&TerminologyTaskState {
                running: true,
                message: "正在统计高频角色名…".into(),
                succeeded: None,
                api_label: "Batch（fast）".into(),
                order: 1,
                result: None,
            }),
        );
        assert!(app.get_terminology_extracting());
        assert_eq!(app.get_terminology_extract_api().as_str(), "Batch（fast）");
        assert_eq!(app.get_terminology_ready_count(), 0);
        assert!(!app.get_terminology_extract_failed());

        apply_state(
            &app,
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
        assert!(!app.get_terminology_extracting());
        assert_eq!(app.get_terminology_ready_count(), 1);
        assert!(
            app.get_terminology_extract_summary()
                .contains("已提取 1 条候选术语")
        );
        assert!(!app.get_terminology_extract_failed());

        apply_state(
            &app,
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
        assert_eq!(app.get_terminology_ready_count(), 0);
        assert!(app.get_terminology_extract_summary().is_empty());
        assert!(app.get_terminology_extract_message().contains("未提取到"));
        assert!(!app.get_terminology_extract_failed());

        apply_state(
            &app,
            Some(&TerminologyTaskState {
                running: false,
                message: "术语提取失败：网络超时".into(),
                succeeded: Some(false),
                api_label: "Batch（fast）".into(),
                order: 3,
                result: None,
            }),
        );
        assert_eq!(app.get_terminology_ready_count(), 0);
        assert!(app.get_terminology_extract_failed());
        assert_eq!(
            app.get_terminology_extract_message().as_str(),
            "术语提取失败：网络超时"
        );

        apply_state(&app, None);
        assert!(!app.get_terminology_extracting());
        assert_eq!(app.get_terminology_ready_count(), 0);
        assert!(app.get_terminology_extract_message().is_empty());
        assert!(app.get_terminology_extract_summary().is_empty());
        assert!(!app.get_terminology_extract_failed());
    }
}
