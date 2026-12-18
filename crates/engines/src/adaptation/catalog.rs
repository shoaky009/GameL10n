//! Resolves reusable adapters, knowledge sources and their pinned runtime references.

use super::{
    AdaptationRequest, ReleaseFile, Session, boolean, capability, components,
    copy::{PreparedCopy, preflight_unmodified},
    editor, file_error, flow, published_reuse, resources, save_session, text,
    workspace::{
        register_python, register_release, select_release, workspace_file, write_unmodified,
    },
};
use crate::{
    CancellationToken, EngineError, EngineProgress, EngineService, PackageManifest,
    ProgressCallback,
    discovery::{ADAPTER_SRC_DIR, PYTHON_MANIFEST_VERSION, resolve_relative},
    native_tools,
    service::{ENGINE_REFERENCE_PIN, ReferenceKind, read_engine_reference_pin},
};
use gamel10n_translation::files::{hash_file, hash_text, read_json, write_json};
use serde_json::{Value, json};
use std::{collections::BTreeSet, fs, path::Path};

fn same_reference(previous: &Value, current: &Value) -> bool {
    previous["revision"] == current["revision"]
        && previous["librarySha256"] == current["librarySha256"]
}

impl EngineService {
    pub(super) async fn refresh_workspace_reference(
        &self,
        workspace: &Path,
        session_path: &Path,
        state: &mut Session,
    ) -> Result<bool, EngineError> {
        let path = resolve_relative(workspace, &workspace_file(ENGINE_REFERENCE_PIN))?;
        let mut pin = read_engine_reference_pin(&path)?;
        let updated_runtime = if let Some(pin) = &pin {
            let previous = &pin["reference"];
            let current = self.current_reference_for_kind(ReferenceKind::of(previous)?)?;
            if !same_reference(previous, &current) {
                self.reference_library_checked(&current, true).await?;
                Some(current)
            } else {
                None
            }
        } else {
            None
        };
        let updated_catalog = if let Some(previous) = state.extra.get("engineReference")
            && ReferenceKind::of(previous)?.is_catalog()
        {
            let current = self.current_reference()?;
            if !same_reference(previous, &current) {
                self.reference_library_checked(&current, true).await?;
                Some(current)
            } else {
                None
            }
        } else {
            None
        };
        let helper = resolve_relative(workspace, &workspace_file(components::HOST_HELPER_PATH))?;
        let update_helper = helper.is_file()
            && components::previous_host_helper(&hash_file(&helper).map_err(file_error)?);
        if updated_runtime.is_none() && updated_catalog.is_none() && !update_helper {
            return Ok(false);
        }
        flow::reference_library_changed(state);
        if let Some(current) = updated_catalog {
            state.extra.insert("engineReference".into(), current);
        }
        // Invalidate verification before replacing either workspace dependency.
        save_session(session_path, state).await?;
        if update_helper {
            editor::write_source_file(&helper, components::HOST_HELPER)?;
        }
        if let (Some(pin), Some(current)) = (&mut pin, updated_runtime) {
            pin["reference"] = current;
            write_json(&path, pin).map_err(file_error)?;
        }
        Ok(true)
    }

    pub(super) async fn refresh_workspace_native_pin(
        &self,
        workspace: &Path,
        session_path: &Path,
        state: &mut Session,
    ) -> Result<bool, EngineError> {
        let pin_path = resolve_relative(workspace, &workspace_file(native_tools::PIN_PATH))?;
        if !pin_path.try_exists()? {
            return Ok(false);
        }
        let old = read_json(&pin_path).map_err(file_error)?;
        let Some(current) = self.updated_native_pin(&old)? else {
            return Ok(false);
        };
        flow::native_runtime_changed(state);
        // Persist the revalidation before replacing the pin so an interrupted write can be retried.
        save_session(session_path, state).await?;
        write_json(&pin_path, &current).map_err(file_error)?;
        Ok(true)
    }

    pub(super) fn adaptation_reference(
        &self,
        workspace: &Path,
        _state: &Session,
    ) -> Result<Value, EngineError> {
        let path = resolve_relative(workspace, &workspace_file(ENGINE_REFERENCE_PIN))?;
        read_engine_reference_pin(&path)?;
        self.current_reference()
    }

