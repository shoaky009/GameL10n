use super::*;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct GlyphRepair {
    pub resource: String,
    pub translations: BTreeMap<String, String>,
    pub characters: String,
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
        let Some(missing) = result["missing"].as_array() else {
            return Ok(Some("对白字体的最终加载路径需要在反馈台词中确认。".into()));
        };
        if !missing.is_empty() {
            let chars = missing.iter().filter_map(Value::as_str).collect::<String>();
            return Err(EngineError::Rejected(format!(
                "试译对白选中的字体 {}（{}）仍缺少反馈字符「{chars}」。",
                result["selection"].as_str().unwrap_or_default(),
                result["file"].as_str().unwrap_or_default(),
            )));
        }
        Ok(None)
    }
}
