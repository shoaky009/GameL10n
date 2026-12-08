//! Source locations and usage guidance for the bundled native script readers.
use super::BGI_GUIDANCE;
use crate::{CancellationToken, EngineError, adaptation::Session, discovery::resolve_relative};
use gamel10n_translation::files::hash_file;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    io::Read,
    path::{Path, PathBuf},
};

type RuntimeGuidance = fn(&Path, &Session, &CancellationToken) -> Result<Value, EngineError>;

pub(super) struct ParserKnowledge {
    namespace: Option<&'static str>,
    pub(super) reference: Option<(&'static str, &'static str)>,
    pub(super) encoding_limit: &'static str,
    pub(super) format_limit: &'static str,
    guide: Option<RuntimeGuidance>,
    source_files: &'static [&'static str],
    summary_note: Option<&'static str>,
}

impl ParserKnowledge {
    pub(super) fn parser_type(&self, key: &str) -> String {
        format!(
            "VNTextPatch.Shared.Scripts.{}{key}Script",
            self.namespace
                .map(|namespace| format!("{namespace}."))
                .unwrap_or_default()
        )
    }

    /// Source browsing is limited to this parser's namespace and registered worker glue.
    pub(super) fn source_scope(&self, key: &str) -> Value {
        let mut paths = vec![
            "worker/Worker.cs",
            "worker/Formats.cs",
            "worker/Protocol.cs",
            "worker/Serialization/VnTextPatchJson.cs",
            "vendor/Scripts/PlainTextScript.cs",
            "vendor/Scripts/Range.cs",
        ];
        paths.extend_from_slice(self.source_files);
        let mut files = paths.into_iter().map(str::to_owned).collect::<Vec<_>>();
        let mut prefixes = vec!["vendor/Util/".to_owned()];
        if let Some(namespace) = self.namespace {
            prefixes.push(format!("vendor/Scripts/{}/", namespace.replace('.', "/")));
        } else {
            files.push(format!("vendor/Scripts/{key}Script.cs"));
        }
        json!({
            "files": files,
            "prefixes": prefixes,
            "directories": ["vendor/"],
        })
    }

    pub(super) fn guidance(
        &self,
        root: &Path,
        state: &Session,
        cancellation: &CancellationToken,
    ) -> Result<Value, EngineError> {
        self.guide
            .map_or(Ok(Value::Null), |guide| guide(root, state, cancellation))
    }
}

const KIRIKIRI_REFERENCE: &str = include_str!("../../references/Kirikiri_text_encoding.md");
const KAGUYA_REFERENCE: &str = include_str!("../../references/Kaguya_MESSAGE_v4_0_runtime.md");
const YURIS_REFERENCE: &str = include_str!("../../references/Yuris_text_encoding.md");
const ARTEMIS_REFERENCE: &str = include_str!("../../references/Artemis_pfs_overlay.md");
const RENPY_REFERENCE: &str = include_str!("../../references/Renpy_runtime.md");
const BGI_REFERENCE: &str = include_str!("../../references/Ethornell_runtime.md");
const KAGUYA_WARNING: &str = "KaGuYa MESSAGE v4.0 内置适配器只提供 CP932 脚本提取和回填；可提取不代表已支持中文运行。CP932 无法表示的译文会报错，中文编码、字节遍历和字体绘制仍需验证。";
const GRAPHICS_SHA256: &str = "E1292E3D47D1C65F4AE52A30B1159A476137422BD7A9272A5A2E0129F3CB0684";
const DEFAULT_KNOWLEDGE: ParserKnowledge = ParserKnowledge {
    namespace: None,
    reference: None,
    encoding_limit: "保留内置解析器的原编码约束；Shift-JIS 无法表示的中文会明确报错，不生成未验证的 sjis_ext.bin。",
    format_limit: "解析器版本兼容性与游戏实际加载行为仍须针对当前游戏验证。",
    guide: None,
    source_files: &[],
    summary_note: None,
};
const COMPILED_LIMIT: &str =
    "编译脚本沿用上游文本识别规则并排除明显资源路径，试译前需要复核变量和表达式。";
