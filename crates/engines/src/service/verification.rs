//! Extraction compatibility and resource roundtrip verification.
use super::*;
use crate::{
    launch_companions,
    protocol::{BuildResult, OP_BUILD, VALIDATION_CONTEXT_VERSION},
    python::readback::{ExpectedExtraction, Extracted},
};
use gamel10n_translation::SharedTextGroups;

const PHASE_ORIGINAL_RESOURCE_CHECK: &str = "original-resource-check";
const PHASE_INITIAL_EXTRACTION: &str = "initial-extraction";
const PHASE_PARTIAL_REEXTRACTION: &str = "partial-translation-re-extraction";
const STAGE_ORIGINAL_ROUNDTRIP: &str = "original-roundtrip";

#[derive(Clone, Copy, PartialEq, Eq)]
enum VerificationMode {
    Complete,
    CompleteWithCleanup,
    FullBuildOnly,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RoundtripStage {
    Original,
    Partial,
    Full,
}

impl RoundtripStage {
    const ALL: [Self; 3] = [Self::Original, Self::Partial, Self::Full];

    fn label(self) -> &'static str {
        match self {
            Self::Original => "原文回填",
            Self::Partial => "部分试译",
            Self::Full => "中文修改",
        }
    }

    fn mismatch(self, message: String) -> EngineError {
        match self {
            Self::Original => EngineError::Incompatible {
                stage: STAGE_ORIGINAL_ROUNDTRIP,
                message,
            },
            Self::Partial | Self::Full => EngineError::Rejected(message),
        }
    }

    fn missing_result(self, message: &str) -> EngineError {
        if self == Self::Original {
            self.mismatch(message.into())
        } else {
            EngineError::Protocol(message.into())
        }
    }

    fn dir_name(self) -> &'static str {
        match self {
            Self::Original => "original",
            Self::Partial => "partial",
            Self::Full => "changed",
        }
    }

    fn build_phase(self) -> &'static str {
        match self {
            Self::Original => "original-byte-roundtrip",
            Self::Partial => "partial-translation-build",
            Self::Full => "full-translation-build",
        }
    }

    fn display_phase(self) -> &'static str {
        match self {
            Self::Partial => "partial-display-readback",
            Self::Original | Self::Full => "full-display-readback",
        }
    }

    fn reextract_phase(self) -> &'static str {
        match self {
            Self::Original => "original-re-extraction",
            Self::Partial => PHASE_PARTIAL_REEXTRACTION,
            Self::Full => "full-translation-re-extraction",
        }
    }

    fn validate_phase(self) -> &'static str {
        match self {
            Self::Original => "original-validation",
            Self::Partial => "partial-translation-validation",
            Self::Full => "full-translation-validation",
        }
    }
}

impl VerificationResult {
    pub(crate) fn initial_extraction_ms(&self) -> Option<u64> {
        self.stage_timings_ms.get(PHASE_INITIAL_EXTRACTION).copied()
    }

    pub(crate) fn partial_build_timings(&self) -> Option<(u64, u64)> {
        Some((
            self.initial_extraction_ms()?,
            *self
                .stage_timings_ms
                .get(RoundtripStage::Partial.build_phase())?,
        ))
    }
}

struct Verification<'a> {
    service: &'a EngineService,
    adapter: &'a AdapterHandle,
    source_directory: &'a Path,
    resources: &'a [String],
    directory: &'a Path,
    before: &'a BTreeMap<String, String>,
    probe: Option<&'a ProbeResult>,
    cancellation: &'a CancellationToken,
    progress: ProgressCallback<'a>,
    display_check: Option<&'a dyn display::DisplayCheck>,
    glyph_repair: Option<&'a glyph_repair::GlyphRepair>,
    failed_build_translations: Option<&'a BTreeMap<String, String>>,
    target_language: Option<&'a str>,
    replay_stage: Option<RoundtripStage>,
    glyph_stage: Option<RoundtripStage>,
    result: VerificationResult,
    phase: &'static str,
    phase_started: Instant,
    issue: Option<crate::VerificationIssue>,
    cleanup_stage_outputs: bool,
}

