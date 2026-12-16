"""Check that a packaged desktop process opens its main window and renders frames."""
import argparse
import os
from pathlib import Path
import plistlib
import re
import subprocess
import sys
import tempfile
import time


def check_macos_icon(binary, folder):
    contents = binary.parent.parent
    info = plistlib.loads((contents / "Info.plist").read_bytes())
    icon = info.get("CFBundleIconFile")
    if not icon:
        raise RuntimeError("GameL10n.app does not declare an application icon")
    subprocess.run(["iconutil", "-c", "iconset", contents / "Resources" / icon,
                    "-o", folder / "GameL10n.iconset"], check=True)


def wait_for_rendering(app, log, mode):
    expected = {"software"}
    if sys.platform == "darwin" and mode == "default":
        expected.add("FemtoVG renderer with WGPU backend")

    deadline = time.monotonic() + 15
    while time.monotonic() < deadline and app.poll() is None:
        output = log.read_text(encoding="utf-8", errors="replace")
        # Count frames from the final renderer if startup retried with another backend.
        _, marker, rendered = output.rpartition("Backend: ")
        if marker and re.search(r"average frames per second: [1-9][0-9]*", rendered):
            backend = rendered.splitlines()[0].strip()
            if backend not in expected:
                raise RuntimeError(f"Expected renderer {sorted(expected)}, got {backend}")
            return
        time.sleep(0.25)
    raise RuntimeError(f"GameL10n rendered no frames, process status {app.poll()}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("application", type=Path)
    parser.add_argument("--mode", choices=("default", "software"), default="default",
                        help="Check normal startup or explicitly select Slint software rendering.")
    args = parser.parse_args()
    binary = args.application.resolve()
    environment = os.environ.copy()
    environment.pop("SLINT_BACKEND", None)
    environment.pop("WGPU_BACKEND", None)
    environment.pop("GAMEL10N_RETRY_RENDERER", None)
    environment.pop("SLINT_WGPU_CPU", None)
    environment["SLINT_DEBUG_PERFORMANCE"] = "refresh_full_speed,console"
    if args.mode == "software":
        environment["SLINT_BACKEND"] = "winit-software"
    with tempfile.TemporaryDirectory() as folder:
        if sys.platform == "darwin":
            check_macos_icon(binary, Path(folder))
        log = Path(folder) / "renderer.log"
        with log.open("wb") as output:
            app = subprocess.Popen([binary, "--data-directory", folder], cwd=folder, env=environment,
                                   stdout=output, stderr=subprocess.STDOUT)
        try:
            if sys.platform == "win32":
                script = f"$game = Get-Process -Id {app.pid} -ErrorAction Stop\n" + """
$deadline = [DateTime]::UtcNow.AddSeconds(45)
do {
    $game.Refresh()
    if ($game.HasExited) { throw "GameL10n exited with status $($game.ExitCode)" }
    if ($game.MainWindowHandle -ne [IntPtr]::Zero -and $game.MainWindowTitle -eq 'GameL10n') {
        Write-Output "GameL10n window $($game.MainWindowHandle)"
        exit 0
    }
    Start-Sleep -Milliseconds 500
} while ([DateTime]::UtcNow -lt $deadline)
throw 'Missing GameL10n window'
"""
                subprocess.run(["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", script],
                               check=True, timeout=60)
            elif sys.platform == "darwin":
                swift = """
import CoreGraphics
import Foundation
let pid = Int(CommandLine.arguments.last!)!
let deadline = Date().addingTimeInterval(45)
repeat {
    let windows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] ?? []
    for window in windows where window[kCGWindowOwnerPID as String] as? Int == pid {
        if let bounds = window[kCGWindowBounds as String] as? [String: CGFloat],
           (bounds["Width"] ?? 0) > 600, (bounds["Height"] ?? 0) > 300 {
            print("GameL10n window", bounds)
            exit(0)
        }
    }
    Thread.sleep(forTimeInterval: 0.5)
} while Date() < deadline
exit(1)
"""
                subprocess.run(["swift", "-", str(app.pid)], input=swift, text=True, check=True, timeout=90)
            else:
                deadline = time.monotonic() + 45
                while time.monotonic() < deadline and app.poll() is None:
                    window = subprocess.run(["xdotool", "search", "--all", "--onlyvisible", "--pid", str(app.pid),
                                             "--name", "^GameL10n$"], capture_output=True)
                    if window.returncode == 0:
                        print("GameL10n window", window.stdout.decode().strip())
                        break
                    time.sleep(0.5)
                else:
                    raise RuntimeError(f"Missing GameL10n window, process status {app.poll()}")
            wait_for_rendering(app, log, args.mode)
        finally:
            app.terminate()
            app.wait(timeout=10)
            print(log.read_text(encoding="utf-8", errors="replace"), end="")


if __name__ == "__main__":
    main()
