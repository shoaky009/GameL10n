//! Resource selections backed by original paths and hashes, with legacy workspace inputs.
use super::*;
use gamel10n_translation::files::FileError;
use std::io;

/// Reported glyphs keyed by the text unit in the tested patch.
#[derive(Clone, Debug, Default)]
pub struct FontGlyphFeedback {
    pub characters: BTreeMap<String, String>,
    pub symptom: GlyphSymptom,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GlyphSymptom {
    #[default]
    Missing,
    Visible,
    Unspecified,
}

impl From<BTreeMap<String, String>> for FontGlyphFeedback {
    fn from(characters: BTreeMap<String, String>) -> Self {
        Self {
            characters,
            symptom: GlyphSymptom::Missing,
        }
    }
}

impl GlyphSymptom {
    fn report_key(self) -> &'static str {
        match self {
            Self::Missing => "missingGlyphs",
            Self::Visible => "visibleGlyphs",
            Self::Unspecified => "selectedGlyphs",
        }
    }
}

impl FontGlyphFeedback {
    pub(super) fn from_report(patch: &Value) -> Result<Self, EngineError> {
        // Preserve the order used by saved repair reports with multiple feedback fields.
        for symptom in [
            GlyphSymptom::Missing,
            GlyphSymptom::Visible,
            GlyphSymptom::Unspecified,
        ] {
            if let Some(value) = patch
                .get(symptom.report_key())
                .filter(|value| value.is_object())
            {
                return Ok(Self {
                    characters: serde_json::from_value(value.clone())?,
                    symptom,
                });
            }
        }
        Ok(Self::default())
    }
}

/// Logical game inputs pinned by the host to extraction snapshots or original backups.
/// Files outside this map still resolve in the game directory unless explicitly excluded.
#[derive(Clone, Debug, Default)]
pub struct AdaptationInputs {
    /// Optional shared storage for an identical fresh extraction. This supplies no proof of validity.
    pub baseline_extraction: std::sync::Weak<crate::protocol::ExtractionResult>,
    /// Project target language used when checking a declared fixed output encoding.
    pub target_language: Option<String>,
    /// Language used for optional font coverage advice before translations exist.
    pub font_probe_language: Option<String>,
    pub files: BTreeMap<String, PathBuf>,
    /// Digests checked by the host when binding these inputs for the current run.
    pub hashes: BTreeMap<String, String>,
    pub excluded: BTreeSet<String>,
    /// Evidence from the latest built patch, distinct from the original files used for repair.
    pub repair_patch: Option<Value>,
    /// Immutable patch text snapshot and whether the map uses the legacy "texts" wrapper.
    pub repair_translations: Option<(PathBuf, bool)>,
    /// Effective translations submitted by the failed patch build.
    pub failed_build_translations: Option<Arc<BTreeMap<String, String>>>,
    /// Diagnostic from the failed build or validation.
    pub failed_build_diagnostic: Option<String>,
    /// Effective replacement files for replaying a reported build,
    /// including unchanged source companions.
    pub repair_files: Option<BTreeMap<String, PathBuf>>,
    pub repair_issue: Option<RepairIssue>,
}

impl AdaptationInputs {
    /// Returns the reported patch if repair analysis needs its effective resource files.
    pub fn repair_patch_for_resource_replay(&self) -> Option<&Value> {
        match self.repair_issue {
            Some(RepairIssue::Font) => self.repair_patch.as_ref(),
            None
            | Some(RepairIssue::Crash | RepairIssue::PatchNotApplied | RepairIssue::Other) => None,
        }
    }

    /// Records typed UI feedback using the repair report's persistent representation.
    pub fn record_font_glyph_feedback(&mut self, feedback: FontGlyphFeedback) {
        if !feedback.characters.is_empty()
            && let Some(patch) = &mut self.repair_patch
        {
            patch[feedback.symptom.report_key()] = json!(feedback.characters);
        }
    }

    pub(super) fn fixed_output_encoding_target(
        &self,
        adapter: &AdapterHandle,
        probe: Option<&crate::protocol::ProbeResult>,
    ) -> Result<Option<&str>, EngineError> {
        let Some(language) = self.target_language.as_deref() else {
            return Ok(None);
        };
        let Some(encoding) = adapter.fixed_output_encoding(probe)? else {
            return Ok(None);
        };
        if encoding.incompatible_with_language(language) {
            return Err(EngineError::Rejected(format!(
                "适配器声明固定输出编码 {}，无法完整表示目标语言 {}。请实现并验证目标语言的脚本编码和运行时支持，保留已有文本身份与 Unicode 译文。",
                encoding.label(),
                language
            )));
        }
        Ok(Some(language))
    }

