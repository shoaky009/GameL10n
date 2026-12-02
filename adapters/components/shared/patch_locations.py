"""Resolve a partial build's selected original units by outer resource path."""
import json
from pathlib import Path


def run_with_patch_locations(request, adapter, *, partial, full):
    """Run an adapter with one resource writer for both build and validation.

    Both writers receive (request, *args, **kwargs). The partial writer returns
    True after handling its resources, or False with outputs untouched to use the full writer.
    The adapter keeps ownership of companion files and its protocol response.
    """
    operation = request["operation"]

    def write_resources(*args, **kwargs):
        if (
            operation in ("build", "validate")
            and request.get("patchLocationsFile")
            and partial(request, *args, **kwargs)
        ):
            return
        return full(request, *args, **kwargs)

    response = adapter(request, write_resources)
    probe = response.get("probe")
    if operation == "probe" and probe is not None:
        probe.setdefault("buildHints", {})["patchLocationsVersion"] = 1
    return response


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
