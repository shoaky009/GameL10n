//! Siglus references and reusable adapter source selection.
use std::path::Path;

use serde_json::{Value, json};

use crate::{
    AdaptationRequest, CancellationToken, EngineError, EngineService,
    adaptation::{number, optional_text, text},
    discovery::Inventory,
    protocol::AdapterRequest,
};

use super::super::{BuiltinFuture, BundledAdaptation, BundledCopyFile};

pub(super) static SUPPORT: BundledAdaptation = BundledAdaptation {
    format: "Siglus",
    list_key: "siglus",
    list_search: "siglus engine.siglus scene.pck fkds",
    description,
    source_document: (
        "sources/siglus.md",
        include_str!("../../../../../../docs/adapters/engines/siglus.md"),
    ),
    read_source,
    files: &[
        BundledCopyFile {
            path: "src/adapter.py",
            content: "import runpy\nrunpy.run_module('tools.adapter', run_name='__main__', alter_sys=True)\n",
            role: "source",
            purpose: "可复用 Python 适配器源码。",
        },
        BundledCopyFile {
            path: "tools/adapter.py",
            content: "import sys\nfrom gamel10n_siglus import main\nsys.exit(main())\n",
            role: "runtime",
            purpose: "共享 Siglus 协议桥与显示调用规则。",
        },
        BundledCopyFile {
            path: "tools/siglus-rules.json",
            content: "{\"commandRules\":[]}\n",
            role: "runtime",
            purpose: "共享 Siglus 协议桥与显示调用规则。",
        },
    ],
    reference: |service, cancellation| {
        Box::pin(async move {
            let prepared = service.siglus(cancellation).await?;
            Ok(json!({
                "revision": prepared["revision"],
                "sourceSha256": prepared["sourceSha256"],
                "librarySha256": prepared["librarySha256"],
                "kind": super::REFERENCE_KIND,
            }))
        })
    },
    next_action: "可在 src/tools/siglus-rules.json 增补已证实显示调用；完成后 test_adapter。",
};

pub(super) fn description() -> Value {
    let wheel: Value = serde_json::from_str(include_str!("../../../../../../third_party/SiglusSSU/current.json"))
        .expect("bundled Siglus wheel manifest");
    let upstream = format!(
        "SiglusSceneScriptUtility {} (Unlicense OR 0BSD)",
        wheel["version"].as_str().expect("Siglus wheel version")
    );
    json!({"id":super::REGISTRATION.id,"version":super::REGISTRATION.version,"name":super::REGISTRATION.name,"upstream":upstream,
        "capabilities":["Scene.pck 解包及重封包","内嵌源码查询","字节码参数字符串引用","变长 UTF-16 回填","GDI 字体检查及 FKDS 图片字库补字","独立中文启动入口"],
        "templates":["标准 CD_TEXT/CD_NAME","FKDS 气泡对白"],
        "sources":["gamel10n_siglus.py","siglus_binary.py","siglus_font.py","siglus_ssu/pck.py","siglus_ssu/dat.py","siglus_ssu/g00.py","siglus_ssu/disam.py","siglus_ssu/GEI.py"],
        "usage":concat!("inspect_siglus_game 直接分析当前游戏，返回结构、已识别文本和待处理调用；source/query 按需读取内嵌源码。",
            "copy_adapter id=engine.siglus/version=1.0.0 登记运行依赖并生成 JSON 调用桥。规则放在 src/tools/siglus-rules.json，",
            "commandRules:[{command:'精确函数名',argument:1,kind:'dialogue'}] 的 argument 从 0 开始。",
            "仅选择源码或已验证语义确认的显示参数；不要按字符串内容猜测引用。test_adapter 仍须通过。"),
        "limits":"引擎版本、显示模板和 EXE 补丁特征分别检查；未识别的调用不自动翻译，游戏实际显示需试译确认。"})
}

fn read_source<'a>(
    service: &'a EngineService,
    path: &'a str,
    args: &'a Value,
    cancellation: &'a CancellationToken,
) -> BuiltinFuture<'a, Value> {
    Box::pin(async move {
        let prepared = service.siglus(cancellation).await?;
        read_siglus_source(service, &prepared, path, args, cancellation).await
    })
}

async fn read_siglus_source(
    service: &EngineService,
    prepared: &Value,
    path: &str,
    args: &Value,
    cancellation: &CancellationToken,
) -> Result<Value, EngineError> {
    let library = Path::new(text(prepared, "library")?);
    let mut params = args.clone();
    params["path"] = json!(path);
    if library.is_file() {
        params["operation"] = json!("library");
        params["library"] = json!(library);
    } else {
        params["operation"] = json!("read_file");
        params["root"] = json!(library);
        params["encoding"] = json!("utf8");
    }
    service.helper(&params, cancellation).await
}

pub(crate) async fn inspect_game(
    service: &EngineService,
    request: &AdaptationRequest<'_>,
    args: &Value,
    cancellation: &CancellationToken,
) -> Result<Value, EngineError> {
    number(args, "offset", 0, 0, i32::MAX as u64)?;
    number(args, "length", 6000, 1, 12000)?;
    for key in ["source", "query"] {
        if optional_text(args, key, "")?.encode_utf16().count() > 256 {
            return Err(EngineError::Protocol("源码名称或查询词过长。".into()));
        }
    }
    let mut probe = AdapterRequest::new("inspect", &request.game_directory);
    for key in ["source", "query", "offset", "length"] {
        if let Some(value) = args.get(key) {
            probe.extra.insert(key.into(), value.clone());
        }
    }
    if !request.inputs.files.is_empty() || !request.inputs.excluded.is_empty() {
        let inventory = request
            .inputs
            .inventory(Inventory::scan(&request.game_directory)?)?;
        probe.resource_files = Some(inventory.files.into_iter().map(|file| file.path).collect());
        probe
            .extra
            .insert("inspectionInputs".into(), json!(request.inputs.files));
    }
    let response = service
        .execute(&super::REGISTRATION.handle, &probe, cancellation)
        .await?;
    response
        .inspection
        .ok_or_else(|| EngineError::Protocol("Siglus 未返回检查结果。".into()))
}
