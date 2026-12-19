"""Parameterized KiriKiri CxEncryption (cxdec) primitives and embedded-PE scanner.

The parameterized Cx expression generator and symmetric two-segment + sparse-byte
transform follow GARbro's ArcFormats/KiriKiri/KiriKiriCx.cs (MIT).
Copyright (C) 2014-2018 by morkt

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:
The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.
THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

This component supplies general, game-independent building blocks only. Callers
must supply parameters derived from the target executable/plugin and verify
multiple real archive members against plaintext Adler-32 checksums.
"""
from functools import lru_cache
import hashlib
import json
from pathlib import Path
import struct
import sys
import zlib

MASK32 = 0xFFFFFFFF
MAX_SCAN_BINARY = 64 << 20
MAX_UNPACKED_PE = 8 << 20
CONTROL_MARKER = b" Encryption control block"
INVERTED_CONTROL_MARKER = bytes(b ^ 0xFF for b in CONTROL_MARKER)
CXDEC_TPM_DATA_MARKER = b"--data--"
LCG_MULTIPLIER_LE = struct.pack("<I", 1103515245)
ZLIB_HEADERS = (b"\x78\x9c", b"\x78\xda", b"\x78\x01", b"\x78\x5e")
_XOR_TABLES = tuple(bytes(i ^ k for i in range(256)) for k in range(256))

PROLOG_OPS = {"imm": 0, "const": 0, "arg": 1, "table": 2, "control": 2}
ODD_OPS = {
    "shr": 0,
    "shl": 1,
    "add": 2,
    "sub_first_second": 3,
    "sub_ab": 3,
    "mul": 4,
    "sub_second_first": 5,
    "sub_ba": 5,
}
EVEN_OPS = {
    "not": 0,
    "dec": 1,
    "neg": 2,
    "inc": 3,
    "table": 4,
    "control": 4,
    "bit_swap": 5,
    "swap": 5,
    "xor_imm": 6,
    "xor": 6,
    "add_sub_imm": 7,
    "imm": 7,
}
# Slot order of standard Kirikiri cxdec.tpm `--data--` PARAMS (compared via `rem == params[slot]`).
CXDEC_TPM_EVEN_SLOTS = (
    "not",
    "neg",
    "inc",
    "dec",
    "bit_swap",
    "xor_imm",
    "add_sub_imm",
    "table",
)
CXDEC_TPM_ODD_SLOTS = (
    "add",
    "sub_second_first",
    "sub_first_second",
    "mul",
    "shl",
    "shr",
)
CXDEC_TPM_PROLOG_SLOTS = ("imm", "arg", "table")


class _CodeOverflow(Exception):
    pass


def _normalize_order(order, mapping, expected_len, label):
    result = []
    for item in order:
        if isinstance(item, str):
            if item not in mapping:
                raise ValueError(f"unknown {label} operation: {item}")
            result.append(mapping[item])
        elif type(item) is int and 0 <= item < expected_len:
            result.append(item)
        else:
            raise ValueError(f"invalid {label} entry: {item!r}")
    if len(result) != expected_len or sorted(result) != list(range(expected_len)):
        raise ValueError(f"{label} must be a permutation of 0..{expected_len - 1}")
    return tuple(result)


def lcg_random(seed):
    """Standard KiriKiri CxProgram LCG word generator."""
    state = seed & MASK32

    def next_word():
        nonlocal state
        old = state
        state = (1103515245 * old + 12345) & MASK32
        return (state ^ (old << 16) ^ (old >> 16)) & MASK32

    return next_word


def mt19937_random(seed):
    """Standard 32-bit MT19937 (init_genrand / genrand_int32) word generator."""
    mt = [0] * 624
    mt[0] = seed & MASK32
    for i in range(1, 624):
        prev = mt[i - 1]
        mt[i] = (1812433253 * (prev ^ (prev >> 30)) + i) & MASK32
    index = 624

    def twist():
        nonlocal index
        for i in range(624):
            y = (mt[i] & 0x80000000) | (mt[(i + 1) % 624] & 0x7FFFFFFF)
            nxt = mt[(i + 397) % 624] ^ (y >> 1)
            if y & 1:
                nxt ^= 0x9908B0DF
            mt[i] = nxt & MASK32
        index = 0

    def next_word():
        nonlocal index
        if index >= 624:
            twist()
        y = mt[index]
        index += 1
        y ^= y >> 11
        y ^= (y << 7) & 0x9D2C5680
        y ^= (y << 15) & 0xEFC60000
        y ^= y >> 18
        return y & MASK32

    return next_word


def invert_branch_order(slot_values, slot_ops, label="branch_order"):
    """Convert a native `rem == params[slot]` byte table into a `CxProgram` `rem -> op` tuple."""
    values = tuple(slot_values)
    ops = tuple(slot_ops)
    expected = len(ops)
    if len(values) != expected:
        raise ValueError(f"{label} length mismatch: expected {expected}, got {len(values)}")
    result = [None] * expected
    for slot_idx, rem in enumerate(values):
        if type(rem) is not int or not 0 <= rem < expected or result[rem] is not None:
            raise ValueError(f"{label} must be a permutation of 0..{expected - 1}")
        result[rem] = ops[slot_idx]
    return tuple(result)


