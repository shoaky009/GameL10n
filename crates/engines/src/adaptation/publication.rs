//! Tracks coverage evidence and publishes the package that passed verification.

use super::{
    AdaptationRequest, SMALL_EXTRACTION_THRESHOLD, Session, capability,
    copy::copy_unmodified,
    file_error, first_chars, text, verification,
    workspace::{verification_context, workspace_fingerprint},
};
use crate::{
    CancellationToken, EngineError, EngineService,
    discovery::{Inventory, resolve_relative},
};
use gamel10n_translation::files::{hash_text, write_json};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

const MAX_COVERAGE_CHECK_ITEMS: usize = 24;
const MAX_COVERAGE_SAMPLES: usize = 64;
const MAX_COVERAGE_CORRECTION_HISTORY: usize = 8;
const MAX_SHORT_TEXT_FIELD_LEN: usize = 600;
const MAX_COVERAGE_LIST_TOTAL_UTF16: usize = 6_000;

impl EngineService {
    pub(super) async fn finish_adapter(
        &self,
        request: &AdaptationRequest<'_>,
        workspace: &Path,
        state: &mut Session,
        args: &Value,
        cancellation: &CancellationToken,
    ) -> Result<Value, EngineError> {
        let summary = text(args, "summary")?;
        if summary.trim().is_empty() {
            return Err(EngineError::Rejected("发布说明不能为空。".into()));
        }
        if request.improve_existing
            && !(request.objective.eq_ignore_ascii_case("repair")
                && !request.baseline_units.is_empty())
            && state.text_coverage["samples"]
                .as_array()
                .is_none_or(|samples| samples.is_empty())
        {
            return Err(EngineError::Rejected("继续完善已有适配器时，请在 test_adapter 提供独立定位的 coverageSamples，确认反馈涉及的原文和字段已正确提取。".into()));
        }
        let package = state
            .verified_package
            .as_ref()
            .ok_or_else(|| EngineError::Rejected("没有通过完整验收的适配器，不能发布。".into()))?;
        if state
            .extra
            .get("rustVerifiedContextFingerprint")
            .and_then(Value::as_str)
            != Some(
                verification_context(
                    request,
                    state,
                    package["fixedEncodingTarget"]
                        .as_str()
                        .and(request.inputs.target_language.as_deref()),
                )?
                .as_str(),
            )
        {
            return Err(EngineError::Rejected(
                "验收版本、适配目标或已有文本基线发生变化，请重新完整验收。".into(),
            ));
        }
        let implementation = workspace_fingerprint(workspace, state)?;
        if state.verified_fingerprint.as_deref() != Some(&implementation) {
            return Err(EngineError::Rejected(
                "适配器、依赖或已知覆盖发生变化，请重新完整验收。".into(),
            ));
        }
        if state
            .extra
            .get("rustVerifiedCoverageFingerprint")
            .and_then(Value::as_str)
            != Some(&hash_text(&state.text_coverage["samples"].to_string()))
        {
            return Err(EngineError::Rejected(
                "覆盖锚点或遗漏记录发生变化，请重新验收。".into(),
            ));
        }
        let resources: Vec<String> = serde_json::from_value(package["resourceFiles"].clone())?;
        let expected: BTreeMap<String, String> =
            serde_json::from_value(package["resourceHashes"].clone())?;
        if verification::input_hashes(
            &request.game_directory,
            &resources.iter().cloned().collect(),
            &request.inputs,
            &mut verification::FingerprintStats::default(),
        )? != expected
        {
            return Err(EngineError::Rejected(
                "制作输入发生变化，请重新验收。".into(),
            ));
        }
        let pending = coverage_list(state, "pending");
        if small_extraction_needs_review(request, state)
            && (!pending.is_empty()
                || state.text_coverage["samples"]
                    .as_array()
                    .is_none_or(Vec::is_empty)
                || args["smallGameEvidence"]
                    .as_str()
                    .is_none_or(|evidence| evidence.trim().is_empty()))
        {
            return Err(EngineError::Rejected(format!(
                "仅提取 {} 条文本，主要文本覆盖尚未确认，不能发布；allowPartial 不能跳过此检查。继续调查主要脚本和封包；若确为小体量游戏，先提供通过完整验收的 coverageSamples，再用 smallGameEvidence 说明主要文本资源、规模及排除遗漏的依据，且不能仍有已知文字遗漏。",
                state.verification.as_ref().map_or(0, |result| result.units)
            )));
        }
        if !pending.is_empty()
            && !args
                .get("allowPartial")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        {
            return Err(EngineError::Rejected(
                "仍有已知覆盖遗漏；完成当前目标或明确 allowPartial 并在 summary 披露。".into(),
            ));
        }
        let source = verification::build_directory(workspace, &implementation).join("package");
        let (manifest, handle) = verification::checked_package(&source, package)?;
        let game = request
            .inputs
            .inventory(Inventory::scan(&request.game_directory)?)?;
        if manifest.recognition.is_some()
            && game
                .recognize_with(manifest.recognition.as_ref(), &|relative| {
                    request.inputs.file(&request.game_directory, relative).ok()
                })
                .0
                == crate::discovery::RecognitionStatus::NoMatch
        {
            return Err(EngineError::Rejected(
                "声明的必要识别条件不再符合实际游戏，请重新验收。".into(),
            ));
        }
        let probe = self
            .probe_bounded_with_inputs(
                &handle,
                &request.game_directory,
                &manifest.resources(&game),
                &request.inputs,
                cancellation,
            )
            .await?
            .ok_or_else(|| {
                EngineError::Rejected("适配器不再识别制作输入，请重新完整验收。".into())
            })?;
        request
            .inputs
            .fixed_output_encoding_target(&handle, Some(&probe))?;
        if probe.required_files != resources
            || package["probeContext"] != json!(probe.request_context())
        {
            return Err(EngineError::Rejected(
                "游戏必需资源或探测上下文发生变化，请重新暂存并完整验收。".into(),
            ));
        }
        let display_dependencies = self.display_verification_fingerprint(
            &handle,
            &request.game_directory,
            &resources,
            &request.inputs,
        )?;
        if package["displayDependencyFingerprint"].as_str() != display_dependencies.as_deref() {
            return Err(EngineError::Rejected(
                "独立显示检查依赖发生变化，请重新完整验收。".into(),
            ));
        }
        if let Some(profile) =
            crate::launch_companions::missing_locale_profile(&resources, |path| {
                Ok(!request.inputs.excludes(path)
                    && request
                        .inputs
                        .file(&request.game_directory, path)?
                        .is_file())
            })?
        {
            return Err(EngineError::Rejected(format!(
                "所选程序有转区配置尚未纳入验证，请 stage_resources 并声明资源发现规则：{profile}"
            )));
        }
        let destination = resolve_relative(
            &request.package_directory.join("packages"),
            &format!("{}/{}", manifest.id, manifest.version),
        )?;
        fs::create_dir_all(&destination)?;
        for relative in manifest.package_files.keys() {
            copy_unmodified(
                &resolve_relative(&source, relative)?,
                &resolve_relative(&destination, relative)?,
            )?;
        }
        copy_unmodified(
            &source.join("package.json"),
            &destination.join("package.json"),
        )?;
        if let Some(verification) = &state.verification {
            let mut report = serde_json::to_value(verification)?;
            if small_extraction_needs_review(request, state) {
                report["smallGameEvidence"] = args["smallGameEvidence"].clone();
                report["coverageSamples"] = state.text_coverage["samples"].clone();
            }
            write_json(&destination.join("verification.json"), &report).map_err(file_error)?;
            capability::publish(&destination, &manifest, verification)?;
        }
        verification::checked_package(&destination, package)?;
        let runtime_checks = coverage_list(state, "runtimeChecks");
        state.summary = format!(
            "{}{}{}{}",
            if pending.is_empty() {
                ""
            } else {
                "已发布部分文字支持；仍有未覆盖内容。\n"
            },
            first_chars(summary.trim(), 2000),
            if pending.is_empty() {
                String::new()
            } else {
                format!("\n已知未覆盖内容：{}", pending.join("；"))
            },
            if runtime_checks.is_empty() {
                String::new()
            } else {
                format!("\n运行效果待验证：{}", runtime_checks.join("；"))
            }
        );
        state.next_action = "可以提取文本、选择试译并检查游戏显示；静态验收未运行游戏。".into();
        Ok(
            json!({"success":true,"packageDirectory":destination,"id":manifest.id,"version":manifest.version,"summary":state.summary,"runtimeTested":false,"coverageStatus":if !pending.is_empty(){"partial"}else if state.text_coverage["samples"].as_array().is_some_and(|samples|!samples.is_empty()){"samples-verified"}else{"not-assessed"},"pendingCoverage":pending,"runtimeChecks":runtime_checks}),
        )
    }
}

