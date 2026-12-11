"""Read a saved KAG dialogue face and its embedded font from indexed Hxv4 resources."""
from io import BytesIO
from pathlib import Path
import hashlib
import re
import struct
import zlib

from python.archives.kirikiri_hxv4 import derive, name_hash, path_hash, read_index
from python.archives.kirikiri_hxv4_payload import Cipher, read_member
from python.archives.kirikiri_hxv4_static import candidates
from python.engines.kirikiri_simple_crypt import detect, unpack
from python.engines.kirikiri_tjs_inspect import instructions, parse
from ..components.patch_font import coverage
from ..components.sfnt import _font_table


ID = 'kirikiri-hxv4-embedded-dialogue'
SETTINGS_LIMIT = 1 << 20
FONT_LIMIT = 64 << 20
QUOTED = r'"([^"\\\r\n]{1,255})"'
FIELD = re.compile(QUOTED + r'\s*=>\s*' + QUOTED)


def _text(data):
    if detect(data) is not None:
        data, _ = unpack(data, max_output_size=SETTINGS_LIMIT)
    if data.startswith((b'\xff\xfe', b'\xfe\xff')):
        return data.decode('utf-16')
    try:
        return data.decode('utf-8-sig')
    except UnicodeDecodeError:
        return data.decode('cp932')


def _saved_face(game):
    path = game / 'savedata' / 'datasc.ksd'
    if not path.is_file() or not path.resolve().is_relative_to(game.resolve()):
        return None
    with path.open('rb') as stream:
        data = stream.read(SETTINGS_LIMIT + 1)
    if len(data) > SETTINGS_LIMIT:
        return None
    matches = re.findall(r'^\s*"chDefaultFace"\s*=>\s*' + QUOTED + r'\s*,?\s*$', _text(data), re.M)
    return matches[0] if len(matches) == 1 else None


def _font_entry(config, selection):
    rows = []
    for line in config.splitlines():
        line = line.partition('//')[0].strip()
        if not line or re.fullmatch(r'(?:\(const\)\[|\],?)', line):
            continue
        row = re.fullmatch(r'\(const\)%\[(.*)\]\s*(?:,\s*(?:\(const\)\[)?)?', line)
        if not row:
            return None
        fields = {}
        for pair in row[1].split(','):
            field = FIELD.fullmatch(pair.strip())
            if not field or field[1] in fields:
                return None
            fields[field[1]] = field[2]
        if fields.get('name') == selection:
            if not fields.keys() >= {'file', 'face'}:
                return None
            rows.append(fields)
    return rows[0] if len(rows) == 1 else None


def _uses_saved_dialogue_face(script):
    # The KAG message-layer setter copies chDefaultFace into each layer's userFace.
    for obj in parse(script)[1]:
        if obj['name'] != 'setMessageLayerUserFont':
            continue
        ops = instructions(obj['code'])
        constants = obj['constants']
        for (_, read, src), (_, lookup, layer), (_, write, dest) in zip(ops, ops[1:], ops[2:]):
            if (read == 'GPD' and lookup == 'GPI' and write in ('SPD', 'SPDE')
                    and src[0] != layer[0] and dest[0] == layer[0] and dest[2] == src[0]
                    and 0 <= src[2] < len(constants) and constants[src[2]] == 'chDefaultFace'
                    and 0 <= dest[1] < len(constants) and constants[dest[1]] == 'userFace'):
                return True
    return False


def _member(stream, entries, keys, name, limit):
    directory, _, filename = name.replace('\\', '/').rpartition('/')
    filename_hash = name_hash(filename)
    matches = [e for e in entries if e.get('name_hash') == filename_hash]
    if directory:
        directory_hash = path_hash(directory)
        matches = [e for e in matches if e.get('path_hash') == directory_hash]
    if len(matches) == 1 and matches[0]['size'] <= limit and sum(s[3] for s in matches[0]['segments']) <= limit:
        return read_member(stream, matches[0], Cipher(keys), max_size=limit)
    return None


def _matches_face(stream, index, face):
    names = _font_table(stream, index, b'name')
    if not names:
        return False
    _, count, start = struct.unpack_from('>3H', names)
    if not 6 + 12 * count <= start <= len(names):
        return False
    for i in range(count):
        platform, _, _, kind, size, offset = struct.unpack_from('>6H', names, 6 + i * 12)
        if platform in (0, 3) and kind in (1, 4, 6, 16) and start + offset + size <= len(names):
            try:
                value = names[start + offset:start + offset + size].decode('utf-16be')
            except UnicodeDecodeError:
                continue
            if value.casefold() == face.casefold():
                return True
    return False


def _face_index(data, face):
    count = struct.unpack_from('>I', data, 8)[0] if data.startswith(b'ttcf') else 1
    if not 1 <= count <= 256:
        return None
    stream = BytesIO(data)
    matches = [index for index in range(count) if _matches_face(stream, index, face)]
    return matches[0] if len(matches) == 1 else None


