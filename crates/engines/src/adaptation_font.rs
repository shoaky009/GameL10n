//! Bounded font/corpus experiments. File coverage is independent of game rendering acceptance.
use super::*;
use std::io::Read;

const MAX_FONT_FILE_BYTES: usize = 64 * 1024 * 1024;
const MAX_CHARACTERS: usize = 100_000;

pub(super) fn target_sample(language: &str) -> Option<&'static str> {
    let tag = language.trim().to_lowercase().replace('_', "-");
    (matches!(
        tag.as_str(),
        "简体中文"
            | "中文（简体）"
            | "中文(简体)"
            | "simplified chinese"
            | "chinese (simplified)"
            | "zh-cn"
            | "zh-sg"
            | "zh-hans"
    ) || tag.starts_with("zh-hans-"))
    .then(|| include_str!("../../../adapters/components/zh-hans-probe.txt").trim())
}

pub(super) async fn gdi_startup_advice(
    service: &EngineService,
    request: &AdaptationRequest<'_>,
    inventory: &Inventory,
    cancellation: &CancellationToken,
) -> Option<Value> {
    if !inventory.complete || cancellation.is_cancelled() {
        return None;
    }
    let mut candidates = inventory
        .files
        .iter()
        .map(|file| file.path.as_str())
        .filter(|path| {
            Path::new(path)
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
                && !crate::discovery::is_auxiliary_program(path)
        });
    let executable = candidates.next()?;
    if candidates.next().is_some() {
        return None;
    }
    let path = request.inputs.file(&request.game_directory, executable).ok()?;
    let input = json!({
        "operation": "inspect_gdi_text_imports",
        "path": path,
        "adapters": service.asset_root.join(ADAPTERS_DIR),
    });
    let report = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        service.helper(&input, cancellation),
    )
    .await
    .ok()?
    .ok()?;
    let observed_imports: Vec<_> = report["imports"]
        .as_array()?
        .iter()
        .filter_map(|item| item["name"].as_str())
        .collect();
    Some(json!({
        "executable": executable,
        "observedImports": observed_imports,
        "delayImportsPresent": report["delayImportsPresent"],
        "scope": "原版 x86 EXE 的 GDI32 普通导入。请核对对白实际经过的字体创建、绘制和字形查询调用。BeginPath 等导入共存仅供定位调用点；动态和延迟调用需另查。",
        "runtime": crate::adaptation_context::GDI_TEXT_BRIDGE_ADVICE,
    }))
}

pub(super) async fn staged_advice(
    service: &EngineService,
    request: &AdaptationRequest<'_>,
    workspace: &Path,
    state: &mut Session,
    cancellation: &CancellationToken,
) -> Option<Value> {
    let sample = target_sample(request.inputs.font_probe_language.as_deref()?)?;
    if let Some(report) =
        bound_font_advice(service, request, workspace, state, sample, cancellation).await
    {
        state.extra.insert("fontFilesChecked".into(), json!(true));
        if let Some(observation) = source_font_observation(state, &report) {
            state.extra.insert("sourceDialogueFont".into(), observation);
        }
        return Some(report);
    }
    let files: Vec<String> = state
        .extra
        .get("resourceHashes")?
        .as_object()?
        .keys()
        .filter(|name| is_font_file(name))
        .take(4)
        .map(|name| format!("resources/{name}"))
        .collect();
    file_advice(request, workspace, state, &files, cancellation)
}

fn source_font_observation(state: &Session, report: &Value) -> Option<Value> {
    let name = |key: &str| {
        report[key]
            .as_str()
            .filter(|s| !s.is_empty() && s.chars().count() <= 512)
    };
    let resource = name("resource")?;
    let sha256 = state.extra.get("resourceHashes")?.get(resource)?.as_str()?;
    let missing = report["missing"].as_str().filter(|s| !s.is_empty())?;
    let count = report["missingCount"].as_u64().filter(|n| *n > 0)?;
    let summary = json!({
        "resource":resource, "face":name("face")?, "file":name("file")?,
        "selection":name("selection"), "registrationScript":name("registrationScript"),
        "dialogueScript":name("dialogueScript"), "sampleLanguage":"zh-Hans",
        "missingCount":count, "missingSample":first_chars(missing, 8),
    });
    Some(json!({
        "segmentStart":session_store::base(state) + state.history_start,
        "sourceSha256":sha256, "summary":summary,
    }))
}

pub(super) fn previous_source_font(state: &Session) -> Option<&Value> {
    let observation = state.extra.get("sourceDialogueFont")?;
    let summary = observation.get("summary")?;
    let resource = summary["resource"].as_str()?;
    let sha256 = state.extra.get("resourceHashes")?.get(resource)?.as_str()?;
    // The tool result or preparation message already carries the full advice in its own segment.
    let start = session_store::base(state) + state.history_start;
    (observation["segmentStart"].as_u64()? < start as u64
        && observation["sourceSha256"].as_str() == Some(sha256))
    .then_some(summary)
}

pub(super) const FONT_EXTENSIONS: &[&str] = &[".ttf", ".otf", ".ttc", ".otc"];

pub(super) fn is_font_file(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, ext)| {
        FONT_EXTENSIONS
            .iter()
            .any(|suffix| ext.eq_ignore_ascii_case(&suffix[1..]))
    })
}

pub(super) fn file_advice(
    request: &AdaptationRequest<'_>,
    workspace: &Path,
    state: &mut Session,
    files: &[String],
    cancellation: &CancellationToken,
) -> Option<Value> {
    if state.extra.contains_key("fontFilesChecked")
        || state
            .extra
            .get("fontProbeAttempted")
            .is_some_and(Value::is_object)
        || cancellation.is_cancelled()
    {
        return None;
    }
    let sample = target_sample(request.inputs.font_probe_language.as_deref()?)?;
    let mut selected = files
        .iter()
        .filter(|name| {
            is_font_file(name) && (name.starts_with("work/") || name.starts_with("resources/"))
        })
        .take(4)
        .peekable();
    selected.peek()?;
    state.extra.insert("fontFilesChecked".into(), json!(true));
    let points = sample.chars().collect();
    let mut faces = Vec::new();
    let mut remaining = MAX_FONT_FILE_BYTES;
    for name in selected {
        if faces.len() == 4 || cancellation.is_cancelled() {
            break;
        }
        let Ok(path) = resources::file(workspace, state, name) else {
            continue;
        };
        let Ok(size) = fs::metadata(&path).map(|m| m.len()) else {
            continue;
        };
        if size > remaining as u64 {
            continue;
        }
        let Ok(data) = read_bounded(&path) else {
            continue;
        };
        remaining = remaining.saturating_sub(data.len());
        let count = ttf_parser::fonts_in_collection(&data).unwrap_or(1);
        for index in 0..count.min(4 - faces.len() as u32) {
            let Ok(face) = unicode_face(&data, index) else {
                continue;
            };
            let mut result = json!({"path":name,"faceIndex":index,"faceCount":count,
                "coverage":coverage(&face, &points, cancellation).ok()?});
            add_weight_info(&face, &mut result);
            limit_samples(&mut result["coverage"]);
            faces.push(result);
        }
    }
    (!faces.is_empty()).then(|| json!({"fontFiles":faces, "sampleLanguage":"zh-Hans",
        "usage":"字体文件的常用字覆盖。对照已发现的样式配置，只有该样式实际使用的字体才用于决定是否补字。"}))
}

