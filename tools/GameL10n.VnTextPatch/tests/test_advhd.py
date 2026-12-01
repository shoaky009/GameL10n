"""AdvHD WS2 text and address round trips through the native worker."""
import argparse
import json
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest


def scene(name, dialogue, choice):
    # WS2 v1 uses absolute script offsets for ordinary and nested choice jumps.
    name_instruction = b'\x15' + name + b'\0'
    dialogue_header = b'\x14' + struct.pack('<I', 3) + b'voice.ogg\0'
    first = name_instruction + dialogue_header + dialogue + b'\0'
    target = 5 + len(first)
    jump = b'\x02' + struct.pack('<I', target)
    unchanged = dialogue_header + '元の\\n文章%K'.encode('cp932') + b'\0'
    choice_screen = b'\x0f\x01' + struct.pack('<H', 0) + choice + b'\0\0\0\0' + jump
    return jump + first + unchanged + choice_screen + b'\0' * 8


class AdvHdTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.source = self.root / 'source'
        self.source.mkdir()
        self.file = self.source / 'scene.ws2'
        self.dialogue = '最初の\\n文章%K%P'.encode('cp932')
        self.choice = '選択'.encode('cp932')
        self.file.write_bytes(scene(b'%LC' + '名前'.encode('cp932'), self.dialogue, self.choice))

    def invoke(self, operation, source=None, success=True, **fields):
        request = dict(protocolVersion=1, format='AdvHd', operation=operation,
                       sourceDirectory=str(source or self.source), resourceFiles=[self.file.name], **fields)
        process = subprocess.run([EXECUTABLE], input=json.dumps(request), capture_output=True,
                                 encoding='utf-8', timeout=30)
        result = json.loads(process.stdout)
        self.assertEqual(result['success'], success, result)
        self.assertEqual(process.returncode, 0 if success else 1, process.stderr)
        return result

    def test_tunneled_edits_keep_tags_newlines_opaque_bytes_and_jump_targets(self):
        options = dict(source='cp932', output='sjis-tunnel', mapping='汉这')
        for prefix in (b'%LC', b'%LF', b'%LR'):
            with self.subTest(prefix=prefix):
                self.file.write_bytes(scene(prefix + '名前'.encode('cp932'), self.dialogue, self.choice))
                units = self.invoke('extract')['extraction']['units']
                self.assertEqual([u['sourceText'] for u in units],
                                 ['名前', '最初の\r\n文章', '元の\r\n文章', '選択'])
                translations = {units[0]['id']: '汉', units[1]['id']: '这\r\n汉', units[3]['id']: '这汉'}
                output = self.root / 'patched'
                self.invoke('build', translations=translations, outputDirectory=str(output), advHdEncoding=options)
                expected = scene(prefix + b'\x81\x01', b'\x81\x02\\n\x81\x01%K%P', b'\x81\x02\x81\x01')
                self.assertEqual((output / self.file.name).read_bytes(), expected)
                result = self.invoke('extract', source=output, advHdEncoding=dict(source='sjis-tunnel', mapping='汉这'))
                self.assertEqual(result['extraction']['units'],
                                 [dict(u, sourceText=translations.get(u['id'], u['sourceText'])) for u in units])

    def test_default_cp932_edits_preserve_other_fields_and_require_representable_text(self):
        units = self.invoke('extract')['extraction']['units']
        output = self.root / 'patched'
        self.invoke('build', translations={units[0]['id']: '人物'}, outputDirectory=str(output))
        self.assertEqual((output / self.file.name).read_bytes(),
                         scene(b'%LC' + '人物'.encode('cp932'), self.dialogue, self.choice))
        for fields in ({}, {'advHdEncoding': dict(output='sjis-tunnel', mapping='汉')}):
            with self.subTest(fields=fields):
                self.invoke('build', success=False, translations={units[0]['id']: '这'},
                            outputDirectory=str(output), **fields)

    def test_tunneled_source_requires_its_mapping_and_cp932_output_requires_all_slots_replaced(self):
        self.file.write_bytes(scene(b'%LC\x81\x01', b'\x81\x02%K', self.choice))
        options = dict(source='sjis-tunnel', output='cp932', mapping='汉这')
        units = self.invoke('extract', advHdEncoding=options)['extraction']['units']
        self.assertEqual([u['sourceText'] for u in units[:2]], ['汉', '这'])
        self.invoke('extract', success=False, advHdEncoding=dict(source='sjis-tunnel', mapping='汉'))

        output = self.root / 'cp932'
        changes = {units[0]['id']: '名前'}
        self.invoke('build', success=False, translations=changes, outputDirectory=str(output), advHdEncoding=options)
        output.mkdir(exist_ok=True)
        (output / self.file.name).write_bytes(scene(b'%LC' + '名前'.encode('cp932'), b'\x81\x02%K', self.choice))
        self.assertFalse(self.invoke('validate', outputDirectory=str(output), advHdEncoding=options)['validation']['passed'])
        changes[units[1]['id']] = '本文'
        self.invoke('build', translations=changes, outputDirectory=str(output), advHdEncoding=options)
        self.assertEqual((output / self.file.name).read_bytes(),
                         scene(b'%LC' + '名前'.encode('cp932'), '本文%K'.encode('cp932'), self.choice))
        self.assertTrue(self.invoke('validate', outputDirectory=str(output), advHdEncoding=options)['validation']['passed'])


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--executable', type=Path, required=True)
    arguments, remaining = parser.parse_known_args()
    EXECUTABLE = arguments.executable.resolve()
    unittest.main(argv=[__file__, *remaining])
