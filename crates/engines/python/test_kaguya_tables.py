"""KaGuYa record identity, table indexes and confirmed companion references."""
from pathlib import Path
import struct
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / 'adapters/components'))

import kaguya_tblstr as aligned
import kaguya_uf01 as uf01
import kaguya_wfl1 as wfl1


def cp932(text):
    return text.encode('cp932')


def masked(text):
    return bytes(value ^ 255 for value in cp932(text))


def aligned_table(rows):
    data = bytearray(4)
    offsets = []
    for kind, text in rows:
        if kind == 0:
            offsets.append(len(data))
        payload = masked(text) + b'\0'
        payload += b'\xa5' * ((-len(payload)) % 4)
        data += struct.pack('<II', kind, len(payload)) + payload
    struct.pack_into('<I', data, 0, len(data))
    index = struct.pack('<I', len(offsets) + 1) + b''.join(struct.pack('<I', p) for p in offsets)
    return bytes(data), index


def uf01_table(rows):
    data = bytearray(b'UF01' + bytes(4))
    offsets = []
    for kind, text in rows:
        offsets.append(len(data))
        payload = masked(text)
        data += struct.pack('<II', kind, len(payload)) + payload
    struct.pack_into('<I', data, 4, len(data))
    data.extend(b''.join(struct.pack('<I', p) for p in offsets))
    return bytes(data)


def script_archive(rows):
    data, index = bytearray(b'WFL1'), bytearray()
    for name, payload in rows:
        header = struct.pack('<I', len(name)) + name + b'\0\0' + struct.pack('<I', len(payload))
        data += header + payload
        index += header
    return bytes(data), bytes(index)


