"""KAG dialogue font selection and readback from a rebuilt archive."""
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
REFERENCES = ROOT / 'third_party/engine-tools'
REVISION = json.loads((REFERENCES / 'current.json').read_bytes())['revision']
sys.path[:0] = [str(ROOT), str(REFERENCES / 'references' / REVISION / 'library.zip')]

from adapters.components import dialogue_font, kirikiri_dialogue_font as reader, sfnt
from adapters.components.qlie_sfnt import build_cmap
from crates.engines.python.test_patch_font import variable_font
from python.engines.kirikiri_tjs_inspect import OPS


class DialogueFontTest(unittest.TestCase):
    def test_rebuilt_archive_must_cover_glyph_in_the_saved_dialogue_face(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            (root / 'savedata').mkdir()
            (root / 'savedata/datasc.ksd').write_text('"chDefaultFace" => "Bold",', encoding='utf-16')
            archive, exe = root / 'scene.xp3', root / 'game.exe'
            archive.write_bytes(b'XP3\r\n \n\x1a\x8bg\x01')
            exe.touch()
            request = dict(files={archive.name: archive, exe.name: exe}, resource=archive.name, characters='请中')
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
