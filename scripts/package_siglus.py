"""Build the pinned Siglus library from the verified wheel and host glue."""
from pathlib import Path
import hashlib
import json
import runpy
import shutil
import tempfile
import zipfile


ROOT = Path(__file__).resolve().parents[1]
PINS = ROOT / "third_party/engine-tools"
HOST = ROOT / "crates/engines/python/host.py"


def build():
    wheel_hash, files = runpy.run_path(str(HOST))["siglus_library_files"](ROOT)
    temporary = ROOT / "target/tmp"
    temporary.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=temporary) as directory:
        archive = Path(directory) / "library.zip"
        with zipfile.ZipFile(archive, "w") as library:
            for name, content in sorted(files.items()):
                info = zipfile.ZipInfo(name, date_time=(2000, 1, 1, 0, 0, 0))
                info.create_system = 3
                info.external_attr = 0o600 << 16
                library.writestr(info, content, compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        target = PINS / "references" / digest[:40] / "library.zip"
        target.parent.mkdir(parents=True, exist_ok=True)
        # Create the output in its own directory so Windows inherits the
        # repository's file permissions instead of the private temp directory's.
        with tempfile.NamedTemporaryFile(dir=target.parent, delete=False) as output:
            staged = Path(output.name)
            try:
                with archive.open("rb") as source:
                    shutil.copyfileobj(source, output)
                output.close()
                staged.replace(target)
            finally:
                staged.unlink(missing_ok=True)
    pin = dict(revision=digest[:40], sourceSha256=wheel_hash, librarySha256=digest, kind="siglus")
    current = PINS / "siglus.json"
    if current.is_file():
        previous = json.loads(current.read_bytes())
        revision = previous["revision"]
        if revision != pin["revision"] and not any(
            json.loads(path.read_bytes())["revision"] == revision
            for path in PINS.glob("siglus-*.json")
        ):
            (PINS / f"siglus-{revision}.json").write_bytes(current.read_bytes())
    current.write_text(json.dumps(pin, separators=(",", ":")) + "\n", encoding="utf-8")
    return pin


if __name__ == "__main__":
    print(json.dumps(build()))
