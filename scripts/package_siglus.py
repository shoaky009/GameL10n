"""Build the pinned Siglus library from the verified wheel and host glue."""
import argparse
from pathlib import Path
import hashlib
import json
import runpy
import subprocess
import sys
import tempfile
import zipfile

# The embedded Windows Python distribution omits the script directory.
sys.path.insert(0, str(Path(__file__).resolve().parent))
from package_galtransl import publish_library


ROOT = Path(__file__).resolve().parents[1]
PINS = ROOT / "third_party/engine-tools"
HOST = ROOT / "crates/engines/python/host.py"


def build_archive(manifest_path, destination):
    manifest = json.loads(manifest_path.read_bytes())
    wheel_hash, files = runpy.run_path(str(HOST))["siglus_library_files"](
        ROOT, manifest, manifest_path.parent)
    destination.mkdir(parents=True, exist_ok=True)
    target = destination / "library.zip"
    with tempfile.NamedTemporaryFile(dir=destination, delete=False) as output:
        staged = Path(output.name)
        output.close()
        try:
            with zipfile.ZipFile(staged, "w") as library:
                for name, content in sorted(files.items()):
                    info = zipfile.ZipInfo(name, date_time=(2000, 1, 1, 0, 0, 0))
                    info.create_system = 3
                    info.external_attr = 0o600 << 16
                    library.writestr(info, content, compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)
            subprocess.run([sys.executable, "-I", "-B", "-X", "utf8", "-c",
                            "import sys; sys.path.insert(0, sys.argv[1]); import gamel10n_siglus", str(staged)],
                           check=True)
            digest = hashlib.sha256(staged.read_bytes()).hexdigest()
            staged.replace(target)
        finally:
            staged.unlink(missing_ok=True)
    return dict(revision=digest[:40], sourceSha256=wheel_hash, librarySha256=digest, kind="siglus")


def prepare_upgrade(manifest_path, destination):
    pin = build_archive(manifest_path, destination)
    (destination / "pin.json").write_text(json.dumps(pin, indent=2) + "\n", encoding="utf-8")
    return pin


def build():
    temporary = ROOT / "target/tmp"
    temporary.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=temporary) as directory:
        candidate = Path(directory)
        prepare_upgrade(ROOT / "third_party/SiglusSSU/current.json", candidate)
        return publish_library(candidate, PINS / "siglus.json")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate", type=Path, help="wheel manifest beside the downloaded wheel")
    parser.add_argument("--output", type=Path, help="candidate directory")
    args = parser.parse_args()
    if bool(args.candidate) != bool(args.output):
        parser.error("--candidate and --output must be specified together")
    print(json.dumps(prepare_upgrade(args.candidate, args.output) if args.candidate else build()))
