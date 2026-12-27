"""Build a trial font and compare its selected GDI face with the game's font request."""
import io
import json
from pathlib import Path
import sys
import tempfile

from tools.patch_font import coverage, derive
from tools.sfnt import font_weight
from work.windows_font_metrics import execute as measure


def probe(request):
    source = Path(request["input"]).resolve()
    reference = request["reference"]
    if not isinstance(reference, dict) or not {"face", "height", "weight"} <= reference.keys():
        raise ValueError("reference needs the engine's face, signed height and weight")
    output = Path(request["output"]).resolve()
    work = Path(__file__).resolve().parent
    if not output.is_relative_to(work) or output.suffix.lower() not in (".ttf", ".otf"):
        raise ValueError("output must be a .ttf or .otf under work/")
    if output == source or (reference.get("file") and output == Path(reference["file"]).resolve()):
        raise ValueError("output must be separate from both input fonts")
    if source.stat().st_size > 64 << 20:
        raise ValueError("input font exceeds 64 MiB")
    family = request["family"]
    text = request["text"]
    if not isinstance(text, str) or not 1 <= len(text) <= 512:
        raise ValueError("text must contain 1..512 sample characters")
    raster_mode = request.get("rasterMode", "gray8")
    if raster_mode not in ("gray8", "mono"):
        raise ValueError("rasterMode must be gray8 or mono")
    font = derive(source.read_bytes(), family, request.get("lineMetrics"))
    checked = coverage(font, text)
    candidate_weight = font_weight(io.BytesIO(font))
    sample = "".join(ch for ch in dict.fromkeys(text) if ord(ch) >= 32 and not 0x7f <= ord(ch) <= 0x9f
                     and ch not in checked["sequenceDependent"])
    if not sample:
        raise ValueError("text needs a display character")
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as folder:
        staged = Path(folder, output.name)
        staged.write_bytes(font)
        candidate = dict(reference, face=family, file=str(staged), faceIndex=0)
        measurements = measure(dict(fonts=[reference, candidate], text=sample, rasterMode=raster_mode,
                                    renderer=request.get("renderer", "gdi"), toolPaths=request.get("toolPaths")))
        reference_weight = {}
        if reference.get("file"):
            with Path(reference["file"]).open("rb") as stream:
                if stream.read(4) != b"ttcf" or "faceIndex" in reference:
                    reference_weight = font_weight(stream, reference.get("faceIndex", 0))
        selected = measurements["fonts"][1]
        # Supplementary characters have cmap evidence only. The original may lack translated glyphs.
        wrong_face = (selected["fileFace"].casefold() != family.casefold() if "fileFace" in selected
                      else selected["faceNameDiffers"])
        written = not (checked["missing"] or wrong_face or selected["missingCount"])
        if written:
            staged.replace(output)
    fields = ("fileFace", "windowsSelection", "requestedFace", "selectedFace", "faceNameDiffers", "requestedWeight",
              "missingCount", "missingCharacters",
              "unsupportedCount", "unsupportedCodepoints", "textMetrics", "gdiplus")
    faces = [{key: font[key] for key in fields if key in font} for font in measurements["fonts"]]
    faces[0].update(reference_weight)
    faces[1].update(candidate_weight)
    return dict(written=written, output=request["output"] if written else None, coverage=checked,
                fonts=faces, comparison=next(iter(measurements["comparisons"]), None),
                renderer=measurements.get("renderer", "gdi"),
                rasterMode=raster_mode, runtimeTested=False)


if __name__ == "__main__":
    try:
        result = probe(json.load(sys.stdin))
    except (OSError, ValueError, TypeError, KeyError) as error:
        print(json.dumps(dict(error=str(error))))
        raise SystemExit(1)
    print(json.dumps(result, ensure_ascii=True))
