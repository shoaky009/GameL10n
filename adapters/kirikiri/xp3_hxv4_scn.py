"""Composable CLI v1 runtime and inspection helper for KiriKiri Hxv4 + PSB SCN archives.

Combines the shared reference library's kirikiri_hxv4* modules with xp3_adler,
xp3_hxv4_patch, kirikiri_scn_text, kirikiri_scn_parallel, and validation_units
so Hxv4 adapters only need to configure archive/directory selection or optional
font/patch hooks without duplicating index auth, decryption, or append-only
rebuilding logic. No game-specific keys, hashes, or filenames live here.
"""
import hashlib
import json
from pathlib import Path
import shutil
import struct
import sys
import traceback
import zlib

if __package__ == "adapters.kirikiri":
    from ..components.gamel10n_host import write_response
    from ..components.validation_units import run_with_validation_context
    from . import xp3_adler as xp3
    from . import xp3_hxv4_patch as hx_patch
    from .kirikiri_scn_parallel import map_scene_tasks
    from .kirikiri_scn_text import SceneText, tokens
    from .xp3_hnfn import MissingProbeRange, ProbeReader
elif __package__:
    from . import xp3_adler as xp3
    from . import xp3_hxv4_patch as hx_patch
    from .gamel10n_host import write_response
    from .kirikiri_scn_parallel import map_scene_tasks
    from .kirikiri_scn_text import SceneText, tokens
    from .validation_units import run_with_validation_context
    from .xp3_hnfn import MissingProbeRange, ProbeReader
else:
    _DIR = Path(__file__).resolve().parent
    sys.path.insert(0, str(_DIR))
    _REPO_ROOT = _DIR.parent.parent
    if (_REPO_ROOT / "adapters" / "components").is_dir():
        sys.path.insert(0, str(_REPO_ROOT))
        from adapters.components.gamel10n_host import write_response
        from adapters.components.validation_units import run_with_validation_context
    else:
        from gamel10n_host import write_response
        try:
            from validation_units import run_with_validation_context
        except ImportError:
            run_with_validation_context = None
    from kirikiri_scn_parallel import map_scene_tasks
    from kirikiri_scn_text import SceneText, tokens
    import xp3_adler as xp3
    import xp3_hxv4_patch as hx_patch
    from xp3_hnfn import MissingProbeRange, ProbeReader

from python.archives.kirikiri_hxv4 import derive, name_hash, path_hash, read_index
from python.archives.kirikiri_hxv4_payload import Cipher, build_flat_patch, read_member
from python.archives.kirikiri_hxv4_static import candidates as static_key_candidates
from python.engines.kirikiri_hxv4_text import unwrap as unwrap_script, wrap as wrap_script

XP3_MAGIC = xp3.MAGIC
PSB_MAGIC = b"PSB\0"
MDF_MAGIC = b"mdf\0"
DEFAULT_DOMAIN = "xp3hnp"
DEFAULT_SCENE_DIRECTORIES = ("scn/", "scenario/", "")
KNOWN_INSPECT_DIRECTORIES = (
    "",
    "scn/",
    "scenario/",
    "font/",
    "system/",
    "main/",
    "data/",
    "image/",
    "bgimage/",
    "fgimage/",
    "evimage/",
    "voice/",
    "sound/",
    "bgm/",
    "video/",
)
FONT_MANIFEST_NAMES = ("embfontlist.tjs", "deffontmap.tjs", "FontAlias.tjs")
MAX_EXE_BYTES = 32 << 20
MAX_MEMBER_BYTES = 32 << 20
MAX_VALIDATION_ISSUES = 64


def _safe_path(root, relative):
    root = Path(root).resolve()
    target = (root / relative).resolve()
    if not target.is_relative_to(root):
        raise ValueError(f"路径越界：{relative}")
    return target


def _checked_executable(directory, exe):
    path = _safe_path(directory, exe)
    if path.stat().st_size > MAX_EXE_BYTES:
        raise ValueError(f"EXE 超出静态扫描预算：{exe}")
    return path


def _file_sha256(path):
    digest = hashlib.sha256()
    with Path(path).open("rb") as stream:
        while True:
            chunk = stream.read(1 << 20)
            if not chunk:
                break
            digest.update(chunk)
    return digest.hexdigest()


def _has_hxv4_index(stream):
    raw_index = xp3.read_index_data(stream)[0]
    return any(tag == b"Hxv4" for tag, _ in xp3._chunks(raw_index))