    fn bound_file(&self, relative: &str) -> Option<&PathBuf> {
        self.files.get(relative).or_else(|| {
            self.files
                .iter()
                .find(|(path, _)| path_key(path) == path_key(relative))
                .map(|(_, file)| file)
        })
    }

    pub(super) fn expected_hash(&self, relative: &str) -> Option<&str> {
        self.hashes
            .get(relative)
            .or_else(|| {
                self.hashes
                    .iter()
                    .find(|(path, _)| path_key(path) == path_key(relative))
                    .map(|(_, hash)| hash)
            })
            .map(String::as_str)
    }

    pub fn excludes(&self, relative: &str) -> bool {
        let relative = relative.replace('\\', "/");
        self.bound_file(&relative).is_none()
            && (self.excluded.contains(&relative)
                || self
                    .excluded
                    .iter()
                    .any(|path| path_key(path) == path_key(&relative)))
    }

    pub fn file(&self, game: &Path, relative: &str) -> Result<PathBuf, EngineError> {
        let current = resource_path(game, relative)?;
        let relative = relative.replace('\\', "/");
        if let Some(path) = self.bound_file(&relative) {
            return Ok(path.clone());
        }
        if self.excludes(&relative) {
            return Err(EngineError::Rejected(format!(
                "文件不属于制作输入：{relative}"
            )));
        }
        Ok(current)
    }

    pub fn inventory(&self, mut inventory: Inventory) -> Result<Inventory, EngineError> {
        if self.files.is_empty() && self.excluded.is_empty() {
            return Ok(inventory);
        }
        let hidden: BTreeSet<_> = self
            .files
            .keys()
            .chain(&self.excluded)
            .map(|path| path_key(path))
            .collect();
        inventory
            .files
            .retain(|file| !hidden.contains(&path_key(&file.path)));
        for (relative, path) in &self.files {
            let metadata = path
                .metadata()
                .map_err(|error| resource_error(relative, "检查制作输入", error))?;
            if !metadata.is_file() {
                return Err(EngineError::Protocol(format!(
                    "制作输入不是普通文件：{relative}"
                )));
            }
            inventory.files.push(crate::discovery::InventoryFile {
                path: relative.clone(),
                length: metadata.len(),
            });
        }
        inventory
            .files
            .sort_by(|left, right| left.path.cmp(&right.path));
        Ok(inventory)
    }
}

fn cancelled(cancellation: &CancellationToken) -> Result<(), EngineError> {
    if cancellation.is_cancelled() {
        return Err(EngineError::Cancelled);
    }
    Ok(())
}

fn path_key(path: &str) -> String {
    path.replace('\\', "/").to_lowercase()
}

fn resource_path(root: &Path, relative: &str) -> Result<PathBuf, EngineError> {
    crate::discovery::resolve_game_relative(root, relative)
        .map_err(|error| EngineError::Protocol(format!("资源路径无效（{relative}）：{error}")))
}

fn resource_error(relative: &str, action: &str, error: io::Error) -> EngineError {
    EngineError::Io(io::Error::new(
        error.kind(),
        format!("{action}资源 {relative} 失败：{error}"),
    ))
}

fn resource_hash(path: &Path, relative: &str) -> Result<String, EngineError> {
    hash_file(path).map_err(|error| match error {
        FileError::Io { source, .. } => resource_error(relative, "读取", source),
        error => EngineError::Protocol(format!("资源哈希校验失败（{relative}）：{error}")),
    })
}

// Only verification copies are made writable; original inputs keep their permissions.
fn make_staged_writable(path: &Path) -> io::Result<()> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let mut permissions = metadata.permissions();
    if !permissions.readonly() {
        return Ok(());
    }
    #[cfg(windows)]
    #[expect(
        clippy::permissions_set_readonly_false,
        reason = "Windows clears the read-only attribute; Unix changes only the owner's write bit."
    )]
    permissions.set_readonly(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(permissions.mode() | 0o200);
    }
    fs::set_permissions(path, permissions)
}

