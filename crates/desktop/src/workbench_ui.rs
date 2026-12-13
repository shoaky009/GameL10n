//! Desktop binding for text selection, proofreading and translation tasks.

use crate::{
    Context, UiInput, show_dialog,
    ui_contract::{modal, page, page_arg, project_tab},
    view::{App, TermRow, TextRow},
};
use gamel10n_core::{
    Application, CoreError, DEFAULT_PAGE_SIZE as PAGE_SIZE,
    settings::project_settings_keys,
    workbench::{
        FILTER_ALL, WorkbenchFilter, WorkbenchKind, WorkbenchPage, WorkbenchRow, parse_terminology,
    },
};
use gamel10n_translation::{
    execution::{RETRANSLATION_ID_HEX_LEN, TranslationOptions},
    files::hash_text,
};
use serde_json::Value;
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{
    collections::{BTreeSet, HashSet},
    sync::{Arc, atomic::Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

fn kind_label(kind: WorkbenchKind) -> &'static str {
    match kind {
        WorkbenchKind::Dialogue => "对白 / 旁白",
        WorkbenchKind::Name => "角色名",
        WorkbenchKind::Choice => "选项",
        WorkbenchKind::Ui => "菜单 / 界面",
        WorkbenchKind::Item => "物品 / 装备",
        WorkbenchKind::Skill => "技能 / 天赋",
        WorkbenchKind::System => "提示 / 说明",
    }
}

pub(crate) fn kind_filters() -> impl Iterator<Item = (&'static str, &'static str)> {
    std::iter::once((FILTER_ALL, "全部类型")).chain(
        WorkbenchKind::FILTERS
            .iter()
            .map(|&kind| (kind.key(), kind_label(kind))),
    )
}

pub(crate) fn set_kind_labels(app: &App<'_>) {
    let labels = kind_filters()
        .map(|(_, label)| label.into())
        .collect::<Vec<_>>();
    app.set_kind_labels(ModelRc::new(VecModel::from(labels)));
}

pub(crate) const STATUS_FILTERS: [&str; 11] = [
    FILTER_ALL,
    "missing",
    "pending",
    "reviewed",
    "edited",
    "invalid",
    "failed",
    "candidate",
    "automatic",
    "manual",
    "unknown",
];
const ALL_RESOURCES_LABEL: &str = "全部资源";
const EDITOR_STATUS_SAVED: &str = "已保存";
const ORIGIN_UNKNOWN: i32 = 0;
const ORIGIN_AUTOMATIC: i32 = 1;
const ORIGIN_MANUAL: i32 = 2;
const AUTOSAVE_DEBOUNCE: Duration = Duration::from_millis(400);
const CONTEXT_LEAD_ROWS: usize = 2;

static EDIT_WRITES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static SELECTION_WRITES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
// Only the visible workbench needs a read; queued, superseded views must not load another snapshot.
static TEXT_READS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone, Default)]
pub struct WorkbenchView {
    pub query: String,
    pub resource: String,
    pub kind: String,
    pub status: String,
    pub only_selected: bool,
    pub offset: usize,
    pub active_text_id: String,
    pub text_scroll_y: f32,
    pub editor_scroll_y: f32,
}
pub fn capture_view(ctx: &Context, input: &UiInput) {
    if input.project_id.is_empty() {
        return;
    }
    let mut session = ctx
        .session
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let previous = session.workbench_views.get(&input.project_id);
    let active = if input.editor_id.is_empty() {
        previous
            .map(|view| view.active_text_id.clone())
            .unwrap_or_default()
    } else {
        input.editor_id.clone()
    };
    session.workbench_views.insert(
        input.project_id.clone(),
        WorkbenchView {
            query: input.text_query.clone(),
            resource: input.resource_filter.clone(),
            kind: input.kind_filter.clone(),
            status: input.status_filter.clone(),
            only_selected: input.only_selected,
            offset: input.offset,
            active_text_id: active,
            text_scroll_y: input.text_scroll_y,
            editor_scroll_y: input.editor_scroll_y,
        },
    );
}
pub fn saved_view(ctx: &Context, id: &str) -> WorkbenchView {
    ctx.session
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .workbench_views
        .get(id)
        .cloned()
        .unwrap_or_default()
}
pub fn restore_view(app: &App<'_>, view: &WorkbenchView) {
    clear_editor(app);
    app.set_selection_busy(false);
    app.set_text_query(view.query.clone().into());
    app.set_only_selected(view.only_selected);
    app.set_offset(view.offset as i32);
    app.set_kind_filter(
        kind_filters()
            .position(|(key, _)| key == view.kind)
            .unwrap_or(0) as i32,
    );
    app.set_status_filter(
        STATUS_FILTERS
            .iter()
            .position(|status| *status == view.status)
            .unwrap_or(0) as i32,
    );
    let resources = if view.resource.is_empty() {
        vec![ALL_RESOURCES_LABEL.into()]
    } else {
        vec![ALL_RESOURCES_LABEL.into(), view.resource.clone().into()]
    };
    app.set_resources(ModelRc::new(VecModel::from(resources)));
    app.set_resource_filter(i32::from(!view.resource.is_empty()));
    app.set_text_scroll_y(view.text_scroll_y);
    app.set_editor_scroll_y(view.editor_scroll_y);
}

