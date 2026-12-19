"""Bounded hnfn-mapped XP3 index reader, member query and append-only writer.

Uses only the Python standard library alongside xp3_adler primitives.
Resolves UTF-16LE display names from top-level hnfn records while keying edits
by stable File record_id so hash collisions and duplicate display names (such as
decoy startup.tjs entries) remain unambiguous and untouched records stay intact.
"""
from collections import Counter
from dataclasses import dataclass
from fnmatch import fnmatchcase
import json
from pathlib import Path
import shutil
import struct
import sys
import zlib

if __package__:
    from .xp3_adler import (
        MAX_ENTRIES,
        MAX_INDEX,
        MAX_SEGMENTS,
        Segment,
        _chunks,
        _inflate,
        _read_at,
        read_index_data,
    )
else:
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    from xp3_adler import (
        MAX_ENTRIES,
        MAX_INDEX,
        MAX_SEGMENTS,
        Segment,
        _chunks,
        _inflate,
        _read_at,
        read_index_data,
    )

MAX_MEMBER = 32 << 20


@dataclass(frozen=True)
class Member:
    record_id: int
    alias: str
    names: tuple
    flags: int
    raw_size: int
    packed_size: int
    adler32: int
    segments: tuple
    parts: tuple
    stub: bool = False

    @property
    def protected(self):
        return bool(self.flags & 0x80000000)

    @property
    def display_name(self):
        return self.names[0] if len(self.names) == 1 else self.alias


@dataclass(frozen=True)
class Index:
    records: tuple
    members: tuple
    by_record_id: dict
    hnfn_by_hash: dict
    hnfn_positions: dict
    archive_size: int
    header_end: int
    pointer_offset: int
    index_start: int
    index_end: int
    hnfn_count: int
    collisions: int


def _chunk(tag, body):
    return tag + struct.pack("<Q", len(body)) + body


def _parse_hnfn(body):
    if len(body) < 8:
        raise ValueError("truncated hnfn record")
    checksum, units = struct.unpack_from("<IH", body)
    end = 6 + 2 * units
    if not 0 < units <= 4096 or end > len(body) or body[end:] not in (b"", b"\0\0"):
        raise ValueError("unsupported hnfn name layout")
    name = body[6:end].decode("utf-16le")
    if "\0" in name:
        raise ValueError("embedded NUL in hnfn name")
    return checksum, name


