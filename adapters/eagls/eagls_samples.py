"""Bounded SCPACK index and script member sampling."""
import os
from pathlib import Path

from python.archives import eagls
from python.common.safety import Limits

from ..components.archive_samples import write_samples


def probe(request):
    if request.get("members") is not None:
        raise ValueError("unsupported archive sample request")
    with Path(request["archive"]).open("rb") as stream:
        with Path(request["index"]).open("rb") as source:
            index_data = source.read((2 << 20) + 1)
        if len(index_data) > 2 << 20:
            return dict(status="index-too-large")
        limits = Limits(max_entries=20_000)
        package_size = os.fstat(stream.fileno()).st_size
        layouts = []
        for long_offsets in (False, True):
            try:
                _, members = eagls.read_index(
                    index_data, package_size, key=eagls.DEFAULT_INDEX_KEY,
                    long_offsets=long_offsets, limits=limits)
                layouts.append((long_offsets, members))
            except ValueError:
                continue
        if len(layouts) != 1:
            return dict(status="index-layout-unconfirmed")
        long_offsets, entries = layouts[0]

        def read(entry):
            stream.seek(entry.offset)
            data = stream.read(entry.size)
            if len(data) != entry.size:
                raise ValueError("SCPACK member is truncated")
            return data

        version = "64-bit-offsets" if long_offsets else "32-bit-offsets"
        return write_samples(entries, Path(request["directory"]), ".dat", 32 << 10,
                             read, version, len(index_data))