def derive_archive_keys(archive_path, exe_path, *, key_packages=None):
    """Derive and authenticate the unique Hxv4 key package for one archive and EXE."""
    archive_path = Path(archive_path)
    exe_path = Path(exe_path)
    if key_packages is None:
        if exe_path.stat().st_size > MAX_EXE_BYTES:
            raise ValueError(f"EXE 超出静态扫描预算：{exe_path.name}")
        key_packages = static_key_candidates(exe_path.read_bytes())
    accepted = {}
    for package in key_packages:
        try:
            keys = derive(package)
            with archive_path.open("rb") as stream:
                index = read_index(stream, keys)
        except (ValueError, UnicodeError, KeyError, struct.error, zlib.error):
            continue
        fingerprint = json.dumps(package, sort_keys=True)
        accepted[fingerprint] = (package, keys, index)
    if len(accepted) != 1:
        raise ValueError(
            f"无法为 {archive_path.name} 与 {exe_path.name} 唯一验证 Hxv4 静态密钥"
            f"（命中 {len(accepted)} 组候选）。"
        )
    return next(iter(accepted.values()))


def unit_id(archive, member_id, path):
    return f"{archive}:{member_id}/{path}"


def unit_locator(member_id, path):
    return f"{member_id}/{path}"


def make_unit(archive, entry, field):
    path, text, kind, _ = field
    locator = unit_locator(entry["id"], path)
    row = dict(
        id=unit_id(archive, entry["id"], path),
        resourcePath=archive,
        locator=locator,
        sourceText=text,
        context="",
        speaker=None,
        kind=kind,
    )
    found = tokens(text)
    if found:
        row["protectedTokens"] = found
    return row


def parse_unit_id(identifier):
    if not isinstance(identifier, str):
        raise ValueError("invalid unit ID type")
    archive, sep, locator = identifier.partition(":")
    if not sep or not archive:
        raise ValueError(f"无效的 Hxv4 文本 ID：unitId={json.dumps(identifier, ensure_ascii=False)}")
    member_text, slash, path = locator.partition("/")
    if not slash or not member_text.isdigit() or not path:
        raise ValueError(f"无效的 Hxv4 文本 ID：unitId={json.dumps(identifier, ensure_ascii=False)}")
    return archive, int(member_text), path


def load_translations(request):
    if request.get("translationsFile"):
        return json.loads(Path(request["translationsFile"]).read_text(encoding="utf-8"))
    return dict(request.get("translations", {}))


def _scene_extract_task(task):
    archive, entry, raw_bytes, scene_options = task
    try:
        payload, wrapper = unwrap_script(raw_bytes, MAX_MEMBER_BYTES)
    except (ValueError, zlib.error):
        return archive, entry, None, [], 0
    if not payload.startswith(PSB_MAGIC):
        return archive, entry, None, [], 0
    scene = SceneText.try_open(payload, **(scene_options or {}))
    if scene is None:
        return archive, entry, None, [], 0
    fields = [(path, text, kind, tokens(text)) for path, text, kind, _ in scene.fields]
    return archive, entry, wrapper, fields, len(scene.skipped_fields)


def _scene_rebuild_task(task):
    archive, entry, raw_bytes, edits, scene_options = task
    payload, wrapper = unwrap_script(raw_bytes, MAX_MEMBER_BYTES)
    if not payload.startswith(PSB_MAGIC):
        bad_path = next(iter(edits))
        uid = unit_id(archive, entry["id"], bad_path)
        raise ValueError(f"目标成员不是 PSB 场景脚本：unitId={json.dumps(uid, ensure_ascii=False)}")
    scene = SceneText.try_open(payload, **(scene_options or {}))
    if scene is None:
        bad_path = next(iter(edits))
        uid = unit_id(archive, entry["id"], bad_path)
        raise ValueError(f"目标成员不是受支持的场景脚本：unitId={json.dumps(uid, ensure_ascii=False)}")
    unknown = set(edits) - scene.routes.keys()
    if unknown:
        bad_path = sorted(unknown)[0]
        uid = unit_id(archive, entry["id"], bad_path)
        raise ValueError(f"未知场景文本定位符：unitId={json.dumps(uid, ensure_ascii=False)}")
    rebuilt = scene.build(edits)
    if rebuilt is None:
        return archive, entry, None
    return archive, entry, wrap_script(rebuilt, wrapper)


