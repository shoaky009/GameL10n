"""Same-character evidence is local to one style and tolerant of noisy glyphs."""
from io import BytesIO
from pathlib import Path
import sys
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[3]))
from adapters.components.bitmap_font_style import compare_styles
from adapters.escude.bitmap_font_samples import _cells, sample_cells


def bar(x, thickness=1, y=2, alpha=255):
    pixels = bytearray(16 * 12)
    for row in range(y, y + 6):
        start = row * 16 + x
        pixels[start:start + thickness] = bytes([alpha]) * thickness
    return pixels


def group(name, changes):
    return name, 16, 12, {
        chr(65 + i): (bar(i, 2), bar(i, thickness))
        for i, thickness in enumerate(changes)
    }


class BitmapFontStyleTest(unittest.TestCase):
    def test_consistent_heavy_and_light_groups_are_not_averaged(self):
        heavy, light = compare_styles([group("title", [4] * 6 + [2, 1]),
                                       group("body", [1] * 8)])
        self.assertEqual(heavy["style"], "title")
        self.assertEqual(heavy["sampleCount"], 8)
        self.assertEqual(heavy["inkRatio"], 2)
        self.assertEqual(heavy["deviations"], ["inkRatio", "widthRatio", "verticalStrokeRatio"])
        self.assertEqual(light["verticalStrokeRatio"], 0.5)
        self.assertEqual(light["heightRatio"], 1)
        self.assertIn("inkRatio", light["deviations"])

    def test_outliers_and_inconsistent_directions_do_not_trigger_advice(self):
        for changes in ([2] * 7 + [4], [4] * 5 + [1] * 3, [2] * 4):
            report, = compare_styles([group("body", changes)])
            self.assertNotIn("deviations", report)

    def test_faint_shifted_masks_have_positions_without_invented_strokes(self):
        pairs = {ch: (bar(i, alpha=50), bar(i, y=5, alpha=50)) for i, ch in enumerate("春夏秋冬")}
        report, = compare_styles([("caption", 16, 12, pairs)])
        self.assertEqual(report["deviations"], ["centerYDelta"])
        self.assertEqual(report["centerYDelta"], 3)
        self.assertNotIn("verticalStrokeRatio", report)

    def test_both_planes_must_supply_distinct_visible_samples(self):
        for side in (0, 1):
            name, w, h, pairs = group("outline", [2] * 7)
            for ch, mask in zip("ABCD", [bar(11), bar(11), bytes(w * h), bytes([255]) * (w * h)]):
                pair = list(pairs[ch])
                pair[side] = mask
                pairs[ch] = pair
            self.assertEqual(compare_styles([(name, w, h, pairs)]), [])

    def test_malformed_samples_do_not_hide_other_styles_or_exceed_the_group_limit(self):
        def groups():
            yield "wrong size", 20, 30, {"字": (b"old", b"new")}
            yield "missing pair", 16, 12, {"字": None}
            yield group("few", [1, 2, 3])
            yield group("ok", [2] * 4)
            self.fail("read beyond the group limit")

        report, = compare_styles(groups())
        self.assertEqual(report["style"], "ok")


class EscudeFontSamplesTest(unittest.TestCase):
    def test_jis_page_reader_preserves_margins_and_rejects_incompatible_layouts(self):
        pixels = bytearray(32 * 12)
        pixels[2 * 32 + 2] = 100
        pixels[-1] = 200
        size, cells = _cells((32, 12, pixels, []), [(17, "上"), (95, "下")])
        self.assertEqual(size, 2)
        self.assertEqual(cells, {"上": bytes([100, 0, 0, 0]), "下": bytes([0, 0, 0, 200])})
        with self.assertRaises(ValueError):
            _cells((32, 14, bytes(32 * 14), []), [(0, "上")])

    def test_writer_redraws_shared_characters_once_and_only_on_two_pages_per_face(self):
        pages = [f"font/{face:02}/{row:02}.png" for face in (0, 1) for row in (19, 43)]
        entries = [SimpleNamespace(name=name, size=300) for name in pages]
        archive = Mock()
        archive.open.side_effect = lambda mode: BytesIO(b"ESC-ARC2")
        request = dict(resourcePaths={"atlas": archive}, buildHints={"fontArchive": "atlas"},
                       adapterDirectory=Path("package"))

        def page(ink):
            # JIS 20-19 (干) is column 18 on zero-based page 19.
            pixels = bytearray(32 * 12)
            pixels[2 * 32 + 4] = ink
            return 32, 12, pixels, []

        reader = SimpleNamespace(read_index=lambda _: SimpleNamespace(entries=entries),
                                 read_member=lambda _, entry: page(90))
        writer = Mock(return_value={name: page(180) for name in pages})
        modules = {"python.archives.escude": reader, "font_atlas_patch": SimpleNamespace(changed_pages=writer),
                   "png_atlas": SimpleNamespace(decode=lambda data: data)}
        with patch.dict(sys.modules, modules):
            groups = list(sample_cells(request))
            writer.assert_called_once()
            slots = writer.call_args.args[1]
            self.assertEqual({slot.to_bytes(2, "big").decode("cp932"): ch for slot, ch in slots.items()},
                             {ch: ch for ch in groups[0][3]})
            self.assertEqual([g[0] for g in groups], ["font/00", "font/01"])
            self.assertEqual(groups[0][3]["干"], (bytes([90, 0, 0, 0]), bytes([180, 0, 0, 0])))
            entries.pop()
            self.assertEqual(list(sample_cells(request)), [])
            writer.assert_called_once()


if __name__ == "__main__":
    unittest.main()