def parse_cxdec_tpm_params(params):
    """Decode standard Kirikiri cxdec.tpm `--data--` PARAMS (18 or 22 bytes).

    Layout:
      params[0:8]   -> even branch compare targets (not, neg, inc, dec, bit_swap, xor_imm, add_sub_imm, table)
      params[8:14]  -> odd branch compare targets  (add, sub_second_first, sub_first_second, mul, shl, shr)
      params[14:17] -> prolog compare targets      (imm, arg, table)
      params[17]    -> bit 7 selects MT19937 PRNG (0=LCG, 1=MT19937); bit 0 selects dual-table XOR mode (1 or 2)
      params[18:22] -> optional u16 LE mask and u16 LE offset
    """
    if not isinstance(params, (bytes, bytearray, memoryview)):
        raise TypeError("cxdec.tpm PARAMS must be bytes-like")
    raw = bytes(params)
    if len(raw) < 18:
        raise ValueError("cxdec.tpm PARAMS must be at least 18 bytes")
    flags = raw[17]
    mask = struct.unpack_from("<H", raw, 18)[0] if len(raw) >= 22 else None
    offset = struct.unpack_from("<H", raw, 20)[0] if len(raw) >= 22 else None
    return dict(
        length=len(raw),
        evenOrder=invert_branch_order(raw[0:8], CXDEC_TPM_EVEN_SLOTS, "even_slots"),
        oddOrder=invert_branch_order(raw[8:14], CXDEC_TPM_ODD_SLOTS, "odd_slots"),
        prologOrder=invert_branch_order(raw[14:17], CXDEC_TPM_PROLOG_SLOTS, "prolog_slots"),
        flags=flags,
        useMt19937=bool(flags & 0x80),
        tableMode=(flags & 1) + 1,
        mask=mask,
        offset=offset,
    )


def resolve_cxdec_tpm_table(table_bytes, *, table_mode=1):
    """Return the active 4096-byte control table from a 4 KiB or 8 KiB cxdec.tpm TABLE blob."""
    if not isinstance(table_bytes, (bytes, bytearray, memoryview)):
        raise TypeError("cxdec.tpm TABLE must be bytes-like")
    raw = bytes(table_bytes)
    if len(raw) < 4096:
        raise ValueError("cxdec.tpm TABLE must be at least 4096 bytes")
    if len(raw) >= 8192 and table_mode == 2:
        return bytes(a ^ b for a, b in zip(raw[:4096], raw[4096:8192]))
    return raw[:4096]


def extract_cxdec_tpm_data(data):
    """Locate and parse a standard Kirikiri cxdec.tpm `--data--` KV resource block.

    Returns None when no valid `--data--` block with PARAMS/TABLE is found.
    """
    if not isinstance(data, (bytes, bytearray, memoryview)):
        raise TypeError("binary data must be bytes-like")
    raw = bytes(data)
    pos = 0
    while True:
        found = raw.find(CXDEC_TPM_DATA_MARKER, pos)
        if found < 0:
            return None
        pos = found + len(CXDEC_TPM_DATA_MARKER)
        cursor = pos
        entries = {}
        entry_meta = {}
        total_val_bytes = 0
        valid = True
        for _ in range(16):
            if cursor >= len(raw):
                valid = False
                break
            nul = raw.find(b"\0", cursor, min(len(raw), cursor + 65))
            if nul < 0:
                valid = False
                break
            if nul == cursor:
                break
            key_bytes = raw[cursor:nul]
            if not all(32 <= b < 127 for b in key_bytes):
                valid = False
                break
            if nul + 3 > len(raw):
                valid = False
                break
            val_len = struct.unpack_from("<H", raw, nul + 1)[0]
            val_off = nul + 3
            if val_off + val_len > len(raw) or total_val_bytes + val_len > (128 << 10):
                valid = False
                break
            key = key_bytes.decode("ascii")
            entries[key] = raw[val_off : val_off + val_len]
            entry_meta[key] = dict(offset=val_off, offsetHex=f"0x{val_off:x}", length=val_len)
            total_val_bytes += val_len
            cursor = val_off + val_len
        if not valid or not ({"PARAMS", "TABLE"} & entries.keys()):
            continue
        parsed_params = None
        if "PARAMS" in entries:
            try:
                parsed_params = parse_cxdec_tpm_params(entries["PARAMS"])
            except ValueError:
                parsed_params = None
        table_bytes = entries.get("TABLE")
        effective_table = None
        if table_bytes is not None and len(table_bytes) >= 4096:
            mode = parsed_params["tableMode"] if parsed_params is not None else 1
            effective_table = resolve_cxdec_tpm_table(table_bytes, table_mode=mode)
        return dict(
            markerOffset=found,
            markerOffsetHex=f"0x{found:x}",
            entries=entry_meta,
            paramsBytes=entries.get("PARAMS"),
            tableBytes=table_bytes,
            parsedParams=parsed_params,
            effectiveTable=effective_table,
        )