pub(super) fn coverage_list(state: &Session, key: &str) -> Vec<String> {
    state
        .text_coverage
        .get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn small_extraction_needs_review(
    request: &AdaptationRequest<'_>,
    state: &Session,
) -> bool {
    state.verification.as_ref().is_some_and(|verification| {
        verification.passed && verification.units < SMALL_EXTRACTION_THRESHOLD
    }) && !(request.objective.eq_ignore_ascii_case("repair") && !request.baseline_units.is_empty())
}

pub(super) fn apply_coverage(state: &mut Session, args: &Value) -> Result<(), EngineError> {
    let mut coverage = if state.text_coverage.is_object() {
        state.text_coverage.clone()
    } else {
        json!({"samples":[],"pending":[],"runtimeChecks":[],"corrections":[]})
    };
    for key in ["samples", "pending", "runtimeChecks", "corrections"] {
        if coverage[key].is_null() {
            coverage[key] = json!([]);
        }
        if !coverage[key].is_array() {
            return Err(EngineError::Protocol("文字覆盖记录必须是数组。".into()));
        }
    }
    let original_samples = coverage["samples"].clone();
    if let Some(value) = args.get("coverageSampleCorrections") {
        let corrections = value
            .as_array()
            .ok_or_else(|| EngineError::Protocol("样本纠正必须是数组。".into()))?;
        if corrections.is_empty() || corrections.len() > 4 {
            return Err(EngineError::Protocol(
                "每次纠正 1 到 4 个明确误标的样本。".into(),
            ));
        }
        for correction in corrections {
            let reason = text(correction, "reason")?;
            let evidence = text(correction, "evidence")?;
            if reason.trim().is_empty()
                || reason.encode_utf16().count() > 600
                || evidence.trim().is_empty()
                || evidence.encode_utf16().count() > 2000
            {
                return Err(EngineError::Protocol(
                    "样本纠正需要明确的原样本、替代样本、原因和独立资源证据。".into(),
                ));
            }
            let original_key = coverage_sample_key(&correction["original"])?;
            let replacement_key = coverage_sample_key(&correction["replacement"])?;
            let samples = coverage["samples"]
                .as_array()
                .ok_or_else(|| EngineError::Protocol("覆盖锚点无效。".into()))?;
            if coverage["corrections"]
                .as_array()
                .is_some_and(|history| history.contains(correction))
                && samples.iter().any(|sample| {
                    coverage_sample_key(sample).ok().as_ref() == Some(&replacement_key)
                        && sample["sourceText"] == correction["replacement"]["sourceText"]
                })
            {
                continue;
            }
            let original_index = samples
                .iter()
                .position(|sample| {
                    coverage_sample_key(sample).ok().as_ref() == Some(&original_key)
                        && sample["sourceText"] == correction["original"]["sourceText"]
                })
                .ok_or_else(|| {
                    EngineError::Rejected("待纠正样本已变化或不存在，未修改验收记录。".into())
                })?;
            let target_index = samples.iter().position(|sample| {
                coverage_sample_key(sample).ok().as_ref() == Some(&replacement_key)
            });
            if let Some(index) = target_index.filter(|index| *index != original_index)
                && samples[index]["sourceText"] != correction["replacement"]["sourceText"]
            {
                return Err(EngineError::Rejected(
                    "替代位置已有不同的样本，未覆盖其他验收记录。".into(),
                ));
            }
            let samples = coverage["samples"]
                .as_array_mut()
                .ok_or_else(|| EngineError::Protocol("覆盖锚点无效。".into()))?;
            samples.remove(original_index);
            if target_index.is_none() || target_index == Some(original_index) {
                samples.push(correction["replacement"].clone());
            }
            let history = coverage["corrections"]
                .as_array_mut()
                .ok_or_else(|| EngineError::Protocol("样本纠正历史无效。".into()))?;
            if history.len() >= MAX_COVERAGE_CORRECTION_HISTORY {
                history.drain(..history.len() - (MAX_COVERAGE_CORRECTION_HISTORY - 1));
            }
            history.push(correction.clone());
        }
    }
    for (arg, key) in [
        ("pendingCoverage", "pending"),
        ("runtimeChecks", "runtimeChecks"),
    ] {
        if let Some(value) = args.get(arg) {
            let list: Vec<String> = serde_json::from_value(value.clone())?;
            if list.len() > MAX_COVERAGE_CHECK_ITEMS
                || list.iter().any(|item| {
                    item.trim().is_empty() || item.encode_utf16().count() > MAX_SHORT_TEXT_FIELD_LEN
                })
                || list
                    .iter()
                    .map(|item| item.encode_utf16().count())
                    .sum::<usize>()
                    > MAX_COVERAGE_LIST_TOTAL_UTF16
            {
                return Err(EngineError::Protocol(format!(
                    "覆盖或运行检查最多 {MAX_COVERAGE_CHECK_ITEMS} 项。"
                )));
            }
            coverage[key] = json!(list);
        }
    }
    if let Some(value) = args.get("coverageSamples") {
        let samples = value
            .as_array()
            .ok_or_else(|| EngineError::Protocol("coverageSamples 必须是数组。".into()))?;
        for sample in samples {
            let location = coverage_sample_key(sample)?;
            let stored = coverage["samples"]
                .as_array_mut()
                .ok_or_else(|| EngineError::Protocol("已保存覆盖锚点无效。".into()))?;
            if let Some(existing) = stored
                .iter_mut()
                .find(|item| coverage_sample_key(item).ok().as_ref() == Some(&location))
            {
                *existing = sample.clone();
            } else {
                if stored.len() >= MAX_COVERAGE_SAMPLES {
                    return Err(EngineError::Protocol(format!(
                        "覆盖锚点最多 {MAX_COVERAGE_SAMPLES} 项。"
                    )));
                }
                stored.push(sample.clone());
            }
        }
    }
    let samples = coverage["samples"]
        .as_array()
        .ok_or_else(|| EngineError::Protocol("覆盖锚点无效。".into()))?;
    let mut locations = BTreeSet::new();
    let mut total = 0;
    for sample in samples {
        if !locations.insert(coverage_sample_key(sample)?) {
            return Err(EngineError::Protocol("覆盖样本位置不能重复。".into()));
        }
        total += ["resourcePath", "locator", "sourceText"]
            .iter()
            .map(|key| {
                sample[*key]
                    .as_str()
                    .map(|value| value.encode_utf16().count())
                    .unwrap_or(0)
            })
            .sum::<usize>();
    }
    if samples.len() > MAX_COVERAGE_SAMPLES || total > 16000 {
        return Err(EngineError::Protocol(
            "覆盖锚点超过数量或总长度限制。".into(),
        ));
    }
    for key in ["pending", "runtimeChecks"] {
        let list: Vec<String> = serde_json::from_value(coverage[key].clone())?;
        if list.len() > MAX_COVERAGE_CHECK_ITEMS
            || list.iter().any(|item| {
                item.trim().is_empty() || item.encode_utf16().count() > MAX_SHORT_TEXT_FIELD_LEN
            })
            || list
                .iter()
                .map(|item| item.encode_utf16().count())
                .sum::<usize>()
                > MAX_COVERAGE_LIST_TOTAL_UTF16
        {
            return Err(EngineError::Protocol(
                "覆盖或运行检查超过数量或长度限制。".into(),
            ));
        }
    }
    let corrections = coverage["corrections"]
        .as_array()
        .ok_or_else(|| EngineError::Protocol("样本纠正历史无效。".into()))?;
    if corrections.len() > MAX_COVERAGE_CORRECTION_HISTORY {
        return Err(EngineError::Protocol("样本纠正历史超过数量限制。".into()));
    }
    for correction in corrections {
        coverage_sample_key(&correction["original"])?;
        coverage_sample_key(&correction["replacement"])?;
        for (key, maximum) in [("reason", MAX_SHORT_TEXT_FIELD_LEN), ("evidence", 2000)] {
            let value = text(correction, key)?;
            if value.trim().is_empty() || value.encode_utf16().count() > maximum {
                return Err(EngineError::Protocol("样本纠正原因或证据无效。".into()));
            }
        }
    }
    if coverage["samples"] != original_samples {
        state.verified_fingerprint = None;
        state.verified_package = None;
        state.extra.remove("rustVerifiedCoverageFingerprint");
    }
    state.text_coverage = coverage;
    Ok(())
}

fn coverage_sample_key(sample: &Value) -> Result<(String, String), EngineError> {
    for (key, maximum) in [
        ("resourcePath", 512),
        ("locator", 512),
        ("sourceText", 2000),
    ] {
        let value = text(sample, key)?;
        if value.trim().is_empty() || value.encode_utf16().count() > maximum {
            return Err(EngineError::Protocol(
                "覆盖锚点的路径、定位与原文不能为空或超长。".into(),
            ));
        }
    }
    Ok((
        text(sample, "resourcePath")?.replace('\\', "/"),
        text(sample, "locator")?.into(),
    ))
}