def read_index(stream, *, retain_records=True):
    """Read bounded File/hnfn XP3 records while preserving auxiliary tags and order."""
    data, size, header_end, index_start, index_end = read_index_data(stream)
    raw_records = list(_chunks(data))
    if len(raw_records) > MAX_ENTRIES * 3:
        raise ValueError("XP3 top-level record count budget exceeded")

    hnfn_names = {}
    hnfn_positions = {}
    hnfn_count = 0
    for position, (tag, body) in enumerate(raw_records):
        if tag != b"hnfn":
            continue
        hnfn_count += 1
        if hnfn_count > MAX_ENTRIES:
            raise ValueError("XP3 hnfn count budget exceeded")
        checksum, name = _parse_hnfn(body)
        hnfn_names.setdefault(checksum, []).append(name)
        hnfn_positions.setdefault(checksum, []).append(position)

    hnfn_by_hash = {key: tuple(values) for key, values in hnfn_names.items()}
    hnfn_pos_map = {key: tuple(values) for key, values in hnfn_positions.items()}

    members = []
    by_record_id = {}
    hash_file_counts = Counter()
    segment_count = 0
    for position, (tag, body) in enumerate(raw_records):
        if tag != b"File":
            continue
        if len(members) >= MAX_ENTRIES:
            raise ValueError("XP3 File count budget exceeded")
        parts = tuple(_chunks(body))
        fields = {}
        for section, value in parts:
            if section in (b"info", b"segm", b"adlr"):
                if section in fields:
                    raise ValueError("duplicate XP3 standard File section")
                fields[section] = value
        if not {b"info", b"segm", b"adlr"} <= fields.keys():
            raise ValueError("missing XP3 standard File section")
        info = fields[b"info"]
        adlr = fields[b"adlr"]
        table = fields[b"segm"]
        if len(info) < 22 or len(adlr) != 4 or not table or len(table) % 28:
            raise ValueError("truncated XP3 File metadata")
        flags, raw_size, packed_size, units = struct.unpack_from("<IQQH", info)
        end = 22 + 2 * units
        if not 0 < units <= 4096 or end > len(info) or info[end:] not in (b"", b"\0\0"):
            raise ValueError("unsupported XP3 File info/name layout")
        alias = info[22:end].decode("utf-16le")
        if "\0" in alias:
            raise ValueError("embedded NUL in XP3 File alias")
        checksum, = struct.unpack("<I", adlr)
        segments = tuple(Segment(*vals) for vals in struct.iter_unpack("<IQQQ", table))
        segment_count += len(segments)
        if segment_count > MAX_SEGMENTS:
            raise ValueError("XP3 segment count budget exceeded")
        for seg in segments:
            if (seg.flag not in (0, 1)
                    or (seg.flag == 0 and seg.raw_size != seg.packed_size)
                    or seg.offset < header_end
                    or seg.offset > size - seg.packed_size
                    or (seg.packed_size and seg.offset < index_end
                        and seg.offset + seg.packed_size > index_start)):
                raise ValueError("XP3 segment range outside archive or overlaps index")
        lengths_match = (
            sum(seg.raw_size for seg in segments) == raw_size
            and sum(seg.packed_size for seg in segments) == packed_size
        )
        is_stub = False
        if not lengths_match:
            if flags == 0 and (
                alias.startswith("$$$")
                or (
                    raw_size == packed_size == 910
                    and segments == (Segment(0, 88, 157, 157),)
                    and size >= 47
                    and _read_at(stream, size, 40, 7) == b"\x89PNG\n\x1a\n"
                )
            ):
                is_stub = True
            else:
                raise ValueError("XP3 member/segment lengths disagree")
        names = hnfn_by_hash.get(checksum, ())
        member = Member(
            record_id=position,
            alias=alias,
            names=names,
            flags=flags,
            raw_size=raw_size,
            packed_size=packed_size,
            adler32=checksum,
            segments=segments,
            parts=parts if retain_records else (),
            stub=is_stub,
        )
        members.append(member)
        by_record_id[position] = member
        if not is_stub:
            hash_file_counts[checksum] += 1

    if not members:
        raise ValueError("empty XP3 member index")

    collisions = sum(
        1
        for checksum in set(hnfn_by_hash) | set(hash_file_counts)
        if len(hnfn_by_hash.get(checksum, ())) > 1 or hash_file_counts.get(checksum, 0) > 1
    )
    pointer_offset = 32 if header_end == 40 else 11
    return Index(
        records=tuple(raw_records) if retain_records else (),
        members=tuple(members),
        by_record_id=by_record_id,
        hnfn_by_hash=hnfn_by_hash,
        hnfn_positions=hnfn_pos_map,
        archive_size=size,
        header_end=header_end,
        pointer_offset=pointer_offset,
        index_start=index_start,
        index_end=index_end,
        hnfn_count=hnfn_count,
        collisions=collisions,
    )


def find_members(index, patterns):
    """Find members whose hnfn display name or File alias matches any glob pattern."""
    if (not isinstance(patterns, list) or not 1 <= len(patterns) <= 16
            or any(not isinstance(p, str) or not 0 < len(p) <= 256 for p in patterns)):
        raise ValueError("patterns must contain 1..16 non-empty globs of at most 256 chars")
    folded = [p.casefold() for p in patterns]
    matched = []
    for member in index.members:
        if member.stub:
            continue
        candidates = (*member.names, member.alias)
        if any(fnmatchcase(name.casefold(), pat) for name in candidates for pat in folded):
            matched.append(member)
    return matched


