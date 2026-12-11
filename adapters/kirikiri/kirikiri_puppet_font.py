"""Bind the CP932 PuppetEngine dialogue layer to a Simplified Chinese system face."""
import os
from pathlib import Path
import re

if __package__ == "adapters.kirikiri":
    from ..components.patch_font import coverage_stream
else:
    from .patch_font import coverage_stream


SETTING = "ユーザー設定.cメッセージ_文字フォント"
LAYER = "vメッセージレイヤ"
STOCK = '"ＭＳ ゴシック"'
FACE = rb'"Microsoft YaHei,\x5fae\x8f6f\x96c5\x9ed1"'
_LITERALS = re.compile(r"""//[^\n]*|/\*[\s\S]*?(?:\*/|\Z)|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'""")
_BINDING = re.compile(rf"(?m)^[ \t]*{LAYER}\.font\.face[ \t]*=[ \t]*({re.escape(SETTING)})[ \t]*;")


def _binding(data):
    if b"PuppetEngine" not in data[:258] or b"\0" in data:
        raise ValueError("需要 PuppetEngine 的 CP932 对白图层源码。")
    source = data.decode("cp932")
    # Keep character offsets so that only the matched expression is written back.
    code = _LITERALS.sub(lambda m: m[0] if m[0] == STOCK else " " * len(m[0]), source)
    required = ("class cメッセージ", f"{SETTING} = {STOCK};", "font.face = parent.font.face;",
                f"{LAYER}.font.getTextWidth(", "v文字レイヤーリスト[v文字列ポインタ].drawText(")
    matches = list(_BINDING.finditer(code))
    if (len(matches) != 1 or code.count(f"{LAYER}.font.face") != 1
            or len(re.findall(rf"{re.escape(SETTING)}\s*=(?!=)", code)) != 1
            or not all(marker in code for marker in required)):
        raise ValueError("对白图层的原字体、最终绑定或测宽与绘制路径不符合已知布局。")
    start = len(source[:matches[0].start(1)].encode("cp932"))
    original = SETTING.encode("cp932")
    if not data.startswith(original, start):
        raise ValueError("无法定位 CP932 字体绑定的原始字节。")
    return start, start + len(original)


def supports(data):
    """Check an original dialogue script before selecting its owning archive."""
    try:
        _binding(data)
        return True
    except ValueError:
        return False


def build(data, target_language, changed_lines, fonts_directory=None):
    """Return original or patched member bytes for the actual changed dialogue lines."""
    chars = set()
    for line in changed_lines:
        chars.update(line)
    if not chars:
        return data
    if not target_language:
        raise ValueError("对白字体构建需要 targetLanguage，请在 probe.buildHints 声明 usesTargetLanguage。")
    language = target_language.strip().casefold().replace("_", "-")
    if language not in {"简体中文", "中文(简体)", "中文（简体）", "simplified chinese",
                        "chinese (simplified)", "zh-cn", "zh-sg", "zh-hans"} and not language.startswith("zh-hans-"):
        return data
    start, end = _binding(data)
    directory = Path(fonts_directory) if fonts_directory else Path(os.environ.get("WINDIR", r"C:\Windows")) / "Fonts"
    stock = directory / "msgothic.ttc"
    if stock.is_file():
        with stock.open("rb") as stream:
            checked = coverage_stream(stream, chars)
        if not checked["missing"] and not checked["sequenceDependent"]:
            return data
    with (directory / "msyh.ttc").open("rb") as stream:
        checked = coverage_stream(stream, chars)
    unresolved = checked["missing"] + checked["sequenceDependent"]
    if unresolved:
        raise ValueError("微软雅黑无法确认覆盖这些对白字符：" + "".join(unresolved[:32]))
    return data[:start] + FACE + data[end:]
