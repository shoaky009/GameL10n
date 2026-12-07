"""Build or prepare an upgrade of the GalTransl localization library."""
import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import re
import runpy
import shutil
import subprocess
import sys
import tarfile
import tempfile
from uuid import uuid4
import zipfile


ROOT = Path(__file__).resolve().parents[1]
PIN = ROOT / "third_party/engine-tools/current.json"
DIRECTORIES = {"python", "catalog", "engines", "guides", "provenance", "templates"}
ROOT_FILES = {"README.md", "SKILL.md", "LICENSE"}


def selected(name):
    directory, _, filename = name.partition("/")
    return (name in ROOT_FILES or directory in DIRECTORIES
            or (directory == "assets" and filename.lower().endswith(".md")))


# These modules open data relative to __file__ in the upstream checkout.
# The product imports them from library.zip, including in published adapters.
ZIP_EDITS = {
    "python/common/jis_substitution.py": [
        ('Path(__file__).with_name("jis_cn_jp.json").read_bytes()',
         'files("python.common").joinpath("jis_cn_jp.json").read_bytes()'),
        ('            raw = selected["path"].read_bytes()',
         '            if not selected["path"].is_file():\n'
         '                raise FormatError(f"{hook} runtime is not bundled with GameL10n. "'
         '\n                                  "Use --hook none or artifacts(include_hook=False) for mapping data.")\n'
         '            raw = selected["path"].read_bytes()')],
    "python/engines/yuris_ydg_workflow.py": [
        ('_small(Path(__file__).resolve().parents[1] / "common/jis_cn_jp.json", 1 << 20)',
         'files("python.common").joinpath("jis_cn_jp.json").read_bytes()')],
    "python/archives/kirikiri_senren.py": [
        ("Path(__file__).with_name('kirikiri_senren_cb.bin').read_bytes()",
         "files('python.archives').joinpath('kirikiri_senren_cb.bin').read_bytes()")],
    "python/detect.py": [
        ('        from python.common.source_catalog import load_formats\n', ''),
        ('load_formats(Path(__file__).resolve().parents[1] / "catalog" / "formats.json")',
         'json.loads((files("python").parent / "catalog/expanded-formats.json").read_bytes())'),
        ('skill_root = skill_root or Path(__file__).resolve().parents[1]',
         'skill_root = skill_root or files("python").parent')],
}


def zip_module(name, data):
    if name == "python/archives/unityfs.py":
        if hashlib.sha256(data).hexdigest() != "4b8feb2a78d5be6068b7f283d54a3a804e02898b184b6513c2b1e2779fba58e5":
            raise ValueError("Upstream UnityFS changed; update the shared UnityFS component first")
        return (ROOT / "third_party/GalGameReverse/unityfs.py").read_bytes()
    if name not in ZIP_EDITS:
        return data
    source = data.decode("utf-8")
    for old, new in [("from pathlib import Path", "from importlib.resources import files\nfrom pathlib import Path"),
                     *ZIP_EDITS[name]]:
        if source.count(old) != 1:
            raise ValueError(f"Upstream resource lookup changed in {name}: {old}")
        source = source.replace(old, new)
    return ("# GameL10n (2026-12-07): load bundled data from the pinned Python ZIP.\n" + source).encode()


def verify_adapter_contracts(library):
    tests = ROOT / "crates/engines/python"
    env = dict(os.environ, GAMEL10N_TEST_REFERENCE_LIBRARY=str(library.resolve()))
    # Test ZIP imports with the same CPython version used by published adapters.
    runtime = ROOT / "target/runtime/python"
    version = json.loads((ROOT / "third_party/python/distributions.json").read_bytes())["version"]
    python = runtime / ("python.exe" if os.name == "nt" else f"bin/python{version.rsplit('.', 1)[0]}")
    if not python.is_file():
        if sys.version_info[:2] != tuple(map(int, version.split(".")[:2])):
            raise RuntimeError("Prepare the project's portable Python interpreter before packaging")
        python = Path(sys.executable)
    for filename in ("test_artemis_pfs.py", "test_script_template.py", "test_eagls_script.py",
                     "test_unityfs_bundle.py", "test_indexed_archives.py"):
        if not (tests / filename).is_file():
            raise FileNotFoundError(tests / filename)
        subprocess.run([python, "-I", "-B", "-X", "utf8", "-m", "unittest",
                        "discover", "-s", str(tests), "-p", filename], check=True, env=env)


