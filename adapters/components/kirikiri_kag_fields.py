"""Read and replace literal KAG tag attributes selected by the adapter."""

from dataclasses import dataclass
import re


@dataclass(frozen=True)
class Field:
    start: int
    end: int
    text: str
    line: int
    tag: str
    attribute: str
    kind: str
    token: str

    def render(self, value):
        """Encode a replacement token for use alongside ordinary dialogue spans."""
        if value == self.text:
            return self.token
        if not isinstance(value, str) or not value.strip() or any(c in value for c in '\0\r\n'):
            raise ValueError(f'Invalid single-line KAG value at offset {self.start}')
        quote = self.token[0]
        if quote not in ('"', "'"):
            quote = '"' if any(c in value for c in " \t]'\"") else ''
        escaped = value.replace('`', '``')
        if quote:
            escaped = escaped.replace(quote, '`' + quote)
        if escaped.startswith(('&', '%')):
            escaped = '`' + escaped
        return quote + escaped + quote


_LINES = re.compile(r'([^\r\n]*)(?:\r\n|[\r\n]|$)')
_NAME = re.compile(r'[^ \t\[\]=]+')
_SPACE = re.compile('[ \t]*')
_QUOTED = {quote: re.compile(r'(?:`.|[^`' + quote + '])*' + quote) for quote in ('"', "'")}
_BARE = {end: re.compile(r'(?:`.|[^` \t' + re.escape(end) + '])+') for end in ('', ']')}
_ESCAPE = re.compile(r'`(.)')


def _tag(line, pos, end, rules, offset, number):
    match = _NAME.match(line, _SPACE.match(line, pos).end())
    if not match:
        return None
    tag = match[0].lower()
    selected = rules.get(tag, {})
    fields = []
    seen = set()
    ambiguous = False
    pos = match.end()
    while True:
        start = _SPACE.match(line, pos).end()
        if start == len(line):
            if end:
                return None
            break
        if end and line[start] == end:
            start += 1
            break
        if line[start] == '*':
            ambiguous = True  # Inherits attributes from a macro invocation.
            pos = start + 1
            continue
        name = _NAME.match(line, start)
        if not name:
            return None
        attr = name[0].lower()
        if attr in selected:
            if attr in seen:
                ambiguous = True
            seen.add(attr)
        pos = name.end()
        equals = _SPACE.match(line, pos).end()
        if line[equals:equals + 1] != '=':
            continue  # An omitted value is boolean true.
        token = _SPACE.match(line, equals + 1).end()
        if token == len(line):
            return None
        dynamic = line[token] in '&%'
        value = token + int(dynamic)
        quote = line[value:value + 1]
        if quote in _QUOTED:
            match = _QUOTED[quote].match(line, value + 1)
            if not match:
                return None
            raw = line[value + 1:match.end() - 1]
        else:
            match = _BARE[end].match(line, value)
            if not match:
                return None
            raw = match[0]
        pos = match.end()
        if attr in selected and not dynamic and raw.strip() and not raw.startswith(('&', '%')):
            fields.append(Field(offset + token, offset + pos, _ESCAPE.sub(r'\1', raw),
                                number, tag, attr, selected[attr], line[token:pos]))
    return start, tag, [] if ambiguous else fields


def extract_fields(script, rules):
    """Return selected fields with Unicode offsets covering the original value token."""
    rules = {tag.lower(): {name.lower(): kind for name, kind in attrs.items()}
             for tag, attrs in rules.items()}
    fields = []
    in_script = False
    in_macro = False
    for number, match in enumerate(_LINES.finditer(script), 1):
        raw_line = match[1].removeprefix('\ufeff') if number == 1 else match[1]
        line = raw_line.lstrip('\t')
        offset = match.end(1) - len(line)
        if in_script:
            if line in ('@endscript', '[endscript]', '[endscript]\\'):
                in_script = False
            continue
        if line in ('@iscript', '[iscript]', '[iscript]\\'):
            in_script = True
            continue
        if not line or line[0] in ';*':
            continue
        command = line.startswith('@')
        if command and line.endswith((' \\', '\t\\')):
            continue  # KAGEX multiline tag; its continuation lines begin with ';'.
        pos = 0
        while pos < len(line):
            if not command:
                pos = line.find('[', pos)
                if pos < 0:
                    break
                if line.startswith('[[', pos):
                    pos += 2
                    continue
            parsed = _tag(line, pos + 1, '' if command else ']', rules, offset, number)
            if parsed is None:
                break  # An unfamiliar or incomplete tag has no reliable end offset.
            pos, tag, selected = parsed
            if tag in ('macro', 'endmacro'):
                in_macro = tag == 'macro'
            elif not in_macro:
                fields.extend(selected)
    return fields


def replace_fields(script, rules, replacements):
    """Replace selected values by original token start offset, preserving surrounding script."""
    if not replacements:
        return script
    pieces = []
    cursor = 0
    found = set()
    for field in extract_fields(script, rules):
        if field.start not in replacements:
            continue
        found.add(field.start)
        value = replacements[field.start]
        if value == field.text:
            continue
        pieces.extend((script[cursor:field.start], field.render(value)))
        cursor = field.end
    if len(found) != len(replacements):
        raise ValueError('Replacement offset does not identify a selected KAG field')
    pieces.append(script[cursor:])
    return ''.join(pieces)
