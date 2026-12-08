"""Visible SCN fields over the pinned GalTransl PSB/SCN reader and writer.

Requires python.engines.kirikiri_{psb,scn} from tools/engine-reference.json.
This layer selects fields and exposes stable semantic locators; it does not
decrypt XP3, choose archive precedence, or establish runtime/font support.
"""
import json
from pathlib import Path
import re
import struct
import sys
import zlib

from python.engines.kirikiri_psb import Psb
from python.engines import kirikiri_scn as scn

_CONTROL_TOKEN = re.compile(
    r'\\\[[^\[\]\\%#$\r\n]*\]|\[[^\[\]\r\n]*\]|\\[A-Za-z]|%[^%;]*;|%r|'
    + scn.COLOR + '|' + scn.VARIABLE
)


def _install_literal_closing_bracket_fallback():
    original = scn.controls
    if getattr(original, '_gamel10n_literal_closing_bracket', False):
        return

    def controls(text):
        try:
            return original(text)
        except ValueError:
            if ']' not in text:
                raise
            # Unmatched ']' outside valid inline controls is kept verbatim by
            # save_message/visible_length (common author typo for Japanese '」').
            # Mask only those gaps so original() still rejects '[', '\', '%', '#', '$', NUL, CR.
            parts = []
            pos = 0
            changed = False
            for match in _CONTROL_TOKEN.finditer(text):
                gap = text[pos:match.start()]
                if ']' in gap:
                    gap = gap.replace(']', ' ')
                    changed = True
                parts.append(gap)
                parts.append(match.group())
                pos = match.end()
            tail = text[pos:]
            if ']' in tail:
                tail = tail.replace(']', ' ')
                changed = True
            parts.append(tail)
            if not changed:
                raise
            return original(''.join(parts))

    controls._gamel10n_literal_closing_bracket = True
    scn.controls = controls


_install_literal_closing_bracket_fallback()


def tokens(text):
    """Protect SCN controls, including the on-disk spelling of line breaks."""
    return list(dict.fromkeys(scn.controls(text.replace('\\n', '\n'))
                              + re.findall(r'\\n', text)))


class _SceneEdits:
    """Collect the scalar edits prepared by the pinned SCN writer."""

    def patch(self, edits):
        return edits


def _compact_string_offsets(psb):
    offsets, _ = psb.read_array(psb.strings_at)
    position = psb.pool_at
    for offset in offsets:
        if psb.pool_at + offset != position:
            return None
        position = psb.data.index(b'\0', position, psb.pool_end) + 1
    if position != psb.pool_end:
        return None
    return offsets


