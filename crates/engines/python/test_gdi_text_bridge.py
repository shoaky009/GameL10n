"""PE import preservation and independent Windows GDI loader/rendering checks."""
import hashlib
import importlib.util
import os
from pathlib import Path
import runpy
import shutil
import struct
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[3]
SPEC = importlib.util.spec_from_file_location(
    "gdi_text_bridge", ROOT / "adapters/components/shared/gdi_text_bridge.py")
BRIDGE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(BRIDGE)


def fixture():
    """Two import DLLs, interleaved selected/nonselected GDI32 entries and an overlay."""
    data = bytearray(0xE00)
    data[:2] = b"MZ"
    struct.pack_into("<I", data, 60, 0x80)
    data[0x80:0x84] = b"PE\0\0"
    struct.pack_into("<HHIIIHH", data, 0x84, 0x14C, 2, 0, 0, 0, 224, 0x102)
    opt = 0x98
    struct.pack_into("<H", data, opt, 0x10B)
    struct.pack_into("<I", data, opt + 8, 0x800)
    struct.pack_into("<II", data, opt + 32, 0x1000, 0x200)
    struct.pack_into("<II", data, opt + 56, 0x3000, 0x400)
    struct.pack_into("<I", data, opt + 92, 16)
    struct.pack_into("<II", data, opt + 104, 0x2000, 60)
    struct.pack_into("<II", data, opt + 96 + 5 * 8, 0x2700, 12)
    struct.pack_into("<H", data, opt + 70, 0x140)
    table = opt + 224
    struct.pack_into("<8s6I2HI", data, table, b".text", 0x200, 0x1000,
                     0x200, 0x400, 0, 0, 0, 0, 0x60000020)
    struct.pack_into("<8s6I2HI", data, table + 40, b".rdata", 0x800, 0x2000,
                     0x800, 0x600, 0, 0, 0, 0, 0x40000040)
    data[0x400:0x600] = bytes(range(256)) * 2
    struct.pack_into("<5I", data, 0x600, 0x2200, 0, 0, 0x2100, 0x2280)
    struct.pack_into("<5I", data, 0x614, 0x2260, 0, 0, 0x2120, 0x22E0)
    data[0x700:0x70A] = b"GDI32.dll\0"
    data[0x720:0x72D] = b"kernel32.dll\0"
    names = ["CreateFontIndirectA", "SelectObject", "TextOutA", "BeginPath", "GetGlyphOutlineA", "ExtTextOutA"]
    for index, name in enumerate(names):
        rva = 0x2340 + index * 0x40
        raw = rva - 0x2000 + 0x600
        encoded = name.encode("ascii") + b"\0"
        data[raw + 2:raw + 2 + len(encoded)] = encoded
        struct.pack_into("<I", data, 0x800 + index * 4, rva)
        struct.pack_into("<I", data, 0x880 + index * 4, rva)
    struct.pack_into("<II", data, 0x860, 0x8000002A, 0)
    struct.pack_into("<II", data, 0x8E0, 0x8000002A, 0)
    return bytes(data) + b"original overlay"


