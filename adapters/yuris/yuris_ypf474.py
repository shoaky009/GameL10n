"""YU-RIS YPF with CP932 names, FF name XOR and two verified directory layouts."""
from collections.abc import Callable
from dataclasses import dataclass
import struct
import zlib

from python.archives import yuris, yuris_482
from python.common.safety import validate_names


NAME_LENGTHS = dict(zip(yuris.SWAP_TABLE_00[::2], yuris.SWAP_TABLE_00[1::2]))
NAME_LENGTHS.update(zip(yuris.SWAP_TABLE_00[1::2], yuris.SWAP_TABLE_00[::2]))


@dataclass(frozen=True)
class Layout:
    row: struct.Struct
    offset: struct.Struct
    name_hash: Callable[[bytes], int]
    stored_hash: Callable[[bytes], int]


YPF32 = Layout(struct.Struct("<BBIIII"), struct.Struct("<I"), zlib.crc32, zlib.adler32)
YPF64 = Layout(struct.Struct("<BBIIQI"), struct.Struct("<Q"), yuris_482.murmur2, yuris_482.murmur2)
LAYOUTS = {466: YPF32, 474: YPF32, 481: YPF64, 482: YPF64, 487: YPF64}


def read_index(stream, *, max_entries, max_index_size, record_offsets=None):
    size = stream.seek(0, 2)
    stream.seek(0)
    header = stream.read(32)
    if len(header) != 32 or not header.startswith(b'YPF\0'):
        raise ValueError("expected a YPF archive")
    version, count, end = struct.unpack_from("<III", header, 4)
    layout = LAYOUTS.get(version)
    if layout is None:
        raise ValueError(f"unsupported YPF version: {version}")
    if not 0 < count <= max_entries or not 32 + count * (6 + layout.row.size) <= end <= min(size, max_index_size):
        raise ValueError("invalid YPF directory size")
    table = stream.read(end - 32)
    if len(table) != end - 32:
        raise ValueError("truncated YPF directory")
    entries = []
    pos = 0
    for ordinal in range(count):
        if pos + 5 > len(table):
            raise ValueError("truncated YPF directory")
        name_hash, length = struct.unpack_from("<IB", table, pos)
        length ^= 255
        length = NAME_LENGTHS.get(length, length)
        pos += 5
        if not length or pos + length + layout.row.size > len(table):
            raise ValueError("invalid YPF record length")
        raw_name = bytes(b ^ 255 for b in table[pos:pos + length])
        if layout.name_hash(raw_name) != name_hash:
            raise ValueError("YPF filename checksum mismatch")
        pos += length
        kind, packed, plain, stored, offset, checksum = layout.row.unpack_from(table, pos)
        if packed not in (0, 1) or (not packed and stored != plain) or not end <= offset <= size - stored:
            raise ValueError("invalid YPF member range or packing flag")
        if record_offsets is not None:
            record_offsets.append(32 + pos + 2)
        entries.append(yuris.IndexEntry(ordinal, raw_name.decode("cp932"), offset, stored, plain,
                                        bool(packed), kind, name_hash, checksum, b""))
        pos += layout.row.size
    if pos != end - 32:
        raise ValueError("unrecognized YPF directory layout")
    validate_names([entry.name for entry in entries])
    previous = None
    for entry in sorted(entries, key=lambda e: (e.offset, e.size)):
        # Several filenames can refer to one complete stored payload.
        extent = (entry.offset, entry.size, entry.unpacked_size, entry.packed, entry.checksum)
        if previous and entry.offset < previous[0] + previous[1] and extent != previous:
            raise ValueError("overlapping YPF members")
        previous = extent
    return yuris.ArchiveIndex(version, size, end, end, tuple(entries))


def read_member(stream, index, entry, maximum):
    stored = yuris.read_member(stream, index, entry, max_stored_size=maximum)
    if LAYOUTS[index.version] is YPF64:
        return yuris_482.decode_member(stored, entry, max_output=maximum)
    return yuris.decode_member(entry, stored, verify_checksum=True, max_output_size=maximum)


def patch_record(header, record, offset, entry, replacement):
    version, = struct.unpack_from("<I", header, 4)
    layout = LAYOUTS[version]
    if offset >= 1 << (8 * layout.offset.size):
        raise ValueError("rebuilt YPF member offset exceeds its format width")
    layout.offset.pack_into(header, record + 8, offset)
    if replacement is None:
        return None
    stored = zlib.compress(replacement) if entry.packed else replacement
    struct.pack_into("<II", header, record, len(replacement), len(stored))
    struct.pack_into("<I", header, record + 8 + layout.offset.size, layout.stored_hash(stored))
    return stored


def prioritize_script_sample(eligible, by_name, read, version, target_size):
    """Reserve one sample for a YSTB compiled from a user script listed in YSTL."""
    limit = 128 << 10
    catalogs = [(path, entry) for path, entry in by_name.items()
                if path.rsplit("/", 1)[-1] == "yst_list.ybn"
                and max(entry.size, entry.unpacked_size) <= limit]
    if len(catalogs) != 1 or len(eligible) < 2:
        return
    path, catalog = catalogs[0]
    directory = path.removesuffix("yst_list.ybn")
    if directory + "ysc.ybn" not in by_name:
        return
    try:
        data = read(catalog, limit)
        signature, revision, count = struct.unpack_from("<4sII", data)
        expected_revision = 488 if version == 487 else version
        tail = 16 if version == 466 else 20
        if signature != b"YSTL" or revision != expected_revision or not 0 < count <= (len(data) - 12) // (9 + tail):
            return
        position, ids, scripts = 12, set(), set()
        for ordinal in range(count):
            number, length = struct.unpack_from("<II", data, position)
            start = position + 8
            position = start + length + tail
            if not 0 < length <= 4096 or position > len(data) or number in ids:
                return
            ids.add(number)
            path = data[start:start + length].decode("cp932").replace("\\", "/").casefold()
            if revision == 488 and (number != ordinal or any(ord(char) < 32 for char in path)):
                return
            if path.endswith(".txt") and {"userscript", "story"}.intersection(path.split("/")[:-1]):
                scripts.add(directory + f"yst{number:05d}.ybn")
        if position != len(data):
            return
    except (ValueError, OSError, struct.error, zlib.error):
        return
    options = [(i, entry) for i, (_, entry) in enumerate(eligible)
               if entry.name.replace("\\", "/").casefold() in scripts]
    if options:
        # Compare relative size: a tiny startup stub is less representative than a longer scene.
        index, _ = min(options, key=lambda item: max(target_size / item[1].unpacked_size,
                                                     item[1].unpacked_size / target_size))
        eligible.insert(0, eligible.pop(index))
