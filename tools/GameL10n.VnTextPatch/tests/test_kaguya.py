"""KaGuYa MESSAGE v4.0 shared-name regression tests."""
import argparse
import hashlib
import json
from pathlib import Path
import struct
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[3]
EXECUTABLE = None
RESOURCE = 'MESSAGE.dat'


def table(values):
    encoded = [value.encode('cp932') for value in values]
    return struct.pack('<i', len(encoded)) + b''.join(
        struct.pack('<h', len(value)) + value for value in encoded)


def message(value):
    text = value.encode('cp932')
    voice = 'voice1'.encode('utf-16-le') + b'\0\0'
    data = struct.pack('<i', len(text)) + text + b'\x01' + voice
    return struct.pack('<i', len(data)) + data


def group(name_index, *messages):
    return struct.pack('<iB', name_index, len(messages)) + b''.join(
        struct.pack('<i', index) for index in messages)


def fixture():
    texts = ['一行目', '二行目', '三行目', '四行目', '五行目', '六行目']
    return (b'[SCR-MESSAGE]ver4.0\0\0' + table(['太郎']) + table(['選択肢']) +
            struct.pack('<i', len(texts)) + b''.join(map(message, texts)) +
            struct.pack('<i', 4) + group(0, 0, 1) + group(0, 2, 3) +
            group(0, 4) + group(-1, 5))


class KaguyaTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix='kaguya-', dir=ROOT / 'target' / 'tmp')
        self.addCleanup(temp.cleanup)
        self.source = Path(temp.name) / 'source'
        self.source.mkdir()
        self.output = Path(temp.name) / 'out'
        (self.source / RESOURCE).write_bytes(fixture())

    def invoke(self, operation, source, success=True, **options):
        request = dict(protocolVersion=1, format='Kaguya', operation=operation,
                       resourceFiles=[RESOURCE], sourceDirectory=str(source), **options)
        result = subprocess.run([str(EXECUTABLE)], input=json.dumps(request),
                                encoding='utf8', capture_output=True, timeout=30)
        response = json.loads(result.stdout)
        self.assertEqual(response['success'], success, response)
        return response

    def extract(self, source):
        return self.invoke('extract', source)['extraction']['units']

    def test_shared_names_keep_original_ids_and_independent_groups(self):
        units = self.extract(self.source)
        self.assertEqual(units, self.extract(self.source))
        self.assertEqual([u['locator'] for u in units], [f'string:{i}' for i in range(12)])
        for i, unit in enumerate(units):
            expected_id = 'vntp:' + hashlib.sha256(f'Kaguya\nmessage.dat\n{i}'.encode()).hexdigest()
            self.assertEqual(unit['id'], expected_id)
        self.assertEqual([u.get('sharedTextGroup') for u in units],
                         ['name:0', None, 'name:0', None, 'name:1', None, 'name:1',
                          None, None, None, None, None])

    def test_partial_shared_name_updates_only_its_group(self):
        units = self.extract(self.source)
        self.invoke('build', self.source, outputDirectory=str(self.output),
                    translations={units[0]['id']: '次郎', units[3]['id']: '変更後'})
        after = self.extract(self.output)
        expected = [dict(unit) for unit in units]
        expected[0]['sourceText'] = expected[2]['sourceText'] = '次郎'
        expected[3]['sourceText'] = '変更後'
        self.assertEqual(after, expected)
        validation = self.invoke('validate', self.source, outputDirectory=str(self.output))
        self.assertTrue(validation['validation']['passed'], validation)

    def test_full_translations_accept_consistent_shared_values(self):
        units = self.extract(self.source)
        expected = {u['id']: u['sourceText'] for u in units}
        for index in (4, 6):
            expected[units[index]['id']] = '花子'
        self.invoke('build', self.source, outputDirectory=str(self.output), translations=expected)
        self.assertEqual({u['id']: u['sourceText'] for u in self.extract(self.output)}, expected)

    def test_conflicting_shared_names_are_rejected(self):
        units = self.extract(self.source)
        response = self.invoke('build', self.source, success=False, outputDirectory=str(self.output),
                               translations={units[0]['id']: '次郎', units[2]['id']: '花子'})
        self.assertIn('共享姓名译文不一致', response['error'])
        self.assertEqual(response['diagnostic']['resourcePath'], RESOURCE)

    def test_unchanged_build_preserves_bytes(self):
        units = self.extract(self.source)
        self.invoke('build', self.source, outputDirectory=str(self.output),
                    translations={u['id']: u['sourceText'] for u in units})
        self.assertEqual((self.output / RESOURCE).read_bytes(), fixture())


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--executable', required=True, type=Path)
    args, remaining = parser.parse_known_args()
    EXECUTABLE = args.executable.resolve()
    unittest.main(argv=[__file__, *remaining])