    pub(super) fn adapter_list(
        &self,
        request: &AdaptationRequest<'_>,
        state: &mut Session,
        args: &Value,
        cancellation: &CancellationToken,
    ) -> Result<Value, EngineError> {
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_lowercase();
        if boolean(args, "refreshCandidates", false)? {
            state.extra.insert(
                "builtinDiscovery".into(),
                crate::adaptation_context::inspect_builtin_discovery(
                    &request.game_directory,
                    cancellation,
                )?,
            );
            state.extra.insert(
                "builtinDiscoveryObservedAt".into(),
                json!(chrono::Utc::now().to_rfc3339()),
            );
        } else {
            crate::adaptation_context::ensure_builtin_discovery(
                &request.game_directory,
                state,
                cancellation,
            )?;
        }
        let pinned = read_json::<Value>(
            &request
                .package_directory
                .join("games")
                .join(hash_text(&request.game_id))
                .join("active.json"),
        )
        .ok();
        let mut seen = BTreeSet::new();
        let mut packages = Vec::new();
        for directory in request.source_packages() {
            if let Some(item) = request.indexed_packages.get(directory)
                && (if query.is_empty() {
                    !item.matches_game
                } else {
                    !item.search_text.contains(&query)
                })
            {
                continue;
            }
            if let Ok(manifest) = PackageManifest::load(directory)
                && (query.is_empty()
                    || format!("{} {}", manifest.id, manifest.family)
                        .to_lowercase()
                        .contains(&query))
                && seen.insert((manifest.id.clone(), manifest.version.clone()))
            {
                packages.push(json!({"id":manifest.id,"version":manifest.version,"family":manifest.family,"pinned":pinned.as_ref().is_some_and(|pin|pin["id"]==manifest.id&&pin["version"]==manifest.version),"enabledForNewGames":!self.disabled_families.contains(&manifest.id),"awaitingRuntimeConfirmation":request.reference_package_directories.contains(directory),"manifestVersion":manifest.manifest_version,"resourcePatterns":manifest.resource_patterns,"runnable":manifest.manifest_version==4,"inspectCall":{"tool":"inspect_adapter_source","arguments":{"id":manifest.id,"version":manifest.version}}}));
            }
        }
        let builtins: Vec<_> = crate::adaptation_context::builtin_catalog()
            .into_iter()
            .filter(|item| {
                !self
                    .disabled_families
                    .contains(item["id"].as_str().unwrap_or(""))
                    && (query.is_empty()
                        || format!("{} {} {}", item["id"], item["format"], item["name"])
                            .to_lowercase()
                            .contains(&query))
            })
            .collect();
        let components = components::list(&query)?;
        let templates: Vec<_> = crate::adaptation_assets::template_catalog()
            .into_iter()
            .filter(|item| {
                query.is_empty()
                    || format!(
                        "{} {} {}",
                        item["id"], item["format"], item["family"]["name"]
                    )
                    .to_lowercase()
                    .contains(&query)
            })
            .collect();
        let engine_components: Vec<_> = crate::adaptation_assets::engine_components()
            .into_iter()
            .filter(|item| {
                query.is_empty()
                    || format!("{} {}", item["id"], item["format"])
                        .to_lowercase()
                        .contains(&query)
            })
            .collect();
        let mut candidates = state
            .extra
            .get("builtinDiscovery")
            .cloned()
            .unwrap_or(Value::Null);
        if let Some(items) = candidates
            .get_mut("candidates")
            .and_then(Value::as_array_mut)
        {
            items.retain(|item| {
                !self
                    .disabled_families
                    .contains(item["adapterId"].as_str().unwrap_or(""))
            });
        }
        let mut result = json!({"candidates":candidates,"observedAt":state.extra.get("builtinDiscoveryObservedAt"),"regularProbes":state.extra.get("builtinProbes").cloned().unwrap_or(json!([])),"published":packages,"builtIns":builtins,"components":components,"engineComponents":engine_components,"templates":templates,"usage":"候选是本地线索，不代表兼容验证。已发布实现可用 inspect_adapter_source 定向读源码，copy_adapter(files=[发布路径]) 将选定模块参考复制到 work/，不覆盖已有 src。按容器、过滤、脚本、编码、字体和加载分别复用，仅调查不兼容部分。内置解析器用 inspect_builtin_adapter、try_builtin_adapter 小样验证后 copy_adapter。封包用 inspect_engine_component / run_engine_component；文本及运行组件用 inspect_adapter_component、copy_adapter_components。复用仍须当前游戏验收。"});
        for (adapter, support) in crate::service::builtins::adaptation_support() {
            let visible = !self.disabled_families.contains(adapter.id)
                && (query.is_empty() || support.list_search.contains(&query));
            result[support.list_key] = if visible {
                (support.description)()
            } else {
                Value::Null
            };
        }
        Ok(result)
    }

