//! Release selection, assembly and reuse of the package under verification.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    time::Instant,
};

use gamel10n_translation::files::{hash_file, hash_text, write_json};
use serde_json::{Value, json};

use super::{MILESTONE_COMPILED, TestPackage, TestScope, VERIFIER_REVISION, progress};
use crate::{
    AdapterHandle, CancellationToken, EngineError, EngineService, PackageManifest,
    adaptation::{
        ReleaseFile, Session, components, file_error, select_release, workspace_file,
        workspace_fingerprint,
    },
    discovery::resolve_relative,
};

fn verified_public_dependency(
    service: &EngineService,
    state: &Session,
    path: &str,
    digest: &str,
) -> Result<bool, EngineError> {
    if !path.starts_with("tools/") {
        return Ok(false);
    }
    let relative = workspace_file(path);
    if components::matches_shipped_dependency(service, &relative, digest)? {
        return Ok(true);
    }
    let Some(source) = state
        .extra
        .get("toolSources")
        .and_then(|sources| sources.get(&relative))
    else {
        return Ok(false);
    };
    if source["sha256"] != digest {
        return Ok(false);
    }
    let Some(url) = source["url"].as_str() else {
        return Ok(false);
    };
    service.has_verified_public_download(url, digest)
}

pub(super) fn validate_release_selection(
    selection: &[ReleaseFile],
) -> Result<Vec<ReleaseFile>, EngineError> {
    if selection.is_empty() || selection.len() > 512 {
        return Err(EngineError::Rejected("发布清单需包含 1 到 512 项。".into()));
    }
    let mut selected = Vec::with_capacity(selection.len());
    let mut paths = BTreeSet::new();
    for file in selection {
        if file.path.encode_utf16().count() > 512
            || file.path.contains('\\')
            || file
                .path
                .split('/')
                .any(|part| matches!(part, "" | "." | ".."))
            || !paths.insert(file.path.to_lowercase())
        {
            return Err(EngineError::Rejected(format!(
                "发布文件需要不重复的规范相对路径：{}",
                file.path
            )));
        }
        select_release(&mut selected, file.clone())?;
    }
    if !selected
        .iter()
        .any(|file| file.path == "src/adapter.py" && file.role == "source")
    {
        return Err(EngineError::Rejected(
            "发布选择必须包含 src/adapter.py。".into(),
        ));
    }
    selected.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(selected)
}

pub(in crate::adaptation) fn build_directory(workspace: &Path, implementation: &str) -> PathBuf {
    workspace.join("builds").join(&implementation[..20])
}