async fn bound_font_advice(
    service: &EngineService,
    request: &AdaptationRequest<'_>,
    workspace: &Path,
    state: &mut Session,
    sample: &str,
    cancellation: &CancellationToken,
) -> Option<Value> {
    let attempted = state.extra.get("fontProbeAttempted");
    if cancellation.is_cancelled() || attempted.and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let files = state.extra.get("resourceHashes")?.as_object()?;
    // A reader can recognize a resource before its required companion is staged.
    let pending = attempted.filter(|p| {
        p["resource"]
            .as_str()
            .is_some_and(|r| files.contains_key(r))
    });
    if let Some(pending) = pending {
        let extension = pending["awaitExtension"].as_str()?;
        if !files.keys().any(|name| {
            Path::new(name)
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case(extension))
        }) {
            return None;
        }
    }
    let readers: Vec<_> = files
        .keys()
        .filter(|name| pending.is_none_or(|p| p["resource"].as_str() == Some(name.as_str())))
        .filter_map(|name| {
            crate::service::font_advice::reader_for(name).map(|reader| (name, reader))
        })
        .collect();
    if readers.is_empty() {
        return None;
    }
    let paths = resources::approved_paths(workspace, state).ok()?;
    let candidates: Vec<_> = readers
        .into_iter()
        .map(|(name, reader)| json!({"reader":reader, "name":name, "path":paths[name]}))
        .collect();
    let input = json!({
        "candidates":candidates, "characters":sample, "gameDirectory":request.game_directory,
        "stagedFiles":paths,
    });
    // Reserve the single attempt before reading the resources so a resumed session can skip it.
    state.extra.insert("fontProbeAttempted".into(), json!(true));
    save_session(&workspace.join("session.json"), state)
        .await
        .ok()?;
    let report = service.inspect_font_advice(input, cancellation).await?;
    if report.get("awaitExtension").is_some() {
        state.extra.insert("fontProbeAttempted".into(), report);
        save_session(&workspace.join("session.json"), state)
            .await
            .ok()?;
        return None;
    }
    Some(report)
}

fn bytes(workspace: &Path, state: &Session, path: &str) -> Result<Vec<u8>, EngineError> {
    if !["work/", "resources/", "src/"]
        .iter()
        .any(|root| path.replace('\\', "/").starts_with(root))
    {
        return Err(EngineError::Protocol(
            "字体实验输入必须位于 work/、resources/ 或 src/。".into(),
        ));
    }
    let path = resources::file(workspace, state, &path.replace('\\', "/"))?;
    read_bounded(&path)
}

fn read_bounded(path: &Path) -> Result<Vec<u8>, EngineError> {
    let file = fs::File::open(path)?;
    let mut data = Vec::new();
    file.take(MAX_FONT_FILE_BYTES as u64 + 1)
        .read_to_end(&mut data)?;
    if data.len() > MAX_FONT_FILE_BYTES {
        return Err(EngineError::Rejected(format!(
            "字体实验单个输入不能超过 {} MiB。",
            MAX_FONT_FILE_BYTES / (1024 * 1024)
        )));
    }
    Ok(data)
}

fn add_characters(characters: &mut BTreeSet<char>, text: &str) -> Result<(), EngineError> {
    characters.extend(text.chars().filter(|ch| !ch.is_control()));
    if characters.len() > MAX_CHARACTERS {
        return Err(EngineError::Rejected(
            "字体实验最多检查 100,000 个不同 Unicode 字符。".into(),
        ));
    }
    Ok(())
}

fn text_characters<'a>(
    texts: impl Iterator<Item = &'a Value>,
) -> Result<BTreeSet<char>, EngineError> {
    let mut characters = BTreeSet::new();
    for text in texts {
        let text = text.as_str().ok_or_else(|| {
            EngineError::Protocol("译文文件的每项必须是字符串，不能混入元数据。".into())
        })?;
        add_characters(&mut characters, text)?;
    }
    if characters.is_empty() {
        return Err(EngineError::Rejected("译文文件没有可检查字符。".into()));
    }
    Ok(characters)
}

fn characters(corpus: &Value) -> Result<BTreeSet<char>, EngineError> {
    match corpus {
        Value::Array(items) => text_characters(items.iter()),
        Value::Object(items) => text_characters(items.values()),
        _ => Err(EngineError::Protocol(
            "文本文件须为字符串数组或 ID 到字符串的对象。".into(),
        )),
    }
}

fn codepoint(ch: char) -> String {
    format!("U+{:04X}", u32::from(ch))
}
fn sequence_dependent(ch: char) -> bool {
    matches!(u32::from(ch), 0x200c..=0x200d | 0xfe00..=0xfe0f | 0xe0100..=0xe01ef)
}

fn unicode_face(data: &[u8], index: u32) -> Result<ttf_parser::Face<'_>, Value> {
    let face = ttf_parser::Face::parse(data, index).map_err(
        |error| json!({"status":"unreadable","error":format!("{error:?}"),"coverage":null}),
    )?;
    if !face
        .tables()
        .cmap
        .is_some_and(|cmap| cmap.subtables.into_iter().any(|s| s.is_unicode()))
    {
        return Err(json!({"status":"no-unicode-cmap","coverage":null}));
    }
    Ok(face)
}

fn add_weight_info(face: &ttf_parser::Face<'_>, report: &mut Value) {
    report["variable"] = json!(face.is_variable());
    if let Some(axis) = face
        .variation_axes()
        .into_iter()
        .find(|axis| axis.tag == ttf_parser::Tag::from_bytes(b"wght"))
    {
        report["defaultWeight"] = json!(axis.def_value);
        report["weightRange"] = json!([axis.min_value, axis.max_value]);
    } else if let Some(os2) = face.tables().os2 {
        let weight = os2.weight().to_number();
        if (1..=1000).contains(&weight) {
            report["defaultWeight"] = json!(weight);
        }
    }
}

enum GlyphCoverage {
    Unmapped,
    Empty,
    Covered,
}

fn needs_ink(ch: char) -> bool {
    // Spaces, format controls and fillers can intentionally have no outline.
    !ch.is_whitespace()
        && !matches!(u32::from(ch),
            0xad | 0x34f | 0x61c | 0x115f..=0x1160 | 0x17b4..=0x17b5 | 0x180b..=0x180f
            | 0x200b..=0x200f | 0x202a..=0x202e | 0x2060..=0x206f | 0x2800 | 0x3164
            | 0xfeff | 0xffa0 | 0x1bca0..=0x1bca3 | 0x1d173..=0x1d17a | 0xe0000..=0xe0fff)
}

