"""Sample the metrics and ink produced by the bitmap-font build renderer."""
import base64
from contextlib import nullcontext
import os
import json
import sys

from tools.bitmap_font import calibrate
from tools.bitmap_renderer import GdiRenderer, FileRenderer


def probe(request):
    operation = request.get("operation", "metrics")
    if operation == "calibrate":
        samples = request["samples"]
        if not isinstance(samples, dict):
            raise ValueError("samples must map characters to base64 alpha cells")
        planes = {ch: base64.b64decode(data, validate=True) for ch, data in samples.items()}
        report = calibrate(request["width"], request["height"], planes, request["fonts"],
                           required=request.get("required", ""), tool_paths=request.get("toolPaths"))
        return dict(report, renderer="gdi" if os.name == "nt" else "freetype", runtimeTested=False)
    if operation != "metrics":
        raise ValueError("expected metrics or calibrate")
    text = request["text"]
    if not isinstance(text, str) or not 1 <= len(text) <= 32:
        raise ValueError("text must contain 1..32 sample characters")
    glyphs = []
    chars = list(dict.fromkeys(text))
    if os.name == "nt":
        selected = GdiRenderer(request["file"], request["face"], request["size"],
                               weight=request.get("weight", 400), italic=request.get("italic", False))
        backend = "gdi"
    else:
        selected = nullcontext(FileRenderer(request["file"], request["size"],
                               face_index=request.get("faceIndex", 0), tool_paths=request.get("toolPaths")))
        backend = "freetype"
    with selected as renderer:
        results = renderer.glyphs(map(ord, chars)) if backend == "freetype" else (renderer.glyph(ord(c)) for c in chars)
        for char, (metrics, pixels) in zip(chars, results, strict=True):
            glyphs.append(dict(character=char, width=metrics.width, height=metrics.height,
                               originX=metrics.origin_x, originY=metrics.origin_y,
                               advanceX=metrics.inc_x, advanceY=metrics.inc_y,
                               inkPixels=len(pixels) - pixels.count(0)))
    return dict(glyphs=glyphs, renderer=backend, runtimeTested=False)


if __name__ == "__main__":
    try:
        result = probe(json.load(sys.stdin))
    except (KeyError, TypeError, ValueError, OSError) as error:
        print(json.dumps(dict(error=str(error))))
        raise SystemExit(1)
    print(json.dumps(result, ensure_ascii=True))
