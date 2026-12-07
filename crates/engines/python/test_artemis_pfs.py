"""Positional Artemis AST readback through the PFS adapter protocol."""
import json
from pathlib import Path
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[3]
TOOLS = ROOT / "third_party/engine-tools"
PIN = json.loads((TOOLS / "current.json").read_text(encoding="utf-8"))
sys.path[:0] = [str(ROOT), str(TOOLS / "references" / PIN["revision"] / "library.zip")]

from adapters.components.artemis_pfs_adapter import execute
from python.archives import pfs


class ArtemisPfsTest(unittest.TestCase):
    def test_positional_display_name_and_dialogue_survive_archive_readback(self):
        script = '''ast = {
  { {"savetitle", text="章"}, {"text"}, {"select", text="進む", mw_ja="進みますか", mw_en="Continue?"} },
  text = { [1] = { name={name="遥",en="Haruka"},
    ja={{"原文", {"rt2"}, -- retain this command
         "続き"}}, en={{"original"}} } },
  label = {} }
'''
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            output = root / "out"
            (root / "story.pfs").write_bytes(pfs.build([("story.ast", script.encode()), ("voice.bin", b"voice")]))
            request = dict(sourceDirectory=str(root), outputDirectory=str(output), resourceFiles=["story.pfs"])
            self.assertEqual(execute(dict(request, operation="probe"))["probe"]["requiredFiles"], ["story.pfs"])
            units = execute(dict(request, operation="extract"))["extraction"]["units"]
            self.assertEqual({unit["kind"]: unit["sourceText"] for unit in units},
                             {"title": "章", "name": "遥", "dialogue": "原文{AST:1}続き",
                              "choice": "進む", "prompt": "進みますか"})
            prompt = next(unit for unit in units if unit["kind"] == "prompt")
            self.assertEqual(json.loads(prompt["locator"]), ["story.ast", "#1", "prompt", 0, "text"])
            values = {"name": "小遥", "dialogue": "翻译开头{AST:1}之后", "title": "序章",
                      "choice": "前进", "prompt": "继续前进吗？"}
            changes = {unit["id"]: values[unit["kind"]] for unit in units}
            self.assertEqual(execute(dict(request, operation="build", translations=changes))["build"]["files"],
                             ["story.pfs"])
            self.assertTrue(execute(dict(request, operation="validate", translations=changes))["validation"]["passed"])
            after = execute(dict(request, operation="extract", sourceDirectory=str(output)))["extraction"]["units"]
            self.assertEqual(after, [dict(unit, sourceText=changes[unit["id"]]) for unit in units])
            data = (output / "story.pfs").read_bytes()
            index = pfs.read_index(data)
            members = {entry.name: pfs.read_member(data, index, entry).data for entry in index.entries}
            result = members["story.ast"].decode()
            self.assertEqual(members["voice.bin"], b"voice")
            self.assertIn('name="遥",en="Haruka",ja="小遥"', result)
            self.assertIn('en={{"original"}}', result)
            self.assertIn('mw_ja="继续前进吗？", mw_en="Continue?"', result)
            self.assertIn('{"rt2"}, -- retain this command', result)