fn glyph_lookup(face: &ttf_parser::Face<'_>) -> impl Fn(char) -> GlyphCoverage {
    let raw = face.raw_face();
    let offsets = raw
        .table(ttf_parser::Tag::from_bytes(b"loca"))
        .and_then(|data| {
            ttf_parser::loca::Table::parse(
                face.tables().maxp.number_of_glyphs,
                face.tables().head.index_to_location_format,
                data,
            )
        });
    let outlines = offsets.zip(raw.table(ttf_parser::Tag::from_bytes(b"glyf")));
    move |ch| {
        let Some(glyph) = face.glyph_index(ch).filter(|glyph| glyph.0 != 0) else {
            return GlyphCoverage::Unmapped;
        };
        let Some((offsets, data)) = outlines else {
            return GlyphCoverage::Covered;
        };
        // A TrueType subset can drop the record or keep a zero-contour header.
        // A missing range is meaningful only when both loca offsets are present.
        let empty = match offsets.glyph_range(glyph) {
            Some(range) => data
                .get(range)
                .is_some_and(|record| record.starts_with(&[0, 0])),
            None => glyph.0 < offsets.len().saturating_sub(1),
        };
        if empty
            && needs_ink(ch)
            && !face.is_color_glyph(glyph)
            && face.glyph_svg_image(glyph).is_none()
            && face.glyph_raster_image(glyph, u16::MAX).is_none()
        {
            return GlyphCoverage::Empty;
        }
        GlyphCoverage::Covered
    }
}

fn coverage(
    face: &ttf_parser::Face<'_>,
    characters: &BTreeSet<char>,
    cancellation: &CancellationToken,
) -> Result<Value, EngineError> {
    let lookup = glyph_lookup(face);
    let mut missing = Vec::new();
    let mut empty = Vec::new();
    let mut contextual = Vec::new();
    for (position, &ch) in characters.iter().enumerate() {
        if position % 1024 == 0 && cancellation.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        if sequence_dependent(ch) {
            contextual.push(codepoint(ch));
            continue;
        }
        match lookup(ch) {
            GlyphCoverage::Covered => continue,
            GlyphCoverage::Empty => empty.push(codepoint(ch)),
            GlyphCoverage::Unmapped => {}
        }
        missing.push(codepoint(ch));
    }
    let tested = characters.len() - contextual.len();
    Ok(json!({
        "tested":tested, "covered":tested-missing.len(), "missingCount":missing.len(),
        "missing":missing, "emptyGlyphCount":empty.len(), "emptyGlyphs":empty,
        "sequenceDependent":contextual,
    }))
}

fn limit_samples(coverage: &mut Value) {
    for key in ["missing", "emptyGlyphs", "sequenceDependent"] {
        if let Some(items) = coverage.get_mut(key).and_then(Value::as_array_mut) {
            items.truncate(8);
        }
    }
}

fn face_index(font: &Value) -> Result<u32, EngineError> {
    match font.get("faceIndex").filter(|v| !v.is_null()) {
        None => Ok(0),
        Some(index) => index
            .as_u64()
            .and_then(|n| n.try_into().ok())
            .ok_or_else(|| EngineError::Protocol("faceIndex 必须是非负 32 位整数。".into())),
    }
}

struct PreservedSource {
    characters: BTreeSet<char>,
    scoped_translations: Option<(BTreeSet<char>, String)>,
    info: Value,
}

fn preserved_source(
    workspace: &Path,
    state: &Session,
    inputs: &AdaptationInputs,
    baseline: &[TranslationUnit],
    scope: &Value,
    has_translations_file: bool,
    cancellation: &CancellationToken,
) -> Result<PreservedSource, EngineError> {
    let mut scoped_translations = None;
    let (mut source, unit_count) = if let Some(file) =
        scope.get("sourceTextsFile").filter(|v| !v.is_null())
    {
        if scope["resourcePath"] != Value::Null
            || scope["kind"] != Value::Null
            || !has_translations_file
        {
            return Err(EngineError::Protocol("自选字体文本范围请提供 sourceTextsFile 和 translationsFile，省略 resourcePath 和 kind。".into()));
        }
        let path = file
            .as_str()
            .ok_or_else(|| EngineError::Protocol("sourceTextsFile 必须是字符串。".into()))?;
        let corpus = serde_json::from_slice(&bytes(workspace, state, path)?)?;
        let chars = characters(&corpus)?;
        let count = corpus
            .as_array()
            .map_or_else(|| corpus.as_object().map_or(0, |m| m.len()), Vec::len);
        (chars, count)
    } else {
        let resource = text(scope, "resourcePath")?.replace('\\', "/");
        let kind = text(scope, "kind")?;
        let snapshot = if has_translations_file {
            None
        } else {
            let (path, legacy) = inputs.repair_translations.as_ref().ok_or_else(|| {
                EngineError::Protocol(
                    "当前没有补丁译文快照，请提供该字体范围的 translationsFile。".into(),
                )
            })?;
            Some(patch_texts(path, *legacy)?)
        };
        let mut selected = BTreeMap::new();
        let mut source = BTreeSet::new();
        let mut count = 0;
        for (n, unit) in baseline.iter().enumerate() {
            if n % 1024 == 0 && cancellation.is_cancelled() {
                return Err(EngineError::Cancelled);
            }
            if unit.kind != kind
                || !unit
                    .resource_path
                    .replace('\\', "/")
                    .eq_ignore_ascii_case(&resource)
            {
                continue;
            }
            count += 1;
            add_characters(&mut source, &unit.source_text)?;
            if let Some(value) = snapshot.as_ref().and_then(|texts| texts.get(&unit.id)) {
                selected.insert(&unit.id, value);
            }
        }
        if count == 0 {
            return Err(EngineError::Rejected(
                "已有提取中没有匹配该资源与类型的原文，请核对范围或提供 sourceTextsFile。".into(),
            ));
        }
        if snapshot.is_some() {
            if selected.is_empty() {
                return Err(EngineError::Rejected(
                    "补丁快照中没有该范围的译文，请提供 translationsFile。".into(),
                ));
            }
            let chars = text_characters(selected.values().copied())?;
            let mut hash = Sha256::new();
            serde_json::to_writer(&mut hash, &selected)?;
            scoped_translations = Some((chars, format!("{:x}", hash.finalize())));
        }
        (source, count)
    };
    let path = text(scope, "path")?;
    let data = bytes(workspace, state, path)?;
    let face = unicode_face(&data, face_index(scope)?).map_err(|reason| {
        EngineError::Rejected(format!(
            "无法确定原字体 {path} 的 Unicode 覆盖：{}",
            reason["status"]
        ))
    })?;
    let lookup = glyph_lookup(&face);
    source.retain(|&ch| sequence_dependent(ch) || matches!(lookup(ch), GlyphCoverage::Covered));
    let mut info = json!({
        "scope": scope, "sourceUnits": unit_count,
        "sha256": gamel10n_translation::files::hash_bytes(&data),
    });
    add_weight_info(&face, &mut info);
    Ok(PreservedSource {
        characters: source,
        scoped_translations,
        info,
    })
}