def read_raw_member(stream, member, *, max_size=MAX_MEMBER):
    """Decompress member segments without applying any archive filter."""
    if member.stub:
        raise ValueError("cannot read XP3 security stub as a regular member")
    if max(member.raw_size, member.packed_size) > max_size:
        raise ValueError("XP3 member exceeds read budget")
    stream.seek(0, 2)
    size = stream.tell()
    parts = []
    for seg in member.segments:
        stored = _read_at(stream, size, seg.offset, seg.packed_size)
        parts.append(_inflate(stored, seg.raw_size, max_size) if seg.flag else stored)
    data = b"".join(parts)
    if len(data) != member.raw_size:
        raise ValueError("XP3 decompressed member length disagrees with info")
    return data


def _apply_transform(transform, data, adler32):
    if transform is None:
        return bytes(data)
    fn = transform.transform if hasattr(transform, "transform") else transform
    return bytes(fn(data, adler32))


def read_member(stream, member, transform=None, *, verify_adler=True, max_size=MAX_MEMBER):
    """Read and optionally decrypt one member, verifying plaintext Adler-32 by default."""
    raw = read_raw_member(stream, member, max_size=max_size)
    plain = _apply_transform(transform, raw, member.adler32) if member.protected else raw
    if verify_adler and (zlib.adler32(plain) & 0xFFFFFFFF) != member.adler32:
        raise ValueError(
            f"XP3 member Adler-32 mismatch for record {member.record_id} ({member.display_name})"
        )
    return plain


def write_filtered_archive(
    source,
    destination,
    index,
    edits,
    transform=None,
    *,
    update_checksum=False,
):
    """Encrypt edited plaintexts and append-rebuild an hnfn XP3 archive.

    edits maps record_id -> plaintext bytes. When edits is empty, copies source
    to destination byte for byte. Protected members are transformed with their
    original member.adler32 (when update_checksum=False) or new plaintext
    Adler-32 (when update_checksum=True).
    """
    if not edits:
        rebuild_append(source, destination, index, {}, update_checksum=update_checksum)
        return
    unknown = set(edits) - index.by_record_id.keys()
    if unknown:
        raise ValueError(f"unknown XP3 record_id: {sorted(unknown)[:4]}")
    changes = {}
    for record_id, plain in edits.items():
        member = index.by_record_id[record_id]
        if member.stub:
            raise ValueError("cannot replace XP3 security stub record")
        if not isinstance(plain, (bytes, bytearray)):
            raise TypeError("edited member plaintext must be bytes")
        plain_bytes = bytes(plain)
        if update_checksum:
            new_adler = zlib.adler32(plain_bytes) & 0xFFFFFFFF
            filtered = (
                _apply_transform(transform, plain_bytes, new_adler)
                if member.protected
                else plain_bytes
            )
            changes[record_id] = (filtered, new_adler)
        else:
            filtered = (
                _apply_transform(transform, plain_bytes, member.adler32)
                if member.protected
                else plain_bytes
            )
            changes[record_id] = filtered
    rebuild_append(source, destination, index, changes, update_checksum=update_checksum)


class MissingProbeRange(Exception):
    """Raised when reading an XP3 index during probe requires an unfetched byte range."""

    def __init__(self, path, offset, length):
        super().__init__(f"missing probe range {path}@{offset}+{length}")
        self.path = path
        self.offset = offset
        self.length = length


def _safe_relative_path(root, relative):
    normalized = relative.replace("\\", "/")
    if (
        ":" in normalized
        or normalized.startswith("/")
        or any(part in ("", ".", "..") for part in normalized.split("/"))
    ):
        raise ValueError("invalid relative resource path")
    base = Path(root).resolve()
    target = (base / normalized).resolve()
    if not target.is_relative_to(base):
        raise ValueError("resource path escapes sourceDirectory")
    return target