def _companion(name, path, executable):
    name = name.replace('\\', '/').lower()
    if name == executable.replace('\\', '/').lower() + '.le.config':
        return True
    if name == executable.replace('\\', '/').lower()[:-4] + '.cf':
        # This startup setting explicitly selects the save directory used by _saved_face.
        with Path(path).open('rb') as stream:
            data = stream.read(1025)
        if len(data) > 1024:
            return False
        value = re.fullmatch(r'\s*datapath\s*=\s*"((?:[^"\\]|\\x[0-9a-fA-F]{2})*)"\s*', _text(data))
        return bool(value and re.sub(r'\\x([0-9a-fA-F]{2})', lambda m: chr(int(m[1], 16)), value[1])
                    == '$(exepath)/savedata')
    return bool(re.fullmatch(r'(?:license|licence|ofl|[\w.-]+[-_]ofl)(?:\.txt)?', name))


def inspect(request):
    if request.get('mode', 'replace') != 'replace' or request.get('customLaunch'):
        return None
    resource = request['resource']
    files = request['files']
    archives = [path for path in files if path.lower().endswith('.xp3')]
    executables = [path for path in files if path.lower().endswith('.exe')]
    if archives != [resource] or len(executables) != 1:
        return None
    archive, exe = Path(files[resource]), Path(files[executables[0]])
    try:
        if any(not _companion(name, files[name], executables[0]) for name in files.keys() - {resource, executables[0]}):
            return None
        binding = request.get('binding')
        selection = binding['selection'] if binding else _saved_face(Path(request['gameDirectory']))
        if not selection or exe.stat().st_size > 32 << 20:
            return None
        with archive.open('rb') as stream:
            if stream.read(11) != b'XP3\r\n \n\x1a\x8bg\x01':
                return None
            executable = exe.read_bytes()
            loader_digest = hashlib.sha256(executable).hexdigest()
            if binding and binding.get('loaderSha256') != loader_digest:
                return None
            indexes = []
            for package in candidates(executable):
                keys = derive(package)
                try:
                    entries = read_index(stream, keys)['files']
                except (ValueError, zlib.error):
                    continue
                indexes.append((entries, keys))
            if len(indexes) != 1:
                return None
            entries, keys = indexes[0]
            settings = _member(stream, entries, keys, 'config.tjs', SETTINGS_LIMIT)
            if not settings or not re.search(r'^\s*;userFace\s*=\s*global\.MessageDefaultFontFace\s*;',
                                             _text(settings), re.M):
                return None
            window = _member(stream, entries, keys, 'mainwindow.tjs', SETTINGS_LIMIT)
            if not window or not _uses_saved_dialogue_face(window):
                return None
            config = _member(stream, entries, keys, 'embfontlist.tjs', SETTINGS_LIMIT)
            row = _font_entry(_text(config), selection) if config else None
            if not row:
                return None
            data = _member(stream, entries, keys, row['file'], FONT_LIMIT)
            index = _face_index(data, row['face']) if data else None
            if index is None:
                return None
            glyphs = coverage(data, request['characters'], face_index=index)
            if not glyphs['tested'] or glyphs['sequenceDependent']:
                return None
            return dict(selection=selection, file=row['file'], face=row['face'], missing=glyphs['missing'],
                        loaderSha256=loader_digest)
    except (ValueError, OSError, KeyError, struct.error, zlib.error):
        return None


def staged_advice(archive, name, staged, game, characters):
    if sum(path.lower().endswith('.xp3') for path in staged) != 1:
        return None
    if not _saved_face(Path(game)):
        return None
    # The public Hxv4 index identifies the format without deriving loader keys.
    with archive.open('rb') as stream:
        read_index(stream)
    loaders = [path for path in staged if path.lower().endswith('.exe')]
    if not loaders:
        return dict(awaitExtension='exe')
    if len(loaders) != 1:
        return None
    exe = loaders[0]
    inputs = {name: archive, exe: staged[exe]}
    config = exe[:-4] + '.cf'
    settings = next((path for path in staged if path.lower() == config.lower()), None)
    if settings:
        inputs[settings] = staged[settings]
    elif (Path(game) / config).is_file():
        # The live startup setting determines which save directory supplied the selection.
        current = (Path(game) / config).resolve()
        if not current.is_relative_to(Path(game).resolve()):
            return None
        inputs[config] = current
    binding = inspect(dict(
        gameDirectory=game, resource=name, files=inputs, characters=characters))
    if not binding or not binding['missing']:
        return None
    missing = binding['missing']
    return dict(face=binding['face'], file=binding['file'], selection=binding['selection'],
                registrationScript='embfontlist.tjs', missingCount=len(missing), missing=''.join(missing[:16]),
                buildAdvice='译文构建时让 embfontlist.tjs 中已选的对白字体项加载覆盖译文和保留原文的字体，'
                            '核对字体文件、内部家族名和字重。黑体可使用 NotoSansSC，宋体可选 NotoSerifSC。'
                            '保留玩家设置，回读重建包中的同一字体项。',
                componentCall=dict(tool='copy_adapter_components',
                                   arguments=dict(ids=['sfnt-patch-font'], sourceBundle='NotoSansSC')))
