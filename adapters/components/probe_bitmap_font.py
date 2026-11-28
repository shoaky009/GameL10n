"""Sample the metrics and ink produced by the bitmap-font build renderer."""
import json
import sys

from tools.kirikiri_tft import GdiRenderer


def probe(request):
    text = request["text"]
    if not isinstance(text, str) or not 1 <= len(text) <= 32:
        raise ValueError("text must contain 1..32 sample characters")
    glyphs = []
    with GdiRenderer(request["file"], request["face"], request["size"],
                     weight=request.get("weight", 400), italic=request.get("italic", False)) as renderer:
        for char in dict.fromkeys(text):
            metrics, pixels = renderer.glyph(ord(char))
            glyphs.append(dict(character=char, width=metrics.width, height=metrics.height,
                               originX=metrics.origin_x, originY=metrics.origin_y,
                               advanceX=metrics.inc_x, advanceY=metrics.inc_y,
                               inkPixels=len(pixels) - pixels.count(0)))
    return dict(glyphs=glyphs, runtimeTested=False)


if __name__ == "__main__":
    try:
        result = probe(json.load(sys.stdin))
    except (KeyError, TypeError, ValueError, OSError) as error:
        print(json.dumps(dict(error=str(error))))
        raise SystemExit(1)
    print(json.dumps(result, ensure_ascii=True))