impl EngineService {
    /// Extract texts from a source already bound to checked resource hashes, and
    /// apply the original-roundtrip phase of full adapter verification.
    pub async fn extract_with_original_roundtrip(
        &self,
        adapter: &AdapterHandle,
        source: &Path,
        probe: &ProbeResult,
        source_hashes: &BTreeMap<String, String>,
        cancellation: &CancellationToken,
    ) -> Result<ExtractionResult, EngineError> {
        if probe
            .required_files
            .iter()
            .any(|path| !source_hashes.contains_key(path))
        {
            return Err(EngineError::Protocol("原文回填缺少资源哈希。".into()));
        }
        let directory = tempfile::tempdir()?;
        let mut run = Verification {
            service: self,
            adapter,
            source_directory: source,
            resources: &probe.required_files,
            directory: directory.path(),
            before: source_hashes,
            probe: Some(probe),
            cancellation,
            progress: None,
            display_check: None,
            glyph_repair: None,
            failed_build_translations: None,
            target_language: None,
            replay_stage: None,
            glyph_stage: None,
            result: VerificationResult::default(),
            phase: PHASE_INITIAL_EXTRACTION,
            phase_started: Instant::now(),
            issue: None,
            cleanup_stage_outputs: false,
        };
        let (extraction, _) = run.extract_initial(None).await?;
        gamel10n_translation::validate_units(&extraction.units).map_err(|error| {
            EngineError::Incompatible {
                stage: STAGE_EXTRACTION,
                message: error.to_string(),
            }
        })?;
        let stage = RoundtripStage::Original;
        run.enter(stage.build_phase());
        let translations = original_roundtrip_translations(Some(probe), &extraction.units);
        run.roundtrip(stage, &extraction, Arc::new(translations))
            .await?;

        let source = source.to_path_buf();
        let resources = probe.required_files.clone();
        let actual = tokio::task::spawn_blocking(move || hashes(&source, &resources))
            .await
            .map_err(|error| EngineError::Protocol(error.to_string()))??;
        if actual != *source_hashes {
            return Err(EngineError::Rejected(
                "适配器修改了原始资源；操作未被接受。".into(),
            ));
        }
        Ok(Arc::unwrap_or_clone(extraction))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Coverage anchors are independent of resource and baseline verification inputs."
    )]
    pub(crate) async fn verify_with_coverage<'a>(
        &self,
        adapter: &AdapterHandle,
        source: &Path,
        resources: &[String],
        directory: &Path,
        baseline: impl IntoIterator<Item = &'a TranslationUnit>,
        coverage: &Value,
        expected_source_hashes: Option<&BTreeMap<String, String>>,
        probe: Option<&ProbeResult>,
        preview: Option<&mut VerificationPreview<'_>>,
        cancellation: &CancellationToken,
        progress: ProgressCallback<'_>,
    ) -> Result<VerificationResult, EngineError> {
        self.verify_with_coverage_options(
            adapter,
            source,
            resources,
            directory,
            baseline,
            coverage,
            expected_source_hashes,
            probe,
            preview,
            None,
            None,
            None,
            VerificationMode::Complete,
            cancellation,
            progress,
        )
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Coverage anchors are independent of resource and baseline verification inputs."
    )]
    pub(crate) async fn verify_with_coverage_cleanup<'a>(
        &self,
        adapter: &AdapterHandle,
        source: &Path,
        resources: &[String],
        directory: &Path,
        baseline: impl IntoIterator<Item = &'a TranslationUnit>,
        coverage: &Value,
        expected_source_hashes: Option<&BTreeMap<String, String>>,
        probe: Option<&ProbeResult>,
        glyph_repair: Option<&glyph_repair::GlyphRepair>,
        failed_build_translations: Option<&BTreeMap<String, String>>,
        target_language: Option<&str>,
        preview: Option<&mut VerificationPreview<'_>>,
        cancellation: &CancellationToken,
        progress: ProgressCallback<'_>,
    ) -> Result<VerificationResult, EngineError> {
        self.verify_with_coverage_options(
            adapter,
            source,
            resources,
            directory,
            baseline,
            coverage,
            expected_source_hashes,
            probe,
            preview,
            glyph_repair,
            failed_build_translations,
            target_language,
            VerificationMode::CompleteWithCleanup,
            cancellation,
            progress,
        )
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "The diagnostic uses the same protected inputs and build settings as complete verification."
    )]
    pub(crate) async fn verify_full_build<'a>(
        &self,
        adapter: &AdapterHandle,
        source: &Path,
        resources: &[String],
        directory: &Path,
        baseline: impl IntoIterator<Item = &'a TranslationUnit>,
        coverage: &Value,
        expected_source_hashes: Option<&BTreeMap<String, String>>,
        probe: Option<&ProbeResult>,
        glyph_repair: Option<&glyph_repair::GlyphRepair>,
        failed_build_translations: Option<&BTreeMap<String, String>>,
        target_language: Option<&str>,
        cancellation: &CancellationToken,
        progress: ProgressCallback<'_>,
    ) -> Result<VerificationResult, EngineError> {
        self.verify_with_coverage_options(
            adapter,
            source,
            resources,
            directory,
            baseline,
            coverage,
            expected_source_hashes,
            probe,
            None,
            glyph_repair,
            failed_build_translations,
            target_language,
            VerificationMode::FullBuildOnly,
            cancellation,
            progress,
        )
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Coverage anchors are independent of resource and baseline verification inputs."
    )]
    async fn verify_with_coverage_options<'a>(
        &self,
        adapter: &AdapterHandle,
        source: &Path,
        resources: &[String],
        directory: &Path,
        baseline: impl IntoIterator<Item = &'a TranslationUnit>,
        coverage: &Value,
        expected_source_hashes: Option<&BTreeMap<String, String>>,
        probe: Option<&ProbeResult>,
        preview: Option<&mut VerificationPreview<'_>>,
        glyph_repair: Option<&glyph_repair::GlyphRepair>,
        failed_build_translations: Option<&BTreeMap<String, String>>,
        target_language: Option<&str>,
        mode: VerificationMode,
        cancellation: &CancellationToken,
        progress: ProgressCallback<'_>,
    ) -> Result<VerificationResult, EngineError> {
        let preparation_started = Instant::now();
        Self::report(progress, "准备验收资源", "正在校验原始资源。");
        fs::create_dir_all(directory)?;
        if let Some(profile) = launch_companions::missing_locale_profile(resources, |path| {
            Ok(resolve_relative(source, path)?.is_file())
        })? {
            return Err(EngineError::Rejected(format!(
                "原程序的转区配置未纳入必需资源：{profile}"
            )));
        }
        // Only reuse hashes calculated by this invocation's input inspection, not
        // hashes from a previous verification or a metadata-only file check.
        let original_hashes = match expected_source_hashes {
            Some(expected) => selected_hashes(expected, resources)?,
            None => hashes(source, resources)?,
        };
        let source_input = crate::ReadOnlySource::open(
            source,
            &resources
                .iter()
                .map(|relative| Ok((relative.clone(), resolve_relative(source, relative)?)))
                .collect::<Result<_, EngineError>>()?,
            cancellation,
        )?;
        let source_directory = source_input.directory();
        let before = hashes(source_directory, resources)?;
        if before != original_hashes {
            return Err(EngineError::Rejected(
                "验收输入发生变化，请重新选择资源。".into(),
            ));
        }
        let mut result = VerificationResult {
            resource_hashes: original_hashes,
            cacheable: true,
            ..VerificationResult::default()
        };
        result.stage_timings_ms.insert(
            "resource-preparation".into(),
            preparation_started.elapsed().as_millis() as u64,
        );
        let phase_started = Instant::now();
        let full_build_only = mode == VerificationMode::FullBuildOnly;
        let adapter_fingerprint = if full_build_only {
            None
        } else {
            verified_adapter_fingerprint(self, adapter)?
        };
        let display_check = if full_build_only {
            None
        } else {
            display::detect(adapter, source_directory, resources, &Default::default())?
        };
        let display_dependencies = display_check
            .as_deref()
            .map(|check| check.dependency_fingerprint(self))
            .transpose();
        let mut run = Verification {
            service: self,
            adapter,
            source_directory,
            resources,
            directory,
            before: &before,
            probe,
            cancellation,
            progress,
            display_check: display_check.as_deref(),
            glyph_repair,
            failed_build_translations,
            target_language,
            replay_stage: None,
            glyph_stage: None,
            result,
            phase: PHASE_INITIAL_EXTRACTION,
            phase_started,
            issue: None,
            cleanup_stage_outputs: mode != VerificationMode::Complete,
        };
        let verified = run
            .verify(baseline, coverage, preview, full_build_only)
            .await;
        let phase = run.phase;
        run.enter(PHASE_ORIGINAL_RESOURCE_CHECK);
        let mut result = run.result;
        let mut verified_extraction = None;
        match verified {
            Ok(extraction) => {
                verified_extraction = Some(extraction);
                result.passed = true;
                result.diagnostics.push(if full_build_only {
                    "全量测试译文构建完成，仍需执行完整验收。".into()
                } else {
                    "文本提取、原文逐字节回填、中文修改及部分翻译验收通过；游戏启动与显示尚未测试。"
                        .into()
                });
            }
            Err(error @ (EngineError::Cancelled | EngineError::Isolation(_))) => return Err(error),
            Err(error) => {
                result.cacheable = !matches!(
                    &error,
                    EngineError::Io(_)
                        | EngineError::Timeout
                        | EngineError::ToolMissing(_)
                        | EngineError::Research(_)
                );
                result.issues.push(
                    run.issue
                        .unwrap_or_else(|| crate::VerificationIssue::from_error(phase, &error)),
                );
                result.diagnostics.push(format!("[{phase}] {error}"));
            }
        }
        Self::report(progress, "复核验收资源", "正在复核原始资源的完整性。");
        check_original_resources(source_directory, resources, &before, &mut result);
        if let Some(check) = run.display_check {
            let stable = display_dependencies.as_ref().is_ok_and(|before| {
                check.dependency_fingerprint(self).ok().as_ref() == before.as_ref()
            });
            result.cacheable &= stable;
            if result.passed && !stable {
                result.passed = false;
                result.issues.push(
                    crate::VerificationIssue::new(
                        crate::VerificationIssueCode::InputChanged,
                        "display-dependency-check",
                    )
                    .difference("stable display verification dependencies", "changed or unavailable"),
                );
                result
                    .diagnostics
                    .push("验收期间无法确认独立显示检查依赖一致，请重新验收。".into());
            }
        }
        record_verification_stage(
            &mut result.stage_timings_ms,
            run.phase,
            &mut run.phase_started,
        );
        if result.passed
            && result.original_roundtrip_passed
            && let (Some(adapter_fingerprint), Some(extraction)) =
                (adapter_fingerprint, verified_extraction)
        {
            let key = extraction_fingerprint(
                &adapter_fingerprint,
                &result.resource_hashes,
                resources,
                probe,
            );
            if let Ok(Some(dependencies)) = &display_dependencies
                && probe.is_some()
            {
                // The verification report remains valid when the optional cache cannot be written.
                let cache_key = display::verification_cache_key(key.clone(), Some(dependencies));
                let _ = write_json(&self.display_cache(&cache_key), &cache_key);
            }
            result.verified_extraction = Some(Arc::new(VerifiedExtraction {
                input_fingerprint: key,
                extraction,
            }));
        }
        write_json(&directory.join("verification.json"), &result)
            .map_err(|error| EngineError::Protocol(error.to_string()))?;
        Ok(result)
    }
}

