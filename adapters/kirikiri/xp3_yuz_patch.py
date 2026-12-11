"""Replace-mode build and readback for append-only Yuz CX scene volumes."""
from contextlib import nullcontext
from collections import Counter
import shutil
import struct
import tempfile
import zlib
from pathlib import Path

if __package__ == "adapters.kirikiri":
    from ..components.member_readback import build_readback, expected_members, record_members, verify_member
    from ..components.patch_locations import patch_locations
else:
    from .member_readback import build_readback, expected_members, record_members, verify_member
    from .patch_locations import patch_locations
from .xp3_yuz import Cipher, SceneText, _archive_index, read_scene, xp3


class _FullBuildRequired(Exception):
    pass


def _tables(records):
    return b''.join(tag + struct.pack('<Q', len(body)) + body for tag, body in records)


def _check_name_mapping(index, checksums):
    # The reader can resolve a rewritten scene only if its new checksum has one name.
    updates = {index.name_positions[name]: checksum for name, checksum in checksums.items()}
    counts = Counter(updates.get(i, struct.unpack_from('<I', body)[0])
                     for i, (_, body) in enumerate(index.names))
    if any(counts[checksum] != 1 for checksum in checksums.values()):
        raise _FullBuildRequired('translated scene checksum does not identify a unique Yuz member')


def _known_file_sections(index, name):
    record = index.records[index.file_positions[name]][1]
    return all(tag in (b'info', b'adlr', b'segm', b'time') for tag, _ in xp3._chunks(record))


def _replace_record(index, records, names, entry):
    position = index.file_positions[entry.name]
    fields = []
    for tag, body in xp3._chunks(index.records[position][1]):
        if tag == b'info':
            body = body[:4] + struct.pack('<QQ', entry.raw_size, entry.packed_size) + body[20:]
        elif tag == b'segm':
            body = b''.join(struct.pack('<IQQQ', s.flag, s.offset, s.raw_size, s.packed_size)
                            for s in entry.segments)
        elif tag == b'adlr':
            body = struct.pack('<I', entry.adler32)
        fields.append((tag, body))
    records[position] = (b'File', _tables(fields))
    position = index.name_positions[entry.name]
    names[position] = (b'hnfn', struct.pack('<I', entry.adler32) + names[position][1][4:])


def _append_scenes(source, output, index, changes, cipher):
    source.seek(0)
    shutil.copyfileobj(source, output, 1 << 20)
    records, names = index.records.copy(), index.names.copy()
    checksums = {}
    for name, data in changes:
        original = index.entries[name]
        checksum = zlib.adler32(data)
        checksums[name] = checksum
        packed = zlib.compress(cipher.transform(data, checksum) if original.protected else data)
        segment = xp3.Segment(1, output.tell(), len(data), len(packed))
        output.write(packed)
        _replace_record(index, records, names, xp3.Entry(name, original.flags, len(data),
                        len(packed), checksum, (segment,)))
    if output.tell() == index.size:
        return
    _check_name_mapping(index, checksums)
    raw = _tables(names)
    packed = cipher.names_payload(zlib.compress(raw))
    records[index.section_position] = (b'yuz:', struct.pack('<QII', output.tell(), len(raw), len(packed)))
    output.write(packed)
    offset = output.tell()
    raw = _tables(records)
    packed = zlib.compress(raw)
    if max(len(raw), len(packed)) > xp3.MAX_INDEX:
        raise ValueError('rebuilt XP3 index exceeds budget')
    output.write(b'\x01' + struct.pack('<QQ', len(packed), len(raw)) + packed)
    output.seek(index.pointer)
    output.write(struct.pack('<Q', offset))


def _compare_range(source, output, start, stop):
    source.seek(start)
    output.seek(start)
    while start < stop:
        count = min(1 << 20, stop - start)
        data = source.read(count)
        if len(data) != count or output.read(count) != data:
            raise ValueError('original XP3 bytes changed outside the active index pointer')
        start += count