class ImportRewriteTest(unittest.TestCase):
    def test_keeps_iat_code_overlay_and_aslr_while_splitting_gdi32_runs(self):
        original = fixture()
        before = BRIDGE.PE(original)
        selected = ["CreateFontIndirectA", "TextOutA", "GetGlyphOutlineA", "ExtTextOutA"]
        patched, redirected = BRIDGE.patch_imports(original, selected)
        after = BRIDGE.PE(patched)
        self.assertEqual(patched[before.headers:len(original)], original[before.headers:])
        self.assertEqual(after.directory(5), before.directory(5))
        self.assertEqual(after.u16(after.optional + 70), before.u16(before.optional + 70))
        slots = {iat: (module["library"], symbol) for module in after.imports()
                 for _, symbol, iat in module["entries"]}
        self.assertEqual(slots[0x2280], (BRIDGE.DLL, "CreateFontIndirectA"))
        self.assertEqual(slots[0x2284], ("GDI32.dll", "SelectObject"))
        self.assertEqual(slots[0x2288], (BRIDGE.DLL, "TextOutA"))
        self.assertEqual(slots[0x228C], ("GDI32.dll", "BeginPath"))
        self.assertEqual(slots[0x2290], (BRIDGE.DLL, "GetGlyphOutlineA"))
        self.assertEqual(slots[0x2294], (BRIDGE.DLL, "ExtTextOutA"))
        self.assertEqual(slots[0x22E0], ("kernel32.dll", "#42"))
        self.assertEqual(len(redirected), 4)

    def test_refuses_unsupported_images_and_invalid_inputs(self):
        original = fixture()
        patched, _ = BRIDGE.patch_imports(original, ["TextOutA"])
        cases = [patched, original[:400]]
        for directory in (4, 14):
            altered = bytearray(original)
            struct.pack_into("<II", altered, 0x98 + 96 + directory * 8, 0x2500, 12)
            cases.append(altered)
        altered = bytearray(original)
        altered[0x98 + 224 + 80] = 1
        cases.append(altered)
        for data in cases:
            with self.subTest(size=len(data)), self.assertRaises(ValueError):
                BRIDGE.patch_imports(data, ["TextOutA"])
        with self.assertRaises(ValueError):
            BRIDGE.patch_imports(original, ["CreateFontW"])  # not imported in fixture
        with self.assertRaises(ValueError):
            BRIDGE._weight(1200)

    def test_output_paths_reject_windows_devices_and_traversal(self):
        for path in ("../game.exe", "C:/game.exe", "\\game.exe", "dir/CON.exe",
                     "dir/game.exe:stream", "dir./game.exe", "dir/a?b.exe"):
            with self.subTest(path=path), self.assertRaises(ValueError):
                BRIDGE._relative(path)


class EarlyImportInspectionTest(unittest.TestCase):
    def test_host_reports_supported_ordinary_imports_before_gameplay(self):
        host = runpy.run_path(str(Path(__file__).with_name("host.py")))
        original = fixture()
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "game.exe"
            source.write_bytes(original)
            report = host["execute"](dict(
                operation="inspect_gdi_text_imports",
                path=str(source),
                components=str(ROOT / "adapters/components"),
            ))
            self.assertEqual(source.read_bytes(), original)
        self.assertEqual(report, dict(
            imports=[dict(library="GDI32.dll", name=name) for name in (
                "CreateFontIndirectA", "TextOutA", "BeginPath", "GetGlyphOutlineA", "ExtTextOutA",
            )],
            delayImportsPresent=False,
        ))

    def test_skips_incompatible_and_unrelated_images(self):
        original = fixture()
        x64 = bytearray(original)
        struct.pack_into("<H", x64, 0x84, 0x8664)
        dll = bytearray(original)
        struct.pack_into("<H", dll, 0x96, 0x2102)
        occupied_header = bytearray(original)
        occupied_header[0x98 + 224 + 80] = 1
        signed = bytearray(original)
        struct.pack_into("<II", signed, 0x98 + 96 + 4 * 8, 0xD00, 12)
        managed = bytearray(original)
        struct.pack_into("<II", managed, 0x98 + 96 + 14 * 8, 0x2500, 12)
        delay_only = bytearray(original)
        struct.pack_into("<II", delay_only, 0x98 + 96 + 1 * 8, 0, 0)
        struct.pack_into("<II", delay_only, 0x98 + 96 + 13 * 8, 0x2500, 12)
        gdiplus = bytearray(original)
        gdiplus[0x700:0x710] = b"gdiplus.dll".ljust(16, b"\0")
        unicode_only = original.replace(b"TextOutA\0", b"TextOutW\0").replace(
            b"GetGlyphOutlineA\0", b"GetGlyphOutlineW\0")
        bridged, _ = BRIDGE.patch_imports(original, ["TextOutA"])
        cases = dict(x64=x64, dll=dll, occupied_header=occupied_header, signed=signed,
                     managed=managed, delay_only=delay_only, gdiplus=gdiplus,
                     unicode_only=unicode_only, bridged=bridged, truncated=original[:400])
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "game.exe"
            for case, data in cases.items():
                with self.subTest(case=case):
                    source.write_bytes(data)
                    self.assertIsNone(BRIDGE.inspect_text_imports(source))