fn approved(state: &Session) -> Result<BTreeMap<String, String>, EngineError> {
    Ok(serde_json::from_value(
        state
            .extra
            .get("resourceHashes")
            .cloned()
            .unwrap_or_else(|| json!({})),
    )?)
}

#[derive(Clone, Debug, Default)]
pub(super) struct ResourceBindings {
    pub root: Option<PathBuf>,
    pub files: BTreeMap<String, PathBuf>,
    pub excluded: BTreeSet<String>,
}

const MAX_STAGE_BATCH_FILES: usize = 256;

pub(super) fn invalidate(state: &mut Session) {
    state.verified_package = None;
    state.verified_fingerprint = None;
    state.verification = None;
    state.coverage_retry = None;
    for key in VERIFICATION_CACHE_KEYS {
        state.extra.remove(key);
    }
}

fn staged_files(
    root: &Path,
    directory: &str,
    cancellation: &CancellationToken,
    files: &mut Vec<String>,
) -> Result<(), EngineError> {
    cancelled(cancellation)?;
    let path = if directory.is_empty() {
        root.to_path_buf()
    } else {
        resource_path(root, directory)?
    };
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(resource_error(directory, "扫描暂存", error)),
    };
    for entry in entries {
        cancelled(cancellation)?;
        let entry = entry.map_err(|error| resource_error(directory, "扫描暂存", error))?;
        let name = entry.file_name();
        let name = name
            .to_str()
            .ok_or_else(|| EngineError::Protocol("暂存资源文件名不是有效 UTF-8。".into()))?;
        let relative = if directory.is_empty() {
            name.to_string()
        } else {
            format!("{directory}/{name}")
        };
        let path = resource_path(root, &relative)?;
        let metadata = match fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(resource_error(&relative, "检查暂存", error)),
        };
        if metadata.is_dir() {
            staged_files(root, &relative, cancellation, files)?;
        } else if metadata.is_file() {
            files.push(relative);
        } else {
            return Err(EngineError::Protocol(format!(
                "暂存资源不是普通文件：{relative}"
            )));
        }
    }
    Ok(())
}

fn remove_unapproved(
    root: &Path,
    hashes: &BTreeMap<String, String>,
    cancellation: &CancellationToken,
) -> Result<Vec<String>, EngineError> {
    let selected: BTreeSet<_> = hashes.keys().map(|path| path_key(path)).collect();
    let mut files = Vec::new();
    staged_files(root, "", cancellation, &mut files)?;
    let mut removed = Vec::new();
    for relative in files {
        cancelled(cancellation)?;
        if selected.contains(&path_key(&relative)) {
            continue;
        }
        let path = resource_path(root, &relative)?;
        make_staged_writable(&path)
            .map_err(|error| resource_error(&relative, "准备删除暂存", error))?;
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(resource_error(&relative, "删除暂存", error)),
        }
        removed.push(relative);
    }
    Ok(removed)
}

#[derive(Default, Serialize)]
pub(super) struct ResourceChanges {
    pub removed: Vec<String>,
    pub rebound: Vec<String>,
}

impl ResourceChanges {
    pub fn is_empty(&self) -> bool {
        self.removed.is_empty() && self.rebound.is_empty()
    }
}

