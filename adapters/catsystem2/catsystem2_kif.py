"""Rebuild a KIF volume using its original directory, name bytes and cipher."""
import os
import stat
import struct

from python.archives import catsystem2_int as kif

if __package__ == "adapters.catsystem2":
    from ..components import engine_archive as archive
elif __package__:
    from . import engine_archive as archive
else:
    import engine_archive as archive


def directory(stream, index):
    count = len(index.entries)
    if index.encrypted:
        width = 72
    elif count:
        width, remainder = divmod(index.entries[0].offset - 8, count)
        if remainder or width not in (40, 72):
            raise ValueError("unsupported plain KIF directory or member layout")
    else:
        width = 40
    end = 8 + (count + int(index.encrypted)) * width
    stream.seek(0)
    header = stream.read(end)
    if len(header) != end:
        raise ValueError("truncated KIF directory")
    prefixed = index.encrypted and count > 0 and index.entries[0].offset == end + width
    position = end
    for entry in index.entries:
        record = 8 + entry.index * width
        if prefixed:
            # Each stored member is preceded by a copy of the previous directory record.
            stream.seek(position)
            if stream.read(width) != header[record - width:record]:
                raise ValueError("KIF member prefix differs from its directory record")
            position += width
        if position != entry.offset:
            raise ValueError("unsupported KIF member order, gap or overlap")
        if not index.encrypted:
            name = header[record:record + width - 8].split(b"\0", 1)[0].decode("cp932")
            location = struct.unpack_from("<II", header, record + width - 8)
            if name != entry.name or location != (entry.offset, entry.size):
                raise ValueError("ambiguous KIF directory record width")
        position += entry.size
    if position != index.source_size:
        raise ValueError("unexpected trailing data in KIF")
    return bytearray(header), width, prefixed


def write_volume(stream, target, index, replacements, output):
    header, width, prefixed = directory(stream, index)
    target.write(header)
    changed, budget = {}, archive.MAX_TOTAL
    for entry in index.entries:
        record = 8 + width * entry.index
        if prefixed:
            target.write(header[record - width:record])
        offset = target.tell()
        stored = None
        if entry.name in replacements:
            path = archive.checked_path(replacements[entry.name])
            archive.separate(path, output)
            plain = archive.read_file(path, min(archive.MAX_FILE, budget))
            budget -= len(plain)
            if plain != kif.read_member(stream, entry, index.cipher, max_member=archive.MAX_FILE):
                changed[entry.name] = archive.digest(plain)
                stored = bytearray(plain)
                if index.encrypted:
                    for start in range(0, len(stored) - 7, 8):
                        words = struct.unpack_from("<II", stored, start)
                        struct.pack_into("<II", stored, start, *index.cipher.encrypt(*words))
        size = entry.size if stored is None else len(stored)
        if offset + size > 0xffffffff:
            raise ValueError("rebuilt KIF exceeds its 32-bit address space")
        if (offset, size) != (entry.offset, entry.size):
            field_offset, field_size = offset, size
            if index.encrypted:
                field_offset, field_size = index.cipher.encrypt(offset, size)
                field_offset = (field_offset - entry.index) & 0xffffffff
            struct.pack_into("<II", header, record + width - 8, field_offset, field_size)
        if stored is None:
            archive.copy_range(stream, target, entry.offset, entry.size)
        else:
            target.write(stored)
    target.seek(0)
    target.write(header)
    return changed


def rebuild(request, source):
    output = archive.checked_path(request["outputFile"])
    archive.separate(source, output)
    executable = request.get("keyExecutable")
    executables = {executable: executable} if executable else {}
    with source.open("rb") as stream:
        before = os.fstat(stream.fileno())
        if not stat.S_ISREG(before.st_mode):
            raise ValueError("KIF input must be a regular file")
        index, _ = archive.kif_index(stream, executables)
        replacements = request.get("replacements", {})
        if not isinstance(replacements, dict) or replacements.keys() - {e.name for e in index.entries}:
            raise ValueError("unknown member in KIF replacement mapping")
        output.parent.mkdir(parents=True, exist_ok=True)
        target = output.open("x+b")
        try:
            with target:
                changed = write_volume(stream, target, index, replacements, output)
                length = target.seek(0, 2)
                checksum = archive.hash_range(target, 0, length)
                if changed:
                    rebuilt, _ = archive.kif_index(target, executables)
                    directory(target, rebuilt)
                    for old, new in zip(index.entries, rebuilt.entries, strict=True):
                        if old.name != new.name:
                            raise ValueError("rebuilt KIF changed member names or order")
                        if new.name in changed:
                            value = kif.read_member(target, new, rebuilt.cipher, max_member=archive.MAX_FILE)
                            if archive.digest(value) != changed[new.name]:
                                raise ValueError(f"KIF replacement readback differs: {new.name}")
                        elif (old.size != new.size or archive.hash_range(stream, old.offset, old.size)
                              != archive.hash_range(target, new.offset, new.size)):
                            raise ValueError(f"unchanged KIF member differs: {new.name}")
                elif checksum != archive.hash_range(stream, 0, before.st_size):
                    raise ValueError("unchanged KIF differs from its source")
                after = os.fstat(stream.fileno())
                if (before.st_size, before.st_mtime_ns) != (after.st_size, after.st_mtime_ns):
                    raise ValueError("KIF source changed during rebuild")
        except BaseException:
            output.unlink(missing_ok=True)
            raise
    return dict(protocolVersion=archive.VERSION, success=True, component="archive.kif", operation="rebuild",
                formatVersion="encrypted" if index.encrypted else "plain", inputBytes=before.st_size,
                entryCount=len(index.entries), outputSha256=checksum, changedCount=len(changed),
                byteIdentical=not changed)