def _summarize_cxdec_tpm_data(data):
    extracted = extract_cxdec_tpm_data(data)
    if extracted is None:
        return None
    summary = dict(
        markerOffset=extracted["markerOffset"],
        markerOffsetHex=extracted["markerOffsetHex"],
        entries=extracted["entries"],
    )
    parsed = extracted["parsedParams"]
    if parsed is not None:
        summary["hasValidParams"] = True
        summary["useMt19937"] = parsed["useMt19937"]
        summary["tableMode"] = parsed["tableMode"]
        summary["flags"] = f"0x{parsed['flags']:02x}"
        if parsed["mask"] is not None:
            summary["mask"] = f"0x{parsed['mask']:x}"
            summary["offset"] = f"0x{parsed['offset']:x}"
    else:
        summary["hasValidParams"] = False
    summary["hasControlTable"] = extracted["effectiveTable"] is not None
    return summary


def cx_transform(data, entry_hash, mask, offset, execute_xcode, *, second_key=None):
    """Apply symmetric two-segment + two-sparse-byte Cx XOR transform.

    execute_xcode(key) returns (ret1, ret2) as 32-bit unsigned integers where
    ret1 supplies the segment/sparse XOR bytes and ret2 packs (key1 << 16) | key2.
    """
    if (not isinstance(data, (bytes, bytearray, memoryview))
            or type(entry_hash) is not int or not 0 <= entry_hash <= MASK32
            or type(mask) is not int or not 0 <= mask <= MASK32
            or type(offset) is not int or offset < 0):
        raise ValueError("invalid Cx transform arguments")
    raw = bytes(data)
    length = len(raw)
    if length == 0:
        return b""
    boundary = min(length, (entry_hash & mask) + offset)
    second = (
        second_key(entry_hash) & MASK32
        if second_key is not None
        else ((entry_hash >> 16) ^ entry_hash) & MASK32
    )
    out = bytearray(length)
    for start, end, key in ((0, boundary, entry_hash), (boundary, length, second)):
        if start >= end:
            continue
        value, positions = execute_xcode(key)
        value &= MASK32
        positions &= MASK32
        key1 = (positions >> 16) & 0xFFFF
        key2 = positions & 0xFFFF
        if key1 == key2:
            key2 += 1
        seg_mask = (value & 0xFF) or 1
        out[start:end] = raw[start:end].translate(_XOR_TABLES[seg_mask])
        if start <= key2 < end:
            out[key2] ^= (value >> 16) & 0xFF
        if start <= key1 < end:
            out[key1] ^= (value >> 8) & 0xFF
    return bytes(out)


