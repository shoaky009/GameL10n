//! Optional same-character redraws, separate from resource acceptance and its cache.

use super::*;
use crate::adaptation_assets::{BitmapFontSampler, bitmap_font_sampler};
use std::time::Duration;

const SAMPLE_TIMEOUT: Duration = Duration::from_secs(4);

impl AdapterTest<'_, '_> {
    pub(super) async fn sample_bitmap_font(
        &self,
        source: &Path,
        probe: &ProbeResult,
    ) -> Result<Option<Value>, EngineError> {
        let Some(sampler) = bitmap_font_sampler(&self.package.parsed.package_files, probe) else {
            return Ok(None);
        };
        let started = Instant::now();
        let budget = automatic::Budget::new(self.cancellation, SAMPLE_TIMEOUT);
        let result = self
            .run_sampler(source, probe, sampler, &budget.token)
            .await;
        if self.cancellation.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        match result {
            Err(error @ EngineError::Isolation(_)) => Err(error),
            Ok(output) if output["success"] == true => Ok(output["stdout"]
                .as_str()
                .and_then(|stdout| style_advice(stdout, started.elapsed().as_millis()))),
            _ => Ok(None),
        }
    }

    async fn run_sampler(
        &self,
        source: &Path,
        probe: &ProbeResult,
        sampler: BitmapFontSampler<'_>,
        cancellation: &CancellationToken,
    ) -> Result<Value, EngineError> {
        let workspace = &self.package.directory;
        let package = self.package.handle.package_directory().ok_or_else(|| {
            EngineError::Protocol("位图字库抽样需要已验收的 Python 适配器包。".into())
        })?;
        let tools = self.service.tool_paths(Some(package), cancellation).await?;
        let paths = sampler
            .resources
            .iter()
            .map(|name| Ok((name, resolve_relative(source, name)?)))
            .collect::<Result<BTreeMap<_, _>, EngineError>>()?;

        // The runner grants writes to exactly work/ next to the verified package.
        // Own that directory for this invocation only, including on cancellation.
        let scratch = tempfile::Builder::new()
            .prefix("work")
            .rand_bytes(0)
            .tempdir_in(workspace)?;
        let measures = scratch.path().join("measures");
        fs::create_dir(&measures)?;
        for name in [
            "bitmap_font.py",
            "bitmap_renderer.py",
            "bitmap_font_calibration.py",
            "windows_font_metrics.py",
        ] {
            fs::write(measures.join(name), components::source(name)?)?;
        }
        fs::write(
            measures.join("bitmap_font_style.py"),
            include_bytes!("../../../../adapters/components/bitmap_font_style.py"),
        )?;
        if let Some(bridge) = sampler.bridge {
            fs::write(scratch.path().join("bitmap_font_samples.py"), bridge)?;
        }
        let input = json!({
            "adapterDirectory": package,
            "buildHints": probe.build_hints,
            "targetLanguage": self.request.inputs.target_language,
            "toolPaths": tools.paths,
        });
        self.service
            .helper(
                &json!({
                    "operation": "run",
                    "workspace": workspace,
                    "script": "work/check.py",
                    "content": include_str!("../../python/bitmap_font_check.py"),
                    "library": tools.library.map(|library| library.path),
                    "toolPaths": tools.paths,
                    "resourcePaths": paths,
                    "stdin": input.to_string(),
                    "timeoutSeconds": SAMPLE_TIMEOUT.as_secs(),
                }),
                cancellation,
            )
            .await
    }
}

fn style_advice(stdout: &str, elapsed_ms: u128) -> Option<Value> {
    // Adapter code shares this process. Never forward its arbitrary stdout or
    // diagnostics as host recommendations.
    if stdout.len() > 4096 {
        return None;
    }
    let styles: Vec<Style> = serde_json::from_str(stdout).ok()?;
    if styles.is_empty()
        || styles.len() > 4
        || styles.iter().any(|s| {
            !(4..=16).contains(&s.sample_count)
                || s.cell.contains(&0)
                || s.style.chars().count() > 48
                || s.style.chars().any(char::is_control)
        })
    {
        return None;
    }
    let mut result = json!({"styles": styles, "elapsedMs": elapsed_ms});
    if styles.iter().any(|style| !style.deviations.is_empty()) {
        result["advice"] = json!(
            "补字器同字重绘相对原字有一致偏差。可用 bitmap-font 按原字格校准并重验，或保留当前方案做混排试译。此提示不阻止发布。"
        );
    }
    Some(result)
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Style {
    style: String,
    cell: [u32; 2],
    sample_count: u8,
    ink_ratio: f64,
    width_ratio: f64,
    height_ratio: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    horizontal_stroke_ratio: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vertical_stroke_ratio: Option<f64>,
    center_x_delta: f64,
    center_y_delta: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    deviations: Vec<Metric>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum Metric {
    InkRatio,
    WidthRatio,
    HeightRatio,
    HorizontalStrokeRatio,
    VerticalStrokeRatio,
    CenterXDelta,
    CenterYDelta,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_measured_styles_can_supply_advice() {
        let mut group = json!({
            "style":"body","cell":[22,22],"sampleCount":8,
            "inkRatio":1.01,"widthRatio":1.0,"heightRatio":1.0,
            "centerXDelta":0.1,"centerYDelta":-0.1
        });
        let report = |group: &Value| style_advice(&json!([group]).to_string(), 20);
        assert!(report(&group).unwrap().get("advice").is_none());
        group["deviations"] = json!(["unknown metric"]);
        assert!(report(&group).is_none());
        group["deviations"] = json!(["inkRatio"]);
        group["sampleCount"] = json!(1);
        assert!(report(&group).is_none());
        assert!(style_advice("[]", 0).is_none());
        assert!(style_advice("adapter log", 0).is_none());
    }
}
