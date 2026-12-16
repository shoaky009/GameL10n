"""Summarize same-character redraws for one bitmap font style at a time."""
from itertools import islice
from statistics import median

from .bitmap_font import _bounds, _check_cell, _sample_cells
from .bitmap_font_calibration import compare_bitmap_cells


def _style(name, width, height, pairs):
    _check_cell(width, height)
    # Check both sides for blank cells and repeated missing-glyph placeholders.
    # Keep the intersection by character, never by atlas position or ink density.
    selected = dict(islice(pairs.items(), 16))
    original = _sample_cells(width, height, {ch: a for ch, (a, _) in selected.items()})
    rebuilt = _sample_cells(width, height, {ch: b for ch, (_, b) in selected.items()})
    shared = original.keys() & rebuilt.keys()
    if len(shared) < 4:
        return None

    rows = []
    for ch in shared:
        before, after = original[ch], rebuilt[ch]
        metrics = compare_bitmap_cells(width, height, before, after)["foreground"]
        a, b = _bounds(before, width), _bounds(after, width)
        metrics.update(widthRatio=b.width / a.width, heightRatio=b.height / a.height)
        rows.append(metrics)

    report = dict(style=str(name)[:48], cell=[width, height], sampleCount=len(rows))
    # Pixel rounding can double a one-pixel stroke in a single glyph. Only flag
    # deviations beyond the tolerance in the same direction in 3/4 of the sample.
    deviations = []
    for key, center, tolerance in (
        ("inkRatio", 1, 0.25),
        ("widthRatio", 1, 0.12),
        ("heightRatio", 1, 0.12),
        ("horizontalStrokeRatio", 1, 0.30),
        ("verticalStrokeRatio", 1, 0.30),
        ("centerXDelta", 0, max(1.5, width * 0.07)),
        ("centerYDelta", 0, max(1.5, height * 0.07)),
    ):
        values = [row[key] for row in rows if row[key] is not None]
        if len(values) < 4:
            continue
        report[key] = round(median(values), 2)
        if max(sum(v > center + tolerance for v in values),
               sum(v < center - tolerance for v in values)) * 4 >= 3 * len(rows):
            deviations.append(key)
    if deviations:
        report["deviations"] = deviations
    return report


def compare_styles(groups):
    """Consume bounded (style, width, height, {character: (original, rebuilt)}) groups."""
    reports = []
    for group in islice(groups, 4):
        try:
            report = _style(*group)
        except (AttributeError, TypeError, ValueError):
            continue
        if report:
            reports.append(report)
    return reports
