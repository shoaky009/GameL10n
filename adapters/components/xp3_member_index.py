"""List display names from a complete XP3 File index without decoding members."""
from fnmatch import fnmatchcase
import json
from pathlib import Path
import struct
import sys
import zlib

sys.path.insert(0, str(Path(__file__).resolve().parent))
from xp3_adler import MAX_ENTRIES, _chunks, read_index_data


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


def main():
    try:
        body = sys.stdin.buffer.read(65537)
        if len(body) > 65536:
            raise ValueError("request exceeds 64 KiB")
        request = json.loads(body)
        if not isinstance(request, dict) or request.get("operation") != "list_members":
            raise ValueError("operation must be list_members")
        with Path(request.get("input")).open("rb") as stream:
            result = list_members(stream, request.get("patterns"))
    except (OSError, ValueError, TypeError, struct.error, zlib.error) as error:
        result = dict(protocolVersion=1, operation="list_members", success=False, reason=str(error)[:400])
    print(json.dumps(result, ensure_ascii=True, separators=(",", ":")))
    return 0 if result["success"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
