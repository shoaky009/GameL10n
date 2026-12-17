use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use gamel10n_translation::files::{
    FileError, hash_text, persist_temp, read_json, stage_json_compact, write_json,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::{
    CoreError,
    application::{NATIVE_EXTRACTION_FILE, ResidentAnalysis},
    settings::project_settings_keys::{INDEXED_API_SETTINGS, RECOGNITION_GOAL},
    task_op,
};

pub const ENV_DATA_DIR: &str = "GAMEL10N_DATA";
pub const ENV_LOCAL_APP_DATA: &str = "LOCALAPPDATA";
pub const APP_DATA_DIR_NAME: &str = "GameL10n";
pub const LOCATION_FILENAME: &str = "location.json";
pub const APP_LOCK_FILENAME: &str = ".app.lock";

pub(crate) const GAMES_DIR: &str = "games";
pub(crate) const GAME_METADATA_FILENAME: &str = "game.json";
pub(crate) const SHORT_ID_LEN: usize = 24;

const PROJECT_SCHEMA_VERSION: u32 = 2;
const PROJECT_INDEX_SCHEMA_VERSION: u32 = 1;
const INDEX_FILE: &str = "games/index.json";
const INDEX_PENDING_FILE: &str = "games/index-pending.json";
const WIN32_ERROR_SHARING_VIOLATION: i32 = 32;
const WIN32_ERROR_LOCK_VIOLATION: i32 = 33;
#[cfg(windows)]
const WIN32_FILE_SHARE_READ: u32 = 1;

/// Retained extraction whose candidate adapter still needs coverage confirmation.
pub fn extraction_coverage_pending(extra: &BTreeMap<String, Value>) -> bool {
    extra
        .get("analysis")
        .is_some_and(|analysis| analysis["coveragePending"].as_bool() == Some(true))
}

/// Full project metadata; unrecognized fields are retained when saving.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GameProject {
    pub schema_version: u32,
    pub id: String,
    pub game_directory: PathBuf,
    pub name: String,
    #[serde(default)]
    pub settings: Value,
    #[serde(default)]
    pub is_removed: bool,
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl GameProject {
    pub fn next_recognition_goal(&self) -> Option<&str> {
        if self
            .extra
            .get("taskSummary")
            .is_some_and(recognition_completed)
        {
            return Some(task_op::REPAIR);
        }
        self.settings[RECOGNITION_GOAL].as_str()
    }

    pub(crate) fn mark_updated(&mut self) {
        self.extra.insert(
            "updatedAt".into(),
            Value::String(chrono::Utc::now().to_rfc3339()),
        );
    }
}

pub(crate) fn recognition_completed(summary: &Value) -> bool {
    summary["succeeded"].as_bool() == Some(true)
        && match summary["operation"].as_str() {
            Some(task_op::RECOGNIZE) => true,
            Some(task_op::ADAPT) => matches!(
                summary["adaptationStatus"].as_str(),
                Some("Activated" | "Reused")
            ),
            _ => false,
        }
}

/// Lightweight project list data. Extraction payloads are consulted only for interrupted commits.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSummary {
    pub id: String,
    pub game_directory: PathBuf,
    pub name: String,
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl ProjectSummary {
    pub(crate) fn updated_at(&self) -> Option<chrono::DateTime<chrono::FixedOffset>> {
        self.extra
            .get("updatedAt")
            .and_then(Value::as_str)
            .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
    }

    pub fn extracted_unit_count(&self) -> Option<u64> {
        self.extra
            .get("analysis")
            .and_then(|analysis| analysis.get("unitCount"))
            .and_then(Value::as_u64)
    }
}

impl From<&GameProject> for ProjectSummary {
    fn from(project: &GameProject) -> Self {
        let mut extra = project.extra.clone();
        for key in INDEXED_API_SETTINGS {
            if let Some(value) = project.settings.get(key) {
                extra.insert(key.into(), value.clone());
            }
        }
        Self {
            id: project.id.clone(),
            game_directory: project.game_directory.clone(),
            name: project.name.clone(),
            extra,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProjectIndex {
    schema_version: u32,
    projects: Vec<ProjectSummary>,
    #[serde(default, flatten)]
    extra: BTreeMap<String, Value>,
}

impl ProjectIndex {
    fn update(&mut self, project: &GameProject) {
        self.projects.retain(|entry| entry.id != project.id);
        if !project.is_removed {
            self.projects.push(ProjectSummary::from(project));
        }
    }
}

/// Only present in game.json between preparing an extraction and saving its summary.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct PendingExtraction {
    commit_id: Uuid,
    next_extra: BTreeMap<String, Value>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProjectFile {
    pending_extraction: Option<PendingExtraction>,
    #[serde(flatten)]
    project: GameProject,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExtractionFile<'a> {
    extraction_commit_id: Uuid,
    #[serde(flatten)]
    analysis: &'a ResidentAnalysis,
}

fn read_project(path: &Path, repair: bool) -> Result<GameProject, FileError> {
    let ProjectFile {
        mut project,
        pending_extraction,
    } = read_json(path)?;
    if let Some(pending) = pending_extraction {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct ExtractionHeader {
            extraction_commit_id: Option<Uuid>,
        }
        let native = path.with_file_name(NATIVE_EXTRACTION_FILE);
        let committed = match read_json::<ExtractionHeader>(&native) {
            Ok(header) => header.extraction_commit_id,
            Err(FileError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
                None
            }
            Err(error) => return Err(error),
        };
        if committed == Some(pending.commit_id) {
            project.extra = pending.next_extra;
        }
        if repair {
            write_json(path, &project)?;
        }
    }
    Ok(project)
}

pub(crate) struct ProjectStore {
    root: PathBuf,
    index: Mutex<ProjectIndex>,
    write_lease: Mutex<Option<fs::File>>,
}

impl ProjectStore {
    pub async fn open(root: PathBuf) -> Result<Self, CoreError> {
        let root = std::path::absolute(root)?;
        let index_root = root.clone();
        let index = tokio::task::spawn_blocking(move || load_index(&index_root, false)).await??;
        Ok(Self {
            root,
            index: Mutex::new(index),
            write_lease: Mutex::new(None),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub async fn reload(&self) -> Result<(), CoreError> {
        let root = self.root.clone();
        *self.index.lock().await =
            tokio::task::spawn_blocking(move || load_index(&root, false)).await??;
        Ok(())
    }

    pub async fn ensure_writable(&self) -> Result<(), CoreError> {
        let mut lease = self.write_lease.lock().await;
        if lease.is_some() {
            return Ok(());
        }
        let root = self.root.clone();
        let (file, index) =
            tokio::task::spawn_blocking(move || -> Result<(fs::File, ProjectIndex), CoreError> {
                fs::create_dir_all(&root)?;
                let mut options = fs::OpenOptions::new();
                options.read(true).write(true).create(true).truncate(false);
                #[cfg(windows)]
                {
                    use std::os::windows::fs::OpenOptionsExt;
                    options.share_mode(WIN32_FILE_SHARE_READ); // FILE_SHARE_READ: compatible with the existing app's writer exclusion.
                }
                let file = options.open(root.join(APP_LOCK_FILENAME)).map_err(|error| {
                    if matches!(
                        error.raw_os_error(),
                        Some(WIN32_ERROR_SHARING_VIOLATION | WIN32_ERROR_LOCK_VIOLATION)
                    ) {
                        CoreError::InvalidData(
                            "数据目录正被其他程序写入，请先关闭另一个程序。".into(),
                        )
                    } else {
                        CoreError::Io(error)
                    }
                })?;
                file.try_lock().map_err(|error| {
                    CoreError::InvalidData(format!("无法取得数据目录写入锁：{error}"))
                })?;
                let index = load_index(&root, true)?;
                if root.join(INDEX_PENDING_FILE).exists() {
                    persist_index(&root, &index, &pending_index_ids(&root)?)?;
                }
                Ok((file, index))
            })
            .await??;
        // A read-only host may have observed an older index before the previous writer exited.
        *self.index.lock().await = index;
        *lease = Some(file);
        Ok(())
    }

    pub fn directory(&self, id: &str) -> Result<PathBuf, CoreError> {
        validate_id(id)?;
        Ok(self.root.join(GAMES_DIR).join(id))
    }

    pub async fn list(&self, query: &str) -> Vec<ProjectSummary> {
        let query = query.to_lowercase();
        self.index
            .lock()
            .await
            .projects
            .iter()
            .filter(|project| {
                query.is_empty()
                    || project.name.to_lowercase().contains(&query)
                    || project
                        .game_directory
                        .to_string_lossy()
                        .to_lowercase()
                        .contains(&query)
            })
            .cloned()
            .collect()
    }

    pub(crate) async fn pending_adapter_retirements(&self) -> Vec<String> {
        self.index
            .lock()
            .await
            .projects
            .iter()
            .filter(|p| {
                p.extra.contains_key("adapterRetirements") || p.extra.contains_key("adapterRepair")
            })
            .map(|p| p.id.clone())
            .collect()
    }

    pub async fn save(&self, project: &GameProject) -> Result<(), CoreError> {
        validate_project(project, &project.id)?;
        self.ensure_writable().await?;
        let mut index = self.index.lock().await;
        self.save_locked(project, &mut index).await
    }

    /// The caller holds the project lock until the new summary and index are saved.
    pub(crate) async fn write_extraction(
        &self,
        previous: GameProject,
        project: &GameProject,
        stored: ResidentAnalysis,
    ) -> Result<ResidentAnalysis, CoreError> {
        self.ensure_writable().await?;
        let directory = self.directory(&project.id)?;
        let root = self.root.clone();
        let metadata = directory.join(GAME_METADATA_FILENAME);
        let native = directory.join(NATIVE_EXTRACTION_FILE);
        let commit_id = Uuid::new_v4();
        let pending = PendingExtraction {
            commit_id,
            next_extra: project.extra.clone(),
        };
        let (stored, staged, native) =
            tokio::task::spawn_blocking(move || -> Result<_, CoreError> {
                let staged = stage_json_compact(
                    &native,
                    &ExtractionFile {
                        extraction_commit_id: commit_id,
                        analysis: &stored,
                    },
                )?;
                Ok((stored, staged, native))
            })
            .await??;
        let mut index = self.index.lock().await;
        tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
            mark_index_pending(&root, &previous.id)?;
            write_json(
                &metadata,
                &ProjectFile {
                    project: previous,
                    pending_extraction: Some(pending),
                },
            )?;
            persist_temp(staged, &native)?;
            Ok(())
        })
        .await??;
        // The payload has committed even if saving game.json or the index now fails.
        index.update(project);
        Ok(stored)
    }

    async fn save_locked(
        &self,
        project: &GameProject,
        index: &mut ProjectIndex,
    ) -> Result<(), CoreError> {
        let path = self.directory(&project.id)?.join(GAME_METADATA_FILENAME);
        let root = self.root.clone();
        let saved = project.clone();
        tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
            mark_index_pending(&root, &saved.id)?;
            write_json(&path, &saved)?;
            Ok(())
        })
        .await??;
        // game.json is authoritative, including when the derived index cannot be replaced.
        index.update(project);
        let root = self.root.clone();
        let committed = index.clone();
        let committed_ids = vec![project.id.clone()];
        tokio::task::spawn_blocking(move || persist_index(&root, &committed, &committed_ids))
            .await?
    }

    pub async fn remove(&self, id: &str, delete_data: bool) -> Result<(), CoreError> {
        self.ensure_writable().await?;
        let directory = self.directory(id)?;
        let index = self.index.lock().await;
        if delete_data {
            if index.projects.iter().any(|project| {
                project.id == id && paths_overlap(&directory, &project.game_directory)
            }) {
                return Err(CoreError::InvalidData(
                    "项目目录与游戏目录重叠，不能删除；可仅移除记录。".into(),
                ));
            }
            crate::application::resolve_relative(&self.root, &format!("{GAMES_DIR}/{id}"))?;
        }
        let root = self.root.clone();
        let pending_id = id.to_owned();
        let metadata_path = directory.join(GAME_METADATA_FILENAME);
        tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
            if delete_data {
                mark_index_pending(&root, &pending_id)?;
            } else if let Ok(Value::Object(mut metadata)) = read_json(&metadata_path) {
                // Mark retained metadata for index reconstruction when possible. Removing a list
                // entry does not require its project files to be readable or writable.
                mark_index_pending(&root, &pending_id)?;
                metadata.insert("isRemoved".into(), Value::Bool(true));
                let _ = write_json(&metadata_path, &metadata);
            }
            Ok(())
        })
        .await??;
        drop(index);
        if delete_data {
            tokio::task::spawn_blocking(move || match fs::remove_dir_all(directory) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error),
            })
            .await??;
        }
        let mut index = self.index.lock().await;
        index.projects.retain(|p| p.id != id);
        let root = self.root.clone();
        let committed = index.clone();
        let committed_ids = vec![id.to_owned()];
        tokio::task::spawn_blocking(move || persist_index(&root, &committed, &committed_ids))
            .await?
    }

    pub async fn get(&self, id: &str) -> Result<GameProject, CoreError> {
        let path = self.directory(id)?.join(GAME_METADATA_FILENAME);
        match tokio::task::spawn_blocking(move || read_project(&path, false)).await? {
            Ok(project) => {
                validate_project(&project, id)?;
                Ok(project)
            }
            Err(FileError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
                let index = self.index.lock().await;
                let summary = index
                    .projects
                    .iter()
                    .find(|project| project.id == id)
                    .ok_or_else(|| CoreError::ProjectMissing(id.into()))?;
                let mut extra = summary.extra.clone();
                let settings = INDEXED_API_SETTINGS
                    .into_iter()
                    .filter_map(|key| extra.remove(key).map(|value| (key.into(), value)))
                    .collect();
                Ok(GameProject {
                    schema_version: PROJECT_SCHEMA_VERSION,
                    id: summary.id.clone(),
                    name: summary.name.clone(),
                    game_directory: summary.game_directory.clone(),
                    settings: Value::Object(settings),
                    is_removed: false,
                    extra,
                })
            }
            Err(error) => Err(error.into()),
        }
    }

    pub async fn add(&self, directory: &Path) -> Result<GameProject, CoreError> {
        let directory = crate::game_directory::validate(directory)?;
        if paths_overlap(&directory, &self.root) {
            return Err(CoreError::InvalidData(
                "游戏目录和应用数据目录不能互相包含。".into(),
            ));
        }
        self.ensure_writable().await?;
        let mut index = self.index.lock().await;
        if let Some(existing) = index
            .projects
            .iter()
            .find(|project| same_path(&project.game_directory, &directory))
        {
            let id = existing.id.clone();
            drop(index);
            return self.get(&id).await;
        }
        let id = project_id(&directory)?;
        let game_path = self.directory(&id)?.join(GAME_METADATA_FILENAME);
        let mut project = if game_path.exists() {
            let existing = read_project(&game_path, false)?;
            validate_project(&existing, &id)?;
            existing
        } else {
            GameProject {
                schema_version: PROJECT_SCHEMA_VERSION,
                id,
                name: directory
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
                game_directory: directory,
                settings: json!({}),
                is_removed: false,
                extra: BTreeMap::new(),
            }
        };
        project.is_removed = false;
        project.mark_updated();
        self.save_locked(&project, &mut index).await?;
        Ok(project)
    }
}

