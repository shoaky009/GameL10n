"""Call the host's FreeType renderer on a specific font file and collection face."""
import base64
import json
import os
from pathlib import Path
import subprocess


def run(paths, operation, *, font=None, face_index=0, **arguments):
    paths = paths or {}
    executable = paths.get("glyphRasterizer") or os.environ.get("GAMEL10N_GLYPH_RASTERIZER")
    source = font or paths.get("glyphFont") or os.environ.get("GAMEL10N_GLYPH_FONT")
    if not executable or not source:
        raise ValueError("字形渲染需要宿主提供 glyphRasterizer 和字体文件。")
    payload = dict(operation=operation, fontPath=str(Path(source).resolve(strict=True)),
                   faceIndex=face_index, **arguments)
    result = subprocess.run([executable], input=json.dumps(payload), stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE, encoding="utf-8", timeout=120)
    if result.returncode:
        raise ValueError(result.stderr[-2000:] or "字形渲染失败。")
    return json.loads(result.stdout)


def select_face(paths, font, names):
    names = {name.casefold() for name in names}
    index = 0
    while True:
        face = run(paths, "face", font=font, face_index=index)
        if face["family"].casefold() in names and not (face["bold"] or face["italic"]):
            return index
        index += 1
        if index >= face["count"]:
            raise ValueError(f"字体文件 {font} 缺少所选常规字体面：{', '.join(sorted(names))}")


def gray(paths, text, size, *, font=None, face_index=0):
    chars = "".join(dict.fromkeys(text))
    # Bound the aggregate grayscale response even for em sizes used by large atlases.
    batch_size = max(1, min(256, (4 << 20) // max(1, size * size)))
    for start in range(0, len(chars), batch_size):
        response = run(paths, "rasterize", font=font, face_index=face_index,
                       text=chars[start:start + batch_size], pixelSize=size)
        for glyph in response["glyphs"]:
            glyph["pixels"] = base64.b64decode(glyph["pixels"], validate=True)
            yield glyph