def rebuild_append_only(source_path, output_path, keys, changes):
    """Stream original Hxv4 archive and append modified members + rebuilt index."""
    source_path = Path(source_path)
    output_path = Path(output_path)
    output_path.parent.mkdir(parents=True, exist_ok=True)
    if not changes:
        shutil.copyfile(source_path, output_path)
        return
    cipher = Cipher(keys)
    with source_path.open("rb") as old, output_path.open("w+b") as out:
        index, _size, header_end, _, _ = xp3.read_index_data(old)
        old.seek(0)
        shutil.copyfileobj(old, out)
        replacements = {}
        for alias, (entry, data) in changes.items():
            packed = zlib.compress(cipher.transform(data, entry))
            offset = out.tell()
            out.write(packed)
            replacements[alias] = (
                len(data),
                len(packed),
                offset,
                zlib.adler32(data) & 0xFFFFFFFF,
            )

        def chunk(tag, body):
            return tag + struct.pack("<Q", len(body)) + body

        records = []
        for tag, body in xp3._chunks(index):
            if tag == b"File":
                fields = list(xp3._chunks(body))
                info = dict(fields)[b"info"]
                units = struct.unpack_from("<H", info, 20)[0]
                alias = info[22 : 22 + units * 2].decode("utf-16le")
                if alias in replacements:
                    raw_len, packed_len, offset, checksum = replacements[alias]
                    fields = [
                        (
                            t,
                            (v[:4] + struct.pack("<QQ", raw_len, packed_len) + v[20:])
                            if t == b"info"
                            else struct.pack("<IQQQ", 1, offset, raw_len, packed_len)
                            if t == b"segm"
                            else struct.pack("<I", checksum)
                            if t == b"adlr"
                            else v,
                        )
                        for t, v in fields
                    ]
                    body = b"".join(chunk(t, v) for t, v in fields)
            records.append(chunk(tag, body))

        raw_index = b"".join(records)
        compressed = zlib.compress(raw_index)
        index_at = out.tell()
        out.write(b"\x01" + struct.pack("<QQ", len(compressed), len(raw_index)) + compressed)
        out.seek(header_end - 8)
        out.write(struct.pack("<Q", index_at))
        out.flush()
        hx_patch._verify(old, out, keys, cipher, changes)


def write_flat_patch(output_path, changed_members, keys, *, hx_flags=0, domain=DEFAULT_DOMAIN):
    """Write a flat root-level Hxv4 patch.xp3 and verify index auth, root path_hash, and plaintext."""
    output_path = Path(output_path)
    output_path.parent.mkdir(parents=True, exist_ok=True)
    members = list(changed_members)
    patch_bytes = build_flat_patch(members, keys, hx_flags=hx_flags)
    output_path.write_bytes(patch_bytes)
    root_hash = path_hash("", domain)
    expected_by_name = {name_hash(name, domain): plaintext for _entry, plaintext, name in members}
    cipher = Cipher(keys)
    with output_path.open("rb") as stream:
        entries = read_index(stream, keys)["files"]
        if len(entries) != len(members):
            raise ValueError("flat Hxv4 patch member count mismatch")
        seen = set()
        for entry in entries:
            if entry.get("path_hash") != root_hash:
                raise ValueError("flat Hxv4 patch member path_hash is not root")
            nh = entry.get("name_hash")
            if nh not in expected_by_name or nh in seen:
                raise ValueError("flat Hxv4 patch member identity mismatch")
            if read_member(stream, entry, cipher, max_size=MAX_MEMBER_BYTES) != expected_by_name[nh]:
                raise ValueError("flat Hxv4 patch plaintext readback mismatch")
            seen.add(nh)
    return output_path


def _select_candidate_entries(entries, scene_directories, domain, max_size=MAX_MEMBER_BYTES):
    allowed_hashes = None
    if scene_directories is not None:
        allowed_hashes = {path_hash(directory, domain) for directory in scene_directories}
    selected = []
    for entry in entries:
        if "id" not in entry:
            continue
        size = int(entry.get("size", 0))
        if size <= 0 or size > max_size:
            continue
        if allowed_hashes is not None and entry.get("path_hash") not in allowed_hashes:
            continue
        selected.append(entry)
    return selected