@unittest.skipUnless(os.name == "nt", "Windows loader and GDI required")
class WindowsLoaderTest(unittest.TestCase):
    def test_redirected_executable_loads_and_renders_tunnel_outline_text_through_real_iat(self):
        configured = os.environ.get("GDIBRIDGE_TEST_EXE")
        harness = Path(configured) if configured else ROOT / "target/gdibridge/Release/GdiBridgeTests.exe"
        if not harness.is_file():
            if configured:
                self.fail(f"Configured GDI test executable is missing: {harness}")
            self.skipTest("build-gdibridge.ps1 -Test prepares the native harness")
        runtime = ROOT / "target/runtime/adapter-components"
        configured_font = os.environ.get("GDIBRIDGE_TEST_FONT")
        if configured_font:
            font = Path(configured_font)
            face = os.environ.get("GDIBRIDGE_TEST_FACE")
            self.assertTrue(font.is_file(), f"Configured GDI test font is missing: {font}")
            self.assertTrue(face, "Set GDIBRIDGE_TEST_FACE for the configured font")
        else:
            win_fonts = Path(os.environ["WINDIR"]) / "Fonts"
            for filename, face in (("msyh.ttc", "Microsoft YaHei"), ("simhei.ttf", "SimHei")):
                font = win_fonts / filename
                if font.is_file():
                    break
            else:
                if configured:
                    self.fail("No Simplified Chinese test font found")
                self.skipTest("No Simplified Chinese test font found")
        with tempfile.TemporaryDirectory(dir=ROOT / "target") as temporary:
            root = Path(temporary)
            source = root / harness.name
            shutil.copyfile(harness, source)
            data = source.read_bytes()
            old_file = BRIDGE.__file__
            BRIDGE.__file__ = str(runtime / "gdi_text_bridge.py")
            try:
                inspected = BRIDGE.inspect(data)
                imported_names = [entry["function"] for entry in inspected["gdiImports"]]
                self.assertEqual(set(imported_names), set(BRIDGE.FUNCTIONS))
                request = dict(
                    input=str(source),
                    expectedSha256=hashlib.sha256(data).hexdigest(),
                    relativePath=source.name,
                    functions=imported_names,
                    mapping="sjis_ext.bin",
                    fontFile=str(font),
                    fontFace=face,
                    matchFace="BridgeAlias",
                    weight=0,
                    outputDirectory=str(root / "output"),
                )
                result = BRIDGE.prepare(request)
                self.assertEqual(result, BRIDGE.prepare(request))
                output = root / "output" / source.name
                mapping = output.parent / "sjis_ext.bin"
                mapping.write_bytes("这—".encode("utf-16-le"))
                self.assertFalse(result["runtimeTested"])
                self.assertEqual(source.read_bytes(), data)
                command = [str(output), "imports", "replace", face]
                process = subprocess.run(command, cwd=output.parent, capture_output=True,
                                         encoding="utf-8", errors="replace", timeout=45)
                self.assertEqual(process.returncode, 0, process.stdout + process.stderr)

                for wrong_mapping in ("", "AB"):
                    with self.subTest(mapping=wrong_mapping):
                        mapping.write_bytes(wrong_mapping.encode("utf-16-le"))
                        process = subprocess.run(command, cwd=output.parent, capture_output=True,
                                                 encoding="utf-8", errors="replace", timeout=45)
                        self.assertNotEqual(process.returncode, 0, process.stdout + process.stderr)
                        self.assertIn("for —", process.stderr)
            finally:
                BRIDGE.__file__ = old_file


if __name__ == "__main__":
    unittest.main()
