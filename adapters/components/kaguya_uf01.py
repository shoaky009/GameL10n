"""KaGuYa UF01 XOR-FF text table with an embedded record-offset index.

The table starts with UF01 and the absolute index offset. Records are
type/length pairs followed by exactly length masked bytes. The index lists
every record's absolute offset. Untouched records retain their stored bytes.
"""
from dataclasses import dataclass
import json
import os
from pathlib import Path
import stat
import struct
import sys


FORMAT = 'kaguya-tblstr-uf01'
MAX_TABLE_BYTES = 64 << 20
MAX_RECORDS = 500_000
KINDS = {0: 'dialogue', 2: 'name', 3: 'choice'}


@dataclass
class Record:
    offset: int
    type: int
    raw: bytes
    text: str
    ordinal: int

    @property
    def payload(self):
        return self.raw[8:]


def read_table(data, decode=None, *, decode_record=None):
    """Check all boundaries and the embedded index, then decode each record."""
    if len(data) > MAX_TABLE_BYTES:
        raise ValueError('UF01 exceeds the 64 MiB table limit')
    if len(data) < 20 or not data.startswith(b'UF01'):
        raise ValueError('Missing UF01 text table header')
    index = struct.unpack_from('<I', data, 4)[0]
    if index < 16 or index > len(data) - 4 or (len(data) - index) % 4:
        raise ValueError('Invalid UF01 index offset or length')
    count = (len(data) - index) // 4
    if count > MAX_RECORDS:
        raise ValueError('UF01 record count limit exceeded')
    records = []
    cursor = 8
    for (address,) in struct.iter_unpack('<I', data[index:]):
        if address != cursor or cursor + 8 > index:
            raise ValueError('UF01 index does not exactly match record starts')
        kind, length = struct.unpack_from('<II', data, cursor)
        if kind not in KINDS or cursor + 8 + length > index:
            raise ValueError(f'Unsupported or truncated UF01 record at {cursor:#x}')
        end = cursor + 8 + length
        records.append(Record(cursor, kind, data[cursor:end], '', len(records)))
        cursor = end
    if cursor != index:
        raise ValueError('UF01 records do not exactly cover the record area')
    decode = decode or (lambda value: value.decode('cp932'))
    for record in records:
        record.text = (decode_record(record) if decode_record is not None else
                       decode(bytes(value ^ 255 for value in record.payload)))
        if not isinstance(record.text, str):
            raise ValueError('UF01 decoder must return text')
    return records


def locator(record):
    return f'record:{record.ordinal}'


def unit_id(path, record):
    return path + ':' + locator(record)


def units(path, records):
    return [dict(id=unit_id(path, record), resourcePath=path, locator=locator(record),
                 sourceText=record.text, context=f'UF01 record {record.ordinal}, type {record.type}',
                 speaker=None, kind=KINDS[record.type])
            for record in records if record.text.strip()]


def rebuild(path, records, translations, encode, **options):
    result, _ = rebuild_with_offsets(path, records, translations, encode, **options)
    return result


def rebuild_with_offsets(path, records, translations, encode, *, encode_record=None):
    """Return the rebuilt UF01 and every old-to-new record offset."""
    output = bytearray(b'UF01' + bytes(4))
    offsets = {}
    old_offset = 8
    for record in records:
        if len(offsets) >= MAX_RECORDS:
            raise ValueError('UF01 record count limit exceeded')
        if record.offset != old_offset or len(record.raw) < 8 or record.ordinal != len(offsets):
            raise ValueError('UF01 records must retain their original order and offsets')
        kind, length = struct.unpack_from('<II', record.raw)
        if kind != record.type or kind not in KINDS or length != len(record.payload):
            raise ValueError('UF01 record header disagrees with the original record')
        offsets[record.offset] = len(output)
        old_offset += len(record.raw)
        text = translations.get(unit_id(path, record), record.text)
        if not isinstance(text, str):
            raise ValueError('UF01 translation must be text')
        if text == record.text:
            raw = record.raw
        else:
            encoded = encode(text) if encode_record is None else encode_record(text, record)
            if not isinstance(encoded, bytes):
                raise ValueError('UF01 encoder must return bytes')
            raw = struct.pack('<II', kind, len(encoded)) + bytes(value ^ 255 for value in encoded)
        if len(output) + len(raw) + len(offsets) * 4 > MAX_TABLE_BYTES:
            raise ValueError('UF01 rebuild exceeds the 64 MiB table limit')
        output.extend(raw)
    if not offsets:
        raise ValueError('UF01 has no records')
    struct.pack_into('<I', output, 4, len(output))
    for address in offsets.values():
        output.extend(struct.pack('<I', address))
    return bytes(output), offsets


