"""Tests for the composable Hxv4 SCN runtime and static inspection helper."""
import json
from pathlib import Path
from random import Random
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[3]))
from crates.engines.python.test_xp3_yuz_patch import psb
from adapters.kirikiri import xp3_hxv4_scn as runtime
from python.archives.kirikiri_hxv4 import derive, name_hash, path_hash
from python.archives.kirikiri_hxv4_payload import build
from python.engines.kirikiri_hxv4_text import wrap as wrap_script


def _fixture_package():
    params = bytes(range(8)) + bytes(range(6)) + bytes(range(3)) + bytes(5)
    return dict(
        bootStrap="fixture-boot",
        warning="",
        params=params.hex(),
        archiveUniqueKey="fixture-key",
    )


def _entry(member_id, filename, directory="", domain="xp3hnp"):
    return dict(
        id=member_id,
        key=member_id,
        name_hash=name_hash(filename, domain),
        path_hash=path_hash(directory, domain),
    )


class Hxv4ScnRuntimeTest(unittest.TestCase):
    def test_inspect_probe_extract_build_validate_multi_archive_and_mdf(self):
        package = _fixture_package()
        keys = derive(package)
        raw_scene = psb(dict(scenes=[dict(title="序章", texts=[["ヒロイン", None, "おはよう"]])]))
        mdf_scene = wrap_script(
            psb(dict(scenes=[dict(title="一章", texts=[["主人公", None, "こんにちは"]])])),
            "mdf",
        )
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            game = root / "game"
            out = root / "out"
            game.mkdir()
            (game / "game.exe").write_bytes(b"MZ" + bytes(65536))
            (game / "bgimage.xp3").write_bytes(
                build([(_entry(1, "bg01.tlg", "bgimage/"), b"TLGDATA")], keys)
            )
            (game / "data.xp3").write_bytes(
                build(
                    [
                        (_entry(10, "embfontlist.tjs", "font/"), Random(0).randbytes(70000)),
                        (_entry(11, "s00.txt.scn", "scn/"), raw_scene),
                        (_entry(12, "s01.txt.scn", "scenario/"), mdf_scene),
                    ],
                    keys,
                )
            )

            with patch.object(runtime, "static_key_candidates", return_value=[package]) as scan:
                inspected = runtime.inspect_hxv4_archives(
                    [
                        dict(archive="bgimage.xp3", path=str(game / "bgimage.xp3")),
                        dict(archive="data.xp3", path=str(game / "data.xp3")),
                    ],
                    [dict(executable="game.exe", path=str(game / "game.exe"))],
                    companion_sigs=["data.xp3.sig", "game.exe.sig"],
                )
                self.assertTrue(inspected["success"])
                self.assertTrue(inspected["keyAuthenticated"])
                self.assertEqual(inspected["executable"], "game.exe")
                self.assertEqual(inspected["scriptArchives"], ["data.xp3"])
                self.assertEqual(sorted(inspected["sceneDirectories"]), ["scenario/", "scn/"])
                self.assertEqual(inspected["wrappers"], ["mdf", "raw"])
                self.assertTrue(inspected["hasFonts"])
                self.assertTrue(inspected["hasSigCompanions"])
                self.assertEqual(inspected["sigCount"], 2)

                adapter = runtime.Hxv4ScnAdapter()
                probe = adapter.dispatch(
                    dict(
                        operation="probe",
                        sourceDirectory=str(game),
                        probeFiles=[
                            dict(path="bgimage.xp3"),
                            dict(path="data.xp3"),
                            dict(path="game.exe"),
                        ],
                    )
                )
                self.assertTrue(probe["success"])
                self.assertEqual(probe["probe"]["requiredFiles"], ["data.xp3", "game.exe"])

                # The host stages only the first 64 KiB and serves requested ranges separately.
                staged = root / "headers"
                staged.mkdir()
                bounded = dict(operation="probe", sourceDirectory=str(staged), probeFiles=[], probeRanges=[])
                for name in ("data.xp3", "game.exe"):
                    data = (game / name).read_bytes()
                    self.assertGreater(len(data), 65536)
                    (staged / name).write_bytes(data[:65536])
                    bounded["probeFiles"].append(dict(path=name, length=len(data), headerBytes=65536))
                first = adapter.dispatch(bounded)
                self.assertTrue(first["probeReads"])
                for i, part in enumerate(first["probeReads"]):
                    data = (game / part["path"]).read_bytes()
                    offset = part["offset"]
                    path = root / f"range-{i}"
                    path.write_bytes(data[offset:offset + part["length"]])
                    bounded["probeRanges"].append(dict(part, dataPath=str(path)))
                matched = adapter.dispatch(bounded)["probe"]
                self.assertEqual(matched["requiredFiles"], ["data.xp3", "game.exe"])
                self.assertEqual(matched["buildHints"]["patchLocationsVersion"], 1)

                extracted = adapter.dispatch(
                    dict(
                        operation="extract",
                        sourceDirectory=str(game),
                        resourceFiles=["data.xp3", "game.exe"],
                    )
                )
                units = extracted["extraction"]["units"]
                by_source = {u["sourceText"]: u["id"] for u in units}
                self.assertIn("序章", by_source)
                self.assertIn("おはよう", by_source)
                self.assertIn("一章", by_source)
                self.assertIn("こんにちは", by_source)

                # Unchanged build must keep original archive bytes intact.
                out_orig = out / "orig"
                built_orig = adapter.dispatch(
                    dict(
                        operation="build",
                        sourceDirectory=str(game),
                        outputDirectory=str(out_orig),
                        resourceFiles=["data.xp3", "game.exe"],
                        translations={},
                    )
                )
                self.assertTrue(built_orig["success"])
                self.assertEqual(
                    (game / "data.xp3").read_bytes(), (out_orig / "data.xp3").read_bytes()
                )
                scans_before_validation = scan.call_count
                val_orig = adapter.dispatch(
                    dict(
                        operation="validate",
                        sourceDirectory=str(game),
                        outputDirectory=str(out_orig),
                        resourceFiles=["data.xp3", "game.exe"],
                        translations={},
                    ),
                    context=dict(originalUnits=units, outputUnits=units, translations={}),
                )
                self.assertTrue(val_orig["validation"]["passed"], val_orig)
                self.assertEqual(scan.call_count, scans_before_validation)

                locations = root / "locations.json"
                selected = [u for u in units if u["sourceText"] == "おはよう"]
                locations.write_text(json.dumps(selected), encoding="utf-8")
                partial = dict(
                    sourceDirectory=str(game),
                    outputDirectory=str(out / "partial"),
                    resourceFiles=["data.xp3", "game.exe"],
                    patchLocationsFile=str(locations),
                    translations={by_source["おはよう"]: "早上好"},
                )
                built = adapter.dispatch(dict(partial, operation="build"))
                validate = dict(partial, operation="validate", outputFiles=built["build"]["files"])
                with patch.object(adapter, "_extract_from_directory", side_effect=AssertionError):
                    self.assertTrue(adapter.dispatch(validate)["validation"]["passed"])
                    damaged = out / "partial" / "data.xp3"
                    damaged.write_bytes(damaged.read_bytes()[:-1])
                    with patch.object(adapter, "extra_validate") as extra:
                        failure = adapter.dispatch(validate)
                        extra.assert_called_once()
                    self.assertTrue(failure["success"])
                    self.assertFalse(failure["validation"]["passed"])
                    self.assertEqual(failure["validation"]["issues"][0]["code"], "partial-validation-failed")

                # Selecting an MDF-wrapped scene alongside a raw PSB requires the full path.
                translations = {
                    by_source["おはよう"]: "早上好",
                    by_source["こんにちは"]: "你好",
                }
                locations.write_text(json.dumps([u for u in units if u["id"] in translations]), encoding="utf-8")
                out_cn = out / "cn"
                built_cn = adapter.dispatch(
                    dict(
                        operation="build",
                        sourceDirectory=str(game),
                        outputDirectory=str(out_cn),
                        resourceFiles=["data.xp3", "game.exe"],
                        patchLocationsFile=str(locations),
                        translations=translations,
                    )
                )
                self.assertTrue(built_cn["success"])
                self.assertNotEqual(
                    (game / "data.xp3").read_bytes(), (out_cn / "data.xp3").read_bytes()
                )
                val_cn = adapter.dispatch(
                    dict(
                        operation="validate",
                        sourceDirectory=str(game),
                        outputDirectory=str(out_cn),
                        resourceFiles=["data.xp3", "game.exe"],
                        outputFiles=built_cn["build"]["files"],
                        patchLocationsFile=str(locations),
                        translations=translations,
                    )
                )
                self.assertTrue(val_cn["validation"]["passed"], val_cn)

                # Flat patch writer writes root path_hash and verifies plaintext readback.
                patch_path = out / "flat" / "patch.xp3"
                runtime.write_flat_patch(
                    patch_path,
                    [(_entry(11, "s00.txt.scn", "scn/"), raw_scene, "s00.txt.scn")],
                    keys,
                )
                self.assertTrue(patch_path.is_file())


if __name__ == "__main__":
    unittest.main()
