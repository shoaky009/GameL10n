"""Explicit font-face rendering into row-major 0..64 grayscale bitmaps."""
import os
from pathlib import Path
from typing import NamedTuple


MAX_FONT_BYTES = 64 << 20
MAX_GLYPH_PIXELS = 1 << 20


class GlyphMetrics(NamedTuple):
    width: int
    height: int
    origin_x: int
    origin_y: int
    inc_x: int
    inc_y: int


class FileRenderer:
    """Rasterize the specified scalable font face at its default axis settings."""
    def __init__(self, font_file, size, *, face_index=0, tool_paths=None):
        self.font = font_file
        self.face_index = face_index
        self.size = size
        self.paths = tool_paths

    def glyphs(self, codes):
        if __package__:
            from .glyph_rasterizer import gray
        else:
            from glyph_rasterizer import gray
        for g in gray(self.paths, map(chr, codes), self.size, font=self.font, face_index=self.face_index):
            advance = g["advanceX"]
            yield GlyphMetrics(g["width"], g["height"], g["originX"], g["originY"],
                               advance, 0), g["pixels"]

    def glyph(self, code):
        return next(self.glyphs([code]))


class GdiRenderer:
    """Explicit font_file/face and em size in pixels, with GDI weight/italic.

    Windows only; use ``with GdiRenderer(path, face, size) as renderer``.
    Native resources are opened on the first glyph request, so a supplement
    that needs no new glyphs does not load the font or create a GDI object.
    The face must match GetTextFaceW after selection; a substituted face or
    absent glyph is an error. Style synthesis and suitability for a specific
    engine remain the caller's responsibility. Resources are private to this
    process and are released by close(), including on initialization failure.
    """
    def __init__(self, font_file, face, size, *, weight=400, italic=False):
        if os.name != "nt":
            raise ValueError("GdiRenderer requires Windows GDI")
        if (not isinstance(face, str) or not face or "\0" in face
                or len(face.encode("utf-16-le")) > 62):
            raise ValueError("face must contain 1..31 UTF-16 code units")
        if type(size) is not int or not 1 <= size <= 512:
            raise ValueError("size must be an integer in 1..512 em pixels")
        if type(weight) is not int or not 0 <= weight <= 1000 or type(italic) is not bool:
            raise ValueError("weight must be in 0..1000 and italic must be boolean")
        path = Path(font_file).resolve(strict=True)
        if not path.is_file() or path.suffix.lower() not in (".ttf", ".ttc", ".otf"):
            raise ValueError("font_file must be a TTF, TTC or OTF file")
        if path.stat().st_size > MAX_FONT_BYTES:
            raise ValueError("font_file exceeds 64 MiB")
        self.path = str(path)
        self.face, self.size, self.weight, self.italic = face, size, weight, italic
        self.dc = self.font = self.previous = None
        self.registered = False
        self._closed = False

    def _open(self):
        if self._closed:
            raise ValueError("GdiRenderer is closed")
        if self.dc:
            return
        import ctypes as c
        from ctypes import wintypes as w

        class Point(c.Structure):
            _fields_ = [("x", w.LONG), ("y", w.LONG)]

        class Metrics(c.Structure):
            _fields_ = [("width", w.UINT), ("height", w.UINT), ("origin", Point),
                        ("advance_x", c.c_short), ("advance_y", c.c_short)]

        class Fixed(c.Structure):
            _fields_ = [("fract", w.WORD), ("value", c.c_short)]

        class Matrix(c.Structure):
            _fields_ = [(name, Fixed) for name in ("m11", "m12", "m21", "m22")]

        self.c = c
        self.Metrics = Metrics
        self.matrix = Matrix(Fixed(0, 1), Fixed(), Fixed(), Fixed(0, 1))
        self.gdi = gdi = c.WinDLL("gdi32", use_last_error=True)
        signatures = {
            "AddFontResourceExW": ([w.LPCWSTR, w.DWORD, c.c_void_p], c.c_int),
            "RemoveFontResourceExW": ([w.LPCWSTR, w.DWORD, c.c_void_p], w.BOOL),
            "CreateCompatibleDC": ([c.c_void_p], c.c_void_p),
            "DeleteDC": ([c.c_void_p], w.BOOL),
            "CreateFontW": ([c.c_int] * 5 + [w.DWORD] * 8 + [w.LPCWSTR], c.c_void_p),
            "DeleteObject": ([c.c_void_p], w.BOOL),
            "SelectObject": ([c.c_void_p, c.c_void_p], c.c_void_p),
            "GetTextFaceW": ([c.c_void_p, c.c_int, w.LPWSTR], c.c_int),
            "GetGlyphIndicesW": ([c.c_void_p, w.LPCWSTR, c.c_int, c.POINTER(w.WORD), w.DWORD], w.DWORD),
            "GetGlyphOutlineW": ([c.c_void_p, w.UINT, w.UINT, c.POINTER(Metrics),
                                   w.DWORD, c.c_void_p, c.POINTER(Matrix)], w.DWORD),
        }
        for name, (args, restype) in signatures.items():
            function = getattr(gdi, name)
            function.argtypes, function.restype = args, restype
        try:
            if not gdi.AddFontResourceExW(self.path, 0x30, None):
                raise OSError("GDI could not privately load font_file")
            self.registered = True  # FR_PRIVATE | FR_NOT_ENUM; never installed.
            self.dc = gdi.CreateCompatibleDC(None)
            if not self.dc:
                raise OSError("GDI could not create a font DC")
            self.font = gdi.CreateFontW(-self.size, 0, 0, 0, self.weight, int(self.italic), 0, 0,
                                        1, 0, 0, 4, 0, self.face)
            if not self.font:
                raise OSError("GDI could not create the requested font")
            previous = gdi.SelectObject(self.dc, self.font)
            if not previous or previous == c.c_void_p(-1).value:
                raise OSError("GDI could not select the requested font")
            self.previous = previous
            selected = c.create_unicode_buffer(128)
            if not gdi.GetTextFaceW(self.dc, len(selected), selected):
                raise OSError("GDI could not read the selected font face")
            if selected.value.casefold() != self.face.casefold():
                raise ValueError(f"GDI substituted face {self.face!r} with {selected.value!r}")
        except BaseException:
            self.close()
            raise

    def __enter__(self):
        if self._closed:
            raise ValueError("GdiRenderer is closed")
        return self

    def __exit__(self, *_):
        self.close()

    def close(self):
        if self.previous and self.dc:
            self.gdi.SelectObject(self.dc, self.previous)
            self.previous = None
        if self.font:
            self.gdi.DeleteObject(self.font)
            self.font = None
        if self.dc:
            self.gdi.DeleteDC(self.dc)
            self.dc = None
        if self.registered:
            self.gdi.RemoveFontResourceExW(self.path, 0x30, None)
            self.registered = False
        self._closed = True

    def glyph(self, code):
        if type(code) is not int or not 0 <= code <= 0xFFFF or 0xD800 <= code <= 0xDFFF:
            raise ValueError("Rendering requires Unicode BMP scalar codepoints")
        self._open()
        c = self.c
        glyph_index = c.c_ushort()
        status = self.gdi.GetGlyphIndicesW(self.dc, chr(code), 1, c.byref(glyph_index), 1)
        if status == 0xFFFFFFFF or glyph_index.value == 0xFFFF:
            raise ValueError(f"Selected font does not cover U+{code:04X}")
        metrics = self.Metrics()
        # GGO_GRAY8_BITMAP | GGO_GLYPH_INDEX: use the checked glyph, no fallback.
        flags = 6 | 0x80
        length = self.gdi.GetGlyphOutlineW(self.dc, glyph_index.value, flags, c.byref(metrics),
                                          0, None, c.byref(self.matrix))
        if length == 0xFFFFFFFF or length > MAX_GLYPH_PIXELS + 3 * 65535:
            raise ValueError(f"GDI could not read a bounded bitmap for U+{code:04X}")
        # GDI can report a 1x1 placeholder for a space while requiring zero
        # bitmap bytes. Represent its absent ink with a zero-area glyph.
        width, height = (metrics.width, metrics.height) if length else (0, 0)
        item = GlyphMetrics(width, height, metrics.origin.x, metrics.origin.y,
                            metrics.advance_x, metrics.advance_y)
        if (not 0 <= width <= 0xFFFF or not 0 <= height <= 0xFFFF
                or any(not -32768 <= value <= 32767 for value in item[2:])
                or width * height > MAX_GLYPH_PIXELS):
            raise ValueError("Rendered glyph dimensions or metrics exceed the bitmap budget")
        pitch = (item.width + 3) & ~3
        if length != pitch * item.height:
            raise ValueError(f"GDI bitmap pitch/length mismatch for U+{code:04X}")
        buffer = c.create_string_buffer(length)
        if length:
            status = self.gdi.GetGlyphOutlineW(self.dc, glyph_index.value, flags, c.byref(metrics),
                                               length, buffer, c.byref(self.matrix))
            if status != length:
                raise ValueError(f"GDI bitmap read was incomplete for U+{code:04X}")
        pixels = b"".join(buffer.raw[y * pitch:y * pitch + item.width] for y in range(item.height))
        if any(value > 64 for value in pixels):
            raise ValueError(f"GDI returned invalid grayscale for U+{code:04X}")
        return item, pixels