fn check_original_resources(
    source_directory: &Path,
    resources: &[String],
    before: &BTreeMap<String, String>,
    result: &mut VerificationResult,
) {
    match hashes(source_directory, resources) {
        Ok(actual) if actual == *before => {}
        Ok(_) => {
            result.passed = false;
            result.cacheable = false;
            result.issues.push(
                crate::VerificationIssue::new(
                    crate::VerificationIssueCode::InputChanged,
                    PHASE_ORIGINAL_RESOURCE_CHECK,
                )
                .difference("原始资源", "content changed"),
            );
            result.diagnostics.push("验收期间原始资源发生变化。".into());
        }
        Err(error) => {
            result.passed = false;
            result.cacheable = false;
            result.issues.push(
                crate::VerificationIssue::new(
                    crate::VerificationIssueCode::Storage,
                    PHASE_ORIGINAL_RESOURCE_CHECK,
                )
                .difference("原始资源", &error.to_string()),
            );
            result
                .diagnostics
                .push(format!("原始资源完整性复核失败：{error}"));
        }
    }
}

impl Verification<'_> {
    fn enter(&mut self, phase: &'static str) {
        record_verification_stage(
            &mut self.result.stage_timings_ms,
            self.phase,
            &mut self.phase_started,
        );
        self.phase = phase;
    }

    async fn extract_initial(
        &mut self,
        preview: Option<&VerificationPreview<'_>>,
    ) -> Result<(Arc<ExtractionResult>, AdapterRequest), EngineError> {
        let mut request = AdapterRequest::new(OP_EXTRACT, self.source_directory);
        request.resource_files = Some(self.resources.to_vec());
        if let Some(probe) = self.probe {
            request.set_probe_context(probe);
        }
        let response = self
            .service
            .execute_checked(
                self.adapter,
                &request,
                Some(self.before),
                None,
                preview
                    .and_then(|p| p.previous.upgrade())
                    .map(ExpectedExtraction::original),
                self.cancellation,
            )
            .await?;
        self.result.accepts_validation_context = builtins::checks_resource_scope(self.adapter)
            && response.header.validation_context_version == Some(VALIDATION_CONTEXT_VERSION);
        let extracted = response
            .extraction
            .ok_or_else(|| EngineError::Incompatible {
                stage: STAGE_EXTRACTION,
                message: "适配器未返回提取结果。".into(),
            })?;
        // Sharing requires a fresh extraction with identical order and warnings,
        // including for adapters that return the response via stdout.
        let extracted = match extracted {
            Extracted::Matched(expected) => expected.original,
            Extracted::Full(mut result) => {
                result
                    .units
                    .retain(|unit| !unit.source_text.trim().is_empty());
                preview
                    .and_then(|p| p.previous.upgrade())
                    .filter(|previous| **previous == result)
                    .unwrap_or_else(|| Arc::new(result))
            }
        };
        Ok((extracted, request))
    }

    async fn verify<'a>(
        &mut self,
        baseline: impl IntoIterator<Item = &'a TranslationUnit>,
        coverage: &Value,
        preview: Option<&mut VerificationPreview<'_>>,
        full_build_only: bool,
    ) -> Result<Arc<ExtractionResult>, EngineError> {
        EngineService::report(
            self.progress,
            "验收文本提取",
            "正在检查文本身份与已有译文可复用性。",
        );
        let (extracted, request) = self.extract_initial(preview.as_deref()).await?;
        let units = extracted.units.as_slice();
        self.check_extraction(units, coverage, baseline)?;
        let groups = SharedTextGroups::new(units)
            .map_err(|error| EngineError::Rejected(error.to_string()))?;
        let replay = self
            .failed_build_translations
            .filter(|translations| !translations.is_empty())
            .map(|translations| prepare_replay(translations, units, &groups))
            .transpose()?;
        self.replay_stage = replay.as_ref().map(|(stage, _)| *stage);
        self.glyph_stage = self.glyph_repair.map(|check| {
            let stage = glyph_repair_stage(check, units.len());
            if self.replay_stage == Some(stage) {
                if stage == RoundtripStage::Full {
                    RoundtripStage::Partial
                } else {
                    RoundtripStage::Full
                }
            } else {
                stage
            }
        });
        if full_build_only {
            let stage = RoundtripStage::Full;
            self.enter(stage.build_phase());
            let mut translations = full_roundtrip_translations(units, &groups)?;
            include_glyph_translations(
                &mut translations,
                self.glyph_repair
                    .filter(|_| self.glyph_stage == Some(stage)),
                stage,
                units,
                &groups,
            )?;
            if let Some((RoundtripStage::Full, translations_to_replay)) = replay {
                translations = translations_to_replay;
            }
            EngineService::report(self.progress, "复测全量构建", "正在生成全量测试译文补丁。");
            let (_, _, output) = self
                .build_roundtrip(stage, units, Arc::new(translations))
                .await?;
            let _ = fs::remove_dir_all(&output);
            return Ok(extracted);
        }
        self.enter("repeated-extraction");
        self.check_repeat(&extracted, &request).await?;
        if let Some(preview) = preview {
            preview.previous = Arc::downgrade(&extracted);
            (preview.publish)(Arc::clone(&extracted));
        }
        for stage in RoundtripStage::ALL {
            self.enter(stage.build_phase());
            let mut translations = match stage {
                RoundtripStage::Original => original_roundtrip_translations(self.probe, units),
                RoundtripStage::Partial => partial_roundtrip_translations(units, &groups)?,
                RoundtripStage::Full => full_roundtrip_translations(units, &groups)?,
            };
            include_glyph_translations(
                &mut translations,
                self.glyph_repair
                    .filter(|_| self.glyph_stage == Some(stage)),
                stage,
                units,
                &groups,
            )?;
            if let Some((replay_stage, actual)) = &replay
                && *replay_stage == stage
            {
                translations.clone_from(actual);
                EngineService::report(
                    self.progress,
                    "复测失败补丁",
                    format!("正在复测失败补丁中的 {} 条真实译文。", translations.len()),
                );
            }
            self.roundtrip(stage, &extracted, Arc::new(translations))
                .await?;
            if self.replay_stage == Some(stage) {
                self.result.diagnostics.push(format!(
                    "已通过失败补丁的 {} 条真实译文回填与回读验收。",
                    replay
                        .as_ref()
                        .map_or(0, |(_, translations)| translations.len())
                ));
            }
        }
        Ok(extracted)
    }

    fn check_extraction<'a>(
        &mut self,
        units: &[TranslationUnit],
        coverage: &Value,
        baseline: impl IntoIterator<Item = &'a TranslationUnit>,
    ) -> Result<(), EngineError> {
        gamel10n_translation::validate_units(units)
            .map_err(|error| EngineError::Rejected(error.to_string()))?;
        let mut sources = BTreeMap::new();
        for unit in units {
            *sources.entry(unit.resource_path.as_str()).or_default() += 1;
        }
        self.result.extracted_sources = sources
            .into_iter()
            .map(|(path, count)| (path.to_owned(), count))
            .collect();
        check_coverage_samples(units, coverage)?;
        let by_id: BTreeMap<_, _> = units.iter().map(|unit| (unit.id.as_str(), unit)).collect();
        self.enter("existing-text-compatibility");
        for previous in baseline {
            if by_id.get(previous.id.as_str()).is_none_or(|unit| {
                unit.resource_path != previous.resource_path
                    || unit.locator != previous.locator
                    || unit.source_text != previous.source_text
                    || unit.context != previous.context
                    || unit.speaker != previous.speaker
                    || unit.kind != previous.kind
                    || (previous.shared_text_group.is_some()
                        && unit.shared_text_group != previous.shared_text_group)
                    || token_set(unit) != token_set(previous)
            }) {
                let mismatch = crate::VerificationIssue::new(
                    crate::VerificationIssueCode::IdentityMismatch,
                    self.phase,
                )
                .at(&previous.resource_path, Some(&previous.id))
                .unit_difference(
                    previous,
                    by_id.get(previous.id.as_str()).copied(),
                    &previous.source_text,
                    true,
                    true,
                );
                let fields = mismatch.field_names();
                self.issue = Some(mismatch);
                return Err(EngineError::Rejected(format!(
                    "已有文本身份或上下文发生变化：{}（变化字段：{fields}）",
                    previous.id
                )));
            }
        }
        self.result.units = units.len();
        Ok(())
    }

    async fn check_repeat(
        &mut self,
        original: &Arc<ExtractionResult>,
        request: &AdapterRequest,
    ) -> Result<(), EngineError> {
        let Extracted::Full(repeated) = self
            .service
            .execute_checked(
                self.adapter,
                request,
                Some(self.before),
                None,
                Some(ExpectedExtraction::original(Arc::clone(original))),
                self.cancellation,
            )
            .await?
            .extraction
            .ok_or_else(|| EngineError::Protocol("重复提取缺少结果。".into()))?
        else {
            return Ok(());
        };
        let units = original.units.as_slice();
        if repeated.units == units {
            return Ok(());
        }
        let repeated: BTreeMap<_, _> = repeated
            .units
            .iter()
            .filter(|unit| !unit.source_text.trim().is_empty())
            .map(|unit| (unit.id.as_str(), unit))
            .collect();
        if repeated.len() != units.len() {
            self.issue = Some(
                crate::VerificationIssue::new(crate::VerificationIssueCode::TextCount, self.phase)
                    .difference(&units.len().to_string(), &repeated.len().to_string()),
            );
            return Err(EngineError::Rejected(
                "重复提取改变了文本内容或身份。".into(),
            ));
        }
        if let Some(unit) = units.iter().find(|unit| {
            repeated.get(unit.id.as_str()).is_none_or(|again| {
                again.source_text != unit.source_text
                    || again.context != unit.context
                    || again.resource_path != unit.resource_path
                    || again.locator != unit.locator
                    || again.kind != unit.kind
                    || again.speaker != unit.speaker
                    || again.shared_text_group != unit.shared_text_group
                    || token_set(again) != token_set(unit)
            })
        }) {
            let mismatch = crate::VerificationIssue::new(
                crate::VerificationIssueCode::IdentityMismatch,
                self.phase,
            )
            .at(&unit.resource_path, Some(&unit.id))
            .unit_difference(
                unit,
                repeated.get(unit.id.as_str()).copied(),
                &unit.source_text,
                true,
                true,
            );
            let fields = mismatch.field_names();
            self.issue = Some(mismatch);
            return Err(EngineError::Rejected(format!(
                "重复提取改变了文本内容或身份：{}（变化字段：{fields}）。",
                unit.id
            )));
        }
        Ok(())
    }

    async fn build_roundtrip(
        &mut self,
        stage: RoundtripStage,
        units: &[TranslationUnit],
        translations: Arc<BTreeMap<String, String>>,
    ) -> Result<(AdapterRequest, BuildResult, PathBuf), EngineError> {
        let output = self.directory.join(stage.dir_name());
        if output.exists() {
            return Err(EngineError::Rejected(
                "验收输出目录已存在，请使用新的验收目录。".into(),
            ));
        }
        fs::create_dir_all(&output)?;
        let mut build = AdapterRequest::new(OP_BUILD, self.source_directory);
        build.resource_files = Some(self.resources.to_vec());
        build.output_directory = Some(output.clone());
        build.translations = Some(translations);
        if let Some(probe) = self.probe {
            build.set_probe_context(probe);
            if probe.accepts_patch_locations() {
                build.set_patch_locations(units);
            }
            if probe.uses_target_language() {
                let target_language = if self.replay_stage == Some(stage) {
                    self.target_language.unwrap_or("zh-Hans")
                } else {
                    "zh-Hans"
                };
                build
                    .extra
                    .insert("targetLanguage".into(), json!(target_language));
            }
        }
        let built = self
            .service
            .execute_with_hashes(
                self.adapter,
                &build,
                Some(self.before),
                None,
                self.cancellation,
            )
            .await?
            .build
            .ok_or_else(|| stage.missing_result("缺少回填结果。"))?;
        self.check_output_files(stage, &output, built.mode == BuildMode::Overlay)?;
        Ok((build, built, output))
    }

    async fn roundtrip(
        &mut self,
        stage: RoundtripStage,
        original: &Arc<ExtractionResult>,
        translations: Arc<BTreeMap<String, String>>,
    ) -> Result<(), EngineError> {
        let units = original.units.as_slice();
        EngineService::report(
            self.progress,
            "验收资源回填",
            format!("正在检查{}和未改动文本。", stage.label()),
        );
        let (build, built, output) = self
            .build_roundtrip(stage, units, Arc::clone(&translations))
            .await?;
        let overlay = built.mode == BuildMode::Overlay;
        if let Some(check) = self.glyph_repair
            && self.glyph_stage == Some(stage)
        {
            self.enter(stage.display_phase());
            if let Some(warning) = check
                .readback(self.service, &output, &built, self.cancellation)
                .await?
            {
                self.result.diagnostics.push(warning);
            }
        }
        if stage == RoundtripStage::Original && (!overlay || built.files.is_empty()) {
            self.result.original_roundtrip_passed = true;
            if self.cleanup_stage_outputs {
                let _ = fs::remove_dir_all(&output);
            }
            return Ok(());
        }
        if let Some(check) = self.display_check
            && stage != RoundtripStage::Original
        {
            self.enter(stage.display_phase());
            let warnings = check
                .verify(self.service, &built, &build, units, self.cancellation)
                .await?;
            for warning in warnings {
                if !self.result.diagnostics.contains(&warning) {
                    self.result.diagnostics.push(warning);
                }
            }
        }
        let mut extract = built.extraction_request(self.source_directory, &output, self.resources);
        if let Some(probe) = self.probe {
            extract.set_probe_context(probe);
        }
        self.enter(stage.reextract_phase());
        // Bind reused text to actual output bytes, including companion files.
        let output_hashes = (self.result.accepts_validation_context || overlay)
            .then(|| directory_hashes(&output))
            .transpose()?;
        // Only the default Python policy compares literal IDs and translated
        // text. Context-aware validators need the complete actual output list.
        let expected = (matches!(self.adapter, AdapterHandle::Python { .. })
            && !self.result.accepts_validation_context)
            .then(|| ExpectedExtraction {
                original: Arc::clone(original),
                translations: Some(Arc::clone(&translations)),
            });
        let reextracted = self
            .service
            .execute_checked(
                self.adapter,
                &extract,
                if overlay {
                    Some(self.before)
                } else {
                    output_hashes.as_ref()
                },
                if overlay {
                    output_hashes.as_ref()
                } else {
                    None
                },
                expected,
                self.cancellation,
            )
            .await?
            .extraction
            .ok_or_else(|| stage.missing_result("缺少回填后的提取结果。"))?;
        if let Extracted::Full(actual) = &reextracted {
            self.check_reextraction(stage, units, &translations, actual, overlay)?;
        }
        self.enter(stage.validate_phase());
        let mut validate = build;
        validate.operation = OP_VALIDATE.into();
        built.set_output_context(&mut validate);
        let validation_context = if self.result.accepts_validation_context
            && let Extracted::Full(actual) = &reextracted
        {
            let temporary = tempfile::Builder::new()
                .prefix("validation-context-")
                .tempdir_in(self.directory)?;
            let path = temporary.path().join("context.json");
            write_json(
                &path,
                &ValidationContext {
                    schema_version: VALIDATION_CONTEXT_VERSION,
                    source_directory: self.source_directory,
                    output_directory: &output,
                    resource_files: self.resources,
                    output_files: &built.files,
                    original_units: units,
                    output_units: &actual.units,
                },
            )
            .map_err(|error| EngineError::Protocol(error.to_string()))?;
            validate
                .extra
                .insert("validationContextFile".into(), json!(path.canonicalize()?));
            Some(temporary)
        } else {
            None
        };
        drop(reextracted);
        let validation = self
            .service
            .execute_with_hashes(
                self.adapter,
                &validate,
                Some(self.before),
                output_hashes.as_ref(),
                self.cancellation,
            )
            .await?
            .validation
            .ok_or_else(|| stage.missing_result("缺少适配器校验结果。"))?;
        drop(validation_context);
        if !validation.passed || !validation.issues.is_empty() {
            let summary = validation.issue_summary();
            self.result.adapter_issues = validation.issues;
            return Err(stage.mismatch(summary));
        }
        if stage == RoundtripStage::Original {
            self.result.original_roundtrip_passed = true;
        }
        if self.cleanup_stage_outputs {
            let _ = fs::remove_dir_all(&output);
        }
        Ok(())
    }

    fn check_output_files(
        &mut self,
        stage: RoundtripStage,
        output: &Path,
        overlay: bool,
    ) -> Result<(), EngineError> {
        for relative in self.resources.iter().filter(|_| !overlay) {
            let target = resolve_relative(output, relative)?;
            if !target.is_file() {
                return Err(stage.mismatch(format!("回填遗漏原资源：{relative}")));
            }
            if stage == RoundtripStage::Original
                && hash_file(&target).map_err(|error| EngineError::Protocol(error.to_string()))?
                    != self.before[relative]
            {
                self.issue = Some(
                    crate::VerificationIssue::new(
                        crate::VerificationIssueCode::ByteRoundtrip,
                        self.phase,
                    )
                    .at(relative, None),
                );
                return Err(stage.mismatch(format!(
                    "原文回填改变了资源字节：{relative}"
                )));
            }
            if launch_companions::is_locale_config(relative)
                && hash_file(&target).map_err(|error| EngineError::Protocol(error.to_string()))?
                    != self.before[relative]
            {
                return Err(EngineError::Rejected(format!(
                    "回填改变了原启动转区配置：{relative}"
                )));
            }
        }
        Ok(())
    }

    fn check_reextraction(
        &mut self,
        stage: RoundtripStage,
        units: &[TranslationUnit],
        translations: &BTreeMap<String, String>,
        reextracted: &ExtractionResult,
        overlay: bool,
    ) -> Result<(), EngineError> {
        let stage_label = stage.label();
        let policy = verification_policy::for_adapter(self.adapter);
        let after: BTreeMap<_, _> = reextracted
            .units
            .iter()
            .filter(|unit| !unit.source_text.trim().is_empty())
            .map(|unit| ((policy.unit_key)(unit), unit))
            .collect();
        if after.len() != units.len() {
            self.issue = Some(
                crate::VerificationIssue::new(crate::VerificationIssueCode::TextCount, self.phase)
                    .difference(&units.len().to_string(), &after.len().to_string()),
            );
            return Err(stage.mismatch(format!("{stage_label}改变了文本数量。")));
        }
        for unit in units {
            let actual = after.get(&(policy.unit_key)(unit)).ok_or_else(|| {
                self.issue = Some(
                    crate::VerificationIssue::new(
                        crate::VerificationIssueCode::MissingUnit,
                        self.phase,
                    )
                    .at(&unit.resource_path, Some(&unit.id)),
                );
                stage.mismatch(format!("回填丢失文本 ID：{}", unit.id))
            })?;
            let expected = translations.get(&unit.id).unwrap_or(&unit.source_text);
            let expected = (policy.expected_text)(expected, stage != RoundtripStage::Original);
            if actual.source_text != expected
                || actual.resource_path != unit.resource_path
                || actual.locator != unit.locator
                || (overlay && actual.context != unit.context)
                || (policy.compare_speaker && actual.speaker != unit.speaker)
                || actual.kind != unit.kind
                || actual.shared_text_group != unit.shared_text_group
                || token_set(actual) != token_set(unit)
            {
                let code = if actual.source_text != expected {
                    crate::VerificationIssueCode::TextMismatch
                } else if token_set(actual) != token_set(unit) {
                    crate::VerificationIssueCode::ProtectedTokens
                } else {
                    crate::VerificationIssueCode::IdentityMismatch
                };
                let mismatch = crate::VerificationIssue::new(code, self.phase)
                    .at(&unit.resource_path, Some(&unit.id))
                    .unit_difference(
                        unit,
                        Some(actual),
                        &expected,
                        overlay,
                        policy.compare_speaker,
                    );
                if self.phase == PHASE_PARTIAL_REEXTRACTION && !overlay {
                    self.result.archive_member_retry = ArchiveMemberRetry::for_speaker_difference(
                        &mismatch,
                        unit,
                        units,
                        translations,
                    );
                }
                let fields = mismatch.field_names();
                self.issue = Some(mismatch);
                return Err(stage.mismatch(format!(
                    "{stage_label}未保留文本、身份或上下文：{}（变化字段：{fields}）",
                    unit.id
                )));
            }
        }
        Ok(())
    }
}

