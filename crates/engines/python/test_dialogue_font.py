"""KAG dialogue font selection and readback from a rebuilt archive."""
import json
from pathlib import Path
import sys
import struct
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
REFERENCES = ROOT / 'third_party/engine-tools'
REVISION = json.loads((REFERENCES / 'current.json').read_bytes())['revision']
sys.path[:0] = [str(ROOT), str(REFERENCES / 'references' / REVISION / 'library.zip')]

from adapters.components import dialogue_font, patch_font, sfnt
from adapters.kirikiri import kirikiri_dialogue_font as reader, kirikiri_message_font
from adapters.qlie.qlie_sfnt import build_cmap
from crates.engines.python.host import execute
from crates.engines.python.test_patch_font import variable_font
from python.archives import kirikiri_filtered
from python.engines.kirikiri_tjs_inspect import OPS


class DialogueFontTest(unittest.TestCase):
    def test_registered_message_face_reports_only_missing_probe_characters(self):
        with tempfile.TemporaryDirectory() as folder:
            archive = Path(folder) / 'script.xp3'
            settings = b'kag.tagHandlers.deffont(%[face:sf.MessageFontFace]);'
            for selection, missing in [
                (b'sf.MessageFontFace = "Original Thin";', '请'),
                (b'// sf.MessageFontFace = "Original Thin";', None),
                (b'sf.MessageFontFace = savedFace;', None),
                (b'sf.MessageFontFace = "Other";', None),
            ]:
                with self.subTest(selection=selection):
                    archive.write_bytes(kirikiri_filtered.build([
                        ('system/GameConfig.tjs', b'System.addFont("dialogue.ttf", true);'),
                        ('system/FlagsInitialize.tjs', selection + b'\n' + settings),
                        ('font/dialogue.ttf', variable_font()),
                    ], {'algorithm': 'none'}))
                    report = kirikiri_message_font.inspect(archive, [archive.name], '请中')
                    self.assertEqual(report and report['missing'], missing)
                    if report:
                        self.assertEqual(report['registrationScript'], 'system/GameConfig.tjs')
                        self.assertEqual(report['dialogueScript'], 'system/FlagsInitialize.tjs')
                        unreadable = Path(folder) / 'other.xp3'
                        unreadable.write_bytes(b'unknown index')
                        candidates = [dict(reader='kirikiri.kirikiri_message_font', name=p.name, path=str(p))
                                      for p in (unreadable, archive)]
                        with patch.object(sys, 'path', list(sys.path)):
                            advice = execute(dict(operation='inspect_patch_font', candidates=candidates,
                                                  adapters=str(ROOT / 'adapters'), gameDirectory=folder,
                                                  stagedFiles={p.name: str(p) for p in (unreadable, archive)},
                                                  library=str(REFERENCES / 'references' / REVISION / 'library.zip'),
                                                  probeLanguage='简体中文', characters=''))
                        self.assertEqual(advice['resource'], archive.name)
                        self.assertGreater(advice['missingCount'], 0)
                    self.assertIsNone(kirikiri_message_font.inspect(archive, [archive.name], '中'))

    def test_font_in_subdirectory_and_second_collection_face(self):
        source = variable_font()
        tables = sfnt.read_tables(patch_font.derive(source, 'Second Face'))
        tables[b'cmap'] = build_cmap({ord('请'): 1})
        second = sfnt.write_tables(source[:4], tables)
        data = bytearray(struct.pack('>4sIIII', b'ttcf', 0x10000, 2, 20, 20 + len(source)))
        for font in (source, second):
            base = len(data)
            data.extend(font)
            for i in range(struct.unpack_from('>H', font, 4)[0]):
                pos = 12 + i * 16 + 8
                struct.pack_into('>I', data, base + pos, base + struct.unpack_from('>I', font, pos)[0])
        index = reader._face_index(data, 'Second Face')
        self.assertEqual(index, 1)
        self.assertEqual(patch_font.coverage(data, '请', face_index=index)['missing'], [])
        self.assertEqual(patch_font.coverage(data, '请')['missing'], ['请'])
        entries = [dict(name_hash=reader.name_hash('face.ttc'), path_hash=reader.path_hash(d),
                        size=len(data), segments=[]) for d in ('fonts', 'other')]
        with patch.object(reader, 'Cipher'), patch.object(reader, 'read_member', return_value=data) as read:
            self.assertIs(reader._member(None, entries, {}, 'fonts/face.ttc', len(data)), data)
            self.assertIs(read.call_args.args[1], entries[0])

    def test_rebuilt_archive_must_cover_glyph_in_the_saved_dialogue_face(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            (root / 'savedata').mkdir()
            (root / 'savedata/datasc.ksd').write_text('// 日本語\n"chDefaultFace" => "Bold",', encoding='cp932')
            archive, exe = root / 'scene.xp3', root / 'game.exe'
            archive.write_bytes(b'XP3\r\n \n\x1a\x8bg\x01')
            exe.touch()
            config = root / 'game.cf'
            config.write_text(r'datapath="\x24(exepath)/savedata"', encoding='ascii')
            files = {archive.name: archive, exe.name: exe, config.name: config,
                     'game.exe.le.config': root / 'game.exe.le.config', 'NotoSansSC-OFL.txt': root / 'NotoSansSC-OFL.txt'}
            request = dict(files=files, resource=archive.name, characters='请中')
            table = ('(const)[\n'
                     '(const)%[ "name"=>"Regular", "file"=>"regular.ttf", "face"=>"Original Thin" ],\n'
                     '(const)%[ "name"=>"Bold", "file"=>"bold.ttf", "face"=>"Original Thin" ]\n]')
            font = variable_font()
            tables = sfnt.read_tables(font)
            tables[b'cmap'] = build_cmap({ord('请'): 1, ord('中'): 2})
            covered = sfnt.write_tables(font[:4], tables)
            members = {'config.tjs': b';userFace = global.MessageDefaultFontFace;',
                       'mainwindow.tjs': b'compiled', 'embfontlist.tjs': table.encode(),
                       'regular.ttf': covered, 'bold.ttf': font}
            setter = dict(name='setMessageLayerUserFont', constants=['chDefaultFace', 'userFace'],
                          code=[OPS.index('GPD'), 3, -2, 0, OPS.index('GPI'), 4, -3, -4,
                                OPS.index('SPDE'), 4, 1, 3])
            with (patch.object(reader, 'candidates', return_value=[{}]), patch.object(reader, 'derive'),
                  patch.object(reader, 'read_index', return_value={'files': []}),
                  patch.object(reader, '_member', side_effect=lambda stream, entries, keys, name, limit: members[name]),
                  patch.object(reader, 'parse', return_value=(0, [setter]))):
                binding = dialogue_font.inspect(dict(request, gameDirectory=root))
                self.assertEqual((binding['file'], binding['missing']), ('bold.ttf', ['请']))
                self.assertEqual(kirikiri_message_font.inspect_staged(
                    archive, archive.name, {archive.name: archive}, root, '请中'), {'awaitExtension': 'exe'})
                staged = {**files, 'plugin/runtime.dll': root / 'plugin/runtime.dll'}
                advice = kirikiri_message_font.inspect_staged(archive, archive.name, staged, root, '请中')
                self.assertEqual((advice['selection'], advice['file'], advice['missing']), ('Bold', 'bold.ttf', '请'))
                self.assertIsNone(kirikiri_message_font.inspect_staged(
                    archive, archive.name, {**staged, 'second.exe': exe}, root, '请中'))
                self.assertIsNone(kirikiri_message_font.inspect_staged(archive, archive.name, staged, root, '中'))
                for extra in ('patch.xp3', 'startup.tjs', 'other.exe.le.config', 'patch.txt', 'fonts/f.ttf'):
                    self.assertIsNone(dialogue_font.inspect(dict(request, files={**files, extra: root / extra}, binding=binding)))
                config.write_text('datapath="elsewhere"', encoding='ascii')
                self.assertIsNone(kirikiri_message_font.inspect_staged(
                    archive, archive.name, {archive.name: archive, exe.name: exe}, root, '请中'))
                self.assertIsNone(dialogue_font.inspect(dict(request, binding=binding)))
                config.write_text('datapath="$(exepath)/savedata"', encoding='ascii')
                self.assertEqual(dialogue_font.inspect(dict(request, binding=binding))['missing'], ['请'])
                members['bold.ttf'] = covered
                self.assertEqual(dialogue_font.inspect(dict(request, binding=binding))['missing'], [])
                setter['code'][-1] = 1  # The layer no longer receives the saved face.
                self.assertIsNone(dialogue_font.inspect(dict(request, binding=binding)))
                setter['code'][-1] = 3
                exe.write_bytes(b'new loader')
                self.assertIsNone(dialogue_font.inspect(dict(request, binding=binding)))

    def test_dynamic_or_ambiguous_font_table_leaves_selection_unresolved(self):
        row = '(const)%[ "name"=>"Bold", "file"=>"face.otf", "face"=>"Dialogue" ],'
        for table in (row + '\n' + row, 'if (enabled) {\n' + row + '\n}', row + ' override();',
                      '/*\n' + row + '\n*/', row.replace('"face.otf"', 'filename')):
            with self.subTest(table=table):
                self.assertIsNone(reader._font_entry(table, 'Bold'))


if __name__ == '__main__':
    unittest.main()