def build_library(upstream, revision, folder, expected_source=None):
    revision = subprocess.check_output(
        ["git", "-C", upstream, "rev-parse", "--verify", "--end-of-options", revision + "^{commit}"]
    ).decode().strip()
    # Match the source archive's canonical line endings and permission mask,
    # regardless of the host's Git configuration.
    source = subprocess.check_output(
        ["git", "-C", upstream, "-c", "core.autocrlf=input", "-c", "tar.umask=0002",
         "archive", "--format=tar", revision]
    )
    source_digest = hashlib.sha256(source).hexdigest()
    if expected_source is not None and source_digest != expected_source:
        raise ValueError("Upstream git archive differs from the pinned source")
    with tarfile.open(fileobj=io.BytesIO(source)) as archive:
        entries = {e.name: zip_module(e.name, archive.extractfile(e).read())
                   for e in archive if e.isfile() and selected(e.name)}
    required = set(ZIP_EDITS) | {"python/archives/unityfs.py"}
    missing = required - entries.keys()
    if missing:
        raise ValueError(f"Upstream resource modules missing: {', '.join(sorted(missing))}")
    decoder = folder / "source_catalog.py"
    decoder.write_bytes(entries["python/common/source_catalog.py"])
    expand = runpy.run_path(str(decoder))["expand_formats"]
    formats = expand(json.loads(entries["catalog/formats.json"]))
    entries["catalog/expanded-formats.json"] = json.dumps(formats, ensure_ascii=False,
                                                         separators=(",", ":")).encode()
    target = folder / "library.zip"
    with zipfile.ZipFile(target, "w") as library:
        for name, content in sorted(entries.items()):
            info = zipfile.ZipInfo(name)
            info.create_system = 3
            info.external_attr = 0o100644 << 16
            library.writestr(info, content, compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)
    verify_adapter_contracts(target)
    digest = hashlib.sha256(target.read_bytes()).hexdigest()
    return dict(revision=digest[:40], upstreamRevision=revision,
                sourceSha256=source_digest, librarySha256=digest)


def build(upstream, output):
    pin = json.loads(PIN.read_bytes())
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as folder:
        folder = Path(folder)
        result = build_library(upstream, pin["upstreamRevision"], folder, pin["sourceSha256"])
        # The final file inherits permissions from its destination directory.
        with tempfile.NamedTemporaryFile(dir=output.parent, delete=False) as pending:
            staged = Path(pending.name)
        try:
            shutil.copyfile(folder / "library.zip", staged)
            staged.replace(output)
        finally:
            staged.unlink(missing_ok=True)
    return result["librarySha256"]


def prepare_upgrade(upstream, revision, output):
    """Create a validated candidate library.zip and proposed pin.json."""
    if output.exists():
        raise FileExistsError(output)
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as folder:
        folder = Path(folder)
        pin = build_library(upstream, revision, folder)
        # Create the candidate directory with normal inherited permissions.
        staging = output.parent / f".{output.name}-{uuid4().hex}"
        staging.mkdir()
        try:
            shutil.copyfile(folder / "library.zip", staging / "library.zip")
            (staging / "pin.json").write_text(json.dumps(pin, indent=2) + "\n", encoding="utf-8")
            staging.rename(output)
        finally:
            if staging.exists():
                shutil.rmtree(staging)
    return pin