class ProbeReader:
    """File-like read-only stream backed by CLI v1 probe header + probeRanges."""

    def __init__(self, request, file_info, *, max_single_read=1 << 20):
        self.path = file_info["path"]
        self.size = int(file_info["length"])
        self.position = 0
        self.max_single_read = max(4096, min(1 << 20, int(max_single_read)))
        self.ranges = []
        header_bytes = int(file_info.get("headerBytes", 0))
        head_file = _safe_relative_path(request["sourceDirectory"], self.path)
        if header_bytes > 0 or request.get("probeFiles") is None:
            self.ranges.append((0, head_file.read_bytes()))
        for part in request.get("probeRanges") or ():
            if part.get("path") == self.path:
                self.ranges.append((int(part["offset"]), Path(part["dataPath"]).read_bytes()))
        self.ranges.sort(key=lambda item: item[0])

    def tell(self):
        return self.position

    def seek(self, offset, whence=0):
        if whence == 0:
            self.position = offset
        elif whence == 1:
            self.position += offset
        elif whence == 2:
            self.position = self.size + offset
        else:
            raise ValueError("invalid seek whence")
        return self.position

    def read(self, count=-1):
        if self.position < 0:
            raise ValueError("invalid XP3 read offset")
        if self.position >= self.size:
            return b""
        want = self.size - self.position if count < 0 else min(count, self.size - self.position)
        out = bytearray()
        while len(out) < want:
            block = next(
                ((start, data) for start, data in self.ranges if start <= self.position < start + len(data)),
                None,
            )
            if block is None:
                following = min(
                    (start for start, _ in self.ranges if start > self.position),
                    default=self.size,
                )
                remaining_to_eof = following - self.position
                # When seeking to an XP3 index near EOF, request the whole tail (up to max_single_read)
                # so the header and compressed index arrive in one round when possible.
                if want <= 32 and remaining_to_eof <= self.max_single_read:
                    request_len = remaining_to_eof
                else:
                    request_len = min(
                        8 << 20,
                        remaining_to_eof,
                        max(65536, want - len(out)),
                    )
                raise MissingProbeRange(self.path, self.position, request_len)
            start, data = block
            rel = self.position - start
            take = min(want - len(out), len(data) - rel)
            out.extend(data[rel : rel + take])
            self.position += take
        return bytes(out)


def probe_index(request, file_info, *, retain_records=False, max_single_read=1 << 20):
    """Read an hnfn XP3 index from CLI v1 probeFiles/probeRanges without touching the full archive.

    Returns ("index", Index) when all needed bytes are available, or
    ("read", [{"path": ..., "offset": ..., "length": ...}, ...]) when more
    probeReads are needed. Raises ValueError/struct.error/zlib.error if invalid.
    """
    reader = ProbeReader(request, file_info, max_single_read=max_single_read)
    try:
        return "index", read_index(reader, retain_records=retain_records)
    except MissingProbeRange as missing:
        reads = []
        pos = missing.offset
        remain = missing.length
        while remain > 0:
            step = min(remain, reader.max_single_read)
            reads.append(dict(path=missing.path, offset=pos, length=step))
            pos += step
            remain -= step
        return "read", reads