pub(crate) fn clear_editor(app: &App<'_>) {
    app.set_editor_id("".into());
    app.set_editor_speaker("".into());
    app.set_editor_text("".into());
    app.set_editor_dirty(false);
    app.set_editor_location("".into());
    app.set_editor_source("".into());
    app.set_editor_context("".into());
    app.set_editor_draft("".into());
    app.set_editor_validation("".into());
    app.set_editor_has_issues(false);
    app.set_candidate("".into());
    app.set_editor_status("".into());
    app.set_editor_origin(ORIGIN_UNKNOWN);
    app.set_editor_invalid(false);
    app.set_editor_reviewed(false);
    app.set_terms(ModelRc::default());
}

fn filter(ctx: &Context, input: &UiInput) -> WorkbenchFilter {
    let selection = input
        .only_selected
        .then(|| ctx.selection(&input.project_id));
    let selected_ids = match (&input.patch_failure_filter, selection) {
        (Some(affected), Some(mut selected)) => {
            let affected: HashSet<_> = affected.iter().collect();
            selected.retain(|id| affected.contains(id));
            Some(selected)
        }
        (Some(affected), None) => Some(affected.clone()),
        (None, selected) => selected,
    };
    WorkbenchFilter {
        query: input.text_query.clone(),
        status: input.status_filter.clone(),
        kind: input.kind_filter.clone(),
        resource_path: (!input.resource_filter.is_empty()).then(|| input.resource_filter.clone()),
        selected_ids,
        ..Default::default()
    }
}

pub(crate) async fn ensure_selection(
    ctx: &Context,
    id: &str,
) -> Result<Arc<Vec<String>>, CoreError> {
    if let Some(selection) = ctx
        .session
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .text_selection
        .get(id)
        .cloned()
    {
        return Ok(selection);
    }
    let saved = ctx.app().await.load_text_selection(id).await?;
    let mut session = ctx
        .session
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    Ok(session
        .text_selection
        .entry(id.into())
        .or_insert_with(|| Arc::new(saved))
        .clone())
}

async fn save_selection(ctx: &Context, id: &str, selection: Vec<String>) -> Result<(), CoreError> {
    ctx.app().await.save_text_selection(id, &selection).await?;
    ctx.set_selection(id, selection);
    Ok(())
}

async fn change_selection(ctx: &Context, action: &str, input: &UiInput) -> Result<(), CoreError> {
    let _gate = SELECTION_WRITES.lock().await;
    let current = ensure_selection(ctx, &input.project_id).await?;
    if action == "select-clear" {
        return save_selection(ctx, &input.project_id, Vec::new()).await;
    }
    let mut selected: BTreeSet<_> = current.iter().cloned().collect();
    drop(current);
    match action {
        "select-text" => {
            selected.insert(input.argument.clone());
        }
        "deselect-text" => {
            selected.remove(&input.argument);
        }
        "select-page" => selected.extend(input.visible_text_ids.iter().cloned()),
        _ => selected.extend(
            ctx.app()
                .await
                .matching_text_ids(&input.project_id, &filter(ctx, input))
                .await?,
        ),
    }
    save_selection(ctx, &input.project_id, selected.into_iter().collect()).await
}

pub(crate) fn selection_action(action: &str) -> bool {
    matches!(
        action,
        "select-text" | "deselect-text" | "select-page" | "select-matching" | "select-clear"
    )
}

fn refresh_selection(ctx: &Context, id: &str) {
    let id = id.to_owned();
    let session = ctx.session.clone();
    ctx.update(move |ui| {
        let app = ui.global::<App>();
        if app.get_project_id().as_str() != id {
            return;
        }
        let saved = session.lock().unwrap_or_else(|error| error.into_inner());
        let selection: HashSet<_> = saved
            .text_selection
            .get(&id)
            .into_iter()
            .flat_map(|ids| ids.iter())
            .map(String::as_str)
            .collect();
        app.set_selected_texts(selection.len() as i32);
        let rows = app.get_texts();
        for (index, mut row) in rows.iter().enumerate() {
            let selected = selection.contains(row.id.as_str());
            if row.selected != selected {
                row.selected = selected;
                rows.set_row_data(index, row);
            }
        }
        drop(saved);
        app.set_selection_busy(false);
        if app.get_only_selected() {
            let page_target = if app.get_selected_texts() == 0 {
                app.set_only_selected(false);
                page_arg::FIRST
            } else {
                page_arg::CURRENT
            };
            if app.get_page() == page::PROJECT && app.get_tab() == project_tab::WORKBENCH {
                app.invoke_action("texts".into(), page_target.into());
            }
        }
    });
}

async fn edit_write(
    ctx: &Context,
    input: &UiInput,
) -> Option<tokio::sync::MutexGuard<'static, ()>> {
    let guard = EDIT_WRITES.lock().await;
    (ctx.edit_generation.load(Ordering::SeqCst) == input.editor_revision).then_some(guard)
}

async fn save_editor(ctx: &Context, input: &UiInput, reviewed: bool) -> Result<bool, CoreError> {
    let Some(_guard) = edit_write(ctx, input).await else {
        return Ok(false);
    };
    save_locked(ctx, input, reviewed).await?;
    Ok(ctx.edit_generation.load(Ordering::SeqCst) == input.editor_revision)
}