def inspect_hxv4_archives(
    archives,
    executables,
    *,
    companion_sigs=(),
    domain=DEFAULT_DOMAIN,
    sample_limit=6,
    max_member_bytes=4 << 20,
    max_scan_bytes=16 << 20,
):
    """Static read-only inspection of Hxv4 XP3 archives and sibling EXEs.

    Authenticates indices, detects which archives/directories hold PSB SCN scripts
    (raw or MDF-wrapped), checks font directory/manifest presence, and records
    external .sig companions without launching the game.
    """
    exe_candidates = []
    for item in executables:
        exe_rel = item["executable"]
        exe_path = Path(item["path"])
        try:
            size = exe_path.stat().st_size
            if size > MAX_EXE_BYTES:
                continue
            packages = static_key_candidates(exe_path.read_bytes())
            if packages:
                exe_candidates.append((exe_rel, exe_path, packages))
        except (OSError, ValueError):
            continue

    known_dir_hashes = {path_hash(d, domain): d for d in KNOWN_INSPECT_DIRECTORIES}
    font_dir_hash = path_hash("font/", domain)
    font_name_hashes = {name_hash(n, domain): n for n in FONT_MANIFEST_NAMES}
    scene_priority_hashes = [path_hash(d, domain) for d in DEFAULT_SCENE_DIRECTORIES]

    archive_reports = []
    unmatched = []
    matched_exe = None
    script_archives = []
    confirmed_scene_dirs = []
    confirmed_wrappers = set()
    any_fonts = False

    for item in archives:
        arc_rel = item["archive"]
        arc_path = Path(item["path"])
        matched = None
        for exe_rel, exe_path, packages in exe_candidates:
            try:
                package, keys, index = derive_archive_keys(
                    arc_path, exe_path, key_packages=packages
                )
                matched = (exe_rel, package, keys, index)
                break
            except ValueError:
                continue
        if matched is None:
            unmatched.append(arc_rel)
            continue

        exe_rel, _package, keys, index = matched
        if matched_exe is None:
            matched_exe = exe_rel
        entries = index.get("files", [])
        hx_flags = int(index.get("hx_flags", 0))

        dir_counts = {}
        font_manifests = []
        has_font_dir = False
        for entry in entries:
            ph = entry.get("path_hash")
            nh = entry.get("name_hash")
            if ph in known_dir_hashes:
                label = known_dir_hashes[ph] or "<root>"
                dir_counts[label] = dir_counts.get(label, 0) + 1
            if ph == font_dir_hash:
                has_font_dir = True
            if nh in font_name_hashes:
                name = font_name_hashes[nh]
                if name not in font_manifests:
                    font_manifests.append(name)

        has_fonts = has_font_dir or bool(font_manifests)
        if has_fonts:
            any_fonts = True

        # Sample candidate scene entries across present priority directories (scn/, scenario/, root)
        # so multi-directory layouts report every directory containing real SCN scenes.
        grouped = []
        for target_hash in scene_priority_hashes:
            bucket = [
                entry
                for entry in entries
                if "id" in entry
                and entry.get("path_hash") == target_hash
                and 0 < int(entry.get("size", 0)) <= max_member_bytes
            ]
            if bucket:
                bucket.sort(key=lambda e: int(e["size"]))
                grouped.append(bucket)

        candidates = []
        if grouped:
            per_dir = max(2, (sample_limit + len(grouped) - 1) // len(grouped))
            for idx in range(per_dir):
                for bucket in grouped:
                    if idx < len(bucket):
                        candidates.append(bucket[idx])

        cipher = Cipher(keys)
        sampled_scn = 0
        sampled_units = 0
        sampled_skipped = 0
        read_bytes = 0
        arc_scene_dirs = []
        arc_wrappers = set()
        if candidates:
            with arc_path.open("rb") as stream:
                for entry in candidates:
                    if sampled_scn >= sample_limit:
                        break
                    size = int(entry["size"])
                    if read_bytes + size > max_scan_bytes:
                        continue
                    try:
                        raw = read_member(stream, entry, cipher, max_size=max_member_bytes)
                    except (ValueError, KeyError, IndexError, struct.error, zlib.error):
                        continue
                    read_bytes += len(raw)
                    try:
                        payload, wrapper = unwrap_script(raw, max_member_bytes)
                    except (ValueError, zlib.error):
                        continue
                    if not payload.startswith(PSB_MAGIC):
                        continue
                    try:
                        scene = SceneText.try_open(payload, allow_partial=True)
                    except (ValueError, KeyError, IndexError, struct.error):
                        continue
                    if scene is None:
                        continue
                    sampled_scn += 1
                    sampled_units += len(scene.fields)
                    sampled_skipped += len(scene.skipped_fields)
                    arc_wrappers.add(wrapper or "raw")
                    dir_label = known_dir_hashes.get(entry.get("path_hash"), "")
                    if dir_label not in arc_scene_dirs:
                        arc_scene_dirs.append(dir_label)

        has_scn = sampled_scn > 0
        candidate_scn_entries = 0
        if has_scn:
            script_archives.append(arc_rel)
            confirmed_wrappers.update(arc_wrappers)
            for d in arc_scene_dirs:
                if d not in confirmed_scene_dirs:
                    confirmed_scene_dirs.append(d)
                d_hash = path_hash(d, domain)
                candidate_scn_entries += sum(
                    1 for e in entries if "id" in e and e.get("path_hash") == d_hash
                )

        summary = dict(
            archive=arc_rel,
            executable=exe_rel,
            entries=len(entries),
            hxFlags=hx_flags,
            hasScn=has_scn,
            hasFonts=has_fonts,
        )
        if dir_counts:
            summary["knownDirectories"] = dir_counts
        if font_manifests:
            summary["fontManifests"] = font_manifests
        if has_scn:
            summary["sceneDirectories"] = arc_scene_dirs
            summary["wrappers"] = sorted(arc_wrappers)
            summary["candidateScnEntries"] = candidate_scn_entries
            summary["sampleScnCount"] = sampled_scn
            summary["sampleUnitCount"] = sampled_units
            summary["sampleSkippedFields"] = sampled_skipped
        archive_reports.append(summary)

    return dict(
        success=True,
        keyAuthenticated=matched_exe is not None,
        executable=matched_exe,
        domain=domain,
        scriptArchives=script_archives,
        sceneDirectories=confirmed_scene_dirs,
        wrappers=sorted(confirmed_wrappers),
        hasFonts=any_fonts,
        hasSigCompanions=bool(companion_sigs),
        sigCount=len(companion_sigs),
        archives=archive_reports,
        unmatchedArchives=unmatched,
    )


class Hxv4ScnAdapter:
    """Reusable CLI v1 runtime for authenticated Hxv4 XP3 + PSB SCN adapters."""

    def __init__(
        self,
        *,
        adapter_id="engine.kirikiri-hxv4-scn",
        engine_id="kirikiri-hxv4-scn",
        adapter_version="1",
        description="KiriKiri Hxv4 场景资源",
        script_archives=None,
        scene_directories=DEFAULT_SCENE_DIRECTORIES,
        domain=DEFAULT_DOMAIN,
        scene_options=None,
        extra_archive_edits=None,
        extra_build_files=None,
        extra_validate=None,
        warnings=None,
        verify_unchanged_exe=True,
    ):
        self.adapter_id = adapter_id
        self.engine_id = engine_id
        self.adapter_version = adapter_version
        self.description = description
        self.script_archives = (
            tuple(script_archives) if script_archives is not None else None
        )
        self.scene_directories = (
            tuple(scene_directories) if scene_directories is not None else None
        )
        self.domain = domain
        self.scene_options = dict(scene_options or {"allow_partial": True})
        self.extra_archive_edits = extra_archive_edits
        self.extra_build_files = extra_build_files
        self.extra_validate = extra_validate
        self.base_warnings = list(
            warnings
            if warnings is not None
            else ["游戏启动、译文字体与排版尚需实机确认。"]
        )
        self.verify_unchanged_exe = verify_unchanged_exe

    def _resolve_inputs(self, request):
        files = list(request.get("resourceFiles", []))
        archives = [p for p in files if p.lower().endswith(".xp3")]
        exes = [p for p in files if p.lower().endswith(".exe")]
        if not archives or len(exes) != 1:
            raise ValueError(
                f"需要至少一个 XP3 封包和唯一一个 EXE（当前 xp3={len(archives)}, exe={len(exes)}）。"
            )
        exe = exes[0]
        companions = [p for p in files if p not in archives and p != exe]
        return archives, exe, companions

    def _supports_partial_build(self, archives):
        return (
            len(archives) == 1
            and self.extra_archive_edits is None
            and self.extra_build_files is None
            and self.scene_options.keys() <= {"allow_partial"}
        )

    def probe(self, request):
        source_dir = Path(request["sourceDirectory"]).resolve()
        limits = request.get("probeReadLimits") or {}
        max_range = int(limits.get("maximumRangeBytes", 1 << 20))
        ranges = request.get("probeRanges") or ()
        remaining_ranges = int(limits.get("maximumRanges", 64)) - len(ranges)
        remaining_bytes = int(limits.get("maximumTotalBytes", 8 << 20)) - sum(
            part["length"] for part in ranges
        )
        reads = []
        hxv4_archives = []
        exes = []
        complete = True
        candidates = {item["path"]: item for item in request.get("probeFiles", [])}
        for rel, item in candidates.items():
            low = rel.lower()
            if not low.endswith((".xp3", ".exe")):
                continue
            if (
                low.endswith(".xp3")
                and self.script_archives is not None
                and rel not in self.script_archives
            ):
                continue
            path = _safe_path(source_dir, rel)
            try:
                if "headerBytes" not in item:
                    item = dict(item, headerBytes=path.stat().st_size)
                length = item.get("length", item["headerBytes"])
                truncated = item["headerBytes"] < length
                if low.endswith(".exe"):
                    if length > MAX_EXE_BYTES:
                        continue
                    with path.open("rb") as stream:
                        if stream.read(2) != b"MZ":
                            continue
                    exes.append(dict(executable=rel, path=str(path)))
                else:
                    if length < len(XP3_MAGIC):
                        continue
                    if truncated:
                        reader = ProbeReader(request, item, max_single_read=max_range)
                        matched = _has_hxv4_index(reader)
                    else:
                        with path.open("rb") as stream:
                            matched = _has_hxv4_index(stream)
                    if not matched:
                        continue
                    hxv4_archives.append(dict(archive=rel, path=str(path)))
                complete = complete and not truncated
            except MissingProbeRange as missing:
                if missing.length > remaining_bytes or max_range <= 0:
                    return dict(probe=None)
                end = missing.offset + missing.length
                for offset in range(missing.offset, end, max_range):
                    if len(reads) >= remaining_ranges:
                        return dict(probe=None)
                    reads.append(dict(path=rel, offset=offset, length=min(max_range, end - offset)))
                remaining_bytes -= missing.length
            except (OSError, ValueError, struct.error, zlib.error):
                continue
        if not exes:
            return dict(probe=None)
        if reads:
            return dict(probeReads=reads)
        if not hxv4_archives:
            return dict(probe=None)

        if complete:
            result = inspect_hxv4_archives(
                hxv4_archives, exes, domain=self.domain, sample_limit=2
            )
            if not result.get("keyAuthenticated") or not result.get("scriptArchives"):
                return dict(probe=None)
            archives = result["scriptArchives"]
            executable = result["executable"]
        else:
            # An index identifies the container, not which of several volumes holds scenes.
            # Full input checks run during extraction, never against staged headers.
            if len(exes) != 1 or (len(hxv4_archives) > 1 and self.script_archives is None):
                return dict(probe=None)
            archives = [item["archive"] for item in hxv4_archives]
            executable = exes[0]["executable"]
            if self.script_archives is not None and set(archives) != set(self.script_archives):
                return dict(probe=None)
        hints = {"patchLocationsVersion": 1} if self._supports_partial_build(archives) else {}
        return dict(
            probe=dict(
                engineId=self.engine_id,
                adapterId=self.adapter_id,
                adapterVersion=self.adapter_version,
                description=self.description,
                requiredFiles=[*archives, executable],
                buildHints=hints,
                warnings=list(self.base_warnings),
                originalExecutable=None,
            )
        )

    def _extract_from_directory(self, directory, archives, exe):
        exe_path = _checked_executable(directory, exe)
        key_packages = static_key_candidates(exe_path.read_bytes())
        tasks = []
        for archive in archives:
            arc_path = _safe_path(directory, archive)
            _pkg, keys, index = derive_archive_keys(
                arc_path, exe_path, key_packages=key_packages
            )
            entries = _select_candidate_entries(
                index["files"], self.scene_directories, self.domain
            )
            cipher = Cipher(keys)
            with arc_path.open("rb") as stream:
                for entry in entries:
                    try:
                        raw = read_member(stream, entry, cipher, max_size=MAX_MEMBER_BYTES)
                    except (ValueError, KeyError, IndexError, struct.error, zlib.error):
                        continue
                    if not raw.startswith((PSB_MAGIC, MDF_MAGIC)):
                        continue
                    tasks.append((archive, entry, raw, self.scene_options))

        units = []
        skipped_total = 0
        for archive, entry, _wrapper, fields, skipped in map_scene_tasks(
            _scene_extract_task, tasks, len(tasks)
        ):
            skipped_total += skipped
            for field in fields:
                units.append(make_unit(archive, entry, field))

        warnings = list(self.base_warnings)
        if skipped_total:
            warnings.append("部分不支持的场景字段未提取。")
        return dict(units=units, warnings=warnings)

    def extract(self, request):
        source_dir = Path(request["sourceDirectory"]).resolve()
        archives, exe, _ = self._resolve_inputs(request)
        return dict(extraction=self._extract_from_directory(source_dir, archives, exe))

    def _try_partial_build_or_validate(
        self, request, archives, exe, translations, keys_by_archive=None
    ):
        if (
            not request.get("patchLocationsFile")
            or not self._supports_partial_build(archives)
            or request.get("buildMode", "replace") != "replace"
        ):
            return False
        archive = archives[0]
        if keys_by_archive is None:
            source = request["sourceDirectory"]
            _, keys, _ = derive_archive_keys(_safe_path(source, archive), _safe_path(source, exe))
        else:
            keys = keys_by_archive[archive]
        allow_partial = bool(self.scene_options.get("allow_partial", True))

        def scene_factory(data):
            return SceneText(data, allow_partial=allow_partial)

        return hx_patch.patch_scene_archive(
            request,
            archive,
            translations,
            keys,
            make_unit,
            rebuild_append_only,
            scene_type=scene_factory,
        )

    def build(self, request):
        source_dir = Path(request["sourceDirectory"]).resolve()
        output_dir = Path(request["outputDirectory"]).resolve()
        output_dir.mkdir(parents=True, exist_ok=True)
        archives, exe, companions = self._resolve_inputs(request)
        translations = load_translations(request)

        exe_path = _checked_executable(source_dir, exe)
        key_packages = static_key_candidates(exe_path.read_bytes())
        keys_by_archive = {}
        indices = {}
        for archive in archives:
            arc_path = _safe_path(source_dir, archive)
            _pkg, keys, index = derive_archive_keys(
                arc_path, exe_path, key_packages=key_packages
            )
            keys_by_archive[archive] = keys
            indices[archive] = index

        if self._try_partial_build_or_validate(
            request, archives, exe, translations, keys_by_archive
        ):
            output_files = list(archives)
            for rel in (exe, *companions):
                src = _safe_path(source_dir, rel)
                dst = _safe_path(output_dir, rel)
                dst.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(src, dst)
                output_files.append(rel)
            return dict(
                build=dict(
                    mode="replace",
                    files=output_files,
                    warnings=list(self.base_warnings),
                    launchExecutable=None,
                )
            )

        by_member = {}
        uid_lookup = {}
        for uid, text in translations.items():
            archive, member_id, path = parse_unit_id(uid)
            if archive not in keys_by_archive:
                raise ValueError(
                    f"译文指向未纳入构建的封包：unitId={json.dumps(uid, ensure_ascii=False)}"
                )
            edits = by_member.setdefault((archive, member_id), {})
            if path in edits:
                raise ValueError(
                    f"译文包含重复定位符：unitId={json.dumps(uid, ensure_ascii=False)}"
                )
            edits[path] = text
            uid_lookup[(archive, member_id, path)] = uid

        rebuild_tasks = []
        for archive in archives:
            arc_path = _safe_path(source_dir, archive)
            entries = _select_candidate_entries(
                indices[archive]["files"], self.scene_directories, self.domain
            )
            by_id = {entry["id"]: entry for entry in entries}
            cipher = Cipher(keys_by_archive[archive])
            with arc_path.open("rb") as stream:
                for (arc, member_id), edits in by_member.items():
                    if arc != archive:
                        continue
                    entry = by_id.get(member_id)
                    if entry is None:
                        sample_path = next(iter(edits))
                        full_uid = uid_lookup[(archive, member_id, sample_path)]
                        raise ValueError(
                            f"译文指向不存在或非场景封包成员：unitId={json.dumps(full_uid, ensure_ascii=False)}"
                        )
                    raw = read_member(stream, entry, cipher, max_size=MAX_MEMBER_BYTES)
                    rebuild_tasks.append((archive, entry, raw, edits, self.scene_options))

        changes_by_archive = {archive: {} for archive in archives}
        for archive, entry, rebuilt in map_scene_tasks(
            _scene_rebuild_task, rebuild_tasks, len(rebuild_tasks)
        ):
            if rebuilt is not None:
                changes_by_archive[archive][entry["alias"]] = (entry, rebuilt)

        is_translated = any(bool(changes) for changes in changes_by_archive.values())
        if self.extra_archive_edits is not None:
            for archive in archives:
                keys = keys_by_archive[archive]
                extra = self.extra_archive_edits(
                    archive,
                    indices[archive]["files"],
                    keys,
                    Cipher(keys),
                    is_translated,
                    request,
                )
                if extra:
                    if not is_translated:
                        raise ValueError("原文无改动构建不得附加字体或辅助成员修改。")
                    changes_by_archive[archive].update(extra)

        output_files = []
        for archive in archives:
            src_arc = _safe_path(source_dir, archive)
            dst_arc = _safe_path(output_dir, archive)
            rebuild_append_only(
                src_arc, dst_arc, keys_by_archive[archive], changes_by_archive[archive]
            )
            output_files.append(archive)

        for rel in (exe, *companions):
            src = _safe_path(source_dir, rel)
            dst = _safe_path(output_dir, rel)
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(src, dst)
            output_files.append(rel)

        if self.extra_build_files is not None:
            added = self.extra_build_files(output_dir, is_translated, request) or ()
            for rel in added:
                if rel not in output_files:
                    output_files.append(rel)

        return dict(
            build=dict(
                mode="replace",
                files=output_files,
                warnings=list(self.base_warnings),
                launchExecutable=None,
            )
        )

    def validate(self, request, context=None):
        source_dir = Path(request["sourceDirectory"]).resolve()
        output_dir = Path(request["outputDirectory"]).resolve()
        archives, exe, companions = self._resolve_inputs(request)
        issues = []

        def add_issue(code, message, uid=None):
            if len(issues) < MAX_VALIDATION_ISSUES:
                issues.append(dict(code=code, message=message, unitId=uid))

        for rel in (*archives, exe, *companions):
            if not _safe_path(output_dir, rel).is_file():
                add_issue("missing-output-file", f"输出目录缺少必需产物：{rel}")

        unchanged_check = (exe, *companions) if self.verify_unchanged_exe else tuple(companions)
        for rel in unchanged_check:
            src = _safe_path(source_dir, rel)
            dst = _safe_path(output_dir, rel)
            if dst.is_file() and _file_sha256(src) != _file_sha256(dst):
                add_issue("companion-changed", f"未修改伴随文件与原版字节不一致：{rel}")

        if not issues:
            translations = context["translations"] if context is not None else load_translations(request)
            partial_checked = False
            try:
                partial_checked = self._try_partial_build_or_validate(
                    request, archives, exe, translations
                )
            except (ValueError, EOFError, struct.error, zlib.error) as error:
                add_issue("partial-validation-failed", f"{archives[0]} 局部回填校验失败：{error}")

            if not issues and not partial_checked:
                if context is not None:
                    before_units = context["originalUnits"]
                    after_units = context["outputUnits"]
                else:
                    before_units = self._extract_from_directory(source_dir, archives, exe)["units"]
                    after_units = self._extract_from_directory(output_dir, archives, exe)["units"]

                before_map = {u["id"]: u["sourceText"] for u in before_units}
                after_map = {}
                for unit in after_units:
                    uid = unit["id"]
                    if uid in after_map:
                        add_issue("duplicate-unit", f"成品复提出现重复文本 ID：{uid}", uid)
                    after_map[uid] = unit["sourceText"]

                for uid in translations:
                    if uid not in before_map:
                        add_issue("unknown-unit", f"译文包含原资源中不存在的文本 ID：{uid}", uid)

                for uid, orig_text in before_map.items():
                    expected = translations.get(uid, orig_text)
                    if uid not in after_map:
                        add_issue("missing-unit", f"成品复提缺少文本：{uid}", uid)
                    elif after_map[uid] != expected:
                        add_issue("text-mismatch", f"成品回读文本与预期不一致：{uid}", uid)

                for uid in after_map:
                    if uid not in before_map:
                        add_issue("unexpected-unit", f"成品复提多出未知文本：{uid}", uid)

        if self.extra_validate is not None:
            self.extra_validate(request, context, archives, exe, issues)

        return dict(
            validation=dict(
                passed=len(issues) == 0,
                issues=issues,
                runtimeStatus="not-tested",
            )
        )

    def dispatch(self, request, context=None):
        operation = request["operation"]
        if operation == "probe":
            return dict(protocolVersion=1, success=True, **self.probe(request))
        if operation == "extract":
            return dict(protocolVersion=1, success=True, **self.extract(request))
        if operation == "build":
            return dict(protocolVersion=1, success=True, **self.build(request))
        if operation == "validate":
            return dict(protocolVersion=1, success=True, **self.validate(request, context))
        raise ValueError(f"不支持的适配器操作：{operation}")


def run_cli(adapter):
    """Standard CLI v1 entrypoint wrapped with validation-units context support."""
    request = {}
    try:
        request = json.load(sys.stdin)
        if run_with_validation_context is not None:
            response = run_with_validation_context(request, adapter.dispatch)
        else:
            response = adapter.dispatch(request)
        write_response(request, response)
        return 0 if response.get("success", False) else 1
    except Exception as error:
        traceback.print_exc(file=sys.stderr)
        write_response(
            request,
            dict(protocolVersion=1, success=False, error=str(error)),
        )
        return 1


def _main():
    request = json.load(sys.stdin)
    operation = request.get("operation")
    if operation == "inspect":
        result = inspect_hxv4_archives(
            request.get("archives", []),
            request.get("executables", []),
            companion_sigs=request.get("companionSigs", ()),
            domain=request.get("domain", DEFAULT_DOMAIN),
            sample_limit=int(request.get("sampleLimit", 6)),
        )
        print(json.dumps(result, ensure_ascii=False))
        return 0
    raise ValueError(f"unsupported operation: {operation}")


if __name__ == "__main__":
    try:
        sys.exit(_main())
    except Exception as error:
        print(json.dumps({"success": False, "error": str(error)}, ensure_ascii=False))
        sys.exit(1)
