//! Kirikiri XP3 hnfn index summary and sibling-EXE CxDec embedded-PE preparation.

use super::{ArchiveIndexFollowup, Budget, extension};
use crate::{
    CancellationToken, EngineError, EngineService,
    adaptation::{AdaptationRequest, COMPONENT_PROBE_TIMEOUT, components},
    discovery::{Inventory, is_auxiliary_program},
};
use gamel10n_translation::files::hash_text;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

const FORMAT: &str = "KirikiriKs";
const PROTECTED_FLAG_BIT: u64 = 0x8000_0000;
const MAX_CX_SCAN_EXECUTABLES: usize = 4;
const MAX_CX_SCAN_BYTES: u64 = 64 << 20;
const MAX_HXV4_EXE_BYTES: u64 = 32 << 20;

pub(super) const FOLLOWUP: ArchiveIndexFollowup = ArchiveIndexFollowup {
    format: FORMAT,
    inspect: |service, request, inventory, reports, saved_followups, cancellation| {
        Box::pin(enrich(
            service,
            request,
            inventory,
            reports,
            saved_followups,
            cancellation,
        ))
    },
};

fn has_hnfn_tag(report: &Value) -> bool {
    report["indexInspection"]["topLevelTags"]
        .as_array()
        .is_some_and(|tags| {
            tags.iter().any(|item| {
                item["tag"] == "hnfn" && item["count"].as_u64().is_some_and(|count| count > 0)
            })
        })
}

fn has_hxv4_tag(report: &Value) -> bool {
    report["indexInspection"]["topLevelTags"]
        .as_array()
        .is_some_and(|tags| {
            tags.iter().any(|item| {
                item["tag"] == "Hxv4" && item["count"].as_u64().is_some_and(|count| count > 0)
            })
        })
}

fn has_protected_entries(report: &Value) -> bool {
    report["hnfnInspection"]["protectedEntries"]
        .as_u64()
        .is_some_and(|count| count > 0)
        || report["indexInspection"]["infoFlags"]
            .as_array()
            .is_some_and(|flags| {
                flags.iter().any(|item| {
                    item["flags"]
                        .as_u64()
                        .is_some_and(|flag| (flag & PROTECTED_FLAG_BIT) != 0)
                        && item["count"].as_u64().is_some_and(|count| count > 0)
                })
            })
}

fn has_scripts_or_fonts(report: &Value) -> bool {
    let hnfn = &report["hnfnInspection"];
    hnfn["hasScn"] == true
        || hnfn["hasKs"] == true
        || hnfn["hasTjs"] == true
        || hnfn["hasFonts"] == true
}

fn hnfn_source_identity(path: &Path) -> Result<String, EngineError> {
    let metadata = path.metadata()?;
    Ok(hash_text(
        &json!([
            path,
            metadata.len(),
            metadata.modified()?,
            crate::adaptation_context::DISCOVERY_REVISION,
            components::component_sources_version("xp3-hnfn", "xp3_hnfn.py")?
        ])
        .to_string(),
    ))
}

fn compact_hnfn_inspection(raw: &Value) -> Value {
    let has_scn = raw["hasScn"] == true;
    let has_ks = raw["hasKs"] == true;
    let has_tjs = raw["hasTjs"] == true;
    let has_fonts = raw["hasFonts"] == true;
    let ext_limit = if has_scn || has_ks || has_tjs || has_fonts {
        8
    } else {
        3
    };
    let top_extensions: Vec<Value> = raw["topExtensions"]
        .as_array()
        .into_iter()
        .flatten()
        .take(ext_limit)
        .cloned()
        .collect();
    let mut summary = json!({
        "entries": raw["entries"],
        "hnfnCount": raw["hnfnCount"],
        "protectedEntries": raw["protectedEntries"],
        "stubEntries": raw["stubEntries"],
        "collisions": raw["collisions"],
        "hasScn": has_scn,
        "hasKs": has_ks,
        "hasTjs": has_tjs,
        "hasFonts": has_fonts,
        "topExtensions": top_extensions,
    });
    if let Some(fonts) = raw["fontMembers"]
        .as_array()
        .filter(|items| !items.is_empty())
    {
        summary["fontMembers"] = json!(fonts.iter().take(12).cloned().collect::<Vec<_>>());
    }
    if let Some(samples) = raw["scriptSamples"]
        .as_array()
        .filter(|items| !items.is_empty())
    {
        summary["scriptSamples"] = json!(samples.iter().take(3).cloned().collect::<Vec<_>>());
    }
    summary
}

