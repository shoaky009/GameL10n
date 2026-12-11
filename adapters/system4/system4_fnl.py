"""Read System4 FNA font strikes and check the SJIS codes emitted by a script."""
import base64
import json
from struct import Struct
import sys
import zlib


HEADER = Struct("<4sIII")
COUNT = Struct("<I")
STRIKE = Struct("<III")
GLYPH = Struct("<HII")
MAX_STRIKES = 4096
MAX_BITMAP = 4 << 20


def glyph_index(code):
    """Return the FNL slot, including single-byte ASCII and half-width kana."""
    if 0x20 <= code <= 0x7e:
        return code - 0x20
    if 0xa1 <= code <= 0xdf:
        return code - 0x42
    lead, trail = divmod(code, 256)
    if 0x81 <= lead <= 0x9f:
        row = lead - 0x81
    elif 0xe0 <= lead <= 0xfc:
        row = 31 + lead - 0xe0
    else:
        return None
    if not 0x40 <= trail <= 0xfc or trail == 0x7f:
        return None
    return 158 + row * 188 + trail - 0x40 - (trail > 0x7f)


def read_record(stream, record, limit):
    if stream.tell() + record.size > limit:
        raise ValueError("Truncated FNL record")
    data = stream.read(record.size)
    if len(data) != record.size:
        raise ValueError("Truncated FNL record")
    return record.unpack(data)


def strikes(stream, size):
    magic, version, declared, index_size = read_record(stream, HEADER, size)
    end = HEADER.size + index_size
    if magic != b"FNA\0" or version != 0 or size != declared or end > size:
        raise ValueError("Unsupported FNL header or file length")
    families, = read_record(stream, COUNT, end)
    if not 0 < families <= MAX_STRIKES:
        raise ValueError("Invalid FNL font count")
    result = []
    for font in range(families):
        count, = read_record(stream, COUNT, end)
        if not 0 < count <= MAX_STRIKES - len(result):
            raise ValueError("Invalid FNL strike count")
        for _ in range(count):
            height, _, glyphs = read_record(stream, STRIKE, end)
            table = stream.tell()
            next_table = table + GLYPH.size * glyphs
            if not height or next_table > end:
                raise ValueError("Invalid FNL strike table")
            result.append((font, height, glyphs, table))
            stream.seek(next_table)
    if stream.tell() != end:
        raise ValueError("Unexpected trailing FNL index data")
    return result, end


def read_bitmap(stream, record_pos, height, index_end, file_end):
    stream.seek(record_pos)
    width, offset, compressed = read_record(stream, GLYPH, index_end)
    if offset == 0:
        return None
    stride = (width + 31) // 32 * 4
    capacity = stride * height
    if (offset < index_end or offset + compressed > file_end or not compressed
            or capacity > MAX_BITMAP or compressed > MAX_BITMAP):
        raise ValueError("Invalid FNL glyph bounds")
    stream.seek(offset)
    decoder = zlib.decompressobj()
    bits = decoder.decompress(stream.read(compressed), capacity + 1)
    if len(bits) > capacity or not decoder.eof or decoder.unused_data:
        raise ValueError("Invalid FNL glyph bitmap")
    # FNL can omit trailing zeroes from the uncompressed bitmap.
    return width, bits.ljust(capacity, b"\0")


def visible_bits(bits, width, height):
    """Drop scanline padding, including unused low bits of the last byte."""
    if not width:
        return b""
    stride = (width + 31) // 32 * 4
    whole, tail = divmod(width, 8)
    rows = bytearray()
    for row in range(height):
        start = row * stride
        rows.extend(bits[start:start + whole])
        if tail:
            rows.append(bits[start + whole] & (0xff << (8 - tail)))
    return rows


def probe(request):
    with open(request["file"], "rb") as stream:
        size = stream.seek(0, 2)
        stream.seek(0)
        entries, index_end = strikes(stream, size)
        if "codes" not in request:
            if any(field in request for field in ("font", "height", "expected")):
                raise ValueError("Supply codes to check a selected font and height")
            return {"strikes": [dict(font=f, height=h, glyphCount=n) for f, h, n, _ in entries]}
        font, height = request["font"], request["height"]
        if type(font) is not int or type(height) is not int:
            raise ValueError("Expected integer font and height")
        selected = [(n, table) for f, h, n, table in entries if f == font and h == height]
        if len(selected) != 1:
            raise ValueError("FNL font and height must identify one strike")
        count, table = selected[0]
        codes = request["codes"]
        expected = request.get("expected", {})
        if not isinstance(codes, dict) or not isinstance(expected, dict) or expected.keys() - codes.keys():
            raise ValueError("Expected character-to-code map and optional matching bitmaps")
        missing = {}
        mismatched = []
        for char, code in codes.items():
            if not isinstance(char, str) or len(char) != 1 or (code is not None and type(code) is not int):
                raise ValueError("Expected a single character and its encoded integer or null")
            if code is None:
                missing[char] = "unencodable"
                continue
            slot = glyph_index(code)
            if slot is None or slot >= count:
                missing[char] = "noSlot"
                continue
            bitmap = read_bitmap(stream, table + slot * GLYPH.size, height, index_end, size)
            if bitmap is None:
                if not char.isspace() or char in expected:
                    missing[char] = "noBitmap"
                continue
            width, bits = bitmap
            visible = visible_bits(bits, width, height)
            if not char.isspace() and not any(visible):
                missing[char] = "blankBitmap"
            elif char in expected:
                wanted = base64.b64decode(expected[char], validate=True)
                if len(wanted) != len(bits) or visible != visible_bits(wanted, width, height):
                    mismatched.append(char)
        return dict(font=font, height=height, checked=len(codes), missing=missing, mismatched=mismatched)


if __name__ == "__main__":
    try:
        print(json.dumps(probe(json.load(sys.stdin))))
    except (KeyError, TypeError, ValueError, OSError, zlib.error) as error:
        print(json.dumps(dict(error=str(error))))
        raise SystemExit(1)
