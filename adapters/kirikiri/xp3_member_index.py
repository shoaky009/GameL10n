"""Inspect the bounded XP3 index without reading member payloads."""
from fnmatch import fnmatchcase
import json
from pathlib import Path
import struct
import sys
import zlib

sys.path.insert(0, str(Path(__file__).resolve().parent))
from xp3_adler import MAX_ENTRIES, _chunks, read_index_data

MAX_SUMMARY_VALUES = 16
MAX_ISSUES = 8


def iter_records(data):
    """Yield (offset, tag, body) from a complete bounded index or File body."""
    offset = 0
    for tag, body in _chunks(data):
        yield offset, tag, body
        offset += 12 + len(body)


def _display_name(info):
    if len(info) < 22:
        raise ValueError("truncated XP3 info")
    units, = struct.unpack_from("<H", info, 20)
    end = 22 + 2 * units
    if not 0 < units <= 4096 or end > len(info) or info[end:] not in (b"", b"\0\0"):
        raise ValueError("unsupported XP3 info/name layout")
    name = info[22:end].decode("utf-16le")
    if "\0" in name:
        raise ValueError("NUL in XP3 member name")
    return name


def list_members(stream, patterns):
    """Query display names in the complete File index, independently of member filters."""
    if not isinstance(patterns, list) or not 1 <= len(patterns) <= 16 or any(
        not isinstance(pattern, str) or not 0 < len(pattern) <= 256 for pattern in patterns
    ):
        raise ValueError("patterns must contain 1..16 member name globs of at most 256 characters")
    patterns = [p.casefold() for p in patterns]
    names = []
    entries = matched = name_chars = 0
    for tag, body in _chunks(read_index_data(stream)[0]):
        if tag != b"File":
            continue
        entries += 1
        if entries > MAX_ENTRIES:
            raise ValueError("XP3 entry count budget exceeded")
        infos = [value for section, value in _chunks(body) if section == b"info"]
        if len(infos) != 1:
            raise ValueError("expected one XP3 info section per File")
        name = _display_name(infos[0])
        if any(fnmatchcase(name.casefold(), pattern) for pattern in patterns):
            matched += 1
            if len(names) < 64 and name_chars + len(name) <= 8192:
                names.append(name)
                name_chars += len(name)
    return dict(protocolVersion=1, operation="list_members", success=True, entries=entries,
                matched=matched, names=names, truncated=len(names) < matched)


def _record_tag(tag):
    if all(32 <= value <= 126 for value in tag):
        return tag.decode("ascii")
    return "0x" + tag.hex()


def _count_value(counts, value):
    if value in counts or len(counts) < MAX_SUMMARY_VALUES:
        counts[value] = counts.get(value, 0) + 1
        return 0
    return 1


def _count_tag(counts, tag, size):
    label = _record_tag(tag)
    if label not in counts:
        if len(counts) >= MAX_SUMMARY_VALUES:
            return 1
        counts[label] = dict(tag=label, count=0, bytes=0, minBytes=size, maxBytes=size)
    stats = counts[label]
    stats["count"] += 1
    stats["bytes"] += size
    stats["minBytes"] = min(stats["minBytes"], size)
    stats["maxBytes"] = max(stats["maxBytes"], size)
    return 0


def _inspect_name(info, flags, tail_lengths, overflow):
    if len(info) < 22:
        return "truncatedInfo"
    flag, = struct.unpack_from("<I", info)
    overflow["infoFlags"] += _count_value(flags, flag)
    units, = struct.unpack_from("<H", info, 20)
    end = 22 + 2 * units
    if not 0 < units <= 4096 or end > len(info):
        return "invalidLength"
    tail_bytes = len(info) - end
    overflow["nameTailBytes"] += _count_value(tail_lengths, tail_bytes)
    if tail_bytes not in (0, 2) or (tail_bytes and info[-2:] != b"\0\0"):
        return "unsupportedTail"
    try:
        name = info[22:end].decode("utf-16le")
    except UnicodeDecodeError:
        return "invalidUtf16"
    return "embeddedNul" if "\0" in name else "valid"


def inspect_index(stream):
    """Summarize record layouts and name-field diagnostics without interpreting auxiliary data."""
    data, archive_size, header_end, index_at, index_end = read_index_data(stream)
    top_tags, file_tags, flags, tail_lengths = {}, {}, {}, {}
    name_status = dict.fromkeys(("valid", "missingInfo", "duplicateInfo", "truncatedInfo",
                                "invalidLength", "invalidUtf16", "embeddedNul", "unsupportedTail"), 0)
    overflow = dict.fromkeys(("topLevelTags", "fileTags", "infoFlags", "nameTailBytes"), 0)
    issues = []
    entries = top_records = file_records = 0
    auxiliary = malformed = False
    for offset, tag, body in iter_records(data):
        top_records += 1
        overflow["topLevelTags"] += _count_tag(top_tags, tag, len(body))
        if tag != b"File":
            auxiliary = True
            continue
        entries += 1
        if entries > MAX_ENTRIES:
            raise ValueError("XP3 entry count budget exceeded")
        info = None
        required = dict.fromkeys((b"info", b"segm", b"adlr"), 0)
        for section, value in _chunks(body):
            file_records += 1
            overflow["fileTags"] += _count_tag(file_tags, section, len(value))
            if section in required:
                required[section] += 1
                if section == b"info":
                    info = value
            else:
                auxiliary = True
        if required[b"info"] == 0:
            status = "missingInfo"
        elif required[b"info"] > 1:
            status = "duplicateInfo"
        else:
            status = _inspect_name(info, flags, tail_lengths, overflow)
        name_status[status] += 1
        if status != "valid" or any(count != 1 for count in required.values()):
            malformed = True
            if len(issues) < MAX_ISSUES:
                reason = status if status != "valid" else "missing or duplicate standard section"
                issues.append(dict(entry=entries, indexOffset=offset, reason=reason))
    layout = "standard"
    if malformed or not entries:
        layout = "unrecognized"
    elif auxiliary:
        layout = "auxiliary"
    return dict(protocolVersion=1, operation="inspect_index", success=True,
                archiveBytes=archive_size, headerBytes=header_end, indexOffset=index_at,
                indexBytes=len(data), storedIndexBytes=index_end - index_at,
                entries=entries, topLevelRecords=top_records, fileRecords=file_records, layout=layout,
                topLevelTags=list(top_tags.values()), fileTags=list(file_tags.values()),
                infoFlags=[dict(flags=value, count=count) for value, count in flags.items()],
                nameTailBytes=[dict(bytes=value, count=count) for value, count in tail_lengths.items()],
                nameStatus=name_status, overflow=overflow, issues=issues)


def main():
    operation = "list_members"
    try:
        body = sys.stdin.buffer.read(65537)
        if len(body) > 65536:
            raise ValueError("request exceeds 64 KiB")
        request = json.loads(body)
        if not isinstance(request, dict) or request.get("operation") not in ("list_members", "inspect_index"):
            raise ValueError("operation must be list_members or inspect_index")
        operation = request["operation"]
        with Path(request.get("input")).open("rb") as stream:
            if operation == "inspect_index":
                result = inspect_index(stream)
            else:
                result = list_members(stream, request.get("patterns"))
    except (OSError, ValueError, TypeError, struct.error, zlib.error) as error:
        result = dict(protocolVersion=1, operation=operation, success=False, reason=str(error)[:400])
    print(json.dumps(result, ensure_ascii=True, separators=(",", ":")))
    return 0 if result["success"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
