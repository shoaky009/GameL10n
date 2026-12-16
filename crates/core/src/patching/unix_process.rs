//! Identify processes running executable code from the game directory.
use std::{io, os::unix::ffi::OsStrExt, path::Path};

#[cfg(target_os = "linux")]
pub(super) fn game_running(game: &Path) -> io::Result<bool> {
    use std::fs;
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        if entry.file_name().as_bytes().iter().all(u8::is_ascii_digit)
            && fs::read_link(entry.path().join("exe")).is_ok_and(|exe| exe.starts_with(game))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(target_os = "macos")]
pub(super) fn game_running(game: &Path) -> io::Result<bool> {
    use std::{ffi::OsStr, process::Command};
    let output = Command::new("/usr/sbin/lsof")
        .args(["-nP", "-w", "-d", "txt", "-F0n"])
        .output()?;
    if !output.status.success() && output.stdout.is_empty() {
        return Err(io::Error::other("无法检查正在运行的游戏进程。"));
    }
    Ok(output.stdout.split(|byte| *byte == 0).any(|field| {
        let field = field.strip_prefix(b"\n").unwrap_or(field);
        field
            .strip_prefix(b"n")
            .is_some_and(|name| Path::new(OsStr::from_bytes(name)).starts_with(game))
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn native_game_blocks_patch_changes_until_exit() {
        use std::{fs, process::Command};

        let root = tempfile::tempdir().unwrap();
        // Multicall coreutils dispatch by executable basename.
        let (directory, entry) = if cfg!(target_os = "macos") {
            ("Game.app", "Contents/MacOS/sleep")
        } else {
            ("game", "sleep")
        };
        let game = root.path().join(directory);
        let binary = game.join(entry);
        fs::create_dir_all(binary.parent().unwrap()).unwrap();
        // Keep the writable descriptor out of forks from concurrent tests.
        let copied = Command::new("/bin/cp")
            .arg("/bin/sleep")
            .arg(&binary)
            .status()
            .unwrap();
        assert!(copied.success());
        #[cfg(target_os = "macos")]
        {
            // macOS can kill a copied system executable before the process check runs.
            let signed = Command::new("/usr/bin/codesign")
                .args(["--force", "--sign", "-"])
                .arg(&binary)
                .status()
                .unwrap();
            assert!(signed.success());
        }
        let mut child = Command::new(&binary)
            .arg("30")
            .current_dir(root.path())
            .spawn()
            .unwrap();
        let busy = crate::patching::ensure_game_closed(&game);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(busy.unwrap_err().to_string().contains("仍在运行"));
        crate::patching::ensure_game_closed(&game).unwrap();
    }
}
