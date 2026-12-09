import unittest

import sfa16


class Sfa16ScriptTests(unittest.TestCase):
    def test_partial_rebuild_preserves_unchanged_bracketed_text(self):
        source = b'A[B]\nOther text\n'
        spans = sfa16.extract_script('sample.scr', source, 'cp932')
        translations = {spans[1]['unit']['id']: 'New text'}

        rebuilt = sfa16.rebuild_script(source, spans, translations)

        self.assertEqual(rebuilt, b'A[B]\nNew text\n')

    def test_partial_rebuild_rejects_new_script_delimiters(self):
        source = b'A[B]\nOther text\n'
        spans = sfa16.extract_script('sample.scr', source, 'cp932')
        translations = {spans[1]['unit']['id']: 'New [text]'}

        with self.assertRaisesRegex(ValueError, '脚本分隔符'):
            sfa16.rebuild_script(source, spans, translations)


if __name__ == '__main__':
    unittest.main()