async fn save_locked(ctx: &Context, input: &UiInput, reviewed: bool) -> Result<(), CoreError> {
    if input.project_id.is_empty() || input.editor_id.is_empty() {
        return Ok(());
    }
    let app = ctx.app().await;
    app.save_translation_edit(
        &input.project_id,
        &input.editor_id,
        input.editor_text.clone(),
        reviewed,
    )
    .await?;
    let row = app
        .workbench_row(&input.project_id, &input.editor_id)
        .await?;
    let validation = validation_message(&row);
    let has_issues = row.failure.is_some() || !row.issues.is_empty();
    let origin = origin_code(&row);
    let invalid = !row.issues.is_empty();
    let id = input.project_id.clone();
    let editor = input.editor_id.clone();
    let text = input.editor_text.clone();
    let generation = ctx.edit_generation.clone();
    let revision = input.editor_revision;
    ctx.update(move |ui| {
        let a = ui.global::<App>();
        if a.get_project_id().as_str() == id
            && a.get_editor_id().as_str() == editor
            && a.get_editor_text().as_str() == text
            && generation.load(Ordering::SeqCst) == revision
        {
            a.set_editor_dirty(false);
            a.set_editor_reviewed(reviewed);
            a.set_editor_validation(validation.into());
            a.set_editor_has_issues(has_issues);
            a.set_editor_origin(origin);
            a.set_editor_invalid(invalid);
            a.set_editor_status(EDITOR_STATUS_SAVED.into());
        }
    });
    let bg_ctx = ctx.clone();
    let bg_id = input.project_id.clone();
    ctx.runtime.spawn(async move {
        let _ = crate::project_ui::refresh_patch(&bg_ctx, &bg_id).await;
    });
    Ok(())
}

/// A superseded editor snapshot must not trigger an action that relies on its contents.
pub async fn flush_editor(ctx: &Context, input: &UiInput) -> Result<bool, CoreError> {
    if input.editor_dirty && !input.editor_id.is_empty() && !input.project_id.is_empty() {
        return save_editor(ctx, input, false).await;
    }
    Ok(ctx.edit_generation.load(Ordering::SeqCst) == input.editor_revision)
}

fn origin_code(row: &WorkbenchRow) -> i32 {
    use gamel10n_translation::storage::TranslationOrigin;
    match row.origin {
        TranslationOrigin::Automatic => ORIGIN_AUTOMATIC,
        TranslationOrigin::Manual => ORIGIN_MANUAL,
        TranslationOrigin::Unknown => ORIGIN_UNKNOWN,
    }
}

fn row_metadata(row: &WorkbenchRow) -> slint::SharedString {
    let kind = WorkbenchKind::from_kind(&row.unit.kind)
        .map(kind_label)
        .unwrap_or(&row.unit.kind);
    match &row.unit.speaker {
        Some(speaker) => format!("{speaker} · {kind}").into(),
        None => kind.into(),
    }
}

fn validation_message(row: &WorkbenchRow) -> String {
    let mut message = String::new();
    if let Some(failure) = &row.failure {
        message.push_str(failure);
        message.push('\n');
    }
    if row.text.is_none() {
        message.push_str("尚未翻译，可输入译文或使用翻译功能。");
    } else if row.issues.is_empty() {
        message.push_str("文本格式检查通过。确认校对前请检查含义、角色名和控制标记。");
    } else {
        for (index, issue) in row.issues.iter().enumerate() {
            if index > 0 {
                message.push('；');
            }
            message.push_str(&issue.message);
        }
        message.push_str("\n可保留为草稿；修正后才能确认校对或加入补丁。");
    }
    message
}

struct EditorSnapshot {
    row: WorkbenchRow,
    context: String,
    terms: Vec<(String, String)>,
}

async fn load_editor_snapshot(
    app: &Application,
    id: &str,
    editor_id: &str,
) -> Result<EditorSnapshot, CoreError> {
    let row = app.workbench_row(id, editor_id).await?;
    let mut context = app.workbench_context(id, editor_id).await?;
    let project = app.open_project(id).await?;
    if let Some(previous) = &row.previous_edit {
        context.push_str("\n\n原文、上下文或目标语言已变化，旧校对未自动采用：\n");
        context.push_str(previous);
    }
    let terminology = parse_terminology(
        project
            .settings
            .get(project_settings_keys::TERMINOLOGY)
            .unwrap_or(&Value::Null),
    );
    let terms: Vec<_> = terminology
        .into_iter()
        .filter(|(source, _)| row.unit.contains_term(source))
        .collect();
    Ok(EditorSnapshot {
        row,
        context,
        terms,
    })
}

fn apply_editor_snapshot(
    a: &App<'_>,
    saved: &mut crate::UiSession,
    id: &str,
    snapshot: EditorSnapshot,
) {
    let row = snapshot.row;
    let validation = validation_message(&row);
    let has_issues = row.failure.is_some() || !row.issues.is_empty();
    let status = if row.text.is_some() {
        EDITOR_STATUS_SAVED
    } else {
        ""
    };
    a.set_editor_location(
        format!(
            "{}\n位置：{} · {}",
            row.unit.resource_path, row.unit.locator, row.unit.kind
        )
        .into(),
    );
    let view = saved.workbench_views.entry(id.to_owned()).or_default();
    let scroll = if view.active_text_id == row.unit.id {
        view.editor_scroll_y
    } else {
        0.0
    };
    view.active_text_id = row.unit.id.clone();
    view.editor_scroll_y = scroll;
    a.set_editor_scroll_y(scroll);
    a.set_editor_origin(origin_code(&row));
    a.set_editor_invalid(!row.issues.is_empty());
    a.set_editor_source(row.unit.source_text.into());
    a.set_editor_speaker(row.unit.speaker.unwrap_or_default().into());
    a.set_editor_context(snapshot.context.into());
    a.set_editor_text(row.text.unwrap_or_default().into());
    a.set_editor_draft(row.model_text.unwrap_or_default().into());
    a.set_editor_status(status.into());
    a.set_editor_validation(validation.into());
    a.set_editor_has_issues(has_issues);
    a.set_editor_reviewed(row.reviewed);
    a.set_editor_dirty(false);
    a.set_editor_id(row.unit.id.into());
    a.set_candidate(row.candidate.unwrap_or_default().into());
    a.set_terms(ModelRc::new(VecModel::from(
        snapshot
            .terms
            .into_iter()
            .map(|(source, target)| TermRow {
                source: source.into(),
                target: target.into(),
            })
            .collect::<Vec<_>>(),
    )));
}

