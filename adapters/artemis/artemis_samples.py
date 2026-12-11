"""Bounded PFS8 member sampling for investigation and verification."""
from pathlib import Path

from python.archives import pfs

from ..components.archive_samples import MAX_MEMBER, write_samples


def probe(request):
    output = Path(request["directory"])
    requested = request.get("members")
    with Path(request["archive"]).open("rb") as stream:
        index = pfs.read_index(stream, max_index_size=8 << 20)
        if index.version != 8:
            return dict(status="unsupported-version", version=index.version)

        def read(entry):
            return pfs.read_member(stream, index, entry, max_stored_size=MAX_MEMBER).data

        if requested is not None:
            # Preserve the archive name and entry names for adapter IDs during a repair.
            selected = {entry.name: entry for entry in index.entries
                        if entry.name in requested and entry.name.lower().endswith(".ast")
                        and 0 < entry.size <= MAX_MEMBER}
            if len(selected) != len(requested):
                return dict(status="member-unavailable")
            payloads = [(name, read(selected[name])) for name in requested]
            with (output / "fixture.pfs").open("xb") as destination:
                destination.write(pfs.build(payloads, version=index.version,
                                            name_encoding=index.name_encoding))
            return dict(status="sampled")
        return write_samples(index.entries, output, ".ast", 128 << 10, read,
                             index.version, index.index_end + 4)
