from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[3]))

from adapters.components.kirikiri_kag_fields import extract_fields, replace_fields


class KagFieldsTest(unittest.TestCase):
    def test_choice_labels_and_japanese_resource_names(self):
        rules = {'AddSelect': {'Text': 'choice'}, 'seladd': {'text': 'choice'}}
        script = ('\ufeff\t@AddSelect\ttext="最初の選択" storage="次の場面.ks"\r\n'
                  '本文[seladd storage=別の場面.ks text=次の選択]末尾')
        fields = extract_fields(script, rules)
        self.assertEqual([(f.line, f.text, f.kind) for f in fields],
                         [(1, '最初の選択', 'choice'), (2, '次の選択', 'choice')])
        self.assertTrue(all(script[f.start:f.end] == f.token for f in fields))
        result = replace_fields(script, rules, {fields[0].start: 'First', fields[1].start: 'Second option'})
        self.assertEqual(result, script.replace('最初の選択', 'First').replace('次の選択', '"Second option"'))

    def test_escapes_and_dynamic_values(self):
        rules = {'s': {'t': 'name'}}
        script = ('[s t="`&A`]B`"C``"][s t=bare` word][s t=\'`%literal\']\n'
                  '[s t=&"calculated"][s t="&var"][s t=%arg|default][s t=\'%arg\']')
        fields = extract_fields(script, rules)
        self.assertEqual([f.text for f in fields], ['&A]B"C`', 'bare word', '%literal'])
        self.assertEqual(replace_fields(script, rules, {f.start: f.text for f in fields}), script)
        for value in ['&literal', '%literal', '``tick`', "'both\" ]\t", 'nonbreaking\xa0space']:
            with self.subTest(value=value):
                rebuilt = replace_fields(script, rules, {f.start: value for f in fields})
                self.assertEqual([f.text for f in extract_fields(rebuilt, rules)], [value] * 3)
        for value in ['text\rnext', '\n', 'bad\0value']:
            with self.subTest(value=value), self.assertRaises(ValueError):
                fields[0].render(value)
        with self.assertRaises(ValueError):
            replace_fields(script, rules, {fields[0].start + 1: 'invalid span'})

    def test_script_macro_comments_and_incomplete_tags(self):
        rules = {'s': {'t': 'dialogue'}}
        script = ('\t;[s t=comment]\r*label|[s t=title]\r\n'
                  '[iscript]\\\nvar content = "[s t=code]";\n[endscript]\\\n'
                  '@iscript\n@s t=code\n@endscript\n'
                  '[macro name=m][s t=template]\n[endmacro][s t=after]\n'
                  '[s t=ambiguous *][s t=duplicate T="two"][[s t=escaped]\n'
                  '[s t=partial x="unterminated][s t=quoted]\n'
                  '@s t=continued \\\n; x="[s t=continued]"\n'
                  ' @s t=plain\n[s t=real]')
        self.assertEqual([f.text for f in extract_fields(script, rules)], ['after', 'real'])

    def test_resolve_all_spans_before_applying_different_length_edits(self):
        script = '台詞[show who=\'姓`\'名\' text=選択]'
        fields = extract_fields(script, {'show': {'who': 'name', 'text': 'choice'}})
        spans = [(0, 2, 'A longer line'), (fields[0].start, fields[0].end, fields[0].render("It's me")),
                 (fields[1].start, fields[1].end, fields[1].render('% option'))]
        for start, end, text in reversed(spans):
            script = script[:start] + text + script[end:]
        self.assertEqual(script, 'A longer line[show who=\'It`\'s me\' text="`% option"]')