/// Reconciles selected copies with host-bound inputs, preserving source and work files.
pub(super) fn reconcile(
    request: &AdaptationRequest<'_>,
    workspace: &Path,
    state: &mut Session,
    cancellation: &CancellationToken,
    progress: ProgressCallback<'_>,
) -> Result<ResourceChanges, EngineError> {
    cancelled(cancellation)?;
    let previous = approved(state)?;
    let root = resource_path(workspace, "resources")?;
    fs::create_dir_all(&root)?;
    let mut next = previous.clone();
    let mut removed = BTreeMap::new();
    let mut rebound = Vec::new();
    let referenced = state.resources_referenced;
    for relative in previous.keys() {
        cancelled(cancellation)?;
        resource_path(&root, relative)?;
        if request.inputs.excludes(relative) {
            next.remove(relative);
            removed.insert(path_key(relative), relative.replace('\\', "/"));
            continue;
        }
        let input = request.inputs.file(&request.game_directory, relative)?;
        match fs::metadata(input) {
            Ok(metadata) if metadata.is_file() => {
                if request
                    .inputs
                    .expected_hash(relative)
                    .is_some_and(|hash| !previous[relative].eq_ignore_ascii_case(hash))
                    || (!referenced && !resource_path(&root, relative)?.is_file())
                {
                    rebound.push(relative.clone());
                }
            }
            Ok(_) => {
                return Err(EngineError::Protocol(format!(
                    "已暂存的游戏资源不是普通文件：{relative}"
                )));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if request.inputs.bound_file(relative).is_some() {
                    return Err(resource_error(relative, "读取已绑定制作输入", error));
                }
                next.remove(relative);
                removed.insert(path_key(relative), relative.replace('\\', "/"));
            }
            Err(error) => return Err(resource_error(relative, "检查游戏", error)),
        }
    }
    for relative in remove_unapproved(&root, &next, cancellation)? {
        removed.entry(path_key(&relative)).or_insert(relative);
    }
    cancelled(cancellation)?;
    // Commit selection changes and rebind copies together; failed copies remain detectable on retry.
    let mut updated = Session::default();
    updated.extra.insert("resourceHashes".into(), json!(next));
    for files in rebound.chunks(MAX_STAGE_BATCH_FILES) {
        stage(
            request,
            workspace,
            &mut updated,
            files,
            false,
            cancellation,
            progress,
        )?;
    }
    if next != previous || !removed.is_empty() || !rebound.is_empty() {
        state.extra.insert(
            "resourceHashes".into(),
            updated
                .extra
                .remove("resourceHashes")
                .unwrap_or_else(|| json!({})),
        );
        invalidate(state);
    }
    bind_paths(request, state)?;
    Ok(ResourceChanges {
        removed: removed.into_values().collect(),
        rebound,
    })
}

/// Records selected original paths and digests; replacement removes unselected legacy copies.
pub(super) fn stage(
    request: &AdaptationRequest<'_>,
    workspace: &Path,
    state: &mut Session,
    files: &[String],
    replace: bool,
    cancellation: &CancellationToken,
    progress: ProgressCallback<'_>,
) -> Result<Value, EngineError> {
    cancelled(cancellation)?;
    if files.len() > MAX_STAGE_BATCH_FILES || (files.is_empty() && !replace) {
        return Err(EngineError::Protocol(format!(
            "每次选择 1 到 {MAX_STAGE_BATCH_FILES} 个资源文件；replace=true 可用空列表清空。"
        )));
    }
    let previous = approved(state)?;
    let root = resource_path(workspace, "resources")?;
    fs::create_dir_all(&root)?;
    for relative in previous.keys() {
        resource_path(&request.game_directory, relative)?;
        resource_path(&root, relative)?;
    }
    let files: Vec<_> = files.iter().map(|path| path.replace('\\', "/")).collect();
    let unique: BTreeSet<_> = files.iter().map(|path| path_key(path)).collect();
    if unique.len() != files.len() {
        return Err(EngineError::Protocol("暂存资源路径不能重复。".into()));
    }
    let mut next = if replace {
        BTreeMap::new()
    } else {
        previous.clone()
    };
    let mut changed = false;
    for relative in &files {
        cancelled(cancellation)?;
        let input = request.inputs.file(&request.game_directory, relative)?;
        let output = resource_path(&root, relative)?;
        let metadata =
            fs::metadata(&input).map_err(|error| resource_error(relative, "检查游戏", error))?;
        if !metadata.is_file() {
            return Err(EngineError::Protocol(format!(
                "所选的游戏资源不是普通文件：{relative}"
            )));
        }
        EngineService::report(
            progress,
            "暂存验证资源",
            format!("正在校验资源：{relative}（{} 字节）", metadata.len()),
        );
        let digest = resource_hash(&input, relative)?;
        if request
            .inputs
            .expected_hash(relative)
            .is_some_and(|expected| !digest.eq_ignore_ascii_case(expected))
        {
            return Err(EngineError::Rejected(format!(
                "已绑定的制作输入发生变化：{relative}；已有文本基线保留。"
            )));
        }
        // Explicit selection resets a legacy staged input to its original reference.
        if output.is_file() {
            make_staged_writable(&output)
                .map_err(|error| resource_error(relative, "准备删除暂存", error))?;
            fs::remove_file(&output)
                .map_err(|error| resource_error(relative, "删除暂存", error))?;
            changed = true;
        }
        next.retain(|path, _| path_key(path) != path_key(relative));
        next.insert(relative.clone(), digest);
    }
    let mut removed = BTreeMap::new();
    if replace {
        for relative in previous
            .keys()
            .filter(|path| !unique.contains(&path_key(path)))
        {
            removed.insert(path_key(relative), relative.replace('\\', "/"));
        }
        for relative in remove_unapproved(&root, &next, cancellation)? {
            removed.entry(path_key(&relative)).or_insert(relative);
        }
    }
    cancelled(cancellation)?;
    changed |= next != previous || !removed.is_empty();
    state.extra.insert("resourceHashes".into(), json!(next));
    bind_paths(request, state)?;
    if changed {
        invalidate(state);
    }
    Ok(
        json!({"staged":files,"directory":"resources","inputAccess":"resource_paths[relative]","removed":removed.into_values().collect::<Vec<_>>(),"replace":replace,"changed":changed}),
    )
}

