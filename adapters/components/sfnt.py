"""SFNT table I/O and Unicode cmap lookup shared by font adapters."""
from bisect import bisect_left, bisect_right
import struct


# High-frequency Simplified Chinese characters and punctuation for fast cmap coverage checks.
CHINESE_PROBE = (
    "的一是不了在人有我他这个们中来上大为和国地到以说时要就出会可也你对生能而子那得于着下自之年过发后作里"
    "用道行所然家种事成方多经么去法学如都同现当没动面起看定天分还进好小部其些主样理心她本前开但因只从想实"
    "日军者意无力它与长把机十民第公此已工使情明性知全三又关点正业外将两高间由问很最重并物手应战向头文体政"
    "美相见被利什二等产或新己制身果加西斯月话合回特代内信表化老给世位次度门任常先海通教儿原东声提立及比员"
    "解水名真论处走义各入几口认条平系气题活尔更别打女变四神总何电数安少报才结反受目太量再感建务做接必场件"
    "计管期市直德资命山金指克许统区保至队形社便空决治展马科司五基眼书非则听白却界达光放强即像难且权思王象"
    "，。！？、“”：；（）"
)


def _u16(data, offset):
    return struct.unpack_from(">H", data, offset)[0]


def _u32(data, offset):
    return struct.unpack_from(">I", data, offset)[0]


def _font_table(stream, face_index, tag):
    """Read one SFNT table without loading the glyph outlines at game startup."""
    stream.seek(0, 2)
    size = stream.tell()
    stream.seek(0)
    header = stream.read(12)
    if header[:4] == b"ttcf":
        count = _u32(header, 8)
        if not 0 <= face_index < count or 12 + 4 * count > size:
            raise ValueError("invalid TTC face index")
        stream.seek(12 + 4 * face_index)
        stream.seek(_u32(stream.read(4), 0))
        header = stream.read(12)
    elif face_index:
        raise ValueError("invalid single-font face index")
    if len(header) != 12 or header[:4] not in (b"\x00\x01\x00\x00", b"OTTO", b"true", b"typ1"):
        raise ValueError("unsupported font container")
    length = 16 * _u16(header, 4)
    directory = stream.read(length)
    if len(directory) != length:
        raise ValueError("SFNT table directory truncated")
    for at in range(0, length, 16):
        if directory[at:at + 4] == tag:
            offset, count = struct.unpack_from(">II", directory, at + 8)
            if offset + count > size or count > 64 << 20:
                raise ValueError("SFNT table exceeds bounds")
            stream.seek(offset)
            data = stream.read(count)
            if len(data) != count:
                raise ValueError("SFNT table truncated")
            return data
    return None


def _cmap_contains(cmap_data, codepoints):
    if len(cmap_data) < 4:
        return set()
    num_subtables = _u16(cmap_data, 2)
    if 4 + num_subtables * 8 > len(cmap_data):
        return set()
    covered = set()
    seen = set()
    targets = sorted(set(codepoints))
    for index in range(num_subtables):
        platform, encoding, offset = struct.unpack_from(">HHI", cmap_data, 4 + index * 8)
        unicode_table = platform == 0 or (platform == 3 and encoding in (1, 10))
        if not unicode_table or offset in seen or offset + 4 > len(cmap_data):
            continue
        seen.add(offset)
        fmt = _u16(cmap_data, offset)
        if fmt == 12 and offset + 16 <= len(cmap_data):
            groups = _u32(cmap_data, offset + 12)
            end_pos = offset + 16 + groups * 12
            if end_pos > len(cmap_data):
                continue
            for group in range(groups):
                start, end, first = struct.unpack_from(">III", cmap_data, offset + 16 + group * 12)
                if start > end:
                    continue
                for cp in targets[bisect_left(targets, start):bisect_right(targets, end)]:
                    if first + (cp - start) > 0:
                        covered.add(cp)
        elif fmt == 4 and offset + 14 <= len(cmap_data):
            seg_count = _u16(cmap_data, offset + 6) // 2
            ends = offset + 14
            starts = ends + seg_count * 2 + 2
            deltas = starts + seg_count * 2
            ranges = deltas + seg_count * 2
            if ranges + seg_count * 2 > len(cmap_data):
                continue
            for seg in range(seg_count):
                start = _u16(cmap_data, starts + seg * 2)
                end = _u16(cmap_data, ends + seg * 2)
                delta = _u16(cmap_data, deltas + seg * 2)
                range_pos = ranges + seg * 2
                base = _u16(cmap_data, range_pos)
                for cp in targets[bisect_left(targets, start):bisect_right(targets, min(end, 0xFFFE))]:
                    if base:
                        glyph_pos = range_pos + base + (cp - start) * 2
                        if glyph_pos + 2 > len(cmap_data):
                            continue
                        glyph = _u16(cmap_data, glyph_pos)
                        if glyph:
                            glyph = (glyph + delta) & 0xFFFF
                    else:
                        glyph = (cp + delta) & 0xFFFF
                    if glyph:
                        covered.add(cp)
        if len(covered) == len(targets):
            break
    return covered


def checksum(data):
    aligned = len(data) & ~3
    total = sum(value for value, in struct.iter_unpack(">I", memoryview(data)[:aligned]))
    return (total + int.from_bytes(data[aligned:].ljust(4, b"\0"), "big")) & 0xffffffff


def read_tables(source):
    """Read a standalone TrueType or OpenType face for editing."""
    if source[:4] not in (b"\0\1\0\0", b"OTTO"):
        raise ValueError("expected a standalone TTF or OTF font")
    count = _u16(source, 4)
    directory_end = 12 + 16 * count
    if not count or directory_end > len(source):
        raise ValueError("invalid SFNT directory")
    tables = {}
    total = directory_end
    for tag, _, offset, size in struct.iter_unpack(">4sIII", source[12:directory_end]):
        total += size
        if offset < directory_end or offset + size > len(source) or total > len(source) or tag in tables:
            raise ValueError("invalid SFNT table " + repr(tag))
        tables[tag] = bytearray(source[offset:offset + size])
    # Editing a signed font invalidates its digital signature.
    tables.pop(b"DSIG", None)
    return tables


def write_tables(signature, tables):
    struct.pack_into(">I", tables[b"head"], 8, 0)
    count = len(tables)
    offset = 12 + count * 16
    power = 1 << (count.bit_length() - 1)
    result = bytearray(offset + sum((len(table) + 3) & ~3 for table in tables.values()))
    struct.pack_into(">4s4H", result, 0, signature, count, power * 16, power.bit_length() - 1, (count - power) * 16)
    for index, (tag, table) in enumerate(sorted(tables.items())):
        struct.pack_into(">4sIII", result, 12 + index * 16, tag, checksum(table), offset, len(table))
        result[offset:offset + len(table)] = table
        if tag == b"head":
            head = offset
        offset += (len(table) + 3) & ~3
    struct.pack_into(">I", result, head + 8, (0xb1b0afba - checksum(result)) & 0xffffffff)
    return result
