"""Verify a sen: XP3 archive produced by an append-only member writer."""
import struct

if __package__ == "adapters.kirikiri":
    from ..components.member_readback import verify_member
else:
    from .member_readback import verify_member


_INDEX_POINTER = 32
_POINTED_HEADER = b'XP3\r\n \n\x1a\x8bg\x01' + struct.pack('<QI', 23, 1) + b'\x80' + bytes(8)
_INDEX_HEADER = struct.Struct('<BQQ')
_NAME_TABLE_LOCATION = struct.Struct('<QII')


def _compare_range(source, output, start, end):
    source.seek(start)
    output.seek(start)
    while start < end:
        size = min(1 << 20, end - start)
        data = source.read(size)
        if len(data) != size or output.read(size) != data:
            raise ValueError('XP3 bytes changed outside the active index pointer')
        start += size


def _name_updates(original, output, checksums):
    remaining = checksums.copy()
    for before, after in zip(original, output, strict=True):
        tag, body = before
        if tag != b'hnfn' or len(body) < 8:
            raise ValueError('invalid XP3 name table record')
        checksum, units = struct.unpack_from('<IH', body)
        if len(body) != 8 + 2 * units or body[-2:] != b'\0\0':
            raise ValueError('invalid XP3 name table record')
        name = body[6:-2].decode('utf-16le')
        key = checksum, name
        if key in checksums:
            if key not in remaining:
                raise ValueError(f'ambiguous XP3 name table mapping: {name}')
            body = struct.pack('<I', remaining.pop(key)) + body[4:]
        if after != (tag, body):
            raise ValueError(f'unexpected XP3 name table change: {name}')
    if remaining:
        raise ValueError('modified XP3 member has no name table record')


def _name_section(records):
    sections = [(position, body) for position, (tag, body) in enumerate(records) if tag == b'sen:']
    if len(sections) != 1:
        raise ValueError('XP3 index must contain one sen: name section')
    position, body = sections[0]
    if len(body) < _NAME_TABLE_LOCATION.size:
        raise ValueError('incomplete XP3 sen: name section')
    return position, body


def _file_fields(parts):
    fields = dict(parts)
    if len(fields) != len(parts):
        raise ValueError('duplicate XP3 File subrecord')
    if not {b'info', b'adlr', b'segm'} <= fields.keys() or len(fields[b'info']) < 22:
        raise ValueError('incomplete XP3 File subrecords')
    return fields


def _verify_records(original, output, expected_members):
    records = original.records.copy()
    checksums, ranges = {}, []
    for name, expected in expected_members.items():
        before = original.by_name.get(name, [])
        after = output.by_name.get(name, [])
        if len(before) != 1 or len(after) != 1:
            raise ValueError(f'modified XP3 member is missing or ambiguous: {name}')
        old, (position, parts) = before[0]
        new, (new_position, new_parts) = after[0]
        if position != new_position or new.flags != old.flags:
            raise ValueError(f'modified XP3 member identity or flags changed: {name}')
        fields = _file_fields(parts)
        _file_fields(new_parts)
        verify_member(name, output.read(new), expected)
        packed = 0
        for _, offset, _, size in new.segments:
            ranges.append((offset, offset + size))
            packed += size
        info = bytearray(fields[b'info'])
        struct.pack_into('<QQ', info, 4, new.size, packed)
        updates = {
            b'adlr': struct.pack('<I', new.checksum),
            b'segm': b''.join(struct.pack('<IQQQ', *segment) for segment in new.segments),
            b'info': bytes(info),
        }
        body = bytearray()
        for tag, data in parts:
            data = updates.get(tag, data)
            body.extend(struct.pack('<4sQ', tag, len(data)))
            body.extend(data)
        records[position] = (b'File', bytes(body))
        checksums[(old.checksum, name)] = new.checksum

    for before, after in zip(original.entries, output.entries, strict=True):
        if before.name != after.name or (before.name not in expected_members and before != after):
            raise ValueError(f'unexpected effective XP3 member change: {before.name}')
    _name_updates(original.names, output.names, checksums)
    return records, ranges


def verify_append_only_archive(original, output, expected_members):
    """Check the effective archive against the original and verified member digests.

    The index reader provides the active index's ordered records, sen: names,
    resolved entries and a by_name lookup of (entry, (record position, parts)).
    Its read(entry) decodes and checks the selected member. A changed archive
    keeps the pointed XP3 v2 header and appends member segments, a compressed
    sen: name table and a compressed index in that order. An archive with no
    expected member edits must be byte-identical.
    """
    with original.path.open('rb') as source, output.path.open('rb') as target:
        original_size = source.seek(0, 2)
        output_size = target.seek(0, 2)
        if not expected_members:
            if original_size != output_size:
                raise ValueError('unmodified XP3 size changed')
            _compare_range(source, target, 0, original_size)
            return

        target.seek(0)
        header = target.read(_INDEX_POINTER + 8)
        if len(header) != _INDEX_POINTER + 8 or header[:_INDEX_POINTER] != _POINTED_HEADER:
            raise ValueError('unsupported XP3 v2 index pointer header')
        index_start, = struct.unpack_from('<Q', header, _INDEX_POINTER)
        if not original_size <= index_start <= output_size - _INDEX_HEADER.size:
            raise ValueError('XP3 index is outside the appended range')
        original_name_position, original_names = _name_section(original.records)
        name_position, names = _name_section(output.records)
        if (name_position != original_name_position
                or names[_NAME_TABLE_LOCATION.size:] != original_names[_NAME_TABLE_LOCATION.size:]):
            raise ValueError('XP3 name table metadata changed')

        records, ranges = _verify_records(original, output, expected_members)
        end = original_size
        for start, stop in sorted(ranges):
            if start != end or stop <= start:
                raise ValueError('XP3 member segments do not cover the appended range')
            end = stop

        offset, _, packed = _NAME_TABLE_LOCATION.unpack_from(names)
        if offset != end or packed == 0 or index_start != offset + packed:
            raise ValueError('XP3 name table is outside the appended range')
        target.seek(index_start)
        flag, index_packed, index_size = _INDEX_HEADER.unpack(target.read(_INDEX_HEADER.size))
        if (flag != 1 or min(index_size, index_packed) == 0
                or index_start + _INDEX_HEADER.size + index_packed != output_size):
            raise ValueError('XP3 index is outside the appended range')
        records[name_position] = (b'sen:', names)
        if records != output.records:
            raise ValueError('XP3 index records changed outside the selected members')
        _compare_range(source, target, 0, _INDEX_POINTER)
        _compare_range(source, target, _INDEX_POINTER + 8, original_size)