class _SceneReadback:
    """Verify an append-only string pool and the write's exact scalar routes."""

    def __init__(self, source, data, original_offsets):
        self.source = source
        self.data = data
        length, names, strings, pool, chunks, lengths, end, root = struct.unpack_from('<8I', data, 8)
        if not (data[:8] == source.data[:8] and length == source.header[0]
                and names == source.header_size <= root < strings < pool <= chunks < lengths < end == len(data)
                and data[names:root] == source.data[names:source.root_at]
                and data[chunks:] == source.data[source.pool_end:]):
            self.invalid()
        if source.version == 3 and struct.unpack_from('<I', data, 40)[0] != zlib.adler32(data[8:40]):
            self.invalid()
        self.root = root
        self.strings = strings
        self.pool = pool
        self.pool_end = chunks
        self.offsets, index_end = self.array(strings, pool)
        self.original_count = len(original_offsets)
        self.appended_ids = set()
        old_pool = source.data[source.pool_at:source.pool_end]
        if not (index_end == pool and self.offsets[:self.original_count] == tuple(original_offsets)
                and data[pool:pool + len(old_pool)] == old_pool):
            self.invalid()
        position = pool + len(old_pool)
        for offset in self.offsets[self.original_count:]:
            if pool + offset != position:
                self.invalid()
            position = data.index(b'\0', position, chunks) + 1
        if position != chunks:
            self.invalid()

    @staticmethod
    def invalid():
        raise ValueError('SCN rebuild changed data outside the selected fields and their derived values')

    def array(self, at, limit):
        if at >= limit:
            self.invalid()
        count_width = self.data[at] - 12
        width_at = at + 1 + count_width
        if not 1 <= count_width <= 4 or width_at >= limit:
            self.invalid()
        count = int.from_bytes(self.data[at + 1:width_at], 'little')
        width = self.data[width_at] - 12
        start = width_at + 1
        end = start + width * count
        if not 1 <= width <= 4 or count > 2_000_000 or end > limit:
            self.invalid()
        if width == 3:
            return tuple(int.from_bytes(self.data[i:i + width], 'little')
                         for i in range(start, end, width)), end
        types = {1: 'B', 2: 'H', 4: 'I'}
        return struct.unpack_from(f'<{count}{types[width]}', self.data, start), end

    def check_scalar(self, expected, start, end):
        tag = self.data[start]
        if isinstance(expected, str):
            if not 21 <= tag <= 24 or end - start != tag - 19:
                self.invalid()
            index = int.from_bytes(self.data[start + 1:end], 'little')
            if index >= len(self.offsets):
                self.invalid()
            position = self.pool + self.offsets[index]
            encoded = expected.encode('utf-8') + b'\0'
            if position + len(encoded) > self.pool_end or not self.data.startswith(encoded, position):
                self.invalid()
            if index >= self.original_count:
                self.appended_ids.add(index)
        elif tag == 4:
            if expected != 0 or end - start != 1:
                self.invalid()
        elif not (5 <= tag <= 12 and end - start == tag - 3
                  and int.from_bytes(self.data[start + 1:end], 'little', signed=True) == expected):
            self.invalid()

    def check(self, edits):
        prefixes = {path[:depth] for path in edits for depth in range(len(path))}
        original = self.source.data

        def compare(node, path, start, end):
            if not self.root <= start < end <= self.strings:
                self.invalid()
            if path in edits:
                self.check_scalar(edits[path], start, end)
                return
            if path not in prefixes:
                if original[node.pos:node.end] != self.data[start:end]:
                    self.invalid()
                return
            if self.data[start] != node.tag or node.tag not in (32, 33):
                self.invalid()
            at = start + 1
            if node.tag == 33:
                keys, at = self.array(at, end)
                if keys != tuple(key for key, _ in node.value):
                    self.invalid()
                children = [child for _, child in node.value]
            else:
                children = node.value
            offsets, base = self.array(at, end)
            if len(offsets) != len(children) or not offsets or min(offsets) != 0:
                self.invalid()
            starts = [base + offset for offset in offsets]
            boundaries = sorted(set(starts))
            if boundaries[-1] >= end:
                self.invalid()
            stops = dict(zip(boundaries, [*boundaries[1:], end]))
            for index, (child, child_start) in enumerate(zip(children, starts)):
                compare(child, path + (index,), child_start, stops[child_start])

        compare(self.source.root, (), self.root, self.strings)
        if len(self.appended_ids) != len(self.offsets) - self.original_count:
            self.invalid()


