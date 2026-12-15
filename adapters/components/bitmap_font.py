"""Fit a supplement to decoded, fixed-size bitmap cells of one style."""
from collections import Counter
from collections.abc import Mapping
from math import isfinite
import os
from statistics import median
from typing import NamedTuple

if __package__:
    from .bitmap_renderer import FileRenderer, GdiRenderer, MAX_GLYPH_PIXELS
else:
    from bitmap_renderer import FileRenderer, GdiRenderer, MAX_GLYPH_PIXELS


_MAX_SAMPLES = 32
_MAX_EM = 512  # Shared range supported by GDI and FileRenderer.


class _Ink(NamedTuple):
    width: int
    height: int
    center_x: float
    center_y: float


def _bounds(pixels, width):
    # Ignore faint antialiasing at the edges when estimating the visible size.
    threshold = max(1, max(pixels, default=0) // 6)
    left, top, right, bottom = width, len(pixels), -1, -1
    for index, value in enumerate(pixels):
        if value >= threshold:
            y, x = divmod(index, width)
            left, right = min(left, x), max(right, x)
            top, bottom = min(top, y), max(bottom, y)
    if right >= 0:
        return _Ink(right - left + 1, bottom - top + 1,
                    (left + right + 1) / 2, (top + bottom + 1) / 2)


def _check_cell(width, height):
    if (type(width) is not int or type(height) is not int
            or min(width, height) < 1 or width * height > MAX_GLYPH_PIXELS):
        raise ValueError("expected positive integer dimensions within the glyph pixel budget")


def _characters(chars):
    result = list(dict.fromkeys(chars))
    if any(not isinstance(ch, str) or len(ch) != 1 or 0xD800 <= ord(ch) <= 0xDFFF
           for ch in result):
        raise ValueError("expected individual Unicode characters")
    return result


def _rasterize(font, size, weight, chars, tool_paths):
    if not isinstance(font, Mapping) or not font.get("file"):
        raise ValueError("a font file is required")
    if os.name == "nt":
        with GdiRenderer(font["file"], font.get("face"), size, weight=weight) as renderer:
            return {ch: renderer.glyph(ord(ch)) for ch in chars}
    if weight is not None:
        raise ValueError("FileRenderer only supports the selected face's default weight")
    renderer = FileRenderer(font["file"], size, face_index=font.get("faceIndex", 0),
                            tool_paths=tool_paths)
    return dict(zip(chars, renderer.glyphs(map(ord, chars)), strict=True))


def _alpha_table(gamma):
    # Round to the same 8-bit coverage used by the resource writer before correction.
    return bytes(round(255 * (((v * 255 + 32) // 64) / 255) ** gamma)
                 for v in range(65)).ljust(256, b"\0")


def _place(width, height, glyphs, dx, dy, gamma):
    table = _alpha_table(gamma)
    cells = {}
    for ch, (metrics, pixels) in glyphs.items():
        w, h = metrics.width, metrics.height
        x, y = (width - w) // 2 + dx, (height - h) // 2 + dy
        if x < 0 or y < 0 or x + w > width or y + h > height:
            raise ValueError(f"U+{ord(ch):04X} does not fit the cell at the selected offset")
        if len(pixels) != w * h or max(pixels, default=0) > 64:
            raise ValueError(f"invalid grayscale bitmap for U+{ord(ch):04X}")
        alpha = pixels.translate(table)
        if not any(alpha) and not ch.isspace():
            raise ValueError(f"empty glyph for U+{ord(ch):04X}")
        cell = bytearray(width * height)
        for row in range(h):
            start = (y + row) * width + x
            cell[start:start + w] = alpha[row * w:(row + 1) * w]
        cells[ch] = bytes(cell)
    return cells


def render_cells(width, height, characters, fonts, style, *, tool_paths=None):
    """Render just the requested characters as complete, row-major 8-bit alpha cells."""
    _check_cell(width, height)
    chars = _characters(characters)
    if not chars:
        return {}
    if not style:
        raise ValueError("a calibrated style is required")
    index, size, gamma = style["fontIndex"], style["size"], style["gamma"]
    dx, dy = style["offsetX"], style["offsetY"]
    if (type(index) is not int or not 0 <= index < len(fonts)
            or type(size) is not int or not 1 <= size <= _MAX_EM
            or type(dx) is not int or type(dy) is not int
            or type(gamma) not in (int, float) or not isfinite(gamma) or gamma <= 0):
        raise ValueError("invalid bitmap font style")
    glyphs = _rasterize(fonts[index], size, style["weight"], chars, tool_paths)
    return _place(width, height, glyphs, dx, dy, gamma)


def _match_gamma(samples, glyphs, reference_ink):
    histogram = Counter()
    for ch in samples:
        histogram.update(glyphs[ch][1])

    def ink_error(gamma):
        table = _alpha_table(gamma)
        total = sum(table[value] * count for value, count in histogram.items())
        return abs(total - reference_ink), abs(gamma - 1)

    # Vary coverage between 0.4 and 1.6 without rerasterizing. Prefer the
    # unmodified curve when several settings give the same ink mass.
    return min((step / 20 for step in range(8, 33)), key=ink_error)


def _fit(width, height, samples, bounds, glyphs):
    reference_ink = sum(map(sum, samples.values()))
    gamma = _match_gamma(samples, glyphs, reference_ink)
    table = _alpha_table(gamma)
    offsets_x, offsets_y = [], []
    extent_error = 0
    for ch, ref in bounds.items():
        metrics, pixels = glyphs[ch]
        ink = _bounds(pixels.translate(table), metrics.width)
        if not ink:
            raise ValueError(f"empty sample glyph for U+{ord(ch):04X}")
        offsets_x.append(ref.center_x - ink.center_x - (width - metrics.width) // 2)
        offsets_y.append(ref.center_y - ink.center_y - (height - metrics.height) // 2)
        mean_span = (ref.width + ref.height) / 2
        extent_error += (abs(ink.width - ref.width) + abs(ink.height - ref.height)) / mean_span
    dx, dy = round(median(offsets_x)), round(median(offsets_y))
    cells = _place(width, height, glyphs, dx, dy, gamma)
    # Compare the same characters at the actual output position. A thick, small
    # glyph can match total ink while disagreeing in both shape and dimensions.
    difference = sum((a - b) ** 2 for ch, original in samples.items()
                     for a, b in zip(original, cells[ch]))
    candidate_ink = {ch: sum(cells[ch]) for ch in samples}
    mass_error = sum(abs(candidate_ink[ch] - sum(samples[ch])) for ch in samples)
    score = (difference / (255 * (reference_ink + sum(candidate_ink.values())))
             + extent_error / len(samples) + mass_error / reference_ink)
    return score, dx, dy, gamma


def _sample_cells(width, height, samples):
    if not isinstance(samples, Mapping):
        raise ValueError("samples must map individual characters to original alpha cells")
    planes = {}
    for ch in _characters(samples):
        plane = samples[ch]
        if not isinstance(plane, (bytes, bytearray)) or len(plane) != width * height:
            raise ValueError("each sample must contain width * height bytes of row-major alpha")
        if not ch.isspace() and max(plane) != min(plane):
            planes[ch] = bytes(plane)
    # A missing slot can decode to the same placeholder for many different codes.
    counts = Counter(planes.values())
    usable = {ch: plane for ch, plane in planes.items() if counts[plane] == 1}
    if len(usable) <= _MAX_SAMPLES:
        return usable
    # Retain both sparse and dense characters regardless of atlas traversal order.
    ordered = sorted(usable, key=lambda ch: (sum(usable[ch]), ch))
    step = (len(ordered) - 1) / (_MAX_SAMPLES - 1)
    selected = [ordered[round(i * step)] for i in range(_MAX_SAMPLES)]
    return {ch: usable[ch] for ch in selected}


def _nearby_sizes(seed, bounds, glyphs):
    # Project the em size from this particular face, then allow for antialiasing
    # and integer rounding. The number of rasterizer calls stays small on large atlases.
    estimates = []
    for ch, ref in bounds.items():
        metrics, _ = glyphs[ch]
        span = metrics.width + metrics.height
        if span:
            estimates.append(seed * (ref.width + ref.height) / span)
    center = round(median(estimates)) if estimates else seed
    return [em for em in range(max(1, center - 2), min(_MAX_EM, center + 2) + 1) if em != seed]


def calibrate(width, height, samples, fonts, *, required="", tool_paths=None):
    """Choose one style per original atlas group, independently of the translation.

    Supply decoded 8-bit foreground cells keyed by shared characters and an
    ordered list of candidate font files with GDI face names or FreeType face
    indices. Up to 32 distinct visible cells participate in the fit. Use a
    fixed set of target-language characters for required.
    A report with style=None leaves the fallback decision to the adapter.
    """
    _check_cell(width, height)
    usable = _sample_cells(width, height, samples)
    report = dict(style=None, sampleCount=len(usable), rejected=[])
    if len(usable) < 4:
        return dict(report, reason="need at least four distinct visible original glyphs")
    bounds = {ch: _bounds(plane, width) for ch, plane in usable.items()}
    chars = _characters([*usable, *required])
    seed = min(_MAX_EM, round(median(max(b.width, b.height) for b in bounds.values())))
    best = None
    for index, font in enumerate(fonts):
        failure = None
        fitted = False
        for weight in ((400, 700) if os.name == "nt" else (None,)):
            pending = [seed]
            while pending:
                em = pending.pop()
                try:
                    glyphs = _rasterize(font, em, weight, chars, tool_paths)
                    if em == seed:
                        pending = _nearby_sizes(seed, bounds, glyphs)
                    score, dx, dy, gamma = _fit(width, height, usable, bounds, glyphs)
                except (ValueError, OSError) as error:
                    failure = str(error)
                    continue
                fitted = True
                rank = (score, weight == 700, abs(gamma - 1))
                if best is None or rank < best:
                    best = rank
                    report["style"] = dict(fontIndex=index, size=em, weight=weight,
                                           offsetX=dx, offsetY=dy, gamma=gamma)
        if not fitted:
            report["rejected"].append(dict(fontIndex=index, reason=failure))
    if best is None:
        report["reason"] = "no candidate covered the requested characters and fit the cells"
    return report
