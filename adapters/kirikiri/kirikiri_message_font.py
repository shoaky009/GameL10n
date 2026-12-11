"""Inspect the KAG default message face initialized from a registered XP3 font."""
import re
import struct
import zlib

from python.archives import kirikiri_elif, kirikiri_filtered
from . import kirikiri_dialogue_font
from .kirikiri_dialogue_font import _face_index, _text, FONT_LIMIT, SETTINGS_LIMIT
from ..components.patch_font import coverage


def _member(entries, name):
    key = name.replace('\\', '/').casefold()
    matches = [entry for entry in entries if entry.name.replace('\\', '/').casefold() == key
               or '/' not in key and entry.name.replace('\\', '/').rsplit('/', 1)[-1].casefold() == key]
    return matches[0] if len(matches) == 1 else None


def _read(stream, entry, limit):
    # Both plain segments and the single-byte Adler-derived variant require a plaintext checksum.
    if sum(s[3] for s in entry.segments) > limit:
        raise ValueError('XP3 stored member exceeds the read budget')
    spec = dict(algorithm='xor', key=(0xfe - entry.checksum) & 255)
    return kirikiri_filtered.read_member(stream, entry, spec, max_size=limit)


def _config(stream, entry):
    text = _text(_read(stream, entry, SETTINGS_LIMIT))
    return re.sub(r'/\*.*?\*/|//[^\r\n]*', ' ', text, flags=re.S)


def inspect_staged(archive, name, staged, game, characters):
    try:
        return inspect(archive, [], characters)
    except (ValueError, OSError, struct.error, zlib.error):
        return kirikiri_dialogue_font.staged_advice(archive, name, staged, game, characters)


def inspect(archive, files, characters):
    if any(not (name.lower().endswith('.xp3') or
                re.fullmatch(r'(?:licen[cs]e|ofl|[\w.-]+[-_]ofl)(?:\.txt)?', name, re.I)) for name in files):
        return None
    with archive.open('rb') as stream:
        entries = kirikiri_elif.read_index(stream)
        config = _member(entries, 'GameConfig.tjs')
        initializer = _member(entries, 'FlagsInitialize.tjs')
        if not config or not initializer:
            return None
        flags = _config(stream, initializer)
        assignments = re.findall(r'^\s*sf\.MessageFontFace\s*=(?!=)([^\n;]*);', flags, re.M)
        face = re.fullmatch(r'\s*"([^"\\\r\n]{1,255})"\s*', assignments[0]) if len(assignments) == 1 else None
        if not face or not re.search(r'^\s*kag\.tagHandlers\.deffont\(\s*%\[\s*face\s*:\s*sf\.MessageFontFace\s*\]\s*\)\s*;', flags, re.M):
            return None
        calls = re.findall(r'^\s*System\.addFont\s*\(([^;\n]*)\)\s*;', _config(stream, config), re.M)
        font = re.fullmatch(r'\s*"([^"\\\r\n]{1,255})"\s*,\s*true\s*', calls[0]) if len(calls) == 1 else None
        entry = _member(entries, font[1]) if font else None
        if not entry:
            return None
        data = _read(stream, entry, FONT_LIMIT)
        index = _face_index(data, face[1])
        if index is None:
            return None
        missing = coverage(data, characters, face_index=index)['missing']
        if missing:
            return dict(face=face[1], file=entry.name, missingCount=len(missing), missing=''.join(missing[:16]),
                        registrationScript=config.name, dialogueScript=initializer.name,
                        buildAdvice='首次编写译文 build 时，把字体和台词放入同一次封包写入。使用覆盖该样式原文与译文的字体，'
                                    '让 registrationScript 中的 System.addFont 加载它，并让 dialogueScript 中的 '
                                    'sf.MessageFontFace 选中它的实际家族名。KAG 的逗号列表优先选择存在的字体，'
                                    '原字库存在时不能据此保证逐字补缺。随补丁输出许可，原文回填沿用原字节。',
                        componentCall=dict(tool='copy_adapter_components',
                                           arguments=dict(ids=['sfnt-patch-font'],
                                                          sourceBundle='NotoSansSC')),
                        componentChoice='简体黑体可直接使用此调用，宋体可选 NotoSerifSC。')
        return None
