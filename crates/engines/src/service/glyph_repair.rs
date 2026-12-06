use super::*;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct GlyphRepair {
    pub resource: String,
    pub translations: BTreeMap<String, String>,
    pub characters: String,
    /// Appearance-only characters allowed to retain their previous fallback. With an
    /// unresolved binding, this records the reported appearance characters for later merging.
    #[serde(default, rename = "fallbackCharacters")]
    pub fallback_characters: String,
    pub binding: Value,
}

impl EngineService {
    pub(crate) async fn inspect_dialogue_font(
        &self,
        mut request: Value,
        cancellation: &CancellationToken,
    ) -> Result<Value, EngineError> {
        request["operation"] = json!("inspect_dialogue_font");
        request["components"] = json!(self.asset_root.join(ADAPTER_COMPONENTS_DIR));
        request["library"] = json!(self.reference_library(&self.current_reference()?)?);
        self.helper(&request, cancellation).await
    }
}

impl GlyphRepair {
    pub(super) async fn readback(
        &self,
        service: &EngineService,
        output: &Path,
        built: &crate::protocol::BuildResult,
        token: &CancellationToken,
    ) -> Result<Option<String>, EngineError> {
        if !self.binding.is_object() {
            return Ok(Some(format!(
                "已用反馈台词构建复测补丁，尚未确认游戏实际使用的字体。反馈字符「{}」的显示效果需要实机确认。",
                self.characters
            )));
        }
        let files = built
            .files
            .iter()
            .map(|relative| Ok((relative, resolve_relative(output, relative)?)))
            .collect::<Result<BTreeMap<_, _>, EngineError>>()?;
        let request = json!({
            "files": files, "binding": self.binding, "resource": self.resource, "characters": self.characters,
            "mode": built.mode, "customLaunch": built.launch.is_some() || built.launch_executable.is_some(),
        });
        let result = service.inspect_dialogue_font(request, token).await?;
        self.check_coverage(&result)
    }

    fn check_coverage(&self, result: &Value) -> Result<Option<String>, EngineError> {
        let Some(missing) = result["missing"].as_array() else {
            return Ok(Some("对白字体的最终加载路径需要在反馈台词中确认。".into()));
        };
        if !missing.is_empty() {
            let all = missing.iter().filter_map(Value::as_str).collect::<String>();
            let chars: String = all
                .chars()
                .filter(|c| !self.fallback_characters.contains(*c))
                .collect();
            if chars.is_empty() {
                return Ok(Some(format!(
                    "反馈字符「{all}」在前后两版主字体中均无字形，请在反馈台词中确认备用字体的显示和大小。"
                )));
            }
            return Err(EngineError::Rejected(format!(
                "试译对白选中的字体 {}（{}）仍缺少反馈字符「{chars}」。",
                result["selection"].as_str().unwrap_or_default(),
                result["file"].as_str().unwrap_or_default(),
            )));
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retained_fallback_and_newly_missing_glyphs_have_different_outcomes() {
        let check = GlyphRepair {
            resource: "scene".into(),
            translations: BTreeMap::new(),
            characters: "请中".into(),
            binding: json!({"missing":["请"]}),
            fallback_characters: "请".into(),
        };
        assert!(
            check
                .check_coverage(&json!({"missing":[]}))
                .unwrap()
                .is_none()
        );
        assert!(
            check
                .check_coverage(&json!({"missing":["请"]}))
                .unwrap()
                .is_some()
        );
        assert!(
            check
                .check_coverage(&json!({"missing":["请","中"]}))
                .is_err()
        );
        let missing = GlyphRepair {
            fallback_characters: String::new(),
            ..check
        };
        assert!(missing.check_coverage(&json!({"missing":["请"]})).is_err());
    }
}