def rebuild_append(source, destination, index, changes, *, update_checksum=False):
    """Append replacement filtered member bytes while preserving all original records.

    When update_checksum is False (typical when original adlr serves as both the
    hnfn lookup key and the CxDec filter key), changes maps record_id -> filtered_bytes
    and keeps existing adlr/hnfn values unchanged.

    When update_checksum is True, changes maps record_id -> (filtered_bytes, new_adler32)
    and updates both File/adlr and the unique matching hnfn record, rejecting hash collisions.
    """
    source, destination = Path(source), Path(destination)
    if source.resolve() == destination.resolve():
        raise ValueError("XP3 output path must differ from source archive")
    if not index.records:
        raise ValueError("index was opened with retain_records=False")
    unknown = set(changes) - index.by_record_id.keys()
    if unknown:
        raise ValueError(f"unknown XP3 record_id: {sorted(unknown)[:4]}")
    destination.parent.mkdir(parents=True, exist_ok=True)
    if not changes:
        shutil.copyfile(source, destination)
        return

    file_replacements = {}
    hnfn_replacements = {}
    if update_checksum:
        seen_new_hashes = set()
        for record_id, entry in changes.items():
            member = index.by_record_id[record_id]
            if member.stub:
                raise ValueError("cannot replace XP3 security stub record")
            if not isinstance(entry, tuple) or len(entry) != 2:
                raise TypeError("update_checksum=True expects (filtered_bytes, new_adler32)")
            _, new_hash = entry
            if type(new_hash) is not int or not 0 <= new_hash <= 0xFFFFFFFF:
                raise ValueError("invalid replacement adler32 checksum")
            positions = index.hnfn_positions.get(member.adler32, ())
            if len(positions) > 1 or (
                new_hash != member.adler32
                and (new_hash in index.hnfn_by_hash or new_hash in seen_new_hashes)
            ):
                raise ValueError("ambiguous hnfn checksum update or collision")
            seen_new_hashes.add(new_hash)
            if len(positions) == 1:
                pos = positions[0]
                _, body = index.records[pos]
                hnfn_replacements[pos] = struct.pack("<I", new_hash) + body[4:]

    shutil.copyfile(source, destination)
    with destination.open("r+b") as stream:
        stream.seek(0, 2)
        for record_id, payload in changes.items():
            member = index.by_record_id[record_id]
            if member.stub:
                raise ValueError("cannot replace XP3 security stub record")
            if update_checksum:
                filtered, new_hash = payload
            else:
                filtered, new_hash = payload, member.adler32
            if not isinstance(filtered, (bytes, bytearray)):
                raise TypeError("replacement member payload must be bytes")
            raw_bytes = bytes(filtered)
            if len(raw_bytes) > MAX_MEMBER:
                raise ValueError("replacement XP3 member exceeds size budget")
            packed = zlib.compress(raw_bytes)
            offset = stream.tell()
            stream.write(packed)
            fields = dict(member.parts)
            info = fields[b"info"]
            fields[b"info"] = info[:4] + struct.pack("<QQ", len(raw_bytes), len(packed)) + info[20:]
            fields[b"segm"] = struct.pack("<IQQQ", 1, offset, len(raw_bytes), len(packed))
            if update_checksum:
                fields[b"adlr"] = struct.pack("<I", new_hash)
            file_replacements[record_id] = b"".join(
                _chunk(tag, fields[tag]) for tag, _ in member.parts
            )

        rebuilt_records = []
        for pos, (tag, body) in enumerate(index.records):
            if pos in file_replacements:
                rebuilt_records.append(_chunk(tag, file_replacements[pos]))
            elif pos in hnfn_replacements:
                rebuilt_records.append(_chunk(tag, hnfn_replacements[pos]))
            else:
                rebuilt_records.append(_chunk(tag, body))
        raw_index = b"".join(rebuilt_records)
        packed_index = zlib.compress(raw_index)
        if max(len(raw_index), len(packed_index)) > MAX_INDEX:
            raise ValueError("rebuilt XP3 index exceeds budget")
        index_at = stream.tell()
        stream.write(b"\x01" + struct.pack("<QQ", len(packed_index), len(raw_index)) + packed_index)
        stream.seek(index.pointer_offset)
        stream.write(struct.pack("<Q", index_at))


_FONT_PATTERNS = ("*.otf", "*.ttf", "*.ttc", "*.otc", "*.tft", "*embfont*", "*font*.tjs")
_SCRIPT_EXT_PRIORITY = (".scn", ".ks", ".tjs")


