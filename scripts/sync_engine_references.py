"""Check the registered engine reference versions and prepare upstream updates for review."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
from urllib.request import urlopen

sys.path.insert(0, str(Path(__file__).resolve().parent))
from package_galtransl import prepare_upgrade as prepare_galtransl
from sync_vntextpatch import prepare_vntextpatch


ROOT = Path(__file__).resolve().parents[1]
REGISTRY = ROOT / "crates/engines/references/adaptation-sources.json"
OUTPUT = ROOT / "target/reference-updates"
GIT_URL = re.compile(r"https://github\.com/([^/]+/[^/]+)/(?:tree|blob)/([0-9a-f]{40})(?:/|$)")
PYPI_URL = re.compile(r"https://pypi\.org/project/([^/]+)/([^/]+)/")
GALTRANSL = "GalTransl/GalTransl-GalGameReverse-Skill"
VNTEXTPATCH = "rafael-vasconcellos/VNTextPatch-net8"
SIGLUS = "siglus-ssu"
PINS = ROOT / "third_party/engine-tools"
SNAPSHOTS = {
    "lifegpc/msg-tool": {"README.md": "msg-tool/README.md", "LICENSE": "msg-tool/msg-tool-LICENSE.txt"},
    "satan53x/SExtractor": {"README.md": "SExtractor/README.md", "LICENSE": "SExtractor/LICENSE",
                            "src/engine.ini": "SExtractor/engine.ini", "src/reg.yaml": "SExtractor/reg.yaml"},
    "arcusmaximus/KirikiriTools": {"README.md": "KirikiriTools/README.md", "LICENSE": "KirikiriTools/LICENSE"},
}


def write_json(path, data):
    path.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


def portable_python():
    version = json.loads((ROOT / "third_party/python/distributions.json").read_bytes())["version"]
    interpreter = ROOT / "target/runtime/python" / (
        "python.exe" if os.name == "nt" else f"bin/python{version.rsplit('.', 1)[0]}")
    if interpreter.is_file():
        return interpreter
    if sys.version_info[:2] == tuple(map(int, version.split(".")[:2])):
        return sys.executable
    raise RuntimeError("Prepare the portable Python runtime with scripts/prepare-tools.ps1 or scripts/prepare_tools.py")


def registered_versions():
    """Read primary and secondary citations without duplicating the registry's pins."""
    versions = {}
    for entry in json.loads(REGISTRY.read_bytes()):
        for url in [entry["citation"], *entry.get("references", [])]:
            match = GIT_URL.match(url)
            if match:
                repository, revision = match.groups()
                versions.setdefault(("git", repository), set()).add(revision)
                continue
            match = PYPI_URL.match(url)
            if match:
                package, version = match.groups()
                versions.setdefault(("pypi", package), set()).add(version)
    return versions


def git(*args):
    return subprocess.check_output(["git", *map(str, args)], encoding="utf-8", errors="replace", timeout=120).strip()


def pypi_release(package):
    with urlopen(f"https://pypi.org/pypi/{package}/json", timeout=30) as response:
        return json.load(response)


def check(key, pinned):
    kind, name = key
    if kind == "git":
        latest = git("ls-remote", f"https://github.com/{name}.git", "HEAD").split()[0]
    else:
        latest = pypi_release(name)["info"]["version"]
    return {"kind": kind, "name": name, "pinned": sorted(pinned), "latest": latest}