pub struct PreloadedWorkbench {
    selection: Arc<Vec<String>>,
    page: WorkbenchPage,
    resource: String,
    scroll_y: f32,
    editor: Option<EditorSnapshot>,
}

pub async fn preload_for_project(
    ctx: &Context,
    id: &str,
    view: &WorkbenchView,
    view_revision: u64,
    editor_revision: u64,
) -> Result<Option<PreloadedWorkbench>, CoreError> {
    let is_current = || {
        ctx.generation.load(Ordering::SeqCst) == view_revision
            && ctx.edit_generation.load(Ordering::SeqCst) == editor_revision
            && ctx.is_requested_project(id)
    };
    if id.is_empty() || !is_current() {
        return Ok(None);
    }
    let _read = TEXT_READS.lock().await;
    if !is_current() {
        return Ok(None);
    }
    let host = ctx.app().await;
    let selection = Arc::new(host.load_text_selection(id).await?);
    if !is_current() {
        return Ok(None);
    }
    let options = WorkbenchFilter {
        query: view.query.clone(),
        status: if view.status.is_empty() {
            FILTER_ALL.into()
        } else {
            view.status.clone()
        },
        kind: if view.kind.is_empty() {
            FILTER_ALL.into()
        } else {
            view.kind.clone()
        },
        resource_path: (!view.resource.is_empty()).then(|| view.resource.clone()),
        selected_ids: view.only_selected.then(|| selection.to_vec()),
        ..Default::default()
    };
    let generation = ctx.generation.clone();
    let view_current = move || generation.load(Ordering::SeqCst) == view_revision;
    let mut page = host
        .workbench_page_while(id, &options, view.offset, PAGE_SIZE, view_current.clone())
        .await?;
    if !is_current() {
        return Ok(None);
    }
    if page.rows.is_empty() && page.total > 0 && view.offset > 0 {
        page = host
            .workbench_page_while(
                id,
                &options,
                (page.total - 1) / PAGE_SIZE * PAGE_SIZE,
                PAGE_SIZE,
                view_current,
            )
            .await?;
        if !is_current() {
            return Ok(None);
        }
    }
    let first = page
        .rows
        .iter()
        .find(|row| row.unit.id == view.active_text_id)
        .or_else(|| page.rows.first())
        .map(|row| row.unit.id.clone());
    let editor = if let Some(editor_id) = first {
        let snapshot = load_editor_snapshot(&host, id, &editor_id).await?;
        if !is_current() {
            return Ok(None);
        }
        Some(snapshot)
    } else {
        None
    };
    let scroll_y = if view.offset != page.offset {
        0.0
    } else {
        view.text_scroll_y
    };
    Ok(Some(PreloadedWorkbench {
        selection,
        page,
        resource: view.resource.clone(),
        scroll_y,
        editor,
    }))
}

pub fn apply_preloaded(
    a: &App<'_>,
    saved: &mut crate::UiSession,
    id: &str,
    preloaded: PreloadedWorkbench,
) {
    saved
        .text_selection
        .insert(id.to_owned(), preloaded.selection.clone());
    let selected: HashSet<&str> = preloaded.selection.iter().map(String::as_str).collect();
    let page = preloaded.page;
    let rows = page
        .rows
        .into_iter()
        .map(|row| {
            let metadata = row_metadata(&row);
            TextRow {
                origin: origin_code(&row),
                reviewed: row.reviewed,
                invalid: !row.issues.is_empty(),
                failed: row.failure.is_some(),
                candidate: row.candidate.is_some(),
                id: row.unit.id.as_str().into(),
                location: format!("{} · {}", row.unit.resource_path, row.unit.locator).into(),
                source: row.unit.source_text.into(),
                translation: row.text.unwrap_or_default().into(),
                metadata,
                selected: selected.contains(row.unit.id.as_str()),
            }
        })
        .collect::<Vec<_>>();
    let row_count = rows.len();
    a.set_shown(row_count as i32);
    a.set_text_total(page.total.min(i32::MAX as usize) as i32);
    a.set_offset(page.offset.min(i32::MAX as usize) as i32);
    a.set_selected_texts(selected.len() as i32);
    a.set_texts(ModelRc::new(VecModel::from(rows)));
    let resource_index = page
        .resources
        .iter()
        .position(|path| *path == preloaded.resource)
        .map_or(0, |index| index + 1);
    let mut resources = vec![ALL_RESOURCES_LABEL.into()];
    resources.extend(page.resources.into_iter().map(Into::into));
    a.set_resources(ModelRc::new(VecModel::from(resources)));
    a.set_resource_filter(resource_index as i32);
    a.set_text_scroll_y(preloaded.scroll_y);
    let view = saved.workbench_views.entry(id.to_owned()).or_default();
    view.offset = page.offset;
    view.text_scroll_y = preloaded.scroll_y;
    a.set_counts(
        format!(
            "{} 条 · 已译 {} · 已校对 {} · 格式问题 {} · 翻译失败 {}",
            page.summary.total,
            page.summary.translated,
            page.summary.reviewed,
            page.summary.invalid,
            page.summary.failed
        )
        .into(),
    );
    if let Some(editor) = preloaded.editor {
        apply_editor_snapshot(a, saved, id, editor);
    } else {
        clear_editor(a);
    }
    a.set_loading(false);
}

