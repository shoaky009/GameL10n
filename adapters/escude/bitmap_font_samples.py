"""Sample ESC-ARC2 JIS grayscale pages through the adapter's existing page writer."""
from collections import defaultdict
import re


def _cells(page, columns):
    width, height, pixels, _ = page
    size, remainder = divmod(width, 16)
    if remainder or not size or height != size * 6 or len(pixels) != width * height:
        raise ValueError("expected a 16 by 6 JIS atlas page")
    cells = {}
    for column, ch in columns:
        x, y = column % 16 * size, column // 16 * size
        cells[ch] = b"".join(pixels[i * width + x:i * width + x + size] for i in range(y, y + size))
    return size, cells


def sample_cells(request):
    archive = request["resourcePaths"][request["buildHints"]["fontArchive"]]
    with archive.open("rb") as stream:
        if stream.read(8) != b"ESC-ARC2":
            return
        stream.seek(0)
        from python.archives.escude import read_index, read_member
        from font_atlas_patch import changed_pages
        from png_atlas import decode

        # Sparse and dense shared Han from just two JIS pages. Derive positions
        # independently from the writer so a slot error cannot move the reference.
        slots, columns = {}, defaultdict(list)
        for ch in "干岩官喜感器未目民名面密":
            slots[int.from_bytes(ch.encode("cp932"), "big")] = ch
            jis = ch.encode("iso2022_jp")
            columns[jis[3] - 33].append((jis[4] - 33, ch))

        entries = {}
        for entry in read_index(stream).entries:
            name = entry.name.replace("\\", "/").lower()
            if re.fullmatch(r"font/[0-9]{2}/[0-9]{2}\.png", name):
                entries[name] = entry
        faces = sorted({name.rsplit("/", 1)[0] for name in entries})
        # changed_pages draws every face in one call. Avoid running it on a large
        # or incomplete set of pages even when only a few groups would be reported.
        if not faces or len(faces) > 8:
            return
        for face in faces:
            for row in columns:
                entry = entries.get(f"{face}/{row:02}.png")
                if not entry or entry.size > 1 << 20:
                    return
        font = request["adapterDirectory"] / "tools/NotoSansSC.ttf"
        updates = changed_pages(archive, slots, font)
        for face in faces:
            pairs = {}
            size = None
            for row, positions in columns.items():
                name = f"{face}/{row:02}.png"
                old_size, before = _cells(decode(read_member(stream, entries[name])), positions)
                new_size, after = _cells(decode(updates[name]), positions)
                if new_size != old_size or size not in (None, old_size):
                    break
                size = old_size
                pairs.update({ch: (before[ch], after[ch]) for _, ch in positions})
            else:
                yield face, size, size, pairs