fn glyph_repair_stage(check: &glyph_repair::GlyphRepair, unit_count: usize) -> RoundtripStage {
    if unit_count > 1 && check.translations.len() == unit_count {
        RoundtripStage::Full
    } else {
        RoundtripStage::Partial
    }
}

fn include_glyph_translations(
    translations: &mut BTreeMap<String, String>,
    glyph_repair: Option<&glyph_repair::GlyphRepair>,
    stage: RoundtripStage,
    units: &[TranslationUnit],
    groups: &SharedTextGroups<'_>,
) -> Result<(), EngineError> {
    if let Some(check) = glyph_repair {
        let mut overrides = check.translations.clone();
        groups
            .expand_translations(&mut overrides)
            .map_err(|error| EngineError::Rejected(error.to_string()))?;
        translations.extend(
            overrides
                .iter()
                .map(|(id, text)| (id.clone(), text.clone())),
        );
        // Keep an untouched control in the partial roundtrip whenever possible.
        if stage == RoundtripStage::Partial
            && translations.len() == units.len()
            && units.len() > 1
            && let Some(index) = units
                .iter()
                .position(|unit| !overrides.contains_key(&unit.id))
        {
            for &member in groups.members(index) {
                translations.remove(&units[member].id);
            }
        }
    }
    Ok(())
}

