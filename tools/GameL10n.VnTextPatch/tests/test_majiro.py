"""Majiro protocol tests for editable literals in script calls."""
import argparse
import json
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[3]
EXECUTABLE = None
SELECT_MENU = 0x4B22CC66
RUBY = 0x3198FD01


def op(opcode):
    return struct.pack('<H', opcode)


def string_op(opcode, value):
    data = value.encode('cp932') + b'\0'
    return struct.pack('<HH', opcode, len(data)) + data


def mjo(code, *, lines=0, functions=()):
    functions = b''.join(struct.pack('<II', i, offset) for i, offset in enumerate(functions))
    header = b'MajiroObjV1.000\0' + struct.pack('<III', 0, lines, len(functions) // 8)
    return header + functions + struct.pack('<I', len(code)) + code


def call(function, count, *, returns=False):
    return struct.pack('<HIIH', 0x80F if returns else 0x810, function, 0, count)


def variable(index):
    return struct.pack('<HHIh', 0x802, 0, index, 0)


def text(value):
    return string_op(0x840, value) + op(0x841)


def literal(value):
    return string_op(0x801, value)


class MajiroTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix='majiro-', dir=ROOT / 'target' / 'tmp')
        self.addCleanup(temp.cleanup)
        self.source = Path(temp.name) / 'source'
        self.source.mkdir()
        self.output = Path(temp.name) / 'out'

    def invoke(self, action, source, **options):
        request = dict(protocolVersion=1, format='Majiro', operation=action,
                       resourceFiles=['scene.mjo'], sourceDirectory=str(source), **options)
        res = subprocess.run([str(EXECUTABLE)], input=json.dumps(request), encoding='utf8',
                             capture_output=True, timeout=30)
        result = json.loads(res.stdout)
        self.assertTrue(result['success'], result)
        return result

    def translate(self, original, edits):
        (self.source / 'scene.mjo').write_bytes(original)
        before = self.invoke('extract', self.source)['extraction']['units']
        expected = list(edits)
        self.assertEqual([u['sourceText'] for u in before], expected)
        replacements = {u['id']: edits[u['sourceText']] for u in before
                        if u['sourceText'] != edits[u['sourceText']]}
        self.invoke('build', self.source, outputDirectory=str(self.output), translations=replacements)
        after = self.invoke('extract', self.output)['extraction']['units']
        self.assertEqual([(u['id'], u['sourceText']) for u in after],
                         [(u['id'], edits[u['sourceText']]) for u in before])
        return (self.output / 'scene.mjo').read_bytes()

    def test_menu_preserves_conditions_and_dynamic_labels(self):
        def script(first, last):
            return mjo(variable(1) + literal(first) + variable(2) + variable(3) +
                       struct.pack('<Hi', 0x800, 42) + literal(last) +
                       call(SELECT_MENU, 6, returns=True) + op(0x82F) + op(0x82B))

        result = self.translate(script('最初', '最後'), {'最初': '最初の選択', '最後': '終わり'})
        self.assertEqual(result, script('最初の選択', '終わり'))

    def test_static_and_mixed_ruby_keep_calls_and_variable_loads(self):
        def script(first, reading, after):
            return mjo(text(first) + literal('漢字') + literal('かんじ') + call(RUBY, 2) +
                       variable(42) + literal(reading) + call(RUBY, 2) +
                       variable(51) + variable(52) + call(RUBY, 2) + text(after) + op(0x82B))

        result = self.translate(script('前', 'よみ', '後ろ'),
                                {'前[漢字/かんじ]': '冒頭[漢字/かんじ]', 'よみ': 'よみがな', '後ろ': '後ろ'})
        self.assertEqual(result, script('冒頭', 'よみがな', '後ろ'))

    def test_translated_message_preserves_surrounding_layout_and_internal_newline(self):
        def script(first, second):
            return mjo(string_op(0x842, 'n') + text('　' + first) +
                       string_op(0x842, 'n') + text(second + '  ') +
                       string_op(0x842, 'n') + op(0x82B))

        result = self.translate(script('前', '後'), {'前\r\n後': '冒頭\r\n結末'})
        self.assertEqual(result, script('冒頭', '結末'))

    def test_x1_partial_translation_preserves_unedited_line_markers(self):
        references = ROOT / 'third_party' / 'engine-tools'
        revision = json.loads((references / 'current.json').read_bytes())['revision']
        sys.path.insert(0, str(references / 'references' / revision / 'library.zip'))
        self.addCleanup(sys.path.pop, 0)
        from python.engines.majiro import normalize_mjo

        first = text('変更') + struct.pack('<HH', 0x83A, 31) + text('前')
        retained = (string_op(0x842, 'p') + text('保存') +
                    struct.pack('<HH', 0x83A, 32) + text('部分') + op(0x82B))
        original = normalize_mjo(mjo(first + retained, lines=2), encrypted=True)
        result = self.translate(original, {'変更前': '変更した文章', '保存部分': '保存部分'})
        expected = mjo(text('変更した文章') + retained, lines=1)
        self.assertEqual(result, normalize_mjo(expected, encrypted=True))

    def test_branch_into_ruby_preserves_alternate_stack_and_relative_target(self):
        def script(before, reading):
            # The base comes from either a literal or a variable. Both paths share
            # the reading. Changing the message length must move the conditional jump.
            alternate = variable(5)
            direct = text(before) + literal('別名') + struct.pack('<Hi', 0x82C, len(alternate))
            branch = struct.pack('<Hi', 0x82D, len(direct))
            return mjo(variable(8) + branch + direct + alternate +
                       literal(reading) + call(RUBY, 2) + op(0x82B))

        result = self.translate(script('冒頭', 'よみ'), {'冒頭': '最初の文章', 'よみ': 'ながいよみ'})
        self.assertEqual(result, script('最初の文章', 'ながいよみ'))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--executable', required=True, type=Path)
    args, remaining = parser.parse_known_args()
    EXECUTABLE = args.executable.resolve()
    unittest.main(argv=[__file__, *remaining])
