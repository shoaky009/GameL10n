"""Registered readers for the font selected by a reported dialogue sample."""
from ..kirikiri import kirikiri_dialogue_font


READERS = (kirikiri_dialogue_font,)


def inspect(request):
    selected = request.get('binding')
    for reader in READERS:
        if selected and selected['reader'] != reader.ID:
            continue
        result = reader.inspect(request)
        if result is not None:
            return dict(result, reader=reader.ID)
    return None
