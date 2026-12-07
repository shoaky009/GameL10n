"""Inspect UnityFS directories and replace complete nodes in a game bundle."""
import json
from pathlib import Path
import sys

from tools import unityfs


def read_bounded(stream, limit, subject):
    data = stream.read(limit + 1)
    if len(data) > limit:
        raise ValueError(f"{subject} exceeds the UnityFS rebuild budget")
    return data


def execute(request):
    operation = request.get("operation", "inspect")
    with Path(request["input"]).open("rb") as source:
        head = source.read(unityfs.MAX_PREFIX + len(unityfs.SIGNATURE))
        start = unityfs.signature_offset(head)
        if start is None:
            raise ValueError("UnityFS signature missing from the header window")
        stream = unityfs.SubStream(source, start)
        if operation == "rebuild":
            original = read_bounded(stream, unityfs.MAX_REBUILD, "input")
            replacements = {}
            remaining = unityfs.MAX_REBUILD
            for name, path in request["replacements"].items():
                with Path(path).open("rb") as replacement:
                    replacements[name] = read_bounded(replacement, remaining, "replacement data")
                remaining -= len(replacements[name])
            payload = unityfs.rebuild(original, replacements)
            prefix = head[:start]
        else:
            index = unityfs.read_header(stream)
            if operation == "inspect":
                offset, limit = request.get("offset", 0), request.get("limit", 8)
                if type(offset) is not int or type(limit) is not int or offset < 0 or not 1 <= limit <= 64:
                    raise ValueError("expected offset >= 0 and limit between 1 and 64")
                nodes = index.nodes[offset:offset + limit]
                return dict(format="UnityFS", version=index.version, prefixBytes=start, nodeCount=len(index.nodes),
                            nodes=[dict(path=n.path, size=n.size, flags=n.flags) for n in nodes],
                            more=offset + len(nodes) < len(index.nodes))
            if operation != "extract":
                raise ValueError("expected inspect, extract or rebuild")
            name = request["node"]
            node = next((n for n in index.nodes if n.path == name), None)
            if node is None:
                raise ValueError(f"unknown UnityFS node {name!r}")
            payload = unityfs.BundleReader(stream, index).node(node)
            prefix = b""

    output = Path(request["output"])
    output.parent.mkdir(parents=True, exist_ok=True)
    with output.open("xb") as target:
        try:
            target.write(prefix)
            target.write(payload)
            target.flush()
        except OSError:
            target.close()
            output.unlink()
            raise
    return dict(output=str(output), bytes=len(prefix) + len(payload))


if __name__ == "__main__":
    print(json.dumps(execute(json.load(sys.stdin)), ensure_ascii=True))