fn load_index(root: &Path, repair: bool) -> Result<ProjectIndex, CoreError> {
    let path = root.join(INDEX_FILE);
    let pending = pending_index_ids(root)?;
    let mut index = if path.exists() {
        let index: ProjectIndex = read_json(&path)?;
        if index.schema_version != PROJECT_INDEX_SCHEMA_VERSION {
            return Err(CoreError::InvalidData("不支持的项目列表版本。".into()));
        }
        for project in &index.projects {
            validate_id(&project.id)?;
        }
        index
    } else {
        let mut projects = Vec::new();
        let games = root.join(GAMES_DIR);
        if games.is_dir() {
            for entry in fs::read_dir(games)? {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().into_owned();
                if validate_id(&name).is_err() || !entry.file_type()?.is_dir() {
                    continue;
                }
                let path = entry.path().join(GAME_METADATA_FILENAME);
                if !path.is_file() {
                    continue;
                }
                let project = read_project(&path, repair)?;
                validate_project(&project, &name)?;
                if !project.is_removed {
                    projects.push(ProjectSummary::from(&project));
                }
            }
        }
        ProjectIndex {
            schema_version: PROJECT_INDEX_SCHEMA_VERSION,
            projects,
            extra: BTreeMap::new(),
        }
    };
    // A valid index needs only the few projects whose last commit was interrupted.
    for id in pending {
        index.projects.retain(|project| project.id != id);
        let path = root.join(GAMES_DIR).join(&id).join(GAME_METADATA_FILENAME);
        if path.exists() {
            let project = read_project(&path, repair)?;
            validate_project(&project, &id)?;
            if !project.is_removed {
                index.projects.push(ProjectSummary::from(&project));
            }
        }
    }
    Ok(index)
}

