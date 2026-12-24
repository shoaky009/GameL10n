#!/usr/bin/env python3
"""Build a relocatable GameL10n desktop application and CLI for the current Unix host."""
import argparse
import json
from pathlib import Path
import platform
import plistlib
import shutil
import subprocess
import sys
import tarfile
import tempfile

from prepare_tools import GAME_COMPONENTS, ROOT, RUNTIME


def copy_file(source, dest):
    dest.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, dest)
    dest.chmod(0o755 if source.stat().st_mode & 0o111 else 0o644)


def build_macos_icon(stage, destination):
    source = ROOT / "crates/desktop/assets/icon.png"
    iconset = stage / "GameL10n.iconset"
    iconset.mkdir()
    for size in (16, 32, 128, 256, 512):
        for scale, suffix in ((1, ""), (2, "@2x")):
            pixels = str(size * scale)
            output = iconset / f"icon_{size}x{size}{suffix}.png"
            # Fit the non-square artwork on a transparent square without stretching it.
            subprocess.run(["sips", "--resampleHeightWidthMax", pixels, "--padToHeightWidth",
                            pixels, pixels, source, "--out", output],
                           check=True, stdout=subprocess.DEVNULL)
    subprocess.run(["iconutil", "-c", "icns", iconset, "-o", destination], check=True)


def install_resources(dest, include_windows_payloads=False):
    def tool(name):
        copy_file(RUNTIME / name, dest / "tools" / name)

    runtime = json.loads((RUNTIME / "python/runtime.json").read_text())
    for name in ["runtime.json", *runtime["files"]]:
        tool(Path("python") / name)
    decoder = "libcapstone.dylib" if sys.platform == "darwin" else "libcapstone.so"
    for name in ("GameL10n.VnTextPatch", decoder, "sources.zip", "Capstone.LICENSE.TXT",
                 "VNTextPatch.LICENSE", "VNTextPatch.NOTICE.md"):
        tool(Path("vntextpatch") / name)
    if include_windows_payloads:
        for name in (*GAME_COMPONENTS, "addFont.dll", "KiriKiri-LICENSE.txt", "addFont-readme.txt"):
            tool(Path("adapter-components") / name)
    for name in ("gamel10n-glyph-rasterizer", "NotoSerifSC-VF.ttf", "NotoSerifSC-OFL.txt",
                 "GlyphRasterizer-LICENSES.txt"):
        tool(Path("glyphs") / name)
    tool("host/gamel10n-credentials")
    for name in ("current.json", "siglus.json"):
        pin = ROOT / "third_party/engine-tools" / name
        tool(Path("engine-tools") / pin.name)
        revision = json.loads(pin.read_text())["revision"]
        tool(Path("engine-tools/references") / revision / "library.zip")
    for path in (ROOT / "adapters").rglob("*"):
        if path.is_file() and path.suffix in (".py", ".txt"):
            copy_file(path, dest / path.relative_to(ROOT))
    for name in ("LICENSE", "THIRD-PARTY-NOTICES.md", "DISCLAIMER.md",
                 "third_party/cpui/LICENSE", "third_party/cpui/NOTICE"):
        copy_file(ROOT / name, dest / name)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--debug", action="store_true", help="package a debug build")
    parser.add_argument("--game-components", type=Path, help="Windows build's adapter-components directory")
    parser.add_argument("--dotnet", default="dotnet", help=".NET 10 SDK executable")
    args = parser.parse_args()
    if sys.platform not in ("darwin", "linux"):
        parser.error("Use scripts/publish.ps1 on Windows")
    prepare = [sys.executable, ROOT / "scripts/prepare_tools.py", "--dotnet", args.dotnet]
    if args.game_components:
        prepare.extend(["--game-components", args.game_components])
    subprocess.run(prepare, check=True)
    build = ["cargo", "build", "--locked", "-p", "gamel10n-core", "-p", "gamel10n-desktop"]
    if not args.debug:
        build.append("--release")
    subprocess.run(build, cwd=ROOT, check=True)
    cargo = json.loads(subprocess.check_output(["cargo", "metadata", "--no-deps", "--format-version", "1"], cwd=ROOT))
    version = next(p["version"] for p in cargo["packages"] if p["name"] == "gamel10n-desktop")
    binary = Path(cargo["target_directory"]) / ("debug" if args.debug else "release")
    mac = sys.platform == "darwin"
    artifacts = ROOT / "artifacts"
    artifacts.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=artifacts) as directory:
        stage = Path(directory)
        app = stage / ("GameL10n.app" if mac else "GameL10n")
        programs = app / "Contents/MacOS" if mac else app
        resources = app / "Contents/Resources" if mac else app
        copy_file(binary / "gamel10n-desktop", programs / "GameL10n")
        copy_file(binary / "gamel10n", programs / "GameL10n.Cli")
        install_resources(resources, args.game_components is not None)
        if mac:
            icon = resources / "GameL10n.icns"
            build_macos_icon(stage, icon)
            info = dict(CFBundleName="GameL10n", CFBundleIdentifier="io.github.shoaky009.GameL10n",
                        CFBundleExecutable="GameL10n", CFBundlePackageType="APPL", CFBundleIconFile=icon.name,
                        CFBundleShortVersionString=version, CFBundleVersion=version,
                        NSHighResolutionCapable=True)
            (app / "Contents/Info.plist").write_bytes(plistlib.dumps(info))
            subprocess.run(["codesign", "--force", "--sign", "-", programs / "GameL10n.Cli"], check=True)
            subprocess.run(["codesign", "--force", "--sign", "-", app], check=True)
            subprocess.run(["codesign", "--verify", "--strict", app], check=True)
        fixture = stage / "game"
        fixture.mkdir()
        (fixture / "script.rpy").write_text('label start:\n    "Package fixture."\n', encoding="utf-8")
        request = stage / "request.json"
        request.write_text(json.dumps(dict(protocolVersion=1, operation="extract", format="Renpy",
                                           sourceDirectory=str(fixture), resourceFiles=["script.rpy"])))
        reply = json.loads(subprocess.check_output([programs / "GameL10n.Cli", "tool", request], cwd=stage))
        if [u["sourceText"] for u in reply["extraction"]["units"]] != ["Package fixture."]:
            raise RuntimeError("The packaged parser failed to extract the sample dialogue")
        arch = {"arm64": "aarch64"}.get(platform.machine(), platform.machine())
        name = f"GameL10n-{'macos' if mac else 'linux'}-{arch}{'-debug' if args.debug else ''}.tar.gz"
        with tarfile.open(stage / name, "w:gz", compresslevel=6) as archive:
            archive.add(app, arcname=app.name)
        (stage / name).replace(artifacts / name)
        print(artifacts / name)


if __name__ == "__main__":
    main()
