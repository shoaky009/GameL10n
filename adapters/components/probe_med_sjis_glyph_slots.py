"""Compare tunnel pairs with the byte ranges of a staged MED font cache."""
import json
import sys

from work import med_font_cache
from work.probe_sjis_glyph_slots import probe


def check(request, resources):
    if request.get("slotRanges") is not None:
        return probe(request)
    evidence = med_font_cache.glyph_slot_evidence(resources)
    if evidence is None:
        return probe(request)
    report = probe(dict(request, slotRanges=evidence["slotRanges"]))
    report["cacheEvidence"] = evidence
    if report["status"] == "out-of-range":
        report["guidance"] = (
            "These pairs cannot address cells in this cache. For text using it, "
            "use confirmed free native slots and supply the missing glyphs "
            "(cp932-glyph-map and bitmap-font). A separate display path needs independent evidence.")
    return report


if __name__ == "__main__":
    try:
        result = check(json.load(sys.stdin), globals().get("resource_paths", {}))
    except (ValueError, TypeError, KeyError, OSError) as error:
        print(json.dumps(dict(error=str(error))))
        raise SystemExit(1)
    print(json.dumps(result, ensure_ascii=True))
