"""EAGLS field identities, profile checks and independent sample stages."""
from pathlib import Path
import struct
import sys
import tempfile
import unittest
from reference_test_library import reference_library

ROOT = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(ROOT / 'adapters/components'), str(reference_library())]
from eagls_script import Profile, ScriptText, main, protected_tokens
from python.engines.eagls import crypt_script


def member(text, version=2, text_offset=3600):
    header = b'START'.ljust(32, b'\0') + struct.pack('<I', 0) + bytes(text_offset - 36)
    plain = header + ('$START\r\n' + text).encode('cp932') + bytes([0x83]) * version
    return crypt_script(plain, text_offset=text_offset, key=b'EAGLS_SYSTEM', version=version)


class EaglsScriptTest(unittest.TestCase):
    def test_display_map_and_literal_parentheses_round_trip_with_command_tokens(self):
        profile = Profile(source_characters='愛', target_characters='爱')
        scene = ScriptText(member('&1"愛の声(e)"\r\n'), profile)
        self.assertEqual(scene.fields, [('dialogue|1|0', '爱の声(e)', 'dialogue')])
        changed = scene.build({'dialogue|1|0': '爱(A)mailto:staff(e)'})
        self.assertEqual(ScriptText(changed, profile).fields[0][1], '爱(A)mailto:staff(e)')
        with self.assertRaisesRegex(ValueError, 'changed EAGLS inline controls'):
            scene.build({'dialogue|1|0': '爱(A)mailto:staff'})

    def test_glued_labels_shift_with_edits_and_explicit_character_map(self):
        profile = Profile(text_offset=3600, source_characters='愛', target_characters='爱')
        text = '43("a",0)$Start\n&1"愛の声"$End\n&2"後半"\r\n'.encode('cp932')
        table = b''.join(name.ljust(32, b'\0') + struct.pack('<I', text.index(b'$' + name))
                         for name in (b'Start', b'End'))
        raw = crypt_script(table.ljust(3600, b'\0') + text + b'\x83\x83',
                           text_offset=3600, key=profile.key, version=2)
        scene = ScriptText(raw, profile)
        self.assertEqual(scene.fields[0][:2], ('dialogue|1|0', '爱の声'))
        self.assertEqual(scene.manifest['settings']['source_characters'], '愛')
        self.assertEqual(scene.manifest['settings']['target_characters'], '爱')
        self.assertEqual(scene.build({}), raw)
        changed = scene.build({'dialogue|1|0': '爱の長い文章'})
        before, after = scene.fields, ScriptText(changed, profile).fields
        self.assertEqual(after[0][:2], (before[0][0], '爱の長い文章'))
        self.assertEqual(after[1], before[1])
        plain = crypt_script(changed, text_offset=3600, key=profile.key, version=2)
        self.assertEqual(struct.unpack_from('<I', plain, 68)[0], plain.index(b'$End', 3600) - 3600)

    def test_label_padding_hint_supports_other_text_offsets_without_accepting_damaged_tables(self):
        for text_offset in (1000, 7200):
            for version in (1, 2):
                with self.subTest(text_offset=text_offset, version=version):
                    raw = member('&1"本文"\r\n', version=version, text_offset=text_offset)
                    scene = ScriptText(raw)
                    self.assertEqual(scene.profile.text_offset, text_offset)
                    self.assertEqual(scene.build({}), raw)
                    self.assertEqual(ScriptText(scene.build({'dialogue|1|0': '変更'})).fields[0][1], '変更')
                    damaged = bytearray(raw)
                    damaged[32:36] = struct.pack('<I', len(raw) + 100)
                    with self.assertRaises(ValueError):
                        ScriptText(bytes(damaged))

    def test_known_profiles_keep_names_choices_and_variable_references_separate(self):
        text = '#太郎,0&7"こんにちは"\r\n52("_SelStr1","進む")\r\n&7"また会う"\r\n#:Player&8"続き"\r\n52("_Asset","scene.dat")\r\n52("_Title","表題")\r\n'
        for version in (1, 2):
            with self.subTest(version=version):
                raw = member(text, version)
                scene = ScriptText(raw)
                fields = {p: value for p, value, _ in scene.fields}
                self.assertEqual(scene.profile.version, version)
                self.assertEqual(len(fields), 5)
                self.assertEqual(fields['dialogue|7|0|name'], '太郎')
                self.assertEqual(scene.speaker_refs['dialogue|7|0'], 'dialogue|7|0|name')
                self.assertEqual(scene.speaker_refs['dialogue|8|0'], ':Player')
                self.assertNotIn(':Player', fields.values())
                self.assertNotIn('表題', fields.values())
                self.assertEqual(scene.build({}), raw)
                changes = {'dialogue|7|0': '長い変更後の本文', 'dialogue|7|0|name': '花子'}
                rebuilt = ScriptText(scene.build(changes))
                self.assertEqual({p: value for p, value, _ in rebuilt.fields}, fields | changes)
                self.assertEqual(rebuilt.speaker_refs, scene.speaker_refs)

    def test_unsupported_edits_do_not_change_command_or_name_semantics(self):
        scene = ScriptText(member('#太郎&1"本文%1"\r\n'))
        for changes in ({'unknown': '本文'}, {'dialogue|1|0|name': ':Variable'},
                        {'dialogue|1|0': '制御文字を削除'}, {'dialogue|1|0': '"injection"'},
                        {'dialogue|1|0': ''}):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                scene.build(changes)

    def test_build_keeps_inline_controls_and_variables_in_names_dialogue_and_choices(self):
        body = '待って(e)、:Playerさん(y=よみ)(f=2)(e)'
        raw = member(f'#花子(r)&1"{body}"\r\n52("_SelStr1","進む(e)")\r\n')
        scene = ScriptText(raw)
        self.assertEqual(protected_tokens(body), ['(e)', ':Player', '(y=よみ)', '(f=2)', '(e)'])
        valid = {'dialogue|1|0': '(A)少々(e):Player殿(y=よみ)(f=2)(e)(普通)',
                 'dialogue|1|0|name': '太郎(r)', 'choice|1|0': 'mailto:staff(e)'}
        fields = ScriptText(scene.build(valid)).fields
        self.assertEqual({path: text for path, text, _ in fields}, valid)
        for path, value in (('dialogue|1|0', body.replace('(e)', '', 1)),
                            ('dialogue|1|0', body.replace(':Player', ':Hero')),
                            ('dialogue|1|0', body.replace('(f=2)', '(f=3)')),
                            ('dialogue|1|0', body.replace('(e)、:Player', ':Player、(e)')),
                            ('dialogue|1|0|name', '太郎'), ('choice|1|0', '進む(e)(r)')):
            with self.subTest(path=path, value=value):
                with self.assertRaises(ValueError) as error:
                    scene.build({path: value})
                self.assertIn(path, str(error.exception))

    def test_cp932_limits_leave_parse_and_original_roundtrip_evidence_available(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'scene.dat'
            raw = member('#太郎&1"本文"\r\n')
            path.write_bytes(raw)
            result = main(dict(operation='verify', input=str(path)))
            self.assertFalse(result['success'])
            self.assertEqual(result['parseStatus'], 'passed')
            self.assertEqual(result['roundtripStatus'], 'passed')
            self.assertEqual(result['translationStatus'], 'failed')
            self.assertEqual(result['diagnostic']['errorType'], 'UnicodeEncodeError')
            self.assertEqual(path.read_bytes(), raw)
            result = main(dict(operation='verify', input=str(path), checkTranslation=False))
            self.assertTrue(result['success'])
            self.assertEqual(result['translationStatus'], 'skipped')
            output = Path(directory) / 'changed.dat'
            result = main(dict(operation='build', input=str(path), outputFile=str(output),
                               translations={'dialogue|1|0': '変更後の本文'}))
            self.assertTrue(result['success'])
            self.assertEqual(ScriptText(output.read_bytes()).fields[0][1], '変更後の本文')
            with self.assertRaises(FileExistsError):
                main(dict(operation='build', input=str(path), outputFile=str(output)))

    def test_invalid_profiles_and_damaged_headers_remain_parse_failures(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'scene.dat'
            path.write_bytes(member('&1"本文"\r\n'))
            result = main(dict(operation='verify', input=str(path), profile=dict(version=2, key='wrong')))
            self.assertEqual(result['parseStatus'], 'failed')
            self.assertEqual(result['roundtripStatus'], 'not-run')
            path.write_bytes(b'not a complete script')
            result = main(dict(operation='verify', input=str(path)))
            self.assertFalse(result['success'])
            self.assertEqual(result['parseStatus'], 'failed')


if __name__ == '__main__':
    unittest.main()