class CxProgram:
    """Parameterized KiriKiri Cx expression generator and evaluator (no native execution).

    control_block may be 1024 uint32 integers or 4096 raw little-endian bytes.
    Set invert_control=True when loading a bitwise-complemented control table.
    Branch orders map remainder -> operation (`order[rnd() % N]`) and accept either
    GARbro integer IDs or readable operation names:
      prolog_order:     0='imm', 1='arg', 2='table'
      odd_branch_order: 0='shr', 1='shl', 2='add', 3='sub_first_second',
                        4='mul', 5='sub_second_first'
      even_branch_order: 0='not', 1='dec', 2='neg', 3='inc', 4='table',
                         5='bit_swap', 6='xor_imm', 7='add_sub_imm'
    Note: native plugins that compare `rem == params[slot]` store the inverse
    permutation in their own slot order; use `invert_branch_order` or
    `CxProgram.from_cxdec_tpm_params` instead of passing raw compare bytes directly.
    """

    @classmethod
    def from_cxdec_tpm_params(cls, table_bytes, params_bytes, *, table_mode=None, **kwargs):
        """Construct a CxProgram from standard cxdec.tpm `--data--` TABLE and PARAMS blobs."""
        parsed = parse_cxdec_tpm_params(params_bytes)
        mode = parsed["tableMode"] if table_mode is None else table_mode
        control = resolve_cxdec_tpm_table(table_bytes, table_mode=mode)
        kwargs.setdefault("prng_factory", mt19937_random if parsed["useMt19937"] else lcg_random)
        return cls(
            control,
            prolog_order=parsed["prologOrder"],
            odd_branch_order=parsed["oddOrder"],
            even_branch_order=parsed["evenOrder"],
            **kwargs,
        )

    def __init__(
        self,
        control_block,
        prolog_order=(0, 1, 2),
        odd_branch_order=(0, 1, 2, 3, 4, 5),
        even_branch_order=(0, 1, 2, 3, 4, 5, 6, 7),
        *,
        invert_control=False,
        prng_factory=lcg_random,
        max_code_size=128,
        max_depth=5,
        prolog_size=9,
        epilog_size=6,
        seed_mask=127,
        key_shift=7,
    ):
        if isinstance(control_block, (bytes, bytearray, memoryview)):
            if len(control_block) != 4096:
                raise ValueError("raw Cx control_block must be exactly 4096 bytes")
            words = struct.unpack("<1024I", control_block)
        else:
            words = tuple(control_block)
            if len(words) != 1024 or any(type(w) is not int or not 0 <= w <= MASK32 for w in words):
                raise ValueError("Cx control_block must contain 1024 uint32 words")
        self.control = tuple((w ^ MASK32) if invert_control else w for w in words)
        self.prolog = _normalize_order(prolog_order, PROLOG_OPS, 3, "prolog_order")
        self.odd = _normalize_order(odd_branch_order, ODD_OPS, 6, "odd_branch_order")
        self.even = _normalize_order(even_branch_order, EVEN_OPS, 8, "even_branch_order")
        self.prng_factory = prng_factory
        self.max_code_size = max_code_size
        self.max_depth = max_depth
        self.prolog_size = prolog_size
        self.epilog_size = epilog_size
        self.seed_mask = seed_mask
        self.key_shift = key_shift
        self._compiled = lru_cache(maxsize=max(128, seed_mask + 1))(self._build_ast)

    def _build_ast(self, seed):
        rnd = self.prng_factory(seed)
        size = 0

        def add(cost):
            nonlocal size
            if size + cost > self.max_code_size:
                raise _CodeOverflow
            size += cost

        def body(stage, odd=True):
            if stage == 1:
                kind = self.prolog[rnd() % 3]
                if kind == 1:
                    add(2)
                    return ("arg",)
                if kind == 0:
                    add(1)
                    value = rnd()
                    add(4)
                    return ("const", value)
                add(7)
                index = rnd() & 1023
                add(4)
                return ("table", ("const", index))
            if odd:
                add(1)
                first = body(stage - 1, bool(rnd() & 1))
                add(2)
                second = body(stage - 1, bool(rnd() & 1))
                op = self.odd[rnd() % 6]
                add((9, 9, 2, 4, 3, 2)[op])
                add(1)
                return ("odd", op, first, second)
            node = body(stage - 1, bool(rnd() & 1))
            op = self.even[rnd() & 7]
            if op <= 3:
                add((2, 1, 2, 1)[op])
                return ("unary", op, node)
            if op == 4:
                add(13)
                return ("table", node)
            if op == 5:
                add(21)
                return ("swap", node)
            if op == 6:
                add(1)
                value = rnd()
                add(4)
                return ("xor", node, value)
            positive = bool(rnd() & 1)
            add(1)
            value = rnd()
            add(4)
            return ("add", node, value if positive else -value)

        for stage in range(self.max_depth, 0, -1):
            size = 0  # PRNG state intentionally continues across overflow retries.
            try:
                add(self.prolog_size)
                tree = body(stage, True)
                add(self.epilog_size)
                return tree
            except _CodeOverflow:
                pass
        raise ValueError("Cx expression exceeds maximum generated code size")

    def evaluate(self, node, arg):
        kind = node[0]
        if kind == "arg":
            return arg & MASK32
        if kind == "const":
            return node[1] & MASK32
        if kind == "table":
            return self.control[self.evaluate(node[1], arg) & 1023]
        if kind == "unary":
            a = self.evaluate(node[2], arg)
            return (~a, a - 1, -a, a + 1)[node[1]] & MASK32
        if kind == "swap":
            a = self.evaluate(node[1], arg)
            return (((a & 0xAAAAAAAA) >> 1) | ((a & 0x55555555) << 1)) & MASK32
        if kind == "xor":
            return (self.evaluate(node[1], arg) ^ node[2]) & MASK32
        if kind == "add":
            return (self.evaluate(node[1], arg) + node[2]) & MASK32
        if kind == "odd":
            first = self.evaluate(node[2], arg)
            second = self.evaluate(node[3], arg)
            op = node[1]
            if op == 0:
                return (second >> (first & 15)) & MASK32
            if op == 1:
                return (second << (first & 15)) & MASK32
            if op == 2:
                return (second + first) & MASK32
            if op == 3:
                return (first - second) & MASK32
            if op == 4:
                return (second * first) & MASK32
            return (second - first) & MASK32
        raise ValueError(f"unknown Cx AST node: {kind}")

    def execute(self, key):
        key &= MASK32
        tree = self._compiled(key & self.seed_mask)
        arg = key >> self.key_shift
        return self.evaluate(tree, arg), self.evaluate(tree, (~arg) & MASK32)


class CxScheme:
    """Combines split parameters and a CxProgram (or custom execute_xcode callable)."""

    def __init__(self, mask, offset, program, *, second_key=None):
        self.mask = mask
        self.offset = offset
        self.execute_xcode = program.execute if hasattr(program, "execute") else program
        self.second_key = second_key

    def transform(self, data, entry_hash):
        return cx_transform(
            data,
            entry_hash,
            self.mask,
            self.offset,
            self.execute_xcode,
            second_key=self.second_key,
        )

    def decode_checked(self, raw_data, entry_hash, *, protected=True):
        plain = self.transform(raw_data, entry_hash) if protected else bytes(raw_data)
        if (zlib.adler32(plain) & MASK32) != (entry_hash & MASK32):
            raise ValueError("Cx decrypted plaintext Adler-32 mismatch")
        return plain


