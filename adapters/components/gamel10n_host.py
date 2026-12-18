"""Call fixed native tools from Python; never compile C# during adaptation."""
import json
import os
from pathlib import Path
import subprocess


_GLYPH_BATCH_SIZE = 4096


def invoke(kind, request):
    paths = dict(request.get("toolPaths") or {})
    command = paths.get("hostCommand") or json.loads(os.environ.get("GAMEL10N_ADAPTER_HOST", "null"))
    if not command:
        raise RuntimeError("缺少预编译组件宿主，请使用完整发行包。")
    parser = paths.get("vnTextPatch") or os.environ.get("GAMEL10N_VNTEXTPATCH")
    if parser:
        paths["vnTextPatch"] = parser
    parser_command = paths.get("vnTextPatchCommand") or json.loads(os.environ.get("GAMEL10N_VNTEXTPATCH_COMMAND", "null"))
    if parser_command:
        paths["vnTextPatchCommand"] = parser_command
    payload = dict(request, protocolVersion=1, toolPaths=paths)
    for key in ("validationContextFile", "patchLocationsFile", "memberReadback", "buildMode", "outputFiles", "buildHints"):
        payload.pop(key, None)
    process = subprocess.run([*command, kind], input=json.dumps(payload, ensure_ascii=False),
                             encoding="utf-8", stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    try:
        response = json.loads(process.stdout)
    except (ValueError, TypeError) as error:
        raise RuntimeError("组件未返回有效 JSON：" + process.stderr[-4000:]) from error
    if process.returncode != 0 or not response.get("success") or response.get("protocolVersion") != 1:
        raise RuntimeError(response.get("error") or process.stderr[-4000:] or "组件调用失败。")
    response.pop("validationContextVersion", None)
    return response


def _parser_error(response, stderr):
    message = response.get("error") or stderr[-4000:] or "脚本解析失败。"
    cause = response.get("diagnostic")
    if not isinstance(cause, dict):
        return message

    # ScriptException identifies the input; its inner exception describes the parser failure.
    resource, offset = None, None
    while True:
        if cause.get("resourcePath") and cause["resourcePath"] != resource:
            resource, offset = cause["resourcePath"], None
        if type(cause.get("offset")) is int:
            offset = cause["offset"]
        if not isinstance(cause.get("inner"), dict):
            break
        cause = cause["inner"]

    details = []
    if isinstance(resource, str) and resource not in message:
        details.append(resource[:512])
    if offset is not None:
        details.append(f"文件偏移 {offset:#x}")
    error_type = cause.get("errorType")
    if isinstance(error_type, str) and error_type:
        details.append(error_type[:160])
    reason = cause.get("message")
    if isinstance(reason, str) and reason and reason not in message:
        details.append(reason[:400])
    # NativeAOT frame offsets locate machine code, not bytes in the input script.
    trace = cause.get("stackTrace")
    if isinstance(trace, str):
        for frame in trace.splitlines():
            method = frame.strip().removeprefix("at ").partition("(")[0]
            if method.startswith("VNTextPatch."):
                details.append(method[:240])
                break
    return " · ".join([message, *details])


def parser(request, format, **changes):
    """Use the pinned script parser for extract/build/validate; implement bounded probe in the adapter."""
    payload = dict(request, protocolVersion=1, format=format, **changes)
    paths = dict(payload.get("toolPaths") or {})
    command = paths.get("vnTextPatchCommand") or json.loads(
        os.environ.get("GAMEL10N_VNTEXTPATCH_COMMAND", "null")
    )
    if not command:
        raise RuntimeError("缺少固定版本 VNTextPatch 原生工具命令。")
    if not isinstance(command, list) or not command or not all(isinstance(item, str) for item in command):
        raise RuntimeError("VNTextPatch 命令必须是可执行文件和参数组成的字符串数组。")
    # An inner tool must not overwrite the outer adapter's response file.
    payload.pop("responseFile", None)
    # This context belongs to outer resource paths and IDs, not unpacked scripts.
    for key in ("validationContextFile", "patchLocationsFile", "memberReadback", "buildMode", "outputFiles", "buildHints"):
        payload.pop(key, None)
    # Container adapters translate their public IDs to the inner script's IDs.
    if "translations" in changes:
        payload.pop("translationsFile", None)
    result = subprocess.run(command, input=json.dumps(payload, ensure_ascii=False),
                            encoding="utf-8", stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                            timeout=300, creationflags=0x08000000 if os.name == "nt" else 0)
    try:
        response = json.loads(result.stdout)
    except (ValueError, TypeError) as error:
        raise RuntimeError("解析器未返回有效 JSON：" + result.stderr[-4000:]) from error
    if result.returncode != 0 or response.get("protocolVersion") != 1 or not response.get("success"):
        raise RuntimeError(_parser_error(response, result.stderr))
    response.pop("validationContextVersion", None)
    return response


def validation_context(request):
    """Reuse this verification's outer extraction results, or return None on older hosts.

    This replaces duplicate text extraction only. Format-specific structure,
    untouched fields, encoding, and runtime checks still belong to the adapter.
    """
    path = request.get("validationContextFile")
    if path is None:
        return None
    if request.get("operation") != "validate":
        raise ValueError("提取复用上下文仅适用于校验操作。")
    with Path(path).open(encoding="utf-8-sig") as stream:
        context = json.load(stream)
    if not isinstance(context, dict) or context.get("schemaVersion") != 1:
        raise ValueError("不支持的提取复用上下文版本。")
    for key in ("sourceDirectory", "outputDirectory"):
        if (not isinstance(context.get(key), str) or not isinstance(request.get(key), str)
                or Path(context[key]).resolve() != Path(request[key]).resolve()):
            raise ValueError("提取复用上下文与当前资源目录不一致。")
    if context.get("resourceFiles") != request.get("resourceFiles"):
        raise ValueError("提取复用上下文与当前资源选择不一致。")
    for key in ("originalUnits", "outputUnits", "outputFiles"):
        if not isinstance(context.get(key), list):
            raise ValueError("提取复用上下文缺少完整提取结果或产物列表。")
    if request.get("buildMode") == "overlay" and context["outputFiles"] != request.get("outputFiles"):
        raise ValueError("提取复用上下文与当前覆盖包清单不一致。")
    if request.get("translationsFile"):
        with Path(request["translationsFile"]).open(encoding="utf-8-sig") as stream:
            translations = json.load(stream)
    else:
        translations = request.get("translations") or {}
    if not isinstance(translations, dict) or any(not isinstance(text, str) for text in translations.values()):
        raise ValueError("译文必须为 ID 到文本的映射。")
    return dict(context, translations=translations)


def _glyph_characters(texts):
    # The planner reserves slots from both sets but assigns new ones only for output characters.
    characters = set()
    for text in texts:
        if not isinstance(text, str):
            return texts
        characters.update(text)
    return ["".join(sorted(characters))]


def _encode_glyph_batches(payload, texts):
    values = []
    for start in range(0, len(texts), _GLYPH_BATCH_SIZE):
        batch = texts[start:start + _GLYPH_BATCH_SIZE]
        result = invoke("component", dict(payload, texts=batch))["result"]
        encoded = result["values"]
        if not isinstance(encoded, list) or len(encoded) != len(batch):
            raise RuntimeError("字形编码返回的结果数量与输入文本数量不一致。")
        values.extend(encoded)
    return {"values": values}


def component(operation, request=None, **parameters):
    """Plan a single glyph map for the whole patch and encode complete texts in input order."""
    if operation == "render_glyphs" and os.name != "nt":
        from .glyph_rasterizer import run
        return run((request or {}).get("toolPaths"), operation, font=parameters.get("fontPath"),
                   face_index=parameters.get("faceIndex", 0), glyphs=parameters["glyphs"])
    payload = dict(request or {})
    payload.update(parameters, operation=operation)
    if operation == "glyph_plan":
        for key in ("texts", "preservedTexts"):
            texts = payload.get(key)
            if isinstance(texts, (list, tuple)) and len(texts) > _GLYPH_BATCH_SIZE:
                payload[key] = _glyph_characters(texts)
    elif operation == "glyph_encode":
        texts = payload.get("texts")
        if isinstance(texts, (list, tuple)) and len(texts) > _GLYPH_BATCH_SIZE:
            return _encode_glyph_batches(payload, texts)
    return invoke("component", payload)["result"]


def write_response(request, response):
    text = json.dumps(response, ensure_ascii=False)
    if request.get("responseFile"):
        Path(request["responseFile"]).write_text(text, encoding="utf-8")
    else:
        print(text)
