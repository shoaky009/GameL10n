"""Host-side dispatch for bounded samples of script archives."""
from dataclasses import dataclass
from functools import partial
from importlib import import_module
from pathlib import Path
from typing import Callable

from . import engine_archive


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


def bgi_v1_sample(name, data):
    from python.engines import bgi

    report = dict(member=name, profile=bgi.PROFILE, encoding="cp932")
    try:
        analysis = bgi.scan_v1(data)
    except bgi.BgiV1Error as error:
        return dict(report, status="structural-unavailable", diagnostics=[dict(
            code=error.code, message=str(error)[:160], offset=error.offset,
            opcode=error.opcode, relative_offset=error.relative_offset)])
    if analysis.semantic_diagnostics:
        report.update(status="semantic-unsupported", diagnostics=analysis.semantic_diagnostics)
        comparison = dict(profile=bgi.PROFILE_VNTEXTPATCH)
        try:
            weaker = bgi.scan_v1(data, profile=bgi.PROFILE_VNTEXTPATCH)
            if weaker.semantic_diagnostics:
                comparison["diagnostics"] = weaker.semantic_diagnostics
            else:
                rows, _, _ = bgi.export_v1(weaker)
                comparison["eventCount"] = len(rows)
        except bgi.BgiV1Error as error:
            comparison["error"] = str(error)[:160]
        report["comparison"] = comparison
        return report
    rows, _, _ = bgi.export_v1(analysis)
    return dict(report, status="passed", eventCount=len(rows),
                unitCount=sum(1 for row in rows for text in row.values() if text.strip()))


@dataclass(frozen=True)
class ScriptSampleProfile:
    component: str
    extensions: frozenset[str]
    signatures: tuple[bytes, ...] = ()
    signature_optional_extensions: frozenset[str] = frozenset()
    excluded_names: frozenset[str] = frozenset()
    companion_name: str | None = None
    missing_companion: str = ""
    candidate_limit: int = 3
    diagnostic: tuple[str, Callable[[str, bytes], dict]] | None = None

    def accepts(self, name, data):
        return (not self.signatures or Path(name).suffix.lower() in self.signature_optional_extensions
                or data.startswith(self.signatures))


BGI_SIGNATURE = b"BurikoCompiledScriptVer1.00\0"


def script_samples(profile, request):
    if request.get("members") is not None:
        raise ValueError("unsupported archive sample request")
    source, output = Path(request["archive"]), Path(request["directory"])
    maximum, target_size = MAX_MEMBER, 64 << 10
    samples, errors, diagnostics = [], [], []
    with engine_archive.checked_path(source).open("rb") as raw:
        stream = engine_archive.ArchiveInput(raw)
        index = engine_archive.read_index(profile.component, stream,
                                          executables=request.get("executables"))
        version, entries, read = index.version, index.entries, index.read
        index_bytes = stream.bytes_read
        by_name = {engine_archive.member_name(entry.name).casefold(): entry for entry in entries}
        eligible = []
        for entry in entries:
            # The parser sees the unpacked script. A large system script can look small on disk.
            script_size = getattr(entry, "unpacked_size", entry.size)
            name = Path(engine_archive.member_name(entry.name))
            if (0 < entry.size <= maximum and 0 < script_size <= maximum
                    and name.suffix.lower() in profile.extensions
                    and name.name.lower() not in profile.excluded_names):
                eligible.append((abs(script_size - target_size), entry))
        eligible.sort(key=lambda item: (item[0], item[1].name))
        if index.prioritize_samples is not None:
            index.prioritize_samples(eligible, by_name, read, version, target_size)
        for _, entry in eligible[:profile.candidate_limit]:
            name = engine_archive.member_name(entry.name)
            try:
                data = read(entry, maximum)
                if not profile.accepts(name, data):
                    continue
                members = {name: data}
                if profile.companion_name:
                    companion_path = Path(name).with_name(profile.companion_name).as_posix()
                    companion = by_name.get(companion_path.casefold())
                    if companion is None:
                        raise ValueError(profile.missing_companion)
                    members[companion_path] = read(companion, maximum)
            except (ValueError, OSError) as error:
                errors.append(str(error)[:160])
                continue
            directory = output / str(len(samples))
            for relative, payload in members.items():
                destination = directory / relative
                destination.parent.mkdir(parents=True, exist_ok=True)
                with destination.open("xb") as target:
                    target.write(payload)
            samples.append(dict(member=entry.name, path=str(len(samples)), files=list(members)))
            if profile.diagnostic and data.startswith(profile.signatures):
                diagnostics.append(profile.diagnostic[1](entry.name, data))
            if len(samples) == 3:
                break
    status = "sampled" if samples else "sample-unavailable" if errors else "no-script-member"
    report = dict(status=status, version=version, indexBytes=index_bytes, samples=samples,
                  memberBytesRead=stream.bytes_read - index_bytes, diagnostics=errors[:3])
    if profile.diagnostic and diagnostics:
        report[profile.diagnostic[0]] = diagnostics
    report.update(index.report_fields)
    return report


def module_probe(module, request):
    # Delay importing the fixed component until it is selected.
    return import_module(f"..{module}", __package__).probe(request)


FORMAT_HANDLERS = {
    "Ethornell": partial(script_samples, ScriptSampleProfile(
        "archive.bgi", frozenset({".bgi", "._bs", ""}),
        (BGI_SIGNATURE,), frozenset({".bgi"}),
        candidate_limit=6, diagnostic=("bgiV1Samples", bgi_v1_sample))),
    "CatSystem": partial(script_samples, ScriptSampleProfile(
        "archive.kif", frozenset({".cst"}), (b"CatScene",))),
    "Yuris": partial(script_samples, ScriptSampleProfile(
        "archive.ypf", frozenset({".ybn"}), (b"YSTB",),
        excluded_names=frozenset({"ysc.ybn"}), companion_name="ysc.ybn",
        missing_companion="YU-RIS command table ysc.ybn is missing next to the script")),
    "willplus-wsc": partial(script_samples, ScriptSampleProfile(
        "archive.will-v1", frozenset({".wsc"}))),
    "NekoSDK": partial(script_samples, ScriptSampleProfile(
        "archive.nekopack4a", frozenset({".txt"}), (b"NEKOSDK_ADVSCRIPT2\0",))),
    "ArtemisAst": partial(module_probe, "artemis.artemis_samples"),
    "eagls-script": partial(module_probe, "eagls.eagls_samples"),
    "Qlie": partial(module_probe, "qlie.qlie_samples"),
}


def execute(request):
    handler = FORMAT_HANDLERS.get(request["format"])
    if handler is None:
        raise ValueError("unsupported archive sample request")
    return handler(request)
