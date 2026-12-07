"""Prepare the pinned Unix CPython interpreter and shared engine resources."""
import argparse
import hashlib
import json
from pathlib import Path
import platform
import shutil
import subprocess
import tarfile
import tempfile
import urllib.request
import zipfile

ROOT = Path(__file__).resolve().parents[1]
PINS = json.loads((ROOT / "third_party/python/distributions.json").read_text())


def digest(path):
    with path.open("rb") as stream:
        hasher = hashlib.sha256()
        for block in iter(lambda: stream.read(1 << 20), b""):
            hasher.update(block)
        return hasher.hexdigest()


def obtain(archive, target):
    name = f"cpython-{PINS['version']}+{PINS['release']}-{target}-install_only_stripped.tar.gz"
    expected = PINS["archives"][target]
    if archive is None:
        archive = ROOT / "target/downloads" / name
        if not archive.is_file():
            archive.parent.mkdir(parents=True, exist_ok=True)
            url = f"{PINS['repository']}/releases/download/{PINS['release']}/{name}"
            with tempfile.TemporaryDirectory(dir=archive.parent) as folder:
                downloaded = Path(folder) / name
                with urllib.request.urlopen(url, timeout=120) as body, downloaded.open("wb") as out:
                    shutil.copyfileobj(body, out)
                if digest(downloaded) != expected:
                    raise ValueError("Downloaded Python archive has an unexpected SHA-256")
                downloaded.replace(archive)
            return archive
    if digest(archive) != expected:
        raise ValueError(f"Python archive has an unexpected SHA-256: {archive}")
    return archive


def install_python(archive, runtime, target):
    version = PINS["version"]
    major_minor = ".".join(version.split(".")[:2])
    executable = f"bin/python{major_minor}"
    stdlib = Path(f"lib/python{major_minor}")
    stdlib_zip = f"lib/python{major_minor.replace('.', '')}.zip"
    python = runtime / "python"
    manifest = python / "runtime.json"
    if manifest.is_file():
        previous = json.loads(manifest.read_text())
        if previous.get("archiveSha256") == PINS["archives"][target]:
            files = previous["files"]
            if (executable in files and stdlib_zip in files
                    and all((python / key).is_file() and digest(python / key) == value
                            for key, value in files.items())):
                return
    with tempfile.TemporaryDirectory(dir=runtime) as folder:
        staged = Path(folder) / "python"
        (staged / "lib").mkdir(parents=True)
        files = {}
        # CPython searches lib/pythonXY.zip first. The ZIP pins source modules together
        # and zipimport cannot read a stray __pycache__ entry from beside them.
        with tarfile.open(archive, "r:gz") as source, zipfile.ZipFile(staged / stdlib_zip, "w") as modules:
            for entry in source.getmembers():
                path = Path(entry.name)
                if (path.is_absolute() or ".." in path.parts or path.parts[:1] != ("python",)):
                    raise ValueError(f"Invalid interpreter archive path: {entry.name}")
                relative = path.relative_to("python")
                # The upstream interpreter regenerates timestamped bytecode caches on first use.
                if relative.suffix == ".pyc":
                    continue
                # Keep the interpreter, its libraries, standard modules, and their licenses.
                if entry.isdir() or not (relative.as_posix() == executable or relative.parts[:1] == ("lib",)):
                    continue
                if not (entry.isfile() or entry.issym() or entry.islnk()):
                    raise ValueError(f"Unsupported interpreter archive entry: {entry.name}")
                if relative.is_relative_to(stdlib):
                    member = relative.relative_to(stdlib)
                    if member.parts[0] == "site-packages":
                        continue
                    if (member.parts[0] != "lib-dynload" and not member.parts[0].startswith("config-")
                            and member.name != "LICENSE.txt"):
                        with source.extractfile(entry) as reader:
                            modules.writestr(zipfile.ZipInfo(member.as_posix()), reader.read())
                        continue
                dest = staged / relative
                dest.parent.mkdir(parents=True, exist_ok=True)
                # Runtime file verification accepts regular files; materialize library aliases.
                with source.extractfile(entry) as reader, dest.open("xb") as out:
                    shutil.copyfileobj(reader, out)
                dest.chmod(entry.mode & 0o755)
                files[relative.as_posix()] = digest(dest)
        files[stdlib_zip] = digest(staged / stdlib_zip)
        result = subprocess.check_output([staged / executable, "-I", "-B", "-c",
                                          "import platform,ssl,sqlite3,zlib;print(platform.python_version())"],
                                         text=True).strip()
        if result != version:
            raise ValueError(f"Expected CPython {version}, found {result}")
        data = dict(archiveSha256=PINS["archives"][target], files=files)
        (staged / "runtime.json").write_text(json.dumps(data, sort_keys=True) + "\n")
        old = Path(folder) / "previous"
        if python.exists():
            python.rename(old)
        try:
            staged.rename(python)
        except OSError:
            if old.exists():
                old.rename(python)
            raise


def prepare_resources(runtime):
    root = ROOT / "third_party/engine-tools"
    dest = runtime / "engine-tools"
    pin_names = ("current.json", "siglus.json")
    expected = set()
    for name in pin_names:
        pin = root / name
        data = json.loads(pin.read_text())
        relative = Path("references") / data["revision"] / "library.zip"
        if digest(root / relative) != data["librarySha256"]:
            raise ValueError(f"Engine library hash differs from {pin.name}")
        (dest / relative).parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(root / relative, dest / relative)
        shutil.copy2(pin, dest / pin.name)
        expected.add(dest / relative)
    for pin in dest.glob("*.json"):
        if pin.name not in pin_names:
            pin.unlink()
    for archive in (dest / "references").glob("*/library.zip"):
        if archive not in expected:
            archive.unlink()
            if not any(archive.parent.iterdir()):
                archive.parent.rmdir()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archive", type=Path, help="use a downloaded, hash-verified Python archive")
    args = parser.parse_args()
    system = {"Linux": "unknown-linux-gnu", "Darwin": "apple-darwin"}.get(platform.system())
    arch = {"arm64": "aarch64"}.get(platform.machine(), platform.machine())
    target = f"{arch}-{system}"
    if target not in PINS["archives"]:
        parser.error(f"Unsupported host: {platform.system()} {arch}")
    runtime = ROOT / "target/runtime"
    runtime.mkdir(parents=True, exist_ok=True)
    import fcntl
    with (ROOT / "target/prepare-python.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        install_python(obtain(args.archive, target), runtime, target)
        prepare_resources(runtime)


if __name__ == "__main__":
    main()
