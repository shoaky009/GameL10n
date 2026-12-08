"""Synthetic PSB reference aliasing, SCN derived-field and language checks."""
from importlib import import_module
from pathlib import Path
import concurrent.futures
import struct
import sys
from unittest.mock import Mock, patch
import zlib


component_path = Path(sys.argv[1]).resolve()
sys.path.insert(0, str(component_path.parent))
component = import_module(component_path.stem)


import kirikiri_scn_parallel as parallel
from kirikiri_scn_fixture import build_with_literal_dollar, psb
from kirikiri_scn_parallel import map_scene_tasks


message = r'Hello\n%f123;world.'
cache = 'Helloworld.'
row = ['actor-id', [[None, message, len(cache), cache, cache]], None, None, None]
named_row = ['actor-id', [['Alice', message, len(cache), cache, cache]], None, None, None]
tree = dict(name='sample', instructions='do-not-translate', scenes=[dict(title='Opening', texts=[row, named_row],
            selects=[dict(text='Continue'), dict(selidx=1, storage='sample', target='*end')])])
raw = psb(tree)
scene = component.SceneText(raw)
with patch.object(component.Psb, '__init__', autospec=True, side_effect=component.Psb.__init__) as parse:
    detected = component.SceneText.try_open(raw)
    parse.assert_called_once()
assert [(p, t, k) for p, t, k, _ in detected.fields] == [(p, t, k) for p, t, k, _ in scene.fields]
assert component.SceneText.try_open(psb({'name': 'other'})) is None
assert component.SceneText.try_open(psb([{'name': 'item'}])) is None
assert component.SceneText.try_open(psb({'name': 'empty', 'scenes': []})).fields == []
paths = {p: t for p, t, _, _ in scene.fields}
body = 'scenes/0/texts/0/1/0/1'
assert len(paths) == 5 and paths[body] == message
assert 'scenes/0/texts/0/0' not in paths  # Internal speaker ID, not display name.
assert 'scenes/0/texts/0/1/0/3' not in paths and len(scene.derived_paths) == 4
assert scene.build(paths) is None
assert component.scn.patch(scene.p, scene.records, [dict(r['row']) for r in scene.records])[0] == raw

translated = r'中文\n%f123;正文。'
after = component.SceneText(scene.build({body: translated}))
assert {p: t for p, t, _, _ in after.fields} == paths | {body: translated}
first = after.records[0]
assert [after.locate(path)[0].value for path in [first['length']]] == [len('中文正文。')]
assert [after.p.text(after.locate(path)[0]) for path in first['caches']] == ['中文正文。'] * 2
assert after.records[1]['row']['message'] == message.replace('\\n', '\n')  # Aliased source strings remain local.

changes = {body: translated, 'scenes/0/title': '开场',
           'scenes/0/texts/1/1/0/0': '爱丽丝', 'scenes/0/selects/0/text': '继续'}
with patch.object(scene.p, 'patch', wraps=scene.p.patch) as write:
    with patch.object(component.Psb, '__init__', autospec=True) as parse:
        rebuilt = scene.build(changes)
    parse.assert_not_called()
    write.assert_called_once()
changed = component.SceneText(rebuilt)
assert {p: t for p, t, _, _ in changed.fields} == paths | changes

def rejects(action):
    try:
        action()
    except ValueError:
        return
    raise AssertionError('invalid SCN edit was accepted')

# Detect changes to an untouched node even if a different string ID is valid.
instructions, _ = component.scn.fields(changed.p, changed.p.root, ())['instructions']
bad = bytearray(rebuilt)
bad[instructions.pos + 1] += 1
with patch.object(scene.p, 'patch', return_value=bytes(bad)):
    rejects(lambda: scene.build(changes))

# Unreferenced string-pool padding is valid input for the original PSB reader.
padded = bytearray(raw)
pool_end, lengths, end = struct.unpack_from('<3I', padded, 24)
padded[pool_end:pool_end] = b'\0'
struct.pack_into('<3I', padded, 24, pool_end + 1, lengths + 1, end + 1)
struct.pack_into('<I', padded, 40, zlib.adler32(padded[8:40]))
padded_scene = component.SceneText(bytes(padded))
with patch.object(component.scn, 'fingerprint', wraps=component.scn.fingerprint) as fingerprint:
    padded_result = padded_scene.build(changes)
assert fingerprint.call_count == 2
assert {p: t for p, t, _, _ in component.SceneText(padded_result).fields} == paths | changes

rejects(lambda: scene.build({'scenes/0/texts/0/1/0/3': 'independent-cache-translation'}))
rejects(lambda: scene.build({body: 'control token removed'}))
rejects(lambda: scene.build({'scenes/0/title': '  '}))
bad = scene.p.patch({scene.records[0]['message']: 'desynchronized body'})
rejects(lambda: component.SceneText(bad))
rejects(lambda: component.SceneText.try_open(bad))
rejects(lambda: component.SceneText.try_open(raw[:16]))
rejects(lambda: component.SceneText.try_open(psb({'scenes': 'invalid'}), allow_partial=True))

