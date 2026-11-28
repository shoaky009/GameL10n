"""Compare original and rebuilt bitmap glyphs after decoding the game resource."""
from .windows_font_metrics import bitmap_metrics


def compare_bitmap_cells(width, height, original, rebuilt, *, original_outline=None, rebuilt_outline=None):
    """Compare decoded 8-bit coverage planes for the same glyph on a common cell canvas."""
    if type(width) is not int or type(height) is not int or min(width, height) < 1:
        raise ValueError("cell dimensions must be positive integers")

    def measure(pixels):
        if not isinstance(pixels, (bytes, bytearray)) or len(pixels) != width * height:
            raise ValueError("each plane must contain width * height bytes of row-major alpha")
        rows = [pixels[start:start + width] for start in range(0, len(pixels), width)]
        coverage = [[value * 64 / 255 for value in row] for row in rows]
        metrics = bitmap_metrics(coverage, 0)
        if metrics:
            columns = [sum(column) for column in zip(*rows)]
            metrics["inkCenterX"] = 0.5 + sum(x * ink for x, ink in enumerate(columns)) / sum(columns)
        return metrics

    def compare_plane(before, after):
        reference, candidate = measure(before), measure(after)
        original_ink = reference.get("inkMass", 0)
        rebuilt_ink = candidate.get("inkMass", 0)
        result = dict(originalInk=round(original_ink, 3), rebuiltInk=round(rebuilt_ink, 3),
                      inkRatio=round(rebuilt_ink / original_ink, 3) if original_ink else None)
        for axis in ("X", "Y"):
            key = "inkCenter" + axis
            result["center" + axis + "Delta"] = (
                round(candidate[key] - reference[key], 3) if reference and candidate else None)
        for key in ("horizontalStroke", "verticalStroke"):
            result[key + "Ratio"] = (
                round(candidate[key] / reference[key], 3)
                if reference.get(key) and candidate.get(key) else None)
        return result

    foreground = compare_plane(original, rebuilt)
    report = {"foreground": foreground}
    if original_outline is not None or rebuilt_outline is not None:
        outline = compare_plane(original_outline, rebuilt_outline)
        report["outline"] = outline
        # Measure the outline relative to the foreground even when both layers moved.
        for axis in ("X", "Y"):
            key = "center" + axis + "Delta"
            report["outlineOffset" + axis + "Delta"] = (
                round(outline[key] - foreground[key], 3)
                if outline[key] is not None and foreground[key] is not None else None)
    return report