pub(super) fn run(
    workspace: &Path,
    state: &Session,
    inputs: &AdaptationInputs,
    baseline: &[TranslationUnit],
    args: &Value,
    cancellation: &CancellationToken,
) -> Result<Value, EngineError> {
    let corpus_path = args
        .get("translationsFile")
        .filter(|v| !v.is_null())
        .map(|_| text(args, "translationsFile"))
        .transpose()?;
    let query = args
        .get("patchTextQuery")
        .filter(|v| !v.is_null())
        .map(|_| text(args, "patchTextQuery"))
        .transpose()?;
    let scope = args.get("preserveSource").filter(|v| !v.is_null());
    if query.is_some() && scope.is_some() {
        return Err(EngineError::Protocol(
            "整套换字请使用范围内的译文，省略 patchTextQuery。".into(),
        ));
    }
    let sample = args
        .get("sampleText")
        .filter(|v| !v.is_null())
        .map(|_| text(args, "sampleText"))
        .transpose()?;
    if [corpus_path, query, sample].iter().flatten().count() > 1
        || (scope.is_some() && sample.is_some())
    {
        return Err(EngineError::Protocol(
            "译文文件、补丁查询和代表句只选一种。整套换字需要范围内的真实译文。".into(),
        ));
    }
    let before_translation = scope.is_none() && corpus_path.is_none() && query.is_none();
    let report_path = text(args, "reportFile")?;
    if !report_path.replace('\\', "/").starts_with("work/") || !report_path.ends_with(".json") {
        return Err(EngineError::Protocol(
            "字体报告必须是 work/ 下的 JSON 文件。".into(),
        ));
    }
    let report = resolve_relative(workspace, report_path)?;
    let fonts = args["fonts"]
        .as_array()
        .filter(|fonts| (1..=4).contains(&fonts.len()))
        .ok_or_else(|| EngineError::Protocol("字体实验需要 1～4 项 {path, faceIndex?}。".into()))?;
    let normalized = |path: &str| path.replace('\\', "/").to_lowercase();
    if fonts
        .iter()
        .filter_map(|font| font["path"].as_str())
        .any(|path| {
            corpus_path.is_some_and(|corpus| normalized(path) == normalized(corpus))
                || normalized(path) == normalized(report_path)
        })
        || corpus_path.is_some_and(|corpus| normalized(corpus) == normalized(report_path))
        || scope.is_some_and(|s| {
            ["path", "sourceTextsFile"]
                .iter()
                .filter_map(|key| s[key].as_str())
                .any(|path| normalized(path) == normalized(report_path))
        })
    {
        return Err(EngineError::Rejected(
            "实验报告不能覆盖译文或字体输入。".into(),
        ));
    }
    let mut preserved = scope
        .map(|s| {
            preserved_source(
                workspace,
                state,
                inputs,
                baseline,
                s,
                corpus_path.is_some(),
                cancellation,
            )
        })
        .transpose()?;
    let mut sample_info = None;
    let (characters, translations_hash) = if let Some(corpus) = preserved
        .as_mut()
        .and_then(|source| source.scoped_translations.take())
    {
        corpus
    } else if before_translation {
        let sample = sample
            .or_else(|| {
                inputs
                    .font_probe_language
                    .as_deref()
                    .and_then(target_sample)
            })
            .filter(|s| !s.trim().is_empty() && s.chars().count() <= 1024)
            .ok_or_else(|| {
                EngineError::Protocol(
                    "请提供 1～1024 字符的目标语言代表句 sampleText，或指定译文文件。".into(),
                )
            })?;
        let mut points = BTreeSet::new();
        add_characters(&mut points, sample)?;
        if points.is_empty() {
            return Err(EngineError::Protocol("代表句需要包含可显示的字符。".into()));
        }
        (
            points,
            gamel10n_translation::files::hash_bytes(sample.as_bytes()),
        )
    } else {
        let corpus = if let Some(query) = query {
            let samples = patch_samples(inputs, query, None)?;
            if samples.is_empty() {
                return Err(EngineError::Rejected(
                    "最近补丁的译文快照中找不到所查文字。".into(),
                ));
            }
            sample_info = Some(sample_excerpts(&samples, query, baseline));
            serde_json::to_vec(&samples)?
        } else {
            bytes(workspace, state, text(args, "translationsFile")?)?
        };
        (
            characters(&serde_json::from_slice::<Value>(&corpus)?)?,
            gamel10n_translation::files::hash_bytes(&corpus),
        )
    };
    let queried = query.map(|text| text.chars().map(codepoint).collect::<BTreeSet<_>>());
    let mut results = Vec::new();
    for font in fonts {
        if cancellation.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        let path = text(font, "path")?;
        let index = face_index(font)?;
        let data = bytes(workspace, state, path)?;
        let mut result = match unicode_face(&data, index) {
            Ok(face) => {
                let mut result = coverage(&face, &characters, cancellation)?;
                result["status"] = json!("inspected");
                result["glyphCount"] = json!(face.number_of_glyphs());
                result["unitsPerEm"] = json!(face.units_per_em());
                add_weight_info(&face, &mut result);
                if let Some(source) = &preserved {
                    result["preservedSource"] = coverage(&face, &source.characters, cancellation)?;
                }
                result
            }
            Err(status) => status,
        };
        if let Some(queried) = &queried {
            for (key, output) in [
                ("missing", "missingInQuery"),
                ("emptyGlyphs", "emptyGlyphsInQuery"),
            ] {
                if let Some(items) = result[key].as_array() {
                    result[output] = json!(
                        items
                            .iter()
                            .filter_map(Value::as_str)
                            .filter(|code| queried.contains(*code))
                            .collect::<Vec<_>>()
                    );
                }
            }
        }
        result["path"] = json!(path);
        result["faceIndex"] = json!(index);
        result["sha256"] = json!(gamel10n_translation::files::hash_bytes(&data));
        results.push(result);
    }
    let mut full = json!({"schemaVersion":1,"source":"host-font-inspection","validation":false,"runtimeTested":false,"translationsFile":corpus_path,"translationsSha256":translations_hash,"uniqueCodepoints":characters.len(),"fonts":results,"remainingChecks":["actual resource selection and font mapping","engine fallback, shaping and atlas behavior","representative in-game rendering"]});
    if before_translation {
        full["sample"] = json!(sample.map(|_| "sampleText").unwrap_or("zh-Hans"));
        full["sampleSha256"] = full["translationsSha256"].take();
    }
    if let Some(source) = preserved {
        full["preserveSource"] = source.info;
    }
    if let Some(samples) = sample_info {
        full["patchTextQuery"] = json!(query);
        full["patchSamples"] = samples;
    }
    if let Some(parent) = report.parent() {
        fs::create_dir_all(parent)?;
    }
    resolve_relative(workspace, report_path)?;
    write_json(&report, &full).map_err(file_error)?;
    let mut summary = full;
    if let Some(fonts) = summary["fonts"].as_array_mut() {
        for font in fonts {
            limit_samples(font);
            if let Some(source) = font.get_mut("preservedSource") {
                limit_samples(source);
            }
        }
    }
    summary["reportFile"] = json!(report_path);
    summary["reportSha256"] = json!(hash_file(&report).map_err(file_error)?);
    summary["success"] = json!(true);
    Ok(summary)
}