const TUNNEL_LIMIT: &str = "默认严格 CP932。已确定运行时使用 VNTextProxy 时，可通过 engineGuidance.encoding 中的参数传入固定字符映射。";

struct KnowledgeRegistration {
    formats: &'static [&'static str],
    knowledge: ParserKnowledge,
}

const KNOWLEDGE: &[KnowledgeRegistration] = &[
    KnowledgeRegistration {
        formats: &["AdvHd"],
        knowledge: ParserKnowledge {
            namespace: Some("AdvHd"),
            source_files: &["worker/ScriptTextEncoding.cs"],
            encoding_limit: TUNNEL_LIMIT,
            guide: Some(|_, _, _| {
                Ok(tunnel_guidance(
                    "AdvHd",
                    "advHdEncoding",
                    "原始 WS2 可直接提取和变长回填。小样仅因译文超出 CP932 而失败时，可沿用该解析器并按 encoding 传入映射。写入器保留未改文本字节、姓名前缀和对白尾部控制码，并重定位跳转。",
                ))
            }),
            ..DEFAULT_KNOWLEDGE
        },
    },
    KnowledgeRegistration {
        formats: &["Age"],
        knowledge: ParserKnowledge {
            namespace: Some("ArcGameEngine"),
            ..DEFAULT_KNOWLEDGE
        },
    },
    KnowledgeRegistration {
        formats: &["ArtemisAsb", "ArtemisAst", "ArtemisTxt"],
        knowledge: ParserKnowledge {
            namespace: Some("Artemis"),
            reference: Some(("reference/Artemis_pfs_overlay.md", ARTEMIS_REFERENCE)),
            guide: Some(|_, _, _| Ok(artemis_guidance())),
            ..DEFAULT_KNOWLEDGE
        },
    },
    KnowledgeRegistration {
        formats: &["Ethornell"],
        knowledge: ParserKnowledge {
            namespace: Some("Ethornell"),
            reference: Some(("reference/Ethornell_runtime.md", BGI_REFERENCE)),
            guide: Some(|_, _, _| {
                Ok(
                    json!({"runtimePlan":BGI_GUIDANCE,"referenceSource":"reference/Ethornell_runtime.md"}),
                )
            }),
            ..DEFAULT_KNOWLEDGE
        },
    },
    KnowledgeRegistration {
        formats: &["KirikiriKs", "KirikiriSoc"],
        knowledge: ParserKnowledge {
            namespace: Some("Kirikiri"),
            reference: Some(("reference/Kirikiri_text_encoding.md", KIRIKIRI_REFERENCE)),
            encoding_limit: "KS/SOC 支持读取 CP932、带 BOM 的 UTF-8/UTF-16，修改后写 UTF-16；须验证游戏实际脚本加载路径接受该编码，原文无修改仍保留原字节。",
            guide: Some(|_, _, _| Ok(kirikiri_guidance())),
            summary_note: Some("kirikiri"),
            ..DEFAULT_KNOWLEDGE
        },
    },
    KnowledgeRegistration {
        formats: &["KirikiriTjs"],
        knowledge: ParserKnowledge {
            namespace: Some("Kirikiri"),
            format_limit: COMPILED_LIMIT,
            ..DEFAULT_KNOWLEDGE
        },
    },
    KnowledgeRegistration {
        formats: &["Kaguya"],
        knowledge: ParserKnowledge {
            reference: Some(("reference/Kaguya_MESSAGE_v4_0_runtime.md", KAGUYA_REFERENCE)),
            format_limit: KAGUYA_WARNING,
            guide: Some(|root, state, cancellation| {
                Ok(kaguya_guidance(kaguya_inspection(
                    root,
                    state,
                    cancellation,
                )?))
            }),
            ..DEFAULT_KNOWLEDGE
        },
    },
    KnowledgeRegistration {
        formats: &["Majiro"],
        knowledge: ParserKnowledge {
            namespace: Some("Majiro"),
            source_files: &["worker/ScriptTextEncoding.cs"],
            encoding_limit: TUNNEL_LIMIT,
            guide: Some(|_, _, _| {
                Ok(tunnel_guidance(
                    "Majiro",
                    "majiroEncoding",
                    "将原始 MJO 直接交给解析器。它处理静态对白、可定位的菜单文字和注音，保留运行时计算的参数，并修正变长写入后的跳转。",
                ))
            }),
            ..DEFAULT_KNOWLEDGE
        },
    },
    KnowledgeRegistration {
        formats: &["Mware"],
        knowledge: ParserKnowledge {
            namespace: Some("Mware"),
            format_limit: COMPILED_LIMIT,
            ..DEFAULT_KNOWLEDGE
        },
    },
    KnowledgeRegistration {
        formats: &["Propeller"],
        knowledge: ParserKnowledge {
            namespace: Some("Propeller"),
            ..DEFAULT_KNOWLEDGE
        },
    },
    KnowledgeRegistration {
        formats: &["RealLive"],
        knowledge: ParserKnowledge {
            namespace: Some("RealLive"),
            ..DEFAULT_KNOWLEDGE
        },
    },
    KnowledgeRegistration {
        formats: &["Renpy"],
        knowledge: ParserKnowledge {
            reference: Some(("reference/Renpy_runtime.md", RENPY_REFERENCE)),
            format_limit: "Ren’Py 仅处理单行对白、旁白和菜单；Python、界面及动态表达式不在此解析器范围。",
            ..DEFAULT_KNOWLEDGE
        },
    },
    KnowledgeRegistration {
        formats: &["ShSystem"],
        knowledge: ParserKnowledge {
            namespace: Some("ShSystem"),
            ..DEFAULT_KNOWLEDGE
        },
    },
    KnowledgeRegistration {
        formats: &["SilkysMap", "SilkysMes"],
        knowledge: ParserKnowledge {
            namespace: Some("Silkys"),
            ..DEFAULT_KNOWLEDGE
        },
    },
    KnowledgeRegistration {
        formats: &["Softpal"],
        knowledge: ParserKnowledge {
            namespace: Some("Softpal"),
            ..DEFAULT_KNOWLEDGE
        },
    },
    KnowledgeRegistration {
        formats: &["SystemNnnDev", "SystemNnnRelease"],
        knowledge: ParserKnowledge {
            namespace: Some("SystemNnn"),
            ..DEFAULT_KNOWLEDGE
        },
    },
    KnowledgeRegistration {
        formats: &["TmrHiroAdvSystemCode"],
        knowledge: ParserKnowledge {
            namespace: Some("TmrHiroAdvSystem"),
            ..DEFAULT_KNOWLEDGE
        },
    },
    KnowledgeRegistration {
        formats: &["TmrHiroAdvSystemText"],
        knowledge: ParserKnowledge {
            namespace: Some("TmrHiroAdvSystem"),
            format_limit: "文本表没有引擎签名，只验证记录和文本结构；不能仅凭兼容记录认定游戏引擎。",
            ..DEFAULT_KNOWLEDGE
        },
    },
    KnowledgeRegistration {
        formats: &["Yuris"],
        knowledge: ParserKnowledge {
            namespace: Some("Yuris"),
            source_files: &[
                "worker/ScriptTextEncoding.cs",
                "worker/YurisTextEncoding.cs",
            ],
            reference: Some(("reference/Yuris_text_encoding.md", YURIS_REFERENCE)),
            encoding_limit: "默认读写严格 CP932，包括上游名称为 SjisTunnelEncoding 的默认实现。显式 yurisEncoding 可使用固定 sjis-tunnel 映射读写；不自动生成映射、代理或字体，不证明游戏运行兼容。",
            format_limit: "YSTB 的指令、属性描述、值、行号区分别重置 XOR 游标；属性描述为 12 字节，类型位于 +2，值长度 +4，值区相对偏移 +8。无属性的脚本不含可提取文本，也无法用首属性推断密钥，应保留原字节。命令和属性含义以当前 ysc.ybn 为准；清点文本请复用 YurisCommandList/YurisScenarioScript，勿把资源路径或变量标识作为显示文字。YPF 容器和中文运行支持仍需单独验证。",
            guide: Some(|_, _, _| Ok(yuris_guidance())),
            ..DEFAULT_KNOWLEDGE
        },
    },
];