def scheme_from_cxdec_tpm_pe(
    pe_bytes,
    *,
    mask=None,
    offset=None,
    second_key=None,
    table_mode=None,
    **program_kwargs,
):
    """Build a CxScheme directly from a standard cxdec.tpm PE containing `--data--` PARAMS/TABLE.

    Callers must still verify the resulting scheme on real protected archive members
    against plaintext Adler-32 (and format checks such as PSB\\0 / SceneText).
    """
    extracted = extract_cxdec_tpm_data(pe_bytes)
    if (
        extracted is None
        or extracted["paramsBytes"] is None
        or extracted["tableBytes"] is None
        or extracted["parsedParams"] is None
    ):
        raise ValueError("PE image does not contain valid cxdec.tpm --data-- PARAMS and TABLE")
    parsed = extracted["parsedParams"]
    resolved_mask = parsed["mask"] if mask is None else mask
    resolved_offset = parsed["offset"] if offset is None else offset
    if resolved_mask is None or resolved_offset is None:
        raise ValueError("cxdec.tpm PARAMS omits mask/offset; supply them explicitly")
    program = CxProgram.from_cxdec_tpm_params(
        extracted["tableBytes"],
        extracted["paramsBytes"],
        table_mode=table_mode,
        **program_kwargs,
    )
    return CxScheme(resolved_mask, resolved_offset, program, second_key=second_key)


def verify_members(
    samples,
    transform_fn,
    *,
    min_members=2,
    require_distinct_lengths=False,
    expected_magic=None,
    check_plaintext=None,
):
    """Verify a candidate filter on (raw_bytes, adler32) pairs via plaintext Adler-32.

    Optional gates can also require distinct member lengths, a leading magic
    prefix (such as b'PSB\\0'), and a plaintext callback (such as SceneText).
    """
    extended = (
        require_distinct_lengths
        or expected_magic is not None
        or check_plaintext is not None
    )
    if expected_magic is not None and not isinstance(expected_magic, (bytes, bytearray)):
        raise TypeError("expected_magic must be bytes")
    verified = 0
    lengths = set()
    for raw_data, expected_adler in samples:
        plain = transform_fn(raw_data, expected_adler)
        if (zlib.adler32(plain) & MASK32) != (expected_adler & MASK32):
            result = dict(passed=False, verified=verified, expected=f"{expected_adler:08x}")
            if extended:
                result["reason"] = "adler32_mismatch"
                result["distinctLengths"] = len(lengths)
            return result
        if expected_magic is not None and not plain.startswith(expected_magic):
            return dict(
                passed=False,
                verified=verified,
                expected=f"{expected_adler:08x}",
                reason="magic_mismatch",
                distinctLengths=len(lengths),
            )
        if check_plaintext is not None:
            try:
                ok = check_plaintext(plain)
            except Exception as error:
                return dict(
                    passed=False,
                    verified=verified,
                    expected=f"{expected_adler:08x}",
                    reason=f"check_plaintext_error: {error}",
                    distinctLengths=len(lengths),
                )
            if ok is False:
                return dict(
                    passed=False,
                    verified=verified,
                    expected=f"{expected_adler:08x}",
                    reason="check_plaintext_rejected",
                    distinctLengths=len(lengths),
                )
        verified += 1
        lengths.add(len(plain))
    passed = verified >= min_members and (
        not require_distinct_lengths or len(lengths) >= min_members
    )
    if not extended:
        return dict(passed=passed, verified=verified)
    result = dict(passed=passed, verified=verified, distinctLengths=len(lengths))
    if not passed:
        result["reason"] = (
            "insufficient_distinct_lengths"
            if verified >= min_members
            else "insufficient_members"
        )
    return result


def _find_all(data, needle, limit=16):
    hits = []
    pos = 0
    while len(hits) < limit:
        found = data.find(needle, pos)
        if found < 0:
            break
        hits.append(f"0x{found:x}")
        pos = found + 1
    return hits