fn cx_scan_source_identity(
    executables: &[(String, PathBuf)],
    has_hnfn: bool,
    has_scn: bool,
    has_fonts: bool,
) -> Result<String, EngineError> {
    let mut files = Vec::with_capacity(executables.len());
    for (relative, path) in executables {
        let metadata = path.metadata()?;
        files.push(json!([relative, path, metadata.len(), metadata.modified()?]));
    }
    Ok(hash_text(
        &json!([
            files,
            has_hnfn,
            has_scn,
            has_fonts,
            crate::adaptation_context::DISCOVERY_REVISION,
            components::component_sources_version("xp3-cx", "xp3_cx.py")?
        ])
        .to_string(),
    ))
}

fn compact_offsets(value: &Value, limit: usize) -> Option<Vec<Value>> {
    let items = value.as_array()?;
    (!items.is_empty()).then(|| items.iter().take(limit).cloned().collect())
}

fn compact_cx_scan(executable: &str, raw: &Value) -> Value {
    let embedded: Vec<Value> = raw["embeddedPe"]
        .as_array()
        .into_iter()
        .flatten()
        .take(4)
        .map(|item| {
            let mut compact = json!({
                "offset": item["offset"],
                "offsetHex": item["offsetHex"],
                "packedBytes": item["packedBytes"],
                "unpackedBytes": item["unpackedBytes"],
                "sha256": item["sha256"],
                "architecture": item["architecture"],
                "dllName": item["dllName"],
                "exports": item["exports"].as_array().map(|v| v.iter().take(8).cloned().collect::<Vec<_>>()).unwrap_or_default(),
                "hasV2Link": item["hasV2Link"],
                "hasFilterName": item["hasFilterName"],
                "hasCxdecText": item["hasCxdecText"],
            });
            if let Some(offsets) = compact_offsets(&item["controlMarkerOffsets"], 4) {
                compact["controlMarkerOffsets"] = json!(offsets);
            }
            if let Some(offsets) = compact_offsets(&item["invertedControlMarkerOffsets"], 4) {
                compact["invertedControlMarkerOffsets"] = json!(offsets);
            }
            if let Some(offsets) = compact_offsets(&item["lcgOffsets"], 4) {
                compact["lcgOffsets"] = json!(offsets);
            }
            if item["cxdecTpmData"].is_object() {
                compact["cxdecTpmData"] = item["cxdecTpmData"].clone();
            }
            if item["prefixHeader"].is_object() {
                compact["prefixHeader"] = item["prefixHeader"].clone();
            }
            compact
        })
        .collect();
    let mut entry = json!({
        "executable": executable,
        "bytes": raw["bytes"],
        "embeddedPeCount": raw["embeddedPeCount"],
        "embeddedPe": embedded,
    });
    if raw["cxdecTpmData"].is_object() {
        entry["cxdecTpmData"] = raw["cxdecTpmData"].clone();
    }
    if let Some(offsets) = compact_offsets(&raw["controlMarkerOffsets"], 4) {
        entry["controlMarkerOffsets"] = json!(offsets);
    }
    if let Some(offsets) = compact_offsets(&raw["invertedControlMarkerOffsets"], 4) {
        entry["invertedControlMarkerOffsets"] = json!(offsets);
    }
    if let Some(count) = raw["lcgOffsets"]
        .as_array()
        .map(Vec::len)
        .filter(|count| *count > 0)
    {
        entry["lcgOffsetCount"] = json!(count);
    }
    entry
}

fn has_valid_tpm_data(value: &Value) -> bool {
    value["cxdecTpmData"]["hasValidParams"] == true
        && value["cxdecTpmData"]["hasControlTable"] == true
}

fn has_cx_hits(executables: &[Value]) -> (bool, bool, bool) {
    let embedded = executables
        .iter()
        .any(|item| item["embeddedPeCount"].as_u64().is_some_and(|n| n > 0));
    let raw_markers = executables.iter().any(|item| {
        item["controlMarkerOffsets"]
            .as_array()
            .is_some_and(|v| !v.is_empty())
            || item["invertedControlMarkerOffsets"]
                .as_array()
                .is_some_and(|v| !v.is_empty())
    });
    let tpm_data = executables.iter().any(|item| {
        has_valid_tpm_data(item)
            || item["embeddedPe"]
                .as_array()
                .is_some_and(|list| list.iter().any(has_valid_tpm_data))
    });
    (embedded, raw_markers, tpm_data)
}

