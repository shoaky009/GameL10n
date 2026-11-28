"""Compare tunnel pairs with an explicit lookup or a recognized staged font cache."""
import json
import sys

from work import med_font_cache
from work.probe_sjis_glyph_slots import probe


def check(request, resources):
    if request.get("slotRanges") is not None:
        return probe(request)
    for detect in CACHE_PROBES:
        evidence = detect(resources)
        if evidence is not None:
            report = probe(dict(request, slotRanges=evidence["slotRanges"]))
            report["cacheEvidence"] = evidence
            if report["status"] == "out-of-range":
                report["guidance"] = (
                    "These pairs cannot address cells in this cache. For text using it, "
                    "use confirmed free native slots and supply the missing glyphs "
                    "(cp932-glyph-map and bitmap-font). A separate display path needs independent evidence.")
            return report
    return probe(request)


CACHE_PROBES = (med_font_cache.glyph_slot_evidence,)

if __name__ == "__main__":
    try:
        result = check(json.load(sys.stdin), globals().get("resource_paths", {}))
    except (ValueError, TypeError, KeyError, OSError) as error:
        print(json.dumps(dict(error=str(error))))
        raise SystemExit(1)
    print(json.dumps(result, ensure_ascii=True))