/// Refresh absolute input bindings from host-owned original resolution.
fn bind_paths(request: &AdaptationRequest<'_>, state: &mut Session) -> Result<(), EngineError> {
    let paths = approved(state)?
        .keys()
        .map(|relative| {
            Ok((
                relative.clone(),
                request.inputs.file(&request.game_directory, relative)?,
            ))
        })
        .collect::<Result<BTreeMap<_, _>, EngineError>>()?;
    state.bindings = ResourceBindings {
        root: Some(request.game_directory.clone()),
        files: paths,
        excluded: request.inputs.excluded.clone(),
    };
    state.resources_referenced = true;
    Ok(())
}

pub(super) fn file(
    workspace: &Path,
    state: &Session,
    relative: &str,
) -> Result<PathBuf, EngineError> {
    let staged = resource_path(workspace, relative)?;
    if staged.is_file() {
        return Ok(staged);
    }
    let Some(relative) = relative.strip_prefix("resources/") else {
        return Ok(staged);
    };
    Ok(state
        .bindings
        .files
        .iter()
        .find(|(path, _)| path_key(path) == path_key(relative))
        .map(|(_, path)| path.clone())
        .unwrap_or(staged))
}

pub(super) fn approved_paths(
    workspace: &Path,
    state: &Session,
) -> Result<BTreeMap<String, PathBuf>, EngineError> {
    let mut files = BTreeMap::new();
    let root = resource_path(workspace, "resources")?;
    fs::create_dir_all(&root)?;
    for relative in approved(state)?.keys() {
        let staged = resource_path(&root, relative)?;
        let path = if staged.is_file() {
            staged
        } else {
            state
                .bindings
                .files
                .get(relative)
                .cloned()
                .unwrap_or(staged)
        };
        files.insert(relative.clone(), path);
    }
    Ok(files)
}

pub(super) fn inputs(workspace: &Path, state: &Session) -> Result<AdaptationInputs, EngineError> {
    let mut files = approved_paths(workspace, state)?;
    let selected: BTreeSet<_> = files.keys().map(|path| path_key(path)).collect();
    // Explicitly produced or legacy workspace samples remain available to discovery.
    for item in Inventory::scan(&workspace.join("resources"))?.files {
        if selected.contains(&path_key(&item.path)) {
            continue;
        }
        files.insert(
            item.path.clone(),
            resource_path(&workspace.join("resources"), &item.path)?,
        );
    }
    Ok(AdaptationInputs {
        files,
        ..Default::default()
    })
}

