"""Build the pinned GalTransl localization library from a local upstream Git checkout."""
import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tarfile
import tempfile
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
    for filename in ("test_artemis_pfs.py", "test_script_template.py", "test_eagls_script.py",
                     "test_unityfs_bundle.py", "test_indexed_archives.py"):
        if not (tests / filename).is_file():
            raise FileNotFoundError(tests / filename)
        subprocess.run([sys.executable, "-I", "-B", "-X", "utf8", "-m", "unittest",
                        "discover", "-s", str(tests), "-p", filename], check=True, env=env)


def build(upstream, output):
    pin = json.loads(PIN.read_bytes())
    source = subprocess.check_output(["git", "-C", upstream, "archive", "--format=tar", pin["upstreamRevision"]])
    if hashlib.sha256(source).hexdigest() != pin["sourceSha256"]:
        raise ValueError("Upstream git archive differs from the pinned source")
    with tarfile.open(fileobj=io.BytesIO(source)) as archive:
        entries = {e.name: zip_module(e.name, archive.extractfile(e).read())
                   for e in archive if e.isfile() and selected(e.name)}
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as folder:
        decoder = Path(folder) / "source_catalog.py"
        decoder.write_bytes(entries["python/common/source_catalog.py"])
        expand = runpy.run_path(str(decoder))["expand_formats"]
        formats = expand(json.loads(entries["catalog/formats.json"]))
        entries["catalog/expanded-formats.json"] = json.dumps(formats, ensure_ascii=False,
                                                             separators=(",", ":")).encode()
        target = Path(folder) / "library.zip"
        with zipfile.ZipFile(target, "w") as library:
            for name, content in sorted(entries.items()):
                info = zipfile.ZipInfo(name)
                info.create_system = 3
                info.external_attr = 0o100644 << 16
                library.writestr(info, content, compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)
        verify_adapter_contracts(target)
        digest = hashlib.sha256(target.read_bytes()).hexdigest()
        target.replace(output)
    return digest


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("upstream", type=Path, help="checkout containing the upstream commit in current.json")
    parser.add_argument("output", type=Path, help="destination library.zip")
    args = parser.parse_args()
    print(build(args.upstream, args.output))
