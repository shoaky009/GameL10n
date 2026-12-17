//! Game launch configuration and selection from adapter and installation metadata.

use crate::{
    Application, CoreError, GameProject,
    patching::{InstallationJournal, PatchInstaller},
    task_op,
};
#[cfg(windows)]
use gamel10n_engines::discovery::Inventory;
use gamel10n_engines::discovery::{has_paired_game_resources, is_auxiliary_program};
use gamel10n_engines::protocol::{
    EXE_EXTENSION, GAME_ROOT_DIR, LaunchConfiguration, MAX_LAUNCH_ARGUMENTS_BYTES, ProbeResult,
    locale_profile_path,
};
use gamel10n_translation::files::hash_text;
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub const SOURCE_UNSET: &str = "未设置";
const MAX_LAUNCH_CANDIDATES: usize = 32;
const LEGACY_LOCALE_PROFILE_REASON: &str =
    "发现此 EXE 的转区配置，请手动选择所需启动器并填写启动参数。";

mod method;
#[cfg(unix)]
mod native;
pub use method::{GameLaunchSettings, LaunchMethod};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum RepairLaunchChoice {
    #[default]
    Unspecified,
    AppLaunch,
    ManualDirect,
    ManualLocaleEmulator,
    ManualOther,
}

impl RepairLaunchChoice {
    pub fn is_manual(self) -> bool {
        matches!(
            self,
            Self::ManualDirect | Self::ManualLocaleEmulator | Self::ManualOther
        )
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LastAppLaunch {
    pub launched_at: String,
    pub patch_id: Option<String>,
    pub method: LaunchMethod,
    pub executable: String,
    pub arguments: String,
    pub working_directory: String,
    pub source: String,
}

impl LastAppLaunch {
    pub fn matches_patch(&self, patch_id: Option<&str>, installed_at: Option<&str>) -> bool {
        let Some(expected) = patch_id.filter(|id| !id.is_empty()) else {
            return false;
        };
        if self.patch_id.as_deref() != Some(expected) {
            return false;
        }
        if let (Some(installed), Ok(launched_dt)) = (
            installed_at.and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok()),
            chrono::DateTime::parse_from_rfc3339(&self.launched_at),
        ) {
            return launched_dt >= installed;
        }
        true
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
struct LaunchPreferences {
    detected: Option<LaunchConfiguration>,
    manual: Option<LaunchConfiguration>,
    patch_override: Option<PatchOverride>,
    candidates: Vec<String>,
    reason: String,
    detected_locale_profile: bool,
    last_launch: Option<LastAppLaunch>,
    last_repair_launch: Option<RepairLaunchChoice>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct PatchOverride {
    patch: String,
    configuration: LaunchConfiguration,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RepairLaunchDefaults {
    pub app_launch_label: String,
    pub default_choice: RepairLaunchChoice,
}

#[derive(Default)]
pub struct LaunchView {
    pub revision: String,
    pub configuration: Option<LaunchConfiguration>,
    pub source: String,
    pub reason: String,
    pub candidates: Vec<String>,
    pub can_launch: bool,
    pub project_method: Option<LaunchMethod>,
    pub method: LaunchMethod,
    pub last_launch: Option<LastAppLaunch>,
    pub last_repair_launch: Option<RepairLaunchChoice>,
    command: Option<Command>,
}

fn revision(saved: &LaunchPreferences, journal: &InstallationJournal) -> Result<String, CoreError> {
    // Ignore candidate ordering and diagnostics: only configuration changes conflict with edits.
    let configuration = (
        &saved.detected,
        &saved.manual,
        &saved.patch_override,
        journal.extra.get("launch"),
        journal.extra.get("launchPatch"),
    );
    let json = serde_json::to_string(&configuration)
        .map_err(|error| CoreError::InvalidData(error.to_string()))?;
    Ok(hash_text(&json))
}

fn preferences(project: &GameProject) -> Result<LaunchPreferences, CoreError> {
    project
        .extra
        .get("launch")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|error| CoreError::InvalidData(format!("启动配置无效：{error}")))
        .map(Option::unwrap_or_default)
}

fn path_from(root: &Path, value: &str) -> Result<PathBuf, CoreError> {
    if value.chars().any(char::is_control) {
        return Err(CoreError::InvalidData("启动路径含无效字符。".into()));
    }
    Ok(if value.is_empty() || value == GAME_ROOT_DIR {
        root.to_owned()
    } else if Path::new(value).is_absolute() {
        PathBuf::from(value)
    } else {
        root.join(value.replace('\\', "/"))
    })
}

pub(crate) fn validate_program(path: &Path) -> Result<PathBuf, CoreError> {
    // Existing Windows patch manifests remain installable on every host.
    if path.is_file()
        && path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        return Ok(path.into());
    }
    #[cfg(unix)]
    return native::program(path);
    #[cfg(not(unix))]
    Err(CoreError::InvalidData(format!(
        "启动程序不存在或不是 EXE：{}",
        path.display()
    )))
}

pub(crate) fn validate_configuration(
    root: &Path,
    configuration: &LaunchConfiguration,
) -> Result<(PathBuf, PathBuf), CoreError> {
    if configuration.executable.trim().is_empty() {
        return Err(CoreError::InvalidData("请先选择游戏启动程序。".into()));
    }
    let executable = path_from(root, &configuration.executable)?;
    let directory = path_from(root, &configuration.working_directory)?;
    #[cfg(unix)]
    let executable = native::program(&executable)?;
    #[cfg(not(unix))]
    let executable = validate_program(&executable)?;
    if !directory.is_dir() {
        return Err(CoreError::InvalidData(format!(
            "启动工作目录不存在：{}",
            directory.display()
        )));
    }
    if configuration.arguments.len() > MAX_LAUNCH_ARGUMENTS_BYTES
        || configuration
            .arguments
            .chars()
            .any(|c| c.is_control() && c != '\t')
    {
        return Err(CoreError::InvalidData("启动参数过长或含无效字符。".into()));
    }
    Ok((executable, directory))
}

pub(crate) fn discover(
    project: &mut GameProject,
    probe: Option<&ProbeResult>,
) -> Result<(), CoreError> {
    let mut saved = preferences(project)?;
    let declared = probe.and_then(|probe| {
        probe.launch.clone().or_else(|| {
            probe
                .original_executable
                .as_ref()
                .map(|executable| LaunchConfiguration {
                    executable: executable.clone(),
                    arguments: String::new(),
                    working_directory: GAME_ROOT_DIR.into(),
                })
        })
    });
    let declared = declared.filter(|cfg| {
        cfg!(windows) || !cfg.executable.to_ascii_lowercase().ends_with(EXE_EXTENSION)
    });
    if let Some(configuration) = declared {
        configuration.validate_relative()?;
        saved.candidates = vec![configuration.executable.clone()];
        let valid = crate::patching::safe_path(&project.game_directory, &configuration.executable)
            .and_then(|_| {
                if configuration.working_directory != GAME_ROOT_DIR {
                    crate::patching::safe_path(
                        &project.game_directory,
                        &configuration.working_directory,
                    )?;
                }
                validate_configuration(&project.game_directory, &configuration)
            });
        match valid {
            Ok(_) => {
                saved.detected = Some(configuration);
                saved.reason = "适配器已声明游戏启动入口。".into();
            }
            Err(error) => {
                saved.detected = None;
                saved.reason = error.to_string();
            }
        }
    } else {
        #[cfg(windows)]
        let (executables, complete): (Vec<_>, _) = {
            let inventory = Inventory::scan(&project.game_directory)?;
            (
                inventory
                    .files
                    .into_iter()
                    .map(|file| file.path)
                    .filter(|path| path.to_ascii_lowercase().ends_with(EXE_EXTENSION))
                    .collect(),
                inventory.complete,
            )
        };
        #[cfg(unix)]
        let (executables, complete) = (native::candidates(&project.game_directory)?, true);
        saved.candidates = executables
            .iter()
            .take(MAX_LAUNCH_CANDIDATES)
            .cloned()
            .collect();
        let possible: Vec<_> = executables
            .iter()
            .filter(|path| !is_auxiliary_program(path))
            .cloned()
            .collect();
        // Resource pairs establish an entry independently of executable order or file size.
        let paired: Vec<_> = possible
            .iter()
            .filter(|executable| {
                probe.is_some_and(|probe| {
                    has_paired_game_resources(
                        &project.game_directory,
                        executable,
                        &probe.required_files,
                    )
                })
            })
            .cloned()
            .collect();
        let selected = if complete && paired.len() == 1 {
            paired.first()
        } else if complete && paired.is_empty() && possible.len() == 1 {
            possible.first()
        } else {
            None
        };
        saved.detected = selected.map(|executable| LaunchConfiguration {
            executable: executable.clone(),
            arguments: String::new(),
            working_directory: GAME_ROOT_DIR.into(),
        });
        saved.reason = if saved.detected.is_some() {
            if paired.len() == 1 {
                "已根据配套游戏资源确定启动入口。"
            } else {
                "已找到唯一的游戏启动候选。"
            }
        } else if !complete {
            "目录检查不完整，请手动选择启动程序。"
        } else if possible.is_empty() {
            "未找到明确的游戏入口，请手动选择游戏或启动器。"
        } else {
            "存在多个启动候选，无法明确区分游戏入口，请手动选择。"
        }
        .into();
    }
    saved.detected_locale_profile = cfg!(windows)
        && probe.and_then(|probe| probe.launch.as_ref()).is_none()
        && saved.detected.as_ref().is_some_and(|configuration| {
            project
                .game_directory
                .join(locale_profile_path(&configuration.executable))
                .is_file()
        });
    project.extra.insert(
        "launch".into(),
        serde_json::to_value(saved).map_err(|e| CoreError::InvalidData(e.to_string()))?,
    );
    Ok(())
}

impl Application {
    pub async fn launch_view(&self, id: &str) -> Result<LaunchView, CoreError> {
        let project = self.store.get(id).await?;
        let mut saved = preferences(&project)?;
        let global = self.settings().await?.game_launch;
        let project_method: Option<LaunchMethod> = serde_json::from_value(
            project.settings[crate::settings::project_settings_keys::LAUNCH_METHOD].clone(),
        )
        .map_err(|e| CoreError::InvalidData(format!("项目启动方式无效：{e}")))?;
        let project_method =
            project_method.filter(|method| cfg!(windows) || *method == LaunchMethod::Direct);
        let default_method = if cfg!(windows) {
            global.default_method
        } else {
            LaunchMethod::Direct
        };
        let mut method = project_method.unwrap_or(default_method);
        let journal = PatchInstaller::new(self.project_directory(id)?)
            .read_journal(&project.game_directory)?;
        let revision = revision(&saved, &journal)?;
        let locale_profile = saved.reason == LEGACY_LOCALE_PROFILE_REASON;
        // Older discovery records discarded the selected executable when it had an LE profile.
        if locale_profile
            && saved.detected.is_none()
            && saved.manual.is_none()
            && !journal.extra.contains_key("launch")
            && (method != LaunchMethod::Direct || project_method.is_some())
        {
            if let [only] = saved.candidates.as_slice() {
                saved.detected = Some(LaunchConfiguration {
                    executable: only.clone(),
                    arguments: String::new(),
                    working_directory: GAME_ROOT_DIR.into(),
                });
            } else {
                let probe = self
                    .cached_analysis(id)
                    .await?
                    .and_then(|analysis| analysis.native().ok()?.probe.clone());
                let mut legacy = project.clone();
                saved = tokio::task::spawn_blocking(move || {
                    discover(&mut legacy, probe.as_ref())?;
                    preferences(&legacy)
                })
                .await??;
            }
        }
        let installed: Option<LaunchConfiguration> = journal
            .extra
            .get("launch")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|e| CoreError::InvalidData(format!("补丁启动配置无效：{e}")))?;
        let identity = journal
            .extra
            .get("launchPatch")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let manual_patch = saved
            .patch_override
            .as_ref()
            .filter(|saved| saved.patch == identity && installed.is_some());
        let using_detected =
            manual_patch.is_none() && installed.is_none() && saved.manual.is_none();
        let (configuration, source) = if let Some(saved) = manual_patch {
            (Some(saved.configuration.clone()), "手动设置（当前补丁）")
        } else if let Some(installed) = installed {
            (Some(installed), "已安装补丁")
        } else if let Some(manual) = saved.manual {
            (Some(manual), "手动设置")
        } else {
            (saved.detected, "识别结果")
        };
        let pending = journal.operation_pending();
        // A manually selected LEProc already owns its arguments and target.
        if method == LaunchMethod::LocaleEmulator
            && configuration
                .as_ref()
                .is_some_and(|c| method::is_leproc(Path::new(&c.executable)))
        {
            method = LaunchMethod::Direct;
        }
        let plan = if pending {
            Err("上次补丁安装或恢复未完成，请先完成安装或恢复。".to_owned())
        } else if cfg!(windows)
            && using_detected
            && (saved.detected_locale_profile || saved.reason == LEGACY_LOCALE_PROFILE_REASON)
            && method == LaunchMethod::Direct
            && project_method.is_none()
        {
            Err(
                "此游戏有转区配置，请在程序设置中启用 Locale Emulator，或为此项目指定启动方式。"
                    .to_owned(),
            )
        } else if let Some(configuration) = &configuration {
            validate_configuration(&project.game_directory, configuration)
                .and_then(|(target, directory)| {
                    let mut command = global.command(method, &target, &configuration.arguments)?;
                    command.current_dir(directory);
                    Ok(command)
                })
                .map_err(|error| error.to_string())
        } else if saved.reason.is_empty() {
            Err("尚未确定启动入口，请检测入口或手动选择。".to_owned())
        } else {
            Err(saved.reason)
        };
        let (command, reason) = match plan {
            Ok(command) => (Some(command), String::new()),
            Err(reason) => (None, reason),
        };
        let source = if configuration.is_some() {
            source
        } else {
            SOURCE_UNSET
        };
        Ok(LaunchView {
            revision,
            configuration,
            source: source.into(),
            reason,
            candidates: saved.candidates,
            can_launch: command.is_some(),
            project_method,
            method,
            last_launch: saved.last_launch,
            last_repair_launch: saved.last_repair_launch,
            command,
        })
    }

    async fn installing_or_restoring(&self, id: &str) -> bool {
        self.task_state(id).await.is_some_and(|state| {
            state.running
                && matches!(
                    state.operation.as_str(),
                    task_op::INSTALL | task_op::RESTORE
                )
        })
    }

    pub async fn detect_launch(&self, id: &str) -> Result<(), CoreError> {
        self.refresh_launch_candidates(id, true).await
    }

    pub async fn ensure_launch_candidates(&self, id: &str) -> Result<(), CoreError> {
        self.refresh_launch_candidates(id, false).await
    }

    async fn refresh_launch_candidates(&self, id: &str, force: bool) -> Result<(), CoreError> {
        let _guard = self.lock_project(id).await?;
        let _lifecycle = self.project_lifecycle.lock().await;
        let mut project = self.store.get(id).await?;
        if !force && !preferences(&project)?.candidates.is_empty() {
            return Ok(());
        }
        if self.installing_or_restoring(id).await {
            return Err(CoreError::InvalidData(
                "补丁正在安装或恢复，请在操作结束后检测启动入口。".into(),
            ));
        }
        self.ensure_writable().await?;
        let probe = self.cached_analysis(id).await?.and_then(|analysis| {
            analysis
                .native()
                .ok()
                .and_then(|stored| stored.probe.clone())
        });
        project = tokio::task::spawn_blocking(move || {
            discover(&mut project, probe.as_ref())?;
            Ok::<_, CoreError>(project)
        })
        .await??;
        self.store.save(&project).await?;
        Ok(())
    }

    pub async fn save_launch(
        &self,
        id: &str,
        configuration: Option<LaunchConfiguration>,
        expected_revision: &str,
    ) -> Result<(), CoreError> {
        let _guard = self.lock_project(id).await?;
        let _lifecycle = self.project_lifecycle.lock().await;
        if self.installing_or_restoring(id).await {
            return Err(CoreError::InvalidData(
                "补丁正在安装或恢复，请在操作结束后保存启动设置。".into(),
            ));
        }
        self.ensure_writable().await?;
        let mut project = self.store.get(id).await?;
        let mut saved = preferences(&project)?;
        let journal = PatchInstaller::new(self.project_directory(id)?)
            .read_journal(&project.game_directory)?;
        let revision = revision(&saved, &journal)?;
        if revision != expected_revision {
            return Err(CoreError::LaunchConflict { revision });
        }
        if let Some(configuration) = &configuration {
            validate_configuration(&project.game_directory, configuration)?;
        }
        if journal.extra.contains_key("launch") {
            saved.patch_override = configuration.map(|configuration| PatchOverride {
                patch: journal
                    .extra
                    .get("launchPatch")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .into(),
                configuration,
            });
        } else {
            saved.manual = configuration;
        }
        project.extra.insert(
            "launch".into(),
            serde_json::to_value(saved).map_err(|e| CoreError::InvalidData(e.to_string()))?,
        );
        self.store.save(&project).await?;
        Ok(())
    }

    pub async fn launch_game(&self, id: &str) -> Result<u32, CoreError> {
        let _guard = self.lock_project(id).await?;
        if self.installing_or_restoring(id).await {
            return Err(CoreError::InvalidData(
                "补丁正在安装或恢复，请在操作结束后启动游戏。".into(),
            ));
        }
        let view = self.launch_view(id).await?;
        let recorded_configuration = view.configuration.clone();
        let recorded_method = view.method;
        let recorded_source = view.source.clone();
        let mut command = view
            .command
            .ok_or_else(|| CoreError::InvalidData(view.reason))?;
        let pid = tokio::task::spawn_blocking(move || {
            command
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let child = command.spawn().map_err(|error| {
                CoreError::InvalidData(format!(
                    "无法启动 {}：{error}",
                    Path::new(command.get_program()).display()
                ))
            })?;
            let id = child.id();
            #[cfg(not(windows))]
            std::thread::spawn(move || {
                let mut child = child;
                let _ = child.wait();
            });
            Ok::<_, CoreError>(id)
        })
        .await??;
        if let Some(configuration) = recorded_configuration
            && self.ensure_writable().await.is_ok()
            && let Ok(mut project) = self.store.get(id).await
            && let Ok(mut saved) = preferences(&project)
        {
            let patch_id = self
                .project_directory(id)
                .ok()
                .and_then(|dir| PatchInstaller::new(dir).read_journal(&project.game_directory).ok())
                .and_then(|journal| journal.installed_patch.map(|receipt| receipt.patch_id));
            saved.last_launch = Some(LastAppLaunch {
                launched_at: chrono::Utc::now().to_rfc3339(),
                patch_id,
                method: recorded_method,
                executable: configuration.executable,
                arguments: configuration.arguments,
                working_directory: configuration.working_directory,
                source: recorded_source,
            });
            if let Ok(value) = serde_json::to_value(saved) {
                project.extra.insert("launch".into(), value);
                let _ = self.store.save(&project).await;
            }
        }
        Ok(pid)
    }

    pub(crate) async fn save_repair_launch_choice(&self, id: &str, choice: RepairLaunchChoice) {
        if !choice.is_manual() || self.ensure_writable().await.is_err() {
            return;
        }
        let Ok(_guard) = self.lock_project(id).await else {
            return;
        };
        if let Ok(mut project) = self.store.get(id).await
            && let Ok(mut saved) = preferences(&project)
        {
            saved.last_repair_launch = Some(choice);
            if let Ok(value) = serde_json::to_value(saved) {
                project.extra.insert("launch".into(), value);
                let _ = self.store.save(&project).await;
            }
        }
    }

    pub async fn repair_launch_defaults(
        &self,
        id: &str,
        reported_patch_directory: Option<&Path>,
    ) -> RepairLaunchDefaults {
        let Ok(view) = self.launch_view(id).await else {
            return RepairLaunchDefaults::default();
        };
        let installed = self
            .store
            .get(id)
            .await
            .ok()
            .and_then(|project| {
                let dir = self.project_directory(id).ok()?;
                PatchInstaller::new(dir)
                    .read_journal(&project.game_directory)
                    .ok()
            })
            .and_then(|journal| journal.installed_patch);
        let reported_patch_id = reported_patch_directory
            .and_then(|dir| dir.file_name())
            .and_then(|name| name.to_str())
            .map(str::to_owned)
            .or_else(|| installed.as_ref().map(|receipt| receipt.patch_id.clone()));
        let installed_at = installed.as_ref().and_then(|receipt| {
            (reported_patch_id.as_deref() == Some(receipt.patch_id.as_str()))
                .then(|| receipt.installed_at.to_rfc3339())
        });
        if let Some(last) = view.last_launch.as_ref()
            && last.matches_patch(reported_patch_id.as_deref(), installed_at.as_deref())
        {
            return RepairLaunchDefaults {
                app_launch_label: format!("程序启动（{}）", last.method.label()),
                default_choice: RepairLaunchChoice::AppLaunch,
            };
        }
        RepairLaunchDefaults {
            app_launch_label: String::new(),
            default_choice: view
                .last_repair_launch
                .filter(|choice| choice.is_manual())
                .unwrap_or(RepairLaunchChoice::Unspecified),
        }
    }

    pub(crate) async fn repair_launch_evidence(
        &self,
        project: &GameProject,
        reported_patch_id: Option<&str>,
        installed_at: Option<&str>,
        choice: RepairLaunchChoice,
    ) -> serde_json::Value {
        let view = match self.launch_view(&project.id).await {
            Ok(view) => view,
            Err(error) => {
                return serde_json::json!({
                    "readError": error.to_string(),
                    "reported": {
                        "source": "unspecified",
                        "method": serde_json::Value::Null,
                        "summary": "未能读取项目启动设置，请勿假定实际启动方式。"
                    }
                });
            }
        };
        let configured = view.configuration.as_ref().map(|cfg| {
            serde_json::json!({
                "executable": cfg.executable,
                "arguments": cfg.arguments,
                "workingDirectory": cfg.working_directory,
                "source": view.source,
                "method": view.method,
                "methodLabel": view.method.label(),
                "note": "仅表示项目当前启动配置，不代表复现本次问题时一定通过该配置启动。"
            })
        });
        let matched_app_launch = view
            .last_launch
            .as_ref()
            .is_some_and(|last| last.matches_patch(reported_patch_id, installed_at));
        let last_app_launch = view.last_launch.as_ref().map(|last| {
            serde_json::json!({
                "launchedAt": last.launched_at,
                "patchId": last.patch_id,
                "matchesReportedPatch": matched_app_launch,
                "method": last.method,
                "methodLabel": last.method.label(),
                "executable": last.executable,
                "arguments": last.arguments,
                "workingDirectory": last.working_directory,
                "source": last.source,
            })
        });
        let reported = match choice {
            RepairLaunchChoice::AppLaunch => {
                if let Some(last) = view.last_launch.as_ref().filter(|_| matched_app_launch) {
                    serde_json::json!({
                        "source": "app-launch",
                        "method": last.method,
                        "methodLabel": last.method.label(),
                        "executable": last.executable,
                        "summary": format!(
                            "通过本程序使用「{}」启动 {}",
                            last.method.label(),
                            last.executable
                        ),
                    })
                } else {
                    serde_json::json!({
                        "source": "unspecified",
                        "method": serde_json::Value::Null,
                        "summary": "未找到与本次反馈补丁匹配的程序启动记录，请勿假定与 configured 相同。"
                    })
                }
            }
            RepairLaunchChoice::ManualDirect => serde_json::json!({
                "source": "user-selected",
                "method": "manual-direct",
                "methodLabel": "手动直接启动",
                "summary": "用户手动直接启动游戏（未使用本程序启动功能，未使用转区工具）。"
            }),
            RepairLaunchChoice::ManualLocaleEmulator => serde_json::json!({
                "source": "user-selected",
                "method": "manual-locale-emulator",
                "methodLabel": "手动转区启动",
                "summary": "用户手动通过转区工具启动游戏（如 Locale Emulator 等，未使用本程序启动功能）。"
            }),
            RepairLaunchChoice::ManualOther => serde_json::json!({
                "source": "unspecified",
                "method": "manual-other",
                "methodLabel": "其他或不确定",
                "summary": "用户未通过本程序启动，且选择了其他或不确定；请勿将 configured 假定为实际启动方式。"
            }),
            RepairLaunchChoice::Unspecified => {
                if let Some(last) = view.last_launch.as_ref().filter(|_| matched_app_launch) {
                    serde_json::json!({
                        "source": "app-launch",
                        "method": last.method,
                        "methodLabel": last.method.label(),
                        "executable": last.executable,
                        "summary": format!(
                            "最近一次通过本程序使用「{}」启动过当前补丁（{}）；用户未另行改选启动方式。",
                            last.method.label(),
                            last.executable
                        ),
                    })
                } else {
                    serde_json::json!({
                        "source": "unspecified",
                        "method": serde_json::Value::Null,
                        "summary": "未检测到经本程序启动当前补丁，且用户未指定手动启动方式（可能是用户自行直接或转区启动）；请勿将 configured 假定为实际启动方式。"
                    })
                }
            }
        };
        serde_json::json!({
            "configured": configured,
            "lastAppLaunch": last_app_launch,
            "reported": reported,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::patching::{MANIFEST_FILENAME, PAYLOAD_DIRECTORY, build_manifest};
    use gamel10n_engines::protocol::{LaunchLocation, LaunchTarget};
    use gamel10n_translation::files::write_json;

    const GAME: &str = if cfg!(windows) { "game.exe" } else { "game" };
    const SECOND_GAME: &str = if cfg!(windows) {
        "another.exe"
    } else {
        "another"
    };
    const PATCH_LAUNCHER: &str = if cfg!(windows) {
        "launcher.exe"
    } else {
        "launcher"
    };

    fn write_launcher(path: &Path) {
        std::fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    async fn fixture() -> (tempfile::TempDir, Application, String) {
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game with spaces");
        std::fs::create_dir_all(game.join("bin")).unwrap();
        write_launcher(&game.join(GAME));
        std::fs::write(game.join("story.bin"), "original story").unwrap();
        let app = Application::open(root.path().join("data"), &crate::ToolPaths::new("missing"))
            .await
            .unwrap();
        let id = app.add_project(&game).await.unwrap().id;
        (root, app, id)
    }

    fn configuration(executable: &str, arguments: &str) -> LaunchConfiguration {
        LaunchConfiguration {
            executable: executable.into(),
            arguments: arguments.into(),
            working_directory: ".".into(),
        }
    }

    #[cfg(unix)]
    async fn launch_result(path: &Path) -> String {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Ok(result) = std::fs::read_to_string(path) {
                    break result;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("game launch result")
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn native_launch_preserves_arguments_and_skips_windows_programs() {
        let (_root, app, id) = fixture().await;
        let game = app.open_project(&id).await.unwrap().game_directory;
        let binary = game.join("native binary");
        std::fs::copy("/bin/sh", &binary).unwrap();
        let windows = game.join("game.exe");
        write_launcher(&windows);
        std::fs::write(&windows, b"MZ\x90\0").unwrap();
        app.detect_launch(&id).await.unwrap();
        let view = app.launch_view(&id).await.unwrap();
        assert_eq!(view.candidates, [GAME, "native binary"]);
        assert!(
            app.save_launch(&id, Some(configuration("game.exe", "")), &view.revision)
                .await
                .is_err()
        );

        std::fs::remove_file(binary).unwrap();
        std::fs::write(
            game.join(GAME),
            "#!/bin/sh\nprintf '%s\\n' \"$PWD\" \"$@\" >launch.tmp && mv launch.tmp launch.txt\n",
        )
        .unwrap();
        app.detect_launch(&id).await.unwrap();
        let view = app.launch_view(&id).await.unwrap();
        assert_eq!(view.configuration.unwrap().executable, GAME);
        let mut launch = configuration(GAME, r#""中文 参数" "" 'quote"value' '$(echo expanded)'"#);
        launch.working_directory = "bin".into();
        app.save_launch(&id, Some(launch), &view.revision)
            .await
            .unwrap();
        app.launch_game(&id).await.unwrap();
        let result = launch_result(&game.join("bin/launch.txt")).await;
        let mut lines = result.lines();
        assert_eq!(
            Path::new(lines.next().unwrap()).canonicalize().unwrap(),
            game.join("bin").canonicalize().unwrap()
        );
        assert_eq!(
            lines.collect::<Vec<_>>(),
            ["中文 参数", "", "quote\"value", "$(echo expanded)"]
        );
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn application_bundle_launches_from_its_parent_or_as_the_project_root() {
        let root = tempfile::tempdir().unwrap();
        let games = root.path().canonicalize().unwrap().join("games");
        let bundle = games.join("游戏.app");
        let program = bundle.join("Contents/MacOS/actual entry");
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        std::fs::write(bundle.join("Contents/Info.plist"), r#"<?xml version="1.0"?>
<plist version="1.0"><dict><key>CFBundleExecutable</key><string>actual entry</string></dict></plist>"#).unwrap();
        write_launcher(&program);
        std::fs::write(
            &program,
            "#!/bin/sh\nprintf 'ready' >launch.tmp && mv launch.tmp launch.txt\n",
        )
        .unwrap();
        for (index, (game, entry)) in [
            (&games, "游戏.app"),
            (&bundle, "Contents/MacOS/actual entry"),
        ]
        .into_iter()
        .enumerate()
        {
            let app = Application::open(
                root.path().join(format!("data{index}")),
                &crate::ToolPaths::new("missing"),
            )
            .await
            .unwrap();
            let id = app.add_project(game).await.unwrap().id;
            app.detect_launch(&id).await.unwrap();
            let view = app.launch_view(&id).await.unwrap();
            assert_eq!(view.configuration.unwrap().executable, entry);
            app.launch_game(&id).await.unwrap();
            assert_eq!(launch_result(&game.join("launch.txt")).await, "ready");
        }
    }

    fn patch(root: &Path, name: &str, launch: Option<LaunchTarget>) -> PathBuf {
        let directory = root.join(name);
        let payload = directory.join(PAYLOAD_DIRECTORY);
        std::fs::create_dir_all(&payload).unwrap();
        std::fs::write(payload.join("story.bin"), "translated story").unwrap();
        if let Some(launch) = &launch
            && launch.location == LaunchLocation::Patch
        {
            write_launcher(&payload.join(&launch.configuration.executable));
        }
        let mut manifest = build_manifest(&directory, &Default::default()).unwrap();
        manifest.launch = launch;
        write_json(&directory.join(MANIFEST_FILENAME), &manifest).unwrap();
        directory
    }

    #[tokio::test]
    async fn settings_remain_editable_during_recognition_and_launch_changes_require_confirmation() {
        let (_root, app, id) = fixture().await;
        let _task = app.begin(&id, "recognize", "recognizing").await.unwrap();
        app.detect_launch(&id).await.unwrap();
        let initial = app.launch_view(&id).await.unwrap();
        app.save_project_settings(&id, serde_json::json!({"targetLanguage":"en"}))
            .await
            .unwrap();
        let manual = configuration(GAME, "--manual");
        app.save_launch(&id, Some(manual.clone()), &initial.revision)
            .await
            .unwrap();
        let edited = app.launch_view(&id).await.unwrap();
        let game = app.open_project(&id).await.unwrap().game_directory;
        let stored = crate::StoredAnalysis {
            schema_version: 2,
            coverage_pending: false,
            fixed_output_encoding: None,
            format: "fixture".into(),
            source_directory: game,
            resource_files: vec![],
            source_hashes: Default::default(),
            extraction: gamel10n_engines::protocol::ExtractionResult { units: vec![], warnings: vec![] }.into(),
            adapter: None,
            probe: Some(serde_json::from_value(serde_json::json!({
                "engineId":"fixture", "adapterId":"fixture", "adapterVersion":"1", "description":"fixture",
                "requiredFiles":[], "launch":configuration(GAME, "--detected"),
            })).unwrap()),
        };
        let guard = app.lock_project(&id).await.unwrap();
        let commit = app.commit_analysis(&id, stored);
        tokio::pin!(commit);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), &mut commit)
                .await
                .is_err()
        );
        drop(guard);
        commit.await.unwrap();
        let project = app.open_project(&id).await.unwrap();
        assert_eq!(project.settings["targetLanguage"], "en");
        assert_eq!(
            app.launch_view(&id).await.unwrap().configuration,
            Some(manual)
        );
        let CoreError::LaunchConflict { revision } = app
            .save_launch(&id, None, &edited.revision)
            .await
            .unwrap_err()
        else {
            panic!("expected launch conflict");
        };
        app.save_launch(&id, None, &revision).await.unwrap();
        assert_eq!(
            app.launch_view(&id).await.unwrap().configuration,
            Some(configuration(GAME, "--detected"))
        );
    }

    #[tokio::test]
    async fn resource_pairs_select_the_game_among_multiple_executables() {
        let (_root, app, id) = fixture().await;
        let game = app.open_project(&id).await.unwrap().game_directory;
        for executable in [
            if cfg!(windows) {
                "UnityCrashHandler64.exe"
            } else {
                "UnityCrashHandler64"
            },
            if cfg!(windows) {
                "Config.exe"
            } else {
                "config"
            },
            SECOND_GAME,
        ] {
            write_launcher(&game.join(executable));
        }
        std::fs::create_dir(game.join("game_Data")).unwrap();
        std::fs::write(game.join("game_Data/resources.assets"), "asset fixture").unwrap();
        let mut project = app.open_project(&id).await.unwrap();
        let probe: ProbeResult = serde_json::from_value(serde_json::json!({"engineId":"unity","adapterId":"fixture","adapterVersion":"1","description":"fixture","requiredFiles":["game_Data/resources.assets"]})).unwrap();
        discover(&mut project, Some(&probe)).unwrap();
        app.store.save(&project).await.unwrap();
        let view = app.launch_view(&id).await.unwrap();
        assert!(view.can_launch);
        assert_eq!(view.configuration.unwrap().executable, GAME);
        assert_eq!(view.candidates.len(), 4);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn locale_emulator_follows_the_installed_entry_and_project_override() {
        let (root, app, id) = fixture().await;
        let game = app.open_project(&id).await.unwrap().game_directory;
        let leproc = root.path().join("LEProc.exe");
        std::fs::write(&leproc, "launcher fixture").unwrap();
        let settings = GameLaunchSettings {
            default_method: LaunchMethod::LocaleEmulator,
            locale_emulator_path: leproc.clone(),
        };
        app.save_application_settings(2, false, settings)
            .await
            .unwrap();
        std::fs::write(game.join("game.exe.le.config"), "profile").unwrap();
        let mut legacy = app.open_project(&id).await.unwrap();
        legacy.extra.insert(
            "launch".into(),
            serde_json::json!({"candidates":[GAME],"reason":LEGACY_LOCALE_PROFILE_REASON}),
        );
        app.store.save(&legacy).await.unwrap();
        let view = app.launch_view(&id).await.unwrap();
        assert_eq!(
            view.command.unwrap().get_args().next().unwrap(),
            game.join(GAME)
        );
        let target = configuration("patch launcher.exe", r#"--name "带空格 的名字" """#);
        let build = patch(
            root.path(),
            "build",
            Some(LaunchTarget {
                location: LaunchLocation::Patch,
                configuration: target.clone(),
            }),
        );
        let installer = PatchInstaller::new(app.project_directory(&id).unwrap());
        installer.install(&game, &build).unwrap();
        let command = app.launch_view(&id).await.unwrap().command.unwrap();
        assert_eq!(command.get_program(), leproc);
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args[0], game.join("patch launcher.exe"));
        assert_eq!(args[1], std::ffi::OsStr::new(&target.arguments));
        app.save_project_settings(&id, serde_json::json!({"launchMethod":"direct"}))
            .await
            .unwrap();
        assert_eq!(
            app.launch_view(&id)
                .await
                .unwrap()
                .command
                .unwrap()
                .get_program(),
            game.join("patch launcher.exe")
        );
        installer.restore(&game).unwrap();
        assert_eq!(
            app.launch_view(&id)
                .await
                .unwrap()
                .command
                .unwrap()
                .get_program(),
            game.join(GAME)
        );
        app.save_project_settings(&id, serde_json::json!({"launchMethod":null}))
            .await
            .unwrap();
        std::fs::remove_file(&leproc).unwrap();
        let view = app.launch_view(&id).await.unwrap();
        assert!(!view.can_launch && view.reason.contains("LEProc.exe"));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn unrelated_resource_pairs_and_locale_profiles_do_not_choose_a_launch_route() {
        let (_root, app, id) = fixture().await;
        let game = app.open_project(&id).await.unwrap().game_directory;
        std::fs::create_dir(game.join("demo_Data")).unwrap();
        std::fs::write(game.join("demo.exe"), "demo").unwrap();
        app.detect_launch(&id).await.unwrap();
        assert!(!app.launch_view(&id).await.unwrap().can_launch);
        std::fs::remove_file(game.join("demo.exe")).unwrap();
        std::fs::write(game.join("game.exe.le.config"), "locale profile").unwrap();
        app.detect_launch(&id).await.unwrap();
        let view = app.launch_view(&id).await.unwrap();
        assert!(!view.can_launch);
        assert!(view.reason.contains("转区"));
        app.save_launch(
            &id,
            Some(configuration(GAME, "--manual-route")),
            &view.revision,
        )
        .await
        .unwrap();
        assert!(app.launch_view(&id).await.unwrap().can_launch);
    }

    #[tokio::test]
    async fn ambiguous_entries_require_selection_and_keep_manual_arguments_after_restart() {
        let (root, app, id) = fixture().await;
        let game = app.open_project(&id).await.unwrap().game_directory;
        write_launcher(&game.join(SECOND_GAME));
        app.detect_launch(&id).await.unwrap();
        let view = app.launch_view(&id).await.unwrap();
        assert!(!view.can_launch);
        assert!(view.reason.contains("多个"));
        let saved = configuration(SECOND_GAME, r#"--name "名字 with spaces" "" --flag"#);
        app.save_launch(&id, Some(saved.clone()), &view.revision)
            .await
            .unwrap();
        app.detect_launch(&id).await.unwrap();
        drop(app);
        let app = Application::open(root.path().join("data"), &crate::ToolPaths::new("missing"))
            .await
            .unwrap();
        let view = app.launch_view(&id).await.unwrap();
        assert_eq!(view.source, "手动设置");
        assert_eq!(view.configuration, Some(saved));
    }

    #[tokio::test]
    async fn adapter_launch_metadata_selects_an_existing_executable_without_resource_copying() {
        let (_root, app, id) = fixture().await;
        let mut project = app.open_project(&id).await.unwrap();
        write_launcher(&project.game_directory.join(SECOND_GAME));
        let declared = configuration(SECOND_GAME, "--original");
        let probe: ProbeResult = serde_json::from_value(serde_json::json!({
            "engineId":"fixture","adapterId":"fixture","adapterVersion":"1","description":"fixture",
            "requiredFiles":["story.bin"],"launch":declared,
        }))
        .unwrap();
        discover(&mut project, Some(&probe)).unwrap();
        app.store.save(&project).await.unwrap();
        assert_eq!(
            app.launch_view(&id).await.unwrap().configuration,
            Some(declared)
        );
    }

    #[tokio::test]
    async fn installation_switches_launch_configuration_and_restore_keeps_original_settings() {
        let (root, app, id) = fixture().await;
        let game = app.open_project(&id).await.unwrap().game_directory;
        let original = configuration(GAME, "--original");
        app.save_launch(
            &id,
            Some(original.clone()),
            &app.launch_view(&id).await.unwrap().revision,
        )
        .await
        .unwrap();
        let installed = configuration(PATCH_LAUNCHER, "--translated");
        let directory = patch(
            root.path(),
            "patch",
            Some(LaunchTarget {
                location: LaunchLocation::Patch,
                configuration: installed.clone(),
            }),
        );
        let installer = PatchInstaller::new(app.project_directory(&id).unwrap());
        assert_eq!(
            app.launch_view(&id).await.unwrap().configuration,
            Some(original.clone())
        );
        installer.install(&game, &directory).unwrap();
        let view = app.launch_view(&id).await.unwrap();
        assert_eq!(view.source, "已安装补丁");
        assert_eq!(view.configuration, Some(installed));
        let custom = configuration(PATCH_LAUNCHER, "--custom");
        app.save_launch(&id, Some(custom.clone()), &view.revision)
            .await
            .unwrap();
        assert_eq!(
            app.launch_view(&id).await.unwrap().configuration,
            Some(custom)
        );
        installer.restore(&game).unwrap();
        assert!(!game.join(PATCH_LAUNCHER).exists());
        assert_eq!(
            app.launch_view(&id).await.unwrap().configuration,
            Some(original)
        );
    }

    #[tokio::test]
    async fn resource_patch_can_select_a_game_executable_and_later_inherit_the_original_configuration()
     {
        let (root, app, id) = fixture().await;
        let game = app.open_project(&id).await.unwrap().game_directory;
        write_launcher(&game.join(SECOND_GAME));
        let original = configuration(GAME, "--original");
        app.save_launch(
            &id,
            Some(original.clone()),
            &app.launch_view(&id).await.unwrap().revision,
        )
        .await
        .unwrap();
        let selected = configuration(SECOND_GAME, "--translated");
        let directory = patch(
            root.path(),
            "patch",
            Some(LaunchTarget {
                location: LaunchLocation::Game,
                configuration: selected.clone(),
            }),
        );
        assert_eq!(
            std::fs::read_dir(directory.join(PAYLOAD_DIRECTORY))
                .unwrap()
                .count(),
            1
        );
        let installer = PatchInstaller::new(app.project_directory(&id).unwrap());
        installer.install(&game, &directory).unwrap();
        assert_eq!(
            app.launch_view(&id).await.unwrap().configuration,
            Some(selected)
        );
        let inherited = patch(root.path(), "resource-only", None);
        installer.install(&game, &inherited).unwrap();
        assert_eq!(
            app.launch_view(&id).await.unwrap().configuration,
            Some(original.clone())
        );
        installer.restore(&game).unwrap();
        assert_eq!(
            app.launch_view(&id).await.unwrap().configuration,
            Some(original)
        );
    }

    #[tokio::test]
    async fn invalid_launch_metadata_is_rejected_before_installation() {
        let (root, app, id) = fixture().await;
        let game = app.open_project(&id).await.unwrap().game_directory;
        let directory = patch(
            root.path(),
            "patch",
            Some(LaunchTarget {
                location: LaunchLocation::Game,
                configuration: configuration("../outside.exe", ""),
            }),
        );
        let installer = PatchInstaller::new(app.project_directory(&id).unwrap());
        assert!(installer.install(&game, &directory).is_err());
        assert_eq!(
            std::fs::read_to_string(game.join("story.bin")).unwrap(),
            "original story"
        );
        assert!(!installer.journal_path().exists());
        assert!(
            app.save_launch(
                &id,
                Some(configuration("missing.exe", "")),
                &app.launch_view(&id).await.unwrap().revision
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn interrupted_installation_blocks_launch_until_restoration_finishes() {
        let (root, app, id) = fixture().await;
        let game = app.open_project(&id).await.unwrap().game_directory;
        app.save_launch(
            &id,
            Some(configuration(GAME, "")),
            &app.launch_view(&id).await.unwrap().revision,
        )
        .await
        .unwrap();
        let directory = patch(root.path(), "patch", None);
        let installer = PatchInstaller::new(app.project_directory(&id).unwrap());
        installer.install(&game, &directory).unwrap();
        let mut journal = installer.read_journal(&game).unwrap();
        let entry = &mut journal.entries[0];
        entry.pending_sha256.clone_from(&entry.installed_sha256);
        write_json(&installer.journal_path(), &journal).unwrap();
        assert!(!app.launch_view(&id).await.unwrap().can_launch);
        assert!(
            app.launch_game(&id)
                .await
                .unwrap_err()
                .to_string()
                .contains("未完成")
        );
        installer.restore(&game).unwrap();
        assert!(app.launch_view(&id).await.unwrap().can_launch);
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "Requires a Windows GUI argument fixture in GAMEL10N_LAUNCH_FIXTURE."]
    async fn launching_preserves_quoted_unicode_empty_arguments_and_working_directory() {
        let (root, app, id) = fixture().await;
        let game = app.open_project(&id).await.unwrap().game_directory;
        let fixture = std::env::var_os("GAMEL10N_LAUNCH_FIXTURE").expect("launch fixture path");
        std::fs::copy(fixture, game.join("bin/launch fixture.exe")).unwrap();
        let output = root.path().join("launch result.txt");
        let arguments = format!(
            "\"{}\" \"空格 参数\" \"\" \"quote\\\"value\" \"tail\\\\\"",
            output.display()
        );
        app.save_launch(
            &id,
            Some(LaunchConfiguration {
                executable: "bin/launch fixture.exe".into(),
                arguments,
                working_directory: "bin".into(),
            }),
            &app.launch_view(&id).await.unwrap().revision,
        )
        .await
        .unwrap();
        if let Some(path) = std::env::var_os("GAMEL10N_LAUNCH_FIXTURE_LEPROC") {
            app.save_application_settings(
                2,
                false,
                GameLaunchSettings {
                    default_method: LaunchMethod::LocaleEmulator,
                    locale_emulator_path: path.into(),
                },
            )
            .await
            .unwrap();
        }
        assert!(app.launch_game(&id).await.unwrap() > 0);
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Ok(result) = std::fs::read_to_string(&output) {
                    break result;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("launch fixture result");
        let (directory, arguments) = result.split_once('\n').unwrap();
        assert_eq!(
            directory.replace("\\\\?\\", ""),
            game.join("bin")
                .display()
                .to_string()
                .replace("\\\\?\\", "")
        );
        assert_eq!(
            arguments,
            format!("{:?}", ["空格 参数", "", "quote\"value", "tail\\"])
        );
    }

    #[tokio::test]
    async fn repair_launch_evidence_separates_configured_app_launch_and_manual_launch() {
        let (_root, app, id) = fixture().await;
        app.detect_launch(&id).await.unwrap();
        let project = app.open_project(&id).await.unwrap();

        // 1. User never launched via app and left launch choice unspecified: never claim configured was used.
        let unconfirmed = app
            .repair_launch_evidence(
                &project,
                Some("patch-v1"),
                Some("2026-12-10T00:00:00Z"),
                RepairLaunchChoice::Unspecified,
            )
            .await;
        assert_eq!(unconfirmed["configured"]["executable"], GAME);
        assert!(unconfirmed["lastAppLaunch"].is_null());
        assert_eq!(unconfirmed["reported"]["source"], "unspecified");
        assert!(unconfirmed["reported"]["method"].is_null());

        // 2. User manually launched with Locale Emulator outside the app: persisted and reported clearly.
        app.save_repair_launch_choice(&id, RepairLaunchChoice::ManualLocaleEmulator)
            .await;
        let manual = app
            .repair_launch_evidence(
                &project,
                Some("patch-v1"),
                Some("2026-12-10T00:00:00Z"),
                RepairLaunchChoice::ManualLocaleEmulator,
            )
            .await;
        assert_eq!(manual["reported"]["source"], "user-selected");
        assert_eq!(manual["reported"]["method"], "manual-locale-emulator");
        let defaults = app.repair_launch_defaults(&id, None).await;
        assert!(defaults.app_launch_label.is_empty());
        assert_eq!(
            defaults.default_choice,
            RepairLaunchChoice::ManualLocaleEmulator
        );

        // 3. Record an app launch for patch-v1 and verify timestamp matching against patch-v1 vs newer install.
        let mut updated = app.open_project(&id).await.unwrap();
        let mut prefs = preferences(&updated).unwrap();
        prefs.last_launch = Some(LastAppLaunch {
            launched_at: "2026-12-10T00:05:00Z".into(),
            patch_id: Some("patch-v1".into()),
            method: LaunchMethod::LocaleEmulator,
            executable: GAME.into(),
            arguments: String::new(),
            working_directory: ".".into(),
            source: "识别结果".into(),
        });
        updated
            .extra
            .insert("launch".into(), serde_json::to_value(prefs).unwrap());
        app.store.save(&updated).await.unwrap();

        let matched = app
            .repair_launch_evidence(
                &updated,
                Some("patch-v1"),
                Some("2026-12-10T00:01:00Z"),
                RepairLaunchChoice::AppLaunch,
            )
            .await;
        assert_eq!(matched["lastAppLaunch"]["matchesReportedPatch"], true);
        assert_eq!(matched["reported"]["source"], "app-launch");
        assert_eq!(matched["reported"]["method"], "localeEmulator");

        // Reinstalled AFTER lastLaunch -> no longer matches reported patch!
        let stale = app
            .repair_launch_evidence(
                &updated,
                Some("patch-v1"),
                Some("2026-12-10T00:10:00Z"),
                RepairLaunchChoice::AppLaunch,
            )
            .await;
        assert_eq!(stale["lastAppLaunch"]["matchesReportedPatch"], false);
        assert_eq!(stale["reported"]["source"], "unspecified");

        // Different patch -> does not match!
        let other_patch = app
            .repair_launch_evidence(
                &updated,
                Some("patch-v2"),
                Some("2026-12-10T00:01:00Z"),
                RepairLaunchChoice::Unspecified,
            )
            .await;
        assert_eq!(other_patch["lastAppLaunch"]["matchesReportedPatch"], false);
        assert_eq!(other_patch["reported"]["source"], "unspecified");
    }
}
