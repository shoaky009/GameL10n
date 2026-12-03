import hashlib
import json
from pathlib import Path
import struct
import sys
import tempfile
import unittest
import zlib

ROOT = Path(__file__).resolve().parents[3]
REFERENCES = ROOT / 'third_party/engine-tools'
REVISION = json.loads((REFERENCES / 'current.json').read_bytes())['revision']
sys.path[:0] = [str(ROOT), str(REFERENCES / 'references' / REVISION / 'library.zip')]
from adapters.components.xp3_sen_readback import verify_append_only_archive
from python.archives.kirikiri_senren import build, read_index, read_member
from python.archives.xp3 import _chunks


class PlainCipher:
    @staticmethod
    def transform(data, checksum):
        return data


def chunk(tag, body):
    return struct.pack('<4sQ', tag, len(body)) + body


class Archive:
    def __init__(self, path):
        self.path = path
        self.reads = []
        with path.open('rb') as stream:
            self.entries = read_index(stream)
        data = path.read_bytes()
        index, = struct.unpack_from('<Q', data, 32)
        self.records = list(_chunks(zlib.decompress(data[index+17:])))
        offset, _, packed = struct.unpack_from('<QII', self.records[0][1])
        self.names = list(_chunks(zlib.decompress(data[offset:offset+packed])))
        self.by_name = {
            entry.name: [(entry, (position, list(_chunks(self.records[position][1]))))]
            for position, entry in enumerate(self.entries, start=1)
        }

    def read(self, entry):
        self.reads.append(entry.name)
        with self.path.open('rb') as stream:
            return read_member(stream, entry, PlainCipher())


def append_member(original, path, translation, *, timestamp=None):
    data = bytearray(original.path.read_bytes())
    original_size = len(data)
    packed = zlib.compress(translation)
    data.extend(packed)
    checksum = struct.pack('<I', zlib.adler32(translation))
    old_parts = original.by_name['changed.scn'][0][1][1]
    info = dict(old_parts)[b'info']
    updates = {
        b'info': info[:4] + struct.pack('<QQ', len(translation), len(packed)) + info[20:],
        b'adlr': checksum,
        b'segm': struct.pack('<IQQQ', 1, original_size, len(translation), len(packed)),
    }
    changed = b''.join(chunk(tag, updates[tag]) for tag, _ in old_parts)
    if timestamp is not None:
        changed += chunk(b'time', timestamp)
    names = chunk(b'hnfn', checksum + original.names[0][1][4:]) + chunk(*original.names[1])
    packed_names = zlib.compress(names)
    section = struct.pack('<QII', len(data), len(names), len(packed_names)) + original.records[0][1][16:]
    data.extend(packed_names)
    index = chunk(b'sen:', section) + chunk(b'File', changed) + chunk(*original.records[2])
    struct.pack_into('<Q', data, 32, len(data))
    packed_index = zlib.compress(index)
    data.extend(struct.pack('<BQQ', 1, len(packed_index), len(index)) + packed_index)
    path.write_bytes(data)


class SenAppendOnlyReadbackTest(unittest.TestCase):
    def setUp(self):
        folder = self.enterContext(tempfile.TemporaryDirectory())
        original_path = Path(folder) / 'original.xp3'
        original_path.write_bytes(build([('changed.scn', b'original'), ('keep.scn', b'untouched')], PlainCipher()))
        self.original = Archive(original_path)
        self.output = Path(folder) / 'output.xp3'
        self.translation = b'verified translation'
        self.expected = {'changed.scn': hashlib.sha256(self.translation).hexdigest()}

    def test_reads_only_changed_members_and_preserves_original_archive_bytes(self):
        append_member(self.original, self.output, self.translation)
        after = Archive(self.output)
        verify_append_only_archive(self.original, after, self.expected)
        self.assertEqual(after.reads, ['changed.scn'])
        with self.output.open('r+b') as stream:
            offset = self.original.by_name['keep.scn'][0][0].segments[0][1]
            stream.seek(offset)
            stream.write(b'X')
        with self.assertRaisesRegex(ValueError, 'XP3 bytes changed'):
            verify_append_only_archive(self.original, Archive(self.output), self.expected)

    def test_rejects_wrong_translation_digest_and_unexpected_index_metadata(self):
        append_member(self.original, self.output, b'wrong translation')
        with self.assertRaisesRegex(ValueError, 'archive member readback mismatch'):
            verify_append_only_archive(self.original, Archive(self.output), self.expected)
        append_member(self.original, self.output, self.translation, timestamp=bytes(8))
        with self.assertRaisesRegex(ValueError, 'XP3 index records changed'):
            verify_append_only_archive(self.original, Archive(self.output), self.expected)

    def test_requires_the_pointed_v2_header_on_an_append_only_archive(self):
        append_member(self.original, self.output, self.translation)
        after = Archive(self.output)
        for path in (self.original.path, self.output):
            with path.open('r+b') as stream:
                stream.seek(23)
                stream.write(b'\0')
        with self.assertRaisesRegex(ValueError, 'XP3 v2 index pointer header'):
            verify_append_only_archive(self.original, after, self.expected)

    def test_rejects_missing_duplicate_or_truncated_sen_sections(self):
        append_member(self.original, self.output, self.translation)
        for malformed in ('missing', 'duplicate', 'truncated'):
            for change_original in (False, True):
                with self.subTest(malformed=malformed, change_original=change_original):
                    before = Archive(self.original.path)
                    after = Archive(self.output)
                    records = (before if change_original else after).records
                    tag, body = records[0]
                    if malformed == 'missing':
                        records.pop(0)
                    elif malformed == 'duplicate':
                        records.append((tag, body))
                    else:
                        records[0] = tag, body[:15]
                    with self.assertRaisesRegex(ValueError, 'sen: name section'):
                        verify_append_only_archive(before, after, self.expected)

    def test_rejects_wrong_name_length_and_missing_terminator(self):
        append_member(self.original, self.output, self.translation)
        for bad_suffix in ('length', 'terminator'):
            with self.subTest(bad_suffix=bad_suffix):
                before = Archive(self.original.path)
                after = Archive(self.output)
                for archive in (before, after):
                    tag, body = archive.names[0]
                    if bad_suffix == 'length':
                        body = body[:4] + b'\0\0' + body[6:]
                    else:
                        body = body[:-2] + b'\x01\0'
                    archive.names[0] = tag, body
                with self.assertRaisesRegex(ValueError, 'invalid XP3 name table record'):
                    verify_append_only_archive(before, after, self.expected)

    def test_rejects_duplicate_file_subrecords_in_selected_members(self):
        append_member(self.original, self.output, self.translation)
        for change_original in (False, True):
            with self.subTest(change_original=change_original):
                before = Archive(self.original.path)
                after = Archive(self.output)
                duplicated = before if change_original else after
                _, (_, parts) = duplicated.by_name['changed.scn'][0]
                parts.append(parts[0])
                with self.assertRaisesRegex(ValueError, 'duplicate XP3 File subrecord'):
                    verify_append_only_archive(before, after, self.expected)

    def test_empty_selection_requires_a_byte_identical_archive(self):
        self.output.write_bytes(self.original.path.read_bytes())
        after = Archive(self.output)
        verify_append_only_archive(self.original, after, {})
        self.assertEqual(after.reads, [])
        append_member(self.original, self.output, self.translation)
        with self.assertRaisesRegex(ValueError, 'unmodified XP3 size changed'):
            verify_append_only_archive(self.original, Archive(self.output), {})