pub(super) async fn prepare_test_package(
    service: &EngineService,
    workspace: &Path,
    state: &mut Session,
    scope: &TestScope,
    cancellation: &CancellationToken,
) -> Result<TestPackage, EngineError> {
    let preparation_started = Instant::now();
    service.bind_reference(workspace, state, None, false, cancellation)?;
    state.release_files = validate_release_selection(&state.release_files)?;
    if state
        .extra
        .get("resourceHashes")
        .and_then(Value::as_object)
        .is_none_or(|files| files.is_empty())
    {
        return Err(EngineError::Rejected(
            "请先 stage_resources 选择用于验证的真实资源。".into(),
        ));
    }
    let implementation = workspace_fingerprint(workspace, state)?;
    let cache_key = scope.cache_key();
    let cached = state.extra.get(cache_key).cloned().filter(|cache| {
        cache["revision"] == VERIFIER_REVISION && cache["implementation"] == implementation
    });
    let directory = build_directory(workspace, &implementation);
    let package = directory.join("package");
    let prepared = cached_test_package(service, &package, cached.as_ref(), cancellation).await?;
    let package_was_valid = prepared.is_some();
    let id = &scope.id;
    let version = &implementation[..16];
    let (parsed, handle) = if let Some(prepared) = prepared {
        prepared
    } else {
        if package.try_exists()? {
            fs::remove_dir_all(&package)?;
        }
        fs::create_dir_all(&package)?;
        let approved: BTreeMap<String, String> = serde_json::from_value(
            state
                .extra
                .get("resourceHashes")
                .cloned()
                .unwrap_or_else(|| json!({})),
        )?;
        let mut package_files = BTreeMap::new();
        let mut python_files = vec![];
        for file in &state.release_files {
            let source = resolve_relative(workspace, &workspace_file(&file.path))?;
            let digest = hash_file(&source).map_err(file_error)?;
            if approved.values().any(|hash| hash == &digest)
                && !verified_public_dependency(service, state, &file.path, &digest)?
            {
                return Err(EngineError::Rejected(format!(
                    "发布选择包含游戏原始资源：{}。若为公共依赖，请用 download_tool 获取可核实的公开来源；不要通过重命名或打包绕过检查。",
                    file.path
                )));
            }
            let target = resolve_relative(&package, &file.path)?;
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(source, &target)?;
            if file.path.ends_with(".py") {
                python_files.push(target);
            }
            package_files.insert(file.path.clone(), digest);
        }
        if let Err(error) = service
            .helper(
                &json!({"operation":"syntax","files":python_files}),
                cancellation,
            )
            .await
        {
            if matches!(&error, EngineError::Rejected(_))
                && implementation == workspace_fingerprint(workspace, state)?
            {
                state.extra.insert(cache_key.into(),json!({"implementation":implementation,"revision":VERIFIER_REVISION,"compilationError":error.to_string()}));
            }
            return Err(error);
        }
        let sources = package_files
            .iter()
            .filter(|(path, _)| path.starts_with("src/"))
            .collect::<BTreeMap<_, _>>();
        let source_sha256 = hash_text(&serde_json::to_string(&sources)?);
        let assembly_sha256 = package_files
            .get(crate::discovery::ADAPTER_ENTRY_PATH)
            .ok_or_else(|| EngineError::Protocol("缺少适配器入口。".into()))?;
        let manifest = json!({
            "id": id,
            "version": version,
            "manifestVersion": crate::discovery::PYTHON_MANIFEST_VERSION,
            "protocolVersion": crate::protocol::PROTOCOL_VERSION,
            "discoveryIndexVersion": crate::discovery::DISCOVERY_INDEX_VERSION,
            "family": state.family,
            "resourceFiles": [],
            "resourcePatterns": state.resource_patterns,
            "recognition": state.recognition,
            "sourceSha256": source_sha256,
            "assemblySha256": assembly_sha256,
            "packageFiles": package_files,
            "releaseFiles": state.release_files
        });
        write_json(
            &package.join(crate::discovery::PACKAGE_MANIFEST_FILE),
            &manifest,
        )
        .map_err(file_error)?;
        let parsed = PackageManifest::load(&package)?;
        let handle = parsed.handle(&package)?;
        (parsed, handle)
    };
    progress(state, MILESTONE_COMPILED);
    let compile_ms = preparation_started.elapsed().as_millis();
    Ok(TestPackage {
        implementation,
        directory,
        manifest_hash: hash_file(&package.join(crate::discovery::PACKAGE_MANIFEST_FILE))
            .map_err(file_error)?,
        parsed,
        handle,
        cached,
        reused_package: package_was_valid,
        compile_ms,
    })
}

async fn cached_test_package(
    service: &EngineService,
    path: &Path,
    cached: Option<&Value>,
    cancellation: &CancellationToken,
) -> Result<Option<(PackageManifest, AdapterHandle)>, EngineError> {
    let Some(cache) = cached else {
        return Ok(None);
    };
    if let Some(error) = cache["compilationError"].as_str() {
        return Err(EngineError::Rejected(error.into()));
    }
    let Ok((manifest, handle)) = checked_package(path, &cache["package"]) else {
        return Ok(None);
    };
    if service.tool_paths(Some(path), cancellation).await.is_err() {
        return Ok(None);
    }
    Ok(Some((manifest, handle)))
}

pub(in crate::adaptation) fn checked_package(
    path: &Path,
    receipt: &Value,
) -> Result<(PackageManifest, AdapterHandle), EngineError> {
    let hash = hash_file(&path.join("package.json")).map_err(file_error)?;
    let manifest = PackageManifest::load(path)?;
    if receipt["manifestSha256"] != hash || receipt["manifest"] != serde_json::to_value(&manifest)?
    {
        return Err(EngineError::Rejected(
            "验收包清单已变化，请重新完整验收。".into(),
        ));
    }
    let handle = manifest.handle(path)?;
    Ok((manifest, handle))
}