# A different language is selected explicitly; unselected slot IDs/data remain intact.
row[1].append([None, 'Bonjour', 7, 'Bonjour', 'Bonjour'])
tree['scenes'][0]['texts'] = [row]
tree['scenes'][0]['selects'] = [dict(language=[dict(text='Continue'), dict(text='Continuer')])]
multilingual = psb(tree)
french = component.SceneText(multilingual, language_index=1)
french_path = 'scenes/0/texts/0/1/1/1'
result = french.build({french_path: '你好'})
assert component.SceneText(result, language_index=0).records[0]['row']['message'] == message.replace('\\n', '\n')
assert component.SceneText(result, language_index=1).records[0]['row']['message'] == '你好'

# The parallel worker preserves member identity and the exact serial writer result.
scene_options = {'language_index': 1}
tasks = [
    ('base.xp3', 'intro.scn', multilingual, {french_path: '你好'}, scene_options),
    ('update.xp3', 'intro.scn', multilingual, {french_path: 'Bonjour'}, scene_options),
]
assert list(map_scene_tasks(component.build_scene_task, iter(tasks), len(tasks))) == [
    ('base.xp3', 'intro.scn', result),
    ('update.xp3', 'intro.scn', None),
]
unknown = ('update.xp3', 'intro.scn', multilingual, {body: '错误语言'}, scene_options)
rejects(lambda: list(map_scene_tasks(component.build_scene_task, [tasks[0], unknown], 2)))
assert set(component.tokens(message)) == {r'\n', '%f123;'}

# Stray unmatched literal ']' outside control tags (common typo for '」') is accepted
# when stored caches/length match verbatim; real control/nesting errors stay rejected.
stray_lines = [
    ('「……ユーリエは恐くないのか？]', '「……ユーリエは恐くないのか？]', [], '「……尤莉耶不害怕吗？」'),
    ('[ふり]漢字と孤立]', 'ふり字と孤立]', ['[ふり]'], '[ふり]中文译文'),
    (r'\[原文]末尾]', '[原文]末尾]', ['\\[', ']'], r'\[译文]结尾'),
]
for raw_msg, speech_cache, expected_tokens, translated_msg in stray_lines:
    search_cache = component.scn.save_message(raw_msg, False)
    stray_psb = psb(dict(scenes=[dict(texts=[
        ['id', [[None, raw_msg, len(search_cache), speech_cache, search_cache]], None, None, None]])]))
    stray_scene = component.SceneText(stray_psb)
    assert component.tokens(raw_msg) == expected_tokens
    rebuilt_stray = stray_scene.build({body: translated_msg})
    assert component.SceneText(rebuilt_stray).fields[0][1] == translated_msg
    assert component.build_scene_task(('base.xp3', 'intro.scn', stray_psb, {body: translated_msg}, {}))[2] == rebuilt_stray
for invalid_msg in ('Unmatched[', '[[nested]]', r'escaped\]', 'bad%ctrl'):
    bad_psb = psb(dict(scenes=[dict(texts=[
        ['id', [[None, invalid_msg, len(invalid_msg), invalid_msg, invalid_msg]], None, None, None]])]))
    rejects(lambda data=bad_psb: component.SceneText(data))

# Install the custom control rule inside the importable worker in each interpreter.
literal = 'Literal$'
custom_source = psb(dict(scenes=[dict(texts=[
    ['id', [[None, literal, len(literal), literal, literal]], None, None, None]])]))
custom_jobs = [(volume, 'intro.scn', custom_source, {body: '译文$'}, {}) for volume in
               ('base.xp3', 'update.xp3')]
rejects(lambda: component.build_scene_task(custom_jobs[0]))
expected = [build_with_literal_dollar(task)[1] for task in custom_jobs]
with patch.object(parallel.os, 'process_cpu_count', return_value=2, create=True):
    actual = list(map_scene_tasks(build_with_literal_dollar, custom_jobs, len(custom_jobs)))
    if hasattr(concurrent.futures, 'InterpreterPoolExecutor'):
        assert all(interpreter != id(sys.modules) for interpreter, _ in actual)
    assert [built for _, built in actual] == expected
    missing_dollar = ('update.xp3', 'intro.scn', custom_source, {body: '译文'}, {})
    rejects(lambda: list(map_scene_tasks(build_with_literal_dollar,
                                         [custom_jobs[0], missing_dollar], 2)))
rejects(lambda: component.build_scene_task(custom_jobs[0]))