def _parse_pe_summary(pe):
    if len(pe) < 0x40 or pe[:2] != b"MZ":
        return None
    pe_off, = struct.unpack_from("<I", pe, 0x3C)
    if pe_off + 24 > len(pe) or pe[pe_off:pe_off + 4] != b"PE\0\0":
        return None
    machine, num_sections = struct.unpack_from("<HH", pe, pe_off + 4)
    opt_size, = struct.unpack_from("<H", pe, pe_off + 20)
    opt_off = pe_off + 24
    sec_off = opt_off + opt_size
    if sec_off + num_sections * 40 > len(pe) or opt_size < 2:
        return None
    magic, = struct.unpack_from("<H", pe, opt_off)
    is_pe32_plus = magic == 0x20B
    export_dir_off = opt_off + (112 if is_pe32_plus else 96)
    sections = []
    for i in range(num_sections):
        entry = sec_off + i * 40
        vsize, vaddr, rsize, rptr = struct.unpack_from("<IIII", pe, entry + 8)
        sections.append((vaddr, max(vsize, rsize), rptr, rsize))

    def rva_to_off(rva):
        for vaddr, span, rptr, rsize in sections:
            if vaddr <= rva < vaddr + span:
                delta = rva - vaddr
                if delta < rsize and rptr + delta < len(pe):
                    return rptr + delta
        return None

    def read_cstr(rva):
        off = rva_to_off(rva)
        if off is None:
            return None
        end = pe.find(b"\0", off, min(len(pe), off + 256))
        if end < 0:
            return None
        return pe[off:end].decode("ascii", errors="replace")

    dll_name = None
    exports = []
    if export_dir_off + 8 <= sec_off:
        exp_rva, exp_size = struct.unpack_from("<II", pe, export_dir_off)
        if exp_rva and exp_size:
            exp_off = rva_to_off(exp_rva)
            if exp_off is not None and exp_off + 40 <= len(pe):
                name_rva = struct.unpack_from("<I", pe, exp_off + 12)[0]
                num_names = min(struct.unpack_from("<I", pe, exp_off + 24)[0], 32)
                names_rva = struct.unpack_from("<I", pe, exp_off + 32)[0]
                dll_name = read_cstr(name_rva)
                names_off = rva_to_off(names_rva)
                if names_off is not None and names_off + num_names * 4 <= len(pe):
                    for idx in range(num_names):
                        sym_rva, = struct.unpack_from("<I", pe, names_off + idx * 4)
                        sym = read_cstr(sym_rva)
                        if sym:
                            exports.append(sym)
    arch = "x64" if is_pe32_plus else ("x86" if magic == 0x10B else f"0x{machine:x}")
    summary = dict(
        architecture=arch,
        dllName=dll_name,
        exports=exports[:16],
        hasV2Link="V2Link" in exports or b"V2Link" in pe,
        hasFilterName=b"TVPSetXP3ArchiveExtractionFilter" in pe,
        hasCxdecText=b"cxdec" in pe.lower(),
        controlMarkerOffsets=_find_all(pe, CONTROL_MARKER, 4),
        invertedControlMarkerOffsets=_find_all(pe, INVERTED_CONTROL_MARKER, 4),
        lcgOffsets=_find_all(pe, LCG_MULTIPLIER_LE, 8),
    )
    tpm_data = _summarize_cxdec_tpm_data(pe)
    if tpm_data is not None:
        summary["cxdecTpmData"] = tpm_data
    return summary


def scan_cx_binary(data, *, max_blobs=16, max_unpacked=MAX_UNPACKED_PE):
    """Scan a binary for raw Cx indicators and zlib-compressed embedded PE modules."""
    if not isinstance(data, (bytes, bytearray, memoryview)):
        raise TypeError("binary data must be bytes-like")
    if len(data) > MAX_SCAN_BINARY:
        raise ValueError("binary exceeds 64 MiB scan budget")
    raw = bytes(data)
    view = memoryview(raw)
    embedded = []
    seen_ranges = []
    for hdr in ZLIB_HEADERS:
        pos = 0
        while len(embedded) < max_blobs:
            found = raw.find(hdr, pos)
            if found < 0:
                break
            pos = found + 2
            if any(start <= found < end for start, end in seen_ranges):
                continue
            try:
                head = zlib.decompressobj().decompress(view[found:found + 512], 64)
            except zlib.error:
                continue
            if not head.startswith(b"MZ"):
                continue
            try:
                dec = zlib.decompressobj()
                tail = view[found:]
                pe = dec.decompress(tail, max_unpacked + 1)
                if len(pe) > max_unpacked or not dec.eof:
                    continue
            except zlib.error:
                continue
            summary = _parse_pe_summary(pe)
            if summary is None:
                continue
            packed_len = len(tail) - len(dec.unused_data)
            seen_ranges.append((found, found + packed_len))
            prefix_header = None
            if found >= 8:
                u0, u1 = struct.unpack_from("<II", raw, found - 8)
                if (u0, u1) == (len(pe), packed_len):
                    prefix_header = dict(offset=f"0x{found - 8:x}", layout="unpacked_u32,packed_u32")
                elif (u0, u1) == (packed_len, len(pe)):
                    prefix_header = dict(offset=f"0x{found - 8:x}", layout="packed_u32,unpacked_u32")
            embedded.append(
                dict(
                    offset=found,
                    offsetHex=f"0x{found:x}",
                    packedBytes=packed_len,
                    unpackedBytes=len(pe),
                    sha256=hashlib.sha256(pe).hexdigest(),
                    prefixHeader=prefix_header,
                    **summary,
                )
            )
    embedded.sort(key=lambda item: item["offset"])
    report = dict(
        protocolVersion=1,
        operation="scan_binary",
        success=True,
        bytes=len(raw),
        controlMarkerOffsets=_find_all(raw, CONTROL_MARKER),
        invertedControlMarkerOffsets=_find_all(raw, INVERTED_CONTROL_MARKER),
        lcgOffsets=_find_all(raw, LCG_MULTIPLIER_LE),
        embeddedPeCount=len(embedded),
        embeddedPe=embedded,
    )
    tpm_data = _summarize_cxdec_tpm_data(raw)
    if tpm_data is not None:
        report["cxdecTpmData"] = tpm_data
    return report


