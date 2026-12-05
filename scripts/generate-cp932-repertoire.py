"""Regenerate the strict CP932 character repertoire used by translation validation."""

from pathlib import Path


def main():
    repertoire = bytearray(8192)
    for codepoint in range(0x10000):
        character = chr(codepoint)
        try:
            if character.encode("cp932").decode("cp932") == character:
                repertoire[codepoint // 8] |= 1 << (codepoint % 8)
        except UnicodeError:
            continue
    # The lossless Python repertoire matches .NET CP932 with exception fallback.
    root = Path(__file__).resolve().parent.parent
    resource = root / "crates/translation/resources/cp932-roundtrip.bin"
    resource.write_bytes(repertoire)


if __name__ == "__main__":
    main()
