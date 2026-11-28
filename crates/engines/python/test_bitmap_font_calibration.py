"""Position, weight and outline comparisons on decoded glyph cells."""
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[3]))
from adapters.components.bitmap_font_calibration import compare_bitmap_cells


class BitmapFontCalibrationTest(unittest.TestCase):
    def test_displaced_foreground_and_independently_displaced_outline(self):
        def bar(x, y, width=1):
            pixels = bytearray(8 * 16)
            for row in range(y, y + 3):
                start = row * 8 + x
                pixels[start:start + width] = bytes([255]) * width
            return pixels

        result = compare_bitmap_cells(8, 16, bar(1, 9), bar(3, 2, 2),
                                      original_outline=bar(1, 10), rebuilt_outline=bar(3, 10, 2))
        self.assertEqual(result["foreground"]["centerYDelta"], -7)
        self.assertEqual(result["foreground"]["centerXDelta"], 2.5)
        self.assertEqual(result["foreground"]["inkRatio"], 2)
        self.assertEqual(result["foreground"]["verticalStrokeRatio"], 2)
        self.assertEqual(result["foreground"]["horizontalStrokeRatio"], 1)
        self.assertEqual(result["outlineOffsetYDelta"], 7)
        self.assertEqual(result["outlineOffsetXDelta"], 0)

    def test_blank_and_low_coverage_planes(self):
        faint = bytes([0, 1, 0, 0])
        blank = bytes(4)
        lost = compare_bitmap_cells(2, 2, faint, blank)
        self.assertEqual(lost["foreground"]["inkRatio"], 0)
        self.assertIsNone(lost["foreground"]["centerYDelta"])
        self.assertIsNone(lost["foreground"]["horizontalStrokeRatio"])
        self.assertNotIn("outline", lost)
        self.assertIsNone(compare_bitmap_cells(2, 2, blank, faint)["foreground"]["inkRatio"])
        with self.assertRaises(ValueError):
            compare_bitmap_cells(2, 3, blank, faint)


if __name__ == "__main__":
    unittest.main()
