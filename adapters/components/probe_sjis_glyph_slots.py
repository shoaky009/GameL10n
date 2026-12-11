"""Compare the tunnel byte pairs in a trial line with the game's glyph lookup ranges."""
import json
from pathlib import Path
import sys

from tools.sjis_tunnel import SLOTS, Tunnel


def probe(request):
    text = request["text"]
    if not isinstance(text, str) or not 1 <= len(text) <= 512:
        raise ValueError("text must contain 1..512 sample characters")
    ranges = request.get("slotRanges")
    if ranges is not None:
        if not isinstance(ranges, list):
            raise ValueError("slotRanges must be an array")
        for row in ranges:
            if (not isinstance(row, list) or len(row) != 4
                    or not all(type(n) is int and 0 <= n <= 255 for n in row)
                    or row[0] > row[1] or row[2] > row[3]):
                raise ValueError("each slot range needs [firstLead,lastLead,firstTrail,lastTrail] in 0..255")

    mapping = request.get("mappingInput")
    raw = b""
    if mapping is not None:
        with Path(mapping).open("rb") as source:
            raw = source.read(SLOTS * 2 + 1)
    tunnel = Tunnel(raw)
    saved_slots = len(tunnel.chars)
    samples = []
    for char in dict.fromkeys(text):
        code = tunnel.encode(char)
        if len(code) != 2 or code[1] >= 0x40:
            continue
        if mapping is not None and len(tunnel.chars) != saved_slots:
            raise ValueError(f"character U+{ord(char):04X} is missing from mappingInput")
        lead, trail = code
        in_range = None if ranges is None else any(
            first <= lead <= last and low <= trail <= high for first, last, low, high in ranges)
        samples.append(dict(character=char, bytePair=code.hex(" "), inRange=in_range))

    rejected = [sample for sample in samples if sample["inRange"] is False]
    if not samples:
        status = "no-extended-characters"
    elif ranges is None:
        status = "unknown"
    elif rejected:
        status = "out-of-range"
    else:
        status = "in-range"
    return dict(status=status, mappingSource="existing" if mapping is not None else "sample",
                extendedCount=len(samples), outOfRangeCount=len(rejected) if ranges is not None else None,
                samples=(rejected or samples)[:8], runtimeTested=False)


if __name__ == "__main__":
    try:
        result = probe(json.load(sys.stdin))
    except (ValueError, TypeError, KeyError, OSError) as error:
        print(json.dumps(dict(error=str(error))))
        raise SystemExit(1)
    print(json.dumps(result, ensure_ascii=True))
