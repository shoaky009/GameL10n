"""Host-side dispatch for bounded samples of script archives."""
from importlib import import_module
from pathlib import Path

from . import engine_archive


# These handlers use the fixed component package, never a request-supplied module.
FORMAT_HANDLERS = {
    "ArtemisAst": ("artemis_samples", "probe"),
    "eagls-script": ("eagls_samples", "probe"),
    "Qlie": ("qlie_samples", "probe"),
}
MAX_MEMBER = 2 << 20


def write_samples(entries, output, suffix, target_size, read, version, index_bytes):
    eligible = [entry for entry in entries
                if entry.name.lower().endswith(suffix) and 0 < entry.size <= MAX_MEMBER]
    eligible.sort(key=lambda entry: (abs(entry.size - target_size), entry.name))
    samples = []
    for entry in eligible[:3]:
        data = read(entry)
        path = f"{len(samples)}{suffix}"
        with (output / path).open("xb") as destination:
            destination.write(data)
        samples.append(dict(member=entry.name, path=path, bytes=len(data)))
    return dict(status="sampled" if samples else "no-script-member",
                version=version, indexBytes=index_bytes, samples=samples,
                memberBytesRead=sum(sample["bytes"] for sample in samples))


def execute(request):
    format_name = request["format"]
    handler = FORMAT_HANDLERS.get(format_name)
    if handler is not None:
        module, name = handler
        return getattr(import_module(f".{module}", __package__), name)(request)
    if format_name in engine_archive.SCRIPT_SAMPLE_PROFILES and request.get("members") is None:
        return engine_archive.script_samples(format_name, Path(request["archive"]),
                                             Path(request["directory"]), request.get("executables"))
    raise ValueError("unsupported archive sample request")
