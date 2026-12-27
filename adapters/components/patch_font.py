"""Prepare a privately named standalone SFNT face for a game font slot."""
import hashlib
import io
import struct

from .sfnt import _font_coverage, read_tables, write_tables


def _instance_names(fvar):
    """Explicit PostScript names in fvar use name IDs outside the standard family records."""
    if fvar is None:
        return {}
    offset, _, axes, axis_size, count, size = struct.unpack_from(">6H", fvar, 4)
    minimum = 4 + 4 * axes
    offset += axes * axis_size
    if size < minimum or offset + count * size > len(fvar):
        raise ValueError("invalid fvar instance directory")
    names = {}
    if size >= minimum + 2:
        for index in range(count):
            name_id = struct.unpack_from(">H", fvar, offset + index * size + minimum)[0]
            if name_id >= 256 and name_id != 0xffff:
                names[name_id] = index
    return names


def _rename(table, family, instances):
    # Retain original style, license, axis names and format 1 language-tag records.
    fmt, count, pool = struct.unpack_from(">3H", table)
    if fmt not in (0, 1) or not 6 + 12 * count <= pool <= len(table):
        raise ValueError("invalid OpenType name table")
    postscript = "".join(c for c in family if c.isascii() and c.isalnum())
    if postscript != family:
        postscript = (postscript or "Patch") + hashlib.sha256(family.encode()).hexdigest()[:8]
    output = bytearray(table)
    appended = {}
    family_set = False
    records = list(struct.iter_unpack(">6H", table[6:6 + 12 * count]))
    styles = {}
    for platform, encoding, language, name_id, size, offset in records:
        if pool + offset + size > len(table):
            raise ValueError("invalid OpenType name string offset")
        if name_id in (2, 17):
            styles[platform, encoding, language, name_id] = table[pool + offset:pool + offset + size]
    for index, (platform, encoding, language, name_id, size, offset) in enumerate(records):
        if name_id not in (1, 3, 4, 6, 16, 21, 25) and name_id not in instances:
            continue
        if platform in (0, 3):
            codec = "utf-16-be"
        elif platform == 1:
            # ASCII is common to legacy Macintosh encodings used by OpenType fonts.
            codec = "ascii"
        else:
            raise ValueError(f"unsupported name encoding {platform}/{encoding}")
        old = table[pool + offset:pool + offset + size]
        style = (styles.get((platform, encoding, language, 17)) or
                 styles.get((platform, encoding, language, 2)) or b"")
        family_name = family if family.isascii() or platform != 1 else postscript
        raw = family_name.encode(codec)
        if name_id in instances:
            raw = f"{postscript}-{instances[name_id] + 1}".encode(codec)
        elif name_id == 3:
            raw = (postscript + "-" + hashlib.sha256(old).hexdigest()[:16]).encode(codec)
        elif name_id == 4 and style and style != "Regular".encode(codec):
            raw += " ".encode(codec) + style
        elif name_id == 6:
            suffix = old.decode(codec).partition("-")[2]
            if not suffix and style:
                suffix = "".join(c for c in style.decode(codec, errors="ignore") if c.isascii() and c.isalnum())
            raw = (postscript + ("-" + suffix if suffix else ""))[:63].encode(codec)
        elif name_id == 25:
            raw = postscript.encode(codec)
        family_set |= name_id == 1 and platform in (0, 3)
        if raw not in appended:
            appended[raw] = len(output) - pool
            output.extend(raw)
        struct.pack_into(">2H", output, 6 + 12 * index + 8, len(raw), appended[raw])
    if not family_set:
        raise ValueError("font has no Unicode family name")
    return output


def derive(source, family, line_metrics=None):
    """Return a renamed TTF/OTF. Optional ascent/descent/lineGap are in source font units."""
    if not isinstance(family, str) or not family.strip() or "\0" in family or len(family.encode("utf-16-le")) > 62:
        raise ValueError("family must contain 1..31 UTF-16 code units")
    if len(source) > 64 << 20:
        raise ValueError("font exceeds 64 MiB")
    try:
        tables = read_tables(source)
        tables[b"name"] = _rename(tables[b"name"], family, _instance_names(tables.get(b"fvar")))
        if line_metrics is not None:
            ascent = line_metrics["ascent"]
            descent = line_metrics["descent"]
            gap = line_metrics.get("lineGap", 0)
            if (any(type(v) is not int for v in (ascent, descent, gap)) or
                    not 0 < ascent <= 32767 or not 0 <= descent <= 32767 or not -32768 <= gap <= 32767):
                raise ValueError("invalid ascent, descent or lineGap in font units")
            struct.pack_into(">hhh", tables[b"hhea"], 4, ascent, -descent, gap)
            struct.pack_into(">hhhHH", tables[b"OS/2"], 68, ascent, -descent, gap, ascent, descent)
        return write_tables(source[:4], tables)
    except (KeyError, struct.error) as error:
        raise ValueError("incomplete or unrepresentable SFNT font tables: " + str(error)) from error


def coverage(font, texts, *, face_index=0):
    """Check distinct display characters in a string or iterable of translated strings."""
    return coverage_stream(io.BytesIO(font), texts, face_index=face_index)


def coverage_stream(stream, texts, *, face_index=0):
    """Check the selected SFNT/TTC face, including empty TrueType glyphs."""
    chars = set()
    for line in (texts,) if isinstance(texts, str) else texts:
        chars.update(line)
    points = {ord(c) for c in chars if ord(c) >= 32 and not 0x7f <= ord(c) <= 0x9f}
    contextual = {cp for cp in points if cp in (0x200c, 0x200d) or
                  0xfe00 <= cp <= 0xfe0f or 0xe0100 <= cp <= 0xe01ef}
    points -= contextual
    covered, empty = _font_coverage(stream, face_index, points)
    if covered is None:
        raise ValueError("font has no cmap")
    result = dict(tested=len(points), missing=[chr(cp) for cp in sorted(points - covered)],
                  sequenceDependent=[chr(cp) for cp in sorted(contextual)])
    if empty:
        result["emptyGlyphs"] = [chr(cp) for cp in sorted(empty)]
    return result
