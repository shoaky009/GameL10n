"""Verify the consistency of the vendored engine reference pins offline."""

import hashlib
import json
from pathlib import Path
import re


ROOT = Path(__file__).resolve().parents[1]
GALTRANSL_ROOT = "https://github.com/GalTransl/GalTransl-GalGameReverse-Skill/"
GALTRANSL_URL = re.compile(
    re.escape(GALTRANSL_ROOT) + r"(?:tree|blob)/([0-9a-f]{40})(?:/|$)"
)


def verify_hash(path, expected):
    with path.open("rb") as source:
        actual = hashlib.file_digest(source, "sha256").hexdigest()
    if actual != expected:
        raise ValueError(f"{path} SHA-256 mismatch: expected {expected}, got {actual}")


def verify(root=ROOT):
    pins_directory = root / "third_party/engine-tools"
    pins = {}
    pin_names = {"current.json", "siglus.json"}
    if {path.name for path in pins_directory.glob("*.json")} != pin_names:
        raise ValueError("Expected only current GalTransl and Siglus library pins")
    expected_archives = set()
    for name in sorted(pin_names):
        path = pins_directory / name
        pin = json.loads(path.read_bytes())
        revision = pin["revision"]
        if not re.fullmatch(r"[0-9a-f]{40}", revision):
            raise ValueError(f"{path} has an invalid library revision")
        archive = pins_directory / "references" / revision / "library.zip"
        verify_hash(archive, pin["librarySha256"])
        pins[path.name] = pin
        expected_archives.add(archive)
    if set((pins_directory / "references").glob("*/library.zip")) != expected_archives:
        raise ValueError("Expected only current engine library archives")

    registry_path = root / "crates/engines/references/adaptation-sources.json"
    registry = {entry["id"]: entry for entry in json.loads(registry_path.read_bytes())}

    galtransl_revision = pins["current.json"]["upstreamRevision"]
    primary = registry["galtransl"]["citation"]
    if not primary.startswith(GALTRANSL_ROOT):
        raise ValueError(f"Invalid GalTransl registry citation: {primary}")
    for entry in registry.values():
        for url in [entry["citation"], *entry.get("references", [])]:
            if url.startswith(GALTRANSL_ROOT):
                match = GALTRANSL_URL.match(url)
                if not match or match.group(1) != galtransl_revision:
                    raise ValueError(f"GalTransl registry URL disagrees with current.json: {url}")

    notice = (root / "third_party/VNTextPatch/NOTICE.md").read_text(encoding="utf-8")
    commit = re.search(r"\bcommit `([0-9a-f]{40})`", notice)
    if not commit:
        raise ValueError("VNTextPatch NOTICE.md is missing the vendored commit")
    if registry["vntextpatch"]["citation"] != f"https://github.com/rafael-vasconcellos/VNTextPatch-net8/tree/{commit.group(1)}":
        raise ValueError("VNTextPatch registry citation disagrees with NOTICE.md")

    wheel_directory = root / "third_party/SiglusSSU"
    wheel = json.loads((wheel_directory / "current.json").read_bytes())
    version = wheel["version"]
    filename = wheel["filename"]
    if registry["siglussu"]["citation"] != f"https://pypi.org/project/siglus-ssu/{version}/":
        raise ValueError("SiglusSSU registry citation disagrees with its current version")
    if Path(filename).name != filename or not filename.startswith(f"siglus_ssu-{version}-"):
        raise ValueError("SiglusSSU wheel filename disagrees with its current version")
    if wheel["url"].rsplit("/", 1)[-1] != filename:
        raise ValueError("SiglusSSU wheel URL disagrees with its filename")
    verify_hash(wheel_directory / filename, wheel["sha256"])
    if {path.name for path in wheel_directory.glob("siglus_ssu-*.whl")} != {filename}:
        raise ValueError("Expected only the current SiglusSSU wheel")
    if pins["siglus.json"]["sourceSha256"] != wheel["sha256"]:
        raise ValueError("SiglusSSU wheel hash disagrees with the current library pin")
    print("Engine reference pins verified.")


if __name__ == "__main__":
    try:
        verify()
    except (OSError, ValueError, KeyError, TypeError) as error:
        raise SystemExit(f"Engine reference verification failed: {error}")
