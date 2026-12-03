"""Exercise the versioned FNL component protocol used by published adapters."""

import argparse
import base64
import json
import os
from pathlib import Path
import subprocess
import unittest


class GlyphComponentTests(unittest.TestCase):
    def invoke(self, *, success, **fields):
        request = dict(protocolVersion=1, operation="render_glyphs", **fields)
        process = subprocess.run([self.worker, "component"], input=json.dumps(request),
                                 capture_output=True, encoding="utf-8", timeout=30)
        reply = json.loads(process.stdout)
        self.assertEqual(reply["protocolVersion"], 1)
        self.assertEqual(reply["success"], success, reply)
        self.assertEqual(process.returncode, 0 if success else 1, process.stderr)
        return reply

    def test_invalid_slot_returns_a_component_error(self):
        reply = self.invoke(success=False, glyphs=[dict(character="中", width=0, height=12, reference="")])
        self.assertTrue(reply["error"])

    @unittest.skipIf(os.name == "nt", "The Unix renderer bounds the request size")
    def test_oversized_request_preserves_the_renderer_diagnostic(self):
        slot = dict(character="中", width=16, height=12, reference="A" * (9 << 20))
        reply = self.invoke(success=False, glyphs=[slot])
        self.assertIn("8 MiB", reply["error"])

    @unittest.skipIf(os.name == "nt", "The Unix worker renders with a selected font file")
    def test_default_font_and_collection_face_render_legacy_slots(self):
        reference = base64.b64encode(b"\xff\xff\0\0" * 12).decode()
        slot = dict(character="中", width=16, height=12, reference=reference)
        fixture = Path(__file__).resolve().parents[2] / "GameL10n.GlyphRasterizer/tests/fixtures/fixture.ttc"
        for choice in ({}, dict(toolPaths=dict(glyphFont=str(fixture)), faceIndex=1)):
            reply = self.invoke(success=True, glyphs=[slot, slot], **choice)
            first, second = reply["result"]["values"]
            bitmap = base64.b64decode(first, validate=True)
            self.assertEqual(first, second)
            self.assertEqual(len(bitmap), 48)
            self.assertTrue(any(bitmap))
        reply = self.invoke(success=False, glyphs=[slot], fontPath=str(fixture), faceIndex=0)
        self.assertIn("U+4E2D", reply["error"])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--executable", type=Path, required=True)
    args, remaining = parser.parse_known_args()
    GlyphComponentTests.worker = args.executable.resolve()
    unittest.main(argv=[__file__, *remaining])