class SceneText:
    """One explicit language slot; internal speaker IDs are context by default.

    fields contains (semantic_path, original_text, kind, PSB_node). Body/name
    locators follow the original tree, so omitting derived caches never shifts
    visible IDs. Strict mode rejects unknown layouts, controls or cache rules;
    explicit partial mode reports and preserves unsupported message fields.
    """
    @classmethod
    def try_open(cls, data, language_index=0, *, speaker_name=False, allow_partial=False):
        """Open a scene from plain PSB bytes, or return None for a valid non-scene."""
        psb = Psb(data)
        if psb.root.tag != 33 or 'scenes' not in scn.fields(psb, psb.root, ()):
            return None
        return cls(psb, language_index, speaker_name=speaker_name, allow_partial=allow_partial)

    def __init__(self, data, language_index=0, *, speaker_name=False, allow_partial=False):
        self.p = data if isinstance(data, Psb) else Psb(data)
        self.language_index = language_index
        self.speaker_name = speaker_name
        self.allow_partial = allow_partial
        self.skipped_fields = {}
        if allow_partial:
            self.records, self.strict_issue = scn.writable_records(self.p, language_index, speaker_name=speaker_name)
        else:
            self.records = scn.records(self.p, language_index, speaker_name=speaker_name)
            self.strict_issue = None
        self.fields = []
        self.routes = {}
        self.derived_paths = set()
        scenes = scn.fields(self.p, self.p.root, ())['scenes']
        by_scene = {}
        for record in self.records:
            if not allow_partial:
                try:
                    scn.controls(record['row']['message'])
                except ValueError as error:
                    raise ValueError(f"SCN scene={record['scene']}, text={record['index']}: {error}") from error
            by_scene.setdefault(record['scene'], []).append(record)
            for path in record['caches']:
                self.derived_paths.add(self.locate(path)[1])
        for index, (node, route) in enumerate(scn.list_nodes(scenes)):
            scene = scn.fields(self.p, node, route)
            if 'title' in scene and 21 <= scene['title'][0].tag <= 24:
                self.add(scene['title'][1], 'ui')
            for record in by_scene.get(index, []):
                if record['name'] is not None:
                    self.add(record['name'], 'name')
                if allow_partial and (record.get('non_writable') or record.get('opaque')):
                    self.skipped_fields[self.locate(record['message'])[1]] = (
                        record.get('non_writable') or 'SCN derived fields do not match the supported layout')
                else:
                    self.add(record['message'], 'choice' if record['kind'] == 'choice' else 'dialogue')

    def locate(self, route):
        node = self.p.root
        parts = []
        for index in route:
            if node.tag == 33:
                key, node = node.value[index]
                parts.append(self.p.keys[key].replace('~', '~0').replace('/', '~1'))
            elif node.tag == 32:
                parts.append(str(index))
                node = node.value[index]
            else:
                raise ValueError('SCN path traverses a scalar')
        return node, '/'.join(parts)

    def add(self, route, kind):
        node, path = self.locate(route)
        text = self.p.text(node)
        if not text.strip():
            return
        if path in self.routes:
            raise ValueError('duplicate SCN field: ' + path)
        self.routes[path] = route
        self.fields.append((path, text, kind, node))

    def route(self, path):
        return self.routes[path]

    def build(self, translations):
        if not isinstance(translations, dict) or set(translations) - self.routes.keys():
            raise ValueError('unknown SCN field; derived speech/search text is not independently translatable')
        original = {path: text for path, text, _, _ in self.fields}
        for text in translations.values():
            if not isinstance(text, str) or '\0' in text:
                raise ValueError('invalid SCN translation')
        changed = {self.routes[path]: text for path, text in translations.items() if text != original[path]}
        if not changed:
            return None
        selected, rows = [], []
        allowed = set(changed)
        semantic_paths = set()
        for record in self.records:
            semantic_paths.add(record['message'])
            if record['name'] is not None:
                semantic_paths.add(record['name'])
            if record['message'] not in changed and record['name'] not in changed:
                continue
            row = dict(record['row'])
            selected.append(record)
            rows.append(row)
            if record['message'] in changed:
                row['message'] = changed[record['message']].replace('\\n', '\n')
                allowed.update(record['caches'])
                if 'length' in record:
                    allowed.add(record['length'])
            if record['name'] is not None:
                if record['name'] in changed:
                    row['name'] = changed[record['name']]
        # Scene titles are not part of the upstream message/choice table.
        titles = {path: text for path, text in changed.items() if path not in semantic_paths}
        edits, _ = scn.patch(_SceneEdits(), selected, rows)
        edits.update(titles)
        if any(not value.strip() or edits.get(path) != value for path, value in changed.items()):
            raise ValueError('SCN re-extraction changed a translated or untouched field')
        # The pinned writer can propose an unchanged message when only its name changes.
        effective = {}
        for path, value in edits.items():
            node, _ = self.locate(path)
            if isinstance(value, str):
                previous = self.p.text(node)
            else:
                previous = 0 if node.tag == 4 else node.value
            if previous != value:
                effective[path] = value
        if effective.keys() - allowed:
            raise ValueError('SCN edit plan changed data outside the selected fields and their derived values')
        rebuilt = self.p.patch(effective)
        offsets = _compact_string_offsets(self.p)
        if offsets is not None:
            try:
                _SceneReadback(self.p, rebuilt, offsets).check(effective)
            except (IndexError, struct.error) as error:
                raise ValueError('Invalid SCN readback') from error
            return rebuilt
        after = SceneText(rebuilt, self.language_index, speaker_name=self.speaker_name,
                          allow_partial=self.allow_partial)
        expected = original | translations
        if {path: text for path, text, _, _ in after.fields} != expected:
            raise ValueError('SCN re-extraction changed a translated or untouched field')
        if scn.fingerprint(self.p, allowed) != scn.fingerprint(after.p, allowed):
            raise ValueError('SCN rebuild changed data outside the selected fields and their derived values')
        return rebuilt