pub(super) fn knowledge(format: &str) -> &'static ParserKnowledge {
    KNOWLEDGE
        .iter()
        .find(|registration| registration.formats.contains(&format))
        .map(|registration| &registration.knowledge)
        .unwrap_or(&DEFAULT_KNOWLEDGE)
}

pub(crate) fn builtin_summary(format: &str) -> Option<&'static str> {
    knowledge(format)
        .summary_note
        .map(crate::reference_knowledge::guidance_note)
}

fn artemis_guidance() -> Value {
    json!({
        "patchArchives":"现有证据已确认独立 PFS 覆盖卷与加载优先级时，复用 python.archives.pfs.build 写入修改成员及必要伴随资源，build.mode='overlay'；按原资源＋补丁复提，保留公共文本身份。原文无修改可返回空 files。接入见 reference/Artemis_pfs_overlay.md。未知规则保留 replace，不为体积增加研究、下载、Hook 开发或验收阶段。",
        "naming":"bounded probe 从候选文件名选取同族最大数字卷之后的路径，放入 buildHints，后续构建稳定复用。媒体卷只需名称或索引时不加入 requiredFiles，不复制整包。"
    })
}

fn yuris_guidance() -> Value {
    json!({
        "textSources":"需要区分显示文字与内部字段时，调用 parser(request, 'Yuris', operation='extract', includeYurisSources=True)。响应每条 unit 的 yurisSource 提供 groupIndex、role，以及 attributes 中的 commandIndex/command/attributeIndex/attributeId/attribute/attributeType；索引从 0 起，attributeIndex 为脚本属性描述符序号。姓名与正文共享 groupIndex，YSCF 标题为 role=caption、attributes=[]。默认提取省略此字段，ID、locator、context 和文本数量不变。",
        "selection":"先在小样中按当前 ysc.ybn 核对显示字段的正反例。GOSUB 的可提取参数附带 subroutine，可区分 ES.SEL.SET 选项与 ES.CHAR.NAME 姓名；核对 MENU.NAME、DIALOG.STR/CAPTION 和实际引用这些显示位置的赋值。路径与字体名不因含日文而入选，LET/STR 也不能一律排除。复用同次提取的来源信息，保留原 ID、locator、context 与分组。",
        "roundtrip":"原生回填依据原姓名/正文分组保留边界，支持括号独白的前后缀及整句改写。出现复提差异时，先按诊断中的脚本和 string:N 做局部回填、复提对比，再执行完整 test_adapter；原文逐字节一致、译文准确、未修改项不变均须验证。",
        "encoding":"将原始解包脚本直接交给固定解析器，不准备 Shadow 副本。有修改且需隧道时，先用 sjis-tunnel 组件统一规划映射，再传 yurisEncoding={'source':'cp932','output':'sjis-tunnel','mapping':''.join(tunnel.chars)}；原生不新增槽位，按 output 复提核对。已有隧道输入用 source='sjis-tunnel' 及原映射。接入示例见 reference/Yuris_text_encoding.md。",
        "unchangedBuild":"先校验译文 ID，再剔除等于原文的条目。无实际修改时，直接调用原生 build，source/output 均沿用输入编码及已有映射；跳过新映射规划和全脚本转换，保留原字节与既有伴随文件，不安装新运行组件。封包无成员修改时复制原包，仍执行所需验收。复用一次提取的 yurisSource，勿逐条重新解密脚本。",
        "dependency":"新适配器由 copy_adapter 登记当前解析器；已有适配器继续保留原 pin。旧版本缺少接口时，保留 src、ID 和译文并报告能力缺口，不重建适配器、不重置源码或身份、不手改依赖 hash；仅经受支持的显式依赖更新并重新验收后使用新接口。",
        "runtime":"YPF 容器、字符遍历、中文字体与代理加载仍需验证。inspect_adapter_component(id='vntextproxy-runtime') 提供固定官方代理包、成员、字体规则和准备入口；它不代表当前游戏运行通过。映射必须跨脚本共用且保留已有槽位顺序，不能逐文件重建。"
    })
}

