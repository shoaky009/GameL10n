"""Read Yuz CX scene members with the bundled RiddleCxCrypt profile (GPL-3.0-or-later).

The profile records its pinned msg-tool source. The expression interpreter is
provided by the pinned GalTransl library. Scene names remain archive identities.
"""
import base64
from dataclasses import dataclass
from functools import lru_cache
import hashlib
import json
from pathlib import Path
import struct
import zlib

from python.archives.kirikiri_senren import Cipher as CxCipher, generate_program

if __package__:
    from . import xp3_adler as xp3
    from .kirikiri_scn_text import SceneText
else:
    import xp3_adler as xp3
    from kirikiri_scn_text import SceneText


MASK = 0xffffffff
MAX_SCENE = 32 << 20


class Cipher(CxCipher):
    def __init__(self):
        metadata = json.loads(Path(__file__).with_name('xp3_yuz_profile.json').read_text(encoding='utf-8'))
        self.profile = metadata['profile']
        block = bytes.fromhex(metadata['controlHex'])
        if hashlib.sha256(block).hexdigest() != metadata['controlSha256']:
            raise ValueError('Yuz CX control table digest mismatch')
        self.table = tuple(word ^ MASK for word in struct.unpack('<1024I', block))
        self.orders = tuple(base64.b64decode(self.profile[field], validate=True)
                            for field in ('PrologOrder', 'OddBranchOrder', 'EvenBranchOrder'))

    @lru_cache(maxsize=512)
    def state(self, key):
        seed, second = key & 127, self.profile['RandomSeed']

        def random_word():
            nonlocal seed, second
            mixed = (seed ^ (seed << 17)) & MASK
            seed = ~(mixed ^ ((mixed << 18) | (mixed >> 15))) & MASK
            second ^= (second << 13) & MASK
            second ^= second >> 17
            second ^= (second << 5) & MASK
            return seed ^ second

        node = generate_program(random_word, *self.orders)
        value = self.evaluate(node, key >> 7)
        offsets = self.evaluate(node, (key >> 7) ^ MASK)
        first, last = divmod(offsets, 65536)
        return value, first, last + (first == last)

    def transform(self, data, checksum):
        out = bytearray(data)
        # RiddleCxCrypt applies a separate mask to the first eight plaintext bytes.
        high = (checksum ^ (checksum << 13)) & MASK
        high ^= high >> 17
        high ^= ((high << 5) ^ 0xaaaaaaaa) & MASK
        prefix = struct.pack('<II', checksum ^ 0x55555555, high)
        for i in range(min(len(out), len(prefix))):
            out[i] ^= prefix[i]
        split = min(len(out), (checksum & self.profile['Mask']) + self.profile['Offset'])
        for start, end, key in ((0, split, checksum), (split, len(out), checksum ^ (checksum >> 16))):
            value, first, last = self.state(key)
            mask = (value & 255) or 1
            out[start:end] = out[start:end].translate(bytes(n ^ mask for n in range(256)))
            if start <= first < end:
                out[first] ^= (value >> 8) & 255
            if start <= last < end:
                out[last] ^= (value >> 16) & 255
        return bytes(out)

    def names_payload(self, data):
        keys = self.profile['YuzKey']
        out = bytearray(data)

        def rotate(value, amount):
            return ((value << amount) | (value >> (32 - amount))) & MASK

        columns_and_diagonals = (
            (0, 4, 8, 12), (1, 5, 9, 13), (2, 6, 10, 14), (3, 7, 11, 15),
            (0, 5, 10, 15), (1, 6, 11, 12), (2, 7, 8, 13), (3, 4, 9, 14),
        )
        for offset in range(0, min(256, len(out)), 64):
            state = [k ^ MASK for k in keys[:4]] + list(self.table[:8]) + [offset // 64, 0, *keys[4:]]
            words = state.copy()
            for _ in range(4):
                for a, b, c, d in columns_and_diagonals:
                    for r, s in ((16, 12), (8, 7)):
                        words[a] = (words[a] + words[b]) & MASK
                        words[d] = rotate(words[d] ^ words[a], r)
                        words[c] = (words[c] + words[d]) & MASK
                        words[b] = rotate(words[b] ^ words[c], s)
            key = struct.pack('<16I', *((a + b) & MASK for a, b in zip(state, words)))
            for i in range(min(64, len(out) - offset)):
                out[offset + i] ^= key[i]
        return bytes(out)


@dataclass
class _ArchiveIndex:
    entries: dict
    records: list
    names: list
    file_positions: dict
    name_positions: dict
    section_position: int
    pointer: int
    size: int
    index_start: int
    index_end: int


def _archive_index(stream, cipher, *, retain_records=True):
    data, size, header_end, index_start, index_end = xp3.read_index_data(stream)
    records = []
    section = None
    for position, (tag, body) in enumerate(xp3._chunks(data)):
        if retain_records:
            if position > xp3.MAX_ENTRIES:
                raise ValueError('Yuz index record count exceeds budget')
            records.append((tag, body))
        if tag == b'yuz:':
            if section is not None or len(body) != 16:
                raise ValueError('invalid Yuz CX name section')
            section = body
            section_position = position
    if section is None:
        raise ValueError('missing Yuz CX name section')
    offset, raw, packed = struct.unpack('<QII', section)
    if max(raw, packed) > xp3.MAX_INDEX:
        raise ValueError('Yuz name table exceeds budget')
    encrypted = xp3._read_at(stream, size, offset, packed)
    names = xp3._inflate(cipher.names_payload(encrypted), raw, xp3.MAX_INDEX)
    by_checksum = {}
    scene_names = {}
    name_records = []
    for position, (tag, body) in enumerate(xp3._chunks(names)):
        if position >= xp3.MAX_ENTRIES or tag != b'hnfn' or len(body) < 8:
            raise ValueError('invalid Yuz name record')
        if retain_records:
            name_records.append((tag, body))
        checksum, units = struct.unpack_from('<IH', body)
        if not 0 < units <= 4096 or len(body) != 8 + 2 * units or body[-2:] != b'\0\0':
            raise ValueError('invalid Yuz name length')
        name = body[6:-2].decode('utf-16le')
        if '\0' in name:
            raise ValueError('embedded NUL in Yuz member name')
        # A checksum shared with any other named member cannot identify a scene.
        if checksum in by_checksum:
            by_checksum[checksum] = None
        else:
            by_checksum[checksum] = name
        if name.lower().endswith('.scn'):
            if name in scene_names:
                raise ValueError('duplicate Yuz scene name')
            scene_names[name] = position

    entries = {}
    file_positions = {}
    file_count = segment_count = 0
    for position, (tag, body) in enumerate(records if retain_records else xp3._chunks(data)):
        if tag != b'File':
            continue
        file_count += 1
        if file_count > xp3.MAX_ENTRIES:
            raise ValueError('Yuz entry count exceeds budget')
        fields = {}
        for key, value in xp3._chunks(body):
            if key in (b'info', b'segm', b'adlr'):
                if key in fields:
                    raise ValueError('duplicate Yuz file section')
                fields[key] = value
        if len(fields.get(b'adlr', b'')) != 4:
            raise ValueError('missing Yuz member checksum')
        checksum, = struct.unpack('<I', fields[b'adlr'])
        name = by_checksum.get(checksum)
        if name not in scene_names:
            continue
        info = fields.get(b'info', b'')
        if len(info) < 22:
            raise ValueError('truncated Yuz scene info')
        flags, raw, packed, units = struct.unpack_from('<IQQH', info)
        name_end = 22 + 2 * units
        if (name in entries or flags not in (0, 0x80000000) or not 0 < units <= 4096
                or len(info) < name_end or info[name_end:] not in (b'', b'\0\0')):
            raise ValueError('invalid Yuz scene identity')
        segments = fields.get(b'segm', b'')
        segment_count += len(segments) // 28
        if not segments or len(segments) % 28 or segment_count > xp3.MAX_SEGMENTS:
            raise ValueError('invalid Yuz scene segment table')
        parts = tuple(xp3.Segment(*values) for values in struct.iter_unpack('<IQQQ', segments))
        for seg in parts:
            if (seg.flag not in (0, 1) or (not seg.flag and seg.raw_size != seg.packed_size)
                    or seg.offset < header_end or seg.offset > size - seg.packed_size
                    or (seg.packed_size and seg.offset < index_end and seg.offset + seg.packed_size > index_start)):
                raise ValueError('invalid Yuz scene segment range')
        if sum(s.raw_size for s in parts) != raw or sum(s.packed_size for s in parts) != packed:
            raise ValueError('Yuz scene segment totals disagree')
        entries[name] = xp3.Entry(name, flags, raw, packed, checksum, parts)
        if retain_records:
            file_positions[name] = position
    if not entries or entries.keys() != scene_names.keys():
        raise ValueError('scene names do not match this XP3 profile')
    return _ArchiveIndex(entries, records, name_records, file_positions, scene_names,
                         section_position, header_end - 8, size, index_start, index_end)


def scene_index(stream, cipher):
    """Return SCN entries resolved from the archive name table by unique plaintext checksum."""
    return _archive_index(stream, cipher, retain_records=False).entries


def read_scene(stream, entry, cipher, *, max_size=MAX_SCENE):
    if max(entry.raw_size, entry.packed_size) > max_size:
        raise ValueError('Yuz scene exceeds sample budget')
    stream.seek(0, 2)
    size = stream.tell()
    parts = []
    for seg in entry.segments:
        stored = xp3._read_at(stream, size, seg.offset, seg.packed_size)
        parts.append(xp3._inflate(stored, seg.raw_size, max_size) if seg.flag else stored)
    data = b''.join(parts)
    if entry.protected:
        data = cipher.transform(data, entry.adler32)
    if zlib.adler32(data) != entry.adler32:
        raise ValueError('Yuz scene plaintext checksum mismatch')
    return data


def probe(stream, member=None):
    """Verify one member with the archive checksum and the pinned SCN parser."""
    cipher = Cipher()
    entries = scene_index(stream, cipher)
    if member is None:
        entry = next((item for item in entries.values() if max(item.raw_size, item.packed_size) <= MAX_SCENE), None)
        if entry is None:
            raise ValueError('no Yuz scene within sample budget')
    else:
        entry = entries[member]
    scene = SceneText(read_scene(stream, entry, cipher))
    return dict(profile='RiddleCxCrypt', scenes=len(entries), member=entry.name,
                adler32=f'{entry.adler32:08x}', fields=len(scene.fields), runtimeTested=False)
