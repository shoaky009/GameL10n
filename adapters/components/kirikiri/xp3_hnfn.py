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


def inspect_archive(stream):
    index = read_index(stream, retain_records=False)
    extensions = Counter()
    for member in index.members:
        if member.stub:
            continue
        names = member.names or (member.alias,)
        for name in names:
            ext = Path(name).suffix.lower() or "(none)"
            extensions[ext] += 1
    top_exts = [dict(ext=ext, count=count) for ext, count in extensions.most_common(16)]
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
