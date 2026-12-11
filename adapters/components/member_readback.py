"""Same-build readback of independently verified, decoded archive members."""
import hashlib
import json


def record_members(changes, digests):
    """Pass verified (member ID, plaintext) pairs to a writer and record each identity once."""
    for member, plaintext in changes:
        if member in digests:
            raise ValueError(f'duplicate verified member: {member}')
        digests[member] = hashlib.sha256(plaintext).hexdigest()
        yield member, plaintext


def _binding(request, translations, volumes, members):
    # Process the translation map one entry at a time to avoid a second corpus-sized buffer.
    digest = hashlib.sha256()

    def add(value):
        digest.update(json.dumps(value, ensure_ascii=False, separators=(',', ':'),
                                 sort_keys=True).encode('utf-8'))
        digest.update(b'\n')

    add([request.get('resourceFiles'), request.get('targetLanguage'), request.get('buildHints'), volumes, members])
    for identity in sorted(translations):
        add([identity, translations[identity]])
    return digest.hexdigest()


def build_readback(request, translations, members):
    """Return build response fields after processing every selected ID and volume."""
    if not translations or not members:
        return {}
    return {'memberReadback': {'version': 1, 'members': members,
                               'binding': _binding(request, translations, list(members), members)}}


def expected_members(request, translations, volumes):
    """Return the complete per-volume record, or None to select ordinary validation."""
    record = request.get('memberReadback')
    if request.get('operation') != 'validate' or not isinstance(record, dict) or record.get('version') != 1:
        return None
    members = record.get('members')
    volumes = list(volumes)
    if (not isinstance(members, dict) or set(volumes) != members.keys()
            or not all(isinstance(entries, dict) for entries in members.values())
            or record.get('binding') != _binding(request, translations, volumes, members)):
        return None
    if members.keys() - set(request.get('outputFiles', [])):
        raise ValueError('build omitted a recorded output volume')
    return members


def verify_member(member, plaintext, expected_digest):
    """Check bytes read from the final output through its effective member index."""
    if hashlib.sha256(plaintext).hexdigest() != expected_digest:
        raise ValueError(f'archive member readback mismatch: {member}')