    pub(super) fn bind_reference(
        &self,
        workspace: &Path,
        state: &mut Session,
        reference: Option<Value>,
        require_native: bool,
        cancellation: &CancellationToken,
    ) -> Result<Value, EngineError> {
        let reference_path = resolve_relative(workspace, &workspace_file(ENGINE_REFERENCE_PIN))?;
        let existing = read_engine_reference_pin(&reference_path)?;
        let kind = reference
            .as_ref()
            .or_else(|| existing.as_ref().map(|pin| &pin["reference"]))
            .map(ReferenceKind::of)
            .transpose()?
            .unwrap_or(ReferenceKind::Catalog);
        let reference = self.current_reference_for_kind(kind)?;
        self.reference_library(&reference)?;
        let runtime: Value =
            read_json(&self.tools.root.join("python/runtime.json")).map_err(file_error)?;
        let mut pin = json!({"reference":reference,"pythonVersion":"3.14.10","pythonSha256":runtime["archiveSha256"]});
        if existing
            .as_ref()
            .is_none_or(|value| value["nativePinRequired"] == true)
        {
            pin["nativePinRequired"] = json!(true);
        }
        let native_pin_path = resolve_relative(workspace, &workspace_file(native_tools::PIN_PATH))?;
        let has_native_pin = native_pin_path.try_exists()?;
        let uses_native = has_native_pin || require_native;
        let new_native_pin = if has_native_pin {
            let pin: Value = read_json(&native_pin_path).map_err(file_error)?;
            self.updated_native_pin(&pin)?
        } else if require_native {
            Some(self.create_native_pin()?)
        } else {
            None
        };
        let helper_path =
            resolve_relative(workspace, &workspace_file(components::HOST_HELPER_PATH))?;
        if let Some(existing) = &existing
            && (ReferenceKind::of(&existing["reference"])? != kind
                || existing["pythonVersion"] != pin["pythonVersion"]
                || existing["pythonSha256"] != pin["pythonSha256"]
                || existing["nativePinRequired"] != pin["nativePinRequired"])
        {
            return Err(EngineError::Rejected(
                "当前源码使用另一类引擎库或 Python 依赖，请先核实原有依赖".into(),
            ));
        }
        let helper = PreparedCopy::bytes(components::HOST_HELPER, &helper_path)?;
        let mut selection = state.release_files.clone();
        for (path, purpose) in [
            (
                ENGINE_REFERENCE_PIN,
                "记录共享 Python 依赖与引擎工具验收版本。",
            ),
            (
                components::HOST_HELPER_PATH,
                "调用宿主原生解析器的 Python 协议桥。",
            ),
        ]
        .into_iter()
        .chain(uses_native.then_some((native_tools::PIN_PATH, native_tools::PIN_PURPOSE)))
        {
            select_release(
                &mut selection,
                ReleaseFile {
                    path: path.into(),
                    role: "runtime".into(),
                    purpose: purpose.into(),
                },
            )?;
        }
        if cancellation.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        if existing.as_ref() != Some(&pin) {
            if existing.is_some() {
                resources::invalidate(state);
            }
            write_json(&reference_path, &pin).map_err(file_error)?;
        }
        if let Some(native_pin) = &new_native_pin {
            write_json(&native_pin_path, native_pin).map_err(file_error)?;
        }
        helper.write(&helper_path)?;
        state.release_files = selection;
        Ok(
            json!({"success":true,"dependency":pin,"nativeTools":uses_native,"helper":"tools/gamel10n_host.py","usage":"Import shared Python modules from python.engines or python.archives. For the NativeAOT parser or components, declare nativeTools=true and call parser(request, format) or component from tools.gamel10n_host."}),
        )
    }