async fn render_editor(ctx: &Context, input: &UiInput, editor_id: &str) -> Result<(), CoreError> {
    render_editor_from(ctx, input, &input.editor_id, editor_id).await
}

async fn render_editor_from(
    ctx: &Context,
    input: &UiInput,
    previous_editor: &str,
    editor_id: &str,
) -> Result<(), CoreError> {
    let id = &input.project_id;
    let revision = input.editor_revision;
    let view_revision = input.view_revision;
    let app = ctx.app().await;
    let snapshot = load_editor_snapshot(&app, id, editor_id).await?;
    let id = id.to_owned();
    let generation = ctx.edit_generation.clone();
    let view_generation = ctx.generation.clone();
    let session = ctx.session.clone();
    let previous_editor = previous_editor.to_owned();
    ctx.update(move |ui| {
        let a = ui.global::<App>();
        if a.get_project_id().as_str() != id
            || generation.load(Ordering::SeqCst) != revision
            || view_generation.load(Ordering::SeqCst) != view_revision
            || a.get_page() != page::PROJECT
            || a.get_tab() != project_tab::WORKBENCH
            || a.get_editor_id().as_str() != previous_editor
                && a.get_editor_id().as_str() != snapshot.row.unit.id
            || a.get_editor_dirty()
        {
            return;
        }
        let mut saved = session.lock().unwrap_or_else(|error| error.into_inner());
        apply_editor_snapshot(&a, &mut saved, &id, snapshot);
    });
    Ok(())
}

fn finish_loading(ctx: &Context, input: &UiInput) {
    let generation = ctx.generation.clone();
    let revision = input.view_revision;
    ctx.update(move |ui| {
        if generation.load(Ordering::SeqCst) == revision {
            ui.global::<App>().set_loading(false);
        }
    });
}

#[derive(Default)]
struct PageTransition {
    clear_filters: bool,
    scroll_to_row: Option<usize>,
    previous_editor: Option<String>,
}

async fn texts(ctx: &Context, input: &UiInput) -> Result<(), CoreError> {
    load_texts(ctx, input, PageTransition::default()).await
}

