"""Exercise the rasterizer protocol using KiriKiri TFT and System4 FNL files."""

import base64
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parents[2] / "crates/engines/python"))
sys.path.insert(0, str(HERE.parents[2]))
refs = HERE.parents[2] / "third_party/engine-tools"
toolkit = json.loads((refs / "current.json").read_text())
sys.path.insert(0, str(refs / "references" / toolkit["revision"] / "library.zip"))
from adapters.components.gamel10n_host import component
from adapters.kirikiri import kirikiri_tft as TFT
from adapters.qlie import qlie_bitmap
from test_kirikiri_tft import fixture as original_tft
from test_system4_fnl import make_font, probe as probe_fnl


class BitmapRoundtrip(unittest.TestCase):
    @property
    def paths(self):
        return dict(glyphRasterizer=str(self.binary), glyphFont=str(HERE / "fixtures/fixture.ttf"))

    def test_qlie_external_characters_use_nonempty_dword_padded_cells(self):
        result = dict(qlie_bitmap.rasterize("中A", self.paths))
        self.assertEqual(set(result), {"中", "A"})
        self.assertNotEqual(result["中"], result["A"])
        for bitmap in result.values():
            self.assertEqual(len(bitmap), 64 * 8)
            self.assertTrue(any(bitmap))

    def test_siglus_runtime_face_and_fkds_bitmap_are_independent(self):
        import struct

        refs = HERE.parents[2] / "third_party/engine-tools"
        pin = json.loads((refs / "siglus.json").read_text())
        sys.path.insert(0, str(refs / "references" / pin["revision"] / "library.zip"))
        import siglus_font as fkds

        font = fkds.create_font(self.paths)
        font.require("中")
        descent = dict(font.render_many("g"))["g"]
        self.assertEqual(len(descent), fkds.CELL**2 * 4)
        self.assertTrue(any(descent[3::4]))
        self.assertIn("SimSun", font.warning)
        wrong_face = fkds.create_font(dict(self.paths, simsunFont=self.paths["glyphFont"]))
        with self.assertRaisesRegex(ValueError, "SimSun|simsun"):
            wrong_face.require("中")
        # An existing glyph is adjacent to the requested empty cell in both FKDS page variants.
        cell, count = fkds.CELL, fkds.PAGE_SIZE
        page, slot = divmod(ord("中"), count)
        blank = bytearray(cell * cell * 4)
        marker = bytearray(blank)
        marker[(cell * 20 + 20) * 4 + 3] = 255
        def cut(pixels):
            return fkds.g00._build_type2_official_cut_block(pixels, cell, cell)
        empty, visible = cut(blank), cut(marker)
        table = bytearray(struct.pack("<I", count) + bytes(8 * count))
        header = bytearray(struct.pack("<BHHI", 2, 1008, 1008, count))
        for i in range(count):
            x, y = i % 21 * cell, i // 21 * cell
            header.extend(struct.pack("<6i", x, y, x+47, y+47, 0, 0))
            block = visible if i == slot + 1 else empty
            struct.pack_into("<II", table, 4 + 8*i, len(table), len(block))
            table.extend(block)
        packed = header + fkds.lzss_pack(bytes(table), suppress_empty_tail_group=True)
        with tempfile.TemporaryDirectory() as directory:
            source, output = Path(directory) / "in", Path(directory) / "out"
            for root in (source, output):
                (root / "g00").mkdir(parents=True)
            for prefix in fkds.PREFIXES:
                (source / "g00" / f"{prefix}{page:04}.g00").write_bytes(packed)
            for name, data in fkds.fill_pages(source, {"中"}, font):
                (output / name).write_bytes(data)
            fkds.validate_pages(source, output, {"中"}, self.paths)
            for path in (output / "g00").iterdir():
                blocks = fkds.decode_page(path.read_bytes())[3]
                self.assertEqual(blocks[slot + 1], visible)
                self.assertTrue(any(fkds.g00._render_cut_canvas(blocks[slot])[0][3::4]))

    def invoke(self, operation, *, font="fixture.ttf", **fields):
        request = dict(operation=operation, fontPath=str(HERE / "fixtures" / font), **fields)
        return subprocess.run([self.binary], input=json.dumps(request), capture_output=True,
                              encoding="utf-8", timeout=10)

    def request(self, operation, **fields):
        process = self.invoke(operation, **fields)
        self.assertEqual(process.returncode, 0, process.stderr + process.stdout)
        return json.loads(process.stdout)

    def test_coverage_and_rendering_use_the_same_collection_face(self):
        first = dict(font="fixture.ttc", faceIndex=0)
        second = dict(font="fixture.ttc", faceIndex=1)
        self.assertEqual(self.request("coverage", **first, text="中A中")["missing"], "中")
        self.assertEqual(self.request("coverage", **second, text="中A中")["missing"], "")
        for args in (dict(**first, text="A中"), dict(font="fixture.ttc", faceIndex=2, text="A")):
            result = self.invoke("rasterize", **args, pixelSize=32)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, "")
            self.assertTrue(result.stderr.strip())
        glyphs = self.request("rasterize", **second, pixelSize=32, text="A中gA")["glyphs"]
        self.assertEqual([g["character"] for g in glyphs], list("A中g"))
        self.assertLess(glyphs[0]["originX"], 0)
        self.assertGreater(glyphs[2]["height"], glyphs[2]["originY"])

    def test_add_bmp_glyphs_to_an_existing_tft(self):
        self.assertEqual(self.request("coverage", text="中Ag \U0010ffff")["missing"], "\U0010ffff")
        original = original_tft()
        old = TFT.index(original)
        rasters = {g["character"]: g for g in self.request("rasterize", text="中g ", pixelSize=32)["glyphs"]}

        renderer = TFT.FileRenderer(self.paths["glyphFont"], 32, tool_paths=self.paths)
        codes = list(map(ord, "中Ag "))
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "patched.tft"
            path.write_bytes(TFT.supplement(original, codes, renderer))
            self.assertEqual(TFT.probe(path, "中Ag ")["coverage"]["missingCount"], 0)
            result = path.read_bytes()
        new = TFT.index(result)
        self.assertEqual(result[36:len(original)], original[36:])
        for code, glyph in old.items():
            self.assertEqual(new[code], glyph)
            self.assertEqual(TFT.bitmap(result, glyph), TFT.bitmap(original, glyph))
        for char in "中g":
            glyph = new[ord(char)]
            pixels = TFT.bitmap(result, glyph)
            self.assertTrue(any(pixels))
            self.assertLessEqual(max(pixels), 64)
            self.assertGreater(glyph.advance, 0)
            self.assertEqual(pixels, base64.b64decode(rasters[char]["pixels"]))
        space = new[ord(" ")]
        self.assertEqual(TFT.bitmap(result, space), b"")
        self.assertGreater(space.advance, 0)
        self.assertEqual(TFT.supplement(result, codes, None), result)

    def test_read_translated_and_preserved_slots_from_a_built_fnl(self):
        width, height = 35, 43
        stride = 8
        reference = bytearray(stride * height)
        for y in range(height):
            row = (height - 1 - y) * stride
            # The original glyph sits above the middle. Its unused scanline bits carry noise.
            reference[row + 4:row + stride] = bytes.fromhex("1fffffff")
            if 3 <= y < 19:
                for x in range(5, 24):
                    reference[row + x // 8] |= 0x80 >> (x % 8)
        encoded_ref = base64.b64encode(reference).decode()
        small = dict(character="中", width=16, height=12, reference=base64.b64encode(b"\xff\xff\0\0" * 12).decode())
        large = dict(character="中", width=width, height=height, reference=encoded_ref)
        small_bitmap, bitmap, repeat = component("render_glyphs", dict(toolPaths=self.paths),
                                                glyphs=[small, large, small])["values"]
        self.assertEqual(small_bitmap, repeat)
        self.assertEqual(len(base64.b64decode(small_bitmap, validate=True)), 48)
        pixels = base64.b64decode(bitmap, validate=True)
        self.assertEqual(len(pixels), stride * height)
        ink = {(x, y) for y in range(height) for x in range(stride * 8)
               if pixels[(height - 1 - y) * stride + x // 8] & (0x80 >> (x % 8))}
        self.assertTrue(ink)
        self.assertTrue(all(5 <= x < 24 and 3 <= y < 19 for x, y in ink))

        # Each translated CP932 pair must select its slot in the correct strike.
        code = int.from_bytes("中".encode("cp932"), "big")
        slot = 158 + (0x92 - 0x81) * 188 + (0x86 - 0x41)
        rows = [(0, None)] * (slot + 1)
        rows[ord("A") - 0x20] = (width, reference)
        rows[slot] = (width, pixels)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "patched.fnl"
            path.write_bytes(make_font([[(height, rows)]]))
            query = dict(file=path, font=0, height=height, codes={"A": ord("A"), "中": code})
            report = probe_fnl(dict(query, expected={"中": bitmap, "A": encoded_ref}))
            self.assertEqual(report["missing"], {})
            self.assertEqual(report["mismatched"], [])
            rows[slot] = (width, reference)
            path.write_bytes(make_font([[(height, rows)]]))
            report = probe_fnl(dict(query, expected={"中": bitmap}))
            self.assertEqual(report["mismatched"], ["中"])


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit("usage: bitmap_roundtrip.py PATH_TO_RASTERIZER")
    BitmapRoundtrip.binary = Path(sys.argv.pop()).resolve()
    unittest.main()
