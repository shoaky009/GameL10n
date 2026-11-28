"""Resolve a partial build's selected original units by outer resource path."""
import json
from pathlib import Path


def patch_locations(request, translations):
    """Return the entire selection grouped by resource, or None to select the full path."""
    path = request.get("patchLocationsFile")
    if not path or request.get("operation") not in ("build", "validate"):
        return None
    with Path(path).open(encoding="utf-8") as stream:
        rows = json.load(stream)
    by_resource = {}
    seen = set()
    resources = set(request["resourceFiles"])
    for row in rows:
        key, resource = row["id"], row["resourcePath"]
        if key in seen or key not in translations or resource not in resources:
            return None
        seen.add(key)
        by_resource.setdefault(resource, []).append(row)
    return by_resource if seen == translations.keys() else None