fn prepare_replay(
    translations: &BTreeMap<String, String>,
    units: &[TranslationUnit],
    groups: &SharedTextGroups<'_>,
) -> Result<(RoundtripStage, BTreeMap<String, String>), EngineError> {
    let ids: BTreeSet<_> = units.iter().map(|unit| unit.id.as_str()).collect();
    if let Some(id) = translations.keys().find(|id| !ids.contains(id.as_str())) {
        return Err(EngineError::Rejected(format!(
            "失败补丁译文无法对应当前文本 ID：{id}"
        )));
    }
    let mut actual = translations.clone();
    groups
        .expand_translations(&mut actual)
        .map_err(|error| EngineError::Rejected(error.to_string()))?;
    let stage = if actual.len() == units.len() {
        RoundtripStage::Full
    } else {
        RoundtripStage::Partial
    };
    Ok((stage, actual))
}

fn no_editable_text() -> EngineError {
    EngineError::Rejected(
        "所有提取文本均为保护标记或空白，无法生成有效测试译文；请提取可见文字。".into(),
    )
}

fn full_roundtrip_translations(
    units: &[TranslationUnit],
    groups: &SharedTextGroups<'_>,
) -> Result<BTreeMap<String, String>, EngineError> {
    let mut has_edit = false;
    let mut translations = units
        .iter()
        .enumerate()
        .filter(|(index, _)| groups.canonical_index(*index) == *index)
        .map(|(index, unit)| {
            let translation = gamel10n_translation::text::verification_text(unit, index, false);
            has_edit |= translation != unit.source_text;
            (unit.id.clone(), translation)
        })
        .collect();
    if !has_edit {
        return Err(no_editable_text());
    }
    groups
        .expand_translations(&mut translations)
        .map_err(|error| EngineError::Rejected(error.to_string()))?;
    Ok(translations)
}

