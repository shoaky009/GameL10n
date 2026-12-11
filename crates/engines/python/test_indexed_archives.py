"""Selected member reads over the pinned archive library."""
from io import BytesIO
from pathlib import Path
import struct
import sys
import tempfile
import unittest
from unittest.mock import patch
import zlib

from reference_test_library import reference_library

ROOT = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(ROOT), str(reference_library())]

from adapters.components import archive_samples, engine_archive as archive
from adapters.components.member_readback import build_readback, expected_members, record_members, verify_member
from adapters.willplus import willplus_wsc
from python.archives import bgi, bgi_writer, pfs, yuris_482
from python.engines.bgi import MAGIC as BGI_SCRIPT_MAGIC


def ypf(version, members, *, packed=False, aliases=None):
    wide = version >= 479
    row = struct.Struct("<BBIIQI" if wide else "<BBIIII")

    def name_record(name):
        raw = name.encode("cp932")
        length = dict(zip(yuris_482.SWAP_TABLE_00[::2], yuris_482.SWAP_TABLE_00[1::2]))
        length.update({right: left for left, right in list(length.items())})
        checksum = yuris_482.murmur2(raw) if wide else zlib.crc32(raw)
        return struct.pack("<IB", checksum, length.get(len(raw), len(raw)) ^ 255) + bytes(
            byte ^ 255 for byte in raw)

    names = [name_record(name) for name, _ in members]
    end = 32 + sum(len(record) + row.size for record in names)
    output = bytearray(struct.pack("<4sIII", b"YPF\0", version, len(names), end).ljust(32, b"\0"))
    payload, offsets = bytearray(), {}
    aliases = aliases or {}
    for record, (name, data) in zip(names, members):
        stored = zlib.compress(data) if packed else data
        if name in aliases:
            offset = offsets[aliases[name]]
        else:
            offset = end + len(payload)
            payload.extend(stored)
        offsets[name] = offset
        output.extend(record)
        checksum = yuris_482.murmur2(stored) if wide else zlib.adler32(stored)
        output.extend(row.pack(0, int(packed), len(data), len(stored), offset, checksum))
    output.extend(payload)
    return output


class IndexedArchivesTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.source = self.root / "sample.archive"

    def run_component(self, component, operation, **arguments):
        return archive.execute(dict(protocolVersion=1, component=component, operation=operation,
                                    archive=str(self.source), **arguments))

    def sample_archive(self, format_name, output):
        return archive_samples.execute(dict(format=format_name, archive=str(self.source),
                                            directory=str(output)))

    def test_bgi_and_pfs_select_scripts_without_reading_media(self):
        for component, build, script in (
            ("archive.bgi", bgi_writer.build_archive, "scene.bgi"),
            ("archive.pfs8", pfs.build, "scripts\\scene.ast"),
        ):
            with self.subTest(component=component):
                self.source.write_bytes(build([(script, b"script"), ("media.bin", b"M" * (1 << 20))]))
                output = self.root / component
                details = self.run_component(component, "inspect")
                self.assertEqual(details["readBytes"], details["indexBytes"])
                result = self.run_component(component, "extract", outputDirectory=str(output), members=[script])
                self.assertEqual(result["readBytes"] - result["indexBytes"], len(b"script"))
                self.assertEqual((output / script.replace("\\", "/")).read_bytes(), b"script")
                self.assertIsNone(result["entries"][1]["sha256"])

    def test_registered_pfs_sampling_preserves_member_names_in_retry_fixture(self):
        member = "scripts\\scene.ast"
        self.source.write_bytes(pfs.build([(member, b"script"), ("media.bin", b"media")]))
        request = dict(format="ArtemisAst", archive=str(self.source), directory=str(self.root))
        result = archive_samples.execute(request)
        self.assertEqual(result["samples"], [dict(member=member, path="0.ast", bytes=6)])
        self.assertEqual((self.root / "0.ast").read_bytes(), b"script")

        result = archive_samples.execute(dict(request, members=[member]))
        self.assertEqual(result["status"], "sampled")
        with (self.root / "fixture.pfs").open("rb") as stream:
            index = pfs.read_index(stream)
            self.assertEqual([entry.name for entry in index.entries], [member])
            self.assertEqual(pfs.read_member(stream, index, index.entries[0]).data, b"script")

    def test_bgi_rebuild_preserves_member_codec_and_index_metadata(self):
        script = BGI_SCRIPT_MAGIC + b"original"
        edited = BGI_SCRIPT_MAGIC + b"new script"
        media = b"CompressedBG fixture image"
        replacement = self.root / "replacement.bgi"
        replacement.write_bytes(edited)
        for version, compress in [(1, False), (2, True)]:
            with self.subTest(version=version):
                extra = b"Q" * bgi_writer.row_length(version)
                data = bgi_writer.build_archive([
                    ("story", bgi_writer.pack_member(script, compress=compress), extra),
                    ("media", media, extra),
                ], version=version)
                self.source.write_bytes(data)
                unchanged = self.root / f"unchanged-{version}.arc"
                self.run_component("archive.bgi", "rebuild", outputFile=str(unchanged))
                self.assertEqual(unchanged.read_bytes(), data)
                output = self.root / f"updated-{version}.arc"
                self.run_component("archive.bgi", "rebuild", outputFile=str(output),
                                   replacements={"story": str(replacement)})
                stream = BytesIO(output.read_bytes())
                index = bgi.read_index(stream)
                self.assertEqual(index.version, version)
                self.assertEqual([(entry.name, entry.extra) for entry in index.entries],
                                 [("story", extra), ("media", extra)])
                stored = bgi.read_member(stream, index, index.entries[0])
                self.assertEqual(stored.codec, "dsc" if compress else "raw")
                self.assertEqual(bgi.decode_member(stored), edited)
                self.assertEqual(bgi.read_member(stream, index, index.entries[1]).stored_data, media)

        self.source.write_bytes(data + b"opaque trailing bytes")
        with self.assertRaisesRegex(ValueError, "cannot be reproduced byte for byte"):
            self.run_component("archive.bgi", "rebuild", outputFile=str(self.root / "refused.arc"),
                               replacements={"story": str(replacement)})

    def test_bgi_v1_samples_include_system_scripts_and_coverage_diagnostics(self):
        header = BGI_SCRIPT_MAGIC + struct.pack("<I", 4)
        literal = header + struct.pack("<IIII", 3, 16, 0x0140, 0x001B) + b"Hello\0"
        dynamic = header + struct.pack("<6I", 2, 0, 8, 4, 0x0160, 0x001B)
        unknown = header + struct.pack("<I", 0x45746547)
        self.source.write_bytes(bgi_writer.build_archive([
            ("framework._bs", bgi_writer.pack_member(dynamic, compress=True)),
            ("scene.bgi", literal),
            ("stub", unknown),
            ("non-script._bs", b"not BGI"),
        ], version=2))
        result = self.sample_archive("Ethornell", self.root)
        self.assertEqual(result["status"], "sampled")
        samples = {sample["member"]: sample for sample in result["samples"]}
        self.assertEqual(set(samples), {"framework._bs", "scene.bgi", "stub"})
        self.assertEqual((self.root / samples["framework._bs"]["path"] / "framework._bs").read_bytes(), dynamic)
        reports = {sample["member"]: sample for sample in result["bgiV1Samples"]}
        self.assertEqual(reports["scene.bgi"]["status"], "passed")
        self.assertEqual(reports["scene.bgi"]["unitCount"], 1)
        self.assertEqual(reports["framework._bs"]["status"], "semantic-unsupported")
        self.assertEqual(reports["framework._bs"]["diagnostics"][0]["opcode"], 0x0160)
        self.assertEqual(reports["framework._bs"]["comparison"]["eventCount"], 0)
        self.assertEqual(reports["stub"]["status"], "structural-unavailable")
        self.assertEqual(reports["stub"]["diagnostics"][0]["code"], "unsupported_opcode")

    def test_plain_kif_samples_and_encrypted_kif_diagnostic(self):
        payload = b"CatScene" + bytes(16)
        directory = b"scene.cst".ljust(32, b"\0") + struct.pack("<II", 48, len(payload))
        self.source.write_bytes(b"KIF\0" + struct.pack("<I", 1) + directory + payload)
        result = self.sample_archive("CatSystem", self.root)
        self.assertEqual(result["status"], "sampled")
        self.assertEqual((self.root / "0/scene.cst").read_bytes(), payload)
        self.source.write_bytes(b"KIF\0" + struct.pack("<I", 1) + b"__key__.dat\0".ljust(72, b"\0"))
        with self.assertRaisesRegex(ValueError, "confirmed filename scheme"):
            self.run_component("archive.kif", "inspect")
        executable = self.root / "other.exe"
        executable.write_bytes(b"MZ")
        with self.assertRaisesRegex(ValueError, "verified against named CatScene"):
            self.run_component("archive.kif", "inspect", keyExecutable=str(executable))

    def test_plain_kif_keeps_directory_width_and_relocates_following_member(self):
        for width in (32, 64):
            def volume(data):
                offset = 8 + 2 * (width + 8)
                first = b"scene.cst".ljust(width, b"\0") + struct.pack("<II", offset, len(data))
                second = b"media.bin".ljust(width, b"\0") + struct.pack("<II", offset + len(data), 4)
                return b"KIF\0" + struct.pack("<I", 2) + first + second + data + b"keep"

            with self.subTest(width=width):
                self.source.write_bytes(volume(b"CatScene"))
                replacement = self.root / "scene.cst"
                replacement.write_bytes(b"CatScene extended")
                output = self.root / f"rebuilt-{width}.int"
                report = self.run_component("archive.kif", "rebuild", outputFile=str(output),
                                            replacements={"scene.cst": str(replacement)})
                self.assertEqual(report["changedCount"], 1)
                self.assertEqual(output.read_bytes(), volume(replacement.read_bytes()))

    def test_encrypted_kif_rebuild_matches_independent_writer_and_rejects_bad_record_copy(self):
        # Stored records, payloads and expected changed hashes from the upstream INT writer.
        key_slot = b"__key__.dat".ljust(64, b"\0") + struct.pack("<II", 456, 123456)
        encrypted_script = bytes.fromhex("89764c828eb6332bc84fb4d4483f53666c2e")
        media = bytes.fromhex("0216500e1943ba73caff063ecb03d941")
        exe = self.root / "game.exe"
        exe.touch()
        replacement = self.root / "opening.cst"
        replacement.write_bytes(b"CatScene\0" + "变长回填后重新读取".encode())
        options = {"keyExecutable": str(exe), "replacements": {"opening.cst": str(replacement)}}
        for prefixed, first, second, expected in (
            (False, "32fde007ebe3bfff", "93ef6d7e89914858", "6438e812450fd7e17da107be10ffc0cd4346d1a2ebeb6cab631e0d2c5c38b10c"),
            (True, "81b3c512c11c02ab", "c2ea25e7f9a9503e", "63a8458679101c1577891fca0f988b1aadcb8406a147e07544cf95799a581345"),
        ):
            script_record = b"vtDtxrx.zig".ljust(64, b"\0") + bytes.fromhex(first)
            media_record = b"UbbVc.ZRL".ljust(64, b"\0") + bytes.fromhex(second)
            header = struct.pack("<4sI", b"KIF\0", 3) + key_slot + script_record + media_record
            payload = key_slot + encrypted_script + script_record + media if prefixed else encrypted_script + media
            self.source.write_bytes(header + payload)
            with self.subTest(prefixed=prefixed), patch("python.archives.catsystem2_int.extract_exe_password",
                                                        return_value="verified-password"):
                original = self.root / f"original-{prefixed}.int"
                self.run_component("archive.kif", "rebuild", keyExecutable=str(exe), outputFile=str(original))
                self.assertEqual(original.read_bytes(), header + payload)
                output = self.root / f"rebuilt-{prefixed}.int"
                report = self.run_component("archive.kif", "rebuild", outputFile=str(output), **options)
                self.assertEqual(report["outputSha256"], expected)
                if prefixed:
                    self.source.write_bytes(header + bytes(len(key_slot)) + payload[len(key_slot):])
                    rejected = self.root / "rejected.int"
                    with self.assertRaisesRegex(ValueError, "prefix"):
                        self.run_component("archive.kif", "rebuild", outputFile=str(rejected), **options)
                    self.assertFalse(rejected.exists())

    def test_ypf_samples_keep_same_directory_command_table(self):
        script = (r"scenario\scene.ybn", b"YSTB" + bytes(28))
        companion = (r"scenario\YSC.YBN", b"command table")
        self.source.write_bytes(ypf(482, [script, companion]))
        result = self.sample_archive("Yuris", self.root)
        self.assertEqual(result["samples"][0]["files"], ["scenario/scene.ybn", "scenario/ysc.ybn"])
        self.assertEqual((self.root / "0/scenario/ysc.ybn").read_bytes(), companion[1])
        self.source.write_bytes(ypf(482, [script, ("ysc.ybn", companion[1])]))
        result = self.sample_archive("Yuris", self.root)
        self.assertEqual(result["status"], "sample-unavailable")
        self.assertIn("ysc.ybn", result["diagnostics"][0])

    def test_ypf_samples_prefer_a_catalogued_user_script_within_the_three_scene_budget(self):
        system = b"YSTB" + bytes(65532)
        members = [(f"scene/yst{number:05}.ybn", system) for number in range(3)]
        members.extend([("scene/yst00003.ybn", system * 3), ("scene/ysc.ybn", b"commands")])
        for version, revision, tail, story_dir in ((466, 466, 16, "userscript"), (482, 482, 20, "userscript"),
                                                  (487, 488, 20, "story")):
            paths = [b"system.txt"] * 3 + [f"project\\script\\{story_dir}\\opening.txt".encode()]
            catalog = struct.pack("<4sII", b"YSTL", revision, len(paths))
            for index, path in enumerate(paths):
                catalog += struct.pack("<II", index, len(path)) + path + bytes(tail)
            cases = [("valid", catalog, 3), ("truncated", catalog[:-1], 0)]
            if version == 487:
                cases.append(("wrong-revision", catalog[:4] + struct.pack("<I", 487) + catalog[8:], 0))
                cases.append(("wrong-index", catalog[:12] + struct.pack("<I", 9) + catalog[16:], 0))
            for label, manifest, first in cases:
                with self.subTest(version=version, catalog=label):
                    self.source.write_bytes(ypf(version, members + [("scene/yst_list.ybn", manifest)]))
                    result = self.sample_archive("Yuris", self.root / f"{version}-{label}")
                    self.assertEqual(len(result["samples"]), 3)
                    self.assertEqual(result["samples"][0]["member"], f"scene/yst{first:05}.ybn")

    def test_ypf_rebuild_preserves_shared_payloads_and_splits_only_an_edited_alias(self):
        original, updated = b"shared text", b"longer translated scene"
        members = [(name, original) for name in ("a.ybn", "b.ybn", "c.ybn")]
        replacement = self.root / "replacement"
        replacement.write_bytes(updated)
        for version in (466, 474, 481, 482, 487):
            with self.subTest(version=version):
                data = ypf(version, members, packed=True, aliases={"b.ybn": "a.ybn", "c.ybn": "a.ybn"})
                self.source.write_bytes(data)
                unchanged = self.root / f"unchanged-{version}.ypf"
                self.run_component("archive.ypf", "rebuild", outputFile=str(unchanged))
                self.assertEqual(unchanged.read_bytes(), data)
                output = self.root / f"updated-{version}.ypf"
                # A streamed archive may exceed the in-memory budget for a single script.
                with patch.object(archive, "MAX_FILE", 64):
                    result = self.run_component("archive.ypf", "rebuild", outputFile=str(output),
                                                replacements={"a.ybn": str(replacement)})
                self.assertEqual((result["formatVersion"], result["changedCount"]), (version, 1))
                with output.open("rb") as stream:
                    _, entries, read = archive.open_index("archive.ypf", stream)
                    self.assertEqual([read(e, 64) for e in entries], [updated, original, original])
                    self.assertEqual(entries[1].offset, entries[2].offset)

    def test_ypf_rejects_unproven_layouts_and_keeps_version_specific_ids_strict(self):
        self.source.write_bytes(ypf(480, [("a.ybn", b"a")]))
        with self.assertRaisesRegex(ValueError, "unsupported YPF version"):
            self.run_component("archive.ypf", "inspect")
        self.source.write_bytes(ypf(481, [("a.ybn", b"a")]))
        for component in ("archive.ypf474", "archive.ypf482"):
            with self.subTest(component=component), self.assertRaises(ValueError):
                self.run_component(component, "inspect")
        self.source.write_bytes(ypf(482, [("a.ybn", b"original")]))
        with patch.object(archive, "script_volume_index", side_effect=AssertionError("needs an extra module")):
            result = self.run_component("archive.ypf482", "inspect", verifyContents=True)
            self.assertEqual(result["verifiedEntries"], 1)
            self.assertEqual(result["formatVersion"], 482)
        self.source.write_bytes(ypf(487, [("a.ybn", b"a")]))
        with self.assertRaises(ValueError):
            self.run_component("archive.ypf482", "inspect")
        self.assertEqual(self.run_component("archive.ypf", "inspect")["formatVersion"], 487)
        self.source.write_bytes(ypf(466, [("a.ybn", b"a"), ("b.ybn", b"b")], aliases={"b.ybn": "a.ybn"}))
        with self.assertRaisesRegex(ValueError, "overlapping YPF members"):
            self.run_component("archive.ypf", "inspect")

    def test_ypf474_rebuild_preserves_the_other_member_and_checks_stored_adler32(self):
        names = (b"a.ybn", b"b.ybn")
        start = 32 + sum(23 + len(name) for name in names)
        header = bytearray(struct.pack("<4sIII", b"YPF\0", 474, 2, start).ljust(32, b"\0"))
        payload = bytearray()
        for name in names:
            stored = zlib.compress(name)
            header.extend(struct.pack("<IB", zlib.crc32(name), len(name) ^ 255))
            header.extend(b ^ 255 for b in name)
            header.extend(struct.pack("<BBIIII", 0, 1, len(name), len(stored), start + len(payload),
                                      zlib.adler32(stored)))
            payload.extend(stored)
        self.source.write_bytes(header + payload)
        replacement = self.root / "replacement"
        replacement.write_bytes(bytes(range(128)))
        output = self.root / "new.ypf"
        result = self.run_component("archive.ypf474", "rebuild", outputFile=str(output),
                                    replacements={"a.ybn": str(replacement)})
        self.assertEqual(result["changedCount"], 1)
        with output.open("rb") as stream:
            _, entries, read = archive.open_index("archive.ypf474", stream)
            self.assertEqual([read(e, 1024) for e in entries], [replacement.read_bytes(), b"b.ybn"])
        payload[-1] ^= 1
        self.source.write_bytes(header + payload)
        with self.assertRaisesRegex(ValueError, "Adler32"):
            self.run_component("archive.ypf474", "inspect", verifyContents=True)

    def test_wsc_length_change_relocates_forward_and_backward_branches(self):
        dialogue = b"\x41\0\0\0\0A\0"
        end = 11 + len(dialogue) + 6
        conditional = b"\x01" + bytes(5) + struct.pack("<iB", end - 11, 0)
        jump = b"\x06" + struct.pack("<IB", end + 11, 0)
        trailer = b"\xff" + bytes(range(8))
        # A backward relative branch after the edited field moves its base, but keeps its target.
        back = b"\x01" + bytes(5) + struct.pack("<iB", -(end + 11), 0)
        stored = (conditional + dialogue + jump + back + trailer).translate(willplus_wsc.ENCODE)
        script = willplus_wsc.ScriptText(stored)
        rebuilt = script.build({"cmd:1:text": "ABCDE"}).translate(willplus_wsc.DECODE)
        self.assertEqual(struct.unpack_from("<i", rebuilt, 6)[0], end - 11 + 4)
        self.assertEqual(struct.unpack_from("<I", rebuilt, end - 6 + 4 + 1)[0], end + 11 + 4)
        self.assertEqual(struct.unpack_from("<i", rebuilt, end + 4 + 6)[0], -(end + 4 + 11))
        self.assertEqual(rebuilt[-9:], trailer)
        with self.assertRaises(ValueError):
            willplus_wsc.ScriptText(stored[:-8])

    def test_pfs_rejects_unsafe_index_before_any_extraction(self):
        self.source.write_bytes(pfs.build([("scene.ast", b"script"), ("../other", b"bad")]))
        output = self.root / "extracted"
        with self.assertRaisesRegex(ValueError, "unsafe archive"):
            self.run_component("archive.pfs8", "extract", outputDirectory=str(output), members=["scene.ast"])
        self.assertFalse(output.exists())

    def test_pfs8_rebuild_replaces_members_and_preserves_untouched_bytes(self):
        original = pfs.build([("scripts\\scene.ast", b"original script"), ("media\\bg.png", b"untouched-media")])
        self.source.write_bytes(original)
        unchanged_path = self.root / "same.ast"
        unchanged_path.write_bytes(b"original script")
        noop_output = self.root / "noop.pfs"
        noop = self.run_component("archive.pfs8", "rebuild", outputFile=str(noop_output),
                                  replacements={"scripts\\scene.ast": str(unchanged_path)})
        self.assertTrue(noop["byteIdentical"])
        self.assertEqual(noop["changedCount"], 0)
        self.assertEqual(noop_output.read_bytes(), original)

        patched_bytes = b"translated script with longer utf-8 text"
        patched_path = self.root / "patched.ast"
        patched_path.write_bytes(patched_bytes)
        rebuilt_output = self.root / "rebuilt.pfs"
        rebuilt = self.run_component("archive.pfs8", "rebuild", outputFile=str(rebuilt_output),
                                     replacements={"scripts\\scene.ast": str(patched_path)})
        self.assertFalse(rebuilt["byteIdentical"])
        self.assertEqual(rebuilt["changedCount"], 1)
        self.assertEqual(rebuilt["entryCount"], 2)
        extracted = self.root / "verified"
        report = archive.execute(dict(protocolVersion=1, component="archive.pfs8", operation="extract",
                                      archive=str(rebuilt_output), outputDirectory=str(extracted),
                                      verifyContents=True))
        self.assertTrue(report["allContentsVerified"])
        self.assertEqual((extracted / "scripts/scene.ast").read_bytes(), patched_bytes)
        self.assertEqual((extracted / "media/bg.png").read_bytes(), b"untouched-media")

    def test_member_readback_checks_named_pfs_outputs_and_preserved_data(self):
        volume = 'scripts.pfs'
        original = {'one.ast': b'one', 'two.ast': b'two', 'bg.bin': b'media'}
        self.source.write_bytes(pfs.build(list(original.items())))
        translated = {'one.ast': b'first', 'two.ast': b'other'}
        request = dict(resourceFiles=[volume], targetLanguage='en')
        digests = {}
        changes = dict(record_members(translated.items(), digests))
        translations = {k: v.decode() for k, v in translated.items()}
        record = build_readback(request, translations, {volume: digests})
        validate = dict(request, operation='validate', outputFiles=[volume], **record)
        expected = expected_members(validate, translations, [volume])[volume]

        def check(output):
            archive.check_pfs8_replacement(self.source, output, set(expected))
            with output.open('rb') as stream:
                index = archive.pfs8_index(stream)
                entries = {entry.name: entry for entry in index.entries}
                for member, digest in expected.items():
                    data = pfs.read_member(stream, index, entries[member], max_stored_size=4096).data
                    verify_member(member, data, digest)

        for name, contents in [('valid', changes), ('missing', {'one.ast': b'first'}),
                               ('swapped', {'one.ast': b'other', 'two.ast': b'first'}),
                               ('damaged', changes | {'bg.bin': b'lost'})]:
            with self.subTest(name=name):
                output = self.root / (name + '.pfs')
                archive.rebuild_pfs8(self.source, output, contents)
                if name == 'valid':
                    check(output)
                else:
                    with self.assertRaises(ValueError):
                        check(output)
