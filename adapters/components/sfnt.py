"""SFNT table I/O and Unicode cmap lookup shared by font adapters."""
from bisect import bisect_left, bisect_right
from pathlib import Path
import struct


# Representative characters used by the host and generated font adapters.
CHINESE_PROBE = Path(__file__).with_name('zh-hans-probe.txt').read_text(encoding='utf-8').strip()


def _u16(data, offset):
    return struct.unpack_from(">H", data, offset)[0]


def _u32(data, offset):
    return struct.unpack_from(">I", data, offset)[0]


def _font_directory(stream, face_index):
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
    tables = {}
    for at in range(0, length, 16):
        tag, _, offset, count = struct.unpack_from(">4sIII", directory, at)
        if offset + count > size:
            raise ValueError("SFNT table exceeds bounds")
        tables[tag] = (offset, count)
    return tables


def _read_table(stream, tables, tag):
    if tag not in tables:
        return None
    offset, count = tables[tag]
    if count > 64 << 20:
        raise ValueError("SFNT table exceeds bounds")
    stream.seek(offset)
    data = stream.read(count)
    if len(data) != count:
        raise ValueError("SFNT table truncated")
    return data


def _font_table(stream, face_index, tag):
    return _read_table(stream, _font_directory(stream, face_index), tag)


def _cmap_glyphs(cmap_data, codepoints):
    if len(cmap_data) < 4:
        return {}
    num_subtables = _u16(cmap_data, 2)
    if 4 + num_subtables * 8 > len(cmap_data):
        return {}
    glyphs = {}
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
                    glyph = first + (cp - start)
                    if glyph:
                        glyphs.setdefault(cp, glyph)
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
                        glyphs.setdefault(cp, glyph)
        if len(glyphs) == len(targets):
            break
    return glyphs


def _needs_ink(cp):
    # The standalone Ren'Py overlay can run where chr() accepts only 8-bit values.
    # Spaces, format controls and fillers can intentionally have no outline.
    return not (cp in (0x20, 0xa0, 0xad, 0x34f, 0x61c, 0x1680, 0x2800, 0x3000, 0x3164, 0xfeff, 0xffa0)
                or 0x115f <= cp <= 0x1160 or 0x17b4 <= cp <= 0x17b5 or 0x180b <= cp <= 0x180f
                or 0x2000 <= cp <= 0x200f or 0x2028 <= cp <= 0x202f or 0x205f <= cp <= 0x206f
                or 0xfe00 <= cp <= 0xfe0f or 0x1bca0 <= cp <= 0x1bca3
                or 0x1d173 <= cp <= 0x1d17a or 0xe0000 <= cp <= 0xe0fff)


def _font_coverage(stream, face_index, codepoints):
    """Check cmap and TrueType record headers without loading the outline table."""
    tables = _font_directory(stream, face_index)
    cmap = _read_table(stream, tables, b"cmap")
    if not cmap:
        return None, set()
    glyphs = _cmap_glyphs(cmap, codepoints)
    empty = set()
    # A color or bitmap strike can supply a glyph with no TrueType outline.
    if b"glyf" not in tables or any(tag in tables for tag in (b"COLR", b"SVG ", b"sbix", b"CBDT", b"EBDT", b"bdat")):
        return set(glyphs), empty
    head = _read_table(stream, tables, b"head")
    loca = _read_table(stream, tables, b"loca")
    if not head or len(head) < 52 or not loca or _u16(head, 50) not in (0, 1):
        return set(glyphs), empty
    # Short loca entries count two-byte units. Read in glyph order for file streams.
    base, length = tables[b"glyf"]
    offsets, scale = (struct.Struct(">II"), 1) if _u16(head, 50) else (struct.Struct(">HH"), 2)
    for cp, glyph in sorted(glyphs.items(), key=lambda item: item[1]):
        at = glyph * (offsets.size // 2)
        if at + offsets.size > len(loca):
            continue
        start, end = offsets.unpack_from(loca, at)
        if start > end or end * scale > length:
            continue
        if start < end:
            if (end - start) * scale < 2:
                continue
            stream.seek(base + start * scale)
            # Zero contours can still have instructions. Negative counts are composites.
            if stream.read(2) != b"\x00\x00":
                continue
        if _needs_ink(cp):
            empty.add(cp)
    return set(glyphs) - empty, empty


def font_weight(stream, face_index=0):
    """Report the file default used when the renderer does not select a weight."""
    tables = _font_directory(stream, face_index)
    fvar = _read_table(stream, tables, b"fvar")
    result = dict(variable=bool(fvar))
    if fvar and len(fvar) >= 16:
        start, _, count, stride = struct.unpack_from(">4H", fvar, 4)
        if stride >= 20 and start + count * stride <= len(fvar):
            for at in range(start, start + count * stride, stride):
                tag, minimum, default, maximum = struct.unpack_from(">4siii", fvar, at)
                if tag == b"wght":
                    return dict(variable=True, defaultWeight=default / 65536,
                                weightRange=[minimum / 65536, maximum / 65536])
    os2 = _read_table(stream, tables, b"OS/2")
    if os2 and len(os2) >= 6 and 1 <= _u16(os2, 4) <= 1000:
        result["defaultWeight"] = _u16(os2, 4)
    return result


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