def decompress_embedded_pe(
    data,
    offset=0,
    *,
    expected_sha256=None,
    max_unpacked=MAX_UNPACKED_PE,
):
    """Decompress and validate one embedded zlib PE image in memory.

    Returns (pe_bytes, metadata_dict). When expected_sha256 is supplied, verifies
    an exact lowercase SHA-256 match to prevent misidentifying unrelated games.
    """
    if not isinstance(data, (bytes, bytearray, memoryview)):
        raise TypeError("binary data must be bytes-like")
    if type(offset) is not int or not 0 <= offset < len(data):
        raise ValueError("embedded PE offset out of range")
    view = memoryview(data)
    dec = zlib.decompressobj()
    tail = view[offset:]
    pe = dec.decompress(tail, max_unpacked + 1)
    if len(pe) > max_unpacked or not dec.eof:
        raise ValueError("zlib stream truncated or exceeds unpacked PE budget")
    summary = _parse_pe_summary(pe)
    if summary is None:
        raise ValueError("decompressed payload is not a valid PE image")
    packed_len = len(tail) - len(dec.unused_data)
    digest = hashlib.sha256(pe).hexdigest()
    if expected_sha256 is not None:
        if not isinstance(expected_sha256, str) or digest != expected_sha256.strip().lower():
            raise ValueError("embedded PE sha256 mismatch")
    meta = dict(
        offset=offset,
        offsetHex=f"0x{offset:x}",
        packedBytes=packed_len,
        unpackedBytes=len(pe),
        sha256=digest,
        **summary,
    )
    return pe, meta


def find_embedded_pe(
    data,
    *,
    expected_sha256=None,
    offset=None,
    max_blobs=16,
    max_unpacked=MAX_UNPACKED_PE,
):
    """Locate, verify, and decompress an embedded zlib PE plugin in memory.

    When offset is provided, attempts O(1) decompression at that offset first;
    if expected_sha256 is also given and offset does not match, falls back to
    scan_cx_binary to find a matching embedded PE elsewhere in data.
    """
    if not isinstance(data, (bytes, bytearray, memoryview)):
        raise TypeError("binary data must be bytes-like")
    if len(data) > MAX_SCAN_BINARY:
        raise ValueError("binary exceeds 64 MiB scan budget")
    target_hash = expected_sha256.strip().lower() if isinstance(expected_sha256, str) else None
    if offset is not None:
        try:
            return decompress_embedded_pe(
                data, offset, expected_sha256=target_hash, max_unpacked=max_unpacked
            )
        except (ValueError, zlib.error):
            if target_hash is None:
                raise
    report = scan_cx_binary(data, max_blobs=max_blobs, max_unpacked=max_unpacked)
    candidates = report["embeddedPe"]
    if target_hash is not None:
        candidates = [item for item in candidates if item["sha256"] == target_hash]
    if not candidates:
        raise ValueError("matching embedded PE not found")
    if len(candidates) > 1 and target_hash is None:
        raise ValueError("multiple embedded PE images found; specify expected_sha256 or offset")
    return decompress_embedded_pe(
        data, candidates[0]["offset"], expected_sha256=target_hash, max_unpacked=max_unpacked
    )


def _safe_relative_path(root, relative):
    normalized = relative.replace("\\", "/")
    if (
        ":" in normalized
        or normalized.startswith("/")
        or any(part in ("", ".", "..") for part in normalized.split("/"))
    ):
        raise ValueError("invalid relative resource path")
    base = Path(root).resolve()
    target = (base / normalized).resolve()
    if not target.is_relative_to(base):
        raise ValueError("resource path escapes sourceDirectory")
    return target


def _probe_limits(request):
    limits = request.get("probeReadLimits") or {}
    max_ranges = int(limits.get("maxTotalRanges") or limits.get("maxRanges") or 64)
    max_single = int(limits.get("maxSingleReadBytes") or limits.get("maxRangeBytes") or (1 << 20))
    max_total = int(limits.get("maxTotalReadBytes") or limits.get("maxTotalBytes") or (8 << 20))
    return max(1, max_ranges), max(4096, min(1 << 20, max_single)), max(4096, max_total)


def _assemble_probe_slice(request, path, header_bytes, offset, length):
    """Assemble [offset, offset + length) from initial header + cumulative probeRanges.

    Returns (bytes_or_none, missing_chunks) where missing_chunks is a list of
    (chunk_offset, chunk_length) intervals not yet covered.
    """
    end = offset + length
    blocks = []
    if header_bytes > 0:
        head_end = min(header_bytes, end)
        if head_end > offset:
            head_path = _safe_relative_path(request["sourceDirectory"], path)
            blocks.append((0, head_path.read_bytes()))
    for item in request.get("probeRanges") or ():
        if item.get("path") != path:
            continue
        r_off = int(item["offset"])
        r_len = int(item["length"])
        if r_off < end and r_off + r_len > offset:
            data = Path(item["dataPath"]).read_bytes()
            blocks.append((r_off, data))
    blocks.sort(key=lambda pair: pair[0])

    out = bytearray()
    missing = []
    cursor = offset
    for start, data in blocks:
        stop = start + len(data)
        if stop <= cursor:
            continue
        if start > cursor:
            missing.append((cursor, min(start, end) - cursor))
            cursor = min(start, end)
            if cursor >= end:
                break
        if start <= cursor < stop:
            take_end = min(stop, end)
            if not missing:
                out.extend(data[cursor - start : take_end - start])
            cursor = take_end
            if cursor >= end:
                break
    if cursor < end:
        missing.append((cursor, end - cursor))
    if missing:
        return None, missing
    return bytes(out), []


