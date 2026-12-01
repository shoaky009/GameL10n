"""Majiro text encoding protocol tests. Pass --executable with the native parser."""
import argparse
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from test_majiro import mjo, op, string_op


EXECUTABLE = None


class MajiroEncodingTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.source = self.root / 'source'
        self.source.mkdir()
        self.file = self.source / 'scene.mjo'
        self.file.write_bytes(mjo(string_op(0x840, '元の文章') + op(0x841) + op(0x844) + op(0x82b)))

    def invoke(self, operation, source=None, success=True, **fields):
        request = dict(protocolVersion=1, format='Majiro', operation=operation,
                       sourceDirectory=str(source or self.source), resourceFiles=[self.file.name], **fields)
        process = subprocess.run([EXECUTABLE], input=json.dumps(request), capture_output=True,
                                 encoding='utf-8', timeout=30)
        result = json.loads(process.stdout)
        self.assertEqual(result['success'], success, result)
        self.assertEqual(process.returncode, 0 if success else 1, process.stderr)
        return result

    def test_cp932_roundtrip_and_explicit_tunnel_use_the_same_text_id(self):
        original = self.file.read_bytes()
        units = self.invoke('extract')['extraction']['units']
        unit, = units
        self.assertEqual(unit['sourceText'], '元の文章')
        native = self.root / 'native'
        self.invoke('build', outputDirectory=str(native), translations={unit['id']: unit['sourceText']})
        self.assertEqual((native / self.file.name).read_bytes(), original)

        # A supplied mapping owns the slot order even when the text uses the second slot first.
        options = dict(source='cp932', output='sjis-tunnel', mapping='汉这')
        translation = {unit['id']: '这日本汉'}
        output = self.root / 'tunneled'
        self.invoke('build', outputDirectory=str(output), translations=translation, majiroEncoding=options)
        payload = (output / self.file.name).read_bytes()
        self.assertIn(b'\x81\x02' + '日本'.encode('cp932') + b'\x81\x01\0', payload)
        actual = self.invoke('extract', source=output, majiroEncoding=dict(source='sjis-tunnel', mapping='汉这'))
        self.assertEqual(actual['extraction']['units'], [dict(unit, sourceText=translation[unit['id']])])
        check = self.invoke('validate', outputDirectory=str(output), majiroEncoding=options)['validation']
        self.assertTrue(check['passed'], check)
        self.assertEqual(self.file.read_bytes(), original)

    def test_cp932_and_incomplete_tunnel_reject_unrepresentable_text(self):
        unit, = self.invoke('extract')['extraction']['units']
        for fields in ({}, {'majiroEncoding': dict(output='sjis-tunnel', mapping='汉')}):
            with self.subTest(fields=fields):
                self.invoke('build', success=False, outputDirectory=str(self.root / 'out'),
                            translations={unit['id']: '这'}, **fields)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--executable', type=Path, required=True)
    arguments, remaining = parser.parse_known_args()
    EXECUTABLE = arguments.executable.resolve()
    unittest.main(argv=[__file__, *remaining])
