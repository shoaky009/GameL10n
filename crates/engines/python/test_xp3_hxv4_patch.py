"""Selective edits against an authenticated two-member Hxv4 fixture."""
import json
from pathlib import Path
import struct
import sys
import tempfile
import unittest
import zlib

sys.path.insert(0, str(Path(__file__).resolve().parents[3]))
from crates.engines.python.test_xp3_yuz_patch import chunk, psb
from adapters.kirikiri import xp3_hxv4_patch as writer
from python.archives.kirikiri_hxv4 import derive, name_hash, path_hash
from python.archives.kirikiri_hxv4_payload import build


def append_scene(source, output, keys, changes):
    with source.open('rb') as stream:
        index = writer.xp3.read_index_data(stream)[0]
    data = bytearray(source.read_bytes())
    entry, plain = next(iter(changes.values()))
    stored = writer.Cipher(keys).transform(plain, entry)
    records = bytearray()
    for tag, body in writer.xp3._chunks(index):
        if tag == b'File':
            fields = list(writer.xp3._chunks(body))
            info = dict(fields)[b'info']
            if info[22:].decode('utf-16le') == entry['alias']:
                updates = {b'info': info[:4] + struct.pack('<QQ', len(plain), len(stored)) + info[20:],
                           b'adlr': struct.pack('<I', zlib.adler32(plain)),
                           b'segm': struct.pack('<IQQQ', 0, len(data), len(plain), len(stored))}
                body = b''.join(chunk(k, updates.get(k, v)) for k, v in fields)
                data.extend(stored)
        records.extend(chunk(tag, body))
    struct.pack_into('<Q', data, 11, len(data))
    output.write_bytes(data + b'\0' + struct.pack('<Q', len(records)) + records)


class Hxv4ScenePatchTest(unittest.TestCase):
    def test_selected_scene_roundtrips_and_unchanged_translation_keeps_archive_bytes(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            name = 'scene.xp3'
            source, output = root / name, root / 'out' / name
            params = bytes(range(8)) + bytes(range(6)) + bytes(range(3)) + bytes(5)
            keys = derive(dict(bootStrap='test', warning='', params=params.hex(), archiveUniqueKey='test'))
            scene = psb(dict(scenes=[dict(title='Original', texts=[])]))
            def entry(i):
                return dict(id=i, key=i, name_hash=name_hash(str(i)), path_hash=path_hash(''))

            source.write_bytes(build([(entry(1), b'untouched'), (entry(2), scene)], keys))
            def unit(archive, member, field):
                return dict(id='title', locator=f"{member['id']}/{field[0]}", resourcePath=archive, sourceText=field[1])

            row = unit(name, entry(2), writer.SceneText(scene).fields[0])
            locations = root / 'locations.json'
            locations.write_text(json.dumps([row]), encoding='utf-8')
            request = dict(sourceDirectory=str(root), outputDirectory=str(output.parent), resourceFiles=[name],
                           patchLocationsFile=str(locations), outputFiles=[name])
            def run(op, text, rebuild=append_scene):
                return writer.patch_scene_archive(dict(request, operation=op), name, {'title': text}, keys, unit, rebuild)

            self.assertTrue(run('build', 'Original', lambda *_: self.fail('unnecessary rebuild')))
            self.assertEqual(source.read_bytes(), output.read_bytes())
            self.assertTrue(run('validate', 'Original'))
            self.assertTrue(run('build', 'Translated'))
            self.assertTrue(run('validate', 'Translated'))
            valid = output.read_bytes()
            alternate = bytearray(valid)
            alternate[32:40] = valid[11:19]
            struct.pack_into('<Q', alternate, 11, 0x17)
            output.write_bytes(alternate)
            with self.assertRaisesRegex(ValueError, 'pointer moved'):
                run('validate', 'Translated')
            output.write_bytes(valid)
            with output.open('r+b') as stream:
                stream.seek(19)
                stream.write(b'X')
            with self.assertRaisesRegex(ValueError, 'original Hxv4 archive bytes changed'):
                run('validate', 'Translated')
