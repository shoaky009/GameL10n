"""Patch-font naming, corpus coverage and private GDI face selection."""
import json
import os
from pathlib import Path
import runpy
import shutil
import struct
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
with patch.object(sys, "path", [str(ROOT), *sys.path]):
    from adapters.components import patch_font, sfnt
    from adapters.components.qlie_sfnt import build_cmap


def variable_font():
    names = {1: "Original Thin", 2: "Regular", 4: "Original Thin", 6: "Original-Thin", 13: "License",
             16: "Original", 17: "Thin", 25: "Original", 256: "Weight", 257: "Bold", 258: "Original-Bold"}
    records, storage = bytearray(), bytearray()
    for ident, text in names.items():
        raw = text.encode("utf-16-be")
        records.extend(struct.pack(">6H", 3, 1, 0x8000, ident, len(raw), len(storage)))
        storage.extend(raw)
    language = "en".encode("utf-16-be")
    language_record = struct.pack(">3H", 1, len(language), len(storage))
    name = (struct.pack(">3H", 1, len(names), 6 + len(records) + len(language_record))
            + records + language_record + storage + language)
    fvar = (struct.pack(">8H", 1, 0, 16, 2, 1, 20, 1, 10)
            + struct.pack(">4siiiHH", b"wght", 100 << 16, 100 << 16, 900 << 16, 0, 256)
            + struct.pack(">HHiH", 257, 0, 700 << 16, 258))
    return sfnt.write_tables(b"\0\1\0\0", {
        b"head": bytearray(54), b"hhea": bytes(36), b"OS/2": bytes(96), b"name": name, b"fvar": fvar,
        b"cmap": build_cmap({ord("中"): 1, 0x20000: 2}), b"glyf": b"outlines", b"hmtx": b"advances",
    })


class PatchFontTest(unittest.TestCase):
    def test_private_names_preserve_weight_axis_instances_and_localized_style(self):
        source = variable_font()
        derived = patch_font.derive(source, "Dialog")
        self.assertEqual(derived, patch_font.derive(source, "Dialog"))
        self.assertEqual(sfnt.checksum(derived), 0xb1b0afba)
        before, after = sfnt.read_tables(source), sfnt.read_tables(derived)
        for tag in before.keys() - {b"name", b"head"}:
            self.assertEqual(before[tag], after[tag], tag)
        name = after[b"name"]
        fmt, count, pool = struct.unpack_from(">3H", name)
        self.assertEqual(fmt, 1)
        labels = {ident: name[pool + offset:pool + offset + size].decode("utf-16-be")
                  for _, _, _, ident, size, offset in struct.iter_unpack(">6H", name[6:6 + count * 12])}
        self.assertEqual(labels, {1: "Dialog", 2: "Regular", 4: "Dialog Thin", 6: "Dialog-Thin",
                                  13: "License", 16: "Dialog", 17: "Thin", 25: "Dialog",
                                  256: "Weight", 257: "Bold", 258: "Dialog-1"})
        num_langs, size, offset = struct.unpack_from(">3H", name, 6 + count * 12)
        self.assertEqual((num_langs, name[pool + offset:pool + offset + size].decode("utf-16-be")), (1, "en"))

    def test_explicit_line_metrics_and_unique_translated_codepoints(self):
        font = patch_font.derive(variable_font(), "Dialog", dict(ascent=900, descent=100, lineGap=12))
        tables = sfnt.read_tables(font)
        self.assertEqual(struct.unpack_from(">3h", tables[b"hhea"], 4), (900, -100, 12))
        self.assertEqual(struct.unpack_from(">3h2H", tables[b"OS/2"], 68), (900, -100, 12, 900, 100))
        self.assertEqual(patch_font.coverage(font, iter(["中𠀀中\n", "请中请\ufe00"])),
                         dict(tested=3, missing=["请"], sequenceDependent=["\ufe00"]))
        with self.assertRaises(ValueError):
            patch_font.derive(font, "Dialog", dict(ascent=20, descent=-3))

    @unittest.skipUnless(os.name == "nt", "Windows GDI probe")
    def test_copied_probe_reports_substitution_and_preserves_previous_output_on_missing_glyph(self):
        source = Path(os.environ["WINDIR"], "Fonts", "arialbd.ttf")
        if not source.is_file():
            self.skipTest("Arial Bold unavailable")
        catalog = json.loads((ROOT / "crates/engines/prompts/adapter-components.json").read_text(encoding="utf8"))
        component = next(item for item in catalog if item["id"] == "sfnt-patch-font")
        execute = runpy.run_path(str(Path(__file__).with_name("host.py")))["execute"]
        with tempfile.TemporaryDirectory() as folder:
            workspace = Path(folder)
            for file in component["files"]:
                dest = workspace / file["path"]
                dest.parent.mkdir(parents=True, exist_ok=True)
                source_file, = (ROOT / "adapters/components").rglob(file["name"])
                shutil.copyfile(source_file, dest)
            request = dict(input=str(source), output="work/Trial.ttf", family="Private Trial",
                           reference=dict(face="Absent Reference Face", height=-18, weight=700))

            def probe(text):
                arguments = dict(component["probeCall"]["arguments"], stdin=json.dumps(dict(request, text=text)))
                process = execute(dict(operation="run", workspace=str(workspace), **arguments))
                self.assertTrue(process["success"], process)
                return json.loads(process["stdout"])

            trial = probe("Aa")
            self.assertTrue(trial["written"])
            self.assertTrue(trial["fonts"][0]["faceNameDiffers"])
            self.assertEqual(trial["fonts"][1]["selectedFace"], "Private Trial")
            self.assertEqual(trial["fonts"][1]["textMetrics"]["weight"], 700)
            self.assertFalse(trial["runtimeTested"])
            output = workspace / trial["output"]
            good = output.read_bytes()
            failed = probe("Aa\U0010fffd")
            self.assertFalse(failed["written"])
            self.assertEqual(failed["coverage"]["missing"], ["\U0010fffd"])
            self.assertEqual(output.read_bytes(), good)


if __name__ == "__main__":
    unittest.main()
