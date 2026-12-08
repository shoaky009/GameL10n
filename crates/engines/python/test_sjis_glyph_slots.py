"""Glyph-slot checks through the registered SJIS tunnel probe."""
import json
from pathlib import Path
import runpy
import shutil
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[3]
EXECUTE = runpy.run_path(str(Path(__file__).with_name("host.py")))["execute"]


class GlyphSlotsTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.workspace = Path(temporary.name)
        catalog = ROOT / "crates/engines/prompts/adapter-components.json"
        self.catalog = json.loads(catalog.read_text("utf-8"))
        self.copy_component("sjis-tunnel")

    def copy_component(self, component_id):
        component = next(c for c in self.catalog if c["id"] == component_id)
        self.arguments = component["probeCall"]["arguments"]
        for file in component["files"]:
            dest = self.workspace / file["path"]
            dest.parent.mkdir(parents=True, exist_ok=True)
            source_file, = (ROOT / "adapters/components").rglob(file["name"])
            shutil.copyfile(source_file, dest)

    def probe(self, resources=None, **request):
        arguments = dict(self.arguments, stdin=json.dumps(request))
        result = EXECUTE(dict(operation="run", workspace=str(self.workspace),
                              resourcePaths=resources or {}, **arguments))
        self.assertTrue(result["stdout"], result)
        return json.loads(result["stdout"])

    def test_staged_med_cache_supplies_bounds_for_tunnel_pairs(self):
        archive = self.workspace / "script"
        cache = self.workspace / "font"
        archive.write_bytes(b"MDE0")
        with cache.open("wb") as output:
            output.write(bytes([8, 12]))
            output.truncate(128 + 8 * 12 * 2 * 9264)
        resources = {"data/MD_SCR.MED": str(archive), "data/_fontset.med": str(cache)}
        self.assertFalse((self.workspace / "work/med_font_cache.py").exists())
        self.assertEqual(self.probe(resources, text="公园")["status"], "unknown")
        self.copy_component("med-font-cache")
        report = self.probe(resources, text="公园")
        self.assertEqual(report["status"], "out-of-range")
        self.assertEqual(report["cacheEvidence"]["resource"], "data/_fontset.med")
        self.assertEqual(report["samples"], [dict(character="园", bytePair="81 01", inRange=False)])

        alternate = self.probe(resources, text="公园", slotRanges=[[129, 129, 1, 1]])
        self.assertEqual(alternate["status"], "in-range")
        self.assertNotIn("cacheEvidence", alternate)
        archive.write_bytes(b"MDN0")
        self.assertEqual(self.probe(resources, text="园")["status"], "unknown")
        archive.write_bytes(b"MDE0")
        with cache.open("ab") as output:
            output.write(b"\0")
        self.assertEqual(self.probe(resources, text="园")["status"], "unknown")

    def test_existing_mapping_uses_saved_slots_and_reports_only_rejected_characters(self):
        (self.workspace / "work/map.bin").write_bytes("应园".encode("utf-16-le"))
        report = self.probe(text="公园园应", mappingInput="work/map.bin",
                            slotRanges=[[129, 129, 1, 1], [130, 131, 2, 2]])
        self.assertEqual(report["status"], "out-of-range")
        self.assertEqual((report["extendedCount"], report["outOfRangeCount"]), (2, 1))
        self.assertEqual(report["samples"], [dict(character="园", bytePair="81 02", inRange=False)])
        self.assertFalse(report["runtimeTested"])

    def test_unknown_bounds_keep_a_trial_character_and_native_text_needs_no_tunnel(self):
        report = self.probe(text="公园")
        self.assertEqual(report["status"], "unknown")
        self.assertIsNone(report["outOfRangeCount"])
        self.assertEqual(report["samples"], [dict(character="园", bytePair="81 01", inRange=None)])
        self.assertEqual(self.probe(text="公", slotRanges=[])["status"], "no-extended-characters")
        self.assertEqual(self.probe(text="园", slotRanges=[[129, 129, 1, 1]])["status"], "in-range")

    def test_existing_mapping_cannot_gain_missing_trial_characters(self):
        path = self.workspace / "work/map.bin"
        path.write_bytes("园".encode("utf-16-le"))
        report = self.probe(text="应", mappingInput="work/map.bin")
        self.assertIn("missing from mappingInput", report["error"])
        self.assertEqual(path.read_bytes(), "园".encode("utf-16-le"))