def prepare_git(update):
    name, latest = update["name"], update["latest"]
    folder = OUTPUT / "git" / name
    checkout = folder / "upstream.git"
    folder.mkdir(parents=True, exist_ok=True)
    if not checkout.is_dir():
        git("init", "--bare", checkout)
    repository = f"https://github.com/{name}.git"
    # Fetch both exact revisions to make the upstream delta available locally.
    for revision in sorted(set(update["pinned"]) | {latest}):
        git("-C", checkout, "fetch", "--no-tags", "--depth=1", repository, revision)
    for previous in update["pinned"]:
        if previous == latest:
            continue
        summary = git("-C", checkout, "diff", "--stat", previous, latest)
        (folder / f"{previous[:12]}-{latest[:12]}.txt").write_text(summary + "\n", encoding="utf-8")
    candidate = folder / latest
    candidate.mkdir(exist_ok=True)
    # Sources with copied reference files can be reviewed directly against third_party.
    for source, local in SNAPSHOTS.get(name, {}).items():
        dest = candidate / "third_party" / local
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_bytes(subprocess.check_output(["git", "-C", checkout, "show", f"{latest}:{source}"], timeout=120))
    if name == GALTRANSL:
        library = candidate / "library"
        if not (library / "pin.json").is_file():
            prepare_galtransl(checkout, latest, library)
    elif name == VNTEXTPATCH:
        previous, = update["pinned"]
        vendor = candidate / f"merge-{previous[:12]}"
        if not (vendor / "merge-report.json").is_file():
            report = prepare_vntextpatch(checkout, previous, latest, vendor)
        else:
            report = json.loads((vendor / "merge-report.json").read_bytes())
        print(f"  VNTextPatch: {len(report['changes'])} changes, {len(report['conflicts'])} conflicts ({vendor})")
    prepare_links(update, checkout, candidate)
    print(f"  Candidate: {candidate}")


def prepare_links(update, checkout, candidate):
    """Validate each fixed citation before proposing the new upstream revision."""
    links = {}
    for file in reference_documents():
        for url in re.findall(r'https://github\.com/[^\s)>\]"`]+', file.read_text(encoding="utf-8")):
            match = GIT_URL.match(url)
            if not match or match[1] != update["name"] or match[2] not in update["pinned"]:
                continue
            path = url[match.end():].split("#", 1)[0]
            if path:
                git("-C", checkout, "cat-file", "-e", f"{update['latest']}:{path}")
            links[url] = url.replace(match[2], update["latest"], 1)
    write_json(candidate / "references.json", links)


def reference_documents():
    for directory in (ROOT / "docs", ROOT / "llm", REGISTRY.parent):
        yield from directory.rglob("*.md")
    yield REGISTRY


def apply_update(name):
    """Install a reviewed candidate as the current reference library."""
    from package_galtransl import publish_library

    # The report records the versions against which the candidates were prepared.
    updates = json.loads((OUTPUT / "versions.json").read_bytes())
    update = next((item for item in updates if item["name"] == name), None)
    if update is None:
        raise ValueError(f"No prepared update for {name}")
    latest = update["latest"]
    current = registered_versions().get((update["kind"], name))
    if current == {latest}:
        print(f"{name} is already current")
        return
    if current != set(update["pinned"]):
        raise ValueError(f"{name} pins changed after preparation; rerun the update command")
    if name == VNTEXTPATCH:
        raise ValueError("Review the VNTextPatch merge candidate and rebuild its native worker before updating the citation")
    if update["kind"] == "git":
        candidate = OUTPUT / "git" / name / latest
        links = json.loads((candidate / "references.json").read_bytes())
        # Publication only changes the current pin after validating the candidate.
        if name == GALTRANSL:
            publish_library(candidate / "library", PINS / "current.json", expected_upstream=latest)
        for local in SNAPSHOTS.get(name, {}).values():
            shutil.copyfile(candidate / "third_party" / local, ROOT / "third_party" / local)
    elif name == SIGLUS:
        candidate = OUTPUT / "pypi" / name / latest
        manifest_path = candidate / "current.json"
        manifest = json.loads(manifest_path.read_bytes())
        wheel = candidate / manifest["filename"]
        pin = json.loads((candidate / "library/pin.json").read_bytes())
        if (manifest["version"] != latest or pin["sourceSha256"] != manifest["sha256"]
                or hashlib.sha256(wheel.read_bytes()).hexdigest() != manifest["sha256"]):
            raise ValueError("Siglus candidate wheel and library pins differ")
        publish_library(candidate / "library", PINS / "siglus.json", expected_source=manifest["sha256"])
        destination = ROOT / "third_party/SiglusSSU"
        shutil.copyfile(wheel, destination / wheel.name)
        shutil.copyfile(manifest_path, destination / "current.json")
        for obsolete in destination.glob("siglus_ssu-*.whl"):
            if obsolete.name != wheel.name:
                obsolete.unlink()
        links = {f"https://pypi.org/project/{name}/{previous}/": f"https://pypi.org/project/{name}/{latest}/"
                 for previous in update["pinned"]}
    else:
        raise ValueError(f"No publication procedure for {name}")
    for file in reference_documents():
        original = file.read_bytes()
        revised = original
        for old, new in links.items():
            revised = revised.replace(old.encode(), new.encode())
        if file == REGISTRY and name == "satan53x/SExtractor":
            for previous in update["pinned"]:
                pattern = rb'("commit"\s*:\s*")' + previous.encode() + rb'"'
                revised = re.sub(pattern, lambda match: match[1] + latest.encode() + b'"', revised)
        if revised != original:
            file.write_bytes(revised)
    print(f"Applied {name} {latest}")