    pub(super) async fn copy_adapter(
        &self,
        request: &AdaptationRequest<'_>,
        workspace: &Path,
        state: &mut Session,
        args: &Value,
        cancellation: &CancellationToken,
    ) -> Result<Value, EngineError> {
        let id = text(args, "id")?;
        let version = text(args, "version")?;
        if args.get("files").is_some() {
            if args.get("resourceFiles").is_some() {
                return Err(EngineError::Protocol(
                    "复制参考文件时无需指定验收资源".into(),
                ));
            }
            return published_reuse::copy_selected(request, workspace, args, cancellation);
        }
        let scoped = args.get("resourceFiles").is_some();
        if !scoped
            && let Some((adapter, support)) = crate::service::builtins::adaptation_support()
                .find(|(adapter, _)| adapter.id == id && adapter.version == version)
        {
            for file in support.files {
                preflight_unmodified(
                    &workspace.join(workspace_file(file.path)),
                    file.content.as_bytes(),
                )?;
            }
            let reference = support.prepare_reference(self, cancellation).await?;
            self.bind_reference(workspace, state, Some(reference), false, cancellation)?;
            for file in support.files {
                write_unmodified(&workspace.join(workspace_file(file.path)), file.content)?;
                register_release(
                    state,
                    ReleaseFile {
                        path: file.path.into(),
                        role: file.role.into(),
                        purpose: file.purpose.into(),
                    },
                )?;
            }
            return Ok(
                json!({"success": true, "id": adapter.id, "nextAction": support.next_action}),
            );
        }
        if !scoped
            && version == crate::vntextpatch::ADAPTER_VERSION
            && let Some(format) = crate::vntextpatch::catalog_format(id)
        {
            let entry = format!(
                "import json\nimport sys\nfrom tools.gamel10n_host import parser, write_response\nrequest=json.load(sys.stdin)\nwrite_response(request,parser(request,{format:?}))\n"
            );
            preflight_unmodified(&workspace.join("src/adapter.py"), entry.as_bytes())?;
            self.bind_reference(workspace, state, None, true, cancellation)?;
            write_unmodified(&workspace.join("src/adapter.py"), &entry)?;
            register_python(state, "src/adapter.py")?;
            return Ok(
                json!({"success":true,"format":format,"nextAction":"补齐资源发现或容器胶水后执行 test_adapter。"}),
            );
        }
        for directory in request.version_sources(id, version) {
            let Ok(manifest) = PackageManifest::load(directory) else {
                continue;
            };
            if manifest.id == id && manifest.version == version {
                let resource_patterns =
                    published_reuse::resource_scope(&manifest, &request.game_directory, args)?;
                let mut test_arguments = capability::arguments(directory, &manifest);
                if let Some(arguments) = &mut test_arguments {
                    arguments["resourcePatterns"] = json!(resource_patterns);
                }
                let source = workspace.join(ADAPTER_SRC_DIR);
                if source.exists() && (!source.is_dir() || fs::read_dir(&source)?.next().is_some())
                {
                    return Err(EngineError::Rejected(
                        "src 已包含代码。请先检查现有文件，避免覆盖已有开发成果。".into(),
                    ));
                }
                if manifest.manifest_version == PYTHON_MANIFEST_VERSION {
                    manifest.handle(directory)?;
                    let native_pin = directory.join(native_tools::PIN_PATH);
                    if native_pin.is_file() {
                        let pin: Value = read_json(&native_pin).map_err(file_error)?;
                        self.resolve_native_tools(&pin)?;
                    }
                }
                let mut files = Vec::new();
                for (relative, expected) in &manifest.package_files {
                    if relative.starts_with("src/") || relative.starts_with("tools/") {
                        let target = if manifest.manifest_version == PYTHON_MANIFEST_VERSION {
                            resolve_relative(workspace, &workspace_file(relative))?
                        } else {
                            resolve_relative(&workspace.join("work/legacy"), relative)?
                        };
                        let original = resolve_relative(directory, relative)?;
                        let content = if relative == ENGINE_REFERENCE_PIN
                            && manifest.manifest_version == PYTHON_MANIFEST_VERSION
                        {
                            let mut pin =
                                read_engine_reference_pin(&original)?.ok_or_else(|| {
                                    EngineError::Protocol("缺少适配器依赖记录。".into())
                                })?;
                            let reference = self.current_reference_for_kind(ReferenceKind::of(
                                &pin["reference"],
                            )?)?;
                            self.reference_library(&reference)?;
                            pin["reference"] = reference;
                            PreparedCopy::bytes(serde_json::to_vec_pretty(&pin)?, &target)?
                        } else if manifest.manifest_version == PYTHON_MANIFEST_VERSION
                            && relative == components::HOST_HELPER_PATH
                            && components::previous_host_helper(expected)
                        {
                            PreparedCopy::bytes(components::HOST_HELPER, &target)?
                        } else {
                            let copy = PreparedCopy::read(&original, &target)?;
                            if manifest.manifest_version == PYTHON_MANIFEST_VERSION
                                && copy.sha256() != *expected
                            {
                                return Err(EngineError::Rejected(format!(
                                    "适配器文件已变化，请恢复原发布包：{relative}"
                                )));
                            }
                            copy
                        };
                        files.push((target, content));
                    }
                }
                for (target, content) in files {
                    content.write(&target)?;
                }
                if manifest.manifest_version == PYTHON_MANIFEST_VERSION {
                    if let Some(selection) = manifest.metadata.get("releaseFiles") {
                        state.release_files = serde_json::from_value(selection.clone())?;
                    } else {
                        for relative in manifest.package_files.keys() {
                            if relative.ends_with(".py") && relative.starts_with("src/") {
                                register_python(state, relative)?;
                            }
                        }
                    }
                    state.resource_patterns = resource_patterns;
                    state.recognition = manifest.recognition;
                    state.family = manifest.family;
                }
                return Ok(
                    json!({"success":true,"legacyReferenceOnly":manifest.manifest_version!=PYTHON_MANIFEST_VERSION,"testArguments":test_arguments,"currentGameAccepted":false,"nextAction":if test_arguments.is_some(){"已复用代码、运行依赖和验收配方；宿主将对已暂存的当前资源验收，失败后只处理能力缺口。来源游戏的验证不授予当前游戏资格。"}else if manifest.manifest_version==PYTHON_MANIFEST_VERSION{"保留既有文本身份与回填方案，修改后重新验收。"}else{"旧 C# 源码保存在 work/legacy，仅供移植参考；实现 src/adapter.py 后完整验收。"}}),
                );
            }
        }
        Err(EngineError::Rejected("没有找到所选适配器版本。".into()))
    }

