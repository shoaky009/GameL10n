"""XP3 component name layouts, index metadata and checked member reads."""
import io
from pathlib import Path
import struct
import sys
import unittest
import zlib


ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / 'adapters/components/kirikiri'))
import xp3_adler
import xp3_member_index


def chunk(tag, body):
    return tag + struct.pack('<Q', len(body)) + body


def archive_bytes(members, *, trailer=b'', info_size=None, checksum=None):
    data = bytearray(b'XP3\r\n \n\x1a\x8bg\x01' + bytes(8))
    entries = []
    for name, content in members:
        stored = zlib.compress(content)
        segment = struct.pack('<IQQQ', 1, len(data), len(content), len(stored))
        data.extend(stored)
        encoded = name.encode('utf-16le')
        info = struct.pack('<IQQH', 0, len(content) if info_size is None else info_size,
                           len(stored), len(encoded) // 2) + encoded + trailer
        body = chunk(b'info', info) + chunk(b'segm', segment)
        body += chunk(b'adlr', struct.pack('<I', zlib.adler32(content) & 0xffffffff
                                          if checksum is None else checksum))
        body += chunk(b'extr', b'preserved member metadata')
        entries.append(chunk(b'File', body))
    index = b''.join(entries) + chunk(b'extr', b'preserved archive metadata')
    packed = zlib.compress(index)
    struct.pack_into('<Q', data, 11, len(data))
    data.extend(b'\1' + struct.pack('<QQ', len(packed), len(index)) + packed)
    return bytes(data)


def index_archive(index):
    return xp3_adler.MAGIC + struct.pack('<Q', 19) + b'\0' + struct.pack('<Q', len(index)) + index


class Xp3Test(unittest.TestCase):
    def test_inspect_index_summarizes_auxiliary_records_and_terminated_names(self):
        data = archive_bytes([('scene.ks', b'Hello'), ('font.otf', b'font')], trailer=b'\0\0')
        report = xp3_member_index.inspect_index(io.BytesIO(data))
        self.assertEqual(report['layout'], 'auxiliary')
        self.assertEqual(report['entries'], 2)
        self.assertEqual(report['topLevelRecords'], 3)
        self.assertEqual(report['fileRecords'], 8)
        self.assertEqual({item['tag']: item['count'] for item in report['topLevelTags']},
                         {'File': 2, 'extr': 1})
        self.assertEqual({item['tag']: item['count'] for item in report['fileTags']},
                         {'info': 2, 'segm': 2, 'adlr': 2, 'extr': 2})
        self.assertEqual(report['nameStatus']['valid'], 2)
        self.assertEqual(report['infoFlags'], [dict(flags=0, count=2)])
        self.assertEqual(report['nameTailBytes'], [dict(bytes=2, count=2)])
        self.assertEqual(report['issues'], [])

    def test_inspect_index_distinguishes_standard_and_unrecognized_layouts(self):
        info = struct.pack('<IQQH', 0, 0, 0, 1) + 'a'.encode('utf-16le')
        body = chunk(b'info', info) + chunk(b'segm', bytes(28)) + chunk(b'adlr', bytes(4))
        report = xp3_member_index.inspect_index(io.BytesIO(index_archive(chunk(b'File', body))))
        self.assertEqual(report['layout'], 'standard')
        self.assertEqual(report['nameTailBytes'], [dict(bytes=0, count=1)])
        bad_name = chunk(b'info', info + b'x') + chunk(b'segm', bytes(28)) + chunk(b'adlr', bytes(4))
        records = chunk(b'File', bad_name) + chunk(b'File', body + chunk(b'info', info))
        report = xp3_member_index.inspect_index(io.BytesIO(index_archive(records)))
        self.assertEqual(report['layout'], 'unrecognized')
        self.assertEqual(report['nameStatus']['unsupportedTail'], 1)
        self.assertEqual(report['nameStatus']['duplicateInfo'], 1)
        self.assertEqual(len(report['issues']), 2)

    def test_inspect_index_bounds_report_cardinality_and_preserves_opaque_records(self):
        records = b''.join(chunk(b'File', b'') for _ in range(12))
        records += b''.join(chunk(struct.pack('<I', number), b'data') for number in range(30))
        report = xp3_member_index.inspect_index(io.BytesIO(index_archive(records)))
        self.assertEqual(report['topLevelRecords'], 42)
        self.assertEqual(report['nameStatus']['missingInfo'], 12)
        self.assertEqual(len(report['issues']), 8)
        self.assertEqual(len(report['topLevelTags']), 16)
        self.assertEqual(report['overflow']['topLevelTags'], 15)
        opaque = chunk(b'aux!', b'abc') + chunk(b'File', b'defg')
        self.assertEqual(list(xp3_member_index.iter_records(opaque)),
                         [(0, b'aux!', b'abc'), (15, b'File', b'defg')])
        with self.assertRaises(ValueError):
            list(xp3_member_index.iter_records(opaque[:-1]))

    def test_complete_name_index_finds_font_assets_without_decoding_script_or_media(self):
        data = archive_bytes([("scene/intro.scn", b"text"), ("ui/Body.OTF", b"font"),
                              ("scripts/fontList.tjs", b"config")], info_size=123)
        report = xp3_member_index.list_members(io.BytesIO(data), ["*.otf", "*font*.tjs"])
        self.assertEqual(report["entries"], 3)
        self.assertEqual(report["names"], ["ui/Body.OTF", "scripts/fontList.tjs"])
        self.assertFalse(report["truncated"])
        with self.assertRaisesRegex(ValueError, "member/segment lengths disagree"):
            xp3_adler.read_index(io.BytesIO(data))

    def test_name_query_reports_when_matches_exceed_the_preview(self):
        data = archive_bytes([(f"{i}.tft", b"x") for i in range(70)])
        report = xp3_member_index.list_members(io.BytesIO(data), ["*.tft"])
        self.assertTrue(report["truncated"])
        self.assertEqual(report["matched"], 70)
        self.assertEqual(len(report["names"]), 64)

    def test_names_accept_an_optional_utf16_terminator(self):
        for trailer in (b'', b'\0\0'):
            with self.subTest(trailer=trailer):
                stream = io.BytesIO(archive_bytes([('scene.ks', b'Hello\n')], trailer=trailer))
                index = xp3_adler.read_index(stream)
                self.assertEqual([entry.name for entry in index.entries], ['scene.ks'])

    def test_names_reject_unknown_trailers_and_embedded_nuls(self):
        for name, trailer in [('scene.ks', b'\0'), ('scene.ks', b'xx'),
                              ('scene.ks', bytes(4)), ('scene\0.ks', b'\0\0')]:
            with self.subTest(name=name, trailer=trailer):
                data = archive_bytes([(name, b'Hello\n')], trailer=trailer)
                with self.assertRaises(ValueError):
                    xp3_adler.read_index(io.BytesIO(data))

    def test_member_length_mismatches_remain_rejected_with_a_terminated_name(self):
        data = archive_bytes([('scene.ks', b'Hello\n')], trailer=b'\0\0', info_size=910)
        with self.assertRaisesRegex(ValueError, 'member/segment lengths disagree'):
            xp3_adler.read_index(io.BytesIO(data))

    def test_index_reports_unknown_metadata_for_preservation(self):
        stream = io.BytesIO(archive_bytes([('scene.ks', b'Hello\n')], trailer=b'\0\0'))
        index = xp3_adler.read_index(stream)
        self.assertEqual(index.unknown_chunk_count, 2)
        self.assertEqual(xp3_adler.read_member(stream, index.entries[0]), b'Hello\n')

    def test_member_requires_a_matching_checksum_even_when_declared_zero(self):
        stream = io.BytesIO(archive_bytes([('scene.ks', b'Hello\n')], checksum=0))
        index = xp3_adler.read_index(stream)
        with self.assertRaisesRegex(ValueError, 'Adler32 mismatch'):
            xp3_adler.read_member(stream, index.entries[0])


if __name__ == '__main__':
    unittest.main()
