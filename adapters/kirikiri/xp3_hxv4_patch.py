"""Selective SCN edits for an authenticated Hxv4 archive with an append-only writer."""
import shutil
import struct
import zlib
from pathlib import Path

from python.archives.kirikiri_hxv4 import read_index
from python.archives.kirikiri_hxv4_payload import Cipher, read_member

if __package__ == "adapters.kirikiri":
    from ..components.patch_locations import patch_locations
    from . import xp3_adler as xp3
    from .kirikiri_scn_text import SceneText
elif __package__:
    from . import xp3_adler as xp3
    from .kirikiri_scn_text import SceneText
    from .patch_locations import patch_locations
else:
    import xp3_adler as xp3
    from kirikiri_scn_text import SceneText
    from patch_locations import patch_locations


def _selected_changes(stream, entries, cipher, archive, rows, translations, unit_for_field, scene_type):
    wanted = {}
    for row in rows:
        member, separator, path = row['locator'].partition('/')
        fields = wanted.setdefault(member, {})
        if not separator or not path or path in fields:
            return None
        fields[path] = row

    changes = {}
    seen = set()
    retained = 0
    for entry in entries:
        member = str(entry.get('id', ''))
        if member not in wanted:
            continue
        if member in seen or 'id' not in entry:
            return None
        seen.add(member)
        try:
            data = read_member(stream, entry, cipher)
            if not data.startswith(b'PSB\0'):
                return None
            scene = scene_type(data)
        except (ValueError, KeyError, IndexError, struct.error):
            return None
        edits = {}
        for field in scene.fields:
            path = field[0]
            row = wanted[member].get(path)
            if row is None:
                continue
            unit = unit_for_field(archive, entry, field)
            if not unit or path in edits or any(
                unit.get(key) != row[key] for key in ('id', 'resourcePath', 'locator', 'sourceText')
            ):
                return None
            edits[path] = translations[row['id']]
        if edits.keys() != wanted[member].keys():
            return None
        rebuilt = scene.build(edits)
        if rebuilt is not None:
            retained += len(rebuilt)
            if retained > 32 << 20:
                return None
            changes[entry['alias']] = (entry, rebuilt)
    return changes if seen == wanted.keys() else None


def _compare_range(source, output, start, stop):
    source.seek(start)
    output.seek(start)
    while start < stop:
        count = min(1 << 20, stop - start)
        chunk = source.read(count)
        if len(chunk) != count or output.read(count) != chunk:
            raise ValueError('original Hxv4 archive bytes changed')
        start += count


def _fixed_record(tag, body, changes):
    """Mask only the size, segment list and checksum of selected file records."""
    if tag != b'File':
        return body
    fields = list(xp3._chunks(body))
    info = dict(fields)[b'info']
    units, = struct.unpack_from('<H', info, 20)
    alias = info[22:22 + 2 * units].decode('utf-16le')
    if alias not in changes:
        return body
    fixed = {b'info': info[:4] + info[20:], b'segm': b'', b'adlr': b''}
    if any(sum(tag == key for tag, _ in fields) != 1 for key in fixed):
        raise ValueError('ambiguous Hxv4 file record')
    return [(key, fixed.get(key, value)) for key, value in fields]


def _verify(source, output, keys, cipher, changes):
    size = source.seek(0, 2)
    if not changes:
        if output.seek(0, 2) != size:
            raise ValueError('unchanged Hxv4 archive size mismatch')
        _compare_range(source, output, 0, size)
        return

    old, _, old_header_end, _, _ = xp3.read_index_data(source)
    new, out_size, header_end, index_at, index_end = xp3.read_index_data(output)
    if header_end != old_header_end:
        raise ValueError('Hxv4 archive index pointer moved')
    pointer = header_end - 8
    _compare_range(source, output, 0, pointer)
    _compare_range(source, output, pointer + 8, size)
    for (tag, body), (new_tag, new_body) in zip(xp3._chunks(old), xp3._chunks(new), strict=True):
        if tag != new_tag or _fixed_record(tag, body, changes) != _fixed_record(tag, new_body, changes):
            raise ValueError('Hxv4 index changed outside the selected member fields')

    appended = []
    found = set()
    for entry in read_index(output, keys)['files']:
        change = changes.get(entry['alias'])
        if change is None:
            continue
        original, expected = change
        if entry['id'] != original['id'] or read_member(output, entry, cipher) != expected:
            raise ValueError('Hxv4 scene readback mismatch')
        found.add(entry['alias'])
        appended.extend((offset, packed) for _, offset, _, packed in entry['segments'])
    end = size
    for offset, packed in sorted(appended):
        if offset != end:
            raise ValueError('unexpected Hxv4 segment location')
        end += packed
    if found != changes.keys() or end != index_at or index_end != out_size:
        raise ValueError('incomplete Hxv4 edits or unexpected archive tail')


def patch_scene_archive(request, archive, translations, keys, unit_for_field, rebuild, *, scene_type=SceneText):
    """Use one archive's numeric member ID / SCN field locators and its verified append writer.

    keys are derived from the confirmed executable without loading all scenes. rebuild takes
    (original_path, output_path, keys, {alias: (entry, plaintext)}). The caller handles
    companions and selects the complete path for other edits to the same archive.
    """
    rows = patch_locations(request, translations)
    if not rows or rows.keys() != {archive} or request.get('buildMode', 'replace') != 'replace':
        return False
    source_path = Path(request['sourceDirectory']) / archive
    output_path = Path(request['outputDirectory']) / archive
    cipher = Cipher(keys)
    with source_path.open('rb') as source:
        try:
            xp3.read_index_data(source)
            entries = read_index(source, keys)['files']
        except (ValueError, KeyError, IndexError, struct.error, zlib.error):
            return False
        changes = _selected_changes(source, entries, cipher, archive, rows[archive],
                                    translations, unit_for_field, scene_type)
        if changes is None:
            return False
        if request['operation'] == 'validate':
            if archive not in request['outputFiles']:
                raise ValueError('missing Hxv4 scene archive')
            with output_path.open('rb') as output:
                _verify(source, output, keys, cipher, changes)
        else:
            output_path.parent.mkdir(parents=True, exist_ok=True)
            if changes:
                rebuild(source_path, output_path, keys, changes)
            else:
                shutil.copyfile(source_path, output_path)
    return True
