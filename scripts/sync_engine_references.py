"""Check the registered engine reference versions and prepare upstream updates for review."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
from pathlib import Path
import re
import subprocess
from urllib.request import urlopen


ROOT = Path(__file__).resolve().parents[1]
REGISTRY = ROOT / "crates/engines/references/adaptation-sources.json"
OUTPUT = ROOT / "target/reference-updates"
GIT_URL = re.compile(r"https://github\.com/([^/]+/[^/]+)/(?:tree|blob)/([0-9a-f]{40})(?:/|$)")
PYPI_URL = re.compile(r"https://pypi\.org/project/([^/]+)/([^/]+)/")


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


def prepare_pypi(update):
    package, latest = update["name"], update["latest"]
    release = pypi_release(package)
    if release["info"]["version"] != latest:
        raise ValueError(f"{package} changed during the update check; rerun the command")
    folder = OUTPUT / "pypi" / package / latest
    folder.mkdir(parents=True, exist_ok=True)
    (folder / "release.json").write_text(json.dumps(release, ensure_ascii=False, indent=2), encoding="utf-8")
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
        with urlopen(artifact["url"], timeout=60) as response:
            content = response.read()
        if hashlib.sha256(content).hexdigest() != artifact["digests"]["sha256"]:
            raise ValueError(f"SHA-256 mismatch: {filename}")
        (folder / filename).write_bytes(content)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="only compare upstream versions")
    args = parser.parse_args()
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
        (OUTPUT / "versions.json").write_text(json.dumps(results, indent=2) + "\n", encoding="utf-8")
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
