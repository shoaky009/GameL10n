//! Desktop launch methods applied to the effective game or patch executable.
use crate::CoreError;
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum LaunchMethod {
    #[default]
    Direct,
    LocaleEmulator,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GameLaunchSettings {
    pub default_method: LaunchMethod,
    pub locale_emulator_path: PathBuf,
}

impl LaunchMethod {
    pub fn label(self) -> &'static str {
        match self {
            Self::Direct => "直接启动",
            Self::LocaleEmulator => "Locale Emulator",
        }
    }
}

impl GameLaunchSettings {
    pub(crate) fn program(&self, method: LaunchMethod) -> Result<Option<&Path>, CoreError> {
        match method {
            LaunchMethod::Direct => Ok(None),
            LaunchMethod::LocaleEmulator => {
                let path = &self.locale_emulator_path;
                if !cfg!(windows) {
                    return Err(CoreError::InvalidData(
                        "Locale Emulator 仅支持 Windows。".into(),
                    ));
                }
                if !path.is_absolute() || !is_leproc(path) || !path.is_file() {
                    return Err(CoreError::InvalidData(
                        "请在程序设置中选择已安装的 Locale Emulator 的 LEProc.exe。".into(),
                    ));
                }
                Ok(Some(path))
            }
        }
    }
}

pub(super) fn is_leproc(path: &Path) -> bool {
    path.file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("LEProc.exe"))
}

impl GameLaunchSettings {
    pub(super) fn command(
        &self,
        method: LaunchMethod,
        target: &Path,
        arguments: &str,
    ) -> Result<Command, CoreError> {
        let program = self.program(method)?.unwrap_or(target);
        let mut command = Command::new(program);
        match method {
            LaunchMethod::Direct => {
                #[cfg(windows)]
                if !arguments.is_empty() {
                    use std::os::windows::process::CommandExt;
                    command.raw_arg(arguments);
                }
                #[cfg(unix)]
                {
                    command.args(shlex::split(arguments).ok_or_else(|| {
                        CoreError::InvalidData("启动参数中的引号或转义不完整。".into())
                    })?);
                }
            }
            LaunchMethod::LocaleEmulator => {
                command.arg(target);
                // LEProc joins its remaining argv to construct the target's raw Windows arguments.
                if !arguments.is_empty() {
                    command.arg(arguments);
                }
            }
        }
        Ok(command)
    }
}
