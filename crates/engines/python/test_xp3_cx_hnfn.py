"""Tests for generic xp3-hnfn index/append rebuild, xp3-cx primitives, and xp3-hnfn-scn runtime."""
import hashlib
import io
import json
from pathlib import Path
import runpy
import struct
import sys
import tempfile
import unittest
import zipfile
import zlib

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "adapters/kirikiri"))
sys.path.insert(0, str(ROOT / "adapters/components"))
import xp3_cx
import xp3_hnfn


def _load_reference_library():
    candidates = []
    current = ROOT / "target/runtime/engine-tools/current.json"
    if current.is_file():
        meta = json.loads(current.read_text("utf-8"))
        rev = meta.get("revision")
        if rev:
            candidates.append(current.parent / "references" / rev / "library.zip")
    candidates.append(ROOT / "crates/engines/tests/fixtures/kirikiri-scn-reference-442ae2f.zip")
    for zip_path in candidates:
        if not zip_path.is_file():
            continue
        with zipfile.ZipFile(zip_path) as zf:
            if "python/engines/kirikiri_scn.py" not in zf.namelist():
                continue
        if str(zip_path) not in sys.path:
            sys.path.insert(0, str(zip_path))
        return True
    return False


HAS_REFERENCE_LIBRARY = _load_reference_library()
if HAS_REFERENCE_LIBRARY:
    import xp3_hnfn_scn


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
        self.assertTrue(insp["hasScn"])
        self.assertTrue(insp["hasKs"])
        self.assertFalse(insp["hasFonts"])
        self.assertEqual(len(insp["scriptSamples"]), 2)

        listed = xp3_hnfn.list_members_report(io.BytesIO(archive), ["*.scn"])
        self.assertEqual(listed["matched"], 2)
        self.assertEqual([m["names"][0] for m in listed["members"]], ["scn/a.scn", "scn/b.scn"])

    def test_read_member_write_filtered_archive_and_probe_index(self):
        control = tuple(((i * 2654435761) ^ 0x5A5AA5A5) & 0xFFFFFFFF for i in range(1024))
        scheme = xp3_cx.CxScheme(0xFF, 0x40, xp3_cx.CxProgram(control))
        plain_a = b"PSB\0" + b"alpha-scene-payload" * 30
        plain_b = b"PSB\0" + b"beta-longer-scene-payload" * 60
        adler_a = zlib.adler32(plain_a) & 0xFFFFFFFF
        adler_b = zlib.adler32(plain_b) & 0xFFFFFFFF
        archive = build_hnfn_xp3(
            [
                ("md5_a", ["scn/a.scn"], scheme.transform(plain_a, adler_a), 0x80000000, adler_a),
                ("md5_b", ["scn/b.scn"], scheme.transform(plain_b, adler_b), 0x80000000, adler_b),
                ("md5_f", ["font/embfontlist.tjs"], b"embfontlist", 0, None),
                ("md5_o", ["font/main.otf"], b"OTTOfontdata", 0, None),
            ]
        )
        insp = xp3_hnfn.inspect_archive(io.BytesIO(archive))
        self.assertTrue(insp["hasFonts"])
        self.assertEqual(insp["fontMembers"], ["font/embfontlist.tjs", "font/main.otf"])
        self.assertEqual(len({s["rawSize"] for s in insp["scriptSamples"]}), 2)

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            src = root / "data.xp3"
            out_same = root / "same.xp3"
            out_mod = root / "mod.xp3"
            src.write_bytes(archive)

            with src.open("rb") as stream:
                index = xp3_hnfn.read_index(stream)
                scn_a = xp3_hnfn.find_members(index, ["scn/a.scn"])[0]
                scn_b = xp3_hnfn.find_members(index, ["scn/b.scn"])[0]
                self.assertEqual(xp3_hnfn.read_member(stream, scn_a, scheme), plain_a)
                self.assertEqual(xp3_hnfn.read_member(stream, scn_b, scheme), plain_b)

            # Empty edits produce strictly byte-identical copy.
            xp3_hnfn.write_filtered_archive(src, out_same, index, {}, scheme)
            self.assertEqual(out_same.read_bytes(), archive)

            # Filtered edit preserves original adlr and untouched members.
            edited_a = b"PSB\0" + b"TRANSLATED-ALPHA" * 40
            xp3_hnfn.write_filtered_archive(src, out_mod, index, {scn_a.record_id: edited_a}, scheme)
            with out_mod.open("rb") as stream:
                new_index = xp3_hnfn.read_index(stream)
                new_a = new_index.by_record_id[scn_a.record_id]
                self.assertEqual(new_a.adler32, adler_a)
                self.assertEqual(
                    xp3_hnfn.read_member(stream, new_a, scheme, verify_adler=False), edited_a
                )
                self.assertEqual(
                    xp3_hnfn.read_member(stream, new_index.by_record_id[scn_b.record_id], scheme),
                    plain_b,
                )

            # Probe index with 64-byte header -> requests index range -> parses cleanly.
            probe_dir = root / "probe"
            probe_dir.mkdir()
            head_len = 64
            (probe_dir / "data.xp3").write_bytes(archive[:head_len])
            file_info = dict(path="data.xp3", length=len(archive), headerBytes=head_len)
            req = dict(sourceDirectory=str(probe_dir), probeFiles=[file_info], probeRanges=[])
            status, payload = xp3_hnfn.probe_index(req, file_info)
            self.assertEqual(status, "read")
            self.assertEqual(len(payload), 1)
            ranges = []
            for idx_num, item in enumerate(payload):
                rpath = root / f"range-{idx_num}.bin"
                rpath.write_bytes(archive[item["offset"] : item["offset"] + item["length"]])
                ranges.append(dict(item, dataPath=str(rpath)))
            req["probeRanges"] = ranges
            status2, parsed = xp3_hnfn.probe_index(req, file_info)
            self.assertEqual(status2, "index")
            self.assertEqual(parsed.hnfn_count, 4)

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

            # In-memory find_embedded_pe & sha256 verification.
            pe_bytes, meta = xp3_cx.find_embedded_pe(
                host, expected_sha256=item["sha256"], offset=item["offset"]
            )
            self.assertEqual(pe_bytes, embedded_dll)
            self.assertEqual(meta["dllName"], "cxdec_tpm.dll")
            # Wrong offset still falls back to scanning when expected_sha256 is supplied.
            pe_bytes2, _ = xp3_cx.find_embedded_pe(host, expected_sha256=item["sha256"], offset=0)
            self.assertEqual(pe_bytes2, embedded_dll)
            with self.assertRaisesRegex(ValueError, "not found|mismatch"):
                xp3_cx.find_embedded_pe(host, expected_sha256="0" * 64, offset=item["offset"])

    def test_cxdec_tpm_params_mt19937_dual_table_and_scan_binary(self):
        # Standard MT19937 (mt19937ar.c) reference vectors for seed=5489.
        mt = xp3_cx.mt19937_random(5489)
        self.assertEqual([mt(), mt(), mt()], [3499211612, 581869302, 3890346734])

        # Build a standard cxdec.tpm `--data--` KV block: PARAMS (22 B) + TABLE (4 KiB or 8 KiB).
        def build_kv(params_bytes, table_bytes):
            return (
                b"--data--"
                + b"PARAMS\0"
                + struct.pack("<H", len(params_bytes))
                + params_bytes
                + b"TABLE\0"
                + struct.pack("<H", len(table_bytes))
                + table_bytes
                + b"\0"
            )

        even_slots = bytes((6, 1, 4, 7, 2, 5, 0, 3))
        odd_slots = bytes((2, 3, 4, 1, 0, 5))
        prolog_slots = bytes((2, 1, 0))
        table_a = struct.pack("<1024I", *(((i * 2654435761) ^ 0x13579BDF) & 0xFFFFFFFF for i in range(1024)))
        table_b = struct.pack("<1024I", *(((i * 2246822519) ^ 0x2468ACE0) & 0xFFFFFFFF for i in range(1024)))

        # 1) LCG mode + 4 KiB table inside embedded PE scanned via scan_cx_binary.
        params_lcg = even_slots + odd_slots + prolog_slots + bytes((0x00,)) + struct.pack("<HH", 0x19F, 0x113)
        dll_lcg = synthetic_pe_with_export(
            "cxdec.tpm.dll",
            ["V2Link", "V2Unlink"],
            extra_bytes=b"TVPSetXP3ArchiveExtractionFilter\0" + build_kv(params_lcg, table_a),
        )
        packed = zlib.compress(dll_lcg)
        host = b"MZ" + b"\0" * 64 + struct.pack("<II", len(dll_lcg), len(packed)) + packed
        report = xp3_cx.scan_cx_binary(host)
        self.assertEqual(report["embeddedPeCount"], 1)
        tpm_meta = report["embeddedPe"][0]["cxdecTpmData"]
        self.assertTrue(tpm_meta["hasValidParams"])
        self.assertTrue(tpm_meta["hasControlTable"])
        self.assertFalse(tpm_meta["useMt19937"])
        self.assertEqual(tpm_meta["tableMode"], 1)
        self.assertEqual(tpm_meta["mask"], "0x19f")
        self.assertEqual(tpm_meta["offset"], "0x113")

        scheme_lcg = xp3_cx.scheme_from_cxdec_tpm_pe(dll_lcg)
        # Verify explicit inverted slot orders match scheme_from_cxdec_tpm_pe bit-for-bit.
        manual_prog = xp3_cx.CxProgram(
            table_a,
            prolog_order=("table", "arg", "imm"),
            odd_branch_order=("shl", "mul", "add", "sub_second_first", "sub_first_second", "shr"),
            even_branch_order=("add_sub_imm", "neg", "bit_swap", "table", "inc", "xor_imm", "not", "dec"),
        )
        for key in (0, 1, 0xEB89FA1C, 0xC434245E):
            self.assertEqual(scheme_lcg.execute_xcode(key), manual_prog.execute(key))

        # 2) MT19937 + 8 KiB dual-table XOR mode (flags = 0x81: bit 7 MT19937, bit 0 tableMode=2).
        params_mt = even_slots + odd_slots + prolog_slots + bytes((0x81,)) + struct.pack("<HH", 0x1FF, 0x80)
        dll_mt = synthetic_pe_with_export("cxdec.tpm.dll", ["V2Link"], extra_bytes=build_kv(params_mt, table_a + table_b))
        scheme_mt = xp3_cx.scheme_from_cxdec_tpm_pe(dll_mt)
        xored = bytes(a ^ b for a, b in zip(table_a, table_b))
        manual_mt = xp3_cx.CxProgram(
            xored,
            prolog_order=("table", "arg", "imm"),
            odd_branch_order=("shl", "mul", "add", "sub_second_first", "sub_first_second", "shr"),
            even_branch_order=("add_sub_imm", "neg", "bit_swap", "table", "inc", "xor_imm", "not", "dec"),
            prng_factory=xp3_cx.mt19937_random,
        )
        for key in (0x12345678, 0xCAFEBABE):
            self.assertEqual(scheme_mt.execute_xcode(key), manual_mt.execute(key))
            self.assertNotEqual(scheme_mt.execute_xcode(key), manual_prog.execute(key))
        plain = b"PSB\0" + b"mt19937-dual-table-roundtrip" * 40
        adler = zlib.adler32(plain) & 0xFFFFFFFF
        self.assertEqual(scheme_mt.decode_checked(scheme_mt.transform(plain, adler), adler), plain)

    def test_probe_embedded_pe_respects_64k_header_and_chunks_probe_ranges(self):
        embedded_dll = synthetic_pe_with_export("cxdec_tpm.dll", ["V2Link"])
        packed = zlib.compress(embedded_dll)
        plugin_sha = hashlib.sha256(embedded_dll).hexdigest()
        # Place embedded PE past the 64 KiB header window inside a valid MZ binary.
        prefix = b"MZ" + b"\0" * (70000 - 2)
        exe_bytes = prefix + packed + b"END"
        offset = len(prefix)

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            probe_dir = root / "probe"
            probe_dir.mkdir()
            (probe_dir / "game.exe").write_bytes(exe_bytes[:65536])
            (probe_dir / "other.exe").write_bytes(b"MZ" + b"\0" * 65534)

            req = dict(
                sourceDirectory=str(probe_dir),
                probeFiles=[
                    dict(path="game.exe", length=len(exe_bytes), headerBytes=65536),
                    dict(path="other.exe", length=len(exe_bytes), headerBytes=65536),
                ],
                probeRanges=[],
            )
            r0 = xp3_cx.probe_embedded_pe(
                req, offset=offset, packed_bytes=len(packed), expected_sha256=plugin_sha
            )
            self.assertEqual(r0["status"], "read")
            self.assertEqual(len(r0["probeReads"]), 2)

            # Supply ranges to Round 1.
            ranges = []
            for i, read in enumerate(r0["probeReads"]):
                src_data = exe_bytes if read["path"] == "game.exe" else b"MZ" + b"\0" * len(exe_bytes)
                rpath = root / f"r{i}.bin"
                rpath.write_bytes(src_data[read["offset"] : read["offset"] + read["length"]])
                ranges.append(dict(read, dataPath=str(rpath)))
            req["probeRanges"] = ranges
            r1 = xp3_cx.probe_embedded_pe(
                req, offset=offset, packed_bytes=len(packed), expected_sha256=plugin_sha
            )
            self.assertEqual(r1["status"], "matched")
            self.assertEqual(r1["path"], "game.exe")
            self.assertEqual(r1["pe"], embedded_dll)

            # Wrong expected_sha256 returns unmatched once ranges are present.
            r_miss = xp3_cx.probe_embedded_pe(
                req, offset=offset, packed_bytes=len(packed), expected_sha256="f" * 64
            )
            self.assertEqual(r_miss["status"], "unmatched")

    def test_verify_members_extended_gates(self):
        control = tuple(((i * 1103515245) ^ 0x12345678) & 0xFFFFFFFF for i in range(1024))
        scheme = xp3_cx.CxScheme(0xFF, 0x20, xp3_cx.CxProgram(control))
        p1 = b"PSB\0" + b"short-scene"
        p2 = b"PSB\0" + b"longer-scene-payload"
        p3 = b"PSB\0" + b"same1-scene"  # same length as p1
        s1 = (scheme.transform(p1, zlib.adler32(p1) & 0xFFFFFFFF), zlib.adler32(p1) & 0xFFFFFFFF)
        s2 = (scheme.transform(p2, zlib.adler32(p2) & 0xFFFFFFFF), zlib.adler32(p2) & 0xFFFFFFFF)
        s3 = (scheme.transform(p3, zlib.adler32(p3) & 0xFFFFFFFF), zlib.adler32(p3) & 0xFFFFFFFF)

        ok = xp3_cx.verify_members(
            [s1, s2],
            scheme.transform,
            require_distinct_lengths=True,
            expected_magic=b"PSB\0",
            check_plaintext=lambda plain: b"scene" in plain,
        )
        self.assertTrue(ok["passed"])
        self.assertEqual(ok["distinctLengths"], 2)

        same_len = xp3_cx.verify_members(
            [s1, s3], scheme.transform, require_distinct_lengths=True, expected_magic=b"PSB\0"
        )
        self.assertFalse(same_len["passed"])
        self.assertEqual(same_len["reason"], "insufficient_distinct_lengths")

        bad_magic = xp3_cx.verify_members([s1, s2], scheme.transform, expected_magic=b"TJS2")
        self.assertFalse(bad_magic["passed"])
        self.assertEqual(bad_magic["reason"], "magic_mismatch")


