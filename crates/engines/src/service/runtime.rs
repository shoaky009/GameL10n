//! Host helper execution and resolution of tools and reference libraries.

use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use gamel10n_translation::files::read_json;
use serde_json::{Value, json};

use super::{
    ENGINE_REFERENCE_PIN, ENGINE_TOOLS_DIR, EngineService, HOST_HELPER_FILE, READONLY_INPUTS_FILE,
    ReferenceKind, ResolvedEngineLibrary, ResolvedToolPaths, read_engine_reference_pin,
    validate_reference, verified_file_hash,
};
use crate::{
    CancellationToken, EngineError, ToolProcess,
    discovery::resolve_relative,
    native_tools::RUNTIME_MANIFEST,
    protocol::PROTOCOL_VERSION,
    python::{ISOLATED_FLAG, MAX_PYTHON_TIMEOUT_SECS, PYTHON_BASE_ARGS},
    research::GIT_SHA1_HEX_LEN,
};

const ISOLATION_FILE: &str = "isolation.py";

const WORK_DIR: &str = "work";
const HELPER_TIMEOUT_GRACE_SECS: u64 = 10;

impl EngineService {
    pub(crate) async fn helper(
        &self,
        request: &Value,
        cancellation: &CancellationToken,
    ) -> Result<Value, EngineError> {
        const SOURCE: &str = include_str!("../../python/host.py");
        const READONLY_INPUTS: &str = include_str!("../../python/readonly_inputs.py");
        let isolated = self.isolate_execution
            && matches!(request["operation"].as_str(), Some("run" | "run_tool"));
        let (_fresh_dir, helper_dir, helper) = if isolated {
            // Fresh files inherit grantable ACLs instead of retaining permissions from an old install.
            let directory = tempfile::tempdir()?;
            let helper = directory.path().join(HOST_HELPER_FILE);
            fs::write(&helper, SOURCE)?;
            fs::write(directory.path().join(READONLY_INPUTS_FILE), READONLY_INPUTS)?;
            let dir_path = directory.path().to_path_buf();
            (Some(directory), dir_path, helper)
        } else {
            let (dir_path, helper) = self
                .shared_helper_dir
                .ensure_scripts(SOURCE, READONLY_INPUTS)?;
            (None, dir_path, helper)
        };
        let mut process = ToolProcess::new(self.tools.python())
            .with_arguments(
                PYTHON_BASE_ARGS
                    .into_iter()
                    .map(OsString::from)
                    .chain([helper.into_os_string()]),
            )
            .with_timeout(Duration::from_secs(
                request
                    .get("timeoutSeconds")
                    .and_then(Value::as_u64)
                    .unwrap_or(MAX_PYTHON_TIMEOUT_SECS)
                    .clamp(1, MAX_PYTHON_TIMEOUT_SECS)
                    + HELPER_TIMEOUT_GRACE_SECS,
            ));
        if isolated {
            fs::write(
                helper_dir.join(ISOLATION_FILE),
                include_str!("../../python/isolation.py"),
            )?;
            process = process.with_arguments([OsString::from(ISOLATED_FLAG)]);
            let workspace = PathBuf::from(
                request["workspace"]
                    .as_str()
                    .ok_or_else(|| EngineError::Protocol("缺少执行工作目录。".into()))?,
            );
            let mut read_paths = vec![self.tools.root.clone(), helper_dir];
            let mut input_paths = Vec::new();
            if let Some(paths) = request["resourcePaths"].as_object() {
                input_paths.extend(paths.values().filter_map(Value::as_str).map(PathBuf::from));
            }
            // Only run_engine_python supplies these host-resolved paths. run_tool
            // arguments must not become filesystem grants through extra JSON keys.
            if request["operation"] == "run" {
                if let Some(path) = request["resourceDirectory"]
                    .as_str()
                    .filter(|p| !p.is_empty())
                {
                    input_paths.push(path.into());
                }
                if let Some(path) = request["library"].as_str().filter(|path| !path.is_empty()) {
                    read_paths.push(path.into());
                }
                for key in ["hostCommand", "vnTextPatchCommand"] {
                    if let Some(executable) = request["toolPaths"][key][0].as_str() {
                        let path = Path::new(executable);
                        if path.is_absolute()
                            && path.is_file()
                            && let Some(parent) = path.parent()
                        {
                            read_paths.push(parent.into());
                        }
                    }
                }
            }
            let work = resolve_relative(&workspace, WORK_DIR)?;
            fs::create_dir_all(&work)?;
            read_paths.push(workspace.clone());
            process = process
                .with_current_directory(&workspace)
                .with_isolation(self.tools.isolated_runner(), read_paths, vec![work])
                .with_isolated_inputs(input_paths);
        }
        let result: Value = process.execute(request, cancellation).await?;
        if !result
            .get("success")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return Err(EngineError::Rejected(
                result
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("Python 辅助操作失败。")
                    .into(),
            ));
        }
        Ok(result.get("result").cloned().unwrap_or(Value::Null))
    }

    pub(crate) async fn inspect_native(
        &self,
        request: &Value,
        cancellation: &CancellationToken,
    ) -> Result<Value, EngineError> {
        let mut request = request.clone();
        request["protocolVersion"] = json!(PROTOCOL_VERSION);
        let response: Value = ToolProcess::new(self.tools.vntextpatch())
            .with_arguments([OsString::from("inspect")])
            .execute(&request, cancellation)
            .await?;
        if response["success"].as_bool() != Some(true) {
            return Err(EngineError::Rejected(
                response["error"]
                    .as_str()
                    .unwrap_or("静态分析失败。")
                    .into(),
            ));
        }
        Ok(response["result"].clone())
    }

    pub(crate) fn current_reference(&self) -> Result<Value, EngineError> {
        self.current_reference_for_kind(ReferenceKind::Catalog)
    }

    pub(crate) fn current_reference_for_kind(
        &self,
        kind: ReferenceKind,
    ) -> Result<Value, EngineError> {
        let name = kind.manifest_name();
        let current = self.tools.root.join(ENGINE_TOOLS_DIR).join(name);
        if !current.is_file() {
            return Err(EngineError::Rejected(format!(
                "缺少当前共享引擎工具库 {name}，请通过设置恢复工具文件。"
            )));
        }
        let reference: Value =
            read_json(&current).map_err(|error| EngineError::Protocol(error.to_string()))?;
        validate_reference(&reference)?;
        if ReferenceKind::of(&reference)? != kind {
            return Err(EngineError::Protocol("当前引擎工具库类型无效。".into()));
        }
        Ok(reference)
    }

    pub(crate) fn reference_library(&self, reference: &Value) -> Result<PathBuf, EngineError> {
        self.resolve_reference_library(reference, false)
    }

    pub(crate) fn resolve_catalog(&self, pin: Value) -> Result<ResolvedEngineLibrary, EngineError> {
        if !ReferenceKind::of(&pin)?.is_catalog() {
            return Err(EngineError::Protocol("引擎依赖不是共享参考目录。".into()));
        }
        let path = self.reference_library(&pin)?;
        Ok(ResolvedEngineLibrary { pin, path })
    }

    pub(crate) async fn reference_library_checked(
        &self,
        reference: &Value,
        force_rehash: bool,
    ) -> Result<PathBuf, EngineError> {
        if !force_rehash {
            return self.reference_library(reference);
        }
        let service = self.clone();
        let reference = reference.clone();
        tokio::task::spawn_blocking(move || service.resolve_reference_library(&reference, true))
            .await
            .map_err(|error| EngineError::Protocol(error.to_string()))?
    }

    fn resolve_reference_library(
        &self,
        reference: &Value,
        force_rehash: bool,
    ) -> Result<PathBuf, EngineError> {
        let revision = reference
            .get("revision")
            .and_then(Value::as_str)
            .ok_or_else(|| EngineError::Protocol("引擎依赖缺少 revision。".into()))?;
        if revision.len() != GIT_SHA1_HEX_LEN
            || !revision.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(EngineError::Protocol("引擎依赖版本无效。".into()));
        }
        let relative = format!("references/{revision}/library.zip");
        let expected = reference
            .get("librarySha256")
            .and_then(Value::as_str)
            .ok_or_else(|| EngineError::Protocol("引擎依赖缺少文件哈希。".into()))?;
        let root = self.tools.root.join(ENGINE_TOOLS_DIR);
        let path = resolve_relative(&root, &relative)?;
        if !path.is_file() {
            return Err(EngineError::Rejected(format!(
                "缺少当前引擎库 {revision}，请通过设置恢复工具文件。"
            )));
        }
        if verified_file_hash(&path, force_rehash)? != expected {
            return Err(EngineError::Rejected(
                "共享引擎工具库内容已变化，请恢复当前工具文件。".into(),
            ));
        }
        Ok(path)
    }

    pub(crate) async fn tool_paths(
        &self,
        package: Option<&Path>,
        cancellation: &CancellationToken,
    ) -> Result<ResolvedToolPaths, EngineError> {
        self.tool_paths_checked(package, false, cancellation).await
    }

    pub(super) fn host_tool_paths(&self) -> Value {
        let paths = json!({"python": self.tools.python()});
        #[cfg(unix)]
        {
            let mut paths = paths;
            let glyphs = self.tools.root.join("glyphs");
            paths["glyphRasterizer"] = json!(glyphs.join("gamel10n-glyph-rasterizer"));
            paths["glyphFont"] = json!(glyphs.join("NotoSerifSC-VF.ttf"));
            if let Some(font) = std::env::var_os("GAMEL10N_SIMSUN_FONT") {
                paths["simsunFont"] = json!(PathBuf::from(font));
            }
            paths
        }
        #[cfg(not(unix))]
        paths
    }

    pub(super) async fn tool_paths_checked(
        &self,
        package: Option<&Path>,
        force_rehash: bool,
        cancellation: &CancellationToken,
    ) -> Result<ResolvedToolPaths, EngineError> {
        let mut paths = self.host_tool_paths();
        let mut bound_library = None;
        let mut native = Some(self.tools.vntextpatch());
        if let Some(package) = package {
            let native_pin = package.join(crate::native_tools::PIN_PATH);
            let has_native_pin = native_pin.is_file();
            if has_native_pin {
                let pin: Value = read_json(&native_pin)
                    .map_err(|error| EngineError::Protocol(error.to_string()))?;
                native = Some(self.resolve_native_tools(&pin)?);
            }
            if let Some(pin) = read_engine_reference_pin(&package.join(ENGINE_REFERENCE_PIN))? {
                if pin["nativePinRequired"] == true && !has_native_pin {
                    native = None;
                }
                let runtime: Value =
                    read_json(&self.tools.root.join("python").join(RUNTIME_MANIFEST))
                        .map_err(|error| EngineError::Protocol(error.to_string()))?;
                if !crate::python::pinned_runtime_matches(&pin, &runtime) {
                    return Err(EngineError::Rejected(
                        "适配器固定的 Python 版本与当前工具不一致，请恢复原版本。".into(),
                    ));
                }
                if let Some(files) = runtime.get("files").and_then(Value::as_object) {
                    let python_root = self.tools.root.join("python");
                    let checks: Vec<(String, String)> = files
                        .iter()
                        .map(|(relative, expected)| {
                            (relative.clone(), expected.as_str().unwrap_or("").to_owned())
                        })
                        .collect();
                    tokio::task::spawn_blocking(move || {
                        for (relative, expected) in checks {
                            let path = resolve_relative(&python_root, &relative)?;
                            if verified_file_hash(&path, force_rehash)? != expected {
                                return Err(EngineError::Rejected(format!(
                                    "共享 Python 文件已变化：{relative}"
                                )));
                            }
                        }
                        Ok::<_, EngineError>(())
                    })
                    .await
                    .map_err(|error| EngineError::Protocol(error.to_string()))??;
                }
                let library = self
                    .resolve_current_reference(
                        ReferenceKind::of(&pin["reference"])?,
                        force_rehash,
                        cancellation,
                    )
                    .await?;
                paths["engineLibrary"] = json!(library.path);
                bound_library = Some(library);
            }
        }
        if let Some(executable) = native {
            paths["vnTextPatch"] = json!(executable);
            paths["vnTextPatchCommand"] = json!([executable]);
            paths["hostCommand"] = json!([executable]);
        }
        Ok(ResolvedToolPaths {
            paths,
            library: bound_library,
        })
    }
}
