"""WFL1 script members with matching ARI headers and bounded reference candidates.

The known member layout embeds each ARI header before its payload. Reference
candidates are scoped to those payloads and typed TBLSTR record addresses.
The caller must establish the script dialect and confirm which candidates
are address fields before supplying them to relocate_references.
"""
from dataclasses import dataclass
import struct


MAX_INPUT_BYTES = 64 << 20


@dataclass(frozen=True)
class Member:
    name: bytes
    offset: int
    length: int


@dataclass(frozen=True)
class Reference:
    position: int
    target: int
    kind: int


def read_members(arc, ari):
    """Return members only when the ARC and ARI headers and lengths agree."""
    if len(arc) > MAX_INPUT_BYTES or len(ari) > MAX_INPUT_BYTES:
        raise ValueError('WFL1 input exceeds the 64 MiB limit')
    if not arc.startswith(b'WFL1'):
        raise ValueError('Missing WFL1 signature')
    members = []
    index_pos, arc_pos = 0, 4
    while index_pos < len(ari):
        if index_pos + 4 > len(ari):
            raise ValueError('Truncated WFL1 member header')
        name_length = struct.unpack_from('<I', ari, index_pos)[0]
        name_start = index_pos + 4
        name_end = name_start + name_length
        header_end = name_end + 6
        if not name_length or header_end > len(ari) or ari[name_end:name_end + 2] != b'\0\0':
            raise ValueError('Invalid WFL1 member name or header')
        length = struct.unpack_from('<I', ari, name_end + 2)[0]
        payload = arc_pos + header_end - index_pos
        if payload + length > len(arc) or arc[arc_pos:payload] != ari[index_pos:header_end]:
            raise ValueError('WFL1 ARC/ARI member headers or lengths disagree')
        members.append(Member(ari[name_start:name_end], payload, length))
        index_pos = header_end
        arc_pos = payload + length
    if not members or arc_pos != len(arc):
        raise ValueError('WFL1 members do not exactly cover the ARC')
    return members


def _reference_at(arc, member, position, kind):
    start, end = member.offset, member.offset + member.length
    prefix = position - 4
    if prefix < start or position + (8 if kind == 2 else 4) > end:
        return False
    if kind == 2:
        return (arc[prefix:prefix + 3] == b'\x13\x0c\x00'
                and arc[prefix + 3] in (0x0c, 0x10, 0xff))
    if kind == 3:
        return (arc[prefix:prefix + 2] == b'\x0a\x08'
                and 1 <= struct.unpack_from('<H', arc, prefix + 2)[0] <= 5)
    return False


def reference_candidates(arc, ari, records):
    """Find known reference field candidates whose address and type match TBLSTR."""
    members = read_members(arc, ari)
    targets = {record.offset: record.type for record in records if record.type in (2, 3)}
    references = []
    for member in members:
        end = member.offset + member.length
        for kind, marker in ((2, b'\x13\x0c\x00'), (3, b'\x0a\x08')):
            cursor = member.offset
            while (prefix := arc.find(marker, cursor, end)) != -1:
                cursor = prefix + 1
                position = prefix + 4
                if _reference_at(arc, member, position, kind):
                    target = struct.unpack_from('<I', arc, position)[0]
                    if targets.get(target) == kind:
                        references.append(Reference(position, target, kind))
    return sorted(references, key=lambda reference: reference.position)


def relocate_references(arc, ari, confirmed, offsets):
    """Rewrite caller-confirmed fields using a TBLSTR old-to-new offset map.

    The original field, member boundary and target must still agree. Each
    reference stays the same width, so the ARI companion remains valid.
    """
    members = iter(read_members(arc, ari))
    member = next(members)
    output = bytearray(arc)
    previous_end = 0
    for reference in sorted(confirmed, key=lambda item: item.position):
        if reference.position < previous_end:
            raise ValueError('Overlapping or duplicate WFL1 reference fields')
        while member is not None and reference.position >= member.offset + member.length:
            member = next(members, None)
        if (member is None or not _reference_at(arc, member, reference.position, reference.kind)
                or struct.unpack_from('<I', arc, reference.position)[0] != reference.target):
            raise ValueError('Confirmed WFL1 field no longer matches the source')
        address = offsets.get(reference.target)
        if type(address) is not int or not 0 < address < 1 << 32:
            raise ValueError('Confirmed WFL1 field has no valid relocated target')
        struct.pack_into('<I', output, reference.position, address)
        previous_end = reference.position + 4
    return bytes(output)
