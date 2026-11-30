use super::*;
use crate::protocol::BuildResult;

// Only registered output formats start a reader. Each reader confirms its own layout.
const READERS: &[(&str, &str)] = &[("xp3", "kirikiri_message_font")];

pub(crate) fn reader_for(path: &str) -> Option<&'static str> {
    let extension = Path::new(path).extension()?.to_str()?;
    READERS
        .iter()
        .find(|(suffix, _)| extension.eq_ignore_ascii_case(suffix))
        .map(|(_, reader)| *reader)
}

impl EngineService {
    pub(crate) async fn inspect_font_advice(
        &self,
        candidates: &[Value],
        files: &[String],
        probe_language: Option<&str>,
        characters: &str,
        cancellation: &CancellationToken,
    ) -> Option<Value> {
        let input = json!({
            "operation":"inspect_patch_font", "candidates":candidates, "files":files,
            "probeLanguage":probe_language, "characters":characters,
            "components":self.asset_root.join(ADAPTER_COMPONENTS_DIR),
            "library":self.reference_library(&self.current_reference().ok()?).ok()?,
        });
        let report =
            tokio::time::timeout(Duration::from_secs(2), self.helper(&input, cancellation))
                .await
                .ok()?
                .ok()?;
        report.is_object().then_some(report)
    }

    /// Checks the selected dialogue translations against the built font resource.
    pub async fn patch_font_warning(
        &self,
        request: &AdapterRequest,
        built: &BuildResult,
        units: &[TranslationUnit],
        cancellation: &CancellationToken,
    ) -> Option<String> {
        if built.mode != BuildMode::Replace
            || built.launch.is_some()
            || built.launch_executable.is_some()
        {
            return None;
        }
        let mut candidates = built
            .files
            .iter()
            .filter_map(|path| reader_for(path).map(|reader| (path, reader)));
        let (resource, reader) = candidates.next()?;
        if candidates.next().is_some() {
            return None;
        }
        let path = resolve_relative(request.output_directory.as_deref()?, resource).ok()?;
        let dialogue = units.iter().filter(|unit| {
            unit.kind == "dialogue" && unit.resource_path.eq_ignore_ascii_case(resource)
        });
        let mut characters = BTreeSet::new();
        let translations = request.translations.as_deref()?;
        for unit in dialogue {
            if let Some(text) = translations
                .get(&unit.id)
                .filter(|s| *s != &unit.source_text)
            {
                let mut visible = std::borrow::Cow::Borrowed(text.as_str());
                for token in unit.protected_tokens.iter().flatten() {
                    if !token.is_empty() && visible.contains(token) {
                        visible = visible.replace(token, "").into();
                    }
                }
                characters.extend(
                    visible
                        .chars()
                        .filter(|c| !c.is_whitespace() && !c.is_control()),
                );
            }
        }
        if characters.is_empty() {
            return None;
        }
        let report = self
            .inspect_font_advice(
                &[json!({"reader":reader, "name":resource, "path":path})],
                &built.files,
                None,
                &characters.into_iter().collect::<String>(),
                cancellation,
            )
            .await?;
        let face = report["face"].as_str()?;
        let file = report["file"].as_str()?;
        let count = report["missingCount"].as_u64()?;
        let missing = report["missing"].as_str()?;
        Some(format!(
            "对白默认字体 {face}（{file}）缺少所选对白译文中的 {count} 个字，例如「{missing}」。备用字体的实际显示待实机确认，可继续试译。"
        ))
    }
}
