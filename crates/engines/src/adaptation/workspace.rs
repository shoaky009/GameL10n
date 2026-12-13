//! Workspace paths, release file selection and verification fingerprints.

use super::{AdaptationRequest, ReleaseFile, Session, components, file_error, text, verification};
use crate::{EngineError, discovery::resolve_relative};
use gamel10n_translation::files::{hash_file, hash_text};
use serde::{Serializer, ser::SerializeMap};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

pub(super) fn tool_root(
    request: &AdaptationRequest<'_>,
    workspace: &Path,
    args: &Value,
) -> Result<PathBuf, EngineError> {
    match args
        .get("root")
        .and_then(Value::as_str)
        .unwrap_or("workspace")
    {
        "game" | "installed" => Ok(request.game_directory.clone()),
        "workspace" => Ok(workspace.into()),
        _ => Err(EngineError::Protocol(
            "root 必须是 game、installed 或 workspace。".into(),
        )),
    }
}

pub(super) fn tool_file(
    request: &AdaptationRequest<'_>,
    workspace: &Path,
    args: &Value,
    relative: &str,
) -> Result<PathBuf, EngineError> {
    let root = tool_root(request, workspace, args)?;
    if args["root"] == "game" {
        request.inputs.file(&root, relative)
    } else {
        let local = resolve_relative(&root, relative)?;
        if root == workspace
            && !local.is_file()
            && let Some(relative) = relative.strip_prefix("resources/")
        {
            request.inputs.file(&request.game_directory, relative)
        } else {
            Ok(local)
        }
    }
}

pub(super) fn write_path(root: &Path, relative: &str) -> Result<PathBuf, EngineError> {
    let normalized = relative.replace('\\', "/");
    let relative = normalized.as_str();
    if !relative.starts_with("src/") && !relative.starts_with("work/") {
        return Err(EngineError::Protocol("只能修改 src/ 或 work/。".into()));
    }
    if components::is_release_source(relative) {
        return Err(EngineError::Rejected(
            "预编译组件的随附源码由宿主管理，请通过组件接口接入".into(),
        ));
    }
    if [".cs", ".csproj"]
        .iter()
        .any(|extension| relative.to_ascii_lowercase().ends_with(extension))
    {
        return Err(EngineError::Rejected(
            "新适配器使用 Python，C# 只保留作参考资料。".into(),
        ));
    }
    resolve_relative(root, relative)
}

pub(crate) fn workspace_file(relative: &str) -> String {
    if relative.starts_with("tools/") {
        format!("src/{relative}")
    } else {
        relative.into()
    }
}

pub(super) fn written_selection(
    state: &Session,
    relative: &str,
    args: &Value,
) -> Result<Vec<ReleaseFile>, EngineError> {
    let mut next = state.release_files.clone();
    if args.get("releaseRole").is_some() {
        if !relative.starts_with("src/") {
            return Err(EngineError::Protocol(
                "只有 src/ 中的正式实现或依赖可以登记发布；分析材料保留在 work/。".into(),
            ));
        }
        select_release(
            &mut next,
            ReleaseFile {
                path: if relative.starts_with("src/tools/") {
                    relative.trim_start_matches("src/").into()
                } else {
                    relative.into()
                },
                role: text(args, "releaseRole")?.into(),
                purpose: text(args, "purpose")?.into(),
            },
        )?;
    } else if is_python_source(relative) {
        select_release(
            &mut next,
            ReleaseFile {
                path: relative.into(),
                role: "source".into(),
                purpose: "可复用 Python 适配器源码。".into(),
            },
        )?;
    }
    Ok(next)
}

pub(super) fn register_python(state: &mut Session, relative: &str) -> Result<(), EngineError> {
    register_release(
        state,
        ReleaseFile {
            path: relative.into(),
            role: "source".into(),
            purpose: "可复用 Python 适配器源码。".into(),
        },
    )
}

pub(super) fn register_release(state: &mut Session, file: ReleaseFile) -> Result<(), EngineError> {
    select_release(&mut state.release_files, file)
}

fn is_python_source(path: &str) -> bool {
    path.starts_with("src/") && !path.starts_with("src/tools/") && path.ends_with(".py")
}