@unittest.skipUnless(HAS_REFERENCE_LIBRARY, "GalTransl reference library zip not prepared")
class Xp3HnfnScnRuntimeTest(unittest.TestCase):
    def _build_fixture(self, root):
        psb_fn = runpy.run_path(
            str(ROOT / "crates/engines/tests/fixtures/kirikiri_scn_fixture.py")
        )["psb"]
        control = tuple(((i * 2654435761) ^ 0x336699CC) & 0xFFFFFFFF for i in range(1024))
        control_bytes = struct.pack("<1024I", *control)
        embedded_dll = synthetic_pe_with_export(
            "cxdec_tpm.dll",
            ["V2Link", "V2Unlink"],
            extra_bytes=b" Encryption control block" + control_bytes,
        )
        packed_dll = zlib.compress(embedded_dll)
        plugin_sha = hashlib.sha256(embedded_dll).hexdigest()
        exe_prefix = b"MZ" + b"\0" * (70000 - 2)
        exe_bytes = exe_prefix + packed_dll + b"EXE_TAIL"
        plugin_offset = len(exe_prefix)
        ctrl_off = embedded_dll.index(b" Encryption control block") + len(b" Encryption control block")

        scheme = xp3_cx.CxScheme(0x1FF, 0x80, xp3_cx.CxProgram(control))

        def enc(plain):
            adler = zlib.adler32(plain) & 0xFFFFFFFF
            return scheme.transform(plain, adler), adler

        scn1 = psb_fn(
            {
                "scenes": [
                    {
                        "title": "第一章",
                        "texts": [
                            ["hero", [[None, "おはよう\\n世界", 6, "おはよう世界", "おはよう世界"]], None, None, None]
                        ],
                    }
                ]
            }
        )
        scn2 = psb_fn(
            {
                "scenes": [
                    {
                        "title": "第二章・長文確認",
                        "texts": [
                            ["heroine", [[None, "こんにちは、とても長い台詞です。", 16, "こんにちは、とても長い台詞です。", "こんにちは、とても長い台詞です。"]], None, None, None],
                            ["hero", [[None, "はい。", 3, "はい。", "はい。"]], None, None, None],
                        ],
                    }
                ]
            }
        )
        non_scene_psb = psb_fn({"metadata": "not-a-scene"})
        scn_adult = psb_fn(
            {
                "scenes": [
                    {
                        "texts": [
                            ["heroine", [[None, "追加シーンの台詞", 8, "追加シーンの台詞", "追加シーンの台詞"]], None, None, None]
                        ]
                    }
                ]
            }
        )

        s1_c, s1_a = enc(scn1)
        s2_c, s2_a = enc(scn2)
        ns_c, ns_a = enc(non_scene_psb)
        sa_c, sa_a = enc(scn_adult)
        emb_c, emb_a = enc('addFont("font/main.otf");\n'.encode("utf-16le"))
        otf_c, otf_a = enc(b"OTTOdummyfont")

        data_xp3 = build_hnfn_xp3(
            [
                ("md5_s1", ["scn/ch01.txt.scn"], s1_c, 0x80000000, s1_a),
                ("md5_s2", ["scn/ch02.txt.scn"], s2_c, 0x80000000, s2_a),
                ("md5_ns", ["scn/meta.scn"], ns_c, 0x80000000, ns_a),
                ("md5_ks", ["system/ui.ks"], b"[cm]\nui", 0, None),
                ("md5_emb", ["font/embfontlist.tjs"], emb_c, 0x80000000, emb_a),
                ("md5_otf", ["font/main.otf"], otf_c, 0x80000000, otf_a),
            ]
        )
        adult_xp3 = build_hnfn_xp3(
            [("md5_ad", ["scn/bonus.txt.scn"], sa_c, 0x80000000, sa_a)]
        )
        bgm_xp3 = build_hnfn_xp3([("md5_bgm", ["bgm/theme.ogg"], b"OggS1234", 0, None)])

        src_dir = root / "game"
        src_dir.mkdir()
        (src_dir / "game.exe").write_bytes(exe_bytes)
        (src_dir / "game.exe.le.config").write_bytes(b"<LEConfig/>")
        (src_dir / "data.xp3").write_bytes(data_xp3)
        (src_dir / "adult.xp3").write_bytes(adult_xp3)
        (src_dir / "bgm.xp3").write_bytes(bgm_xp3)

        def open_scheme(executable):
            pe, _ = xp3_cx.find_embedded_pe(
                Path(executable).read_bytes(),
                expected_sha256=plugin_sha,
                offset=plugin_offset,
            )
            block = pe[ctrl_off : ctrl_off + 4096]
            return xp3_cx.CxScheme(0x1FF, 0x80, xp3_cx.CxProgram(block))

        return dict(
            src_dir=src_dir,
            plugin_offset=plugin_offset,
            plugin_packed_bytes=len(packed_dll),
            plugin_sha=plugin_sha,
            open_scheme=open_scheme,
            scheme=scheme,
        )

    def test_verify_gate_font_inspect_and_full_cli_v1_lifecycle(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            fx = self._build_fixture(root)
            src_dir = fx["src_dir"]

            # 1. Verification gate passes on 2 distinct-length .scn members and fails on bad scheme.
            gate = xp3_hnfn_scn.verify_scn_filter(src_dir / "data.xp3", fx["scheme"])
            self.assertTrue(gate["passed"], gate)
            self.assertEqual(gate["verified"], 2)
            self.assertEqual(gate["distinctLengths"], 2)

            bad_gate = xp3_hnfn_scn.verify_scn_filter(
                src_dir / "data.xp3", lambda raw, _adler: raw
            )
            self.assertFalse(bad_gate["passed"])
            self.assertEqual(bad_gate["reason"], "adler32_mismatch")

            # 2. Font inspection decrypts embfontlist.tjs and .otf member metadata.
            fonts = xp3_hnfn_scn.inspect_font_members(src_dir / "data.xp3", fx["scheme"])
            self.assertEqual(fonts["configCount"], 1)
            self.assertEqual(fonts["fontCount"], 1)
            self.assertIn("font/main.otf", fonts["configs"][0]["preview"])

            font_hook_calls = []

            def extra_edits(volume, index, _scheme, is_translated, _req):
                font_hook_calls.append((volume, is_translated))
                if is_translated and volume == "data.xp3":
                    otf = xp3_hnfn.find_members(index, ["font/main.otf"])[0]
                    return {otf.record_id: b"OTTOpatchedsc"}
                return {}

            adapter = xp3_hnfn_scn.HnfnScnAdapter(
                engine_id="kirikiri-hnfn-cx-test",
                adapter_id="engine.kirikiri-hnfn-cx-test",
                adapter_version="1",
                description="Test hnfn CxDec SCN adapter",
                plugin_offset=fx["plugin_offset"],
                plugin_packed_bytes=fx["plugin_packed_bytes"],
                plugin_sha256=fx["plugin_sha"],
                open_scheme=fx["open_scheme"],
                extra_archive_edits=extra_edits,
            )

            # 3. Bounded multi-round probe using only 64 KiB initial headers + probeRanges.
            probe_dir = root / "probe_heads"
            probe_dir.mkdir()
            candidates = ["adult.xp3", "bgm.xp3", "data.xp3", "game.exe", "game.exe.le.config"]
            probe_files = []
            for rel in candidates:
                raw = (src_dir / rel).read_bytes()
                head = raw[:65536]
                (probe_dir / rel).write_bytes(head)
                probe_files.append(dict(path=rel, length=len(raw), headerBytes=len(head)))

            probe_req = dict(
                protocolVersion=1,
                operation="probe",
                sourceDirectory=str(probe_dir),
                resourceFiles=candidates,
                probeFiles=probe_files,
                probeRanges=[],
            )
            range_counter = 0
            probe_resp = None
            for _round in range(4):
                probe_resp = xp3_hnfn_scn.run_with_validation_context(probe_req, adapter.dispatch)
                if "probeReads" not in probe_resp:
                    break
                for item in probe_resp["probeReads"]:
                    data = (src_dir / item["path"]).read_bytes()[
                        item["offset"] : item["offset"] + item["length"]
                    ]
                    rpath = root / f"pr_{range_counter}.bin"
                    range_counter += 1
                    rpath.write_bytes(data)
                    probe_req["probeRanges"].append(dict(item, dataPath=str(rpath)))
            self.assertIsNotNone(probe_resp["probe"])
            probe = probe_resp["probe"]
            self.assertEqual(
                probe["requiredFiles"],
                ["adult.xp3", "data.xp3", "game.exe", "game.exe.le.config"],
            )
            self.assertEqual(
                probe["buildHints"],
                {"executable": "game.exe", "acceptsUnchangedBuild": True},
            )

            # 4. Extract returns validationContextVersion=1, stable record_id IDs, and protectedTokens.
            extract_req = dict(
                protocolVersion=1,
                operation="extract",
                sourceDirectory=str(src_dir),
                resourceFiles=probe["requiredFiles"],
                buildHints=probe["buildHints"],
            )
            ext_resp = xp3_hnfn_scn.run_with_validation_context(extract_req, adapter.dispatch)
            self.assertEqual(ext_resp["validationContextVersion"], 1)
            units = ext_resp["extraction"]["units"]
            self.assertEqual(len(units), 6)  # 2 titles + 3 dialogues in data.xp3 + 1 dialogue in adult.xp3
            line_with_nl = next(u for u in units if "\\n" in u["sourceText"])
            self.assertEqual(line_with_nl["protectedTokens"], ["\\n"])
            self.assertTrue(line_with_nl["id"].startswith("data.xp3:record:"))
            self.assertTrue(line_with_nl["locator"].startswith("record:"))
            self.assertEqual(line_with_nl["context"], "scn/ch01.txt.scn")

            # 5. Unchanged build is strictly byte-identical and keeps font member untouched.
            out_orig = root / "out_orig"
            orig_build = adapter.dispatch(
                dict(
                    protocolVersion=1,
                    operation="build",
                    sourceDirectory=str(src_dir),
                    outputDirectory=str(out_orig),
                    resourceFiles=probe["requiredFiles"],
                    buildHints=probe["buildHints"],
                    translations={},
                )
            )
            self.assertEqual(orig_build["build"]["mode"], "replace")
            for rel in probe["requiredFiles"]:
                self.assertEqual((out_orig / rel).read_bytes(), (src_dir / rel).read_bytes())

            # 6. Translated build via translationsFile edits both volumes + translated-only font hook.
            out_trans = root / "out_trans"
            adult_unit = next(u for u in units if u["resourcePath"] == "adult.xp3")
            trans_map = {
                line_with_nl["id"]: "早安\\n世界",
                adult_unit["id"]: "追加场景台词",
            }
            trans_file = root / "translations.json"
            trans_file.write_text(json.dumps(trans_map, ensure_ascii=False), encoding="utf-8")
            trans_build = adapter.dispatch(
                dict(
                    protocolVersion=1,
                    operation="build",
                    sourceDirectory=str(src_dir),
                    outputDirectory=str(out_trans),
                    resourceFiles=probe["requiredFiles"],
                    buildHints=probe["buildHints"],
                    translationsFile=str(trans_file),
                )
            )
            self.assertEqual(trans_build["build"]["files"], probe["requiredFiles"])
            # Font hook applied only on translated build.
            with (out_trans / "data.xp3").open("rb") as stream:
                idx = xp3_hnfn.read_index(stream, retain_records=False)
                otf = xp3_hnfn.find_members(idx, ["font/main.otf"])[0]
                self.assertEqual(
                    xp3_hnfn.read_member(stream, otf, fx["scheme"], verify_adler=False),
                    b"OTTOpatchedsc",
                )

            # Unknown unit ID raises error containing unitId=...
            with self.assertRaisesRegex(ValueError, "unitId="):
                adapter.dispatch(
                    dict(
                        protocolVersion=1,
                        operation="build",
                        sourceDirectory=str(src_dir),
                        outputDirectory=str(root / "out_bad"),
                        resourceFiles=probe["requiredFiles"],
                        buildHints=probe["buildHints"],
                        translations={"data.xp3:record:999999/scenes/0": "bad"},
                    )
                )

            # 7. Validate works both standalone (context=None) and via validation_context.
            val_standalone = xp3_hnfn_scn.run_with_validation_context(
                dict(
                    protocolVersion=1,
                    operation="validate",
                    sourceDirectory=str(src_dir),
                    outputDirectory=str(out_trans),
                    resourceFiles=probe["requiredFiles"],
                    outputFiles=trans_build["build"]["files"],
                    buildMode="replace",
                    buildHints=probe["buildHints"],
                    translationsFile=str(trans_file),
                ),
                adapter.dispatch,
            )
            self.assertTrue(val_standalone["validation"]["passed"], val_standalone)
            self.assertEqual(val_standalone["validation"]["runtimeStatus"], "not-tested")

            after_units = adapter.extract(
                dict(
                    protocolVersion=1,
                    operation="extract",
                    sourceDirectory=str(out_trans),
                    resourceFiles=probe["requiredFiles"],
                    buildHints=probe["buildHints"],
                )
            )["extraction"]["units"]
            ctx_file = root / "val_ctx.json"
            ctx_file.write_text(
                json.dumps(
                    dict(
                        schemaVersion=1,
                        sourceDirectory=str(src_dir),
                        outputDirectory=str(out_trans),
                        resourceFiles=probe["requiredFiles"],
                        outputFiles=trans_build["build"]["files"],
                        originalUnits=units,
                        outputUnits=after_units,
                    ),
                    ensure_ascii=False,
                ),
                encoding="utf-8",
            )
            val_ctx = xp3_hnfn_scn.run_with_validation_context(
                dict(
                    protocolVersion=1,
                    operation="validate",
                    sourceDirectory=str(src_dir),
                    outputDirectory=str(out_trans),
                    resourceFiles=probe["requiredFiles"],
                    outputFiles=trans_build["build"]["files"],
                    buildMode="replace",
                    buildHints=probe["buildHints"],
                    translationsFile=str(trans_file),
                    validationContextFile=str(ctx_file),
                ),
                adapter.dispatch,
            )
            self.assertTrue(val_ctx["validation"]["passed"], val_ctx)
            self.assertEqual(val_ctx["validation"]["runtimeStatus"], "not-tested")

            # Tampered outputUnits fails validation with structured unitId issue.
            bad_units = [
                dict(u, sourceText="错误译文") if u["id"] == adult_unit["id"] else u
                for u in after_units
            ]
            ctx_file.write_text(
                json.dumps(
                    dict(
                        schemaVersion=1,
                        sourceDirectory=str(src_dir),
                        outputDirectory=str(out_trans),
                        resourceFiles=probe["requiredFiles"],
                        outputFiles=trans_build["build"]["files"],
                        originalUnits=units,
                        outputUnits=bad_units,
                    ),
                    ensure_ascii=False,
                ),
                encoding="utf-8",
            )
            val_fail = xp3_hnfn_scn.run_with_validation_context(
                dict(
                    protocolVersion=1,
                    operation="validate",
                    sourceDirectory=str(src_dir),
                    outputDirectory=str(out_trans),
                    resourceFiles=probe["requiredFiles"],
                    outputFiles=trans_build["build"]["files"],
                    buildMode="replace",
                    buildHints=probe["buildHints"],
                    translationsFile=str(trans_file),
                    validationContextFile=str(ctx_file),
                ),
                adapter.dispatch,
            )
            self.assertFalse(val_fail["validation"]["passed"])
            self.assertEqual(val_fail["validation"]["issues"][0]["code"], "text-mismatch")
            self.assertEqual(val_fail["validation"]["issues"][0]["unitId"], adult_unit["id"])

    def test_hnfn_scn_adapter_supports_standard_protected_xp3_without_hnfn(self):
        psb_fn = runpy.run_path(
            str(ROOT / "crates/engines/tests/fixtures/kirikiri_scn_fixture.py")
        )["psb"]
        scene_plain = psb_fn(
            {
                "scenes": [
                    {
                        "title": "第一章",
                        "texts": [
                            [
                                "咲良",
                                [[None, "標準保護テスト", 7, "標準保護テスト", "標準保護テスト"]],
                                None,
                                None,
                                None,
                            ]
                        ],
                    }
                ]
            }
        )
        params = (
            bytes((6, 1, 4, 7, 2, 5, 0, 3))
            + bytes((2, 3, 4, 1, 0, 5))
            + bytes((2, 1, 0))
            + bytes((0x00,))
            + struct.pack("<HH", 0x19F, 0x113)
        )
        table = struct.pack("<1024I", *(((i * 1103515245) ^ 0x5A5A5A5A) & 0xFFFFFFFF for i in range(1024)))
        kv = (
            b"--data--PARAMS\0"
            + struct.pack("<H", len(params))
            + params
            + b"TABLE\0"
            + struct.pack("<H", len(table))
            + table
            + b"\0"
        )
        embedded_dll = synthetic_pe_with_export("cxdec.tpm.dll", ["V2Link"], extra_bytes=kv)
        packed_dll = zlib.compress(embedded_dll)
        plugin_sha = hashlib.sha256(embedded_dll).hexdigest()
        exe_prefix = b"MZ" + b"\0" * (70000 - 2)
        plugin_offset = len(exe_prefix)
        exe_bytes = exe_prefix + packed_dll

        scheme = xp3_cx.scheme_from_cxdec_tpm_pe(embedded_dll)
        adler = zlib.adler32(scene_plain) & 0xFFFFFFFF
        cipher = scheme.transform(scene_plain, adler)
        # Standard protected XP3 with NO hnfn records (hnfn_names=()).
        data_xp3 = build_hnfn_xp3([("scn/chap01.txt.scn", (), cipher, 0x80000000, adler)])

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            src_dir = root / "game"
            src_dir.mkdir()
            (src_dir / "game.exe").write_bytes(exe_bytes)
            (src_dir / "data.xp3").write_bytes(data_xp3)

            def open_scheme(exe_path):
                pe, _ = xp3_cx.find_embedded_pe(
                    Path(exe_path).read_bytes(),
                    expected_sha256=plugin_sha,
                    offset=plugin_offset,
                )
                return xp3_cx.scheme_from_cxdec_tpm_pe(pe)

            def run_probe(adapter):
                probe_dir = root / f"probe_{adapter.require_hnfn}"
                probe_dir.mkdir(exist_ok=True)
                probe_files = []
                for name in ("game.exe", "data.xp3"):
                    raw = (src_dir / name).read_bytes()
                    (probe_dir / name).write_bytes(raw[:65536])
                    probe_files.append(dict(path=name, length=len(raw), headerBytes=min(65536, len(raw))))
                ranges = []
                for step in range(4):
                    resp = adapter.probe(
                        dict(
                            protocolVersion=1,
                            operation="probe",
                            sourceDirectory=str(probe_dir),
                            probeFiles=probe_files,
                            probeRanges=ranges,
                            probeReadLimits=dict(maxTotalRanges=64, maxSingleReadBytes=1 << 20, maxTotalReadBytes=8 << 20),
                        )
                    )
                    if "probe" in resp:
                        return resp["probe"]
                    for idx_r, rr in enumerate(resp["probeReads"]):
                        blob = (src_dir / rr["path"]).read_bytes()[rr["offset"] : rr["offset"] + rr["length"]]
                        rf = probe_dir / f"r_{step}_{idx_r}.bin"
                        rf.write_bytes(blob)
                        ranges.append(dict(path=rr["path"], offset=rr["offset"], length=len(blob), dataPath=str(rf)))
                self.fail("probe did not finish")

            # Default require_hnfn=True rejects non-hnfn archive.
            strict = xp3_hnfn_scn.HnfnScnAdapter(
                engine_id="kirikiri-cx-scn-strict",
                adapter_id="engine.kirikiri-cx-scn-strict",
                adapter_version="1",
                description="strict hnfn",
                plugin_offset=plugin_offset,
                plugin_packed_bytes=len(packed_dll),
                plugin_sha256=plugin_sha,
                open_scheme=open_scheme,
            )
            self.assertIsNone(run_probe(strict))

            # Opt-in require_hnfn=False + update_checksum=True probes, extracts, builds, and validates.
            adapter = xp3_hnfn_scn.HnfnScnAdapter(
                engine_id="kirikiri-cx-scn-plain",
                adapter_id="engine.kirikiri-cx-scn-plain",
                adapter_version="1",
                description="non-hnfn filtered xp3 scn",
                plugin_offset=plugin_offset,
                plugin_packed_bytes=len(packed_dll),
                plugin_sha256=plugin_sha,
                open_scheme=open_scheme,
                require_hnfn=False,
                update_checksum=True,
            )
            probe = run_probe(adapter)
            self.assertIsNotNone(probe)
            self.assertEqual(probe["requiredFiles"], ["data.xp3", "game.exe"])

            units = adapter.extract(
                dict(
                    protocolVersion=1,
                    operation="extract",
                    sourceDirectory=str(src_dir),
                    resourceFiles=probe["requiredFiles"],
                    buildHints=probe["buildHints"],
                )
            )["extraction"]["units"]
            self.assertGreaterEqual(len(units), 1)
            line_unit = next(u for u in units if u["sourceText"] == "標準保護テスト")

            out_trans = root / "out_trans"
            trans = {line_unit["id"]: "标准保护测试"}
            built = adapter.build(
                dict(
                    protocolVersion=1,
                    operation="build",
                    sourceDirectory=str(src_dir),
                    outputDirectory=str(out_trans),
                    resourceFiles=probe["requiredFiles"],
                    buildHints=probe["buildHints"],
                    translations=trans,
                )
            )
            self.assertEqual(built["build"]["files"], ["data.xp3", "game.exe"])
            # With update_checksum=True, rebuilt member passes strict Adler-32 verification!
            with (out_trans / "data.xp3").open("rb") as f:
                rebuilt_idx = xp3_hnfn.read_index(f, retain_records=False)
                self.assertEqual(rebuilt_idx.hnfn_count, 0)
                m = rebuilt_idx.members[0]
                self.assertNotEqual(m.adler32, adler)
                plain_rebuilt = xp3_hnfn.read_member(f, m, scheme, verify_adler=True)
                self.assertTrue(plain_rebuilt.startswith(b"PSB\0"))

            val = adapter.validate(
                dict(
                    protocolVersion=1,
                    operation="validate",
                    sourceDirectory=str(src_dir),
                    outputDirectory=str(out_trans),
                    resourceFiles=probe["requiredFiles"],
                    outputFiles=built["build"]["files"],
                    buildHints=probe["buildHints"],
                    translations=trans,
                )
            )
            self.assertTrue(val["validation"]["passed"], val)


if __name__ == "__main__":
    unittest.main()