fn tunnel_guidance(key: &str, option: &str, script: &str) -> Value {
    json!({
        "script":script,
        "encoding":format!("运行时已确定使用 VNTextProxy 时，通过 sjis-tunnel 组件为所有脚本规划同一映射。parser(request, '{key}', operation='build', {option}={{'source':'cp932','output':'sjis-tunnel','mapping':''.join(tunnel.chars)}}, ...) 和 validate 传相同设置。复提产物用 source='sjis-tunnel' 和同一 mapping。随补丁写入 tunnel.serialize() 到 sjis_ext.bin 并提供匹配的代理。")
    })
}

fn kirikiri_guidance() -> Value {
    json!({
        "parserReuse": crate::reference_knowledge::guidance_note("kirikiri"),
        "ksFields":"KS 小样若漏掉标签内的选项或把跳转目标当成译文，可用 kirikiri-kag-fields 按已确认的标签和属性读写静态显示值。普通对白仍沿用原入口，每个字段只提取和回填一次。",
        "scn":"PSB / KAGEX SCN 使用现有 kirikiri-scn-text 组件：inspect_adapter_component(id='kirikiri-scn-text')，复制后对已解密样本运行其 verify 入口。混合 PSB 卷用 SceneText.try_open(data) 直接取得场景，None 表示合法非场景。PSB 头或头部校验通过不能证明全文已解密；先依据解析器的具体错误定位过滤器或布局缺口，不重新实现字符串池、偏移表及场景语义。KS/SOC/TJS 则分别试用对应内置解析器。",
        "smilProfile":"File/smil 索引先用 xp3-smil 恢复名称并保留原始别名；同名启动成员可能含保护用伪条目。SMIL 不代表某个固定过滤器，须对多个实际成员验证参数及明文校验，再区分 TJS2100、TJS 源码、KS 和 PSB SCN。内置 SMIL/SmileCrypt 配置只接受其有界样本验证通过的变体。",
        "protectedXp3":"带 hnfn 辅助记录的 XP3 可用 xp3-hnfn 按真实路径查成员并按 record_id 追加回填，避免哈希碰撞与重名冲突。受保护 XP3 若明文 EXE/DLL 搜不到控制块或过滤注册直接调用，先用 xp3-cx 的 scan_binary 检查内嵌 zlib PE 插件；未命中再沿 VirtualAlloc/VirtualProtect/LoadLibrary 追踪内存加载器及上层调用者。恢复参数后可复用 xp3-cx 的 CxProgram/cx_transform，并在多个真实成员上核对明文 Adler-32。",
        "senReadback":{
            "condition":"已确认 XP3 v2 的 sen: 名称段，写入器保留原卷并追加修改成员、名称表和索引。普通补丁校验可复用已验证成员的构建记录，只解码修改成员。",
            "inspectCall":{"tool":"inspect_adapter_component","arguments":{"id":"xp3-sen-readback"}},
            "copyCall":{"tool":"copy_adapter_components","arguments":{"ids":["xp3-sen-readback"]}}
        },
        "archiveSupport":"XP3 容器、脚本语义、中文编码和字体是不同能力。现有适配器失败时先检查可复制的源码；容器组件拒绝过滤标记或超出预算，不代表 KS 解析器不可复用。TJS 源码与 TJS2100 编译脚本分别处理。",
        "patchArchives":"若现有初始化脚本或已验证的同类运行时资料已明确 patch 卷或裸文件覆盖及搜索优先级，优先复用已有 writer 与加载路径输出修改脚本、配置和必要字体。已掌握过滤器时沿用，不能为做小包改成无过滤器或另加 DLL；仅已确认无过滤器时可用 python.archives.xp3.build。规则或现成能力不明时保留 replace，不为体积另开研究、下载、Hook 开发或额外验收。",
        "minimalTrial":"先选一个短 KS 和含姓名/选项的代表样本：原文往返、少量中文及保留符号（如 ♪、・）、局部修改后复提。比较实际译文、ID、位置和所有未修改项；封包重建另核对修改与未修改条目的清单及内容。小样通过后再完整 test_adapter。",
        "runtimeEvidence":"确认脚本字节缓冲实际到达的解码函数及编码选择条件。导入表、宿主 ACP、几种指令字节未命中或自定义 encoder/decoder 往返，都不能证明游戏的脚本编码或显示支持。",
        "fontLayout":"Unicode 脚本可读写不等于原日文字体覆盖中文。检查实际 userFace/defaultFace、System.addFont、mapPrerenderedFont 及 font/reset/restore 路径；先用 windows-font-metrics 在同高度/宽度/charset 下比较原字体和覆盖中文的候选字体。缺字时 getTextWidth 与 drawText 可能使用不同回退或度量，造成个别字重叠；需让测宽和绘制使用同一套已覆盖的字形。优先使用引擎已有字体配置或集中字体选择点，保留原字号、风格及正常日文/符号/ASCII；不要插空格、改译文、全局加 pitch、缩小全文或套 QLIE 专用度量。核对 chDefaultFace 等系统设置及读档恢复是否覆盖新配置，不删除用户存档；必要时只迁移已确认的原字体值。原文构建仍须逐字节一致；中文构建才按已确认条件修改字体配置，并独立核对配置已写入实际生效资源。预渲染字库/GDI 以外后端须单独检查；独立测量通过仍需试译确认游戏内排版。",
        "referenceSource":"reference/Kirikiri_text_encoding.md"
    })
}

