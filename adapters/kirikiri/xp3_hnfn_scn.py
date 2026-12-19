"""Composable CLI v1 runtime for hnfn-indexed filtered XP3 + PSB SCN adapters.

Combines xp3_hnfn, xp3_cx, kirikiri_scn_text, kirikiri_scn_parallel, and
validation_units so game-specific adapters only need to supply their verified
filter parameters (open_scheme / embedded-PE fingerprint) and optional font or
extra-script hooks. No game-specific keys, hashes, or offsets live here.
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
    from . import xp3_cx, xp3_hnfn
    from .kirikiri_scn_parallel import map_scene_tasks
    from .kirikiri_scn_text import SceneText, tokens
elif __package__:
    from . import xp3_cx, xp3_hnfn
    from .gamel10n_host import write_response
    from .kirikiri_scn_parallel import map_scene_tasks
    from .kirikiri_scn_text import SceneText, tokens
    from .validation_units import run_with_validation_context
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
        from validation_units import run_with_validation_context
    from kirikiri_scn_parallel import map_scene_tasks
    from kirikiri_scn_text import SceneText, tokens
    import xp3_cx
    import xp3_hnfn

PSB_MAGIC = b"PSB\0"
XP3_MAGIC = b"XP3\r\n \n\x1a\x8bg\x01"
DEFAULT_SCENE_PATTERNS = ("*.scn",)
DEFAULT_FONT_PATTERNS = ("*embfont*", "*font*.tjs", "*.otf", "*.ttf", "*.ttc", "*.otc")
MAX_VALIDATION_ISSUES = 64


def unit_id(volume, record_id, path):
    """Build a stable text unit ID keyed by volume, File record_id, and SCN path."""
    return f"{volume}:record:{record_id}/{path}"


def unit_locator(record_id, path):
    """Build a stable per-volume locator keyed by File record_id and SCN path."""
    return f"record:{record_id}/{path}"


def parse_unit_id(identifier):
    """Parse f'{volume}:record:{record_id}/{path}' into (volume, record_id, path)."""
    if not isinstance(identifier, str):
        raise ValueError("invalid unit ID type")
    volume, sep, rest = identifier.partition(":record:")
    if not sep or not volume:
        raise ValueError(f"invalid hnfn SCN unit ID: unitId={json.dumps(identifier, ensure_ascii=False)}")
    rec_text, slash, path = rest.partition("/")
    if not slash or not rec_text.isdigit() or not path:
        raise ValueError(f"invalid hnfn SCN unit ID: unitId={json.dumps(identifier, ensure_ascii=False)}")
    return volume, int(rec_text), path


def make_unit(volume, record_id, display_name, path, text, kind, protected_tokens):
    """Format one extracted SCN field into a CLI v1 translation unit."""
    unit = dict(
        id=unit_id(volume, record_id, path),
        resourcePath=volume,
        locator=unit_locator(record_id, path),
        sourceText=text,
        context=display_name,
        speaker=None,
        kind=kind,
    )
    if protected_tokens:
        unit["protectedTokens"] = list(protected_tokens)
    return unit


def extract_scene_task(task):
    """Top-level worker for map_scene_tasks: (volume, record_id, data, display_name, scene_options).

    Index 2 is decoded PSB bytes so kirikiri_scn_parallel bounds in-flight memory accurately.
    Safely skips valid non-scene PSB members via SceneText.try_open.
    """
    volume, record_id, data, display_name, scene_options = task
    scene = SceneText.try_open(data, **(scene_options or {}))
    if scene is None:
        return volume, record_id, display_name, []
    fields = [(path, text, kind, tokens(text)) for path, text, kind, _ in scene.fields]
    return volume, record_id, display_name, fields


def rebuild_scene_task(task):
    """Top-level worker for map_scene_tasks: (volume, record_id, data, edits, scene_options).

    Validates scene type and locators with public unitId diagnostics, then builds
    via SceneText.build; returns (volume, record_id, bytes_or_none).
    """
    volume, record_id, data, edits, scene_options = task
    scene = SceneText.try_open(data, **(scene_options or {}))
    if scene is None:
        bad_path = next(iter(edits))
        uid = unit_id(volume, record_id, bad_path)
        raise ValueError(
            f"目标成员不是受支持的场景脚本：unitId={json.dumps(uid, ensure_ascii=False)}"
        )
    unknown = set(edits) - scene.routes.keys()
    if unknown:
        bad_path = sorted(unknown)[0]
        uid = unit_id(volume, record_id, bad_path)
        raise ValueError(
            f"未知场景文本定位符：unitId={json.dumps(uid, ensure_ascii=False)}"
        )
    return volume, record_id, scene.build(edits)


def verify_scn_filter(
    archive_path,
    scheme,
    *,
    min_members=2,
    scene_options=None,
    member_patterns=DEFAULT_SCENE_PATTERNS,
    require_distinct_lengths=True,
):
    """Verification gate: check Adler-32, PSB\\0 magic, and SceneText extraction on real members.

    Selects protected members with distinct lengths when available and verifies
    all three criteria before wiring an adapter entry.
    """
    archive_path = Path(archive_path)
    options = dict(scene_options or {})
    transform = scheme.transform if hasattr(scheme, "transform") else scheme
    with archive_path.open("rb") as stream:
        index = xp3_hnfn.read_index(stream, retain_records=False)
        candidates = [
            m for m in xp3_hnfn.find_members(index, list(member_patterns)) if m.raw_size > 0
        ]
        protected = [m for m in candidates if m.protected]
        pool = protected or candidates
        if not pool:
            return dict(
                passed=False,
                verified=0,
                distinctLengths=0,
                reason="no_matching_scn_members",
                samples=[],
            )
        pool.sort(key=lambda m: (m.raw_size, m.record_id))
        # Prefer diverse lengths so both segments of a two-segment Cx cipher are exercised.
        ordered = []
        seen_sizes = set()
        picks = [0, len(pool) // 2, len(pool) - 1] if len(pool) >= 3 else list(range(len(pool)))
        for idx in picks:
            member = pool[idx]
            if member not in ordered:
                ordered.append(member)
                seen_sizes.add(member.raw_size)
        for member in pool:
            if member not in ordered and member.raw_size not in seen_sizes:
                ordered.append(member)
                seen_sizes.add(member.raw_size)
        for member in pool:
            if member not in ordered:
                ordered.append(member)

        verified_samples = []
        verified_lengths = set()
        non_scene_count = 0
        for member in ordered:
            raw = xp3_hnfn.read_raw_member(stream, member)
            plain = transform(raw, member.adler32) if member.protected else raw
            if (zlib.adler32(plain) & 0xFFFFFFFF) != member.adler32:
                return dict(
                    passed=False,
                    verified=len(verified_samples),
                    distinctLengths=len(verified_lengths),
                    reason="adler32_mismatch",
                    failedMember=member.display_name,
                    samples=verified_samples,
                )
            if not plain.startswith(PSB_MAGIC):
                return dict(
                    passed=False,
                    verified=len(verified_samples),
                    distinctLengths=len(verified_lengths),
                    reason="psb_magic_mismatch",
                    failedMember=member.display_name,
                    headerHex=plain[:8].hex(),
                    samples=verified_samples,
                )
            try:
                scene = SceneText.try_open(plain, **options)
            except Exception as error:
                return dict(
                    passed=False,
                    verified=len(verified_samples),
                    distinctLengths=len(verified_lengths),
                    reason=f"scene_parse_error: {error}",
                    failedMember=member.display_name,
                    samples=verified_samples,
                )
            if scene is None or not scene.fields:
                non_scene_count += 1
                continue
            verified_lengths.add(len(plain))
            first_path, first_text, first_kind, _ = scene.fields[0]
            verified_samples.append(
                dict(
                    recordId=member.record_id,
                    displayName=member.display_name,
                    rawSize=len(plain),
                    fieldCount=len(scene.fields),
                    sampleField=dict(path=first_path, kind=first_kind, text=first_text[:80]),
                )
            )
            if len(verified_samples) >= min_members and (
                not require_distinct_lengths or len(verified_lengths) >= min_members
            ):
                break

    passed = len(verified_samples) >= min_members and (
        not require_distinct_lengths or len(verified_lengths) >= min_members
    )
    result = dict(
        passed=passed,
        verified=len(verified_samples),
        distinctLengths=len(verified_lengths),
        skippedNonScenes=non_scene_count,
        samples=verified_samples,
    )
    if not passed:
        result["reason"] = (
            "insufficient_distinct_lengths"
            if len(verified_samples) >= min_members
            else "insufficient_verified_scenes"
        )
    return result


def _decode_config_text(data):
    if data.startswith(b"\xff\xfe"):
        return data[2:].decode("utf-16le", errors="replace")
    if data.startswith(b"\xfe\xff"):
        return data[2:].decode("utf-16be", errors="replace")
    if data.startswith(b"\xef\xbb\xbf"):
        return data[3:].decode("utf-8", errors="replace")
    if len(data) >= 2 and len(data) % 2 == 0 and b"\x00" in data[:64]:
        sample = data[:128]
        odd_zeros = sample[1::2].count(0)
        even_zeros = sample[0::2].count(0)
        if odd_zeros > even_zeros and odd_zeros * 4 >= len(sample):
            return data.decode("utf-16le", errors="replace")
        if even_zeros > odd_zeros and even_zeros * 4 >= len(sample):
            return data.decode("utf-16be", errors="replace")
    for encoding in ("utf-8", "cp932"):
        try:
            return data.decode(encoding)
        except UnicodeDecodeError:
            continue
    return data.decode("utf-8", errors="replace")


def inspect_font_members(
    archive_path,
    scheme,
    *,
    patterns=DEFAULT_FONT_PATTERNS,
    sample_text=None,
    max_fonts=16,
    max_configs=8,
):
    """Read-only inspection of decrypted font configs and SFNT font files in an hnfn XP3.

    When sample_text is given and tools.patch_font.coverage is available, checks
    Unicode cmap coverage for each decrypted .otf/.ttf/.ttc/.otc member.
    """
    coverage_fn = None
    if sample_text:
        for mod_name in (
            "adapters.components.patch_font",
            "tools.patch_font",
            "patch_font",
        ):
            try:
                module = __import__(mod_name, fromlist=["coverage"])
                coverage_fn = getattr(module, "coverage", None)
                if coverage_fn is not None:
                    break
            except ImportError:
                continue

    archive_path = Path(archive_path)
    configs = []
    fonts = []
    with archive_path.open("rb") as stream:
        index = xp3_hnfn.read_index(stream, retain_records=False)
        for member in xp3_hnfn.find_members(index, list(patterns)):
            name = member.display_name
            suffix = Path(name).suffix.lower()
            if suffix in (".otf", ".ttf", ".ttc", ".otc"):
                if len(fonts) >= max_fonts:
                    continue
                plain = xp3_hnfn.read_member(stream, member, scheme)
                entry = dict(
                    recordId=member.record_id,
                    displayName=name,
                    rawSize=len(plain),
                    protected=member.protected,
                    sha256=hashlib.sha256(plain).hexdigest(),
                )
                if coverage_fn is not None:
                    try:
                        cov = coverage_fn(plain, [sample_text])
                        entry["coverage"] = dict(
                            tested=cov.get("tested"),
                            missingCount=len(cov.get("missing") or ()),
                            missingSample="".join((cov.get("missing") or ())[:16]),
                        )
                    except Exception as error:
                        entry["coverageError"] = str(error)[:200]
                fonts.append(entry)
            else:
                if len(configs) >= max_configs:
                    continue
                plain = xp3_hnfn.read_member(stream, member, scheme)
                text = _decode_config_text(plain)
                configs.append(
                    dict(
                        recordId=member.record_id,
                        displayName=name,
                        rawSize=len(plain),
                        protected=member.protected,
                        preview=text[:2000],
                    )
                )
    return dict(
        archive=archive_path.name,
        configCount=len(configs),
        fontCount=len(fonts),
        configs=configs,
        fonts=fonts,
    )


def _safe_path(root, relative):
    normalized = relative.replace("\\", "/")
    if (
        ":" in normalized
        or normalized.startswith("/")
        or any(part in ("", ".", "..") for part in normalized.split("/"))
    ):
        raise ValueError(f"资源路径无效：{relative}")
    base = Path(root).resolve()
    target = (base / normalized).resolve()
    if not target.is_relative_to(base):
        raise ValueError(f"资源路径超出允许目录：{relative}")
    return target


def _file_sha256(path):
    digest = hashlib.sha256()
    with Path(path).open("rb") as stream:
        while True:
            chunk = stream.read(1 << 20)
            if not chunk:
                break
            digest.update(chunk)
    return digest.hexdigest()


def load_translations(request):
    """Load CLI v1 translations from translationsFile (preferred) or inline translations."""
    if request.get("translationsFile"):
        value = json.loads(Path(request["translationsFile"]).read_text("utf-8-sig"))
    else:
        value = request.get("translations") or {}
    if not isinstance(value, dict) or any(
        not isinstance(k, str) or not isinstance(v, str) for k, v in value.items()
    ):
        raise ValueError("译文必须是文本 ID 到字符串的映射。")
    return value


class HnfnScnAdapter:
    """Parameterized CLI v1 adapter runtime for filtered XP3 (hnfn or standard) + PSB SCN games."""

    def __init__(
        self,
        *,
        engine_id,
        adapter_id,
        adapter_version,
        description,
        open_scheme,
        plugin_offset=None,
        plugin_packed_bytes=None,
        plugin_sha256=None,
        probe_executable=None,
        scene_patterns=DEFAULT_SCENE_PATTERNS,
        scene_options=None,
        extra_warnings=(),
        extra_archive_edits=None,
        extra_build_files=None,
        extra_validate=None,
        uses_target_language=False,
        update_checksum=False,
        verify_unchanged_exe=True,
        require_hnfn=True,
    ):
        if probe_executable is None and (
            plugin_offset is None or plugin_packed_bytes is None or not plugin_sha256
        ):
            raise ValueError(
                "provide either probe_executable or (plugin_offset, plugin_packed_bytes, plugin_sha256)"
            )
        self.engine_id = engine_id
        self.adapter_id = adapter_id
        self.adapter_version = str(adapter_version)
        self.description = description
        self.open_scheme = open_scheme
        self.plugin_offset = plugin_offset
        self.plugin_packed_bytes = plugin_packed_bytes
        self.plugin_sha256 = plugin_sha256
        self.probe_executable = probe_executable
        self.scene_patterns = tuple(scene_patterns)
        self.scene_options = dict(scene_options or {})
        self.extra_warnings = tuple(extra_warnings)
        self.extra_archive_edits = extra_archive_edits
        self.extra_build_files = extra_build_files
        self.extra_validate = extra_validate
        self.uses_target_language = bool(uses_target_language)
        self.update_checksum = bool(update_checksum)
        self.verify_unchanged_exe = bool(verify_unchanged_exe)
        self.require_hnfn = bool(require_hnfn)

    def _probe_files(self, request):
        files = request.get("probeFiles")
        if files is not None:
            return list(files)
        source_dir = Path(request["sourceDirectory"])
        candidates = request.get("resourceFiles")
        if candidates is None:
            candidates = [
                p.relative_to(source_dir).as_posix()
                for p in source_dir.rglob("*")
                if p.is_file()
            ]
        result = []
        for rel in sorted(candidates, key=str.lower):
            full = _safe_path(source_dir, rel)
            if full.is_file():
                size = full.stat().st_size
                result.append(dict(path=rel, length=size, headerBytes=size))
        return result

    def _resolve_inputs(self, request):
        source_dir = Path(request["sourceDirectory"])
        files = request.get("resourceFiles")
        if files is None:
            files = [
                p.relative_to(source_dir).as_posix()
                for p in source_dir.rglob("*")
                if p.is_file()
            ]
        hints = request.get("buildHints") or {}
        exe = hints.get("executable")
        if not exe:
            exes = [f for f in files if f.lower().endswith(".exe")]
            if len(exes) == 1:
                exe = exes[0]
            else:
                raise ValueError("缺少主程序路径（buildHints.executable 或唯一的 .exe 候选）。")
        if exe not in files:
            raise ValueError(f"主程序不在当前资源列表中：{exe}")
        archives = sorted(
            (f for f in files if f.lower().endswith(".xp3")),
            key=str.lower,
        )
        if not archives:
            raise ValueError("当前资源列表中没有可处理的 XP3 封包。")
        le_target = f"{exe}.le.config".lower()
        companions = [f for f in files if f.lower() == le_target]
        return archives, exe, companions

    def _coverage_warnings(self, indices):
        ks_count = 0
        tjs_count = 0
        font_count = 0
        for index in indices.values():
            ks_count += len(xp3_hnfn.find_members(index, ["*.ks"]))
            tjs_count += len(xp3_hnfn.find_members(index, ["*.tjs"]))
            font_count += len(
                xp3_hnfn.find_members(index, ["*.otf", "*.ttf", "*.ttc", "*.otc", "*.tft"])
            )
        warnings = []
        uncovered = []
        if ks_count:
            uncovered.append(f"{ks_count} 个 .ks")
        if tjs_count:
            uncovered.append(f"{tjs_count} 个 .tjs")
        if uncovered:
            warnings.append(
                f"当前仅覆盖 PSB .scn 场景文本；封包内另有 {'、'.join(uncovered)} 等脚本或界面资源未提取。"
            )
        else:
            warnings.append("当前仅覆盖 PSB .scn 场景文本；其他辅助脚本与界面文字尚未确认。")
        if font_count and self.extra_archive_edits is None:
            warnings.append(
                f"封包内含 {font_count} 个内置字体文件；简体中文显示效果及缺字需核对字体配置并在实机确认。"
            )
        warnings.append("游戏启动、签名校验、字体显示及排版尚未实机验证。")
        warnings.extend(self.extra_warnings)
        return warnings

    def probe(self, request):
        if self.probe_executable is not None:
            exe_result = self.probe_executable(request)
        else:
            exe_result = xp3_cx.probe_embedded_pe(
                request,
                offset=self.plugin_offset,
                packed_bytes=self.plugin_packed_bytes,
                expected_sha256=self.plugin_sha256,
            )
        if exe_result["status"] == "read":
            return dict(probeReads=exe_result["probeReads"])
        if exe_result["status"] != "matched":
            return dict(probe=None)
        matched_exe = exe_result["path"]

        probe_files = self._probe_files(request)
        existing_ranges = request.get("probeRanges") or ()
        max_ranges, max_single, max_total = xp3_cx._probe_limits(request)
        used_ranges = len(existing_ranges)
        used_bytes = sum(int(item.get("length", 0)) for item in existing_ranges)
        seen = {
            (item["path"], int(item["offset"]), int(item["length"]))
            for item in existing_ranges
        }

        reads = []
        matched_archives = []
        matched_indices = {}
        for entry in sorted(probe_files, key=lambda item: item["path"].lower()):
            rel = entry["path"]
            if not rel.lower().endswith(".xp3"):
                continue
            if int(entry.get("headerBytes", 0)) < 11:
                continue
            head_file = _safe_path(request["sourceDirectory"], rel)
            try:
                with head_file.open("rb") as stream:
                    if stream.read(len(XP3_MAGIC)) != XP3_MAGIC:
                        continue
            except OSError:
                continue
            try:
                status, payload = xp3_hnfn.probe_index(
                    request, entry, retain_records=False, max_single_read=max_single
                )
            except (ValueError, EOFError, struct.error, zlib.error):
                continue
            if status == "read":
                for item in payload:
                    key = (item["path"], item["offset"], item["length"])
                    if (
                        item["length"] > 0
                        and key not in seen
                        and used_ranges + len(reads) < max_ranges
                        and used_bytes + item["length"] <= max_total
                    ):
                        seen.add(key)
                        used_bytes += item["length"]
                        reads.append(item)
                continue
            index = payload
            if self.require_hnfn and index.hnfn_count <= 0:
                continue
            if xp3_hnfn.find_members(index, list(self.scene_patterns)):
                matched_archives.append(rel)
                matched_indices[rel] = index

        if reads:
            return dict(probeReads=reads)
        if not matched_archives:
            return dict(probe=None)

        required = list(matched_archives)
        required.append(matched_exe)
        le_target = f"{matched_exe}.le.config".lower()
        for entry in probe_files:
            if entry["path"].lower() == le_target and entry["path"] not in required:
                required.append(entry["path"])

        build_hints = dict(executable=matched_exe, acceptsUnchangedBuild=True)
        if self.uses_target_language:
            build_hints["usesTargetLanguage"] = True
        return dict(
            probe=dict(
                engineId=self.engine_id,
                adapterId=self.adapter_id,
                adapterVersion=self.adapter_version,
                description=self.description,
                requiredFiles=required,
                originalExecutable=None,
                buildHints=build_hints,
                warnings=self._coverage_warnings(matched_indices),
            )
        )

    def _extract_from_directory(self, root, archives, exe_rel):
        exe_path = _safe_path(root, exe_rel)
        scheme = self.open_scheme(exe_path)
        indices = {}
        tasks = []
        for volume in archives:
            archive_path = _safe_path(root, volume)
            with archive_path.open("rb") as stream:
                index = xp3_hnfn.read_index(stream, retain_records=False)
                indices[volume] = index
                for member in xp3_hnfn.find_members(index, list(self.scene_patterns)):
                    # When update_checksum=False, translated builds intentionally retain the
                    # original File/adlr (for hnfn lookup and CxDec key); PSB magic/structure
                    # validation in SceneText.try_open still rejects wrong decryption on extract.
                    plain = xp3_hnfn.read_member(
                        stream, member, scheme, verify_adler=self.update_checksum
                    )
                    tasks.append(
                        (volume, member.record_id, plain, member.display_name, self.scene_options)
                    )

        units = []
        seen_ids = set()
        for volume, record_id, display_name, fields in map_scene_tasks(
            extract_scene_task, tasks, len(tasks)
        ):
            for path, text, kind, protected_tokens in fields:
                uid = unit_id(volume, record_id, path)
                if uid in seen_ids:
                    raise ValueError(f"提取出现重复文本 ID：unitId={json.dumps(uid, ensure_ascii=False)}")
                seen_ids.add(uid)
                units.append(
                    make_unit(volume, record_id, display_name, path, text, kind, protected_tokens)
                )
        return dict(units=units, warnings=self._coverage_warnings(indices))

    def extract(self, request):
        archives, exe, _ = self._resolve_inputs(request)
        return dict(extraction=self._extract_from_directory(request["sourceDirectory"], archives, exe))

    def build(self, request):
        source_dir = Path(request["sourceDirectory"]).resolve()
        output_dir = Path(request["outputDirectory"]).resolve()
        if source_dir.is_relative_to(output_dir) or output_dir.is_relative_to(source_dir):
            raise ValueError("输出目录必须独立于原资源目录。")
        archives, exe, companions = self._resolve_inputs(request)
        trans = load_translations(request)

        # Group edits by (volume, record_id) -> {scene_path: translation}, validating every ID up front.
        by_member = {}
        uid_lookup = {}
        archive_set = set(archives)
        for uid, text in trans.items():
            volume, record_id, path = parse_unit_id(uid)
            if volume not in archive_set:
                raise ValueError(
                    f"译文指向未纳入构建的封包：unitId={json.dumps(uid, ensure_ascii=False)}"
                )
            edits = by_member.setdefault((volume, record_id), {})
            if path in edits:
                raise ValueError(f"译文包含重复定位符：unitId={json.dumps(uid, ensure_ascii=False)}")
            edits[path] = text
            uid_lookup[(volume, record_id, path)] = uid

        exe_path = _safe_path(source_dir, exe)
        scheme = self.open_scheme(exe_path)
        indices = {}
        rebuild_tasks = []
        for volume in archives:
            archive_path = _safe_path(source_dir, volume)
            with archive_path.open("rb") as stream:
                index = xp3_hnfn.read_index(stream, retain_records=True)
                indices[volume] = index
                scn_ids = {m.record_id for m in xp3_hnfn.find_members(index, list(self.scene_patterns))}
                for (vol, record_id), edits in by_member.items():
                    if vol != volume:
                        continue
                    if record_id not in scn_ids:
                        sample_uid = next(iter(edits))
                        full_uid = uid_lookup[(volume, record_id, sample_uid)]
                        raise ValueError(
                            f"译文指向不存在或非场景封包成员：unitId={json.dumps(full_uid, ensure_ascii=False)}"
                        )
                    member = index.by_record_id[record_id]
                    plain = xp3_hnfn.read_member(
                        stream, member, scheme, verify_adler=self.update_checksum
                    )
                    rebuild_tasks.append((volume, record_id, plain, edits, self.scene_options))

        archive_edits = {volume: {} for volume in archives}
        for volume, record_id, rebuilt in map_scene_tasks(
            rebuild_scene_task, rebuild_tasks, len(rebuild_tasks)
        ):
            if rebuilt is not None:
                archive_edits[volume][record_id] = rebuilt

        is_translated = any(bool(edits) for edits in archive_edits.values())
        if self.extra_archive_edits is not None:
            for volume in archives:
                extra = self.extra_archive_edits(
                    volume, indices[volume], scheme, is_translated, request
                )
                if extra:
                    if not is_translated:
                        raise ValueError("原文无改动构建不得附加字体或辅助成员修改。")
                    archive_edits[volume].update(extra)

        output_files = []
        for volume in archives:
            src_archive = _safe_path(source_dir, volume)
            dst_archive = _safe_path(output_dir, volume)
            xp3_hnfn.write_filtered_archive(
                src_archive,
                dst_archive,
                indices[volume],
                archive_edits[volume],
                scheme,
                update_checksum=self.update_checksum,
            )
            output_files.append(volume)

        for rel in (exe, *companions):
            src_file = _safe_path(source_dir, rel)
            dst_file = _safe_path(output_dir, rel)
            dst_file.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(src_file, dst_file)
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
                warnings=self._coverage_warnings(indices),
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
            src_file = _safe_path(source_dir, rel)
            dst_file = _safe_path(output_dir, rel)
            if dst_file.is_file() and _file_sha256(src_file) != _file_sha256(dst_file):
                add_issue("companion-changed", f"未修改伴随文件与原版字节不一致：{rel}")

        if not issues:
            if context is not None:
                before_units = context["originalUnits"]
                after_units = context["outputUnits"]
                trans = context["translations"]
            else:
                before_units = self._extract_from_directory(source_dir, archives, exe)["units"]
                after_units = self._extract_from_directory(output_dir, archives, exe)["units"]
                trans = load_translations(request)

            before_map = {}
            for unit in before_units:
                before_map[unit["id"]] = unit["sourceText"]

            after_map = {}
            for unit in after_units:
                uid = unit["id"]
                if uid in after_map:
                    add_issue("duplicate-unit", f"成品复提出现重复文本 ID：{uid}", uid)
                after_map[uid] = unit["sourceText"]

            for uid in trans:
                if uid not in before_map:
                    add_issue("unknown-unit", f"译文包含原资源中不存在的文本 ID：{uid}", uid)

            for uid, orig_text in before_map.items():
                expected = trans.get(uid, orig_text)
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
        response = run_with_validation_context(request, adapter.dispatch)
        write_response(request, response)
        return 0 if response.get("success", False) else 1
    except Exception as error:
        traceback.print_exc(file=sys.stderr)
        write_response(
            request,
            dict(protocolVersion=1, success=False, error=str(error)),
        )
        return 1
