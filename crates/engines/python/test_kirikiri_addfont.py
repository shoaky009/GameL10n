"""KiriKiri 2 startup behavior. KRKR2_TEST_EXE selects a local x86 engine."""
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT))
from adapters.components.kirikiri_addfont import register_expression


class AddFontTest(unittest.TestCase):
    def test_requires_a_filename_next_to_the_executable(self):
        for name in ('', '.', '..', 'dir/font.ttf', r'C:\font.ttf', 'pack.xp3>font.ttf',
                     'broken"name.ttf', 'line\nbreak.ttf'):
            with self.subTest(name=name), self.assertRaises(ValueError):
                register_expression(name)

    @unittest.skipUnless(os.name == 'nt' and os.environ.get('KRKR2_TEST_EXE'),
                         'requires the KiriKiri 2 x86 executable')
    def test_selects_the_private_font_only_after_registration(self):
        for case in ('valid', 'missing-font', 'invalid-font', 'missing-plugin'):
            with self.subTest(case=case), tempfile.TemporaryDirectory() as tmp:
                game = Path(tmp) / 'game'
                scripts = game / 'data'
                scripts.mkdir(parents=True)
                executable = game / 'krkr.exe'
                shutil.copyfile(os.environ['KRKR2_TEST_EXE'], executable)
                if case != 'missing-plugin':
                    shutil.copyfile(ROOT / 'third_party/krkr2-addfont/addFont.dll', game / 'addFont.dll')
                font = game / 'Demo Font.ttf'
                if case == 'invalid-font':
                    font.write_bytes(b'invalid')
                elif case != 'missing-font':
                    shutil.copyfile(Path(os.environ['WINDIR']) / 'Fonts/arial.ttf', font)

                source = ('var face = "original";\n'
                          f'if ({register_expression(font.name)}) face = "selected";\n'
                          'var result = [face]; result.save(System.exePath + "result.txt");\n'
                          'System.exit();')
                (scripts / 'startup.tjs').write_bytes(source.encode('utf-16'))
                subprocess.run([executable, '-debugwin=no', '-datapath=' + str(game / 'savedata')],
                               cwd=tmp, timeout=15, check=True, creationflags=subprocess.CREATE_NO_WINDOW)
                result = (game / 'result.txt').read_text(encoding='utf-16').strip()
                self.assertEqual(result, 'selected' if case == 'valid' else 'original')


if __name__ == '__main__':
    unittest.main()