    pub(super) fn knowledge_reuse_options(
        &self,
        request: &AdaptationRequest<'_>,
        entry: &Value,
    ) -> Result<Value, EngineError> {
        let family = &entry["family"];
        let family_id = format!("{}.{}", text(family, "kind")?, text(family, "key")?);
        let root = crate::adaptation_context::engine_root(text(family, "key")?);
        let mut published = Vec::new();
        let mut seen = BTreeSet::new();
        for directory in request.source_packages() {
            if let Some(item) = request.indexed_packages.get(directory)
                && item.family != family_id
                && (root.is_none()
                    || crate::adaptation_context::engine_root(
                        item.family
                            .split_once('.')
                            .map_or(&item.family, |(_, key)| key),
                    ) != root)
            {
                continue;
            }
            let Ok(manifest) = PackageManifest::load(directory) else {
                continue;
            };
            let related = root.is_some()
                && root
                    == crate::adaptation_context::engine_root(
                        manifest.family["key"].as_str().unwrap_or(&manifest.id),
                    );
            if (manifest.id == family_id || related)
                && seen.insert((manifest.id.clone(), manifest.version.clone()))
            {
                published.push((
                    manifest.id == family_id,
                    manifest
                        .metadata
                        .get("publishedAt")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                    manifest.id,
                    manifest.version,
                ));
            }
        }
        published.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.3.cmp(&b.3))
        });
        let components = components::related(root.as_deref())?;
        let builtins:Vec<_>=crate::adaptation_context::builtin_catalog().into_iter().filter(|format|root.is_some()&&root==crate::adaptation_context::engine_root(format["format"].as_str().unwrap_or(""))).take(4).map(|format|json!({"format":format["format"],"inspectCall":{"tool":"inspect_builtin_adapter","arguments":{"format":format["format"]}}})).collect();
        Ok(
            json!({"components":components,"publishedAdapters":published.into_iter().take(4).map(|(_,_,id,version)|json!({"sameFamilyOnly":id!=family_id,"id":id,"version":version,"metadataOnly":true,"inspectCall":{"tool":"inspect_adapter_source","arguments":{"id":id,"version":version}},"copyCall":{"tool":"copy_adapter","arguments":{"id":id,"version":version}}})).collect::<Vec<_>>(),"builtInParsers":builtins,"usage":"先查看相关组件的检测入口或已发布实现的文件索引，按层核对当前样本。inspect_adapter_source 可按 path/query 读取片段；copy_adapter(files=[发布路径]) 只复制选定参考到 work/，已有 src 也可使用；不指定 files 的整包复用才要求空 src。仅所选文件读取或复制时核验，不自动加载完整源码。某层不匹配不排除其他模块；接入时核对导入、当前依赖及许可，仍须当前游戏验收。新实现使用 Python。"}),
        )
    }
}

