"""Generate the KiriKiri 2 TJS expression for an EXE-adjacent private font."""


def register_expression(font_filename):
    """Register once at startup. Select the font's family when the result is true."""
    if (not isinstance(font_filename, str) or not font_filename.isprintable()
            or not font_filename or font_filename.endswith(('.', ' '))
            or any(ch in '<>:"/\\|?*' for ch in font_filename)):
        raise ValueError("需要与游戏 EXE 同目录的字体文件名。")
    return (
        '(function() { try { Plugins.link(System.exePath + "addFont.dll"); '
        f'return System.addFont(System.exePath + "{font_filename}") > 0; '
        '} catch (e) { return false; } })()'
    )