pub(super) fn select_release(
    files: &mut Vec<ReleaseFile>,
    file: ReleaseFile,
) -> Result<(), EngineError> {
    resolve_relative(Path::new("."), &file.path)?;
    let valid_path = match file.role.as_str() {
        "source" => is_python_source(&file.path),
        "runtime" | "asset" | "license" => file.path.starts_with("tools/"),
        _ => false,
    };
    if file.purpose.trim().is_empty() || file.purpose.encode_utf16().count() > 240 || !valid_path {
        return Err(EngineError::Protocol("发布路径、用途或角色无效。".into()));
    }
    if let Some(previous) = files
        .iter_mut()
        .find(|previous| previous.path.eq_ignore_ascii_case(&file.path))
    {
        *previous = file;
        return Ok(());
    }
    if files.len() >= 512 {
        return Err(EngineError::Protocol("最多选择 512 个发布输入。".into()));
    }
    files.push(file);
    Ok(())
}

pub(super) fn copy_unmodified(source: &Path, destination: &Path) -> Result<(), EngineError> {
    let content = fs::read(source)?;
    if destination.is_file() {
        if fs::read(destination)? != content {
            return Err(EngineError::Rejected(format!(
                "目标已有不同内容，请先检查现有实现：{}",
                destination.display()
            )));
        }
        return Ok(());
    }
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(destination, content)?;
    Ok(())
}

pub(super) fn preflight_unmodified(path: &Path, content: &[u8]) -> Result<(), EngineError> {
    if path.is_dir() || (path.is_file() && fs::read(path)? != content) {
        return Err(EngineError::Rejected(format!(
            "目标已有不同内容，请先检查现有实现：{}",
            path.display()
        )));
    }
    let mut parent = path.parent();
    while let Some(directory) = parent {
        if directory.is_file() {
            return Err(EngineError::Rejected(format!(
                "目标目录被文件占用：{}",
                directory.display()
            )));
        }
        parent = directory.parent();
    }
    Ok(())
}

pub(super) fn write_unmodified(path: &Path, content: &str) -> Result<(), EngineError> {
    if path.is_file() && fs::read(path)? != content.as_bytes() {
        return Err(EngineError::Rejected(
            "已有不同源码，复制操作未覆盖修改。".into(),
        ));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, content)?;
    Ok(())
}

pub(super) fn validate_family(kind: &str, key: &str, name: &str) -> Result<(), EngineError> {
    if !crate::discovery::valid_family_kind(kind)
        || key.is_empty()
        || key.len() > 80
        || !key
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b".-".contains(&byte))
        || name.trim().is_empty()
    {
        return Err(EngineError::Protocol(
            "引擎家族必须使用 engine/template 和稳定格式键，不能使用游戏名。".into(),
        ));
    }
    Ok(())
}

pub(super) fn workspace_fingerprint(
    workspace: &Path,
    state: &Session,
) -> Result<String, EngineError> {
    let files: BTreeMap<_, _> = state
        .release_files
        .iter()
        .map(|file| {
            Ok((
                file.path.clone(),
                hash_file(&resolve_relative(workspace, &workspace_file(&file.path))?)
                    .map_err(file_error)?,
            ))
        })
        .collect::<Result<_, EngineError>>()?;
    Ok(hash_text(&serde_json::to_string(
        &json!({"hostRevision":2,"files":files,"selection":state.release_files,"patterns":state.resource_patterns,"recognition":state.recognition,"family":state.family}),
    )?))
}

pub(super) fn verification_context(
    request: &AdaptationRequest<'_>,
    state: &Session,
    fixed_encoding_target: Option<&str>,
) -> Result<String, EngineError> {
    let mut hash = Sha256::new();
    let mut serializer = serde_json::Serializer::new(&mut hash);
    let mut context = serializer.serialize_map(None)?;
    context.serialize_entry("verifierRevision", &verification::VERIFIER_REVISION)?;
    context.serialize_entry("objective", &request.objective)?;
    if let Some(language) = fixed_encoding_target {
        context.serialize_entry("fixedEncodingTarget", language)?;
    }
    context.serialize_entry("baseline", request.baseline_units)?;
    if let Some(translations) = &request.inputs.failed_build_translations {
        context.serialize_entry("failedBuildTranslations", translations.as_ref())?;
        context.serialize_entry("failedBuildTargetLanguage", &request.inputs.target_language)?;
    }
    if let Some(check) = state.extra.get("dialogueFontRepair") {
        context.serialize_entry("dialogueFontRepair", check)?;
    }
    context.end()?;
    Ok(format!("{:x}", hash.finalize()))
}
