"""Identify the native byte-pair lookup used by the two-plane MED font cache."""
from pathlib import PureWindowsPath


def glyph_slot_evidence(resources):
    for name, cache in resources.items():
        logical = PureWindowsPath(name)
        if logical.name.lower() != "_fontset.med":
            continue
        script = next((path for key, path in resources.items()
                       if PureWindowsPath(key) == logical.with_name("md_scr.med")), None)
        if script is None:
            continue
        with script.open("rb") as source:
            if source.read(4) != b"MDE0":
                continue
        with cache.open("rb") as source:
            header = source.read(128)
        if len(header) != 128:
            continue
        width, height = header[:2]
        # The native index reserves 192 single-byte slots and 48 double-byte
        # rows of 189 trail positions. Each cell has two full alpha planes.
        slots = 192 + 48 * (0xfc - 0x40 + 1)
        if not width or not height or cache.stat().st_size != 128 + slots * width * height * 2:
            continue
        return dict(layout="med-two-plane", resource=name, cellSize=[width, height],
                    slotRanges=[[0, 255, 0x40, 0xfc]])
    return None
