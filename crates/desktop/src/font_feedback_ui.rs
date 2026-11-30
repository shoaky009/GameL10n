use crate::{
    Context, UiInput,
    view::{
        App, FontCharRow, FontCharTile, FontSampleLineRow, FontSymptomRow, MainWindow,
    },
};
use gamel10n_core::{CoreError, FontSampleRow, PatchFontSamples};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::{collections::BTreeSet, path::Path, sync::Arc};
use tokio::sync::OnceCell;

pub const PAGE_SIZE: usize = 4;
const CHARS_PER_ROW: usize = 14;
const MAX_DISPLAY_CHARS: usize = CHARS_PER_ROW * 6;
const SELECTED_CHIPS_PER_ROW: usize = 10;
const MAX_SELECTED_CHARS: usize = 24;
const MAX_EXAMPLE_LINES: usize = 3;
const MAX_EXCERPT_CHARS: usize = 80;

pub struct FontSymptom {
    pub id: &'static str,
    pub label: &'static str,
    pub tooltip: &'static str,
    pub description: &'static str,
}

pub const FONT_SYMPTOMS: &[FontSymptom] = &[
    FontSymptom {
        id: "thin-some",
        label: "部分字偏细",
        tooltip: "同一句话里只有部分字明显更细、粗细不一致",
        description: "部分字明显偏细，与同句其他字粗细不一致",
    },
    FontSymptom {
        id: "small-some",
        label: "部分字偏小",
        tooltip: "同一句话里只有部分字看起来比周围的字小",
        description: "部分字可见，但实际字形比同句其他字小",
    },
    FontSymptom {
        id: "missing",
        label: "字不显示",
        tooltip: "译文里有这个字，游戏里看不到它，可能留下空位",
        description: "译文中的字在游戏里没有显示",
    },
    FontSymptom {
        id: "placeholder",
        label: "方框等符号",
        tooltip: "原字的位置出现了方框（□）、问号或替代符号（�）",
        description: "应显示文字的位置出现了方框等占位符号",
    },
    FontSymptom {
        id: "garbled",
        label: "乱码",
        tooltip: "一段译文变成了读不通的字符",
        description: "一段译文在游戏里显示为乱码",
    },
    FontSymptom {
        id: "wrong-char",
        label: "显示成别的字",
        tooltip: "译文里的某个字在游戏里变成了另一个可辨认的字",
        description: "个别字在游戏里显示成了另一个字，与译文不一致",
    },
    FontSymptom {
        id: "overlap",
        label: "文字重叠",
        tooltip: "相邻的字或上下两行叠在了一起",
        description: "相邻文字在游戏中重叠",
    },
    FontSymptom {
        id: "spacing",
        label: "字距异常",
        tooltip: "相邻字之间的距离过大或过小",
        description: "相邻文字之间的间距异常",
    },
    FontSymptom {
        id: "clipped",
        label: "文字被裁切",
        tooltip: "字只显示了一部分，笔画在边缘被截断",
        description: "文字边缘被裁切，只显示了部分笔画",
    },
    FontSymptom {
        id: "thin-all",
        label: "整体偏细",
        tooltip: "整句文字的笔画都比原版细",
        description: "整句文字的笔画都比原版细",
    },
    FontSymptom {
        id: "blurry",
        label: "文字模糊",
        tooltip: "文字的笔画边缘发虚，看不清轮廓",
        description: "文字笔画的边缘模糊",
    },
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SelectedFontChar {
    pub ch: char,
    pub unit_id: String,
    pub line_text: String,
}

#[derive(Clone, Default)]
pub struct FontFeedbackState {
    pub project_id: String,
    pub patch_key: String,
    pub loaded: bool,
    pub(crate) samples: Arc<OnceCell<Option<Arc<PatchFontSamples>>>>,
    pub request_seq: u64,
    pub selected_symptoms: Vec<String>,
    pub selected_chars: Vec<SelectedFontChar>,
    pub current_rows: Vec<FontSampleRow>,
    pub active_row: usize,
    pub query: String,
    pub offset: usize,
    pub total: usize,
    pub unfiltered_total: usize,
    pub from_patch: bool,
}

#[derive(Clone, Debug, Default)]
pub struct FontFeedbackSubmission {
    pub symptoms: Vec<String>,
    pub selected_chars: Vec<SelectedFontChar>,
}

pub fn install_callbacks(ui: &MainWindow, context: &Context) {
    let app = ui.global::<App>();
    {
        let ctx = context.clone();
        app.on_release_font_samples(move || {
            let mut session = ctx.session.lock().unwrap_or_else(|e| e.into_inner());
            let state = &mut session.font_feedback;
            state.samples = Arc::default();
            state.loaded = false;
            state.request_seq = state.request_seq.wrapping_add(1);
        });
    }
    {
        let ctx = context.clone();
        app.on_toggle_font_symptom(move |id| {
            let Some(ui) = ctx.window.upgrade() else {
                return;
            };
            let id = id.to_string();
            let symptoms = {
                let mut session = ctx.session.lock().unwrap_or_else(|e| e.into_inner());
                let list = &mut session.font_feedback.selected_symptoms;
                if let Some(pos) = list.iter().position(|existing| existing == &id) {
                    list.remove(pos);
                } else if FONT_SYMPTOMS.iter().any(|item| item.id == id) {
                    list.push(id);
                }
                symptom_rows(list)
            };
            ui.global::<App>().set_font_symptoms(symptoms);
        });
    }
    {
        let ctx = context.clone();
        app.on_select_font_line(move |index| {
            let Some(ui) = ctx.window.upgrade() else {
                return;
            };
            let snapshot = {
                let mut session = ctx.session.lock().unwrap_or_else(|e| e.into_inner());
                let state = &mut session.font_feedback;
                if index < 0 || (index as usize) >= state.current_rows.len() {
                    return;
                }
                state.active_row = index as usize;
                state.clone()
            };
            sync_picker_view(&ui.global::<App>(), &snapshot);
        });
    }
    {
        let ctx = context.clone();
        app.on_toggle_font_char(move |text| {
            let Some(ui) = ctx.window.upgrade() else {
                return;
            };
            let Some(ch) = text.chars().next() else {
                return;
            };
            let snapshot = {
                let mut session = ctx.session.lock().unwrap_or_else(|e| e.into_inner());
                let state = &mut session.font_feedback;
                if let Some(pos) = state.selected_chars.iter().position(|item| item.ch == ch) {
                    state.selected_chars.remove(pos);
                } else if state.selected_chars.len() < MAX_SELECTED_CHARS
                    && let Some(row) = state.current_rows.get(state.active_row)
                {
                    state.selected_chars.push(SelectedFontChar {
                        ch,
                        unit_id: row.unit_id.clone(),
                        line_text: row.text.clone(),
                    });
                }
                state.clone()
            };
            sync_picker_view(&ui.global::<App>(), &snapshot);
        });
    }
    {
        let ctx = context.clone();
        app.on_remove_font_char(move |text| {
            let Some(ui) = ctx.window.upgrade() else {
                return;
            };
            let Some(ch) = text.chars().next() else {
                return;
            };
            let snapshot = {
                let mut session = ctx.session.lock().unwrap_or_else(|e| e.into_inner());
                let state = &mut session.font_feedback;
                state.selected_chars.retain(|item| item.ch != ch);
                state.clone()
            };
            sync_picker_view(&ui.global::<App>(), &snapshot);
        });
    }
    {
        let ctx = context.clone();
        app.on_clear_font_chars(move || {
            let Some(ui) = ctx.window.upgrade() else {
                return;
            };
            let snapshot = {
                let mut session = ctx.session.lock().unwrap_or_else(|e| e.into_inner());
                let state = &mut session.font_feedback;
                state.selected_chars.clear();
                state.clone()
            };
            sync_picker_view(&ui.global::<App>(), &snapshot);
        });
    }
}

pub fn reset_session_state(ctx: &Context, project_id: &str, patch_key: &str) -> FontFeedbackState {
    let mut session = ctx.session.lock().unwrap_or_else(|e| e.into_inner());
    let next_seq = session.font_feedback.request_seq.wrapping_add(1);
    session.font_feedback = FontFeedbackState {
        project_id: project_id.to_owned(),
        patch_key: patch_key.to_owned(),
        request_seq: next_seq,
        ..Default::default()
    };
    session.font_feedback.clone()
}

pub fn apply_reset_view(app: &App<'_>, snapshot: &FontFeedbackState) {
    app.set_font_symptoms(symptom_rows(&snapshot.selected_symptoms));
    app.set_font_sample_query("".into());
    app.set_font_sample_loading(false);
    sync_picker_view(app, snapshot);
}

pub fn capture_submission(ctx: &Context, project_id: &str) -> FontFeedbackSubmission {
    let session = ctx.session.lock().unwrap_or_else(|e| e.into_inner());
    let state = &session.font_feedback;
    if state.project_id != project_id {
        return FontFeedbackSubmission::default();
    }
    FontFeedbackSubmission {
        symptoms: state.selected_symptoms.clone(),
        selected_chars: state.selected_chars.clone(),
    }
}

pub async fn handle(ctx: &Context, action: &str, input: &UiInput) -> Result<bool, CoreError> {
    match action {
        "font-sample-refresh" => {
            let patch_key = input.font_feedback_patch.clone().unwrap_or_default();
            let needs_load = {
                let session = ctx.session.lock().unwrap_or_else(|e| e.into_inner());
                let state = &session.font_feedback;
                !state.loaded
                    || state.project_id != input.project_id
                    || state.patch_key != patch_key
            };
            if needs_load {
                load_samples(
                    ctx,
                    &input.project_id,
                    input.font_feedback_patch.as_deref(),
                    (!input.editor_id.is_empty()).then_some(input.editor_id.as_str()),
                    "",
                    0,
                    false,
                )
                .await?;
            }
            Ok(true)
        }
        "font-sample-patch-changed" => {
            load_samples(
                ctx,
                &input.project_id,
                input.font_feedback_patch.as_deref(),
                (!input.editor_id.is_empty()).then_some(input.editor_id.as_str()),
                "",
                0,
                true,
            )
            .await?;
            Ok(true)
        }
        "font-sample-query" => {
            load_samples(
                ctx,
                &input.project_id,
                input.font_feedback_patch.as_deref(),
                (!input.editor_id.is_empty()).then_some(input.editor_id.as_str()),
                &input.argument,
                0,
                false,
            )
            .await?;
            Ok(true)
        }
        "font-sample-page" => {
            let (query, next_offset) = {
                let session = ctx.session.lock().unwrap_or_else(|e| e.into_inner());
                let state = &session.font_feedback;
                let offset = match input.argument.as_str() {
                    "prev" => state.offset.saturating_sub(PAGE_SIZE),
                    "next" if state.offset + PAGE_SIZE < state.total => state.offset + PAGE_SIZE,
                    _ => return Ok(true),
                };
                (state.query.clone(), offset)
            };
            load_samples(
                ctx,
                &input.project_id,
                input.font_feedback_patch.as_deref(),
                (!input.editor_id.is_empty()).then_some(input.editor_id.as_str()),
                &query,
                next_offset,
                false,
            )
            .await?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

pub async fn load_samples(
    ctx: &Context,
    project_id: &str,
    patch_directory: Option<&str>,
    preferred_unit_id: Option<&str>,
    query: &str,
    offset: usize,
    clear_selected_chars: bool,
) -> Result<(), CoreError> {
    let patch_key = patch_directory.unwrap_or_default().to_owned();
    let (seq, samples) = {
        let mut session = ctx.session.lock().unwrap_or_else(|e| e.into_inner());
        let state = &mut session.font_feedback;
        if state.project_id != project_id || state.patch_key != patch_key {
            state.samples = Arc::default();
        }
        if state.project_id != project_id {
            state.selected_symptoms.clear();
            state.selected_chars.clear();
            state.project_id = project_id.to_owned();
        }
        if clear_selected_chars {
            state.selected_chars.clear();
        }
        state.patch_key = patch_key.clone();
        state.query = query.to_owned();
        state.offset = offset;
        state.request_seq = state.request_seq.wrapping_add(1);
        (state.request_seq, Arc::clone(&state.samples))
    };
    let loading_project = project_id.to_owned();
    let query_owned = query.to_owned();
    let clear_query = clear_selected_chars;
    ctx.update(move |ui| {
        let app = ui.global::<App>();
        if app.get_project_id().as_str() == loading_project {
            app.set_font_sample_loading(true);
            if clear_query {
                app.set_font_sample_query(query_owned.into());
            }
        }
    });

    let patch_path = patch_directory
        .filter(|path| !path.is_empty())
        .map(Path::new);
    let app = ctx.app().await;
    let page = match samples
        .get_or_try_init(|| app.patch_font_samples(project_id, patch_path))
        .await
    {
        Ok(Some(samples)) => {
            samples
                .page(preferred_unit_id, query, offset, PAGE_SIZE)
                .await
        }
        Ok(None) => {
            app.workbench_font_samples(project_id, query, offset, PAGE_SIZE)
                .await
        }
        Err(error) => Err(error),
    };
    drop(app);

    let snapshot = {
        let mut session = ctx.session.lock().unwrap_or_else(|e| e.into_inner());
        let state = &mut session.font_feedback;
        if state.request_seq != seq || state.project_id != project_id {
            return Ok(());
        }
        match page {
            Ok(page) => {
                state.loaded = true;
                state.from_patch = page.from_patch;
                state.total = page.total;
                state.unfiltered_total = page.unfiltered_total;
                state.offset = page.offset;
                state.current_rows = page.rows;
                state.active_row = 0;
                Ok(state.clone())
            }
            Err(error) => {
                state.loaded = false;
                Err(error)
            }
        }
    };

    let target_project = project_id.to_owned();
    match snapshot {
        Ok(state) => {
            ctx.update(move |ui| {
                let app = ui.global::<App>();
                if app.get_project_id().as_str() == target_project {
                    app.set_font_sample_loading(false);
                    sync_picker_view(&app, &state);
                }
            });
            Ok(())
        }
        Err(error) => {
            ctx.update(move |ui| {
                let app = ui.global::<App>();
                if app.get_project_id().as_str() == target_project {
                    app.set_font_sample_loading(false);
                }
            });
            Err(error)
        }
    }
}

pub fn format_font_instruction(
    from_patch: bool,
    manual_latest: bool,
    symptom_ids: &[String],
    selected_chars: &[SelectedFontChar],
    user_note: &str,
) -> String {
    let symptom_descs: Vec<&'static str> = FONT_SYMPTOMS
        .iter()
        .filter(|item| symptom_ids.iter().any(|id| id == item.id))
        .map(|item| item.description)
        .collect();
    let trimmed_note = user_note.trim();
    let has_structured = !symptom_descs.is_empty() || !selected_chars.is_empty();
    let mut lines = Vec::new();
    if from_patch || has_structured {
        if symptom_descs.is_empty() {
            lines.push("字体显示异常".to_owned());
        } else {
            lines.push(format!("字体显示异常（{}）", symptom_descs.join("；")));
        }
    }
    if !selected_chars.is_empty() {
        let chars: String = selected_chars
            .iter()
            .map(|item| item.ch.to_string())
            .collect::<Vec<_>>()
            .join("、");
        lines.push(format!("异常字符：{chars}"));
        let examples = collect_example_lines(selected_chars);
        if examples.len() == 1 {
            lines.push(format!("示例译文：{}", examples[0]));
        } else if examples.len() > 1 {
            lines.push("示例译文：".to_owned());
            for example in examples {
                lines.push(format!("- {example}"));
            }
        }
    }
    if !trimmed_note.is_empty() {
        lines.push(trimmed_note.to_owned());
    }
    if from_patch && manual_latest {
        lines.push("手动试用的是最新生成的补丁。".to_owned());
    }
    lines.join("\n")
}

fn collect_example_lines(selected_chars: &[SelectedFontChar]) -> Vec<String> {
    let mut seen_keys = BTreeSet::new();
    let mut examples = Vec::new();
    for item in selected_chars {
        let excerpt = excerpt_around_char(&item.line_text, item.ch, MAX_EXCERPT_CHARS);
        if excerpt.is_empty() {
            continue;
        }
        let key = if item.unit_id.is_empty() {
            excerpt.clone()
        } else {
            item.unit_id.clone()
        };
        if seen_keys.insert(key) {
            examples.push(excerpt);
            if examples.len() >= MAX_EXAMPLE_LINES {
                break;
            }
        }
    }
    examples
}

fn excerpt_around_char(text: &str, target: char, max_chars: usize) -> String {
    let segment = text
        .split('\n')
        .map(|part| part.trim_end_matches('\r'))
        .find(|part| part.contains(target))
        .unwrap_or_else(|| text.trim_matches(['\r', '\n']));
    let chars: Vec<char> = segment.chars().collect();
    if chars.len() <= max_chars {
        return segment.to_owned();
    }
    let pos = chars.iter().position(|&ch| ch == target).unwrap_or(0);
    let end = (pos.saturating_sub(max_chars / 3) + max_chars).min(chars.len());
    let start = end.saturating_sub(max_chars);
    chars[start..end].iter().collect()
}

pub fn symptom_rows(selected: &[String]) -> ModelRc<FontSymptomRow> {
    ModelRc::new(VecModel::from(
        FONT_SYMPTOMS
            .iter()
            .map(|item| FontSymptomRow {
                id: item.id.into(),
                label: item.label.into(),
                tooltip: item.tooltip.into(),
                selected: selected.iter().any(|id| id == item.id),
            })
            .collect::<Vec<_>>(),
    ))
}

fn sync_picker_view(app: &App<'_>, state: &FontFeedbackState) {
    let selected_set: BTreeSet<char> = state.selected_chars.iter().map(|item| item.ch).collect();
    let line_rows: Vec<FontSampleLineRow> = state
        .current_rows
        .iter()
        .enumerate()
        .map(|(index, row)| FontSampleLineRow {
            id: row.unit_id.clone().into(),
            text: single_line_preview(&row.text).into(),
            detail: resource_label(&row.resource_path).into(),
            selected: index == state.active_row,
        })
        .collect();
    let (char_rows, truncated) = state
        .current_rows
        .get(state.active_row)
        .map(|row| build_char_rows(&row.text, &selected_set))
        .unwrap_or_else(|| (Vec::new(), false));
    let selected_rows = build_selected_rows(&state.selected_chars);
    let distinct_lines = state
        .selected_chars
        .iter()
        .map(|item| {
            if item.unit_id.is_empty() {
                item.line_text.as_str()
            } else {
                item.unit_id.as_str()
            }
        })
        .collect::<BTreeSet<_>>()
        .len();
    let page_count = state.total.div_ceil(PAGE_SIZE).max(1);
    let current_page = (state.offset / PAGE_SIZE) + 1;

    app.set_font_sample_from_patch(state.from_patch);
    app.set_font_sample_offset(state.offset as i32);
    app.set_font_sample_total(state.total as i32);
    app.set_font_sample_unfiltered_total(state.unfiltered_total as i32);
    app.set_font_sample_page_label(
        format!("第 {current_page}/{page_count} 页 · 共 {} 条", state.total).into(),
    );
    app.set_font_sample_lines(ModelRc::new(VecModel::from(line_rows)));
    app.set_font_char_rows(ModelRc::new(VecModel::from(char_rows)));
    app.set_font_char_truncated(truncated);
    app.set_font_selected_rows(ModelRc::new(VecModel::from(selected_rows)));
    app.set_font_selected_count(state.selected_chars.len() as i32);
    app.set_font_selected_lines(distinct_lines as i32);
}

fn build_char_rows(text: &str, selected: &BTreeSet<char>) -> (Vec<FontCharRow>, bool) {
    let mut visible: Vec<char> = Vec::new();
    let mut truncated = false;
    for ch in text.chars() {
        if ch.is_control() || ch.is_whitespace() {
            continue;
        }
        if visible.len() == MAX_DISPLAY_CHARS {
            truncated = true;
            break;
        }
        visible.push(ch);
    }
    let rows = visible
        .chunks(CHARS_PER_ROW)
        .map(|chunk| FontCharRow {
            tiles: ModelRc::new(VecModel::from(
                chunk
                    .iter()
                    .map(|&ch| FontCharTile {
                        ch: ch.to_string().into(),
                        selected: selected.contains(&ch),
                    })
                    .collect::<Vec<_>>(),
            )),
        })
        .collect();
    (rows, truncated)
}

fn build_selected_rows(selected: &[SelectedFontChar]) -> Vec<FontCharRow> {
    selected
        .chunks(SELECTED_CHIPS_PER_ROW)
        .map(|chunk| FontCharRow {
            tiles: ModelRc::new(VecModel::from(
                chunk
                    .iter()
                    .map(|item| FontCharTile {
                        ch: item.ch.to_string().into(),
                        selected: true,
                    })
                    .collect::<Vec<_>>(),
            )),
        })
        .collect()
}

fn single_line_preview(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(128));
    let mut last_space = false;
    for ch in text.chars() {
        if matches!(ch, '\r' | '\n' | '\t') {
            if !last_space && !out.is_empty() {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    out
}

fn resource_label(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_multiple_symptoms_lines_and_optional_note_in_canonical_order() {
        let chars = vec![
            SelectedFontChar {
                ch: '请',
                unit_id: "u1".into(),
                line_text: "第一行\n请问你今天还好吗？".into(),
            },
            SelectedFontChar {
                ch: '选',
                unit_id: "u2".into(),
                line_text: "返回主菜单选项".into(),
            },
        ];
        let text = format_font_instruction(
            false,
            false,
            &["spacing".into(), "placeholder".into()],
            &chars,
            "只在选项栏更明显",
        );
        assert_eq!(
            text,
            "字体显示异常（应显示文字的位置出现了方框等占位符号；相邻文字之间的间距异常）\n异常字符：请、选\n示例译文：\n- 请问你今天还好吗？\n- 返回主菜单选项\n只在选项栏更明显"
        );
    }

    #[test]
    fn keeps_verbatim_substring_around_selected_char_for_long_lines() {
        let prefix = "甲".repeat(60);
        let suffix = "乙".repeat(60);
        let long_line = format!("{prefix}请{suffix}");
        let excerpt = excerpt_around_char(&long_line, '请', MAX_EXCERPT_CHARS);
        assert_eq!(excerpt.chars().count(), MAX_EXCERPT_CHARS);
        assert!(excerpt.contains('请'));
        assert!(long_line.contains(&excerpt));
    }

    #[test]
    fn preserves_legacy_behavior_when_no_structured_font_selection() {
        assert_eq!(format_font_instruction(true, false, &[], &[], ""), "字体显示异常");
        assert_eq!(format_font_instruction(false, false, &[], &[], ""), "");
        assert_eq!(
            format_font_instruction(false, false, &[], &[], "标题偏细"),
            "标题偏细"
        );
    }
}