def build_scene_task(task):
    """Build one selected scene from (volume, member, bytes, edits, scene_options).

    Edits map the scene's semantic paths to translations. Use the same parser
    options as extraction. The result preserves the volume and member names.
    A worker that uses custom parser rules should initialize them before calling
    this function.
    """
    volume, member, data, edits, scene_options = task
    scene = SceneText(data, **scene_options)
    return volume, member, scene.build(edits)


def main(request=None):
    """Bounded JSON CLI; sample checks report each completed stage independently."""
    request = json.load(sys.stdin) if request is None else request
    operation = request.get('operation', 'inspect')
    if operation not in ('inspect', 'verify', 'build'):
        raise ValueError('operation must be inspect, verify or build')
    path = Path(request['input'])
    if path.stat().st_size > 32 << 20:
        raise ValueError('SCN input exceeds 32 MiB')
    data = path.read_bytes()
    if operation == 'verify':
        result = dict(success=False, stage='parse', parseStatus='failed', roundtripStatus='not-run',
                      translationStatus='not-run', fieldCount=0, changedTextVerified=False,
                      samples=[], runtimeStatus='not-tested')
        try:
            scene = SceneText(data, request.get('languageIndex', 0), speaker_name=request.get('speakerName', False))
            result.update(parseStatus='passed', fieldCount=len(scene.fields),
                          derivedCacheCount=len(scene.derived_paths),
                          kinds={kind: sum(field[2] == kind for field in scene.fields)
                                 for kind in sorted({field[2] for field in scene.fields})},
                          samples=[dict(path=p, text=t[:120], kind=k) for p, t, k, _ in scene.fields[:2]])
            if request.get('checkRoundtrip', True):
                result.update(stage='original-roundtrip', roundtripStatus='failed')
                same, _ = scn.patch(scene.p, scene.records, [dict(record['row']) for record in scene.records])
                if same != data:
                    raise ValueError('SCN original-byte roundtrip failed')
                result.update(roundtripStatus='passed', originalByteIdentical=True)
            else:
                result['roundtripStatus'] = 'skipped'
            if request.get('checkTranslation', True):
                result.update(stage='translation-readback', translationStatus='inconclusive')
                trials = {}
                for path, text, kind, _ in scene.fields:
                    if kind in ('dialogue', 'choice') and kind not in trials:
                        trials[kind] = (path, text + '翻译验证')
                    if len(trials) == 2:
                        break
                if trials:
                    result['translationStatus'] = 'failed'
                    translations = dict(trials.values())
                    scene.build(translations)
                    result.update(translationStatus='passed', changedTextVerified=True,
                                  trialPath=next(iter(translations)), trialPaths=list(translations))
            else:
                result['translationStatus'] = 'skipped'
            result.update(success=True, stage='complete')
        except (ValueError, IndexError, KeyError, UnicodeError, struct.error) as error:
            result.update(error=type(error).__name__ + ': ' + str(error),
                          diagnostic=dict(errorType='struct.error' if isinstance(error, struct.error) else type(error).__name__))
        return result
    scene = SceneText(data, request.get('languageIndex', 0), speaker_name=request.get('speakerName', False))
    result = dict(success=True, fieldCount=len(scene.fields), derivedCacheCount=len(scene.derived_paths),
                  kinds={kind: sum(field[2] == kind for field in scene.fields)
                         for kind in sorted({field[2] for field in scene.fields})}, runtimeStatus='not-tested')
    result['samples'] = [dict(path=p, text=t[:160], kind=k) for p, t, k, _ in scene.fields[:4]]
    if operation == 'build':
        output = Path(request['outputFile'])
        if output.resolve() == path.resolve():
            raise ValueError('SCN output must differ from the input')
        rebuilt = scene.build(request.get('translations', {}))
        # Exclusive creation avoids overwriting either a source or prior output.
        with output.open('xb') as stream:
            stream.write(data if rebuilt is None else rebuilt)
        result.update(outputFile=str(output), byteIdentical=rebuilt is None)
    return result


if __name__ == '__main__':
    try:
        result = main()
        print(json.dumps(result, ensure_ascii=True))
        if not result.get('success', False):
            raise SystemExit(1)
    except Exception as error:
        print(json.dumps(dict(success=False, error=type(error).__name__ + ': ' + str(error)), ensure_ascii=True))
        raise SystemExit(1)