pub(super) fn patch_samples(
    inputs: &AdaptationInputs,
    query: &str,
    dialogue: Option<&[TranslationUnit]>,
) -> Result<BTreeMap<String, String>, EngineError> {
    if query.trim().is_empty() || query.chars().count() > 80 {
        return Err(EngineError::Protocol(
            "patchTextQuery 需要 1～80 个字符。".into(),
        ));
    }
    let (path, legacy) = inputs
        .repair_translations
        .as_ref()
        .ok_or_else(|| EngineError::Rejected("当前修复没有可读取的补丁译文快照。".into()))?;
    let texts = patch_texts(path, *legacy)?;
    if let Some(units) = dialogue {
        return Ok(units
            .iter()
            .filter(|unit| unit.kind == "dialogue")
            .filter_map(|unit| {
                let line = texts.get(&unit.id)?.as_str()?;
                (line.contains(query) && replayable(unit, line))
                    .then(|| (unit.id.clone(), line.to_owned()))
            })
            .take(3)
            .collect());
    }
    Ok(texts
        .iter()
        .filter_map(|(id, value)| {
            let line = value.as_str()?;
            line.contains(query).then(|| (id.clone(), line.to_owned()))
        })
        .take(3)
        .collect())
}

fn replayable(unit: &TranslationUnit, line: &str) -> bool {
    line != unit.source_text
        && line.chars().count() <= 2048
        && gamel10n_translation::text::validate(unit, line).is_empty()
}

fn patch_texts(path: &Path, legacy: bool) -> Result<serde_json::Map<String, Value>, EngineError> {
    let mut snapshot: Value = serde_json::from_slice(&read_bounded(path)?)?;
    let texts = if legacy && snapshot.get("texts").is_some() {
        snapshot["texts"].take()
    } else {
        snapshot
    };
    match texts {
        Value::Object(map) => Ok(map),
        _ => Err(EngineError::Protocol("补丁译文快照缺少译文表。".into())),
    }
}

pub(super) fn sample_excerpts(
    samples: &BTreeMap<String, String>,
    query: &str,
    baseline: &[TranslationUnit],
) -> Value {
    Value::Array(
        samples
            .iter()
            .map(|(id, line)| {
                let position = line.find(query).unwrap_or_default();
                let start = line[..position]
                    .char_indices()
                    .rev()
                    .nth(39)
                    .map_or(0, |(i, _)| i);
                let excerpt: String = line[start..].chars().take(200).collect();
                let mut sample = json!({"id":id,"excerpt":excerpt});
                if let Some((offset, unit)) =
                    baseline.iter().enumerate().find(|(_, unit)| unit.id == *id)
                {
                    sample["baseline"] = json!({
                        "offset":offset, "resourcePath":unit.resource_path, "kind":unit.kind,
                        "locatorExcerpt":first_chars(&unit.locator, 200),
                        "sourceExcerpt":first_chars(&unit.source_text, 120)
                    });
                }
                sample
            })
            .collect(),
    )
}

