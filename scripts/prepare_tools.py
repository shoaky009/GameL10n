#!/usr/bin/env python3
"""Prepare native host tools on Linux and macOS."""
import argparse
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import urllib.request

from prepare_python import ROOT, digest

RUNTIME = ROOT / "target/runtime"
GAME_COMPONENTS = (
    "QlieLauncher.exe",
    "GameL10n.FontBridge.dll",
    "GameL10n.FontBridge.LICENSE",
    "GameL10n.GdiBridge.dll",
    "GameL10n.GdiBridge.LICENSE",
)


def download(url, destination, expected):
    if destination.is_file() and digest(destination) == expected:
        return
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=destination.parent) as folder:
        staged = Path(folder) / destination.name
        with urllib.request.urlopen(url, timeout=120) as response, staged.open("wb") as stream:
            shutil.copyfileobj(response, stream)
        if digest(staged) != expected:
            raise ValueError(f"Unexpected SHA-256 for {destination.name}")
        staged.replace(destination)


def prepare_game_components(source):
    output = RUNTIME / "adapter-components"
    output.mkdir(exist_ok=True)
    for name in GAME_COMPONENTS:
        shutil.copy2(source / name, output / name)
    for name in ("addFont.dll", "KiriKiri-LICENSE.txt", "addFont-readme.txt"):
        shutil.copy2(ROOT / "third_party/krkr2-addfont" / name, output / name)


def build_component(project, directory, name):
    target = ROOT / "target" / directory
    subprocess.run(["cargo", "build", "--release", "--locked", "--manifest-path",
                    ROOT / "tools" / project / "Cargo.toml", "--target-dir", target], check=True)
    return target / "release" / name


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dotnet", default="dotnet", help=".NET 10 SDK executable")
    parser.add_argument("--game-components", type=Path,
                        help="use QlieLauncher and FontBridge from a Windows prepare-tools build")
    args = parser.parse_args()
    if sys.platform not in ("linux", "darwin"):
        parser.error("On Windows use scripts/prepare-tools.ps1")
    subprocess.run([sys.executable, ROOT / "scripts/prepare_python.py"], check=True)
    python = RUNTIME / "python/bin/python3.14"
    subprocess.run([python, "-I", ROOT / "scripts/build_vntextpatch.py", "--dotnet", args.dotnet],
                   check=True)
    glyphs = RUNTIME / "glyphs"
    glyphs.mkdir(exist_ok=True)
    shutil.copy2(build_component("GameL10n.GlyphRasterizer", "glyph-rasterizer",
                                 "gamel10n-glyph-rasterizer"), glyphs)
    shutil.copy2(ROOT / "third_party/glyph-rasterizer/GlyphRasterizer-LICENSES.txt", glyphs)
    pins = json.loads((ROOT / "third_party/qlie-fonts/sources.json").read_text())
    for name in ("NotoSerifSC-VF.ttf", "NotoSerifSC-OFL.txt"):
        pin = pins["files"][name]
        download(f"{pins['rawBaseUrl']}/{pins['revision']}/{pin['path']}", glyphs / name, pin["sha256"])
    (RUNTIME / "host").mkdir(exist_ok=True)
    shutil.copy2(build_component("GameL10n.Credentials", "credentials", "gamel10n-credentials"),
                 RUNTIME / "host")
    if args.game_components:
        prepare_game_components(args.game_components)


if __name__ == "__main__":
    main()