pub(super) fn source(
    workspace: &Path,
    state: &Session,
    directory: &str,
    selected: &[String],
    token: &CancellationToken,
) -> Result<crate::ReadOnlySource, EngineError> {
    if directory != "resources" && !directory.starts_with("resources/") {
        let root = resolve_relative(workspace, directory)?;
        return crate::ReadOnlySource::open(
            &root,
            &selected
                .iter()
                .map(|relative| Ok((relative.clone(), resolve_relative(&root, relative)?)))
                .collect::<Result<_, EngineError>>()?,
            token,
        );
    }
    let prefix = directory.strip_prefix("resources/").unwrap_or("");
    let inputs = inputs(workspace, state)?;
    let mut paths = BTreeMap::new();
    for relative in selected {
        let logical = if prefix.is_empty() {
            relative.clone()
        } else {
            format!("{prefix}/{relative}")
        };
        paths.insert(
            relative.clone(),
            inputs.file(&workspace.join("resources"), &logical)?,
        );
    }
    let root = state
        .bindings
        .root
        .clone()
        .unwrap_or_else(|| workspace.join("resources"));
    let root = if prefix.is_empty() {
        root
    } else {
        resolve_relative(&root, prefix)?
    };
    let excluded = state
        .bindings
        .excluded
        .iter()
        .filter_map(|path| {
            if prefix.is_empty() {
                Some(path.clone())
            } else {
                path.strip_prefix(&format!("{prefix}/")).map(str::to_owned)
            }
        })
        .collect();
    crate::ReadOnlySource::open_excluding(&root, &paths, &excluded, token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reported_glyph_feedback_retains_the_saved_report_contract() {
        for (symptom, key) in [
            (GlyphSymptom::Missing, "missingGlyphs"),
            (GlyphSymptom::Visible, "visibleGlyphs"),
            (GlyphSymptom::Unspecified, "selectedGlyphs"),
        ] {
            let characters = BTreeMap::from([("line:1".to_owned(), "字".to_owned())]);
            let mut inputs = AdaptationInputs {
                repair_issue: Some(RepairIssue::Font),
                repair_patch: Some(json!({"patchId": "trial"})),
                ..Default::default()
            };
            inputs.record_font_glyph_feedback(FontGlyphFeedback {
                characters: characters.clone(),
                symptom,
            });
            let report = inputs.repair_patch_for_resource_replay().unwrap();
            assert_eq!(report["patchId"], "trial");
            assert_eq!(report[key], json!(characters));

            let recovered = FontGlyphFeedback::from_report(report).unwrap();
            assert_eq!(recovered.symptom, symptom);
            assert_eq!(recovered.characters, characters);
            inputs.repair_issue = Some(RepairIssue::Crash);
            assert!(inputs.repair_patch_for_resource_replay().is_none());
        }
    }

    fn fixture(root: &Path) -> (AdaptationRequest<'static>, PathBuf, Session) {
        let game = root.join("game");
        let workspace = root.join("project/adaptation/current");
        for directory in [
            &game,
            &workspace.join("resources"),
            &workspace.join("src"),
            &workspace.join("work"),
        ] {
            fs::create_dir_all(directory).expect("fixture directory");
        }
        let request = AdaptationRequest {
            game_id: "fixture".into(),
            game_directory: game,
            inputs: AdaptationInputs::default(),
            project_directory: root.join("project"),
            package_directory: root.join("extensions"),
            package_directories: vec![],
            reference_package_directories: vec![],
            indexed_packages: Default::default(),
            user_instruction: String::new(),
            objective: "Repair".into(),
            improve_existing: true,
            require_model_analysis: false,
            resume_session: false,
            reuse_failures: vec![],
            builtin_probes: vec![],
            discovery_inventory: None,
            limits: AdaptationLimits::default(),
            baseline_units: &[],
        };
        let mut state = Session::from(SessionRecord {
            verified_package: Some(json!({"id":"fixture"})),
            verified_fingerprint: Some("previous".into()),
            verification: Some(VerificationResult::default()),
            ..Default::default()
        });
        for key in [
            "verificationCache",
            "trialVerificationCache",
            "discoveryVerificationCache",
        ] {
            state.extra.insert(key.into(), json!({"passed":true}));
        }
        (request, workspace, state)
    }

    #[test]
    fn pruning_restored_resources_removes_orphans_and_preserves_other_work() {
        let root = tempfile::tempdir().expect("fixture");
        let (request, workspace, mut state) = fixture(root.path());
        fs::create_dir_all(request.game_directory.join("nested")).expect("game directory");
        fs::create_dir_all(workspace.join("resources/nested")).expect("resource directory");
        fs::write(request.game_directory.join("nested/keep.bin"), b"original").expect("game");
        fs::write(
            workspace.join("resources/nested/KEEP.bin"),
            b"retained copy",
        )
        .expect("resource");
        fs::write(workspace.join("resources/old.bin"), b"old patch").expect("stale resource");
        fs::write(workspace.join("resources/orphan.bin"), b"interrupted copy").expect("orphan");
        fs::write(workspace.join("src/adapter.py"), b"source").expect("source");
        fs::write(workspace.join("work/notes.txt"), b"notes").expect("notes");
        state.extra.insert(
            "resourceHashes".into(),
            json!({"nested\\keep.bin":"retained", "old.bin":"missing"}),
        );
        let removed = reconcile(
            &request,
            &workspace,
            &mut state,
            &CancellationToken::new(),
            None,
        )
        .expect("prune");
        assert_eq!(removed.removed, ["old.bin", "orphan.bin"]);
        assert!(workspace.join("resources/nested/KEEP.bin").is_file());
        assert!(!workspace.join("resources/old.bin").exists());
        assert!(!workspace.join("resources/orphan.bin").exists());
        assert_eq!(
            state.extra["resourceHashes"],
            json!({"nested\\keep.bin":"retained"})
        );
        let selected = inputs(&workspace, &state).expect("reconciled inputs");
        assert_eq!(selected.files.len(), 1);
        assert_eq!(
            fs::read(
                selected
                    .file(&request.game_directory, "nested/keep.bin")
                    .unwrap()
            )
            .unwrap(),
            b"retained copy"
        );
        assert_eq!(
            fs::read(workspace.join("src/adapter.py")).expect("source"),
            b"source"
        );
        assert_eq!(
            fs::read(workspace.join("work/notes.txt")).expect("notes"),
            b"notes"
        );
        assert!(
            state.verified_package.is_none()
                && state.verified_fingerprint.is_none()
                && state.verification.is_none()
        );
        assert!(!state.extra.contains_key("trialVerificationCache"));
        assert!(
            reconcile(
                &request,
                &workspace,
                &mut state,
                &CancellationToken::new(),
                None
            )
            .expect("repeat")
            .is_empty()
        );
    }

    #[tokio::test]
    async fn legacy_staged_copies_and_referenced_inputs_rebind_on_resume() {
        for reference_paths in [
            None,
            Some(json!({})),
            Some(json!({"text.bin":"/old/backup"})),
        ] {
            let root = tempfile::tempdir().unwrap();
            let (mut request, workspace, _) = fixture(root.path());
            let path = workspace.join("session.json");
            let original = root.path().join("current-backup.bin");
            fs::write(&original, b"original").unwrap();
            request
                .inputs
                .files
                .insert("text.bin".into(), original.clone());
            let mut legacy = json!({
                "resourceHashes": {"text.bin": hash_file(&original).unwrap()},
                "resourceRoot": "/old/game",
                "resourceExclusions": ["old.bin"],
                "pendingCalls": [{"id":"call", "name":"write_file", "arguments":"{}"}],
                "runningToolId": "call",
                "domainRule": "kept"
            });
            let referenced = reference_paths.is_some();
            if let Some(paths) = reference_paths {
                legacy["resourcePaths"] = paths;
            }
            write_json(&path, &legacy).unwrap();
            let mut session = load_session(&path).unwrap();
            assert!(session.bindings.files.is_empty());
            let token = CancellationToken::new();
            let changes = reconcile(&request, &workspace, &mut session, &token, None).unwrap();
            assert_eq!(changes.rebound.is_empty(), referenced);
            assert_eq!(
                file(&workspace, &session, "resources/text.bin").unwrap(),
                original
            );
            session_store::save(&path, &mut session).await.unwrap();
            let saved: Value = read_json(&path).unwrap();
            for key in ["resourceRoot", "resourcePaths", "resourceExclusions"] {
                assert!(saved.get(key).is_none());
            }
            assert_eq!(saved["resourcesReferenced"], true);
            assert_eq!(saved["runningToolId"], "call");
            assert_eq!(saved["pendingCalls"][0]["id"], "call");
            assert_eq!(saved["domainRule"], "kept");
            let mut resumed = load_session(&path).unwrap();
            assert!(
                reconcile(&request, &workspace, &mut resumed, &token, None)
                    .unwrap()
                    .is_empty()
            );
        }
    }

    #[test]
    fn replacing_selected_references_removes_old_records_without_copying() {
        let root = tempfile::tempdir().expect("fixture");
        let (request, workspace, mut state) = fixture(root.path());
        for name in ["keep.bin", "extra.bin"] {
            fs::write(request.game_directory.join(name), name).expect("game");
        }
        let token = CancellationToken::new();
        stage(
            &request,
            &workspace,
            &mut state,
            &["keep.bin".into(), "extra.bin".into()],
            false,
            &token,
            None,
        )
        .expect("initial stage");
        let result = stage(
            &request,
            &workspace,
            &mut state,
            &["keep.bin".into()],
            true,
            &token,
            None,
        )
        .expect("replace");
        assert_eq!(result["removed"], json!(["extra.bin"]));
        assert_eq!(
            state.extra["resourceHashes"]
                .as_object()
                .expect("hashes")
                .len(),
            1
        );
        assert!(!workspace.join("resources/extra.bin").exists());
        assert_eq!(
            fs::read(file(&workspace, &state, "resources/keep.bin").unwrap())
                .expect("selected original"),
            b"keep.bin"
        );
        assert!(request.game_directory.join("extra.bin").is_file());
        assert!(!workspace.join("resources/keep.bin").exists());
    }

    #[test]
    fn read_only_sources_and_old_copies_can_be_rebound_and_removed() {
        let root = tempfile::tempdir().expect("fixture");
        let (mut request, workspace, mut state) = fixture(root.path());
        let original = request.game_directory.join("script.bin");
        let revised = root.path().join("bound-script.bin");
        fs::write(&original, b"original").expect("source");
        fs::write(&revised, b"revised").expect("source");
        let permissions = fs::metadata(&original)
            .expect("source permissions")
            .permissions();
        let mut read_only = permissions.clone();
        read_only.set_readonly(true);
        for path in [&original, &revised] {
            fs::set_permissions(path, read_only.clone()).expect("read-only source");
        }
        let token = CancellationToken::new();
        stage(
            &request,
            &workspace,
            &mut state,
            &["script.bin".into()],
            false,
            &token,
            None,
        )
        .expect("stage read-only source");
        let staged = workspace.join("resources/script.bin");
        assert!(!staged.exists());
        assert_eq!(
            file(&workspace, &state, "resources/script.bin").unwrap(),
            original
        );
        fs::write(&staged, b"legacy copy").expect("legacy copy");
        fs::set_permissions(&staged, read_only.clone()).expect("old read-only copy");
        request
            .inputs
            .files
            .insert("script.bin".into(), revised.clone());
        request.inputs.hashes.insert(
            "script.bin".into(),
            resource_hash(&revised, "script.bin").expect("hash"),
        );
        let changes =
            reconcile(&request, &workspace, &mut state, &token, None).expect("rebind copy");
        assert_eq!(changes.rebound, ["script.bin"]);
        assert!(!staged.exists());
        assert_eq!(
            file(&workspace, &state, "resources/script.bin").unwrap(),
            revised
        );
        stage(&request, &workspace, &mut state, &[], true, &token, None).expect("remove old copy");
        assert!(!staged.exists());
        for path in [&original, &revised] {
            assert!(
                fs::metadata(path)
                    .expect("source permissions")
                    .permissions()
                    .readonly()
            );
            fs::set_permissions(path, permissions.clone()).expect("fixture cleanup");
        }
    }

    #[test]
    fn failed_or_cancelled_stage_does_not_commit_state() {
        let root = tempfile::tempdir().expect("fixture");
        let (request, workspace, mut state) = fixture(root.path());
        fs::write(request.game_directory.join("new.bin"), b"new").expect("game");
        let before = serde_json::to_value(&state.record).expect("snapshot");
        let error = stage(
            &request,
            &workspace,
            &mut state,
            &["new.bin".into(), "missing.bin".into()],
            true,
            &CancellationToken::new(),
            None,
        )
        .expect_err("missing input");
        assert!(error.to_string().contains("missing.bin"));
        assert_eq!(serde_json::to_value(&state.record).expect("state"), before);
        let token = CancellationToken::new();
        token.cancel();
        assert!(matches!(
            stage(
                &request,
                &workspace,
                &mut state,
                &["new.bin".into()],
                true,
                &token,
                None
            ),
            Err(EngineError::Cancelled)
        ));
        assert_eq!(serde_json::to_value(&state.record).expect("state"), before);
        assert_eq!(
            reconcile(
                &request,
                &workspace,
                &mut state,
                &CancellationToken::new(),
                None
            )
            .expect("clean residual copy")
            .removed,
            Vec::<String>::new()
        );
        assert!(!workspace.join("resources/new.bin").exists());
    }
}
