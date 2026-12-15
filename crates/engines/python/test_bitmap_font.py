"""Calibrate against decoded fixed cells, independently of installed fonts."""
import base64
import json
from pathlib import Path
import runpy
import sys
from types import SimpleNamespace
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT))
from adapters import components
from adapters.components import bitmap_font as bitmap
from adapters.components import bitmap_renderer, glyph_rasterizer
from adapters.components.bitmap_renderer import GlyphMetrics


WIDTH, HEIGHT = 16, 18
FONTS = [dict(file="vertical.ttf", face="Vertical"), dict(file="horizontal.ttf", face="Horizontal")]


def mask(ch, size, weight, face):
    # The two faces share their dimensions and ink mass, with different strokes.
    side = size - 1
    plane = bytearray(side * side)
    line = 1 + ord(ch) % (side - 3)
    for y in range(side):
        start = y * side + line
        plane[start] = 64
        plane[start + 1] = 64 if weight == 700 else 16
    plane[0] = plane[-1] = 64
    if face == "Horizontal":
        plane = bytes(plane[x * side + y] for y in range(side) for x in range(side))
    return bytes(plane)


def original(ch, size=9, weight=400, face="Horizontal", dx=-1, dy=2):
    side = size - 1
    x, y = (WIDTH - side) // 2 + dx, (HEIGHT - side) // 2 + dy
    result = bytearray(WIDTH * HEIGHT)
    for i, pixel in enumerate(mask(ch, size, weight, face)):
        # A known, non-linear antialiasing curve in the source atlas.
        result[(y + i // side) * WIDTH + x + i % side] = {0: 0, 16: 97, 64: 255}[pixel]
    return bytes(result)


class FixtureGdi:
    def __init__(self, file, face, size, weight=400, italic=False):
        self.face, self.size, self.weight = face, size, weight
        self.closed = False

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.closed = True

    def glyph(self, code):
        if code == ord("缺") or self.face == "Incomplete" and code == ord("译"):
            raise ValueError(f"missing U+{code:04X}")
        if code == ord("空"):
            return GlyphMetrics(0, 0, 0, 0, 8, 0), b""
        if self.face == "HalfEm":
            side = self.size // 2
            return (GlyphMetrics(side, side, 0, side, self.size, 0),
                    mask(chr(code), side + 1, self.weight, "Horizontal"))
        size = 21 if code == ord("宽") else self.size
        pixels = mask(chr(code), size, self.weight, self.face)
        return GlyphMetrics(size - 1, size - 1, 0, 8, size, 0), pixels


class BitmapFontTest(unittest.TestCase):
    def setUp(self):
        self.samples = {ch: original(ch) for ch in "ABCD"}
        self.opened = []

        def open_renderer(*args, **kwargs):
            renderer = FixtureGdi(*args, **kwargs)
            self.opened.append(renderer)
            return renderer

        self.enterContext(patch.object(bitmap, "GdiRenderer", open_renderer))
        self.enterContext(patch.object(bitmap, "os", SimpleNamespace(name="nt")))

    def tearDown(self):
        self.assertTrue(all(renderer.closed for renderer in self.opened))

    def test_full_cells_match_face_size_coverage_and_offset_then_only_render_missing(self):
        before = dict(self.samples)
        report = bitmap.calibrate(WIDTH, HEIGHT, self.samples, FONTS, required="译")
        style = json.loads(json.dumps(report["style"]))
        self.assertEqual(style, dict(fontIndex=1, size=9, weight=400, offsetX=-1, offsetY=2, gamma=0.7))
        self.assertEqual(self.samples, before)
        cells = bitmap.render_cells(WIDTH, HEIGHT, "译新译", FONTS, style)
        self.assertEqual(cells, {ch: original(ch) for ch in "译新"})
        self.assertEqual(bitmap.render_cells(WIDTH, HEIGHT, "译", FONTS, style)["译"], cells["译"])

    def test_reused_adapter_calibrates_bold_style_from_current_cells(self):
        first = bitmap.calibrate(WIDTH, HEIGHT, self.samples, FONTS)
        other = {ch: original(ch, 11, 700, "Vertical", 1, 0) for ch in "ABCD"}
        second = bitmap.calibrate(WIDTH, HEIGHT, other, FONTS)
        self.assertNotEqual(first["style"], second["style"])
        self.assertEqual(second["style"], dict(fontIndex=0, size=11, weight=700,
                                                offsetX=1, offsetY=0, gamma=1.0))
        self.assertEqual(bitmap.render_cells(WIDTH, HEIGHT, other, FONTS, second["style"]), other)

    def test_blank_and_repeated_placeholder_cells_do_not_supply_evidence(self):
        samples = dict(self.samples, D=bytes(WIDTH * HEIGHT), E=original("D"), F=original("D"))
        result = bitmap.calibrate(WIDTH, HEIGHT, samples, FONTS)
        self.assertIsNone(result["style"])
        self.assertEqual(result["sampleCount"], 3)
        self.assertIn("four", result["reason"])
        self.assertEqual(bitmap.render_cells(WIDTH, HEIGHT, [], [], None), {})
        self.assertEqual(self.opened, [])

    def test_em_estimate_uses_the_candidates_own_ink_to_em_scale(self):
        fonts = [dict(file="padded.ttf", face="HalfEm")]
        report = bitmap.calibrate(WIDTH, HEIGHT, self.samples, fonts)
        cells = bitmap.render_cells(WIDTH, HEIGHT, self.samples, fonts, report["style"])
        self.assertEqual(cells, self.samples)

    def test_large_sample_retains_sparse_and_dense_characters_in_stable_order(self):
        samples = {chr(0x4e00 + i): bytes([255]) * i + bytes(WIDTH * HEIGHT - i) for i in range(1, 81)}
        forward = bitmap._sample_cells(WIDTH, HEIGHT, samples)
        reverse = bitmap._sample_cells(WIDTH, HEIGHT, dict(reversed(list(samples.items()))))
        self.assertEqual(list(forward), list(reverse))
        self.assertEqual(len(forward), 32)
        self.assertIn(min(samples), forward)
        self.assertIn(max(samples), forward)

    def test_unavailable_candidates_and_missing_target_characters_are_reported(self):
        fonts = [dict(file="partial.ttf", face="Incomplete"), FONTS[0]]
        report = bitmap.calibrate(WIDTH, HEIGHT, self.samples, fonts, required="译")
        self.assertEqual(report["style"]["fontIndex"], 1)
        self.assertEqual(report["rejected"], [dict(fontIndex=0, reason="missing U+8BD1")])
        for char in "宽缺空":
            result = bitmap.calibrate(WIDTH, HEIGHT, self.samples, FONTS, required=char)
            self.assertIsNone(result["style"])
            self.assertEqual(len(result["rejected"]), 2)
            with self.assertRaisesRegex(ValueError, f"U\\+{ord(char):04X}"):
                bitmap.render_cells(WIDTH, HEIGHT, "译" + char, fonts, report["style"])

    def test_invalid_inputs_and_clipped_style_are_rejected(self):
        for width, samples in [(True, self.samples), (1 << 20, {}), (WIDTH, {"A": b"bad"}),
                               (WIDTH, {"AB": original("A")})]:
            with self.subTest(width=width), self.assertRaises(ValueError):
                bitmap.calibrate(width, HEIGHT, samples, FONTS)
        style = bitmap.calibrate(WIDTH, HEIGHT, self.samples, FONTS)["style"]
        for change in [dict(offsetY=6), dict(gamma=0), dict(gamma=True), dict(fontIndex=-1), dict(size=0)]:
            with self.subTest(change=change), self.assertRaises(ValueError):
                bitmap.render_cells(WIDTH, HEIGHT, "新", FONTS, dict(style, **change))

    def test_freetype_batches_the_specified_face_without_synthesizing_weight(self):
        calls = []
        paths = {"glyphRasterizer": "host-tool"}

        def gray(tool_paths, chars, size, *, font, face_index):
            chars = "".join(chars)
            calls.append((tool_paths, chars, font, face_index))
            for ch in chars:
                pixels = mask(ch, size, 400, "Horizontal").replace(b"\x10", b"\x06")
                yield dict(width=size - 1, height=size - 1, originX=0, originY=8,
                           advanceX=size, pixels=pixels)

        fonts = [dict(file="collection.ttc", faceIndex=3)]
        with patch.object(bitmap, "os", SimpleNamespace(name="posix")), patch.object(glyph_rasterizer, "gray", gray):
            result = bitmap.calibrate(WIDTH, HEIGHT, self.samples, fonts, required="A译", tool_paths=paths)
            self.assertIsNone(result["style"]["weight"])
            self.assertEqual(set(c[1] for c in calls), {"ABCD译"})
            calls.clear()
            cells = bitmap.render_cells(WIDTH, HEIGHT, "译新译", fonts, result["style"], tool_paths=paths)
            self.assertLess(result["style"]["gamma"], 0.6)
            self.assertLessEqual(max(abs(a - b) for a, b in zip(cells["新"], original("新"))), 4)
            self.assertEqual(calls, [(paths, "译新", "collection.ttc", 3)])
        self.assertEqual(self.opened, [])

    def test_work_probe_accepts_encoded_cells_and_preserves_metrics_mode(self):
        modules = {"tools": components, "tools.bitmap_font": bitmap,
                   "tools.bitmap_renderer": bitmap_renderer}
        with patch.dict(sys.modules, modules), patch.object(bitmap_renderer, "GdiRenderer", FixtureGdi):
            probe = runpy.run_path(str(ROOT / "adapters/components/probe_bitmap_font.py"))["probe"]
        encoded = {ch: base64.b64encode(data).decode() for ch, data in self.samples.items()}
        request = dict(operation="calibrate", width=WIDTH, height=HEIGHT, fonts=FONTS, samples=encoded)
        with patch.dict(probe.__globals__, os=SimpleNamespace(name="nt")):
            report = probe(request)
            self.assertFalse(report["runtimeTested"])
            self.assertEqual(report["style"], bitmap.calibrate(WIDTH, HEIGHT, self.samples, FONTS)["style"])
            metrics = probe(dict(FONTS[0], size=9, text="译译"))
            self.assertEqual([g["width"] for g in metrics["glyphs"]], [8])
            with self.assertRaises(ValueError):
                probe(dict(request, samples={"A": "invalid!"}))


if __name__ == "__main__":
    unittest.main()