def _pick_distinct_length_samples(candidates, limit=3):
    """Pick bounded script samples favoring distinct non-zero sizes for filter verification."""
    non_empty = [m for m in candidates if m.raw_size > 0]
    if not non_empty:
        return []
    non_empty.sort(key=lambda m: (not m.protected, m.raw_size, m.record_id))
    chosen = []
    seen_sizes = set()
    # Pick smallest, median, and a larger distinct-length candidate when available.
    ordered_indices = [0]
    if len(non_empty) >= 2:
        ordered_indices.append(len(non_empty) // 2)
    if len(non_empty) >= 3:
        ordered_indices.append(len(non_empty) - 1)
    for idx in ordered_indices:
        member = non_empty[idx]
        if member.raw_size not in seen_sizes and len(chosen) < limit:
            chosen.append(member)
            seen_sizes.add(member.raw_size)
    if len(chosen) < limit:
        for member in non_empty:
            if member not in chosen and member.raw_size not in seen_sizes:
                chosen.append(member)
                seen_sizes.add(member.raw_size)
                if len(chosen) >= limit:
                    break
    if len(chosen) < limit:
        for member in non_empty:
            if member not in chosen:
                chosen.append(member)
                if len(chosen) >= limit:
                    break
    return [
        dict(
            recordId=m.record_id,
            displayName=m.display_name,
            rawSize=m.raw_size,
            protected=m.protected,
            adler32=f"{m.adler32:08x}",
        )
        for m in chosen
    ]


def inspect_archive(stream):
    index = read_index(stream, retain_records=False)
    extensions = Counter()
    font_members = []
    scripts_by_ext = {ext: [] for ext in _SCRIPT_EXT_PRIORITY}
    for member in index.members:
        if member.stub:
            continue
        names = member.names or (member.alias,)
        matched_script_ext = None
        for name in names:
            lower = name.casefold()
            ext = Path(name).suffix.lower() or "(none)"
            extensions[ext] += 1
            if matched_script_ext is None and ext in scripts_by_ext:
                matched_script_ext = ext
            if len(font_members) < 16 and any(fnmatchcase(lower, pat) for pat in _FONT_PATTERNS):
                if name not in font_members:
                    font_members.append(name)
        if matched_script_ext is not None:
            scripts_by_ext[matched_script_ext].append(member)
    top_exts = [dict(ext=ext, count=count) for ext, count in extensions.most_common(16)]
    script_samples = []
    for ext in _SCRIPT_EXT_PRIORITY:
        if scripts_by_ext[ext]:
            script_samples = _pick_distinct_length_samples(scripts_by_ext[ext], limit=3)
            break
    return dict(
        protocolVersion=1,
        operation="inspect",
        success=True,
        entries=len(index.members),
        hnfnCount=index.hnfn_count,
        protectedEntries=sum(m.protected for m in index.members),
        stubEntries=sum(m.stub for m in index.members),
        collisions=index.collisions,
        topExtensions=top_exts,
        hasScn=bool(scripts_by_ext[".scn"]),
        hasKs=bool(scripts_by_ext[".ks"]),
        hasTjs=bool(scripts_by_ext[".tjs"]),
        hasFonts=bool(font_members),
        fontMembers=font_members,
        scriptSamples=script_samples,
    )


def list_members_report(stream, patterns):
    index = read_index(stream, retain_records=False)
    matched = find_members(index, patterns)
    items = []
    chars = 0
    for member in matched:
        row = dict(
            recordId=member.record_id,
            alias=member.alias,
            names=list(member.names),
            protected=member.protected,
            rawSize=member.raw_size,
            adler32=f"{member.adler32:08x}",
        )
        encoded = len(member.alias) + sum(len(n) for n in member.names)
        if len(items) < 64 and chars + encoded <= 8192:
            items.append(row)
            chars += encoded
    return dict(
        protocolVersion=1,
        operation="list_members",
        success=True,
        entries=len(index.members),
        hnfnCount=index.hnfn_count,
        collisions=index.collisions,
        matched=len(matched),
        members=items,
        truncated=len(items) < len(matched),
    )


def main():
    operation = "inspect"
    try:
        body = sys.stdin.buffer.read(65537)
        if len(body) > 65536:
            raise ValueError("request exceeds 64 KiB")
        request = json.loads(body)
        if not isinstance(request, dict) or request.get("operation") not in ("inspect", "list_members"):
            raise ValueError("operation must be inspect or list_members")
        operation = request["operation"]
        with Path(request.get("input")).open("rb") as stream:
            if operation == "inspect":
                result = inspect_archive(stream)
            else:
                result = list_members_report(stream, request.get("patterns"))
    except (OSError, ValueError, TypeError, struct.error, zlib.error) as error:
        result = dict(protocolVersion=1, operation=operation, success=False, reason=str(error)[:400])
    print(json.dumps(result, ensure_ascii=True, separators=(",", ":")))
    return 0 if result["success"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