fn pending_index_ids(root: &Path) -> Result<Vec<String>, CoreError> {
    let path = root.join(INDEX_PENDING_FILE);
    let ids: Vec<String> = if path.exists() {
        read_json(&path)?
    } else {
        Vec::new()
    };
    for id in &ids {
        validate_id(id)?;
    }
    Ok(ids)
}

fn mark_index_pending(root: &Path, id: &str) -> Result<(), CoreError> {
    let mut ids = pending_index_ids(root)?;
    if ids.iter().any(|pending| pending == id) {
        return Ok(());
    }
    ids.push(id.into());
    write_json(&root.join(INDEX_PENDING_FILE), &ids)?;
    Ok(())
}

fn persist_index(
    root: &Path,
    index: &ProjectIndex,
    committed_ids: &[String],
) -> Result<(), CoreError> {
    write_json(&root.join(INDEX_FILE), index)?;
    let mut pending = pending_index_ids(root)?;
    pending.retain(|id| !committed_ids.contains(id));
    if !pending.is_empty() {
        write_json(&root.join(INDEX_PENDING_FILE), &pending)?;
        return Ok(());
    }
    match fs::remove_file(root.join(INDEX_PENDING_FILE)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Windows directory comparisons include the final separator so "game" cannot match "game2".
pub(crate) struct WindowsDirectoryKey(String);

impl WindowsDirectoryKey {
    pub(crate) fn new(path: &Path) -> Self {
        let mut key = path.to_string_lossy().replace('/', "\\");
        key.truncate(key.trim_end_matches('\\').len());
        key.push('\\');
        Self(key.to_uppercase())
    }

    pub(crate) fn overlaps(&self, other: &Self) -> bool {
        self.0.starts_with(&other.0) || other.0.starts_with(&self.0)
    }
}

pub(crate) fn paths_overlap(left: &Path, right: &Path) -> bool {
    if cfg!(windows) {
        WindowsDirectoryKey::new(left).overlaps(&WindowsDirectoryKey::new(right))
    } else {
        left.starts_with(right) || right.starts_with(left)
    }
}

fn validate_project(project: &GameProject, id: &str) -> Result<(), CoreError> {
    if project.schema_version != PROJECT_SCHEMA_VERSION
        || project.id != id
        || !project.game_directory.is_absolute()
    {
        return Err(CoreError::InvalidData(format!(
            "项目记录不完整或版本不支持：{id}"
        )));
    }
    Ok(())
}

pub(crate) fn validate_id(id: &str) -> Result<(), CoreError> {
    if id.len() != SHORT_ID_LEN || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(CoreError::InvalidData("无效的游戏项目 ID。".into()));
    }
    Ok(())
}

/// Existing Windows path-based identities use invariant simple uppercase before SHA-256.
pub fn project_id(directory: &Path) -> Result<String, CoreError> {
    let absolute = std::path::absolute(directory)?;
    let text = absolute
        .to_str()
        .ok_or_else(|| CoreError::InvalidData("游戏目录无法表示为 Unicode。".into()))?;
    let normalized: String = text
        .trim_end_matches(std::path::MAIN_SEPARATOR)
        .chars()
        .map(|character| {
            let mut upper = character.to_uppercase();
            let first = upper.next().unwrap_or(character);
            if upper.next().is_none() {
                first
            } else {
                character
            }
        })
        .collect();
    Ok(hash_text(&normalized)[..SHORT_ID_LEN].to_owned())
}

fn same_path(left: &Path, right: &Path) -> bool {
    if cfg!(windows) {
        left.to_string_lossy()
            .eq_ignore_ascii_case(&right.to_string_lossy())
    } else {
        left == right
    }
}

/// Platform location for the data-directory preference and desktop window state.
pub fn application_directory() -> PathBuf {
    #[cfg(windows)]
    let local = std::env::var_os(ENV_LOCAL_APP_DATA).map(PathBuf::from);
    #[cfg(target_os = "macos")]
    let local = std::env::home_dir().map(|home| home.join("Library/Application Support"));
    #[cfg(not(any(windows, target_os = "macos")))]
    let local = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::home_dir().map(|home| home.join(".local/share")));
    local
        .unwrap_or_else(|| PathBuf::from("."))
        .join(APP_DATA_DIR_NAME)
}