def _verify_scenes(source, output, original, changes, cipher, *, digests=False):
    try:
        actual = _archive_index(output, cipher)
    except ValueError:
        # Fall back only for ambiguity predicted from the source and translations.
        # A damaged output from a supported edit must fail validation.
        if not digests:
            _check_name_mapping(original, {name: zlib.adler32(data) for name, data in changes})
        raise
    if (actual.pointer != original.pointer or actual.file_positions != original.file_positions
            or actual.name_positions != original.name_positions or actual.section_position != original.section_position):
        raise ValueError('Yuz scene identities or archive layout changed')
    records, names = original.records.copy(), original.names.copy()
    end = original.size
    for name, expected in changes:
        entry = actual.entries[name]
        data = read_scene(output, entry, cipher)
        if entry.flags != original.entries[name].flags:
            raise ValueError(f'SCN flags changed: {name}')
        if digests:
            verify_member(name, data, expected)
        elif data != expected:
            raise ValueError(f'SCN readback mismatch: {name}')
        for segment in entry.segments:
            if segment.offset != end:
                raise ValueError('changed XP3 member is outside the appended segments')
            end += segment.packed_size
        _replace_record(original, records, names, entry)
    if end == original.size:
        if actual.size != original.size:
            raise ValueError('unchanged XP3 size mismatch')
        _compare_range(source, output, 0, original.size)
        return
    section = actual.records[actual.section_position]
    offset, _, packed = struct.unpack('<QII', section[1])
    if offset != end or offset + packed != actual.index_start or actual.index_end != actual.size:
        raise ValueError('unexpected appended XP3 name table or index range')
    records[original.section_position] = section
    if records != actual.records or names != actual.names:
        raise ValueError('XP3 file records or name mappings changed outside selected scenes')
    _compare_range(source, output, 0, original.pointer)
    _compare_range(source, output, original.pointer + 8, original.size)


def _translated_scenes(source, index, owners, volume, translations, seen, unit_for_field, scene_type, cipher):
    if not translations:
        return
    known_index = all(tag in (b'File', b'yuz:') for tag, _ in index.records)
    for name, entry in index.entries.items():
        if owners[name.lower()] != (volume, name):
            continue
        scene = scene_type(read_scene(source, entry, cipher))
        edits = {}
        for field in scene.fields:
            unit = unit_for_field(volume, name, field)
            if unit is None or unit['id'] not in translations:
                continue
            key = unit['id']
            if key in seen:
                raise ValueError(f'duplicate selected text identity: {key}')
            seen.add(key)
            if translations[key] != field[1]:
                edits[field[0]] = translations[key]
        if edits:
            if not known_index or not _known_file_sections(index, name):
                raise ValueError(f'unsupported Yuz index extension for translated scene: {name}')
            yield name, scene.build(edits)


def write_scene_volumes(request, volumes, translations, unit_for_field, *, scene_type=SceneText):
    """Full writer for replace-mode SCN volumes ordered by increasing load priority.

    Return the optional build response fields. The adapter handles companion resources.
    scene_type.build must verify translated and preserved fields before returning plaintext.
    """
    volumes = list(volumes)
    root, out = Path(request['sourceDirectory']), Path(request['outputDirectory'])
    verifying = request['operation'] == 'validate'
    if (request['operation'] not in ('build', 'validate') or len(set(volumes)) != len(volumes)
            or set(volumes) - set(request['resourceFiles'])
            or request.get('buildMode', 'replace') != 'replace'):
        raise ValueError('invalid Yuz scene volume selection')
    if verifying and set(volumes) - set(request['outputFiles']):
        raise ValueError('build omitted a scene volume')
    cipher = Cipher()
    indexes, owners = {}, {}
    for volume in volumes:
        with (root / volume).open('rb') as source:
            index = _archive_index(source, cipher)
        indexes[volume] = index
        for name in index.entries:
            key = name.lower()
            if key in owners and owners[key][0] == volume:
                raise ValueError('ambiguous Yuz scene identity within a volume')
            owners[key] = (volume, name)

    expected = expected_members(request, translations, volumes) if verifying else None
    recorded = {volume: {} for volume in volumes}
    seen = set()
    for volume, index in indexes.items():
        target = out / volume
        with (root / volume).open('rb') as source:
            if expected is not None:
                members = expected[volume]
                if any(owners.get(name.lower()) != (volume, name) for name in members):
                    raise ValueError('recorded Yuz scene does not belong to the effective volume')
                ordered = sorted(members, key=index.file_positions.__getitem__)
                with target.open('rb') as output:
                    changes = ((name, members[name]) for name in ordered)
                    _verify_scenes(source, output, index, changes, cipher, digests=True)
                continue
            changes = _translated_scenes(source, index, owners, volume, translations, seen,
                                        unit_for_field, scene_type, cipher)
            if verifying:
                with target.open('rb') as output:
                    _verify_scenes(source, output, index, changes, cipher)
            else:
                target.parent.mkdir(parents=True, exist_ok=True)
                with target.open('wb') as output:
                    _append_scenes(source, output, index, record_members(changes, recorded[volume]), cipher)
    if expected is None and seen != translations.keys():
        raise ValueError('translation ID does not belong to the effective scenes')
    return {} if verifying else build_readback(request, translations, recorded)