fn original_roundtrip_translations(
    probe: Option<&ProbeResult>,
    units: &[TranslationUnit],
) -> BTreeMap<String, String> {
    if probe.is_some_and(ProbeResult::accepts_unchanged_build) {
        return BTreeMap::new();
    }
    units
        .iter()
        .map(|unit| (unit.id.clone(), unit.source_text.clone()))
        .collect()
}

fn partial_roundtrip_translations(
    units: &[TranslationUnit],
    groups: &SharedTextGroups<'_>,
) -> Result<BTreeMap<String, String>, EngineError> {
    use gamel10n_translation::text::verification_text;

    // Keep only candidate indices during the partial build and its readback.
    let editable: Vec<_> = (0..units.len())
        .filter(|&index| {
            let unit = &units[index];
            groups.canonical_index(index) == index
                && verification_text(unit, index, false) != unit.source_text
        })
        .collect();
    let first = *editable.first().ok_or_else(no_editable_text)?;
    let middle = (editable.len() > 3).then(|| editable[editable.len() / 2]);
    let mut partial = BTreeMap::new();
    for index in std::iter::once(first).chain(middle) {
        let unit = &units[index];
        partial.insert(unit.id.clone(), verification_text(unit, index, true));
    }
    groups
        .expand_translations(&mut partial)
        .map_err(|error| EngineError::Rejected(error.to_string()))?;
    Ok(partial)
}