async fn load_texts(
    ctx: &Context,
    input: &UiInput,
    transition: PageTransition,
) -> Result<(), CoreError> {
    let revision = input.view_revision;
    let is_current = || {
        ctx.generation.load(Ordering::SeqCst) == revision
            && ctx.is_requested_project(&input.project_id)
    };
    if input.project_id.is_empty()
        || input.page != page::PROJECT
        || input.tab != project_tab::WORKBENCH
        || !is_current()
    {
        return Ok(());
    }
    let _read = TEXT_READS.lock().await;
    if !is_current() {
        return Ok(());
    }
    let editor_revision = input.editor_revision;
    if matches!(
        input.argument.as_str(),
        page_arg::FIRST | page_arg::NEXT | page_arg::PREVIOUS
    ) {
        if !flush_editor(ctx, input).await? {
            finish_loading(ctx, input);
            return Ok(());
        }
        if !is_current() {
            return Ok(());
        }
    }
    capture_view(ctx, input);
    let saved = saved_view(ctx, &input.project_id);
    let selection = ensure_selection(ctx, &input.project_id).await;
    if !is_current() {
        return Ok(());
    }
    selection?;
    let offset = match input.argument.as_str() {
        page_arg::NEXT => input.offset.saturating_add(PAGE_SIZE),
        page_arg::PREVIOUS => input.offset.saturating_sub(PAGE_SIZE),
        page_arg::FIRST => 0,
        _ => input.offset,
    };
    let app = ctx.app().await;
    let options = filter(ctx, input);
    let generation = ctx.generation.clone();
    let view_current = move || generation.load(Ordering::SeqCst) == revision;
    let page = app
        .workbench_page_while(
            &input.project_id,
            &options,
            offset,
            PAGE_SIZE,
            view_current.clone(),
        )
        .await;
    if !is_current() {
        return Ok(());
    }
    let mut page = page?;
    if page.rows.is_empty() && page.total > 0 && offset > 0 {
        let last_page = app
            .workbench_page_while(
                &input.project_id,
                &options,
                (page.total - 1) / PAGE_SIZE * PAGE_SIZE,
                PAGE_SIZE,
                view_current,
            )
            .await;
        if !is_current() {
            return Ok(());
        }
        page = last_page?;
    }
    let preferred = if input.editor_id.is_empty() {
        &saved.active_text_id
    } else {
        &input.editor_id
    };
    let first = page
        .rows
        .iter()
        .find(|row| row.unit.id == *preferred)
        .or_else(|| page.rows.first())
        .map(|row| row.unit.id.clone());
    let clear = first.is_none();
    let id = input.project_id.clone();
    let generation = ctx.generation.clone();
    let session = ctx.session.clone();
    let resource = input.resource_filter.clone();
    let default_scroll = if matches!(
        input.argument.as_str(),
        page_arg::FIRST | page_arg::NEXT | page_arg::PREVIOUS
    ) || input.offset != page.offset
    {
        0.0
    } else {
        input.text_scroll_y
    };
    let clear_filters = transition.clear_filters;
    let scroll_to_row = transition.scroll_to_row;
    let previous_editor = transition
        .previous_editor
        .unwrap_or_else(|| input.editor_id.clone());
    let edit_generation = ctx.edit_generation.clone();
    ctx.update(move |ui| {
        let a = ui.global::<App>();
        if a.get_project_id().as_str() != id
            || a.get_page() != page::PROJECT
            || a.get_tab() != project_tab::WORKBENCH
            || generation.load(Ordering::SeqCst) != revision
        {
            return;
        }
        if clear_filters {
            a.set_text_query("".into());
            a.set_kind_filter(0);
            a.set_status_filter(0);
            a.set_only_selected(false);
            a.set_only_patch_failure(false);
        }
        let mut saved = session.lock().unwrap_or_else(|error| error.into_inner());
        let selected: HashSet<_> = saved
            .text_selection
            .get(&id)
            .into_iter()
            .flat_map(|ids| ids.iter())
            .map(String::as_str)
            .collect();
        let rows = page
            .rows
            .into_iter()
            .map(|row| {
                let metadata = row_metadata(&row);
                TextRow {
                    origin: origin_code(&row),
                    reviewed: row.reviewed,
                    invalid: !row.issues.is_empty(),
                    failed: row.failure.is_some(),
                    candidate: row.candidate.is_some(),
                    id: row.unit.id.as_str().into(),
                    location: format!("{} · {}", row.unit.resource_path, row.unit.locator).into(),
                    source: row.unit.source_text.into(),
                    translation: row.text.unwrap_or_default().into(),
                    metadata,
                    selected: selected.contains(row.unit.id.as_str()),
                }
            })
            .collect::<Vec<_>>();
        let row_count = rows.len();
        a.set_shown(row_count as i32);
        a.set_text_total(page.total.min(i32::MAX as usize) as i32);
        a.set_offset(page.offset.min(i32::MAX as usize) as i32);
        a.set_selected_texts(selected.len() as i32);
        a.set_texts(ModelRc::new(VecModel::from(rows)));
        let resource_index = page
            .resources
            .iter()
            .position(|path| *path == resource)
            .map_or(0, |index| index + 1);
        let mut resources = vec![ALL_RESOURCES_LABEL.into()];
        resources.extend(page.resources.into_iter().map(Into::into));
        a.set_resources(ModelRc::new(VecModel::from(resources)));
        a.set_resource_filter(resource_index as i32);
        let scroll = if let Some(row_index) = scroll_to_row {
            let row_height = a.get_text_row_height();
            let top_row = row_index.saturating_sub(CONTEXT_LEAD_ROWS);
            let desired = (top_row as f32) * row_height;
            let viewport = a.get_text_list_viewport_height();
            let content = (row_count as f32) * row_height;
            let clamped = if viewport > 0.0 {
                desired.min((content - viewport).max(0.0))
            } else {
                desired
            };
            if clamped > 0.0 { -clamped } else { 0.0 }
        } else {
            default_scroll
        };
        a.set_text_scroll_y(scroll);
        let view = saved.workbench_views.entry(id.clone()).or_default();
        view.offset = page.offset;
        view.text_scroll_y = scroll;
        drop(saved);
        if clear
            && !a.get_editor_dirty()
            && edit_generation.load(Ordering::SeqCst) == editor_revision
        {
            clear_editor(&a);
        }
        a.set_counts(
            format!(
                "{} 条 · 已译 {} · 已校对 {} · 格式问题 {} · 翻译失败 {}",
                page.summary.total,
                page.summary.translated,
                page.summary.reviewed,
                page.summary.invalid,
                page.summary.failed
            )
            .into(),
        );
        a.set_loading(false);
    });
    if let Some(first) = first
        && is_current()
        && ctx.edit_generation.load(Ordering::SeqCst) == editor_revision
    {
        render_editor_from(ctx, input, &previous_editor, &first).await?;
    }
    Ok(())
}

async fn retranslation_id(
    app: &Application,
    project: &str,
    selected: &[String],
) -> Result<String, CoreError> {
    // Completed rows carry this ID so a resumed retranslation can skip already paid requests.
    if let Some(scope) = app.translation_scope(project).await?
        && !scope.completed
        && let (Some(id), Some(previous)) = (scope.retranslation_id, scope.unit_ids)
        && (previous == selected
            || previous.iter().collect::<HashSet<_>>() == selected.iter().collect::<HashSet<_>>())
    {
        return Ok(id);
    }
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    Ok(hash_text(&format!("{project}{timestamp}"))[..RETRANSLATION_ID_HEX_LEN].to_owned())
}

