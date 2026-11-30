//! User observations and manifest differences for successive patch repairs.
use std::{collections::BTreeMap, fs, path::Path};

use chrono::{DateTime, Utc};
use gamel10n_engines::{adaptation::visit_repair_reports, review::ADAPTATION_SESSION_PATH};
use serde_json::{Value, json};

use crate::patching::{
    PATCHES_DIR, PatchInstaller, TEST_STATUS_FAILED, TEST_STATUS_PASSED, read_manifest, safe_path,
};

const MAX_PATHS: usize = 12;

fn timestamp(value: &Value) -> Option<DateTime<Utc>> {
    value.as_str()?.parse().ok()
}

struct Report {
    id: String,
    notes: String,
    at: Option<DateTime<Utc>>,
}

pub(crate) fn comparison(
    project: &Path,
    game: &Path,
    game_id: &str,
    patch: &Value,
) -> Option<Value> {
    let id = patch["patchId"].as_str()?;
    let patches = project.join(PATCHES_DIR);
    let current = safe_path(&patches, id).ok()?;
    if current.parent() != Some(&patches) {
        return None;
    }
    let receipt = &patch["installation"];
    let installed = (receipt["patchId"] == id && receipt["status"] == "recorded")
        .then(|| timestamp(&receipt["installedAt"]))
        .flatten();
    let cutoff = timestamp(&patch["reportedAt"]);
    let installer = PatchInstaller::new(project);
    let mut result = patch["comparison"].as_object().cloned().unwrap_or_default();
    let mut earlier_install = result
        .get("earlierInstallationOfSamePatch")
        .and_then(timestamp);
    if let Some(at_report) = installed
        && let Ok(journal) = installer.read_journal(game)
        && let Some(latest) = journal.confirmed_installation()
        && latest.patch_id == id
        && latest.installed_at > at_report
    {
        earlier_install = Some(earlier_install.map_or(at_report, |time| time.min(at_report)));
        result.insert(
            "earlierInstallationOfSamePatch".into(),
            json!(earlier_install),
        );
        result.insert(
            "laterInstallationOfSamePatch".into(),
            json!(latest.installed_at),
        );
    }
    if patch["comparison"].is_object() {
        return Some(Value::Object(result));
    }
    let mut previous = None;
    visit_repair_reports(
        &project.join(ADAPTATION_SESSION_PATH),
        game_id,
        |old, notes| {
            let Some(old_id) = old["patchId"].as_str() else {
                return;
            };
            let receipt = &old["installation"];
            let recorded = receipt["status"] == "recorded" && receipt["patchId"] == old_id;
            let install = recorded
                .then(|| timestamp(&receipt["installedAt"]))
                .flatten();
            if old_id == id {
                if let Some(time) = install
                    && installed.is_some_and(|latest| time < latest)
                {
                    earlier_install =
                        Some(earlier_install.map_or(time, |prior: DateTime<Utc>| prior.min(time)));
                }
            } else if !notes.trim().is_empty()
                && (recorded
                    || receipt["status"] == "journalMatchesPatchFiles"
                    || old["reportedAt"].is_string())
            {
                let at = timestamp(&old["reportedAt"]).or(install);
                if cutoff.zip(at).is_none_or(|(end, at)| at <= end) {
                    previous = Some(Report {
                        id: old_id.into(),
                        notes: notes.chars().take(400).collect(),
                        at,
                    });
                }
            }
        },
    );
    for entry in fs::read_dir(&patches).ok()?.flatten() {
        let path = entry.path();
        if path == current || !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        if let Ok(Some(test)) = installer.runtime_test(&path)
            && matches!(
                test.status.as_str(),
                TEST_STATUS_PASSED | TEST_STATUS_FAILED
            )
            && !cutoff.is_some_and(|end| test.tested_at > end)
            && previous
                .as_ref()
                .and_then(|report| report.at)
                .is_none_or(|at| test.tested_at >= at)
            && let Some(name) = entry.file_name().to_str()
        {
            previous = Some(Report {
                id: name.into(),
                notes: if test.notes.trim().is_empty() {
                    test.status
                } else {
                    test.notes.chars().take(400).collect()
                },
                at: Some(test.tested_at),
            });
        }
    }
    let mut result = Value::Object(result);
    if let Some(time) = earlier_install {
        result["earlierInstallationOfSamePatch"] = json!(time);
    }
    if let Some(report) = previous
        && let Ok(old) = safe_path(&patches, &report.id)
        && old.parent() == Some(&patches)
    {
        result["previousReport"] = json!({"patchId":report.id,"feedback":report.notes});
        if let Some(diff) = file_changes(&old, &current) {
            result["fileChangesSincePreviousReport"] = diff;
        }
    }
    (!result.as_object()?.is_empty()).then_some(result)
}

fn file_changes(previous: &Path, current: &Path) -> Option<Value> {
    let previous = read_manifest(previous).ok()?;
    let current = read_manifest(current).ok()?;
    let mut files = BTreeMap::new();
    for file in &previous.files {
        files.insert(file.relative_path.to_lowercase(), (Some(file), None));
    }
    for file in &current.files {
        files
            .entry(file.relative_path.to_lowercase())
            .or_default()
            .1 = Some(file);
    }
    let (mut added, mut removed, mut modified) = (0, 0, 0);
    let mut paths = Vec::new();
    for (before, after) in files.into_values() {
        let (kind, count, file) = match (before, after) {
            (None, Some(file)) => ("added", &mut added, file),
            (Some(file), None) => ("removed", &mut removed, file),
            (Some(old), Some(file)) if old.sha256 != file.sha256 => {
                ("modified", &mut modified, file)
            }
            _ => continue,
        };
        *count += 1;
        if paths.len() < MAX_PATHS {
            paths.push(json!({"change":kind,"path":file.relative_path}));
        }
    }
    Some(
        json!({"added":added,"removed":removed,"modified":modified,"paths":paths,
        "modeChanged":previous.mode != current.mode,"launchChanged":previous.launch != current.launch}),
    )
}