/// Environment overrides take precedence over the saved data-directory preference.
pub fn default_data_directory() -> PathBuf {
    if let Some(path) = std::env::var_os(ENV_DATA_DIR) {
        return path.into();
    }
    let base = application_directory();
    if let Ok(location) = read_json::<Value>(&base.join(LOCATION_FILENAME))
        && let Some(path) = location.get("dataDirectory").and_then(Value::as_str)
    {
        return PathBuf::from(path);
    }
    base
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_directory_overlap_respects_whole_components_and_unicode_case() {
        let key = |path: &str| WindowsDirectoryKey::new(Path::new(path));
        let game = key(r"C:\Spiele\Straße\\");
        for path in [
            r"c:/spiele/STRASSE",
            r"C:\Spiele",
            r"c:\",
            r"C:\Spiele\straße/data",
        ] {
            assert!(game.overlaps(&key(path)), "{path}");
            assert!(key(path).overlaps(&game), "{path}");
        }
        assert!(!game.overlaps(&key(r"C:/spiele/Straße2")));
        assert!(!game.overlaps(&key(r"D:\Spiele\Straße")));
        assert!(!game.overlaps(&key(r"C:/Spie")));
    }

    #[tokio::test]
    async fn rebuilding_an_index_skips_directories_without_project_metadata() {
        let temporary = tempfile::tempdir().unwrap();
        let data = temporary.path().join("data");
        let game = temporary.path().join("game");
        fs::create_dir(&game).unwrap();
        let store = ProjectStore::open(data.clone()).await.unwrap();
        let project = store.add(&game).await.unwrap();
        fs::create_dir(data.join("games/000000000000000000000001")).unwrap();
        fs::remove_file(data.join("games/index.json")).unwrap();
        drop(store);
        let store = ProjectStore::open(data).await.unwrap();
        assert_eq!(store.list("").await[0].id, project.id);
    }

    #[tokio::test]
    async fn index_commit_does_not_clear_another_projects_pending_deletion() {
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        fs::create_dir(&game).unwrap();
        let data = root.path().join("data");
        let store = ProjectStore::open(data.clone()).await.unwrap();
        let mut project = store.add(&game).await.unwrap();
        let deleting = "000000000000000000000001";
        mark_index_pending(&data, deleting).unwrap();
        project.name = "Updated".into();
        store.save(&project).await.unwrap();
        assert_eq!(pending_index_ids(&data).unwrap(), [deleting]);
        drop(store);
        let recovered = ProjectStore::open(data).await.unwrap();
        assert_eq!(recovered.list("").await[0].name, "Updated");
    }

    #[tokio::test]
    async fn interrupted_extraction_uses_the_summary_of_the_published_payload() {
        for published in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let game = root.path().join("game");
            fs::create_dir(&game).unwrap();
            let data = root.path().join("data");
            let store = ProjectStore::open(data.clone()).await.unwrap();
            let mut previous = store.add(&game).await.unwrap();
            previous.settings = json!({"targetLanguage": "ja"});
            previous.extra.insert(
                "analysis".into(),
                json!({"unitCount": 2, "coveragePending": true}),
            );
            previous.extra.insert("materialsCleanup".into(), json!({}));
            store.save(&previous).await.unwrap();
            let mut next = previous.clone();
            next.extra.insert(
                "analysis".into(),
                json!({"unitCount": 1, "coveragePending": false}),
            );
            next.extra.remove("materialsCleanup");
            next.extra.insert("adapterVersion".into(), json!("2"));
            let directory = store.directory(&previous.id).unwrap();
            let native = directory.join(NATIVE_EXTRACTION_FILE);
            let stored = ResidentAnalysis {
                schema_version: crate::application::ANALYSIS_SCHEMA_REFERENCE,
                coverage_pending: false,
                format: "fixture".into(),
                source_directory: game,
                resource_files: vec!["scene".into()],
                source_hashes: BTreeMap::new(),
                extraction: gamel10n_engines::protocol::ExtractionResult {
                    units: vec![
                        serde_json::from_value(json!({
                            "id": "u1", "resourcePath": "scene", "locator": "1",
                            "sourceText": "原文", "context": ""
                        }))
                        .unwrap(),
                    ],
                    warnings: vec![],
                }
                .into(),
                adapter: None,
                probe: None,
                fixed_output_encoding: None,
            };
            let mut older = serde_json::to_value(&stored).unwrap();
            older["coveragePending"] = json!(true);
            let mut second = older["extraction"]["units"][0].clone();
            second["id"] = json!("u2");
            second["locator"] = json!("2");
            older["extraction"]["units"]
                .as_array_mut()
                .unwrap()
                .push(second);
            store
                .write_extraction(previous.clone(), &next, stored)
                .await
                .unwrap();
            if !published {
                // An older schema had no commit ID. It remains on disk if publication is interrupted.
                write_json(&native, &older).unwrap();
            }
            drop(store);
            let expected = if published { &next } else { &previous };
            let reopened = ProjectStore::open(data.clone()).await.unwrap();
            assert_eq!(
                reopened.list("").await[0].extra["analysis"],
                expected.extra["analysis"]
            );
            assert_eq!(reopened.get(&next.id).await.unwrap().extra, expected.extra);
            let extraction: crate::StoredAnalysis = read_json(&native).unwrap();
            assert_eq!(
                extraction.extraction.units.len(),
                expected.extra["analysis"]["unitCount"]
            );
            assert!(data.join(INDEX_PENDING_FILE).exists());
            reopened.ensure_writable().await.unwrap();
            let repaired: GameProject = read_json(&directory.join(GAME_METADATA_FILENAME)).unwrap();
            assert_eq!(repaired.extra, expected.extra);
            assert_eq!(repaired.settings, expected.settings);
            assert!(!data.join(INDEX_PENDING_FILE).exists());
        }
    }

    #[tokio::test]
    async fn failed_index_write_keeps_committed_metadata_and_recovers_only_pending_projects() {
        let temporary = tempfile::tempdir().unwrap();
        let data = temporary.path().join("data");
        let game = temporary.path().join("game");
        fs::create_dir(&game).unwrap();
        let store = ProjectStore::open(data.clone()).await.unwrap();
        let mut project = store.add(&game).await.unwrap();
        let index_path = data.join("games/index.json");
        let previous = fs::read(&index_path).unwrap();
        fs::remove_file(&index_path).unwrap();
        fs::create_dir(&index_path).unwrap();
        project.name = "Committed name".into();
        project.settings = json!({"translationProfileIds":["preserved"]});
        project
            .extra
            .insert("customData".into(), json!({"value":42}));

        assert!(store.save(&project).await.is_err());
        assert_eq!(store.list("").await[0].name, "Committed name");
        assert_eq!(
            store.get(&project.id).await.unwrap().settings,
            project.settings
        );
        assert!(data.join("games/index-pending.json").is_file());
        fs::remove_dir(&index_path).unwrap();
        fs::write(&index_path, previous).unwrap();
        let unrelated = data.join("games/000000000000000000000001");
        fs::create_dir(&unrelated).unwrap();
        fs::write(unrelated.join("game.json"), "unrelated unreadable metadata").unwrap();
        drop(store);

        let reopened = ProjectStore::open(data.clone()).await.unwrap();
        assert_eq!(reopened.list("").await[0].name, "Committed name");
        assert_eq!(
            reopened.get(&project.id).await.unwrap().extra["customData"],
            json!({"value":42})
        );
        reopened.ensure_writable().await.unwrap();
        let index: ProjectIndex = read_json(&index_path).unwrap();
        assert_eq!(index.projects[0].id, project.id);
        assert_eq!(index.projects[0].name, "Committed name");
        assert!(!data.join("games/index-pending.json").exists());
    }

    #[tokio::test]
    async fn a_committed_new_project_is_recovered_after_its_index_write_fails() {
        let temporary = tempfile::tempdir().unwrap();
        let data = temporary.path().join("data");
        let first_game = temporary.path().join("first");
        let second_game = temporary.path().join("second");
        fs::create_dir(&first_game).unwrap();
        fs::create_dir(&second_game).unwrap();
        let store = ProjectStore::open(data.clone()).await.unwrap();
        store.add(&first_game).await.unwrap();
        let index_path = data.join("games/index.json");
        let previous = fs::read(&index_path).unwrap();
        fs::remove_file(&index_path).unwrap();
        fs::create_dir(&index_path).unwrap();

        assert!(store.add(&second_game).await.is_err());
        let id = project_id(&second_game).unwrap();
        assert_eq!(store.get(&id).await.unwrap().game_directory, second_game);
        assert_eq!(store.list("").await.len(), 2);
        fs::remove_dir(&index_path).unwrap();
        fs::write(&index_path, previous).unwrap();
        drop(store);

        let reopened = ProjectStore::open(data).await.unwrap();
        assert_eq!(reopened.list("").await.len(), 2);
        assert_eq!(reopened.add(&second_game).await.unwrap().id, id);
    }

    #[tokio::test]
    async fn removed_projects_stay_removed_when_the_index_write_fails() {
        for delete_data in [false, true] {
            let temporary = tempfile::tempdir().unwrap();
            let data = temporary.path().join("data");
            let game = temporary.path().join("game");
            fs::create_dir(&game).unwrap();
            fs::write(game.join("original.txt"), "original").unwrap();
            let store = ProjectStore::open(data.clone()).await.unwrap();
            let project = store.add(&game).await.unwrap();
            let index_path = data.join("games/index.json");
            let previous = fs::read(&index_path).unwrap();
            fs::remove_file(&index_path).unwrap();
            fs::create_dir(&index_path).unwrap();

            assert!(store.remove(&project.id, delete_data).await.is_err());
            assert!(store.list("").await.is_empty());
            if delete_data {
                assert!(!store.directory(&project.id).unwrap().exists());
            } else {
                assert!(store.get(&project.id).await.unwrap().is_removed);
            }
            assert_eq!(
                fs::read_to_string(game.join("original.txt")).unwrap(),
                "original"
            );
            fs::remove_dir(&index_path).unwrap();
            fs::write(&index_path, previous).unwrap();
            drop(store);

            let reopened = ProjectStore::open(data.clone()).await.unwrap();
            assert!(reopened.list("").await.is_empty());
            reopened.ensure_writable().await.unwrap();
            assert!(!data.join("games/index-pending.json").exists());
        }
    }

    #[tokio::test]
    async fn pending_marker_failure_prevents_an_unrecoverable_metadata_commit() {
        let temporary = tempfile::tempdir().unwrap();
        let data = temporary.path().join("data");
        let game = temporary.path().join("game");
        fs::create_dir(&game).unwrap();
        let store = ProjectStore::open(data.clone()).await.unwrap();
        let mut project = store.add(&game).await.unwrap();
        let previous_name = project.name.clone();
        fs::create_dir(data.join("games/index-pending.json")).unwrap();
        project.name = "Must not commit".into();

        assert!(store.save(&project).await.is_err());
        assert_eq!(store.get(&project.id).await.unwrap().name, previous_name);
        assert_eq!(store.list("").await[0].name, previous_name);
    }

    #[tokio::test]
    async fn interrupted_first_project_creation_does_not_break_initial_index_recovery() {
        let temporary = tempfile::tempdir().unwrap();
        let id = "000000000000000000000001";
        fs::create_dir_all(temporary.path().join("games").join(id)).unwrap();
        write_json(&temporary.path().join("games/index-pending.json"), &[id]).unwrap();

        let store = ProjectStore::open(temporary.path().into()).await.unwrap();
        assert!(store.list("").await.is_empty());
        store.ensure_writable().await.unwrap();
        assert!(!temporary.path().join("games/index-pending.json").exists());
    }
}