def prepare_pypi(update):
    package, latest = update["name"], update["latest"]
    release = pypi_release(package)
    if release["info"]["version"] != latest:
        raise ValueError(f"{package} changed during the update check; rerun the command")
    folder = OUTPUT / "pypi" / package / latest
    folder.mkdir(parents=True, exist_ok=True)
    write_json(folder / "release.json", release)
    # Download wheels matching the tags of the vendored Windows Python package.
    normalized = package.replace("-", "_").lower()
    wheels = ROOT.glob(f"third_party/*/{normalized}-*.whl")
    tags = {wheel.name.split("-", 2)[2] for wheel in wheels}
    artifacts = [item for item in release["urls"]
                 if item["filename"].endswith(".whl") and item["filename"].split("-", 2)[2] in tags]
    if tags and not artifacts:
        raise ValueError(f"{package} {latest} has no wheel matching the vendored platform")
    for artifact in artifacts:
        filename = artifact["filename"]
        wheel = folder / filename
        if wheel.is_file() and hashlib.sha256(wheel.read_bytes()).hexdigest() == artifact["digests"]["sha256"]:
            continue
        with urlopen(artifact["url"], timeout=60) as response:
            content = response.read()
        if hashlib.sha256(content).hexdigest() != artifact["digests"]["sha256"]:
            raise ValueError(f"SHA-256 mismatch: {filename}")
        wheel.write_bytes(content)
    if package == SIGLUS:
        artifact, = artifacts
        manifest = folder / "current.json"
        write_json(manifest, dict(version=latest, filename=artifact["filename"],
                                  sha256=artifact["digests"]["sha256"], url=artifact["url"]))
        subprocess.run([portable_python(), "-B", "-X", "utf8", ROOT / "scripts/package_siglus.py",
                        "--candidate", manifest, "--output", folder / "library"], check=True)
        print(f"  Candidate: {folder}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--check", action="store_true", help="only compare upstream versions")
    mode.add_argument("--apply", metavar="SOURCE", help="install a reviewed candidate by registered repository or package name")
    mode.add_argument("--verify", action="store_true", help="verify installed archives and pins without network access")
    args = parser.parse_args()
    if args.verify:
        from verify_engine_references import verify
        verify()
        return 0
    if args.apply:
        try:
            apply_update(args.apply)
        except (OSError, ValueError, KeyError) as error:
            print(f"ERROR: {error}")
            return 1
        from verify_engine_references import verify
        verify()
        return 0
    versions = registered_versions()
    results = []
    failures = []
    with ThreadPoolExecutor(max_workers=8) as pool:
        checks = {key: pool.submit(check, key, pinned) for key, pinned in versions.items()}
        for key, future in checks.items():
            try:
                result = future.result()
            except Exception as error:
                failures.append(f"{key[1]}: {error}")
                continue
            results.append(result)
            pinned, latest = result["pinned"], result["latest"]
            status = "current" if pinned == [latest] else "update available"
            print(f"{result['name']:<48} {', '.join(value[:12] for value in pinned)} -> {latest[:12]}  {status}")
    if not args.check:
        OUTPUT.mkdir(parents=True, exist_ok=True)
        write_json(OUTPUT / "versions.json", results)
        for update in results:
            if update["pinned"] == [update["latest"]]:
                continue
            try:
                if update["kind"] == "git":
                    prepare_git(update)
                else:
                    prepare_pypi(update)
            except Exception as error:
                failures.append(f"{update['name']}: {error}")
        print(f"Prepared update candidates: {OUTPUT}")
    for failure in failures:
        print(f"ERROR: {failure}")
    return int(bool(failures))


if __name__ == "__main__":
    raise SystemExit(main())