pub async fn handle(ctx: &Context, action: &str, input: &UiInput) -> Result<bool, CoreError> {
    match action {
        "insert-term" => {
            let id = input.project_id.clone();
            let editor = input.editor_id.clone();
            let text: slint::SharedString = input.argument.clone().into();
            ctx.update(move |ui| {
                let a = ui.global::<App>();
                if a.get_project_id().as_str() == id
                    && a.get_editor_id().as_str() == editor
                    && a.get_editor_editable()
                {
                    ui.window()
                        .dispatch_event(slint::platform::WindowEvent::KeyPressed {
                            text: text.clone(),
                        });
                    ui.window()
                        .dispatch_event(slint::platform::WindowEvent::KeyReleased { text });
                }
            });
        }
        "texts" => texts(ctx, input).await?,
        action if selection_action(action) => {
            let result = change_selection(ctx, action, input).await;
            refresh_selection(ctx, &input.project_id);
            result?;
        }
        "edit-text" => {
            if flush_editor(ctx, input).await? {
                render_editor(ctx, input, &input.argument).await?;
            }
        }
        "save-edit" => {
            if flush_editor(ctx, input).await? {
                ctx.refresh_texts(&input.project_id);
            }
        }
        "edit-changed" => {
            let revision = input.editor_revision;
            let id = input.project_id.clone();
            let editor = input.editor_id.clone();
            let generation = ctx.edit_generation.clone();
            ctx.update(move |ui| {
                let a = ui.global::<App>();
                if a.get_project_id().as_str() == id
                    && a.get_editor_id().as_str() == editor
                    && generation.load(Ordering::SeqCst) == revision
                {
                    a.set_editor_status("等待保存…".into());
                    a.set_editor_reviewed(false);
                }
            });
            tokio::time::sleep(AUTOSAVE_DEBOUNCE).await;
            if save_editor(ctx, input, false).await? {
                ctx.refresh_texts(&input.project_id);
            }
        }
        "locate-context" => {
            let target_id = if input.argument.is_empty() {
                input.editor_id.clone()
            } else {
                input.argument.clone()
            };
            if input.project_id.is_empty() || target_id.is_empty() {
                finish_loading(ctx, input);
                return Ok(true);
            }
            if !flush_editor(ctx, input).await? {
                finish_loading(ctx, input);
                return Ok(true);
            }
            let revision = input.view_revision;
            let is_current = || {
                ctx.generation.load(Ordering::SeqCst) == revision
                    && ctx.is_requested_project(&input.project_id)
            };
            if !is_current() {
                return Ok(true);
            }
            let index = ctx
                .app()
                .await
                .workbench_text_index(&input.project_id, &target_id)
                .await?;
            if !is_current() {
                return Ok(true);
            }
            let Some(index) = index else {
                finish_loading(ctx, input);
                return Ok(true);
            };
            let mut page = input.clone();
            page.argument = page_arg::CURRENT.into();
            page.text_query.clear();
            page.resource_filter.clear();
            page.kind_filter = FILTER_ALL.into();
            page.status_filter = FILTER_ALL.into();
            page.only_selected = false;
            page.patch_failure_filter = None;
            page.offset = index / PAGE_SIZE * PAGE_SIZE;
            if target_id != input.editor_id {
                page.editor_scroll_y = 0.0;
            }
            page.editor_id = target_id;
            load_texts(
                ctx,
                &page,
                PageTransition {
                    clear_filters: true,
                    scroll_to_row: Some(index % PAGE_SIZE),
                    previous_editor: Some(input.editor_id.clone()),
                },
            )
            .await?;
        }
        "editor-step" | "review-next" => {
            let current = if action == "review-next" {
                save_editor(ctx, input, true).await?
            } else {
                flush_editor(ctx, input).await?
            };
            if !current {
                finish_loading(ctx, input);
                return Ok(true);
            }
            let direction = if action == "review-next" {
                1
            } else {
                input.argument.parse::<i32>().unwrap_or(1)
            };
            let mut page = input.clone();
            page.argument = page_arg::CURRENT.into();
            if let Some((next, index)) = ctx
                .app()
                .await
                .adjacent_text(
                    &input.project_id,
                    &filter(ctx, input),
                    &input.editor_id,
                    direction,
                )
                .await?
            {
                render_editor(ctx, input, &next).await?;
                page.editor_id = next;
                page.offset = index / PAGE_SIZE * PAGE_SIZE;
            }
            texts(ctx, &page).await?;
        }
        "unreview" => {
            let Some(_guard) = edit_write(ctx, input).await else {
                return Ok(true);
            };
            if input.editor_dirty {
                save_locked(ctx, input, false).await?;
            }
            ctx.app()
                .await
                .mark_reviewed(
                    &input.project_id,
                    std::slice::from_ref(&input.editor_id),
                    false,
                )
                .await?;
            ctx.refresh_texts(&input.project_id);
        }
        "bulk-review" => {
            show_dialog(
                ctx,
                modal::BULK_REVIEW,
                "确认所选译文已校对",
                format!(
                    "请确认已检查所选 {} 条译文的含义和表达。未翻译、有格式问题或已校对的文本会跳过。",
                    ensure_selection(ctx, &input.project_id).await?.len()
                ),
            );
        }
        "bulk-review-confirm" => {
            let Some(_guard) = edit_write(ctx, input).await else {
                return Ok(true);
            };
            if input.editor_dirty {
                save_locked(ctx, input, false).await?;
            }
            let selection = ensure_selection(ctx, &input.project_id).await?;
            let count = ctx
                .app()
                .await
                .mark_reviewed(&input.project_id, &selection, true)
                .await?;
            let id = input.project_id.clone();
            ctx.update(move |ui| {
                let a = ui.global::<App>();
                if a.get_project_id().as_str() == id {
                    a.set_status(
                        format!("已确认 {count} 条译文校对，跳过未翻译或格式异常的文本。").into(),
                    );
                }
            });
            ctx.refresh_texts(&input.project_id);
        }
        "candidate" => {
            if !flush_editor(ctx, input).await? {
                return Ok(true);
            }
            let app = ctx.app().await;
            let row = app
                .workbench_row(&input.project_id, &input.editor_id)
                .await?;
            if row.candidate.is_none() {
                let result = app
                    .translate_project(
                        &input.project_id,
                        TranslationOptions {
                            batch_size: 1,
                            unit_ids: Some(vec![input.editor_id.clone()]),
                            candidate_only: true,
                            collect_translations: false,
                            ..Default::default()
                        },
                    )
                    .await;
                ctx.refresh_texts(&input.project_id);
                result?;
            } else {
                ctx.refresh_texts(&input.project_id);
            }
        }
        "accept-candidate" | "discard-candidate" | "undo-edit" => {
            let Some(_guard) = edit_write(ctx, input).await else {
                return Ok(true);
            };
            if input.editor_dirty {
                save_locked(ctx, input, false).await?;
            }
            let app = ctx.app().await;
            match action {
                "accept-candidate" => {
                    app.adopt_candidate(&input.project_id, &input.editor_id)
                        .await?
                }
                "discard-candidate" => {
                    app.discard_candidate(&input.project_id, &input.editor_id)
                        .await?
                }
                _ => {
                    app.undo_translation_edit(&input.project_id, &input.editor_id)
                        .await?
                }
            }
            ctx.refresh_texts(&input.project_id);
            if matches!(action, "accept-candidate" | "undo-edit") {
                let bg_ctx = ctx.clone();
                let bg_id = input.project_id.clone();
                ctx.runtime.spawn(async move {
                    let _ = crate::project_ui::refresh_patch(&bg_ctx, &bg_id).await;
                });
            }
        }
        "retranslate-dialog" => show_dialog(
            ctx,
            modal::RETRANSLATE,
            "重新翻译所选文本",
            format!(
                "将重新翻译所选 {} 条文本，包括已编辑和已校对的文本。新译文通过检查后替换当前译文并标为待校对；失败文本保留原译文。",
                ensure_selection(ctx, &input.project_id).await?.len()
            ),
        ),
        "translate" => {
            if !flush_editor(ctx, input).await? {
                return Ok(true);
            }
            let app = ctx.app().await;
            if input.argument == FILTER_ALL
                && let Some(scope) = app.translation_scope(&input.project_id).await?
                && !scope.completed
                && (scope.unit_ids.is_some()
                    || scope.preview_slot.is_some()
                    || scope.install_patch_after)
            {
                let range = scope.unit_ids.as_ref().map_or_else(
                    || {
                        if scope.install_patch_after {
                            "全部文本（完成后自动生成并安装补丁）".into()
                        } else {
                            "开始翻译时已提取的全部文本".into()
                        }
                    },
                    |ids| format!("所选的 {} 条文本", ids.len()),
                );
                show_dialog(
                    ctx,
                    modal::RESUME_TRANSLATION,
                    "继续上次翻译",
                    format!("上次翻译范围为{range}。继续时会复用已保存的有效译文。"),
                );
                return Ok(true);
            }
            if input.argument == "resume" {
                let result = app.resume_translation(&input.project_id, false).await;
                ctx.refresh_texts(&input.project_id);
                let _ = crate::project_ui::refresh_patch(ctx, &input.project_id).await;
                let _ = crate::launch_ui::refresh(ctx, &input.project_id, false).await;
                match result {
                    Ok(_) => return Ok(true),
                    Err(CoreError::ModifiedInstalledFiles(paths)) => {
                        show_dialog(
                            ctx,
                            modal::INSTALL_OVERWRITE,
                            "已安装文件有改动",
                            format!(
                                "全量补丁已生成，但以下已安装文件在运行游戏后发生改动（如游戏保存配置）：\n{}\n\n原版备份（.bak）仍完好。是否覆盖这些改动并安装新补丁？（原版备份不会被覆盖）",
                                paths.join("\n")
                            ),
                        );
                        return Ok(true);
                    }
                    Err(error) => return Err(error),
                }
            }
            let full_install = input.argument == "full-install";
            let mut options = TranslationOptions {
                batch_size: input.batch_size.max(1) as usize,
                build_patch_after: input.argument == "trial" || full_install,
                install_patch_after: full_install,
                collect_translations: false,
                ..Default::default()
            };
            if !matches!(
                input.argument.as_str(),
                FILTER_ALL | "force-all" | "full-install"
            ) {
                let selection = ensure_selection(ctx, &input.project_id).await?;
                if selection.is_empty() {
                    return Err(CoreError::InvalidData("请先选择要翻译的文本。".into()));
                }
                if input.argument == "retranslate" {
                    options.retranslation_id =
                        Some(retranslation_id(&app, &input.project_id, &selection).await?);
                }
                options.unit_ids = Some(selection.to_vec());
            }
            let result = app.translate_project(&input.project_id, options).await;
            ctx.refresh_texts(&input.project_id);
            if input.argument == "trial" || full_install {
                let _ = crate::project_ui::refresh_patch(ctx, &input.project_id).await;
                let _ = crate::launch_ui::refresh(ctx, &input.project_id, false).await;
            }
            match result {
                Ok(_) => {}
                Err(CoreError::ModifiedInstalledFiles(paths)) => {
                    show_dialog(
                        ctx,
                        modal::INSTALL_OVERWRITE,
                        "已安装文件有改动",
                        format!(
                            "全量补丁已生成，但以下已安装文件在运行游戏后发生改动（如游戏保存配置）：\n{}\n\n原版备份（.bak）仍完好。是否覆盖这些改动并安装新补丁？（原版备份不会被覆盖）",
                            paths.join("\n")
                        ),
                    );
                }
                Err(error) => return Err(error),
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}