/// Bind reported dialogue glyphs to complete translations from the tested patch.
pub(super) async fn prepare_repair(
    service: &EngineService,
    request: &AdaptationRequest<'_>,
    reported: &BTreeMap<String, String>,
    appearance_only: bool,
    prior: Option<&crate::service::glyph_repair::GlyphRepair>,
    cancellation: &CancellationToken,
) -> Result<Option<crate::service::glyph_repair::GlyphRepair>, EngineError> {
    if request.inputs.repair_issue != Some(RepairIssue::Font)
        || (reported.is_empty() && prior.is_none())
    {
        return Ok(None);
    }
    let Some((path, legacy)) = &request.inputs.repair_translations else {
        return Ok(None);
    };
    // A snapshot unavailable for replay still permits ordinary repair and verification.
    if fs::metadata(path).is_ok_and(|meta| meta.len() > MAX_FONT_FILE_BYTES as u64) {
        return Ok(None);
    }
    let Ok(texts) = patch_texts(path, *legacy) else {
        return Ok(None);
    };
    let previous = prior.map(|check| &check.translations);
    let units: BTreeMap<_, _> = request
        .baseline_units
        .iter()
        .filter(|unit| {
            unit.kind == "dialogue"
                && (reported.contains_key(&unit.id)
                    || previous.is_some_and(|rows| rows.contains_key(&unit.id)))
        })
        .map(|unit| (&unit.id, unit))
        .collect();
    let mut resource = prior.map(|check| &check.resource);
    let mut translations = BTreeMap::new();
    let mut characters = BTreeSet::new();
    let mut required = BTreeSet::new();
    // Give the previously bound lines priority when adding a report to a full sample.
    for id in previous
        .into_iter()
        .flat_map(|rows| rows.keys())
        .chain(reported.keys())
    {
        if translations.contains_key(id) || translations.len() == 3 {
            continue;
        }
        let (Some(unit), Some(text)) = (units.get(id), texts.get(id).and_then(Value::as_str))
        else {
            continue;
        };
        if resource.is_some_and(|r| r != &unit.resource_path) || !replayable(unit, text) {
            continue;
        }
        let old = prior.filter(|p| p.translations.contains_key(id));
        let existing = old.into_iter().flat_map(|p| {
            p.characters
                .chars()
                .map(|c| (c, !p.fallback_characters.contains(c)))
        });
        let new = reported
            .get(id)
            .into_iter()
            .flat_map(|s| s.chars())
            .map(|c| (c, !appearance_only));
        for (ch, must_cover) in existing.chain(new) {
            if ch.is_whitespace()
                || !text.contains(ch)
                || (characters.len() == 24 && !characters.contains(&ch))
            {
                continue;
            }
            characters.insert(ch);
            if must_cover {
                required.insert(ch);
            }
            resource = Some(&unit.resource_path);
            translations
                .entry(id.clone())
                .or_insert_with(|| text.to_owned());
        }
    }
    let Some(resource) = resource.filter(|_| !characters.is_empty()) else {
        return Ok(None);
    };
    let characters: String = characters.into_iter().collect();
    let binding = if let Some(files) = &request.inputs.repair_files {
        service
            .inspect_dialogue_font(
                json!({
                    "gameDirectory": request.game_directory, "files": files,
                    "resource": resource, "characters": characters,
                }),
                cancellation,
            )
            .await?
    } else {
        Value::Null
    };
    // Without a resolved font, retain which characters were reported for appearance only.
    // A later resolved binding can then distinguish these from required missing glyphs.
    let fallback_characters = if binding.is_object() {
        binding["missing"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .flat_map(str::chars)
            .filter(|c| !required.contains(c))
            .collect()
    } else {
        characters
            .chars()
            .filter(|c| !required.contains(c))
            .collect()
    };
    Ok(Some(crate::service::glyph_repair::GlyphRepair {
        resource: resource.clone(),
        translations,
        characters,
        fallback_characters,
        binding,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn feedback_dialogue_is_replayed_even_without_a_font_binding() {
        let root = tempfile::tempdir().unwrap();
        let (service, mut request, workspace, mut state) =
            super::super::tests::fixture(root.path());
        if !service.tools.python().is_file() {
            return;
        }
        let snapshot = root.path().join("translations.json");
        let line = "那是一个月色美丽的夜晚。";
        fs::write(&snapshot, serde_json::to_vec(&json!({"0":line})).unwrap()).unwrap();
        request.inputs.repair_issue = Some(RepairIssue::Font);
        request.inputs.repair_translations = Some((snapshot, false));
        let units = [TranslationUnit {
            id: "0".into(),
            resource_path: "text.json".into(),
            locator: "0".into(),
            source_text: "原文".into(),
            context: "stable".into(),
            speaker: None,
            kind: "dialogue".into(),
            protected_tokens: None,
            shared_text_group: None,
        }];
        let mut request = AdaptationRequest {
            baseline_units: &units,
            ..request
        };
        let token = CancellationToken::new();
        let reported = BTreeMap::from([("0".into(), "丽".into())]);
        // A missing font-file snapshot must not discard an available feedback line.
        let visible = prepare_repair(&service, &request, &reported, true, None, &token)
            .await
            .unwrap()
            .unwrap();
        assert!(visible.binding.is_null());
        assert_eq!(visible.fallback_characters, "丽");
        assert_eq!(visible.translations["0"], line);

        // The game format does not have a registered dialogue-font reader.
        request.inputs.repair_files = Some(BTreeMap::from([(
            "text.json".into(),
            request.game_directory.join("text.json"),
        )]));
        state
            .extra
            .insert("dialogueFontRepair".into(), json!(visible));
        let selected = service
            .adaptation_tool(
                &request,
                &workspace,
                &mut state,
                "inspect_existing_text",
                &json!({"patchTextQuery":line,"selectedGlyphs":"丽月"}),
                &token,
                None,
            )
            .await
            .unwrap();
        assert_eq!(selected["feedbackReplay"]["fontBindingKnown"], false);
        assert!(selected.get("selectedDialogueFont").is_none());
        let visible: crate::service::glyph_repair::GlyphRepair =
            serde_json::from_value(state.extra["dialogueFontRepair"].clone()).unwrap();
        assert!(visible.binding.is_null());
        assert_eq!(visible.fallback_characters, "丽月");
        let missing = prepare_repair(&service, &request, &reported, false, Some(&visible), &token)
            .await
            .unwrap()
            .unwrap();
        assert!(missing.binding.is_null());
        assert_eq!(missing.fallback_characters, "月");
        let resumed = prepare_repair(
            &service,
            &request,
            &BTreeMap::new(),
            true,
            Some(&missing),
            &token,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(resumed.fallback_characters, "月");
        assert_eq!(resumed.translations["0"], line);

        // Simulate a defect affecting the feedback translation only. The normal
        // acceptance entry point must exercise it even without a known font.
        state
            .extra
            .insert("dialogueFontRepair".into(), json!(resumed));
        let adapter = workspace.join("src/adapter.py");
        let source = fs::read_to_string(&adapter).unwrap();
        let broken = source.replace(
            "    changed = [",
            "    if '月色美丽' in translations.get('0', ''):\n        raise ValueError('feedback line build failure')\n    changed = [",
        );
        fs::write(&adapter, broken).unwrap();
        let args = json!({"kind":"engine", "key":"fixture", "name":"Fixture", "resourcePatterns":["*.json"]});
        let failed = service
            .test_adapter(&request, &workspace, &mut state, &args, &token, None)
            .await
            .unwrap();
        assert_eq!(failed["passed"], false, "{failed}");
        assert!(
            failed["diagnostics"]
                .to_string()
                .contains("feedback line build failure"),
            "{failed}"
        );

        fs::write(&adapter, source).unwrap();
        let verified = service
            .test_adapter(&request, &workspace, &mut state, &args, &token, None)
            .await
            .unwrap();
        assert_eq!(verified["passed"], true, "{verified}");
        assert!(
            verified["diagnostics"]
                .to_string()
                .contains("反馈字符「丽月」的显示效果需要实机确认"),
            "{verified}"
        );
    }

    #[tokio::test]
    async fn resumed_context_recalls_only_the_observed_original_dialogue_font() {
        let root = tempfile::tempdir().unwrap();
        let session = root.path().join("session.json");
        let mut state = Session::default();
        state
            .extra
            .insert("resourceHashes".into(), json!({"text.pack":"original"}));
        let report = json!({
            "resource":"text.pack","face":"Source Bold","file":"fonts/bold.otf",
            "registrationScript":"styles","missingCount":10,"missing":"业东为义书产们军则务"
        });
        let observation = source_font_observation(&state, &report).unwrap();
        state.extra.insert("sourceDialogueFont".into(), observation);
        assert!(previous_source_font(&state).is_none());

        state
            .messages
            .push(json!({"role":"user","content":report.to_string()}));
        state.history_start = state.messages.len();
        save_session(&session, &mut state).await.unwrap();
        let mut state = load_session(&session).unwrap();
        let resumed = decision::build(&mut state, root.path(), &BTreeSet::new()).unwrap();
        let message = resumed.replay.messages.last().unwrap()["content"]
            .as_str()
            .unwrap();
        assert!(message.contains("observedOriginalDialogueFont"));
        assert!(message.contains("fonts/bold.otf"));
        assert!(message.contains(r#""missingSample":"业东为义书产们军""#));
        let next = decision::build(&mut state, root.path(), &BTreeSet::new()).unwrap();
        assert_eq!(next.components["snapshotBytes"], 0);

        state
            .extra
            .insert("resourceHashes".into(), json!({"text.pack":"changed"}));
        assert!(previous_source_font(&state).is_none());
    }

    #[tokio::test]
    async fn staging_reserves_one_nonblocking_probe_across_resume() {
        let root = tempfile::tempdir().unwrap();
        let (service, mut request, workspace, mut state) =
            super::super::tests::fixture(root.path());
        request.inputs.font_probe_language = Some("简体中文".into());
        let token = CancellationToken::new();
        fs::write(request.game_directory.join("unknown.xp3"), b"unsupported").unwrap();
        for file in ["text.json", "unknown.xp3", "unknown.xp3"] {
            let staged = service
                .adaptation_tool(
                    &request,
                    &workspace,
                    &mut state,
                    "stage_resources",
                    &json!({"files":[file]}),
                    &token,
                    None,
                )
                .await
                .unwrap();
            assert_eq!(staged["staged"], json!([file]));
            assert!(staged.get("fontAdvice").is_none());
            if file == "text.json" {
                assert!(!state.extra.contains_key("fontProbeAttempted"));
            } else {
                state = load_session(&workspace.join("session.json")).unwrap();
                assert_eq!(state.extra["fontProbeAttempted"], true);
            }
        }
    }

    #[tokio::test]
    async fn pending_font_probe_resumes_only_when_its_companion_is_staged() {
        let root = tempfile::tempdir().unwrap();
        let (service, mut request, workspace, mut state) =
            super::super::tests::fixture(root.path());
        request.inputs.font_probe_language = Some("简体中文".into());
        let pending = json!({"resource":"scene.xp3", "awaitExtension":"exe"});
        state
            .extra
            .insert("fontProbeAttempted".into(), pending.clone());
        let token = CancellationToken::new();
        for (name, expected) in [
            ("scene.xp3", &pending),
            ("font.txt", &pending),
            ("Game.EXE", &json!(true)),
        ] {
            fs::write(request.game_directory.join(name), []).unwrap();
            let result = service
                .adaptation_tool(
                    &request,
                    &workspace,
                    &mut state,
                    "stage_resources",
                    &json!({"files":[name]}),
                    &token,
                    None,
                )
                .await
                .unwrap();
            assert!(result.get("fontAdvice").is_none());
            assert_eq!(&state.extra["fontProbeAttempted"], expected);
            save_session(&workspace.join("session.json"), &mut state)
                .await
                .unwrap();
            state = load_session(&workspace.join("session.json")).unwrap();
        }
    }

    // Minimal SFNT with a Unicode format 12 cmap: one BMP and one supplementary glyph.
    fn font() -> Vec<u8> {
        font_with_bmp('中')
    }

    fn font_with_bmp(bmp: char) -> Vec<u8> {
        let mut head = vec![0u8; 54];
        head[18..20].copy_from_slice(&1000u16.to_be_bytes());
        let mut hhea = vec![0u8; 36];
        hhea[34..36].copy_from_slice(&3u16.to_be_bytes());
        let mut maxp = vec![0, 0, 0x50, 0, 0, 3];
        let mut cmap = vec![0, 0, 0, 1, 0, 3, 0, 10, 0, 0, 0, 12, 0, 12, 0, 0];
        cmap.extend(40u32.to_be_bytes());
        cmap.extend(0u32.to_be_bytes());
        cmap.extend(2u32.to_be_bytes());
        for (ch, glyph) in [(bmp as u32, 1u32), (0x1f600, 2)] {
            cmap.extend(ch.to_be_bytes());
            cmap.extend(ch.to_be_bytes());
            cmap.extend(glyph.to_be_bytes());
        }
        let tables = [
            (*b"head", head),
            (*b"hhea", hhea),
            (*b"maxp", std::mem::take(&mut maxp)),
            (*b"cmap", cmap),
        ];
        let mut data = vec![0, 1, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0];
        let mut offset = 12 + 16 * tables.len();
        for (tag, table) in &tables {
            data.extend(tag);
            data.extend(0u32.to_be_bytes());
            data.extend((offset as u32).to_be_bytes());
            data.extend((table.len() as u32).to_be_bytes());
            offset += table.len();
        }
        for (_, table) in tables {
            data.extend(table);
        }
        data
    }

    #[tokio::test]
    async fn staged_font_files_and_extracted_faces_support_samples_before_translation() {
        let root = tempfile::tempdir().unwrap();
        let (service, mut request, workspace, mut state) =
            super::super::tests::fixture(root.path());
        request.inputs.font_probe_language = Some("zh-Hans".into());
        for (name, ch) in [("menu.ttf", '中'), ("dialogue.otf", '见')] {
            fs::write(request.game_directory.join(name), font_with_bmp(ch)).unwrap();
        }
        let cancel = CancellationToken::new();
        let args = json!({"files":["menu.ttf","dialogue.otf"]});
        let staged = service
            .adaptation_tool(
                &request,
                &workspace,
                &mut state,
                "stage_resources",
                &args,
                &cancel,
                None,
            )
            .await
            .unwrap();
        let fonts = staged["fontAdvice"]["fontFiles"].as_array().unwrap();
        assert_eq!(fonts.len(), 2);
        assert_eq!(fonts[1]["path"], "resources/menu.ttf");
        assert_eq!(fonts[1]["coverage"]["tested"], 311);
        let session = workspace.join("session.json");
        save_session(&session, &mut state).await.unwrap();
        state = load_session(&session).unwrap();
        let again = service
            .adaptation_tool(
                &request,
                &workspace,
                &mut state,
                "stage_resources",
                &args,
                &cancel,
                None,
            )
            .await
            .unwrap();
        assert!(again.get("fontAdvice").is_none());

        let mut check =
            json!({"fonts":[{"path":"resources/menu.ttf"}],"reportFile":"work/sample.json"});
        let report = service
            .adaptation_tool(
                &request,
                &workspace,
                &mut state,
                "inspect_font_coverage",
                &check,
                &cancel,
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            report["fonts"][0]["missingCount"],
            fonts[1]["coverage"]["missingCount"]
        );
        assert!(report["translationsSha256"].is_null());
        check["sampleText"] = json!("中Ω");
        request.inputs.font_probe_language = Some("Greek".into());
        let report = service
            .adaptation_tool(
                &request,
                &workspace,
                &mut state,
                "inspect_font_coverage",
                &check,
                &cancel,
                None,
            )
            .await
            .unwrap();
        assert_eq!(report["fonts"][0]["missing"], json!(["U+03A9"]));
    }

    #[tokio::test]
    async fn unpacking_a_font_returns_coverage_in_the_same_tool_result() {
        let root = tempfile::tempdir().unwrap();
        let (service, mut request, workspace, mut state) =
            super::super::tests::fixture(root.path());
        request.inputs.font_probe_language = Some("zh-CN".into());
        fs::create_dir_all(workspace.join("work")).unwrap();
        fs::write(workspace.join("work/member.bin"), font()).unwrap();
        let result = service.adaptation_tool(&request, &workspace, &mut state, "run_engine_python",
            &json!({"script":"work/extract.py","content":"from pathlib import Path\nPath('work/scene.ttf').write_bytes(Path('work/member.bin').read_bytes())\n"}),
            &CancellationToken::new(), None).await.unwrap();
        assert_eq!(result["success"], true, "{result}");
        let face = &result["fontAdvice"]["fontFiles"][0];
        assert_eq!(face["path"], "work/scene.ttf");
        assert_eq!(face["coverage"]["tested"], 311);
    }

    #[test]
    fn whole_face_compares_only_scoped_translations_and_previously_covered_source() {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        fs::create_dir(&work).unwrap();
        fs::write(work.join("original.ttf"), font_with_bmp('見')).unwrap();
        fs::write(work.join("candidate.ttf"), font_with_bmp('请')).unwrap();
        let snapshot = work.join("patch.json");
        fs::write(
            &snapshot,
            r#"{"texts":{"d":"请","menu":"错","other":"错"}}"#,
        )
        .unwrap();
        let inputs = AdaptationInputs {
            repair_translations: Some((snapshot, true)),
            ..Default::default()
        };
        let unit = |id: &str, kind: &str, resource: &str, source: &str| TranslationUnit {
            id: id.into(),
            kind: kind.into(),
            resource_path: resource.into(),
            source_text: source.into(),
            context: String::new(),
            locator: id.into(),
            speaker: None,
            protected_tokens: None,
            shared_text_group: None,
        };
        let baseline = [
            unit("d", "dialogue", "game/scripts", "未"),
            unit("untranslated", "dialogue", "game/scripts", "見"),
            unit("menu", "menu", "game/scripts", "😀"),
            unit("other", "dialogue", "other", "😀"),
        ];
        let args = json!({"preserveSource":{"path":"work/original.ttf","resourcePath":"Game\\Scripts","kind":"dialogue"},
            "fonts":[{"path":"work/candidate.ttf"},{"path":"work/original.ttf"}],"reportFile":"work/result.json"});
        let check = |args: &Value| {
            run(
                root.path(),
                &Session::default(),
                &inputs,
                &baseline,
                args,
                &CancellationToken::new(),
            )
        };
        let result = check(&args).unwrap();
        assert_eq!(result["preserveSource"]["sourceUnits"], 2);
        assert_eq!(result["fonts"][0]["missingCount"], 0);
        assert_eq!(result["fonts"][0]["preservedSource"]["tested"], 1);
        assert_eq!(
            result["fonts"][0]["preservedSource"]["missing"],
            json!(["U+898B"])
        );
        assert_eq!(result["fonts"][1]["missing"], json!(["U+8BF7"]));
        assert_eq!(result["fonts"][1]["preservedSource"]["missingCount"], 0);

        fs::write(work.join("source.json"), r#"["未見"]"#).unwrap();
        fs::write(work.join("target.json"), r#"["请"]"#).unwrap();
        let mut custom = args.clone();
        custom["preserveSource"] =
            json!({"path":"work/original.ttf","sourceTextsFile":"work/source.json"});
        custom["translationsFile"] = json!("work/target.json");
        assert_eq!(check(&custom).unwrap()["fonts"], result["fonts"]);
        custom["reportFile"] = json!("work/source.json");
        assert!(check(&custom).is_err());
        assert_eq!(
            fs::read_to_string(work.join("source.json")).unwrap(),
            r#"["未見"]"#
        );
    }

    #[test]
    fn full_corpus_checks_bmp_and_supplementary_characters_and_retains_report() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("work")).unwrap();
        fs::write(
            root.path().join("work/text.json"),
            "{\"a\":\"中😀缺\",\"b\":\"中\\n\"}",
        )
        .unwrap();
        fs::write(root.path().join("work/font.ttf"), font()).unwrap();
        let args = json!({"translationsFile":"work/text.json","fonts":[{"path":"work/font.ttf"}],"reportFile":"work/report.json"});
        let check = || {
            run(
                root.path(),
                &Session::default(),
                &AdaptationInputs::default(),
                &[],
                &args,
                &CancellationToken::new(),
            )
        };
        let result = check().unwrap();
        assert_eq!(result["fonts"][0]["status"], "inspected");
        assert_eq!(result["fonts"][0]["tested"], 3);
        assert_eq!(result["fonts"][0]["covered"], 2);
        assert_eq!(result["fonts"][0]["missing"], json!(["U+7F3A"]));
        assert_eq!(result["validation"], false);
        assert!(root.path().join("work/report.json").is_file());
        fs::write(root.path().join("work/font.ttf"), b"unknown font").unwrap();
        assert_eq!(check().unwrap()["fonts"][0]["status"], "unreadable");
    }

    #[test]
    fn malformed_corpus_and_output_overwrite_are_rejected() {
        assert!(characters(&json!({"metadata":{"name":"not translations"}})).is_err());
        let root = tempfile::tempdir().unwrap();
        let args = json!({"translationsFile":"work/text.json","fonts":[{"path":"work/font.ttf"}],"reportFile":"work/text.json"});
        assert!(
            run(
                root.path(),
                &Session::default(),
                &AdaptationInputs::default(),
                &[],
                &args,
                &CancellationToken::new()
            )
            .unwrap_err()
            .to_string()
            .contains("不能覆盖")
        );
        assert!(
            coverage(
                &unicode_face(&font(), 0).unwrap(),
                &BTreeSet::from(['中']),
                &{
                    let token = CancellationToken::new();
                    token.cancel();
                    token
                }
            )
            .is_err()
        );
    }

    #[test]
    fn dialogue_query_selects_replayable_lines_before_limiting_results() {
        let root = tempfile::tempdir().unwrap();
        let (_, mut request, _, _) = super::super::tests::fixture(root.path());
        let mut lines = BTreeMap::new();
        let mut units = Vec::new();
        for (id, kind) in [
            ("1", "menu"),
            ("2", "choice"),
            ("3", "ui"),
            ("4", "dialogue"),
            ("5", "dialogue"),
        ] {
            let mut unit: TranslationUnit =
                serde_json::from_value(json!({"id":id, "resourcePath":"scene",
                "locator":id, "kind":kind, "sourceText":"台詞", "context":""}))
                .unwrap();
            if id == "4" {
                unit.source_text.push_str("{name}");
                unit.protected_tokens = Some(vec!["{name}".into()]);
            }
            units.push(unit);
            lines.insert(id, "请");
        }
        let snapshot = root.path().join("patch.json");
        fs::write(&snapshot, serde_json::to_vec(&lines).unwrap()).unwrap();
        request.inputs.repair_translations = Some((snapshot, false));
        let request = AdaptationRequest {
            baseline_units: &units,
            ..request
        };
        let samples = super::super::tools::inspect_existing_text(
            &request,
            &json!({"patchTextQuery":"请", "selectedGlyphs":"请"}),
        )
        .unwrap();
        assert_eq!(samples["patchSamples"].as_array().unwrap().len(), 1);
        assert_eq!(samples["patchSamples"][0]["id"], "5");
    }

    #[test]
    fn reported_glyph_uses_real_patch_lines_beyond_the_preview_and_the_bound_font() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("snapshot.json");
        let font_path = root.path().join("original.ttf");
        fs::write(&font_path, font()).unwrap();
        let mut state = Session::default();
        state
            .bindings
            .files
            .insert("face.ttf".into(), font_path.clone());
        let args = json!({"patchTextQuery":"请","fonts":[{"path":"resources/face.ttf"}],"reportFile":"work/result.json"});
        let mut lines: BTreeMap<_, _> = (0..120)
            .map(|i| (format!("line-{i:03}"), json!("中")))
            .collect();
        lines.insert(
            "line-120".into(),
            json!(format!("{}请中", "中".repeat(250))),
        );
        lines.insert("line-121".into(), json!("请"));
        let baseline = [TranslationUnit {
            id: "line-120".into(),
            resource_path: "scene.pack".into(),
            locator: "opening/dialogue/7".into(),
            source_text: "どうぞ".into(),
            context: String::new(),
            speaker: None,
            kind: "dialogue".into(),
            protected_tokens: None,
            shared_text_group: None,
        }];
        for legacy in [false, true] {
            let data = if legacy {
                json!({"title":"请","texts":lines})
            } else {
                json!(lines)
            };
            fs::write(&path, serde_json::to_vec(&data).unwrap()).unwrap();
            let inputs = AdaptationInputs {
                repair_translations: Some((path.clone(), legacy)),
                ..Default::default()
            };
            let result = run(
                root.path(),
                &state,
                &inputs,
                &baseline,
                &args,
                &CancellationToken::new(),
            )
            .unwrap();
            assert_eq!(result["patchSamples"][0]["id"], "line-120");
            assert_eq!(
                result["patchSamples"][0]["baseline"],
                json!({"offset":0,"resourcePath":"scene.pack","kind":"dialogue",
                    "locatorExcerpt":"opening/dialogue/7","sourceExcerpt":"どうぞ"})
            );
            assert_eq!(
                result["patchSamples"][1],
                json!({"id":"line-121","excerpt":"请"})
            );
            assert!(
                result["patchSamples"][0]["excerpt"]
                    .as_str()
                    .unwrap()
                    .contains('请')
            );
            assert_eq!(result["fonts"][0]["missingInQuery"], json!(["U+8BF7"]));
            assert_eq!(result["fonts"][0]["tested"], 2);
            let missing_line = json!({"patchTextQuery":"不存在","fonts":args["fonts"],"reportFile":"work/absent.json"});
            assert!(
                run(
                    root.path(),
                    &state,
                    &inputs,
                    &baseline,
                    &missing_line,
                    &CancellationToken::new()
                )
                .is_err()
            );
            assert!(!root.path().join("work/absent.json").exists());
        }
    }
}