def _read_file(path):
    with Path(path).open('rb') as stream:
        if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
            raise ValueError('UF01 input must be a regular file')
        data = stream.read(MAX_TABLE_BYTES + 1)
    if len(data) > MAX_TABLE_BYTES:
        raise ValueError('UF01 input size limit exceeded')
    return data


def probe(input_path, sample_limit=2, *, check_roundtrip=True, check_translation=False):
    sample = '中文测试'
    try:
        sample.encode('cp932')
        can_encode = True
    except UnicodeEncodeError:
        can_encode = False
    result = dict(status='rejected', format=FORMAT, success=False, fieldCount=0,
                  parseStatus='failed', roundtripStatus='not-checked',
                  translationStatus='not-checked', runtimeTested=False, samples=[],
                  checks=dict(structure=None, index=None, encoding=None, byteRoundtrip=None),
                  encoding='cp932', cp932Chinese=dict(sample=sample, canEncode=can_encode,
                      scope='Encoding only; Chinese rendering requires independent runtime evidence'))
    try:
        if type(sample_limit) is not int or not 0 <= sample_limit <= 2:
            raise ValueError('sampleLimit must be an integer from 0 to 2')
        data = _read_file(input_path)
        records = read_table(data)
        result['parseStatus'] = 'passed'
        result['checks'].update(structure=True, index=True, encoding=True)
        result['fieldCount'] = sum(bool(record.text.strip()) for record in records)
        result['counts'] = dict(records=len(records),
                                types={str(kind): sum(r.type == kind for r in records) for kind in KINDS})
        path = str(input_path)
        encode = lambda text: text.encode('cp932')
        if check_roundtrip:
            result['roundtripStatus'] = 'failed'
            result['checks']['byteRoundtrip'] = rebuild(path, records, {}, encode) == data
            if not result['checks']['byteRoundtrip']:
                raise ValueError('UF01 original-byte roundtrip failed')
            result['roundtripStatus'] = 'passed'
        if check_translation:
            trial = next((r for r in records if r.text.strip()), None)
            result['translationStatus'] = 'inconclusive'
            result['translationScope'] = 'Representable CP932 edit only; Chinese runtime untested'
            if trial is not None:
                result['translationStatus'] = 'failed'
                result['representableEditStatus'] = 'failed'
                changed = trial.text + ' TEST'
                after = read_table(rebuild(path, records, {unit_id(path, trial): changed}, encode))
                if len(after) != len(records) or any(
                    before.type != current.type or before.ordinal != current.ordinal
                    or current.text != (changed if before is trial else before.text)
                    or (before is not trial and current.raw != before.raw)
                    for before, current in zip(records, after)
                ):
                    raise ValueError('UF01 edited-record readback failed')
                result['representableEditStatus'] = 'passed'
                result['translationStatus'] = 'inconclusive'
        for record in records if sample_limit else []:
            if record.text.strip():
                result['samples'].append(dict(locator=locator(record), type=record.type, text=record.text[:100]))
                if len(result['samples']) == sample_limit:
                    break
        if result['fieldCount']:
            result.update(status='matched', success=True, reason='UF01 XOR-FF CP932 table and embedded index matched')
        else:
            result.update(status='needs-evidence', success=True, reason='No nonblank text confirms text semantics')
    except (OSError, ValueError, TypeError) as error:
        result['reason'] = str(error)[:300]
        result['diagnostic'] = dict(errorType=type(error).__name__, message=result['reason'])
    return result


def main(request=None):
    try:
        if request is None:
            raw = sys.stdin.read(16_385)
            if len(raw) > 16_384:
                raise ValueError('Probe request exceeds 16 KiB')
            request = json.loads(raw)
        if not isinstance(request, dict) or request.get('operation') not in ('probe', 'verify'):
            raise ValueError('operation must be probe or verify')
        verify = request['operation'] == 'verify'
        return probe(request.get('input'), request.get('sampleLimit', 0 if verify else 2),
                     check_roundtrip=request.get('checkRoundtrip', True),
                     check_translation=verify and request.get('checkTranslation', True))
    except (ValueError, TypeError) as error:
        return dict(status='rejected', format=FORMAT, reason=str(error)[:300], runtimeTested=False,
                    success=False, fieldCount=0, parseStatus='failed', roundtripStatus='not-checked',
                    translationStatus='not-checked', diagnostic=dict(errorType=type(error).__name__, message=str(error)[:300]))


if __name__ == '__main__':
    result = main()
    print(json.dumps(result, ensure_ascii=True))
    raise SystemExit(0 if result['status'] == 'matched' else 1)
