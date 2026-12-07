"""Prepare a VNTextPatch source update while retaining GameL10n's local edits."""

import argparse
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
from uuid import uuid4


VENDOR = Path(__file__).resolve().parents[1] / "third_party/VNTextPatch"
UPSTREAM_PREFIX = "VNTextPatch.Shared/"


def git(checkout, *args):
    return subprocess.check_output(
        ["git", "-C", str(checkout), *args], timeout=120
    )


def upstream_files(checkout, revision):
    files = {}
    entries = git(checkout, "ls-tree", "-r", "-z", revision, "LICENSE", "VNTextPatch.Shared")
    for entry in entries.split(b"\0"):
        if not entry:
            continue
        metadata, upstream_path = entry.decode("utf-8").split("\t", 1)
        mode, kind, object_id = metadata.split()
        if kind != "blob" or not mode.startswith("100"):
            continue
        if upstream_path == "LICENSE":
            files["LICENSE"] = object_id
        elif upstream_path.startswith(UPSTREAM_PREFIX) and upstream_path.endswith(".cs"):
            files[upstream_path.removeprefix(UPSTREAM_PREFIX)] = object_id
    return files


def read_blob(checkout, object_id):
    if object_id is None:
        return None
    return git(checkout, "cat-file", "blob", object_id).replace(b"\r\n", b"\n")


def merge_file(local, previous, latest, scratch):
    inputs = [scratch / name for name in ("local", "previous", "latest")]
    for path, content in zip(inputs, (local, previous, latest)):
        path.write_bytes(content)
    result = subprocess.run(
        ["git", "merge-file", "--stdout", "--diff3",
         "-L", "GameL10n", "-L", "previous upstream", "-L", "latest upstream",
         *map(str, inputs)],
        capture_output=True, timeout=30,
    )
    if not 0 <= result.returncode <= 127:
        raise RuntimeError(result.stderr.decode("utf-8", errors="replace"))
    status = "merged" if result.returncode == 0 else "conflict"
    return result.stdout, status


def prepare_vntextpatch(checkout, previous, latest, output, vendor=VENDOR, include=()):
    """Merge mapped parser sources into output/vendor and record review items."""
    if not vendor.is_dir():
        raise FileNotFoundError(vendor)
    if output.resolve().is_relative_to(vendor.resolve()):
        raise ValueError("Candidate directory must be outside the vendor source tree")
    if output.exists():
        raise FileExistsError(output)
    previous = git(checkout, "rev-parse", "--verify", "--end-of-options",
                   previous + "^{commit}").decode().strip()
    latest = git(checkout, "rev-parse", "--verify", "--end-of-options",
                 latest + "^{commit}").decode().strip()
    old_files = upstream_files(checkout, previous)
    new_files = upstream_files(checkout, latest)
    local_files = {path.relative_to(vendor).as_posix()
                   for path in vendor.rglob("*.cs")}
    local_files.add("LICENSE")
    includes = set(include)
    unknown = includes - new_files.keys()
    if unknown:
        raise ValueError(f"Unknown upstream source paths: {', '.join(sorted(unknown))}")

    output.parent.mkdir(parents=True, exist_ok=True)
    changes = []
    with tempfile.TemporaryDirectory(prefix="vntextpatch-", dir=output.parent) as temporary:
        scratch = Path(temporary)
        candidate = scratch / "candidate"
        shutil.copytree(vendor, candidate / "vendor")
        for name in sorted(local_files | includes):
            old_id = old_files.get(name)
            new_id = new_files.get(name)
            if old_id == new_id and name in local_files:
                continue
            target = candidate / "vendor" / name
            old_content = read_blob(checkout, old_id)
            new_content = read_blob(checkout, new_id)
            local_content = target.read_bytes().replace(b"\r\n", b"\n") if target.is_file() else None

            if local_content is None:
                # Additional upstream files are admitted by explicit relative path.
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(new_content)
                status = "added"
            elif new_content is None:
                status = "delete-conflict"
                if local_content == old_content:
                    target.unlink()
                    status = "deleted"
            elif local_content == new_content:
                status = "already-updated"
            elif local_content == old_content:
                target.write_bytes(new_content)
                status = "updated"
            else:
                merged, status = merge_file(local_content, old_content or b"", new_content, scratch)
                target.write_bytes(merged)
            changes.append({"path": name, "status": status})

        report = {
            "previous": previous,
            "latest": latest,
            "changes": changes,
            "conflicts": [item["path"] for item in changes if item["status"].endswith("conflict")],
            "newUpstreamFiles": sorted(new_files.keys() - old_files.keys() - local_files - includes),
            "otherUpstreamChanges": sorted(name for name in old_files.keys() | new_files.keys()
                                          if name not in local_files | includes
                                          and old_files.get(name) != new_files.get(name)
                                          and name in old_files),
        }
        (candidate / "merge-report.json").write_text(
            json.dumps(report, indent=2) + "\n", encoding="utf-8"
        )
        # Copy out of the private temporary directory before publishing the
        # candidate so the files inherit the destination's permissions.
        staging = output.parent / f".{output.name}-{uuid4().hex}"
        try:
            shutil.copytree(candidate, staging, copy_function=shutil.copyfile)
            staging.rename(output)
        finally:
            if staging.exists():
                shutil.rmtree(staging)
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("checkout", type=Path, help="Git checkout or bare repository containing both revisions")
    parser.add_argument("previous", help="Previously vendored commit")
    parser.add_argument("latest", help="New upstream commit")
    parser.add_argument("output", type=Path, help="New candidate directory")
    parser.add_argument("--vendor", type=Path, default=VENDOR, help="Current vendored source directory")
    parser.add_argument("--include", action="append", default=[], metavar="PATH",
                        help="Admit a new file relative to VNTextPatch.Shared")
    args = parser.parse_args()
    report = prepare_vntextpatch(args.checkout, args.previous, args.latest, args.output,
                                 args.vendor, args.include)
    print(f"Candidate: {args.output} ({len(report['changes'])} changes, {len(report['conflicts'])} conflicts)")


if __name__ == "__main__":
    main()
