//! Coordinates patch installation and restoration with project tasks and game launch.

use crate::{Application, CancellationToken, CoreError, patching::PatchInstaller, task_op};
use gamel10n_engines::protocol::GAME_ROOT_DIR;
use std::path::Path;

impl Application {
    pub(crate) async fn install_patch_in_task(
        &self,
        id: &str,
        expected_directory: Option<&Path>,
        cancellation: &CancellationToken,
    ) -> Result<crate::patching::PatchInstallResult, CoreError> {
        {
            // Serialize the handoff with launch_game's check and process spawn.
            let _project = self.lock_project(id).await?;
            self.progress(id, task_op::INSTALL, "补丁已生成，正在自动安装到游戏目录。")
                .await;
        }
        self.install_patch_in_task_with_overwrite(id, expected_directory, cancellation, false)
            .await
    }

    async fn install_patch_in_task_with_overwrite(
        &self,
        id: &str,
        expected_directory: Option<&Path>,
        cancellation: &CancellationToken,
        overwrite_modified: bool,
    ) -> Result<crate::patching::PatchInstallResult, CoreError> {
        if cancellation.is_cancelled() {
            return Err(gamel10n_engines::EngineError::Cancelled.into());
        }
        let project = self.store.get(id).await?;
        let patch = self
            .latest_patch(id)
            .await?
            .ok_or_else(|| CoreError::InvalidData("尚未生成补丁。".into()))?;
        // Confirmation and automated install handoffs identify an immutable build by its directory.
        if expected_directory.is_some_and(|expected| expected != patch.patch_directory) {
            return Err(CoreError::InvalidData(
                "待安装的补丁已变化，请核对当前补丁后重试。".into(),
            ));
        }
        let root = self.project_directory(id)?;
        let cancellation = cancellation.clone();
        self.run_file_task(id, task_op::INSTALL, move |progress| {
            let fallback = patch.launch_executable.as_ref().map(|executable| {
                gamel10n_engines::protocol::LaunchTarget {
                    location: gamel10n_engines::protocol::LaunchLocation::Patch,
                    configuration: gamel10n_engines::protocol::LaunchConfiguration {
                        executable: executable.clone(),
                        arguments: String::new(),
                        working_directory: GAME_ROOT_DIR.into(),
                    },
                }
            });
            let installer = PatchInstaller::new(root)
                .with_launch_fallback(fallback)
                .with_cancellation(cancellation.clone())
                .with_progress(progress);
            installer.install_with_options(
                &project.game_directory,
                &patch.patch_directory,
                overwrite_modified,
                Some(patch.is_trial),
            )
        })
        .await
    }

    pub async fn install_patch(&self, id: &str) -> Result<(), CoreError> {
        self.install_latest_patch(id, None).await
    }

    pub async fn install_latest_patch(
        &self,
        id: &str,
        expected_directory: Option<&Path>,
    ) -> Result<(), CoreError> {
        self.install_latest_patch_with_overwrite(id, expected_directory, false)
            .await
    }

    pub async fn install_latest_patch_overwriting_modified(
        &self,
        id: &str,
        expected_directory: Option<&Path>,
    ) -> Result<(), CoreError> {
        self.install_latest_patch_with_overwrite(id, expected_directory, true)
            .await
    }

    async fn install_latest_patch_with_overwrite(
        &self,
        id: &str,
        expected_directory: Option<&Path>,
        overwrite_modified: bool,
    ) -> Result<(), CoreError> {
        let cancellation = self
            .begin(id, task_op::INSTALL, "正在核对文件并安装翻译补丁。")
            .await?;
        let result = self
            .install_patch_in_task_with_overwrite(
                id,
                expected_directory,
                &cancellation,
                overwrite_modified,
            )
            .await;
        self.finish(
            id,
            task_op::INSTALL,
            result
                .as_ref()
                .map(|r| {
                    format!(
                        "补丁已安装：写入 {} 个文件，跳过 {} 个相同文件。",
                        r.installed_files, r.unchanged_files
                    )
                })
                .map_err(ToString::to_string),
        )
        .await?;
        result.map(|_| ())
    }

    async fn restore_game_in_task_with_overwrite(
        &self,
        id: &str,
        cancellation: &CancellationToken,
        overwrite_modified: bool,
    ) -> Result<crate::patching::PatchRestoreResult, CoreError> {
        if cancellation.is_cancelled() {
            return Err(gamel10n_engines::EngineError::Cancelled.into());
        }
        let project = self.store.get(id).await?;
        let root = self.project_directory(id)?;
        let cancellation = cancellation.clone();
        self.run_file_task(id, task_op::RESTORE, move |progress| {
            let installer = PatchInstaller::new(root)
                .with_cancellation(cancellation.clone())
                .with_progress(progress);
            if overwrite_modified {
                installer.restore_overwriting_modified(&project.game_directory)
            } else {
                installer.restore(&project.game_directory)
            }
        })
        .await
    }

    pub async fn restore_game(&self, id: &str) -> Result<(), CoreError> {
        self.restore_game_with_overwrite(id, false).await
    }

    pub async fn restore_game_overwriting_modified(&self, id: &str) -> Result<(), CoreError> {
        self.restore_game_with_overwrite(id, true).await
    }

    async fn restore_game_with_overwrite(
        &self,
        id: &str,
        overwrite_modified: bool,
    ) -> Result<(), CoreError> {
        let cancellation = self
            .begin(id, task_op::RESTORE, "正在核对哈希并恢复原版。")
            .await?;
        let result = match self
            .restore_game_in_task_with_overwrite(id, &cancellation, overwrite_modified)
            .await
        {
            Ok(restored) if !restored.conflicts.is_empty() => Err(CoreError::RestoreConflicts {
                restored_files: restored.restored_files,
                removed_files: restored.removed_files,
                conflicts: restored.conflicts,
            }),
            other => other,
        };
        self.finish(
            id,
            task_op::RESTORE,
            result
                .as_ref()
                .map(|r| {
                    format!(
                        "已恢复 {} 个原文件，移除 {} 个补丁文件。",
                        r.restored_files, r.removed_files
                    )
                })
                .map_err(ToString::to_string),
        )
        .await?;
        result.map(|_| ())
    }
}