pub(super) fn copy_knowledge_sources(
    workspace: &Path,
    id: &str,
    revision: &str,
    files: &serde_json::Map<String, Value>,
) -> Result<Vec<String>, EngineError> {
    let prefix = format!(
        "work/engine-knowledge/{id}/{}/",
        revision
            .get(..12)
            .ok_or_else(|| EngineError::Protocol("经验版本无效。".into()))?
    );
    let mut copied = Vec::new();
    for (relative, content) in files {
        let relative = format!("{prefix}{relative}");
        let path = resolve_relative(workspace, &relative)?;
        let content = content
            .as_str()
            .ok_or_else(|| EngineError::Protocol("经验源码必须是文本。".into()))?;
        if path.is_file() && fs::read(&path)? != content.as_bytes() {
            return Err(EngineError::Rejected(format!(
                "目标辅助源码已修改，未覆盖：{relative}"
            )));
        }
        copied.push(relative);
    }
    for (relative, content) in files {
        write_unmodified(
            &resolve_relative(workspace, &format!("{prefix}{relative}"))?,
            content
                .as_str()
                .ok_or_else(|| EngineError::Protocol("经验源码必须是文本。".into()))?,
        )?;
    }
    Ok(copied)
}

pub(super) fn knowledge_candidates(
    _request: &AdaptationRequest<'_>,
    state: &Session,
) -> Result<Vec<String>, EngineError> {
    Ok(crate::adaptation_context::knowledge_candidates(state))
}

pub(super) fn report_knowledge(
    state: &mut Session,
    entry: &Value,
    id: &str,
    tool: Option<&str>,
    progress: ProgressCallback<'_>,
) {
    if !state
        .reported_knowledge
        .insert((id.into(), tool.unwrap_or("").into()))
    {
        return;
    }
    let name = [
        entry["title"].as_str(),
        entry["name"].as_str(),
        entry["family"]["name"].as_str(),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .find(|name| !name.is_empty())
    .unwrap_or(id);
    let name: String = name
        .chars()
        .take(160)
        .collect::<String>()
        .replace(['\r', '\n'], " ");
    let label = if name == id {
        name
    } else {
        format!("{name}（{id}）")
    };
    if let Some(progress) = progress {
        progress(EngineProgress {
            translation_preview: None,
            stage: if tool.is_some() {
                "复用经验工具"
            } else {
                "参考引擎经验"
            }
            .into(),
            message: if let Some(tool) = tool {
                format!("已复制经验辅助工具：{label} / {tool}。")
            } else {
                format!("模型已读取引擎经验：{label}。")
            },
            message_from_model: false,
            usage: state.usage.clone(),
            status_only: false,
            tool_name: Some(
                if tool.is_some() {
                    "copy_engine_knowledge_tools"
                } else {
                    "inspect_engine_knowledge"
                }
                .into(),
            ),
            turn: state.total_turns,
            api_requests: Some(state.api_requests()),
            api_requests_estimated: state.api_requests_estimated(),
            progress_note: state.progress_note.clone(),
            last_breakthrough: state
                .extra
                .get("lastBreakthrough")
                .cloned()
                .unwrap_or_default(),
        });
    }
}
