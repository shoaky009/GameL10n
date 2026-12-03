//! Resolve a Unix game entry to an executable for the current host.
use crate::CoreError;
use gamel10n_engines::discovery::is_host_program;
use std::{
    fs,
    path::{Path, PathBuf},
};

#[cfg(target_os = "macos")]
fn is_bundle(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
        && path.is_dir()
}

#[cfg(target_os = "macos")]
fn bundle_executable(bundle: &Path) -> Result<PathBuf, CoreError> {
    use std::{path::Component, process::Command};
    let output = Command::new("/usr/bin/plutil")
        .args(["-extract", "CFBundleExecutable", "raw", "-o", "-", "--"])
        .arg(bundle.join("Contents/Info.plist"))
        .output()?;
    let name = std::str::from_utf8(&output.stdout)
        .unwrap_or("")
        .trim_end_matches(['\r', '\n']);
    let mut components = Path::new(name).components();
    if !output.status.success()
        || !matches!(components.next(), Some(Component::Normal(_)))
        || components.next().is_some()
        || name.contains('/')
    {
        return Err(CoreError::InvalidData(format!(
            "应用程序包缺少有效的 CFBundleExecutable：{}",
            bundle.display()
        )));
    }
    let program = bundle.join("Contents/MacOS").join(name);
    crate::patching::check_path(&program)?;
    Ok(program)
}

pub(super) fn program(path: &Path) -> Result<PathBuf, CoreError> {
    if !path.try_exists()? {
        return Err(CoreError::InvalidData(format!(
            "启动程序不存在：{}",
            path.display()
        )));
    }
    #[cfg(target_os = "macos")]
    let bundle_program;
    #[cfg(target_os = "macos")]
    let path = if is_bundle(path) {
        bundle_program = bundle_executable(path)?;
        bundle_program.as_path()
    } else {
        path
    };
    if is_host_program(path) {
        Ok(path.into())
    } else if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        Err(CoreError::InvalidData(
            "此入口是 Windows 程序。请选择游戏的本机启动入口，或从原游戏平台启动。".into(),
        ))
    } else {
        Err(CoreError::InvalidData(format!(
            "请选择有执行权限的本机游戏程序或启动脚本：{}",
            path.display()
        )))
    }
}

pub(super) fn candidates(root: &Path) -> Result<Vec<String>, CoreError> {
    #[cfg(target_os = "macos")]
    if is_bundle(root) {
        return Ok(program(root)
            .ok()
            .and_then(|program| program.strip_prefix(root).ok().map(Path::to_owned))
            .map(|entry| entry.to_string_lossy().into_owned())
            .into_iter()
            .collect());
    }
    let mut result = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        #[cfg(target_os = "macos")]
        if is_bundle(&path) {
            if program(&path).is_ok() {
                result.push(name.to_owned());
            }
            continue;
        }
        // Shared libraries and plug-ins commonly carry the execute bit as well.
        if !name.ends_with(".so")
            && !name.contains(".so.")
            && !name.ends_with(".dylib")
            && is_host_program(&path)
        {
            result.push(name.to_owned());
        }
    }
    result.sort();
    Ok(result)
}