def probe_embedded_pe(
    request,
    *,
    offset,
    packed_bytes,
    expected_sha256,
    extensions=(".exe",),
    max_unpacked=MAX_UNPACKED_PE,
):
    """Match an embedded zlib PE plugin strictly within CLI v1 probe range budgets.

    Returns:
      {"status": "matched", "path": rel_path, "pe": pe_bytes, "metadata": meta}
      {"status": "read", "probeReads": [{"path": ..., "offset": ..., "length": ...}, ...]}
      {"status": "unmatched"}
    """
    if type(offset) is not int or offset < 0 or type(packed_bytes) is not int or packed_bytes <= 0:
        raise ValueError("offset must be >= 0 and packed_bytes must be > 0")
    if not isinstance(expected_sha256, str) or len(expected_sha256.strip()) != 64:
        raise ValueError("expected_sha256 must be a 64-char hex digest")
    exts = tuple(ext.lower() for ext in extensions)
    probe_files = request.get("probeFiles")
    if probe_files is None:
        source_dir = Path(request["sourceDirectory"])
        candidates = request.get("resourceFiles") or []
        probe_files = []
        for rel in candidates:
            full = _safe_relative_path(source_dir, rel)
            if full.is_file():
                size = full.stat().st_size
                probe_files.append(dict(path=rel, length=size, headerBytes=size))
    existing_ranges = request.get("probeRanges") or ()
    max_ranges, max_single, max_total = _probe_limits(request)
    used_ranges = len(existing_ranges)
    used_bytes = sum(int(item.get("length", 0)) for item in existing_ranges)
    seen = {
        (item["path"], int(item["offset"]), int(item["length"]))
        for item in existing_ranges
    }

    reads = []
    for entry in probe_files:
        path = entry["path"]
        if not path.lower().endswith(exts):
            continue
        length = int(entry["length"])
        header_bytes = int(entry.get("headerBytes", 0))
        if length < offset + packed_bytes or header_bytes < 2:
            continue
        head_file = _safe_relative_path(request["sourceDirectory"], path)
        try:
            with head_file.open("rb") as stream:
                if stream.read(2) != b"MZ":
                    continue
        except OSError:
            continue
        payload, missing = _assemble_probe_slice(request, path, header_bytes, offset, packed_bytes)
        if missing:
            for chunk_off, chunk_len in missing:
                pos = chunk_off
                remain = chunk_len
                while remain > 0:
                    step = min(remain, max_single)
                    key = (path, pos, step)
                    if (
                        key not in seen
                        and used_ranges + len(reads) < max_ranges
                        and used_bytes + step <= max_total
                    ):
                        seen.add(key)
                        used_bytes += step
                        reads.append(dict(path=path, offset=pos, length=step))
                    pos += step
                    remain -= step
            continue
        try:
            pe, meta = decompress_embedded_pe(
                payload,
                0,
                expected_sha256=expected_sha256,
                max_unpacked=max_unpacked,
            )
            meta["offset"] = offset
            meta["offsetHex"] = f"0x{offset:x}"
            return dict(status="matched", path=path, pe=pe, metadata=meta)
        except (ValueError, zlib.error):
            continue
    if reads:
        return dict(status="read", probeReads=reads)
    return dict(status="unmatched")


def extract_embedded_pe(
    source_path,
    offset,
    output_path,
    *,
    expected_sha256=None,
    max_unpacked=MAX_UNPACKED_PE,
):
    """Decompress one verified embedded zlib PE stream to a new file."""
    source_path, output_path = Path(source_path), Path(output_path)
    if source_path.resolve() == output_path.resolve():
        raise ValueError("output path must differ from source binary")
    raw = source_path.read_bytes()
    if len(raw) > MAX_SCAN_BINARY:
        raise ValueError("binary exceeds 64 MiB scan budget")
    pe, meta = decompress_embedded_pe(
        raw, offset, expected_sha256=expected_sha256, max_unpacked=max_unpacked
    )
    output_path.parent.mkdir(parents=True, exist_ok=True)
    with output_path.open("xb") as stream:
        stream.write(pe)
    return dict(
        protocolVersion=1,
        operation="extract_embedded_pe",
        success=True,
        outputFile=str(output_path),
        **meta,
    )


def main():
    operation = "scan_binary"
    try:
        body = sys.stdin.buffer.read(65537)
        if len(body) > 65536:
            raise ValueError("request exceeds 64 KiB")
        request = json.loads(body)
        if not isinstance(request, dict) or request.get("operation") not in (
            "scan_binary",
            "extract_embedded_pe",
        ):
            raise ValueError("operation must be scan_binary or extract_embedded_pe")
        operation = request["operation"]
        if operation == "scan_binary":
            data = Path(request["input"]).read_bytes()
            result = scan_cx_binary(data)
        else:
            raw_off = request["offset"]
            offset = int(raw_off, 0) if isinstance(raw_off, str) else raw_off
            result = extract_embedded_pe(
                request["input"],
                offset,
                request["output"],
                expected_sha256=request.get("expectedSha256"),
            )
    except (OSError, ValueError, TypeError, KeyError, struct.error, zlib.error) as error:
        result = dict(protocolVersion=1, operation=operation, success=False, reason=str(error)[:400])
    print(json.dumps(result, ensure_ascii=True, separators=(",", ":")))
    return 0 if result["success"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
