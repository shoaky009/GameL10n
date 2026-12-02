import base64
from pathlib import Path
import struct
import sys
import tempfile
import unittest
import zlib

sys.path.insert(0, str(Path(__file__).resolve().parents[3]))
from adapters.components.system4_fnl import glyph_index, probe


def make_font(fonts):
    """Build independent FNA tables. Each row gives width and raw bitmap bytes."""
    index_size = 4 + sum(4 + sum(12 + 10 * len(rows) for _, rows in strikes) for strikes in fonts)
    index = bytearray(struct.pack("<I", len(fonts)))
    images = bytearray()
    for strikes in fonts:
        index.extend(struct.pack("<I", len(strikes)))
        for height, rows in strikes:
            index.extend(struct.pack("<III", height, 0, len(rows)))
            for width, pixels in rows:
                if pixels is None:
                    index.extend(struct.pack("<HII", width, 0, 0))
                else:
                    packed = zlib.compress(pixels)
                    index.extend(struct.pack("<HII", width, 16 + index_size + len(images), len(packed)))
                    images.extend(packed)
    return bytearray(struct.pack("<4sIII", b"FNA\0", 0, 16 + len(index) + len(images), len(index))
                     + index + images)


class System4FnlTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.font = Path(temp.name) / "font.fnl"

    def test_check_selected_font_height_and_real_codes(self):
        # Slots 0x21 through 0x23 hold ink, no record payload, and scanline padding only.
        rows = [(0, None), (5, b"\x80"), (5, None), (5, b"\x01\xff")]
        self.font.write_bytes(make_font([[(2, [(5, None)]), (3, rows)], [(3, [(5, None)])]]))
        self.assertEqual([s["glyphCount"] for s in probe({"file": self.font})["strikes"]], [1, 4, 1])
        wanted = base64.b64encode(bytes.fromhex("40000000") + bytes(8)).decode()
        data = probe(dict(file=self.font, font=0, height=3, codes={" ": 0x20, "请": 0x21, "大": 0x22,
                          "石": 0x23, "索": 0x81ad, "无": None}, expected={"请": wanted}))
        self.assertEqual(data["missing"], {"大": "noBitmap", "石": "blankBitmap",
                                          "索": "noSlot", "无": "unencodable"})
        self.assertEqual(data["mismatched"], ["请"])
        old = probe(dict(file=self.font, font=1, height=3, codes={"请": 0x21}))
        self.assertEqual(old["missing"], {"请": "noSlot"})
        request = dict(file=self.font, font=0, height=3, codes={"请": 0x21})
        original = base64.b64encode(b"\x80" + bytes(11)).decode()
        self.assertEqual(probe(dict(request, expected={"请": original}))["mismatched"], [])

    def test_malformed_record_rejects_selected_glyph(self):
        request = dict(file=self.font, font=0, height=2, codes={"请": 0x20})
        for glyph in [bytes(9), b"\x80"]:
            data = make_font([[(2, [(4, glyph)])]])
            if len(glyph) == 1:
                struct.pack_into("<I", data, 38, 0xffff)
            self.font.write_bytes(data)
            with self.assertRaises(ValueError):
                probe(request)

    def test_encoded_slot_boundaries(self):
        for code, index in [(0x20, 0), (0x7e, 94), (0xa1, 95), (0xdf, 157),
                            (0x8140, 158), (0x8180, 221), (0xe040, 158 + 31 * 188),
                            (0xfcfc, 158 + 60 * 188 - 1)]:
            self.assertEqual(glyph_index(code), index)
        for code in (0x19, 0x80, 0x817f, 0xa040, 0xe0fd, 0xfd40, 0x10000):
            self.assertIsNone(glyph_index(code))


if __name__ == "__main__":
    unittest.main()