def write_atomic(path, contents):
    path.parent.mkdir(parents=True, exist_ok=True)
    staged = path.parent / f".{path.name}-{uuid4().hex}"
    try:
        staged.write_bytes(contents)
        staged.replace(path)
    finally:
        staged.unlink(missing_ok=True)


def publish_library(candidate_path, current_pin=PIN, expected_upstream=None, expected_source=None):
    """Publish a prepared library, reusing immutable versions and retaining the previous pin."""
    kind = "siglus" if current_pin.name == "siglus.json" else "galtransl"
    pin_bytes = (candidate_path / "pin.json").read_bytes()
    pin = json.loads(pin_bytes)
    if pin.get("kind", "galtransl") != kind:
        raise ValueError(f"Expected a {kind} candidate")
    for field in ("sourceSha256", "librarySha256"):
        if not re.fullmatch("[0-9a-f]{64}", pin.get(field, "")):
            raise ValueError(f"Invalid candidate {field}")
    if kind == "galtransl":
        if not re.fullmatch("[0-9a-f]{40}", pin.get("upstreamRevision", "")):
            raise ValueError("Invalid candidate upstreamRevision")
    if expected_upstream is not None and pin.get("upstreamRevision") != expected_upstream:
        raise ValueError("Candidate upstream revision differs from the requested update")
    if expected_source is not None and pin["sourceSha256"] != expected_source:
        raise ValueError("Candidate source hash differs from the requested update")
    library = (candidate_path / "library.zip").read_bytes()
    digest = hashlib.sha256(library).hexdigest()
    if digest != pin["librarySha256"] or pin.get("revision") != digest[:40]:
        raise ValueError("Candidate library hash differs from its pin")
    if not zipfile.is_zipfile(io.BytesIO(library)):
        raise ValueError("Candidate library is not a ZIP archive")

    root = current_pin.parent
    target = root / "references" / pin["revision"] / "library.zip"
    if target.is_file() and hashlib.sha256(target.read_bytes()).hexdigest() != digest:
        raise ValueError(f"Existing library differs from its fixed revision: {target}")
    if current_pin.is_file():
        previous_bytes = current_pin.read_bytes()
        previous = json.loads(previous_bytes)
        if not re.fullmatch("[0-9a-f]{40}", previous.get("revision", "")):
            raise ValueError("Invalid current library revision")
        if previous["revision"] != pin["revision"]:
            previous_library = root / "references" / previous["revision"] / "library.zip"
            if hashlib.sha256(previous_library.read_bytes()).hexdigest() != previous["librarySha256"]:
                raise ValueError(f"Previous library differs from its pin: {previous_library}")
            history = [json.loads(path.read_bytes()) for path in root.glob(f"{kind}-*.json")]
            matching = [item for item in history if item["revision"] == previous["revision"]]
            if any(item["librarySha256"] != previous["librarySha256"] for item in matching):
                raise ValueError("Previous revision has inconsistent history pins")
            if not matching:
                historical_pin = root / f"{kind}-{previous['revision']}.json"
                if historical_pin.exists():
                    raise ValueError(f"History pin already exists for another revision: {historical_pin}")
                write_atomic(historical_pin, previous_bytes)
    if not target.is_file():
        write_atomic(target, library)
    if not current_pin.is_file() or json.loads(current_pin.read_bytes()) != pin:
        write_atomic(current_pin, pin_bytes)
    return pin


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("upstream", type=Path, help="checkout containing the upstream commit in current.json")
    parser.add_argument("output", type=Path, help="destination library.zip, or new candidate directory with --upgrade")
    parser.add_argument("--upgrade", metavar="REVISION", help="prepare an upgrade from this upstream Git commit")
    args = parser.parse_args()
    if args.upgrade:
        print(json.dumps(prepare_upgrade(args.upstream, args.upgrade, args.output)))
    else:
        print(build(args.upstream, args.output))