def _changed_scenes(source, index, groups, volume, translations, unit_for_field, scene_type, cipher):
    for member in sorted(groups, key=index.file_positions.__getitem__):
        try:
            scene = scene_type(read_scene(source, index.entries[member], cipher))
        except ValueError as error:
            raise _FullBuildRequired() from error
        rows = groups[member]
        edits = {}
        for field in scene.fields:
            path = field[0]
            if path in rows:
                row = rows[path]
                actual = unit_for_field(volume, member, field)
                if any(actual[key] != row[key] for key in ('id', 'resourcePath', 'locator', 'sourceText')):
                    raise _FullBuildRequired()
                edits[path] = translations[row['id']]
        if edits.keys() != rows.keys():
            raise _FullBuildRequired()
        data = scene.build(edits)
        if data is not None:
            yield member, data


def patch_scene_volumes(request, volumes, translations, unit_for_field, *, scene_type=SceneText):
    """Handle only the given SCN volumes, in increasing engine priority. False selects the full adapter.

    unit_for_field is the adapter's extraction function for (volume, member, field).
    The caller retains its companion, font, launch and validation handling. Use the full
    path if a second writer also changes a selected volume or depends on its text layout.
    """
    rows = patch_locations(request, translations)
    volumes = tuple(volumes)
    if (not rows or request.get('buildMode', 'replace') != 'replace' or rows.keys() - set(volumes)
            or len(set(volumes)) != len(volumes) or set(volumes) - set(request['resourceFiles'])):
        return False
    groups = {}
    for volume, selected in rows.items():
        for row in selected:
            member, separator, field = row['locator'].partition(':')
            fields = groups.setdefault(volume, {}).setdefault(member, {})
            if not separator or not field or field in fields:
                return False
            fields[field] = row

    source_root, output_root = Path(request['sourceDirectory']), Path(request['outputDirectory'])
    verifying = request['operation'] == 'validate'
    if verifying and set(volumes) - set(request['outputFiles']):
        raise ValueError('build omitted a scene volume')
    cipher = Cipher()
    wanted = {name.lower() for members in groups.values() for name in members}
    owners, indexes = {}, {}
    for volume in volumes:
        with (source_root / volume).open('rb') as source:
            try:
                index = _archive_index(source, cipher, retain_records=volume in groups)
            except ValueError:
                return False
        matched = set()
        for name in index.entries:
            key = name.lower()
            if key in wanted:
                if key in matched:
                    return False
                matched.add(key)
                owners[key] = (volume, name)
        if volume in groups:
            if any(tag not in (b'File', b'yuz:') for tag, _ in index.records):
                return False
            for name in groups[volume].keys() & index.entries.keys():
                if not _known_file_sections(index, name):
                    return False
            indexes[volume] = index
    if any(owners.get(name.lower()) != (volume, name) for volume in groups for name in groups[volume]):
        return False

    # A stale field in a later volume must leave no partial outputs for the full builder.
    with (nullcontext(output_root) if verifying else tempfile.TemporaryDirectory(dir=output_root)) as scratch:
        for volume in volumes:
            target = Path(scratch) / volume
            if not verifying:
                target.parent.mkdir(parents=True, exist_ok=True)
            with (source_root / volume).open('rb') as source, target.open('rb' if verifying else 'xb') as output:
                if volume not in groups:
                    if verifying:
                        if output.seek(0, 2) != source.seek(0, 2):
                            raise ValueError('unchanged XP3 size mismatch')
                        _compare_range(source, output, 0, source.tell())
                    else:
                        shutil.copyfileobj(source, output, 1 << 20)
                    continue
                index = indexes[volume]
                changes = _changed_scenes(source, index, groups[volume], volume, translations,
                                          unit_for_field, scene_type, cipher)
                try:
                    if verifying:
                        _verify_scenes(source, output, index, changes, cipher)
                    else:
                        _append_scenes(source, output, index, changes, cipher)
                except _FullBuildRequired:
                    return False
        if not verifying:
            for volume in volumes:
                target = output_root / volume
                target.parent.mkdir(parents=True, exist_ok=True)
                (Path(scratch) / volume).replace(target)
    return True
