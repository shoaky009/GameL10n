//! Find translations affected by a terminology change under the previously saved policy.

use super::{page_file::RowCursor, *};
use crate::{GameProject, application::load_analysis, project_migrations};
use gamel10n_translation::edits::EditStore;
use std::path::Path;
use tokio::sync::OwnedMutexGuard;

impl Application {
    pub(crate) async fn translated_unit_ids_matching_terms(
        &self,
        project: GameProject,
        terms: &[String],
        guard: Arc<OwnedMutexGuard<()>>,
    ) -> Result<Vec<String>, CoreError> {
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        let id = &project.id;
        if self.live_workbench(id).await {
            let Some(analysis) = self.workbench_analysis(id).await? else {
                return Ok(Vec::new());
            };
            let (analysis, workbench) = self.workbench_for(id, Some(analysis)).await?;
            return Ok(workbench.lock().await.matching_terms(&analysis, terms));
        }
        let cached = self.resident_analysis(id).await;
        let policy = validated_policy(&project.settings);
        if let (Some(analysis), Ok(policy)) = (&cached, &policy)
            && let Some(workbench) = self.cached_workbench(id, analysis, policy).await
        {
            return Ok(workbench.lock().await.matching_terms(analysis, terms));
        }
        let directory = self.store.directory(id)?;
        let legacy = self.data_directory().join(MEMORY_DIR).join(id);
        let terms = terms.to_vec();
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            if let Ok(policy) = &policy
                && let Some(ids) = matching_page_ids(&directory, &legacy, &project, policy, &terms)?
            {
                return Ok(ids);
            }
            // Missing pages will be built after the save. Keep this old-policy snapshot local.
            let analysis = if let Some(analysis) = cached {
                analysis
            } else if let Some(analysis) = load_analysis(&directory, &project)? {
                Arc::new(analysis)
            } else {
                return Ok(Vec::new());
            };
            let state = Workbench::load(directory, legacy, &analysis, policy?, None)?;
            Ok(state.matching_terms(&analysis, &terms))
        })
        .await?
    }
}

fn matching_page_ids(
    dir: &Path,
    legacy: &Path,
    project: &GameProject,
    policy: &TranslationPolicy,
    terms: &[String],
) -> Result<Option<Vec<String>>, CoreError> {
    // The cache is optional. Only errors from the source data or edits should block a save.
    let Ok(Some(mut pages)) = project_migrations::open_existing(dir, legacy, project, policy)
    else {
        return Ok(None);
    };
    let edits = EditStore::open(dir).map_err(storage_error)?;
    edits
        .read(|saved| {
            if pages.directory.summary.translated == 0 && saved.entries.is_empty() {
                return Some(Vec::new());
            }
            let mut affected = Vec::new();
            let mut cursor = RowCursor::default();
            // Context is stored in the row details, outside the search index.
            for i in 0..pages.directory.summary.total {
                let (unit, row) = cursor.take(&mut pages, i).ok()?;
                if (row.text().is_some() || saved.find(&unit, &policy.target_language).is_some())
                    && matches_terms(&unit, terms)
                {
                    affected.push(unit.id);
                }
            }
            Some(affected)
        })
        .map_err(storage_error)
}

impl Workbench {
    fn matching_terms(&self, analysis: &CachedAnalysis, terms: &[String]) -> Vec<String> {
        analysis
            .extraction()
            .units
            .iter()
            .enumerate()
            .filter(|(i, unit)| {
                self.rows.get(i).and_then(RowState::text).is_some() && matches_terms(unit, terms)
            })
            .map(|(_, unit)| unit.id.clone())
            .collect()
    }
}

fn matches_terms(unit: &TranslationUnit, terms: &[String]) -> bool {
    terms
        .iter()
        .any(|term| !term.is_empty() && unit.contains_term(term))
}
