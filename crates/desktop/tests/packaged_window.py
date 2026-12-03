"""Check that a packaged desktop process presents its main window in a GUI session."""
import argparse
from pathlib import Path
import subprocess
import sys
import tempfile
import time


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("application", type=Path)
    args = parser.parse_args()
    binary = args.application.resolve()
    with tempfile.TemporaryDirectory() as folder:
        app = subprocess.Popen([binary, "--data-directory", folder], cwd=folder)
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
                        return
                    time.sleep(0.5)
                raise RuntimeError(f"Missing GameL10n window, process status {app.poll()}")
        finally:
            app.terminate()
            app.wait(timeout=10)


if __name__ == "__main__":
    main()
