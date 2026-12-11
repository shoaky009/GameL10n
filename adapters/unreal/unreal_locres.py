"""Read and rebuild standard Unreal localization resources by namespace, key and occurrence."""
from collections import Counter
import json
from pathlib import Path
import struct
import sys


MAGIC = bytes.fromhex("0e147475674a03fc4a15909dc3377f1b")
MAX_BYTES = 96 << 20
MAX_ENTRIES = 400_000


class Reader:
    def __init__(self, data, pos=0):
        self.data = data
        self.pos = pos

    def take(self, count):
        end = self.pos + count
        if count < 0 or end > len(self.data):
            raise ValueError("truncated LocRes field")
        start, self.pos = self.pos, end
        return self.data[start:end]

    def number(self, fmt="<i"):
        return struct.unpack(fmt, self.take(struct.calcsize(fmt)))[0]

    def count(self):
        count = self.number()
        if not 0 <= count <= MAX_ENTRIES:
            raise ValueError("LocRes count exceeds entry budget")
        return count

    def string(self):
        length = self.number()
        if not length:
            return ""
        width = 2 if length < 0 else 1
        value = self.take(abs(length) * width)
        if value[-width:] != bytes(width):
            raise ValueError("unterminated LocRes FString")
        return value[:-width].decode("utf-16-le" if length < 0 else "latin-1")


def fstring(text):
    if not isinstance(text, str) or "\0" in text:
        raise ValueError("translation must be text without NUL")
    if not text:
        return struct.pack("<i", 0)
    if text.isascii():
        raw = text.encode("ascii") + b"\0"
        return struct.pack("<i", len(raw)) + raw
    raw = text.encode("utf-16-le") + b"\0\0"
    return struct.pack("<i", -(len(raw) // 2)) + raw


class Locres:
    def __init__(self, data):
        if len(data) > MAX_BYTES:
            raise ValueError("LocRes exceeds 96 MiB")
        self.data = data
        r = Reader(data)
        self.version = 0
        if data.startswith(MAGIC):
            r.pos = len(MAGIC)
            self.version = r.number("<B")
            if self.version > 3:
                raise ValueError(f"unsupported LocRes version {self.version}")
        self.entries = {}
        self.source_hashes = {}
        self._positions = {}
        pool = []
        if self.version:
            self._pool_offset = r.number("<q")
            if self._pool_offset != -1:
                if not r.pos <= self._pool_offset <= len(data) - 4:
                    raise ValueError("invalid LocRes string pool offset")
                pool_reader = Reader(data, self._pool_offset)
                for _ in range(pool_reader.count()):
                    pool.append(pool_reader.string())
                    if self.version >= 2:
                        pool_reader.take(4)  # Runtime reference count.
                if pool_reader.pos != len(data):
                    raise ValueError("unexpected data after LocRes string pool")
        declared = r.count() if self.version >= 2 else None
        occurrences = Counter()
        for _ in range(r.count()):
            if self.version >= 2:
                r.take(4)  # Serialized key hashes depend on the version and stay intact.
            namespace = r.string()
            count = r.count()
            if len(self.entries) + count > MAX_ENTRIES:
                raise ValueError("LocRes exceeds entry budget")
            for _ in range(count):
                if self.version >= 2:
                    r.take(4)
                key = namespace, r.string()
                identity = (*key, occurrences[key])
                occurrences[key] += 1
                self.source_hashes[identity] = r.number("<I")
                start = r.pos
                if self.version:
                    index = r.number()
                    if not 0 <= index < len(pool):
                        raise ValueError("invalid LocRes string index")
                    text = pool[index]
                else:
                    text = r.string()
                self._positions[identity] = (start, r.pos)
                self.entries[identity] = text
        expected_end = self._pool_offset if self.version and self._pool_offset != -1 else len(data)
        if r.pos != expected_end or (declared is not None and declared != len(self.entries)):
            raise ValueError("LocRes directory length or entry count mismatch")

    def rebuild(self, translations):
        unknown = translations.keys() - self.entries.keys()
        if unknown:
            raise KeyError(f"unknown LocRes key: {next(iter(unknown))!r}")
        changed = {key: text for key, text in translations.items() if self.entries[key] != text}
        if not changed:
            return self.data
        if not self.version:
            output, previous = bytearray(), 0
            for key, (start, end) in self._positions.items():
                if key in changed:
                    output.extend(self.data[previous:start])
                    output.extend(fstring(changed[key]))
                    previous = end
            output.extend(self.data[previous:])
            return bytes(output)
        # One source pool index may serve several independent translation keys.
        output = bytearray(self.data[:self._pool_offset])
        texts = self.entries | changed
        counts = Counter(texts.values())
        indexes = {value: index for index, value in enumerate(counts)}
        for key, value in texts.items():
            struct.pack_into("<i", output, self._positions[key][0], indexes[value])
        output.extend(struct.pack("<i", len(counts)))
        for value, count in counts.items():
            output.extend(fstring(value))
            if self.version >= 2:
                output.extend(struct.pack("<i", count))
        return bytes(output)

    def validate(self, output, translations):
        checked = Locres(output)
        if (self.version != checked.version or self.source_hashes != checked.source_hashes
                or checked.entries != self.entries | translations):
            raise ValueError("LocRes readback differs in version, keys, source hashes or text")


def probe(request):
    path = Path(request["input"])
    if path.stat().st_size > MAX_BYTES:
        raise ValueError("LocRes exceeds 96 MiB")
    resource = Locres(path.read_bytes())
    sample = next(((key, text) for key, text in resource.entries.items() if text), None)
    trial = {}
    if sample:
        key, text = sample
        trial[key] = "试译" + text
    resource.validate(resource.rebuild(trial), trial)
    identity = [key[0][:160], key[1][:160], key[2]] if sample else None
    return dict(version=resource.version, entryCount=len(resource.entries), sampleKey=identity,
                sampleText=sample[1][:160] if sample else None, chineseRoundtrip=bool(trial))


if __name__ == "__main__":
    try:
        print(json.dumps(probe(json.load(sys.stdin)), ensure_ascii=True))
    except (KeyError, TypeError, ValueError, OSError) as error:
        print(json.dumps(dict(error=str(error))))
        raise SystemExit(1)
