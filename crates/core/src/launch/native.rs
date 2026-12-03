//! Resolve a Unix game entry to an executable for the current host.
use crate::CoreError;
use std::{
    fs::{self, File},
    io::Read,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

fn executable(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else { return false };
    if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
        return false;
    }
    let mut magic = [0; 4];
    if File::open(path).and_then(|mut file| file.read_exact(&mut magic)).is_err() {
        return false;
    }
    if magic.starts_with(b"#!") { return true }
    #[cfg(target_os = "macos")]
    return matches!(u32::from_be_bytes(magic),
        0xfeedface | 0xcefaedfe | 0xfeedfacf | 0xcffaedfe |
        0xcafebabe | 0xbebafeca | 0xcafebabf | 0xbfbafeca);
    #[cfg(not(target_os = "macos"))]
    return magic == *b"\x7fELF";
}

#[cfg(target_os = "macos")]
fn is_bundle(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("app")) && path.is_dir()
}

#[cfg(target_os = "macos")]
fn bundle_executable(bundle: &Path) -> Result<PathBuf, CoreError> {
    use std::{path::Component, process::Command};
    let output = Command::new("/usr/bin/plutil")
        .args(["-extract", "CFBundleExecutable", "raw", "-o", "-", "--"])
        .arg(bundle.join("Contents/Info.plist"))
        .output()?;
    let name = std::str::from_utf8(&output.stdout).unwrap_or("").trim_end_matches(['\r','\n']);
    let mut components = Path::new(name).components();
    if !output.status.success() || !matches!(components.next(), Some(Component::Normal(_)))
        || components.next().is_some() || name.contains('/') {
        return Err(CoreError::InvalidData(format!("应用程序包缺少有效的 CFBundleExecutable：{}", bundle.display())));
    }
    Ok(bundle.join("Contents/MacOS").join(name))
}

pub(super) fn program(path: &Path) -> Result<PathBuf, CoreError> {
    #[cfg(target_os = "macos")]
    let bundle_program;
    #[cfg(target_os = "macos")]
    let path = if is_bundle(path) {
        bundle_program = bundle_executable(path)?;
        bundle_program.as_path()
    } else { path };
    if executable(path) {
        Ok(path.into())
    } else if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe")) {
        Err(CoreError::InvalidData("此入口是 Windows 程序。请选择游戏的本机启动入口，或从原游戏平台启动。".into()))
    } else {
        Err(CoreError::InvalidData(format!("请选择有执行权限的本机游戏程序或启动脚本：{}", path.display())))
    }
}

pub(super) fn candidates(root: &Path) -> Result<Vec<String>, CoreError> {
    #[cfg(target_os = "macos")]
    if is_bundle(root) {
        let program = program(root)?;
        let relative = program.strip_prefix(root).map_err(|_| CoreError::InvalidData("应用程序包的启动入口无效。".into()))?;
        return Ok(vec![relative.to_string_lossy().into_owned()]);
    }
    let mut result = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else { continue };
        if name.starts_with('.') { continue; }
        #[cfg(target_os = "macos")]
        if is_bundle(&path) {
            if program(&path).is_ok() { result.push(name.to_owned()); }
            continue;
        }
        // Shared libraries and plug-ins commonly carry the execute bit as well.
        if !name.contains(".so") && !name.ends_with(".dylib") && executable(&path) {
            result.push(name.to_owned());
        }
    }
    result.sort();
    Ok(result)
}