fn kaguya_guidance(inspection: Value) -> Value {
    json!({"scriptFormat":"[SCR-MESSAGE]ver4.0","parserReuse":"优先复用现有 KaguyaScript / BuiltinScriptParser 的提取、回填和复提校验，不重写 MESSAGE 解析器。仅确认版本或结构不兼容时才编辑源码。",
        "translationMemory":"沿用原提取结果的 UnitId（协议 id）、ResourcePath、Locator、Context、Speaker 和 Kind；包装适配器不得重新编号或按显示类型重新分类，以免已有翻译记忆失效。保留 sharedTextGroup，同一消息组重复出现的姓名采用一致译文。","runtimeSupport":KAGUYA_WARNING,
        "publicReferences":"参考文档收录 Kaguya_Tool 的 GBK 回填和 MESSAGE 4.x 读写、GalTransl 的资源结构和 JIS 映射研究，以及 VNTranslationTools 的通用 SJIS tunnel 运行方案。结合当前运行库验证各方案适用性。",
        "nextSteps":["在补丁生成时对实际输出的 Unicode 文本统计 CP932 不可编码字符和可用码位；没有译文时先用少量代表中文验证方案，不要求用户先全量翻译。数量随译文变化，不能固化样本缺字数，也不能把映射后的占位字符存回翻译记忆。","F040/F041 在已调查运行库中是玩家姓名控制码；不要分配给中文字形。其他 PUA 码位仍须验证字节遍历、控制码冲突和绘制路径。","先确认实际运行库和 GDI 导入，再协调编码、TextOutA 字节解释与字体方案；仅换字体或把 CP932 改成 CP936 不能证明游戏已支持中文。","未知运行库须沿导入和 TextInitialize/绘制调用链重新定位；静态线索和独立 GDI 字宽测量都不等于游戏内验收。"],
        "runtimeInspection":inspection,"referenceSource":"reference/Kaguya_MESSAGE_v4_0_runtime.md"})
}

