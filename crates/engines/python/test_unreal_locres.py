"""Versioned LocRes directories, pooled strings and legacy duplicate keys."""
from pathlib import Path
import struct
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / 'adapters/components'))
from unreal_locres import Locres


def fixture(version, text="Line {Name}"):
    def string(text):
        if not text:
            return struct.pack('<i', 0)
        return struct.pack('<i', len(text) + 1) + text.encode() + b'\0'
    tag = bytes.fromhex('0e147475674a03fc4a15909dc3377f1b')
    directory = bytearray(struct.pack('<i', 3) if version >= 2 else b'')
    directory.extend(struct.pack('<i', 1))
    if version >= 2:
        directory.extend(b'NSID')
    directory.extend(string("scene") + struct.pack('<i', 3))
    for i, key in enumerate(["Same", "Same", "Other"]):
        if version >= 2:
            directory.extend(b'KUID')
        directory.extend(string(key) + struct.pack('<I', i + 42))
        directory.extend(struct.pack('<i', 0) if version else string(text))
    if not version:
        return bytes(directory)
    pool = struct.pack('<i', 1) + string(text)
    if version >= 2:
        pool += struct.pack('<i', 3)
    return tag + bytes([version]) + struct.pack('<q', len(directory) + 25) + directory + pool


class LocresTest(unittest.TestCase):
    def test_rebuild_preserves_canonical_empty_fstrings(self):
        for version in range(4):
            with self.subTest(version=version):
                empty = fixture(version, "")
                key = ('scene', 'Same', 1)
                source = Locres(empty)
                edited = source.rebuild({key: 'X'})
                source.validate(edited, {key: 'X'})
                if version:
                    offset, = struct.unpack_from('<q', edited, 17)
                    pool = struct.pack('<ii', 2, 0)  # Two strings, starting with an empty FString.
                    refs = struct.pack('<i', 2) if version >= 2 else b''
                    last_ref = struct.pack('<i', 1) if version >= 2 else b''
                    self.assertEqual(edited[offset:], pool + refs + struct.pack('<i', 2) + b'X\0' + last_ref)
                self.assertEqual(Locres(edited).rebuild({key: ''}), empty)

    def test_partial_chinese_replacement_splits_shared_text_and_preserves_duplicate_keys(self):
        for version in range(4):
            with self.subTest(version=version):
                raw = fixture(version)
                source = Locres(raw)
                self.assertEqual(source.rebuild(source.entries), raw)
                changes = {('scene', 'Same', 1): '请进，{Name}𠀀'}
                output = source.rebuild(changes)
                source.validate(output, changes)
                changed = Locres(output)
                self.assertEqual(changed.entries['scene', 'Same', 0], 'Line {Name}')
                self.assertEqual(changed.entries['scene', 'Same', 1], changes['scene', 'Same', 1])
                self.assertEqual(changed.source_hashes['scene', 'Same', 1], 43)
                if version >= 2:
                    self.assertEqual(output.count(b'KUID'), 3)
                with self.assertRaises(ValueError):
                    source.validate(raw, changes)

    def test_rejects_unknown_version_or_out_of_range_string_references(self):
        data = bytearray(fixture(3))
        data[16] = 7
        with self.assertRaisesRegex(ValueError, 'version'):
            Locres(data)
        data = bytearray(fixture(2))
        offset, = struct.unpack_from('<q', data, 17)
        struct.pack_into('<i', data, offset - 4, 99)
        with self.assertRaisesRegex(ValueError, 'index'):
            Locres(data)