fn cx_recommendations(
    has_hnfn: bool,
    has_scn: bool,
    has_fonts: bool,
    has_embedded_pe: bool,
    has_raw_markers: bool,
    has_cxdec_tpm_data: bool,
) -> (Vec<&'static str>, String) {
    let has_any_cx = has_embedded_pe || has_raw_markers || has_cxdec_tpm_data;
    if has_scn && has_any_cx {
        let mut ids = vec!["xp3-hnfn-scn"];
        if has_fonts {
            ids.push("sfnt-patch-font");
        }
        let mut action = if has_hnfn {
            String::from(
                "已检出带 hnfn 索引的受保护 XP3（含 .scn）与 CxDec/内嵌 PE 线索。先复制 xp3-hnfn-scn（含 xp3_cx、xp3_hnfn、kirikiri_scn_text、kirikiri_scn_parallel、validation_units 及可复用的 HnfnScnAdapter 运行时），并用 use_engine_reference 固定共享库；",
            )
        } else {
            String::from(
                "已检出受保护 XP3（无 hnfn，含 .scn）与 CxDec/内嵌 PE 线索。先复制 xp3-hnfn-scn（HnfnScnAdapter 支持 require_hnfn=False；无 hnfn 映射时可结合校验规则选用 update_checksum=True），并用 use_engine_reference 固定共享库；",
            )
        };
        if has_cxdec_tpm_data {
            action.push_str(
                "已检出标准 cxdec.tpm `--data--`（PARAMS/TABLE）块，优先直接用 find_embedded_pe + scheme_from_cxdec_tpm_pe 在至少 2 个不同长度的 .scn 上跑 verify_scn_filter（Adler-32 + PSB\\0 + SceneText）；通过即可接入 src/adapter.py，仅当核验不通过或存在定制钩子时再 extract_embedded_pe + inspect_pe_code 排查。",
            );
        } else {
            action.push_str(
                "用 xp3_cx.py extract_embedded_pe 解出内嵌 PE 到 work/ 后经 inspect_pe_code 确认 CxProgram/CxScheme 参数，在至少 2 个不同长度的 .scn 上通过 verify_scn_filter（Adler-32 + PSB\\0 + SceneText）后再接入 src/adapter.py。",
            );
        }
        if has_fonts {
            action.push_str(
                " 封包内含字体文件或字体清单，确认过滤器后可用 inspect_font_members 核对对白字体简体覆盖，缺字时按需接入 sfnt-patch-font（仅译文构建修改，保持原文逐字节一致）。",
            );
        }
        return (ids, action);
    }
    let mut ids = vec!["xp3-cx"];
    if has_hnfn {
        ids.push("xp3-hnfn");
    }
    if has_scn {
        ids.push("kirikiri-scn-text");
    }
    if has_cxdec_tpm_data {
        return (
            ids,
            "已检出受保护 XP3 与标准 cxdec.tpm `--data--`（PARAMS/TABLE）线索。复制推荐组件后优先用 find_embedded_pe + scheme_from_cxdec_tpm_pe 在至少 2 个真实受保护成员上核验明文 Adler-32；未通过时再 extract_embedded_pe + inspect_pe_code 确认变体差异。".into(),
        );
    }
    if has_embedded_pe || has_raw_markers {
        return (
            ids,
            "已检出受保护 XP3 与内嵌 PE 或 Cx 控制块线索。复制推荐组件，解出内嵌 PE 到 work/ 后用 inspect_pe_code 确认过滤器参数，并在至少 2 个真实受保护成员上验证明文 Adler-32。".into(),
        );
    }
    (
        ids,
        "受保护 XP3 的同目录 EXE 未检出明文/反码 Cx 控制块或内嵌 zlib PE。勿重复明文扫描，优先用 inspect_pe_imports 查询 VirtualAlloc/VirtualProtect/LoadLibrary 并沿上层调用者追踪内存 PE 加载器或外置过滤 DLL。".into(),
    )
}