pub(super) fn kaguya_inspection(
    game: &Path,
    state: &Session,
    cancellation: &CancellationToken,
) -> Result<Value, EngineError> {
    let candidates = state
        .extra
        .get("builtinDiscovery")
        .and_then(|discovery| discovery["candidates"].as_array())
        .into_iter()
        .flatten()
        .filter(|candidate| {
            candidate["format"]
                .as_str()
                .is_some_and(|format| format.eq_ignore_ascii_case("Kaguya"))
        })
        .flat_map(|candidate| candidate["sampleFiles"].as_array().into_iter().flatten());
    let probes = state
        .extra
        .get("builtinProbes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|probe| {
            probe["format"]
                .as_str()
                .is_some_and(|format| format.eq_ignore_ascii_case("Kaguya"))
        })
        .flat_map(|probe| probe["resources"].as_array().into_iter().flatten());
    let mut seen = BTreeSet::new();
    let resources: Vec<_> = candidates
        .chain(probes)
        .filter_map(Value::as_str)
        .filter(|path| seen.insert(path.to_lowercase()))
        .take(8)
        .collect();
    let mut messages = Vec::new();
    let mut directories = Vec::<PathBuf>::new();
    let mut diagnostics = Vec::new();
    let root = game.canonicalize()?;
    for resource in resources {
        if cancellation.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        let result = (|| -> Result<(), EngineError> {
            let path = resolve_relative(&root, resource)?;
            let mut file = fs::File::open(&path)?;
            let mut header = [0; b"[SCR-MESSAGE]ver4.0".len()];
            if file.metadata()?.len() < header.len() as u64 {
                return Ok(());
            }
            file.read_exact(&mut header)?;
            if header != *b"[SCR-MESSAGE]ver4.0" {
                return Ok(());
            }
            messages.push(resource.replace('\\', "/"));
            for directory in path.parent().into_iter().flat_map(Path::ancestors) {
                if !directories.iter().any(|known| {
                    known
                        .to_string_lossy()
                        .eq_ignore_ascii_case(&directory.to_string_lossy())
                }) {
                    directories.push(directory.into());
                }
                if directory == root || directories.len() >= 24 {
                    break;
                }
            }
            Ok(())
        })();
        if let Err(error) = result
            && diagnostics.len() < 3
        {
            diagnostics.push(format!("无法检查 MESSAGE 样本：{error}"));
        }
    }
    let mut libraries = Vec::new();
    let mut known = Value::Null;
    let mut seen = BTreeSet::new();
    for directory in directories.iter().take(24) {
        for suffix in ["Graphics.dll", "Lib/Graphics.dll"] {
            if cancellation.is_cancelled() {
                return Err(EngineError::Cancelled);
            }
            let candidate = directory.join(suffix);
            if !seen.insert(candidate.to_string_lossy().to_lowercase()) {
                continue;
            }
            let result = (|| -> Result<(), EngineError> {
                let relative = candidate
                    .strip_prefix(&root)
                    .map_err(|error| EngineError::Protocol(error.to_string()))?
                    .to_string_lossy()
                    .replace('\\', "/");
                let path = resolve_relative(&root, &relative)?;
                if !path.is_file() {
                    return Ok(());
                }
                if path.metadata()?.len() > 16 * 1024 * 1024 {
                    libraries.push(json!({"path":relative,"status":"size-limit","sha256":null}));
                    return Ok(());
                }
                let hash = hash_file(&path)
                    .map_err(|error| EngineError::Protocol(error.to_string()))?
                    .to_uppercase();
                let matched = !messages.is_empty() && hash == GRAPHICS_SHA256;
                libraries.push(json!({"path":relative,"status":if matched{"known-runtime"}else{"unknown-runtime"},"sha256":hash}));
                if matched {
                    known = json!({"profile":"MESSAGE-v4.0/Graphics-sha256-E1292E3D","graphicsSha256":GRAPHICS_SHA256,"textInitializeChainRva":["TextInitialize","0x3A8E0","0x3AC20"],"crtIsmbbleadCallRva":"0x3AD8A","originalCrtIsmbbleadTargetRva":"0x41248","playerNameControls":["0xF040","0xF041"],"application":"以上 RVA 仅是该原始 SHA256 对应运行库的静态调查线索，不能作为可直接应用的补丁。修改前核对原指令和调用关系；其他 SHA256 必须重新定位。","runtimeStatus":"not-tested"});
                }
                Ok(())
            })();
            if let Err(error) = result
                && diagnostics.len() < 3
            {
                diagnostics.push(format!("无法检查相邻 Graphics.dll：{error}"));
            }
        }
    }
    Ok(
        json!({"status":if !known.is_null(){"known-runtime-static-evidence"}else if !messages.is_empty(){"message40-only"}else{"no-confirmed-message40"},"messageFiles":messages,"graphicsLibraries":libraries,"knownRuntime":known,"diagnostics":diagnostics,"runtimeStatus":"not-tested","scope":"只读取已发现的最多 8 个 Kaguya 样本文件头；在最多 24 个相邻/祖先目录中仅检查 Graphics.dll 和 Lib/Graphics.dll 两个固定路径，不递归搜索，不修改游戏。"}),
    )
}
