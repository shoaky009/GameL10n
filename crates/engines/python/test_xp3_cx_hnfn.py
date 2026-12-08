"""Tests for generic xp3-hnfn index/append rebuild and parameterized xp3-cx primitives."""
import io
from pathlib import Path
import struct
import sys
import tempfile
import unittest
import zlib

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "adapters/components/kirikiri"))
import xp3_cx
import xp3_hnfn


def chunk(tag, body):
    return tag + struct.pack("<Q", len(body)) + body


def hnfn_record(checksum, name, *, trailer=b"\0\0"):
    encoded = name.encode("utf-16le")
    return chunk(b"hnfn", struct.pack("<IH", checksum, len(encoded) // 2) + encoded + trailer)


def build_hnfn_xp3(members, *, extra_top=(), version2=True):
    """Build a synthetic XP3 archive with hnfn records, File records, and optional extras.

    Each member is (alias, hnfn_names, raw_bytes, flags, adler_override).
    """
    if version2:
        data = bytearray(b"XP3\r\n \n\x1a\x8bg\x01" + struct.pack("<Q", 0x17) + bytes(13) + bytes(8))
        pointer_offset = 32
    else:
        data = bytearray(b"XP3\r\n \n\x1a\x8bg\x01" + bytes(8))
        pointer_offset = 11

    records = []
    for alias, hnfn_names, content, flags, adler_override in members:
        adler = (zlib.adler32(content) & 0xFFFFFFFF) if adler_override is None else adler_override
        for display_name in hnfn_names:
            records.append(hnfn_record(adler, display_name))
        stored = zlib.compress(content)
        seg_offset = len(data)
        data.extend(stored)
        encoded_alias = alias.encode("utf-16le")
        info = (
            struct.pack("<IQQH", flags, len(content), len(stored), len(encoded_alias) // 2)
            + encoded_alias
            + b"\0\0"
        )
        body = (
            chunk(b"time", struct.pack("<Q", 132000000000000000))
            + chunk(b"adlr", struct.pack("<I", adler))
            + chunk(b"segm", struct.pack("<IQQQ", 1, seg_offset, len(content), len(stored)))
            + chunk(b"info", info)
        )
        records.append(chunk(b"File", body))
    for tag, body in extra_top:
        records.append(chunk(tag, body))

    raw_index = b"".join(records)
    packed_index = zlib.compress(raw_index)
    index_at = len(data)
    data.extend(b"\x01" + struct.pack("<QQ", len(packed_index), len(raw_index)) + packed_index)
    struct.pack_into("<Q", data, pointer_offset, index_at)
    return bytes(data)


def synthetic_pe_with_export(dll_name, export_names, extra_bytes=b""):
    """Build a minimal valid PE32 image with one .rdata section containing an export table."""
    dos = bytearray(0x80)
    dos[:2] = b"MZ"
    struct.pack_into("<I", dos, 0x3C, 0x80)

    # PE header (24) + Optional Header PE32 (224) + 1 section header (40) = 288 bytes
    rdata_rva = 0x1000
    rdata_raw = 0x200
    # Build export directory inside .rdata starting at offset 0:
    # 0x00..0x28: IMAGE_EXPORT_DIRECTORY (40 bytes)
    # 0x28..: name pointer table (4 * N), followed by strings
    name_ptrs_off = 0x28
    str_off = name_ptrs_off + 4 * len(export_names)
    dll_name_rva = rdata_rva + str_off
    strings = bytearray(dll_name.encode("ascii") + b"\0")
    sym_rvas = []
    for sym in export_names:
        sym_rvas.append(rdata_rva + str_off + len(strings))
        strings.extend(sym.encode("ascii") + b"\0")

    rdata = bytearray(0x28 + 4 * len(export_names))
    struct.pack_into("<I", rdata, 12, dll_name_rva)
    struct.pack_into("<I", rdata, 24, len(export_names))
    struct.pack_into("<I", rdata, 32, rdata_rva + name_ptrs_off)
    for i, rva in enumerate(sym_rvas):
        struct.pack_into("<I", rdata, name_ptrs_off + i * 4, rva)
    rdata.extend(strings)
    rdata.extend(extra_bytes)
    while len(rdata) < 0x200:
        rdata.append(0)

    pe_hdr = bytearray(b"PE\0\0")
    pe_hdr.extend(struct.pack("<HHIIIHH", 0x014C, 1, 0, 0, 0, 224, 0x2102))
    opt = bytearray(224)
    struct.pack_into("<H", opt, 0, 0x10B)  # PE32
    struct.pack_into("<I", opt, 92, 16)  # NumberOfRvaAndSizes
    struct.pack_into("<II", opt, 96, rdata_rva, len(rdata))  # Export Directory
    sec = bytearray(40)
    sec[:6] = b".rdata"
    struct.pack_into("<IIII", sec, 8, len(rdata), rdata_rva, len(rdata), rdata_raw)

    image = bytearray(dos)
    image.extend(pe_hdr)
    image.extend(opt)
    image.extend(sec)
    assert len(image) <= rdata_raw
    image.extend(bytes(rdata_raw - len(image)))
    image.extend(rdata)
    return bytes(image)


class Xp3HnfnTest(unittest.TestCase):
    def test_read_find_and_append_rebuild_preserve_collisions_and_auxiliary_chunks(self):
        shared_hash = 0x12345678
        archive = build_hnfn_xp3(
            [
                ("md5_alias_a", ["scn/intro.scn"], b"scene-alpha-bytes", 0x80000000, shared_hash),
                ("md5_alias_b", ["scn/outro.scn"], b"scene-beta-bytes!", 0x80000000, shared_hash),
                ("startup.tjs", [], b"// decoy", 0, None),
                ("md5_font", ["fonts/body.ttf"], b"TTFDATA", 0x80000000, None),
            ],
            extra_top=[(b"aux!", b"opaque-payload")],
        )
        index = xp3_hnfn.read_index(io.BytesIO(archive))
        self.assertEqual(index.hnfn_count, 3)
        self.assertEqual(len(index.members), 4)
        self.assertEqual(index.collisions, 1)

        scenes = xp3_hnfn.find_members(index, ["*.scn"])
        self.assertEqual([m.alias for m in scenes], ["md5_alias_a", "md5_alias_b"])
        self.assertEqual(scenes[0].names, ("scn/intro.scn", "scn/outro.scn"))
        self.assertEqual(xp3_hnfn.find_members(index, ["startup.tjs"])[0].alias, "startup.tjs")

        with tempfile.TemporaryDirectory() as tmp:
            src = Path(tmp) / "data.xp3"
            out_same = Path(tmp) / "same.xp3"
            out_mod = Path(tmp) / "mod.xp3"
            src.write_bytes(archive)

            # Empty rebuild is byte-identical.
            xp3_hnfn.rebuild_append(src, out_same, index, {})
            self.assertEqual(out_same.read_bytes(), archive)

            # Edit only the first colliding record by record_id, keeping original adlr.
            target_id = scenes[0].record_id
            replacement = b"MODIFIED-SCENE-ALPHA-PAYLOAD"
            xp3_hnfn.rebuild_append(src, out_mod, index, {target_id: replacement})

            rebuilt = out_mod.read_bytes()
            # Original bytes except the 8-byte index pointer stay untouched.
            self.assertEqual(rebuilt[: index.pointer_offset], archive[: index.pointer_offset])
            self.assertEqual(
                rebuilt[index.pointer_offset + 8 : len(archive)],
                archive[index.pointer_offset + 8 :],
            )

            with out_mod.open("rb") as stream:
                new_index = xp3_hnfn.read_index(stream)
                self.assertEqual(
                    [tag for tag, _ in new_index.records],
                    [tag for tag, _ in index.records],
                )
                self.assertEqual(new_index.records[-1], (b"aux!", b"opaque-payload"))
                self.assertEqual(
                    xp3_hnfn.read_raw_member(stream, new_index.by_record_id[target_id]),
                    replacement,
                )
                self.assertEqual(
                    xp3_hnfn.read_raw_member(stream, new_index.by_record_id[scenes[1].record_id]),
                    b"scene-beta-bytes!",
                )
                # Original adlr preserved.
                self.assertEqual(new_index.by_record_id[target_id].adler32, shared_hash)

            # Updating checksum on a colliding hash must be rejected.
            out_bad = Path(tmp) / "bad.xp3"
            with self.assertRaisesRegex(ValueError, "collision"):
                xp3_hnfn.rebuild_append(
                    src, out_bad, index, {target_id: (replacement, 0xCAFEBABE)}, update_checksum=True
                )

            # Updating checksum on a non-colliding member updates both File/adlr and hnfn.
            font_member = xp3_hnfn.find_members(index, ["*.ttf"])[0]
            new_font = b"UPDATED-FONT-BYTES"
            new_adler = zlib.adler32(new_font) & 0xFFFFFFFF
            out_upd = Path(tmp) / "upd.xp3"
            xp3_hnfn.rebuild_append(
                src, out_upd, index, {font_member.record_id: (new_font, new_adler)}, update_checksum=True
            )
            with out_upd.open("rb") as stream:
                upd_index = xp3_hnfn.read_index(stream)
                updated_font = upd_index.by_record_id[font_member.record_id]
                self.assertEqual(updated_font.adler32, new_adler)
                self.assertEqual(updated_font.names, ("fonts/body.ttf",))
                self.assertEqual(xp3_hnfn.read_raw_member(stream, updated_font), new_font)

    def test_inspect_and_list_reports(self):
        archive = build_hnfn_xp3(
            [
                ("a1", ["scn/a.scn"], b"aaa", 0x80000000, None),
                ("a2", ["scn/b.scn"], b"bbb", 0x80000000, None),
                ("k1", ["sys/ui.ks"], b"ccc", 0x80000000, None),
            ]
        )
        insp = xp3_hnfn.inspect_archive(io.BytesIO(archive))
        self.assertTrue(insp["success"])
        self.assertEqual(insp["entries"], 3)
        self.assertEqual(insp["hnfnCount"], 3)
        self.assertEqual(dict((e["ext"], e["count"]) for e in insp["topExtensions"]), {".scn": 2, ".ks": 1})

        listed = xp3_hnfn.list_members_report(io.BytesIO(archive), ["*.scn"])
        self.assertEqual(listed["matched"], 2)
        self.assertEqual([m["names"][0] for m in listed["members"]], ["scn/a.scn", "scn/b.scn"])

    def test_md5_aliased_kirikiri_png_security_stub_is_preserved_not_rejected(self):
        # Simulate Kirikiri v2 XP3 with PNG protection notice at offset 40 and MD5-aliased stub.
        data = bytearray(b"XP3\r\n \n\x1a\x8bg\x01" + struct.pack("<Q", 0x17) + bytes(13) + bytes(8))
        data.extend(b"\x89PNG\n\x1a\n" + bytes(205))  # covers 40..252 including 88..245
        payload = b"hello-real-member"
        packed = zlib.compress(payload)
        seg_off = len(data)
        data.extend(packed)
        adler = zlib.adler32(payload) & 0xFFFFFFFF

        stub_alias = "0a784000b881a52857d00317f545af36".encode("utf-16le")
        stub_info = struct.pack("<IQQH", 0, 910, 910, len(stub_alias) // 2) + stub_alias + b"\0\0"
        stub_file = chunk(
            b"File",
            chunk(b"adlr", struct.pack("<I", 0x689792E4))
            + chunk(b"segm", struct.pack("<IQQQ", 0, 88, 157, 157))
            + chunk(b"info", stub_info),
        )
        real_alias = "11111111111111111111111111111111".encode("utf-16le")
        real_info = struct.pack("<IQQH", 0x80000000, len(payload), len(packed), len(real_alias) // 2) + real_alias + b"\0\0"
        real_file = chunk(
            b"File",
            chunk(b"adlr", struct.pack("<I", adler))
            + chunk(b"segm", struct.pack("<IQQQ", 1, seg_off, len(payload), len(packed)))
            + chunk(b"info", real_info),
        )
        raw_index = hnfn_record(adler, "scn/test.scn") + stub_file + real_file
        packed_index = zlib.compress(raw_index)
        struct.pack_into("<Q", data, 32, len(data))
        data.extend(b"\x01" + struct.pack("<QQ", len(packed_index), len(raw_index)) + packed_index)

        index = xp3_hnfn.read_index(io.BytesIO(data))
        self.assertEqual(len(index.members), 2)
        self.assertTrue(index.members[0].stub)
        self.assertFalse(index.members[1].stub)
        self.assertEqual(xp3_hnfn.find_members(index, ["*.scn"])[0].record_id, index.members[1].record_id)
        with self.assertRaisesRegex(ValueError, "security stub"):
            xp3_hnfn.read_raw_member(io.BytesIO(data), index.members[0])


class Xp3CxTest(unittest.TestCase):
    def test_cx_program_named_and_integer_orders_match_and_roundtrip(self):
        control = tuple(((i * 2654435761) ^ 0xA5A55A5A) & 0xFFFFFFFF for i in range(1024))
        prog_int = xp3_cx.CxProgram(
            control,
            prolog_order=(0, 2, 1),
            odd_branch_order=(0, 3, 4, 2, 1, 5),
            even_branch_order=(7, 1, 0, 4, 3, 2, 6, 5),
        )
        prog_named = xp3_cx.CxProgram(
            struct.pack("<1024I", *(w ^ 0xFFFFFFFF for w in control)),
            prolog_order=("imm", "table", "arg"),
            odd_branch_order=("shr", "sub_first_second", "mul", "add", "shl", "sub_second_first"),
            even_branch_order=("add_sub_imm", "dec", "not", "table", "inc", "neg", "xor_imm", "bit_swap"),
            invert_control=True,
        )
        for key in (0, 1, 0xCE2B2D73, 0xDEADBEEF, 0xFFFFFFFF):
            self.assertEqual(prog_int.execute(key), prog_named.execute(key))

        scheme = xp3_cx.CxScheme(mask=0x118, offset=0x21A, program=prog_int)
        samples = []
        for idx in range(3):
            plain = f"sample-scene-{idx}:".encode("utf-8") * 400
            adler = zlib.adler32(plain) & 0xFFFFFFFF
            encrypted = scheme.transform(plain, adler)
            self.assertNotEqual(encrypted, plain)
            self.assertEqual(scheme.decode_checked(encrypted, adler), plain)
            samples.append((encrypted, adler))
        self.assertEqual(xp3_cx.verify_members(samples, scheme.transform), {"passed": True, "verified": 3})

    def test_cx_transform_handles_equal_sparse_positions_and_zero_byte_fallback(self):
        # Force value low byte == 0 (must fall back to 1) and key1 == key2 == 3 (key2 bumps to 4).
        def fixed_xcode(_key):
            return 0x00123400, (3 << 16) | 3

        plain = bytes(range(16))
        cipher = xp3_cx.cx_transform(plain, 0x10, 0, 16, fixed_xcode)
        expected = bytearray(b ^ 1 for b in plain)
        expected[3] ^= 0x34
        expected[4] ^= 0x12
        self.assertEqual(cipher, bytes(expected))
        self.assertEqual(xp3_cx.cx_transform(cipher, 0x10, 0, 16, fixed_xcode), plain)

    def test_scan_cx_binary_finds_raw_markers_and_embedded_zlib_pe(self):
        embedded_dll = synthetic_pe_with_export(
            "cxdec_tpm.dll",
            ["V2Link", "V2Unlink"],
            extra_bytes=b"TVPSetXP3ArchiveExtractionFilter\0" + xp3_cx.LCG_MULTIPLIER_LE,
        )
        packed = zlib.compress(embedded_dll)
        host = (
            b"HOSTPADDING" * 20
            + xp3_cx.INVERTED_CONTROL_MARKER
            + b"\0" * 16
            + struct.pack("<II", len(embedded_dll), len(packed))
            + packed
            + b"TAIL" * 8
        )
        report = xp3_cx.scan_cx_binary(host)
        self.assertTrue(report["success"])
        self.assertEqual(len(report["invertedControlMarkerOffsets"]), 1)
        self.assertEqual(report["embeddedPeCount"], 1)
        item = report["embeddedPe"][0]
        self.assertEqual(item["dllName"], "cxdec_tpm.dll")
        self.assertEqual(item["exports"], ["V2Link", "V2Unlink"])
        self.assertTrue(item["hasV2Link"])
        self.assertTrue(item["hasFilterName"])
        self.assertTrue(item["hasCxdecText"])
        self.assertEqual(len(item["lcgOffsets"]), 1)
        self.assertEqual(item["prefixHeader"]["layout"], "unpacked_u32,packed_u32")
        self.assertEqual(item["unpackedBytes"], len(embedded_dll))
        self.assertEqual(item["packedBytes"], len(packed))

        with tempfile.TemporaryDirectory() as tmp:
            host_path = Path(tmp) / "game.exe"
            out_path = Path(tmp) / "embedded.dll"
            host_path.write_bytes(host)
            ext = xp3_cx.extract_embedded_pe(host_path, item["offset"], out_path)
            self.assertTrue(ext["success"])
            self.assertEqual(out_path.read_bytes(), embedded_dll)
            # Refuses to overwrite existing output file.
            with self.assertRaises(FileExistsError):
                xp3_cx.extract_embedded_pe(host_path, item["offset"], out_path)


if __name__ == "__main__":
    unittest.main()