fn hxv4_source_identity(
    archives: &[(String, PathBuf)],
    executables: &[(String, PathBuf)],
    companion_sigs: &[String],
    library_revision: &Value,
) -> Result<String, EngineError> {
    let mut arc_meta = Vec::with_capacity(archives.len());
    for (relative, path) in archives {
        let metadata = path.metadata()?;
        arc_meta.push(json!([relative, path, metadata.len(), metadata.modified()?]));
    }
    let mut exe_meta = Vec::with_capacity(executables.len());
    for (relative, path) in executables {
        let metadata = path.metadata()?;
        exe_meta.push(json!([relative, path, metadata.len(), metadata.modified()?]));
    }
    Ok(hash_text(
        &json!([
            arc_meta,
            exe_meta,
            companion_sigs,
            library_revision,
            crate::adaptation_context::DISCOVERY_REVISION,
            components::component_sources_version("xp3-hxv4-scn", "xp3_hxv4_scn.py")?
        ])
        .to_string(),
    ))
}

fn hxv4_recommendations(evidence: &Value) -> (Vec<&'static str>, String) {
    let key_ok = evidence["keyAuthenticated"] == true;
    let script_archives: Vec<&str> = evidence["scriptArchives"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let scene_dirs: Vec<&str> = evidence["sceneDirectories"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let has_fonts = evidence["hasFonts"] == true;
    let has_sigs = evidence["hasSigCompanions"] == true;
    let exe = evidence["executable"].as_str().unwrap_or("主程序 EXE");

    if key_ok && !script_archives.is_empty() {
        let mut ids = vec!["xp3-hxv4-scn"];
        if has_fonts {
            ids.push("sfnt-patch-font");
        }
        let dirs = if scene_dirs.is_empty() {
            "默认目录".to_owned()
        } else {
            scene_dirs
                .iter()
                .map(|d| if d.is_empty() { "<root>" } else { d })
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut action = format!(
            "已静态认证 Hxv4 索引（EXE：{}）并在 {} 的 [{}] 目录检出真实 PSB SCN 剧本。先调用 use_engine_reference 固定共享参考库并复制 xp3-hxv4-scn，直接基于 Hxv4ScnAdapter 编写 src/adapter.py，暂存已确认的脚本 XP3 与 {} 后运行 test_adapter 推进通用验收（勿再跑 CxDec/PE 内存加载器逆向）。",
            exe,
            script_archives.join(", "),
            dirs,
            exe
        );
        if has_fonts {
            action.push_str(
                " 封包内含字体目录或字体清单，接入脚本后按需核对对白字体简体覆盖并按需接入 sfnt-patch-font（仅译文构建生效）。",
            );
        }
        if has_sigs {
            action.push_str(
                " 游戏目录含外部 .sig 伴随文件（RSA-PSS/SHA-256 无私钥不可静态伪造）；不要卡在静态绕过 .sig 上，先完成通用提取/往返/译文构建验收（可顺带核对 patch.xp3 挂载），将签名校验与实机启动留待实机测试。",
            );
        }
        return (ids, action);
    }
    if key_ok {
        return (
            vec!["xp3-hxv4-scn"],
            format!(
                "已静态认证 Hxv4 索引（EXE：{exe}），但默认 scn/、scenario/ 与根目录未检出 PSB SCN 样本。请结合 knownDirectories 与 engines/kirikiri/hxv4.md 检查其他目录或 KAG/TJS 脚本，无需重复扫描 CxDec。"
            ),
        );
    }
    (
        vec!["xp3-hxv4-scn"],
        "检出 Hxv4 辅助索引，但同目录 EXE 未唯一命中默认静态密钥候选。请参考 engines/kirikiri/hxv4.md 与 kirikiri_hxv4_static 检查启动脚本或密钥来源。".into(),
    )
}

fn compact_hxv4_inspect(evidence: &Value, identity: &str) -> Value {
    let (rec_ids, next_action) = hxv4_recommendations(evidence);
    let mut kept_archives = Vec::new();
    let mut media_count = 0usize;
    for item in evidence["archives"].as_array().into_iter().flatten() {
        if item["hasScn"] == true || item["hasFonts"] == true {
            kept_archives.push(item.clone());
        } else {
            media_count += 1;
        }
    }
    let mut report = json!({
        "format": FORMAT,
        "status": "hxv4-inspect",
        "followup": true,
        "hxv4SourceIdentity": identity,
        "keyAuthenticated": evidence["keyAuthenticated"],
        "executable": evidence["executable"],
        "domain": evidence["domain"],
        "scriptArchives": evidence["scriptArchives"],
        "sceneDirectories": evidence["sceneDirectories"],
        "wrappers": evidence["wrappers"],
        "hasFonts": evidence["hasFonts"],
        "hasSigCompanions": evidence["hasSigCompanions"],
        "sigCount": evidence["sigCount"],
        "archives": kept_archives,
        "mediaArchiveCount": media_count,
        "recommendedComponents": rec_ids,
        "nextAction": next_action,
        "scope": "仅静态认证 Hxv4 索引并对少量候选成员做有界 SCN/字体抽检；全量提取、回写与实机加载仍须经 test_adapter 与实机确认。",
        "runtimeStatus": "not-tested",
    });
    if let Some(unmatched) = evidence["unmatchedArchives"]
        .as_array()
        .filter(|items| !items.is_empty())
    {
        report["unmatchedArchives"] = json!(unmatched);
    }
    report
}

async fn enrich(
    service: &EngineService,
    request: &AdaptationRequest<'_>,
    inventory: &Inventory,
    reports: &mut Vec<Value>,
    saved_followups: &[Value],
    cancellation: &CancellationToken,
) -> Result<(), EngineError> {
    let budget = Budget::new(cancellation, COMPONENT_PROBE_TIMEOUT);
    let token = &budget.token;

    // 1. Enrich hnfn-indexed or non-Hxv4 protected XP3 archives with real UTF-16LE summaries.
    for report in reports.iter_mut() {
        if token.is_cancelled() {
            break;
        }
        if report["format"] != FORMAT
            || report["status"] != "index-inspected"
            || has_hxv4_tag(report)
            || !(has_hnfn_tag(report) || has_protected_entries(report))
        {
            continue;
        }
        let Some(archive) = report["archive"].as_str().map(str::to_owned) else {
            continue;
        };
        let Ok(path) = request.inputs.file(&request.game_directory, &archive) else {
            continue;
        };
        let Ok(identity) = hnfn_source_identity(&path) else {
            continue;
        };
        if report["hnfnSourceIdentity"] == identity && report["hnfnInspection"].is_object() {
            continue;
        }
        let locked = BTreeMap::from([("archive".to_owned(), path.clone())]);
        let _guard = match crate::source::lock_inputs(&locked, token) {
            Ok(guard) => guard,
            Err(EngineError::Cancelled) if cancellation.is_cancelled() => {
                return Err(EngineError::Cancelled);
            }
            Err(_) => continue,
        };
        match components::run_python_component_script(
            service,
            "xp3-hnfn",
            "xp3_hnfn.py",
            &json!({"operation": "inspect", "input": path}),
            token,
        )
        .await
        {
            Ok(evidence) if evidence["success"] == true => {
                if hnfn_source_identity(&path).is_ok_and(|current| current == identity) {
                    report["hnfnInspection"] = compact_hnfn_inspection(&evidence);
                    report["hnfnSourceIdentity"] = json!(identity);
                }
            }
            Err(EngineError::Cancelled) if cancellation.is_cancelled() => {
                return Err(EngineError::Cancelled);
            }
            Err(error @ EngineError::Isolation(_)) => return Err(error),
            _ => {}
        }
    }

    // 2. When any non-Hxv4 XP3 has protected members, scan sibling non-auxiliary EXEs via xp3-cx.
    let mut protected_parents = BTreeSet::new();
    let mut hxv4_parents = BTreeSet::new();
    let mut hxv4_archives = Vec::new();
    let mut has_hnfn = false;
    let mut has_scn = false;
    let mut has_fonts = false;
    for report in reports.iter() {
        if report["format"] != FORMAT || report["status"] != "index-inspected" {
            continue;
        }
        if has_hxv4_tag(report) {
            if let Some(archive) = report["archive"].as_str() {
                let parent = Path::new(archive)
                    .parent()
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_default();
                hxv4_parents.insert(parent);
                if let Ok(resolved) = request.inputs.file(&request.game_directory, archive) {
                    hxv4_archives.push((archive.to_owned(), resolved));
                }
            }
            continue;
        }
        if has_hnfn_tag(report) {
            has_hnfn = true;
        }
        if report["hnfnInspection"]["hasScn"] == true {
            has_scn = true;
        }
        if report["hnfnInspection"]["hasFonts"] == true {
            has_fonts = true;
        }
        if has_protected_entries(report)
            && let Some(archive) = report["archive"].as_str()
        {
            let parent = Path::new(archive)
                .parent()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            protected_parents.insert(parent);
        }
    }

    let mut cx_report = None;
    if !protected_parents.is_empty() {
        let mut candidates = Vec::new();
        for file in &inventory.files {
            if file.length > MAX_CX_SCAN_BYTES
                || extension(&file.path) != "exe"
                || is_auxiliary_program(&file.path)
                || request.inputs.excludes(&file.path)
            {
                continue;
            }
            let parent = Path::new(&file.path)
                .parent()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            let same_dir = protected_parents.contains(&parent);
            if !same_dir && !parent.is_empty() {
                continue;
            }
            if let Ok(resolved) = request.inputs.file(&request.game_directory, &file.path) {
                candidates.push((!same_dir, file.path.clone(), resolved));
            }
        }
        candidates.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
        candidates.truncate(MAX_CX_SCAN_EXECUTABLES);
        let executables: Vec<_> = candidates
            .into_iter()
            .map(|(_, relative, path)| (relative, path))
            .collect();

        if !executables.is_empty()
            && let Ok(identity) =
                cx_scan_source_identity(&executables, has_hnfn, has_scn, has_fonts)
        {
            if let Some(cached) = saved_followups.iter().find(|saved| {
                saved["format"] == FORMAT
                    && saved["status"] == "cx-binary-scan"
                    && saved["cxScanSourceIdentity"] == identity
            }) {
                cx_report = Some(cached.clone());
            } else if !token.is_cancelled() {
                let lock_map: BTreeMap<_, _> = executables.iter().cloned().collect();
                let guard = crate::source::lock_inputs(&lock_map, token);
                match guard {
                    Ok(_guard) => {
                        let mut scanned = Vec::new();
                        let mut any_ok = false;
                        for (relative, path) in &executables {
                            if token.is_cancelled() {
                                break;
                            }
                            match components::run_python_component_script(
                                service,
                                "xp3-cx",
                                "xp3_cx.py",
                                &json!({"operation": "scan_binary", "input": path}),
                                token,
                            )
                            .await
                            {
                                Ok(evidence) if evidence["success"] == true => {
                                    any_ok = true;
                                    scanned.push(compact_cx_scan(relative, &evidence));
                                }
                                Err(EngineError::Cancelled) if cancellation.is_cancelled() => {
                                    return Err(EngineError::Cancelled);
                                }
                                Err(error @ EngineError::Isolation(_)) => return Err(error),
                                _ => {}
                            }
                        }
                        if any_ok
                            && cx_scan_source_identity(&executables, has_hnfn, has_scn, has_fonts)
                                .is_ok_and(|current| current == identity)
                        {
                            let (has_embedded_pe, has_raw_markers, has_cxdec_tpm_data) =
                                has_cx_hits(&scanned);
                            let (rec_ids, next_action) = cx_recommendations(
                                has_hnfn,
                                has_scn,
                                has_fonts,
                                has_embedded_pe,
                                has_raw_markers,
                                has_cxdec_tpm_data,
                            );
                            cx_report = Some(json!({
                                "format": FORMAT,
                                "status": "cx-binary-scan",
                                "followup": true,
                                "cxScanSourceIdentity": identity,
                                "executables": scanned,
                                "recommendedComponents": rec_ids,
                                "nextAction": next_action,
                                "scope": "仅静态扫描同目录 EXE 的 Cx 控制块与内嵌 zlib PE 标志；参数确认与成员解密仍须经真实成员 Adler-32 核验。",
                                "runtimeStatus": "not-tested",
                            }));
                        }
                    }
                    Err(EngineError::Cancelled) if cancellation.is_cancelled() => {
                        return Err(EngineError::Cancelled);
                    }
                    Err(_) => {}
                }
            }
        }
    }

    // 2b. When Hxv4 XP3 archives are present, run bounded static Hxv4 authentication & SCN/font sampling.
    let mut hxv4_report = None;
    if !hxv4_archives.is_empty()
        && let Ok(reference) = service.current_reference()
    {
        let mut exe_candidates = Vec::new();
        for file in &inventory.files {
            if file.length > MAX_HXV4_EXE_BYTES
                || extension(&file.path) != "exe"
                || is_auxiliary_program(&file.path)
                || request.inputs.excludes(&file.path)
            {
                continue;
            }
            let parent = Path::new(&file.path)
                .parent()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            let same_dir = hxv4_parents.contains(&parent);
            if !same_dir && !parent.is_empty() {
                continue;
            }
            if let Ok(resolved) = request.inputs.file(&request.game_directory, &file.path) {
                exe_candidates.push((!same_dir, file.path.clone(), resolved));
            }
        }
        exe_candidates.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
        exe_candidates.truncate(MAX_CX_SCAN_EXECUTABLES);
        let executables: Vec<_> = exe_candidates
            .into_iter()
            .map(|(_, relative, path)| (relative, path))
            .collect();

        let mut companion_sigs: Vec<String> = inventory
            .files
            .iter()
            .filter(|file| extension(&file.path) == "sig")
            .map(|file| file.path.clone())
            .collect();
        companion_sigs.sort();
        companion_sigs.truncate(32);

        if !executables.is_empty()
            && let Ok(identity) = hxv4_source_identity(
                &hxv4_archives,
                &executables,
                &companion_sigs,
                &reference["revision"],
            )
        {
            if let Some(cached) = saved_followups.iter().find(|saved| {
                saved["format"] == FORMAT
                    && saved["status"] == "hxv4-inspect"
                    && saved["hxv4SourceIdentity"] == identity
            }) {
                hxv4_report = Some(cached.clone());
            } else if !token.is_cancelled()
                && let Ok(library) = service.reference_library(&reference)
            {
                let mut lock_map = BTreeMap::new();
                for (rel, path) in &hxv4_archives {
                    lock_map.insert(format!("archive:{rel}"), path.clone());
                }
                for (rel, path) in &executables {
                    lock_map.insert(format!("exe:{rel}"), path.clone());
                }
                match crate::source::lock_inputs(&lock_map, token) {
                    Ok(_guard) => {
                        let payload = json!({
                            "operation": "inspect",
                            "archives": hxv4_archives.iter().map(|(rel, path)| json!({"archive": rel, "path": path})).collect::<Vec<_>>(),
                            "executables": executables.iter().map(|(rel, path)| json!({"executable": rel, "path": path})).collect::<Vec<_>>(),
                            "companionSigs": companion_sigs,
                        });
                        match components::run_python_component_script_with_library(
                            service,
                            "xp3-hxv4-scn",
                            "xp3_hxv4_scn.py",
                            Some(&library),
                            &payload,
                            token,
                        )
                        .await
                        {
                            Ok(evidence) if evidence["success"] == true => {
                                if hxv4_source_identity(
                                    &hxv4_archives,
                                    &executables,
                                    &companion_sigs,
                                    &reference["revision"],
                                )
                                .is_ok_and(|current| current == identity)
                                {
                                    hxv4_report = Some(compact_hxv4_inspect(&evidence, &identity));
                                }
                            }
                            Err(EngineError::Cancelled) if cancellation.is_cancelled() => {
                                return Err(EngineError::Cancelled);
                            }
                            Err(error @ EngineError::Isolation(_)) => return Err(error),
                            _ => {}
                        }
                    }
                    Err(EngineError::Cancelled) if cancellation.is_cancelled() => {
                        return Err(EngineError::Cancelled);
                    }
                    Err(_) => {}
                }
            }
        }
    }

    // 3. Prioritize script/font XP3 indices and followups ahead of media-only volumes.
    let hxv4_script_archives: BTreeSet<String> = hxv4_report
        .as_ref()
        .and_then(|report| report["scriptArchives"].as_array())
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let is_priority_xp3 = |report: &Value| {
        has_scripts_or_fonts(report)
            || report["archive"]
                .as_str()
                .is_some_and(|name| hxv4_script_archives.contains(name))
    };
    if cx_report.is_some()
        || hxv4_report.is_some()
        || reports
            .iter()
            .any(|r| r["format"] == FORMAT && is_priority_xp3(r))
    {
        let mut other = Vec::new();
        let mut script_xp3 = Vec::new();
        let mut rest_xp3 = Vec::new();
        for report in reports.drain(..) {
            if report["format"] != FORMAT {
                other.push(report);
            } else if is_priority_xp3(&report) {
                script_xp3.push(report);
            } else {
                rest_xp3.push(report);
            }
        }
        reports.extend(other);
        reports.extend(script_xp3);
        if let Some(scan) = cx_report {
            reports.push(scan);
        }
        if let Some(hx) = hxv4_report {
            reports.push(hx);
        }
        reports.extend(rest_xp3);
    }

    Ok(())
}