class KaguyaTablesTest(unittest.TestCase):
    def test_aligned_rebuild_keeps_legacy_ids_and_relocates_every_record(self):
        arc, ari = aligned_table([(0, 'ABCDE'), (2, 'B'), (3, 'C'), (0, 'D')])
        records = aligned.read_table(arc, ari)
        self.assertEqual(aligned.rebuild('table', records, {}, cp932), (arc, ari))
        self.assertEqual(aligned.unit_id('table', records[0]), 'table#group:0/field:0/type:0')
        original_ids = [unit['id'] for unit in aligned.units('table', records, id_style='record')]
        self.assertEqual(original_ids, [f'table:record:{i}' for i in range(4)])
        built, index, offsets = aligned.rebuild_with_offsets(
            'table', records, {original_ids[0]: 'A very long dialogue'}, cp932, id_style='record')
        after = aligned.read_table(built, index)
        self.assertEqual(after[0].text, 'A very long dialogue')
        self.assertEqual([r.raw for r in after[1:]], [r.raw for r in records[1:]])
        self.assertEqual([unit['id'] for unit in aligned.units('table', after, id_style='record')], original_ids)
        self.assertEqual(offsets, {old.offset: new.offset for old, new in zip(records, after)})
        self.assertGreater(after[1].offset, records[1].offset)
        self.assertEqual(struct.unpack_from('<I', index, 8)[0], after[3].offset)
        with self.assertRaisesRegex(ValueError, 'addresses'):
            aligned.read_table(built, ari)

    def test_fixed_capacity_and_custom_slot_codec(self):
        arc, ari = aligned_table([(0, 'ABCDE'), (2, 'Name')])
        records = aligned.read_table(arc, ari)
        built, index, offsets = aligned.rebuild_with_offsets(
            'table', records, {aligned.unit_id('table', records[0]): 'A'}, cp932,
            preserve_slot_length=True)
        self.assertEqual(index, ari)
        self.assertEqual(offsets, {r.offset: r.offset for r in records})
        self.assertEqual(aligned.read_table(built, index, allow_extended_slots=True)[0].text, 'A')
        with self.assertRaisesRegex(ValueError, 'alignment padding'):
            aligned.read_table(built, index)

        def encode_slot(text, record):
            payload = bytes(value ^ 255 for value in text.encode('utf-8')) + b'\0TAG'
            return payload + bytes((-len(payload)) % 4)

        def decode_slot(record):
            text, tail = record.payload.split(b'\0', 1)
            return bytes(value ^ 255 for value in text).decode('utf-8' if tail.startswith(b'TAG') else 'cp932')

        translated = '中文测试'
        changed, index = aligned.rebuild('table', records, {aligned.unit_id('table', records[0]): translated},
                                         cp932, encode_slot=encode_slot)
        parsed = aligned.read_table(changed, index, allow_extended_slots=True, decode_slot=decode_slot)
        self.assertEqual(parsed[0].text, translated)
        self.assertEqual(parsed[1].raw, records[1].raw)
        with self.assertRaises(ValueError):
            aligned.rebuild('table', records, {aligned.unit_id('table', records[0]): translated}, cp932,
                            encode_slot=lambda text, record: b'ABCD')

    def test_uf01_rebuild_preserves_record_order_and_embedded_index(self):
        arc = uf01_table([(0, 'A'), (2, 'B'), (3, 'C')])
        records = uf01.read_table(arc)
        self.assertEqual(uf01.rebuild('table', records, {}, cp932), arc)
        original_ids = [unit['id'] for unit in uf01.units('table', records)]
        self.assertEqual(original_ids, ['table:record:0', 'table:record:1', 'table:record:2'])
        built, offsets = uf01.rebuild_with_offsets('table', records, {'table:record:1': '中文测试'},
                                                   lambda text: text.encode('utf-8'))
        after = uf01.read_table(built, decode=lambda raw: raw.decode('utf-8'))
        self.assertEqual(after[1].text, '中文测试')
        self.assertEqual(after[0].raw, records[0].raw)
        self.assertEqual(after[2].raw, records[2].raw)
        self.assertEqual(offsets, {old.offset: new.offset for old, new in zip(records, after)})
        self.assertGreater(after[2].offset, records[2].offset)
        corrupt = bytearray(built)
        struct.pack_into('<I', corrupt, len(corrupt) - 4, after[2].offset + 1)
        with self.assertRaisesRegex(ValueError, 'record starts'):
            uf01.read_table(corrupt)

    def test_verify_driver_reports_parser_results_and_encoding_boundary(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            arc, ari = aligned_table([(0, 'A'), (2, 'B'), (3, 'C')])
            (root / 'table.arc').write_bytes(arc)
            (root / 'table.ari').write_bytes(ari)
            (root / 'uf01.arc').write_bytes(uf01_table([(0, 'A'), (2, 'B'), (3, 'C')]))
            for module, arguments in ((aligned, dict(input=str(root / 'table.arc'), index=str(root / 'table.ari'))),
                                      (uf01, dict(input=str(root / 'uf01.arc')))):
                with self.subTest(module=module.__name__):
                    result = module.main(dict(operation='verify', **arguments))
                    self.assertTrue(result['success'])
                    self.assertEqual(result['fieldCount'], 3)
                    self.assertEqual(result['parseStatus'], 'passed')
                    self.assertEqual(result['roundtripStatus'], 'passed')
                    self.assertEqual(result['translationStatus'], 'inconclusive')
                    self.assertEqual(result['representableEditStatus'], 'passed')
                    self.assertFalse(result['cp932Chinese']['canEncode'])
                    self.assertEqual(result['samples'], [])
                    result = module.main(dict(operation='verify', checkRoundtrip=False,
                                              checkTranslation=False, **arguments))
                    self.assertTrue(result['success'])
                    self.assertEqual(result['roundtripStatus'], 'not-checked')
                    self.assertEqual(result['translationStatus'], 'not-checked')

    def test_wfl1_relocates_only_confirmed_member_fields(self):
        arc, ari = aligned_table([(0, 'A'), (2, 'B'), (3, 'C')])
        records = aligned.read_table(arc, ari)
        name = b'\x13\x0c\x00\x0c' + struct.pack('<II', records[1].offset, 0)
        choice = b'\x0a\x08\x01\x00' + struct.pack('<I', records[2].offset)
        sentinel = b'\x13\x0c\x00\x0c' + struct.pack('<II', 0xffffffff, 0)
        script, index = script_archive([(choice, name + sentinel), (b'next', choice)])
        members = wfl1.read_members(script, index)
        candidates = wfl1.reference_candidates(script, index, records)
        self.assertEqual(candidates, [wfl1.Reference(members[0].offset + 4, records[1].offset, 2),
                                      wfl1.Reference(members[1].offset + 4, records[2].offset, 3)])
        built, new_index, offsets = aligned.rebuild_with_offsets(
            'table', records, {aligned.unit_id('table', records[0]): 'A very long dialogue'}, cp932)
        self.assertEqual(wfl1.relocate_references(script, index, [], offsets), script)
        updated = wfl1.relocate_references(script, index, candidates, offsets)
        self.assertEqual(wfl1.read_members(updated, index), members)
        after = aligned.read_table(built, new_index)
        self.assertEqual([r.target for r in wfl1.reference_candidates(updated, index, after)],
                         [after[1].offset, after[2].offset])
        with self.assertRaisesRegex(ValueError, 'Overlapping or duplicate'):
            wfl1.relocate_references(script, index, [candidates[0], candidates[0]], offsets)
        with self.assertRaisesRegex(ValueError, 'no longer matches'):
            wfl1.relocate_references(script, index, [wfl1.Reference(8, records[2].offset, 3)], offsets)
        with self.assertRaisesRegex(ValueError, 'no valid relocated target'):
            wfl1.relocate_references(script, index, candidates, {})
        with self.assertRaisesRegex(ValueError, 'headers or lengths'):
            wfl1.read_members(script[:-1], index)


if __name__ == '__main__':
    unittest.main()
