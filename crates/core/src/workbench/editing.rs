//! Durable proofreading operations shared by committed pages and live translation previews.
use super::*;
use crate::library::{EditedText, LibraryRefresh};
use gamel10n_translation::edits::EditStore;

pub(super) enum Edit {
    Save(String, bool),
    Review(bool),
    Undo,
    Adopt,
    Discard,
}
pub(super) type EditableRow = (usize, TranslationUnit, RowState);

pub(super) struct CommittedEdit {
    entries: usize,
    changed_text: Option<EditedText>,
}

impl Edit {
    pub(super) fn commit(
        &self,
        store: &EditStore,
        language: &str,
        encoding: Option<FixedOutputEncoding>,
        rows: &[EditableRow],
    ) -> Result<CommittedEdit, CoreError> {
        store.update(|saved| {
            let mut changes = EditChanges::default();
            let mut changed_text = None;
            for (_, unit, base) in rows {
                let mut row = base.clone();
                row.read_edits(saved, unit, language, encoding);
                let entry = match self {
                    Self::Save(text, reviewed) => {
                        if *reviewed && !validate_text(unit, text, encoding).is_empty() {
                            return Err(CoreError::InvalidData(
                                "译文存在格式问题，修正后才能标记为已校对。".into(),
                            ));
                        }
                        let mut edit =
                            TranslationEdit::new(unit, language, text.clone(), *reviewed);
                        if row.text() == Some(text) {
                            edit.origin = row.origin();
                        }
                        edit.retranslation_id = saved
                            .find(unit, language)
                            .and_then(|e| e.retranslation_id.clone());
                        Some(edit)
                    }
                    Self::Review(reviewed) => {
                        let Some(text) = row.text() else { continue };
                        if (*reviewed && !row.issues.is_empty())
                            || (row.reviewed() == *reviewed && row.edit.is_some())
                        {
                            continue;
                        }
                        let mut edit = saved.find(unit, language).cloned().unwrap_or_else(|| {
                            TranslationEdit::new(unit, language, text.into(), *reviewed)
                        });
                        edit.reviewed = *reviewed;
                        edit.origin = row.origin();
                        edit.is_generated = false;
                        edit.updated_at = gamel10n_translation::storage::now();
                        Some(edit)
                    }
                    Self::Adopt => {
                        let mut candidate =
                            saved.candidate(unit, language).cloned().ok_or_else(|| {
                                CoreError::InvalidData("当前文本没有已保存的候选译文。".into())
                            })?;
                        candidate.origin = TranslationOrigin::Automatic;
                        candidate.is_generated = false;
                        candidate.retranslation_id = saved
                            .find(unit, language)
                            .and_then(|e| e.retranslation_id.clone());
                        changes.candidates.insert(unit.id.clone(), None);
                        Some(candidate)
                    }
                    Self::Undo | Self::Discard => {
                        changes.candidates.insert(unit.id.clone(), None);
                        if matches!(self, Self::Discard) {
                            continue;
                        }
                        None
                    }
                };
                let new_text = entry
                    .as_ref()
                    .map(|edit| edit.text.as_str())
                    .or(row.model.as_deref());
                if changed_text.is_none() && new_text != row.text() {
                    changed_text = Some(EditedText {
                        id: unit.id.clone(),
                        source: unit.source_text.clone(),
                        text: new_text.map(str::to_owned),
                    });
                }
                changes.entries.insert(unit.id.clone(), entry);
            }
            Ok((
                CommittedEdit {
                    entries: changes.entries.len(),
                    changed_text,
                },
                changes,
            ))
        })
    }
}
impl Application {
    pub(super) async fn edit_rows(
        &self,
        id: &str,
        ids: &[String],
        operation: Edit,
    ) -> Result<usize, CoreError> {
        let guard = Arc::new(self.lock_project(id).await?);
        self.ensure_editable(id).await?;
        if ids.is_empty() {
            return Err(CoreError::InvalidData("文本选区为空。".into()));
        }
        let keys = ids
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .cloned()
            .collect::<Vec<_>>();
        let operation = Arc::new(operation);
        let (committed, summary) = if let Some(result) = self
            .disk_edit(id, guard.clone(), keys.clone(), Arc::clone(&operation))
            .await?
        {
            self.workbenches.lock().await.remove(id);
            result
        } else {
            let (analysis, workbench) = self.workbench(id).await?;
            tokio::task::spawn_blocking(move || {
                let mut wb = workbench.blocking_lock();
                let units = &analysis.extraction().units;
                let mut rows = Vec::with_capacity(keys.len());
                for id in keys {
                    let i = wb.selected_index(units, &id)?;
                    rows.push((i, units[i].clone(), wb.state(i).clone()));
                }
                let committed = operation.commit(
                    &wb.edits,
                    &wb.policy.target_language,
                    wb.fixed_output_encoding,
                    &rows,
                )?;
                for (i, unit, _) in rows {
                    wb.refresh_row(i, &unit)?;
                }
                Ok::<_, CoreError>((committed, wb.summary(units.len())))
            })
            .await??
        };
        let refresh = committed
            .changed_text
            .map_or(LibraryRefresh::Metadata, LibraryRefresh::EditedText);
        if let Err(error) = self
            .refresh_library(id, guard, Some(summary), refresh)
            .await
        {
            self.report_task_warning(
                id,
                &format!("校对记录已保存，项目列表摘要暂未更新：{error}"),
            );
        }
        Ok(committed.entries)
    }
}