# A simulated executor keeps the queue checks deterministic, without worker timing.
with patch.object(parallel.os, 'process_cpu_count', return_value=2, create=True), \
        patch.object(parallel, 'MAX_INPUT_BYTES', 8), \
        patch.object(concurrent.futures, 'InterpreterPoolExecutor', create=True) as factory:
    executor = factory.return_value.__enter__.return_value
    pending = {}

    def submit(_, task):
        name, size = task[1], len(task[2])
        assert len(pending) < 4
        assert not pending or sum(pending.values()) + size <= 8
        pending[name] = size

        def complete():
            del pending[name]
            return name

        return Mock(result=Mock(side_effect=complete))

    executor.submit.side_effect = submit
    for sizes, queued_before_first in [([1, 1, 1, 1, 1, 1], 4), ([3, 3, 3, 9, 1], 2)]:
        executor.submit.reset_mock()
        jobs = [('base.xp3', i, bytes(size)) for i, size in enumerate(sizes)]
        ordered = map_scene_tasks(str, iter(jobs), len(jobs))
        assert next(ordered) == 0 and executor.submit.call_count == queued_before_first
        assert list(ordered) == list(range(1, len(jobs)))
        assert not pending

# Partial mode isolates unknown controls and inconsistent caches to their message.
for bad_message, bad_cache in [('Unmatched[', 'Unmatched['), ('Original', 'different-cache')]:
    tree = dict(scenes=[dict(title='Opening', texts=[
        ['internal-id', [['Alice', bad_message, len(bad_cache), bad_cache, bad_cache]], None, None, None],
        ['internal-id', [[None, 'Good', 4, 'Good', 'Good']], None, None, None]])])
    raw = psb(tree)
    rejects(lambda: component.SceneText(raw))
    partial = component.SceneText(raw, allow_partial=True)
    assert len(partial.skipped_fields) == 1
    path = 'scenes/0/texts/1/1/0/1'
    first = partial.records[0]
    expected_original = component.scn.fingerprint(partial.p, {partial.records[1]['message'],
        *partial.records[1]['caches'], partial.records[1]['length']})
    rebuilt = component.SceneText(partial.build({path: '中文'}), allow_partial=True)
    assert len(rebuilt.skipped_fields) == 1
    assert component.scn.fingerprint(rebuilt.p, {rebuilt.records[1]['message'],
        *rebuilt.records[1]['caches'], rebuilt.records[1]['length']}) == expected_original
    assert rebuilt.p.text(rebuilt.locate(first['message'])[0]) == bad_message
    assert rebuilt.p.text(rebuilt.locate(first['message'][:-1] + (3,))[0]) == bad_cache
    named = component.SceneText(partial.build({'scenes/0/texts/0/1/0/0': '爱丽丝'}), allow_partial=True)
    assert named.p.text(named.locate(first['message'])[0]) == bad_message
    assert named.p.text(named.locate(first['message'][:-1] + (3,))[0]) == bad_cache
    rejects(lambda: partial.build({'scenes/0/texts/0/1/0/1': 'uncertain body'}))
import tempfile

with tempfile.TemporaryDirectory() as directory:
    path = Path(directory) / 'sample.scn'
    path.write_bytes(psb(dict(scenes=[dict(title='Opening', texts=[
        ['id', [[None, 'Original', 8, 'Original', 'Original']], None, None, None]])])))
    request = dict(operation='verify', input=str(path))
    result = component.main(request)
    assert result['success'] and all(result[key] == 'passed' for key in (
        'parseStatus', 'roundtripStatus', 'translationStatus'))
    patch = component.scn.patch
    component.scn.patch = lambda *args: (b'changed original', {})
    try:
        result = component.main(request)
        assert not result['success'] and result['parseStatus'] == 'passed'
        assert result['roundtripStatus'] == 'failed' and result['translationStatus'] == 'not-run'
    finally:
        component.scn.patch = patch
    build = component.SceneText.build
    def fail_build(*args):
        raise ValueError('sample writer rejected the translation')
    component.SceneText.build = fail_build
    try:
        result = component.main(request)
        assert not result['success'] and result['parseStatus'] == 'passed'
        assert result['roundtripStatus'] == 'passed' and result['translationStatus'] == 'failed'
    finally:
        component.SceneText.build = build
    assert path.read_bytes() == psb(dict(scenes=[dict(title='Opening', texts=[
        ['id', [[None, 'Original', 8, 'Original', 'Original']], None, None, None]])]))
    path.write_bytes(psb(dict(scenes=[dict(texts=[row, row], selects=[dict(text='Continue')])])))
    result = component.main(request)
    assert result['translationStatus'] == 'passed', result
    assert result['trialPaths'] == ['scenes/0/texts/0/1/0/1', 'scenes/0/selects/0/text']
print('scn-component-ok')
