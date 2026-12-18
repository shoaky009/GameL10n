//! Adapter execution and validation of request paths and returned units.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use gamel10n_translation::TranslationUnit;
use serde_json::{Value, json};

use super::{
    EngineService, builtins, directory_hashes, hashes, selected_hashes, verification_policy,
};
use crate::{
    AdapterHandle, CancellationToken, EngineError, PackageManifest,
    discovery::{Inventory, PACKAGE_MANIFEST_FILE, resolve_relative},
    protocol::{
        AdapterRequest, AdapterResponse, BuildMode, OP_EXTRACT, OP_PROBE, OP_VALIDATE,
        STAGE_EXTRACTION,
    },
    python::{
        PythonAdapter,
        readback::{ExpectedExtraction, Extracted, ReadResponse},
    },
    vntextpatch::VnTextPatch,
};

fn canonical_output(path: &Path) -> Result<PathBuf, EngineError> {
    let path = std::path::absolute(path)?;
    for ancestor in path.ancestors() {
        match ancestor.canonicalize() {
            Ok(root) => {
                let remaining = path.strip_prefix(ancestor).expect("ancestor of output");
                if remaining
                    .components()
                    .any(|c| !matches!(c, std::path::Component::Normal(_)))
                {
                    return Err(EngineError::Protocol("输出路径包含目录穿越。".into()));
                }
                return Ok(root.join(remaining));
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    && ancestor.symlink_metadata().is_err() =>
            {
                continue;
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(EngineError::Protocol("无法解析输出路径。".into()))
}

impl EngineService {
    pub async fn execute(
        &self,
        adapter: &AdapterHandle,
        request: &AdapterRequest,
        cancellation: &CancellationToken,
    ) -> Result<AdapterResponse, EngineError> {
        self.execute_with_hashes(adapter, request, None, None, cancellation)
            .await
    }

    /// Supplies previously checked source and patch hashes to the adapter's integrity checks.
    /// A passing validation rechecks the entire supplied source baseline.
    /// Callers must keep the checked inputs stable until execution starts.
    pub async fn execute_with_hashes(
        &self,
        adapter: &AdapterHandle,
        request: &AdapterRequest,
        expected_source_hashes: Option<&BTreeMap<String, String>>,
        expected_patch_hashes: Option<&BTreeMap<String, String>>,
        cancellation: &CancellationToken,
    ) -> Result<AdapterResponse, EngineError> {
        self.execute_checked(
            adapter,
            request,
            expected_source_hashes,
            expected_patch_hashes,
            None,
            cancellation,
        )
        .await
        .map(ReadResponse::into_response)
    }

    pub(super) async fn execute_checked(
        &self,
        adapter: &AdapterHandle,
        request: &AdapterRequest,
        expected_source_hashes: Option<&BTreeMap<String, String>>,
        expected_patch_hashes: Option<&BTreeMap<String, String>>,
        expected_extraction: Option<ExpectedExtraction>,
        cancellation: &CancellationToken,
    ) -> Result<ReadResponse, EngineError> {
        let mut request = request.clone();
        if let Some(output) = &request.output_directory {
            let source = request.source_directory.canonicalize()?;
            let output = canonical_output(output)?;
            if output == source || output.starts_with(&source) || source.starts_with(&output) {
                return Err(EngineError::Protocol(
                    "适配器输出目录必须与源目录分离。".into(),
                ));
            }
        }
        if let Some(files) = &request.resource_files {
            for relative in files {
                resolve_relative(&request.source_directory, relative)?;
            }
        }
        if let Some(output) = request
            .output_directory
            .as_ref()
            .filter(|_| request.operation == OP_EXTRACT)
        {
            if request.extra.get("buildMode").and_then(Value::as_str) != Some("overlay")
                || !matches!(adapter, AdapterHandle::Python { .. })
            {
                return Err(EngineError::Protocol(
                    "结合补丁提取文本需要 Python 适配器显式支持 overlay 模式。".into(),
                ));
            }
            let files: Vec<String> = serde_json::from_value(
                request
                    .extra
                    .get("outputFiles")
                    .cloned()
                    .unwrap_or(Value::Null),
            )?;
            for relative in files {
                if !resolve_relative(output, &relative)?.is_file() {
                    return Err(EngineError::Protocol(format!(
                        "覆盖包声明的文件不存在：{relative}"
                    )));
                }
            }
        }
        let source_hashes =
            if builtins::checks_resource_scope(adapter) && request.operation != OP_PROBE {
                match request.resource_files.as_ref() {
                    Some(files) => Some(match expected_source_hashes {
                        Some(expected) => selected_hashes(expected, files)?,
                        None => {
                            let source_dir = request.source_directory.clone();
                            let files = files.clone();
                            tokio::task::spawn_blocking(move || hashes(&source_dir, &files))
                                .await
                                .map_err(|error| EngineError::Protocol(error.to_string()))??
                        }
                    }),
                    None => None,
                }
            } else {
                None
            };
        let patch_hashes = if matches!(request.operation.as_str(), OP_VALIDATE | OP_EXTRACT) {
            match request.output_directory.as_ref() {
                Some(output) => Some(match expected_patch_hashes {
                    Some(expected) => expected.clone(),
                    None => {
                        let output = output.clone();
                        tokio::task::spawn_blocking(move || directory_hashes(&output))
                            .await
                            .map_err(|error| EngineError::Protocol(error.to_string()))??
                    }
                }),
                None => None,
            }
        } else {
            None
        };
        // Only the paired validator may reuse build-time proofs. Source hashes are already
        // available for resource integrity, including for replace-mode builds.
        let readback_scope =
            |output_directory: &Option<PathBuf>| json!([adapter, source_hashes, output_directory]);
        if let Some(mut bound) = request.extra.remove("memberReadback")
            && request.operation == OP_VALIDATE
            && source_hashes.is_some()
            && bound.get("scope") == Some(&readback_scope(&request.output_directory))
            && let Some(record) = bound.get_mut("record")
        {
            request.extra.insert("memberReadback".into(), record.take());
        }
        let response = match adapter {
            AdapterHandle::Native { format } => {
                request.format = Some(format.clone());
                VnTextPatch::new(&self.tools)
                    .execute(&request, cancellation)
                    .await
                    .map(ReadResponse::from)
            }
            AdapterHandle::Python {
                entry,
                package_directory,
                ..
            } => {
                if let Some(package) = package_directory {
                    if package.join(PACKAGE_MANIFEST_FILE).is_file() {
                        PackageManifest::load(package)?.handle(package)?;
                    }
                    request
                        .extra
                        .insert("adapterDirectory".into(), json!(package));
                }
                request.extra.insert(
                    "toolPaths".into(),
                    self.tool_paths(package_directory.as_deref(), cancellation)
                        .await?
                        .paths,
                );
                PythonAdapter::new(&self.tools, entry)?
                    .with_execution_isolation(self.isolate_execution)
                    .execute_with_assets(self, &request, expected_extraction, cancellation)
                    .await
            }
            bundled => {
                let registration = bundled
                    .bundled_registration()
                    .ok_or_else(|| EngineError::Protocol("未登记的内置适配器。".into()))?;
                registration
                    .execute(self, &mut request, cancellation)
                    .await
                    .map(ReadResponse::from)
            }
        };
        if response
            .as_ref()
            .is_err_and(|error| !matches!(error, EngineError::Incompatible { .. }))
        {
            return response;
        }
        let validated_sources = expected_source_hashes.filter(|_| {
            request.operation == OP_VALIDATE
                && response.as_ref().is_ok_and(|response| {
                    response
                        .header
                        .validation
                        .as_ref()
                        .is_some_and(|validation| validation.passed && validation.issues.is_empty())
                })
        });
        if let Some(expected) = validated_sources.or(source_hashes.as_ref()) {
            let source_dir = request.source_directory.clone();
            let files: Vec<_> = expected.keys().cloned().collect();
            let actual = tokio::task::spawn_blocking(move || hashes(&source_dir, &files))
                .await
                .map_err(|error| EngineError::Protocol(error.to_string()))??;
            if actual != *expected {
                return Err(EngineError::Rejected(
                    "适配器修改了只读源资源；操作未被接受。".into(),
                ));
            }
        }
        if let (Some(expected), Some(output)) = (patch_hashes, &request.output_directory) {
            let output = output.clone();
            let actual = tokio::task::spawn_blocking(move || directory_hashes(&output))
                .await
                .map_err(|error| EngineError::Protocol(error.to_string()))??;
            if actual != expected {
                return Err(EngineError::Rejected(
                    "适配器在读取或校验期间修改了补丁输出。".into(),
                ));
            }
        }
        let mut result = response?;
        let response = &mut result.header;
        if let Some(build) = response.build.as_mut()
            && let Some(record) = build.member_readback.take()
            && source_hashes.is_some()
        {
            build.member_readback =
                Some(json!({"scope": readback_scope(&request.output_directory), "record": record}));
        }
        // A script may report its implementation version; project pins use the immutable package version.
        if let (
            AdapterHandle::Python {
                package_directory: Some(package),
                id,
                version,
                ..
            },
            Some(probe),
        ) = (adapter, response.probe.as_mut())
            && package.join(PACKAGE_MANIFEST_FILE).is_file()
        {
            probe.adapter_id.clone_from(id);
            probe.adapter_version.clone_from(version);
        }
        if let Some(probe) = &response.probe {
            if let Some(launch) = &probe.launch {
                launch.validate_relative()?;
            }
            if probe.required_files.is_empty() {
                return Err(EngineError::Protocol("适配器没有选择必需资源。".into()));
            }
            for relative in &probe.required_files {
                resolve_relative(&request.source_directory, relative)?;
                if request.resource_files.as_ref().is_some_and(|files| {
                    !files.iter().any(|file| file.eq_ignore_ascii_case(relative))
                }) {
                    return Err(EngineError::Protocol(format!(
                        "适配器选择了候选以外的资源：{relative}"
                    )));
                }
            }
            let normalized: BTreeSet<_> = probe
                .required_files
                .iter()
                .map(|path| path.replace('\\', "/").to_lowercase())
                .collect();
            if normalized.len() != probe.required_files.len() {
                return Err(EngineError::Protocol("适配器返回重复的必需资源。".into()));
            }
            if let Some(executable) = &probe.original_executable {
                resolve_relative(&request.source_directory, executable)?;
                if !normalized.contains(&executable.replace('\\', "/").to_lowercase()) {
                    return Err(EngineError::Protocol(
                        "原启动程序必须包含在 requiredFiles 中。".into(),
                    ));
                }
            }
        }
        if let Some(extraction) = &mut result.extraction {
            // An exact readback has the same identity fields. The decoder also
            // checked nonblank translated text and its declared protected tokens.
            let units = match extraction {
                Extracted::Full(result) => &result.units,
                Extracted::Matched(expected) => &expected.original.units,
            };
            validate_raw_units(units, &request.source_directory)?;
            if builtins::checks_resource_scope(adapter) {
                let allowed: BTreeSet<_> = if let Some(resources) = &request.resource_files {
                    resources
                        .iter()
                        .map(|path| path.replace('\\', "/").to_lowercase())
                        .collect()
                } else {
                    Inventory::scan(&request.source_directory)?
                        .files
                        .into_iter()
                        .map(|file| file.path.to_lowercase())
                        .collect()
                };
                for unit in units {
                    if unit.id.encode_utf16().count() > 512 {
                        return Err(EngineError::Incompatible {
                            stage: STAGE_EXTRACTION,
                            message: "提取的文本 ID 超过 512 字符。".into(),
                        });
                    }
                    if !allowed.contains(&unit.resource_path.replace('\\', "/").to_lowercase()) {
                        return Err(EngineError::Incompatible {
                            stage: STAGE_EXTRACTION,
                            message: format!("提取的文字不属于所选资源：{}", unit.resource_path),
                        });
                    }
                }
                if !units.iter().any(|unit| !unit.source_text.trim().is_empty()) {
                    return Err(EngineError::Incompatible {
                        stage: STAGE_EXTRACTION,
                        message: "适配器返回的提取记录为空或全部为纯空白，没有可翻译内容。".into(),
                    });
                }
                if let Extracted::Full(result) = extraction {
                    result
                        .units
                        .retain(|unit| !unit.source_text.trim().is_empty());
                }
            }
        }
        if let Some(validation) = &response.validation
            && validation.passed
            && !validation.issues.is_empty()
        {
            return Err(EngineError::Protocol(
                "适配器同时报告校验通过和阻塞问题。".into(),
            ));
        }
        if let Some(build) = &response.build {
            if build.mode == BuildMode::Overlay && !matches!(adapter, AdapterHandle::Python { .. })
            {
                return Err(EngineError::Protocol(
                    "覆盖包模式需要 Python 适配器。".into(),
                ));
            }
            let output = request
                .output_directory
                .as_ref()
                .ok_or_else(|| EngineError::Protocol("构建缺少输出目录。".into()))?;
            let declared: BTreeSet<_> =
                build.files.iter().map(|path| path.to_lowercase()).collect();
            if declared.len() != build.files.len() {
                return Err(EngineError::Protocol("补丁包含重复文件路径。".into()));
            }
            for relative in &build.files {
                if build.mode == BuildMode::Overlay
                    && resolve_relative(&request.source_directory, relative)?.exists()
                {
                    return Err(EngineError::Protocol(format!(
                        "覆盖包不能替换原资源，请使用新增路径或 replace 模式：{relative}"
                    )));
                }
                if !resolve_relative(output, relative)?.is_file() {
                    return Err(EngineError::Protocol(format!(
                        "适配器声明的输出不存在：{relative}"
                    )));
                }
            }
            let launch = build.launch_target()?;
            if let Some(launch) = &launch
                && launch.location == crate::protocol::LaunchLocation::Patch
                && !declared.contains(&launch.configuration.executable.to_lowercase())
            {
                return Err(EngineError::Protocol(
                    "补丁启动程序必须包含在声明输出中。".into(),
                ));
            }
            let inventory = Inventory::scan(output)?;
            if !inventory.complete || crate::discovery::is_link(&output.symlink_metadata()?) {
                return Err(EngineError::Protocol("无法完整核对补丁输出目录。".into()));
            }
            for file in inventory.files {
                if !declared.contains(&file.path.to_lowercase()) {
                    return Err(EngineError::Protocol(format!(
                        "补丁包含未声明输出：{}",
                        file.path
                    )));
                }
                let extension = Path::new(&file.path)
                    .extension()
                    .and_then(|value| value.to_str())
                    .unwrap_or("")
                    .to_lowercase();
                let executable = ["exe", "bat", "cmd", "ps1"].contains(&extension.as_str());
                #[cfg(unix)]
                let executable =
                    executable || crate::discovery::is_host_program(&output.join(&file.path));
                if executable
                    && launch.is_none()
                    && !resolve_relative(&request.source_directory, &file.path)?.is_file()
                {
                    return Err(EngineError::Protocol(
                        "新增可执行补丁输出必须声明明确的启动入口。".into(),
                    ));
                }
                if extension == "exe" {
                    let path = resolve_relative(output, &file.path)?;
                    let original = resolve_relative(&request.source_directory, &file.path)?
                        .is_file()
                        .then(|| request.source_directory.join(&file.path));
                    let original =
                        (verification_policy::for_adapter(adapter).original_executable)(&file.path)
                            .map(|path| request.source_directory.join(path))
                            .or(original);
                    let checked=self.inspect_native(&json!({"operation":"executable_check","path":path,"original":original}),cancellation).await?;
                    if checked["passed"].as_bool() != Some(true) {
                        return Err(EngineError::Rejected(format!(
                            "补丁 EXE 静态加载检查未通过：{}",
                            checked["issues"]
                        )));
                    }
                }
            }
        }
        Ok(result)
    }

    /// Execute a developer request against an unpublished script using its supplied tool paths.
    pub async fn execute_script_tool(
        &self,
        entry: &Path,
        request: &AdapterRequest,
        cancellation: &CancellationToken,
    ) -> Result<AdapterResponse, EngineError> {
        PythonAdapter::new(&self.tools, entry)?
            .with_execution_isolation(self.isolate_execution)
            .execute(request, cancellation)
            .await
    }

    /// Execute a developer request addressed to the native script worker.
    pub async fn execute_native_tool(
        &self,
        request: &AdapterRequest,
        cancellation: &CancellationToken,
    ) -> Result<AdapterResponse, EngineError> {
        VnTextPatch::new(&self.tools)
            .execute(request, cancellation)
            .await
    }
}

fn validate_raw_units(units: &[TranslationUnit], source: &Path) -> Result<(), EngineError> {
    let mut seen = std::collections::HashSet::with_capacity(units.len());
    let mut checked_paths = std::collections::HashSet::new();
    for unit in units {
        if unit.id.trim().is_empty() || !seen.insert(unit.id.as_str()) {
            return Err(EngineError::Incompatible {
                stage: "extraction",
                message: "提取包含空 ID 或重复 ID。".into(),
            });
        }
        if checked_paths.insert(unit.resource_path.as_str()) {
            resolve_relative(source, &unit.resource_path)?;
        }
        if let Some(tokens) = &unit.protected_tokens
            && (tokens.len() > 64
                || tokens.iter().any(|token| {
                    token.is_empty()
                        || token.encode_utf16().count() > 256
                        || !unit.source_text.contains(token)
                }))
        {
            return Err(EngineError::Incompatible {
                stage: "extraction",
                message: "提取的运行时占位符声明无效。".into(),
            });
        }
    }
    Ok(())
}
