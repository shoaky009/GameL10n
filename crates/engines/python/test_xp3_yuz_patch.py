import json
from pathlib import Path
import struct
import sys
import tempfile
import unittest
from unittest.mock import patch
import zlib

ROOT = Path(__file__).resolve().parents[3]
REFERENCES = ROOT / 'third_party/engine-tools'
REVISION = json.loads((REFERENCES / 'current.json').read_bytes())['revision']
sys.path[:0] = [str(ROOT), str(ROOT / 'crates/engines/tests/fixtures'),
                str(REFERENCES / 'references' / REVISION / 'library.zip')]
from adapters.components import xp3_yuz_patch as adapter
from kirikiri_scn_fixture import psb


def chunk(tag, body):
    return tag + struct.pack('<Q', len(body)) + body


def archive(members):
    data = bytearray(adapter.xp3.MAGIC + bytes(8))
    names, records = bytearray(), bytearray()
    for name, content in members:
        encoded = name.encode('utf-16le')
        checksum = zlib.adler32(content)
        names += chunk(b'hnfn', struct.pack('<IH', checksum, len(encoded) // 2) + encoded + bytes(2))
        info = struct.pack('<IQQH', 0, len(content), len(content), len(encoded) // 2) + encoded
        segm = struct.pack('<IQQQ', 0, len(data), len(content), len(content))
        records += chunk(b'File', chunk(b'info', info) + chunk(b'segm', segm)
                         + chunk(b'adlr', struct.pack('<I', checksum)) + chunk(b'time', bytes(8)))
        data += content
    packed = zlib.compress(names)
    records += chunk(b'yuz:', struct.pack('<QII', len(data), len(names), len(packed)))
    data += packed
    struct.pack_into('<Q', data, 11, len(data))
    return data + b'\0' + struct.pack('<Q', len(records)) + records


def unit(volume, member, field):
    path, text, kind, _ = field
    return dict(id=volume + '/' + member + '/' + path, resourcePath=volume, locator=member + ':' + path,
                sourceText=text, kind=kind, context=member)


class ScenePatchTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        root = Path(temporary.name)
        self.source, self.output = root / 'source', root / 'out'
        self.source.mkdir()
        self.output.mkdir()
        self.volumes = ['base.xp3', 'update.xp3']
        self.locations = root / 'locations.json'
        self.build = dict(operation='build', sourceDirectory=str(self.source), outputDirectory=str(self.output),
                          resourceFiles=self.volumes, patchLocationsFile=str(self.locations))
        self.validate = dict(self.build, operation='validate', buildMode='replace', outputFiles=self.volumes)
        cipher = self.enterContext(patch.object(adapter, 'Cipher'))
        cipher.return_value.names_payload.side_effect = bytes
        raw = psb(dict(scenes=[dict(title='Original', texts=[]), dict(title='Keep', texts=[])]))
        (self.source / 'base.xp3').write_bytes(archive([('same.scn', raw)]))
        (self.source / 'update.xp3').write_bytes(archive([('image.bin', b'image bytes'), ('same.scn', raw)]))
        self.row = unit('update.xp3', 'same.scn', adapter.SceneText(raw).fields[0])
        self.translations = {self.row['id']: 'Translated'}
        self.locations.write_text(json.dumps([self.row]), encoding='utf-8')

    def run_operation(self, request):
        return adapter.patch_scene_volumes(request, self.volumes, self.translations, unit)

    def test_selective_readback_rejects_damage_to_an_untranslated_member(self):
        self.assertTrue(self.run_operation(self.build))
        self.assertTrue(self.run_operation(self.validate))
        self.assertEqual((self.source / 'base.xp3').read_bytes(), (self.output / 'base.xp3').read_bytes())
        with (self.output / 'update.xp3').open('r+b') as out:
            out.seek(19)
            out.write(b'X')
        with self.assertRaisesRegex(ValueError, 'original XP3 bytes changed'):
            self.run_operation(self.validate)

    def test_shadowed_volume_and_stale_source_select_full_build_without_outputs(self):
        for row in (dict(self.row, resourcePath='base.xp3'), dict(self.row, sourceText='outdated')):
            with self.subTest(row=row):
                self.locations.write_text(json.dumps([row]), encoding='utf-8')
                self.assertFalse(self.run_operation(self.build))
                self.assertEqual(list(self.output.iterdir()), [])

    def test_translations_that_merge_two_name_checksums_select_full_build_and_validation(self):
        raw = psb(dict(scenes=[dict(title='Original', texts=[]), dict(title='Keep', texts=[])]))
        translated = adapter.SceneText(raw).build({'scenes/0/title': 'Translated'})
        volume = 'update.xp3'
        (self.source / volume).write_bytes(archive([('same.scn', raw), ('other.scn', translated)]))
        self.assertFalse(self.run_operation(self.build))
        self.assertEqual(list(self.output.iterdir()), [])
        (self.output / 'base.xp3').write_bytes((self.source / 'base.xp3').read_bytes())
        (self.output / volume).write_bytes(archive([('same.scn', translated), ('other.scn', translated)]))
        self.assertFalse(self.run_operation(self.validate))
