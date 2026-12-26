//! Bundled parser source references and the original adapter capability catalog.
use crate::{
    AdaptationRequest, CancellationToken, EngineError, EngineService,
    adaptation::{Session, text},
    adaptation_context::builtin_catalog,
    discovery::glob_match,
    vntextpatch::BUILTIN_FORMATS,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, io::Read, path::Path};

mod parser_reference;
pub(crate) use parser_reference::builtin_summary;

pub(crate) static ADAPTER_HOST_SOURCE: &str =
    include_str!("../../../adapters/components/gamel10n_host.py");
const BGI_GUIDANCE: &str = "带头 V1 脚本优先复用固定 python.engines.bgi 的 scan_v1、export_v1、patch_v1，按成员处理 bgiV1Samples 中的结构和动态事件诊断。用 archive.bgi 的 rebuild 回填布局可逐字节复现的原卷。中文编码失败时先定位实际对白解码路径。检查脚本卷以外的初始化成员（如 ipl._bp）及字体名，沿实际字体选择核对字符集和本地化名称。详细接口和验证条件见 inspect_builtin_adapter(format='Ethornell',path='reference/Ethornell_runtime.md')。";
pub(crate) const ARTEMIS_PFS_TEMPLATE: &str = "artemis-pfs8-ast";
pub(crate) const QLIE_PACK_TEMPLATE: &str = "qlie-pack3-imos";
pub(crate) const QLIE_PACK31_TEMPLATE: &str = "qlie-pack31-imos";
pub(crate) const FLASH_POOL_TEMPLATE: &str = "flash-avm1-pool";
pub(crate) const SYSTEM4_AIN_TEMPLATE: &str = "system4-ain-msg1";
pub(crate) const LOOSE_RENPY_TEMPLATE: &str = "loose-renpy";
pub(crate) const LOOSE_RENPY_RPYC_TEMPLATE: &str = "loose-renpy-rpyc";
pub(crate) const LOOSE_KIRIKIRI_KS_TEMPLATE: &str = "loose-kirikiri-ks";
pub(crate) const RPA3_RENPY_TEMPLATE: &str = "rpa3-renpy";
pub(crate) const RPA3_RENPY_RPYC_TEMPLATE: &str = "rpa3-renpy-rpyc";
pub(crate) const RENPY_MIXED_TEMPLATE: &str = "renpy-mixed";
pub(crate) const XP3_KIRIKIRI_KS_TEMPLATE: &str = "xp3-kirikiri-ks";
pub(crate) const ARCHIVE_RPA3_COMPONENT: &str = "archive.rpa3";
pub(crate) const ARCHIVE_XP3_COMPONENT: &str = "archive.xp3";
pub(crate) const ARCHIVE_PFS8_COMPONENT: &str = "archive.pfs8";
pub(crate) const YPF_VERSIONS: &[u32] = &[466, 474, 481, 482, 487];
pub(crate) const ARCHIVE_NEKOPACK4A_COMPONENT: &str = "archive.nekopack4a";
pub(crate) const QLIE_KEY_FILE: &str = "DLL/key.fkey";
pub(crate) const QLIE_LAUNCHER_COMPONENT: &str = "qlie-japanese-font-launcher";
pub(crate) const ENGINE_ARCHIVE_COMPONENT_FILE: &str = "components/engine_archive.py";
pub(crate) const DEFAULT_TEMPLATE_CANDIDATE_LIMIT: usize = 64;
pub(crate) const MAX_XP3_ARCHIVE_BYTES: u64 = 512 << 20;
pub(crate) const MAX_ARCHIVE_MANIFEST_BYTES: u64 = 8 * 1024 * 1024;
pub(crate) const MAX_ARCHIVE_ENTRIES: u64 = 10_000;
pub(crate) const MAX_TEMPLATE_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
pub(crate) const MAX_MEMBER_NAMES_BYTES: u64 = 2 << 20;
const DEFAULT_TEMPLATE_LIMITATIONS: &str = "只连接已声明的脚本与封包组件。RPYC2 保留非文本对象及源码摘要；其他脚本编码沿用解析器。不生成未经当前游戏验证的字体、转区或运行时补丁。";
const DEFAULT_PREPARED_NEXT_ACTION: &str =
    "沿用宿主已验收的资源和源码，核对独立文字覆盖、卷加载顺序及游戏显示";
pub(crate) const QLIE_TEMPLATE_SOURCES: &[&str] = &[
    "qlie/qlie_pack_adapter.py",
    "qlie/qlie_archive.py",
    "qlie/qlie_bitmap.py",
    "components/glyph_rasterizer.py",
    "qlie/qlie_pack31.py",
    "qlie/qlie_samples.py",
    "qlie/qlie_script.py",
    "qlie/qlie_systemfont.py",
    "qlie/qlie_sfnt.py",
    "components/sfnt.py",
    "components/zh-hans-probe.txt",
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ProbeReportKind {
    Archive,
    Movie,
    Ain,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CompanionRequirement {
    Optional,
    Required,
    Skip,
}

struct CompanionPolicy {
    format: &'static str,
    required_magic: Option<&'static [u8]>,
}

const COMPANION_POLICIES: &[CompanionPolicy] = &[
    CompanionPolicy {
        format: "Softpal",
        required_magic: None,
    },
    CompanionPolicy {
        format: "Yuris",
        required_magic: Some(b"YSTB"),
    },
];

pub(crate) fn companion_requirement(
    format: &str,
    path: &Path,
) -> Result<CompanionRequirement, EngineError> {
    let Some(policy) = COMPANION_POLICIES
        .iter()
        .find(|policy| policy.format == format)
    else {
        return Ok(CompanionRequirement::Optional);
    };
    let Some(magic) = policy.required_magic else {
        return Ok(CompanionRequirement::Required);
    };
    let mut header = vec![0_u8; magic.len()];
    let matched = fs::File::open(path)?.read(&mut header)? == magic.len() && header == magic;
    Ok(if matched {
        CompanionRequirement::Required
    } else {
        CompanionRequirement::Skip
    })
}

pub(crate) struct ArchiveMemberRetrySpec {
    pub(crate) extension: &'static str,
    pub(crate) format: &'static str,
    pub(crate) fixture_file: &'static str,
    pub(crate) member_name: fn(&str) -> Option<&str>,
}

mod artemis;

const ARCHIVE_MEMBER_RETRY_SPECS: &[ArchiveMemberRetrySpec] = &[artemis::MEMBER_RETRY];

pub(crate) fn archive_member_retry_spec(resource: &str) -> Option<&'static ArchiveMemberRetrySpec> {
    let lower = resource.to_ascii_lowercase();
    ARCHIVE_MEMBER_RETRY_SPECS
        .iter()
        .find(|spec| lower.ends_with(spec.extension))
}

pub(crate) struct BitmapFontSampler<'a> {
    pub(crate) resources: &'a [String],
    pub(crate) bridge: Option<&'static str>,
}

struct BitmapFontBridge {
    package_files: &'static [&'static str],
    resource_hint: &'static str,
    source: &'static str,
}

const BITMAP_FONT_BRIDGES: &[BitmapFontBridge] = &[BitmapFontBridge {
    package_files: &[
        "src/font_atlas_patch.py",
        "src/png_atlas.py",
        "tools/NotoSansSC.ttf",
    ],
    resource_hint: "fontArchive",
    source: include_str!("../../../adapters/escude/bitmap_font_samples.py"),
}];

pub(crate) fn bitmap_font_sampler<'a>(
    package_files: &BTreeMap<String, String>,
    probe: &'a crate::protocol::ProbeResult,
) -> Option<BitmapFontSampler<'a>> {
    if package_files.contains_key("src/bitmap_font_samples.py") {
        return Some(BitmapFontSampler {
            resources: &probe.required_files,
            bridge: None,
        });
    }
    BITMAP_FONT_BRIDGES.iter().find_map(|bridge| {
        if !bridge
            .package_files
            .iter()
            .all(|&path| package_files.contains_key(path))
        {
            return None;
        }
        // Hints can select an already verified resource, never grant another path.
        let name = probe.build_hints.get(bridge.resource_hint)?.as_str()?;
        let resource = probe.required_files.iter().find(|path| *path == name)?;
        Some(BitmapFontSampler {
            resources: std::slice::from_ref(resource),
            bridge: Some(bridge.source),
        })
    })
}

type ArchiveSampleNextAction = fn(&Value, Option<String>) -> Option<String>;

pub(crate) struct ArchiveSampleSpec {
    pub(crate) format: &'static str,
    pub(crate) scan_sibling_executables: bool,
    pub(crate) fallback_sample_name: &'static str,
    pub(crate) sample_component: Option<&'static str>,
    passed_versions: &'static [u32],
    pub(crate) passed_next_action: Option<&'static str>,
    report_next_action: Option<ArchiveSampleNextAction>,
}

pub(crate) struct ArchiveIndexInspection {
    pub(crate) format: &'static str,
    pub(crate) signature: &'static [u8],
    pub(crate) component: &'static str,
    pub(crate) entry: &'static str,
    pub(crate) max_archives: usize,
}

const ARCHIVE_INDEX_INSPECTIONS: &[ArchiveIndexInspection] = &[ArchiveIndexInspection {
    format: "KirikiriKs",
    signature: b"XP3\r\n \n\x1a\x8bg\x01",
    component: "xp3-member-index",
    entry: "xp3_member_index.py",
    max_archives: 8,
}];

pub(crate) fn archive_index_inspection(format: &str) -> Option<&'static ArchiveIndexInspection> {
    ARCHIVE_INDEX_INSPECTIONS.iter().find(|inspection| inspection.format == format)
}

pub(crate) fn archive_index_format(header: &[u8]) -> Option<&'static str> {
    ARCHIVE_INDEX_INSPECTIONS.iter().find(|inspection| header.starts_with(inspection.signature)).map(|inspection| inspection.format)
}

const DEFAULT_ARCHIVE_SAMPLE_SPEC: ArchiveSampleSpec = ArchiveSampleSpec {
    format: "",
    scan_sibling_executables: false,
    fallback_sample_name: "sample.dat",
    sample_component: None,
    passed_versions: &[],
    passed_next_action: None,
    report_next_action: None,
};

const ARCHIVE_SAMPLE_SPECS: &[ArchiveSampleSpec] = &[
    ArchiveSampleSpec {
        format: "ArtemisAst",
        scan_sibling_executables: false,
        fallback_sample_name: "sample.ast",
        sample_component: None,
        passed_versions: &[],
        passed_next_action: None,
        report_next_action: None,
    },
    ArchiveSampleSpec {
        format: "CatSystem",
        scan_sibling_executables: true,
        fallback_sample_name: "sample.dat",
        sample_component: None,
        passed_versions: &[],
        passed_next_action: Some(
            "复制 catsystem2-kif 组件，按原成员名将完整 CST 回填到原卷。用内置 CatSystem 解析器检查脚本回读及编码。",
        ),
        report_next_action: Some(catsystem_sample_next_action),
    },
    ArchiveSampleSpec {
        format: "eagls-script",
        scan_sibling_executables: false,
        fallback_sample_name: "sample.dat",
        sample_component: Some("eagls-script"),
        passed_versions: &[],
        passed_next_action: None,
        report_next_action: None,
    },
    ArchiveSampleSpec {
        format: "willplus-wsc",
        scan_sibling_executables: false,
        fallback_sample_name: "sample.dat",
        sample_component: Some("willplus-wsc"),
        passed_versions: &[],
        passed_next_action: Some(
            "复制 willplus-wsc 组件，复用对白、姓名、选项和跳转回填，以及 archive.will-v1 的封包读写。有回想标题等独立界面文本时，取含空格的标题与带控制符的对白试写，核对扩展汉字和字体后执行整卷验收。",
        ),
        report_next_action: None,
    },
    ArchiveSampleSpec {
        format: "Yuris",
        scan_sibling_executables: false,
        fallback_sample_name: "sample.dat",
        sample_component: None,
        passed_versions: YPF_VERSIONS,
        passed_next_action: Some(
            "复制 yuris-ypf474 组件，用 archive.ypf 读写当前卷。用内置 Yuris 解析器和 includeYurisSources 核对对白、选项与菜单，保留内部路径和字体字段。",
        ),
        report_next_action: None,
    },
    ArchiveSampleSpec {
        format: "Ethornell",
        scan_sibling_executables: false,
        fallback_sample_name: "sample.dat",
        sample_component: None,
        passed_versions: &[],
        passed_next_action: Some(BGI_GUIDANCE),
        report_next_action: None,
    },
];

pub(crate) fn archive_sample_spec(format: &str) -> &'static ArchiveSampleSpec {
    ARCHIVE_SAMPLE_SPECS
        .iter()
        .find(|spec| spec.format == format)
        .unwrap_or(&DEFAULT_ARCHIVE_SAMPLE_SPEC)
}

/// Rank archive candidates from already sampled directory bytes; the reader verifies the index.
pub(crate) fn archive_has_script_hint(format: &str, header: &[u8]) -> bool {
    const HINTS: &[(&str, usize, u8, &[u8])] = &[("Yuris", 32, 0xff, b".ybn")];
    HINTS.iter().any(|&(family, start, xor, suffix)| {
        family == format
            && header.get(start..).is_some_and(|directory| {
                directory.windows(suffix.len()).any(|window| {
                    window
                        .iter()
                        .zip(suffix)
                        .all(|(&byte, ext)| (byte ^ xor).eq_ignore_ascii_case(ext))
                })
            })
    })
}

pub(crate) fn archive_sample_next_action(
    format: &str,
    report: &Value,
    sample_passed: bool,
) -> Option<String> {
    let spec = archive_sample_spec(format);
    let action = if sample_passed
        && (spec.passed_versions.is_empty()
            || spec
                .passed_versions
                .iter()
                .any(|&version| report["version"] == version))
    {
        spec.passed_next_action.map(str::to_owned)
    } else {
        None
    };
    match spec.report_next_action {
        Some(next_action) => next_action(report, action),
        None => action,
    }
}

fn catsystem_sample_next_action(report: &Value, mut action: Option<String>) -> Option<String> {
    if let Some(executable) = report["keyExecutable"].as_str() {
        let base = action
            .as_deref()
            .or_else(|| report["nextAction"].as_str())
            .unwrap_or("用已验证或保留的 CST 小样继续检查脚本回填")
            .trim_end_matches(['。', '.']);
        action = Some(format!(
            "已用 {executable} 验证加密 INT 的成员名。暂存对应 INT 和 EXE 后，用 archive.kif 的 keyExecutable 参数按成员提取。{base}"
        ));
    }
    action
}

pub(crate) struct ComponentPathArg {
    pub(crate) arg: &'static str,
    pub(crate) allow_resources: bool,
    pub(crate) allow_work: bool,
    pub(crate) extension: Option<&'static str>,
    pub(crate) scope_error: &'static str,
    pub(crate) non_overlap_error: Option<&'static str>,
    pub(crate) wrong_component_error: &'static str,
}

struct StandaloneBuild {
    call: &'static str,
    condition: &'static str,
    fallback: &'static str,
}

pub(crate) struct ArchiveComponentSpec {
    pub(crate) id: &'static str,
    pub(crate) version: u32,
    format: &'static str,
    module: &'static str,
    pub(crate) operations: &'static [&'static str],
    limitations: &'static [&'static str],
    standalone_build: Option<StandaloneBuild>,
    pub(crate) max_input_bytes: Option<u64>,
    pub(crate) required_filter: Option<(&'static str, &'static str)>,
    pub(crate) extra_inputs: &'static [ComponentPathArg],
    pub(crate) output_path_fields: &'static [(&'static str, &'static str)],
}

const KIF_EXTRA_INPUTS: &[ComponentPathArg] = &[ComponentPathArg {
    arg: "keyExecutable",
    allow_resources: true,
    allow_work: true,
    extension: Some("exe"),
    scope_error: "keyExecutable 仅用于 archive.kif，须为 resources/ 或 work/ 下的 EXE",
    non_overlap_error: None,
    wrong_component_error: "keyExecutable 仅用于 archive.kif，须为 resources/ 或 work/ 下的 EXE",
}];

const WHALE_EXTRA_INPUTS: &[ComponentPathArg] = &[ComponentPathArg {
    arg: "filenameManifest",
    allow_resources: false,
    allow_work: true,
    extension: None,
    scope_error: "文件名清单必须位于 work/。",
    non_overlap_error: Some("文件名清单不能位于组件输出目录。"),
    wrong_component_error: "filenameManifest 仅用于 Whale DAT。",
}];

const WHALE_OUTPUT_FIELDS: &[(&str, &str)] = &[("filenameManifest", "filenames.json")];

pub(crate) const ARCHIVE_COMPONENT_SPECS: &[ArchiveComponentSpec] = &[
    ArchiveComponentSpec {
        id: ARCHIVE_RPA3_COMPONENT,
        version: 2,
        format: "RPA/ARC 3.0 single-chunk",
        module: "python.archives.rpa",
        operations: &["inspect", "extract", "rebuild"],
        limitations: &[
            "RPA 2/4, multi-chunk entries and scrambled archives are unsupported; compiled scripts require the RPYC2 template.",
            "Only a data-only pickle index is accepted; executable pickle operations are rejected.",
        ],
        standalone_build: None,
        max_input_bytes: None,
        required_filter: None,
        extra_inputs: &[],
        output_path_fields: &[],
    },
    ArchiveComponentSpec {
        id: ARCHIVE_XP3_COMPONENT,
        version: 1,
        format: "Standard XP3 v1, filter=none",
        module: "python.archives.xp3",
        operations: &["inspect", "extract", "rebuild"],
        limitations: &[
            "Explicit filter=none is required from independent engine evidence; zero flags do not establish this.",
            "Encrypted/filtered, chained, obfuscated and executable-overlay XP3 are unsupported.",
            "Changed archives use standard v1 layout; game patch precedence and runtime compatibility require verification.",
        ],
        standalone_build: Some(StandaloneBuild {
            call: "python.archives.xp3.build([(name, bytes), ...], filter_name='none')",
            condition: "Use only with established unfiltered loading and override precedence; the writer does not establish either. Call the pinned API from Python, not run_engine_component.",
            fallback: "Keep replace output when these facts are unavailable; no extra research solely for patch size.",
        }),
        max_input_bytes: Some(MAX_XP3_ARCHIVE_BYTES),
        required_filter: Some((
            "none",
            "请先确认 XP3 未使用过滤器，再明确指定 filter=none。",
        )),
        extra_inputs: &[],
        output_path_fields: &[],
    },
    ArchiveComponentSpec {
        id: "archive.bgi",
        version: 1,
        format: "PackFile / BURIKO ARC20",
        module: "python.archives.bgi",
        operations: &["inspect", "extract", "rebuild"],
        limitations: &[
            "Extract decodes raw and DSC members.",
            "Rebuild accepts decoded headered BGI V1 script replacements in archives up to 64 MiB with a byte-reproducible layout and preserves the original raw/DSC mode.",
            "Pass selected .bgi or extensionless scripts to Ethornell; confirm CP932 and runtime separately.",
        ],
        standalone_build: None,
        max_input_bytes: None,
        required_filter: None,
        extra_inputs: &[],
        output_path_fields: &[],
    },
    ArchiveComponentSpec {
        id: "archive.kif",
        version: 2,
        format: "CatSystem2 KIF / INT",
        module: "engine_archive",
        operations: &["inspect", "extract", "rebuild"],
        limitations: &[
            "Encrypted script volumes require a staged keyExecutable with a filename key verified against CatScene members.",
            "Rebuild replaces complete decoded members in the original contiguous or record-prefixed layout. Use catsystem2-kif in adapters. Try selected CST members with CatSystem.",
        ],
        standalone_build: None,
        max_input_bytes: None,
        required_filter: None,
        extra_inputs: KIF_EXTRA_INPUTS,
        output_path_fields: &[],
    },
    ArchiveComponentSpec {
        id: "archive.ypf",
        version: 1,
        format: "YU-RIS YPF 466/474/481/482/487 with FF name XOR",
        module: "engine_archive",
        operations: &["inspect", "extract", "rebuild"],
        limitations: &[
            "Select complete decoded replacement members. Pair each YSTB scene with the ysc.ybn in the same directory. The archive format does not determine script encoding or font support.",
        ],
        standalone_build: None,
        max_input_bytes: None,
        required_filter: None,
        extra_inputs: &[],
        output_path_fields: &[],
    },
    ArchiveComponentSpec {
        id: "archive.ypf474",
        version: 2,
        format: "YU-RIS YPF 474, 32-bit offsets, FF name XOR, CRC32 names and Adler32 payloads",
        module: "engine_archive",
        operations: &["inspect", "extract", "rebuild"],
        limitations: &["Version-specific entry point. Use archive.ypf across supported versions."],
        standalone_build: None,
        max_input_bytes: None,
        required_filter: None,
        extra_inputs: &[],
        output_path_fields: &[],
    },
    ArchiveComponentSpec {
        id: "archive.ypf482",
        version: 1,
        format: "YU-RIS YPF 482 with Murmur2 and FF name XOR",
        module: "python.archives.yuris_482",
        operations: &["inspect", "extract"],
        limitations: &[
            "Use a proven scheme for other YPF versions or layouts.",
            "Pass YSTB scripts with their same-directory ysc.ybn; encrypted YBN needs separate evidence.",
        ],
        standalone_build: None,
        max_input_bytes: None,
        required_filter: None,
        extra_inputs: &[],
        output_path_fields: &[],
    },
    ArchiveComponentSpec {
        id: "archive.will-v1",
        version: 1,
        format: "Will ARC v1, extension groups with 13-byte base names",
        module: "engine_archive",
        operations: &["inspect", "extract", "rebuild"],
        limitations: &[
            "Member payloads retain their stored rotation. Use willplus-wsc on complete stored WSC members. Rebuild volumes up to 64 MiB.",
        ],
        standalone_build: None,
        max_input_bytes: None,
        required_filter: None,
        extra_inputs: &[],
        output_path_fields: &[],
    },
    ArchiveComponentSpec {
        id: ARCHIVE_PFS8_COMPONENT,
        version: 1,
        format: "Artemis PFS v8",
        module: "python.archives.pfs",
        operations: &["inspect", "extract", "rebuild"],
        limitations: &[
            "Member reads use the index-derived key; streaming rebuild preserves index layout and untouched members within the 32-bit PFS address space; verify the script layout and load order separately.",
        ],
        standalone_build: None,
        max_input_bytes: None,
        required_filter: None,
        extra_inputs: &[],
        output_path_fields: &[],
    },
    ArchiveComponentSpec {
        id: ARCHIVE_NEKOPACK4A_COMPONENT,
        version: 1,
        format: "NekoSDK NEKOPACK4A",
        module: "engine_archive",
        operations: &["inspect", "extract"],
        limitations: &[
            "Inspect reads only the index. Select .txt members and verify ADVSCRIPT2 with nekosdk-script. Combine with the nekopack4a-advscript2 template for CP932 script replacement.",
        ],
        standalone_build: None,
        max_input_bytes: None,
        required_filter: None,
        extra_inputs: &[],
        output_path_fields: &[],
    },
    ArchiveComponentSpec {
        id: "archive.whale-dat",
        version: 1,
        format: "Whale DAT v2 with CRC64 index",
        module: "whale_dat",
        operations: &["inspect", "extract", "rebuild"],
        limitations: &[
            "Provide exact gameTitle for compressed scripts. Extracted scripts can produce filenameManifest, a candidate list for matching asset hashes in other DAT volumes. Unresolved names are counted in inspection. Rebuild supports script-only DAT volumes.",
        ],
        standalone_build: None,
        max_input_bytes: None,
        required_filter: None,
        extra_inputs: WHALE_EXTRA_INPUTS,
        output_path_fields: WHALE_OUTPUT_FIELDS,
    },
];

impl ArchiveComponentSpec {
    fn description(&self) -> Value {
        let mut result = json!({
            "id": self.id, "version": self.version, "format": self.format,
            "module": self.module, "operations": self.operations, "limitations": self.limitations,
        });
        if let Some(build) = &self.standalone_build {
            result["standaloneBuild"] =
                json!({"call":build.call,"condition":build.condition,"fallback":build.fallback});
        }
        result
    }
}

pub(crate) fn archive_component_spec(id: &str) -> Option<&'static ArchiveComponentSpec> {
    ARCHIVE_COMPONENT_SPECS.iter().find(|spec| spec.id == id)
}

pub(crate) fn declared_component_extra_args() -> impl Iterator<Item = &'static ComponentPathArg> {
    ARCHIVE_COMPONENT_SPECS
        .iter()
        .flat_map(|spec| spec.extra_inputs.iter())
}

enum TemplateRecognition {
    Patterns(&'static [&'static str]),
    Header(&'static str),
}

impl TemplateRecognition {
    fn description(&self, patterns: &[&str]) -> Value {
        let required = match self {
            Self::Patterns(patterns) => json!({"patterns":patterns}),
            Self::Header(hex) => json!({"patterns":patterns,"signatures":[{"offset":0,"hex":hex}]}),
        };
        json!({"schemaVersion":1,"required":[required]})
    }
}

/// An archive-specific adapter can qualify its own input before common verification.
pub(crate) struct ArchiveTemplate {
    pub(crate) id: &'static str,
    pub(crate) format: &'static str,
    pub(crate) archive_component: Option<&'static str>,
    pub(crate) extensions: &'static [&'static str],
    pub(crate) patterns: &'static [&'static str],
    pub(crate) name: &'static str,
    pub(crate) source_module: &'static str,
    pub(crate) pass_template_id_to_main: bool,
    pub(crate) bind_vntextpatch_reference: bool,
    pub(crate) component_files: &'static [&'static str],
    pub(crate) optional_components: &'static [&'static str],
    pub(crate) discovery_key: Option<&'static str>,
    recognition: Option<TemplateRecognition>,
    script_component: Option<&'static str>,
    pub(crate) sample_component: Option<&'static str>,
    pub(crate) prepare_for_model: bool,
    pub(crate) exclusive_format_candidate: bool,
    pub(crate) candidate_limit: usize,
    pub(crate) allow_uncovered_resources: bool,
    pub(crate) probe_report_kind: ProbeReportKind,
    pub(crate) extra_runtime_checks: &'static [&'static str],
    pub(crate) prepared_next_action: &'static str,
    distinct_volume_names: bool,
    pub(crate) limitations: &'static str,
}

impl ArchiveTemplate {
    pub(crate) fn uses_sample_component(&self, id: &str) -> bool {
        self.script_component == Some(id) || self.sample_component == Some(id)
    }
}

pub(crate) const ARCHIVE_TEMPLATES: &[ArchiveTemplate] = &[
    ArchiveTemplate {
        id: SYSTEM4_AIN_TEMPLATE,
        format: "System4Ain",
        archive_component: None,
        extensions: &[".ain"],
        patterns: &["**/*.ain"],
        name: "AliceSoft System4 AIN 对话",
        source_module: "system4.system4_ain_adapter",
        pass_template_id_to_main: false,
        bind_vntextpatch_reference: false,
        component_files: &["system4/system4_ain_adapter.py", "system4/system4_ain.py"],
        optional_components: &[],
        discovery_key: Some("ainScripts"),
        recognition: Some(TemplateRecognition::Header("41493200")),
        script_component: Some("system4-ain"),
        sample_component: None,
        prepare_for_model: true,
        exclusive_format_candidate: false,
        candidate_limit: DEFAULT_TEMPLATE_CANDIDATE_LIMIT,
        allow_uncovered_resources: true,
        probe_report_kind: ProbeReportKind::Ain,
        extra_runtime_checks: &["核对 MSG1 之外的 STR0、EX 字段，以及游戏实际使用的编码和字体。"],
        prepared_next_action: "沿用已验收的 MSG1 读写，只调查其他文字覆盖、字库和显示路径",
        distinct_volume_names: false,
        limitations: "AI2 容器内带 VERS、CODE、FUNC 和 MAIN 边界的 MSG1 消息表，支持变长回填。按完整表验证原文编码。界面、EX、字库及实际显示单独确认",
    },
    ArchiveTemplate {
        id: FLASH_POOL_TEMPLATE,
        format: "FlashAvm1",
        archive_component: None,
        extensions: &[".swf"],
        patterns: &["**/*.swf"],
        name: "Flash AVM1 常量池文本",
        source_module: "flash.flash_avm1_adapter",
        pass_template_id_to_main: false,
        bind_vntextpatch_reference: false,
        component_files: &["flash/flash_avm1_adapter.py", "flash/flash_avm1.py"],
        optional_components: &[],
        discovery_key: Some("flashMovies"),
        recognition: None,
        script_component: Some("flash-avm1"),
        sample_component: None,
        prepare_for_model: true,
        exclusive_format_candidate: true,
        candidate_limit: 1024,
        allow_uncovered_resources: false,
        probe_report_kind: ProbeReportKind::Movie,
        extra_runtime_checks: &["确认 AVM1 外层脚本以外的界面、嵌套影片和启动程序内文字覆盖。"],
        prepared_next_action: DEFAULT_PREPARED_NEXT_ACTION,
        distinct_volume_names: false,
        limitations: "识别 FWS/CWS 顶层 AVM1 动作中的 UTF-8 常量池。嵌套影片、独立界面与中文运行显示需要另行确认",
    },
    ArchiveTemplate {
        id: ARTEMIS_PFS_TEMPLATE,
        format: "ArtemisAst",
        archive_component: Some(ARCHIVE_PFS8_COMPONENT),
        extensions: &[".ast"],
        patterns: &["**/*.pfs", "**/*.pfs.*"],
        name: "Artemis PFS v8 + AST",
        source_module: "artemis.artemis_pfs_adapter",
        pass_template_id_to_main: false,
        bind_vntextpatch_reference: false,
        component_files: &["artemis/artemis_pfs_adapter.py"],
        optional_components: &[],
        discovery_key: Some("pfsArchives"),
        recognition: Some(TemplateRecognition::Header("706638")),
        script_component: None,
        sample_component: None,
        prepare_for_model: false,
        exclusive_format_candidate: false,
        candidate_limit: DEFAULT_TEMPLATE_CANDIDATE_LIMIT,
        allow_uncovered_resources: false,
        probe_report_kind: ProbeReportKind::Archive,
        extra_runtime_checks: &[],
        prepared_next_action: DEFAULT_PREPARED_NEXT_ACTION,
        distinct_volume_names: false,
        limitations: "支持 UTF-8 AST 2.0 的命名块和位置表，位置表也可省略版本声明。提取日文显示字段并完整重建含脚本的 PFS v8 卷。存在重名脚本、未知布局或需覆盖其他脚本时继续调查。游戏内加载与显示需要试译确认",
    },
    ArchiveTemplate {
        id: "nekopack4a-advscript2",
        format: "NekoSDK",
        archive_component: Some(ARCHIVE_NEKOPACK4A_COMPONENT),
        extensions: &[".txt"],
        patterns: &["**/*.pak"],
        name: "NEKOPACK4A + NekoSDK ADVSCRIPT2",
        source_module: "nekosdk.nekosdk_adapter",
        pass_template_id_to_main: false,
        bind_vntextpatch_reference: false,
        component_files: &["nekosdk/nekosdk_adapter.py", "nekosdk/nekosdk_script.py"],
        optional_components: &[],
        discovery_key: None,
        recognition: None,
        script_component: None,
        sample_component: Some("nekosdk-script"),
        prepare_for_model: true,
        exclusive_format_candidate: false,
        candidate_limit: DEFAULT_TEMPLATE_CANDIDATE_LIMIT,
        allow_uncovered_resources: false,
        probe_report_kind: ProbeReportKind::Archive,
        extra_runtime_checks: &[],
        prepared_next_action: DEFAULT_PREPARED_NEXT_ACTION,
        distinct_volume_names: true,
        limitations: "NEKOPACK4A 内带长度的 ADVSCRIPT2 对白、人名和日志字段，按 CP932 回填并复提。选择项、界面资源和中文运行需按游戏验证",
    },
    ArchiveTemplate {
        id: QLIE_PACK_TEMPLATE,
        format: "Qlie",
        archive_component: Some("python.archives.qlie"),
        extensions: &[".s"],
        patterns: &[
            "GameData/*.pack",
            QLIE_KEY_FILE,
            "*.exe",
            crate::launch_companions::PROFILE_PATTERN,
            "GameData/System/config.txt",
            "qlie-l10n/*",
        ],
        name: "QLIE PACK 3.0 + ImoScripter FormatType=1",
        source_module: "qlie.qlie_pack_adapter",
        pass_template_id_to_main: true,
        bind_vntextpatch_reference: true,
        component_files: QLIE_TEMPLATE_SOURCES,
        optional_components: &[QLIE_LAUNCHER_COMPONENT],
        discovery_key: None,
        recognition: Some(TemplateRecognition::Patterns(&["GameData/*.pack"])),
        script_component: None,
        sample_component: None,
        prepare_for_model: true,
        exclusive_format_candidate: false,
        candidate_limit: DEFAULT_TEMPLATE_CANDIDATE_LIMIT,
        allow_uncovered_resources: false,
        probe_report_kind: ProbeReportKind::Archive,
        extra_runtime_checks: &[],
        prepared_next_action: DEFAULT_PREPARED_NEXT_ACTION,
        distinct_volume_names: false,
        limitations: "需要同一启动目录的 EXE 图标密钥、外部与各卷内部密钥、HashVer1.3/1.4 和一致的脚本配置。匹配 ImoScripter 替换表、第 6 号外字槽和 OF 字库时将中文写入游戏位图，沿用原启动方式。其余系统字体布局可生成配套字体，游戏内显示需单独验收",
    },
    ArchiveTemplate {
        id: QLIE_PACK31_TEMPLATE,
        format: "Qlie",
        archive_component: Some("qlie_pack31"),
        extensions: &[".s"],
        patterns: &[
            "GameData/*.pack",
            "*.exe",
            crate::launch_companions::PROFILE_PATTERN,
            "GameData/System/config.txt",
            "qlie-l10n/*",
        ],
        name: "QLIE PACK 3.1 + ImoScripter FormatType=1",
        source_module: "qlie.qlie_pack_adapter",
        pass_template_id_to_main: true,
        bind_vntextpatch_reference: true,
        component_files: QLIE_TEMPLATE_SOURCES,
        optional_components: &[QLIE_LAUNCHER_COMPONENT],
        discovery_key: None,
        recognition: Some(TemplateRecognition::Patterns(&["GameData/*.pack"])),
        script_component: None,
        sample_component: None,
        prepare_for_model: true,
        exclusive_format_candidate: false,
        candidate_limit: DEFAULT_TEMPLATE_CANDIDATE_LIMIT,
        allow_uncovered_resources: false,
        probe_report_kind: ProbeReportKind::Archive,
        extra_runtime_checks: &[],
        prepared_next_action: DEFAULT_PREPARED_NEXT_ACTION,
        distinct_volume_names: false,
        limitations: "支持带首项卷内密钥的 FilePack 3.1 和 HashVer1.4。确认原生 Unicode 对白和启动字体表时使用 UTF-16 和微软雅黑。其他布局按替换表、外字槽及系统字体资源选择显示方案。系统文本、卷覆盖顺序和游戏显示需单独验收",
    },
];

pub(crate) struct BundledTemplate {
    pub(crate) id: &'static str,
    pub(crate) format: &'static str,
    pub(crate) archive_component: Option<&'static str>,
    pub(crate) extensions: &'static [&'static str],
    pub(crate) patterns: &'static [&'static str],
    pub(crate) name: &'static str,
    pub(crate) module: &'static str,
    pub(crate) component_files: &'static [&'static str],
    pub(crate) required_filter: Option<(&'static str, &'static str)>,
}

const SCRIPT_TEMPLATE_COMPONENTS: &[&str] =
    &[ENGINE_ARCHIVE_COMPONENT_FILE, "components/validation_units.py"];
const RENPY_COMPILED_COMPONENTS: &[&str] = &[
    ENGINE_ARCHIVE_COMPONENT_FILE,
    "renpy/renpy_font.py",
    "components/sfnt.py",
    "components/zh-hans-probe.txt",
    "renpy/renpy_rpyc_adapter.py",
    "renpy/renpy_mixed_adapter.py",
];

const BUNDLED_TEMPLATES: &[BundledTemplate] = &[
    BundledTemplate {
        id: LOOSE_RENPY_TEMPLATE,
        format: "Renpy",
        archive_component: None,
        extensions: &[".rpy"],
        patterns: &["**/*.rpy"],
        name: "Ren’Py 源脚本",
        module: "script_template",
        component_files: SCRIPT_TEMPLATE_COMPONENTS,
        required_filter: None,
    },
    BundledTemplate {
        id: LOOSE_KIRIKIRI_KS_TEMPLATE,
        format: "KirikiriKs",
        archive_component: None,
        extensions: &[".ks"],
        patterns: &["**/*.ks"],
        name: "Kirikiri KS 源脚本",
        module: "script_template",
        component_files: SCRIPT_TEMPLATE_COMPONENTS,
        required_filter: None,
    },
    BundledTemplate {
        id: RPA3_RENPY_TEMPLATE,
        format: "Renpy",
        archive_component: Some(ARCHIVE_RPA3_COMPONENT),
        extensions: &[".rpy"],
        patterns: &["**/*.rpa"],
        name: "RPA3 + Ren’Py 源脚本",
        module: "script_template",
        component_files: SCRIPT_TEMPLATE_COMPONENTS,
        required_filter: None,
    },
    BundledTemplate {
        id: LOOSE_RENPY_RPYC_TEMPLATE,
        format: "Renpy",
        archive_component: None,
        extensions: &[".rpyc"],
        patterns: &["**/*.rpyc"],
        name: "Ren’Py RPYC2 编译脚本",
        module: "renpy_rpyc_adapter",
        component_files: RENPY_COMPILED_COMPONENTS,
        required_filter: None,
    },
    BundledTemplate {
        id: RPA3_RENPY_RPYC_TEMPLATE,
        format: "Renpy",
        archive_component: Some(ARCHIVE_RPA3_COMPONENT),
        extensions: &[".rpyc"],
        patterns: &["**/*.rpa"],
        name: "RPA3 + Ren’Py RPYC2 编译脚本",
        module: "renpy_rpyc_adapter",
        component_files: RENPY_COMPILED_COMPONENTS,
        required_filter: None,
    },
    BundledTemplate {
        id: RENPY_MIXED_TEMPLATE,
        format: "Renpy",
        archive_component: Some(ARCHIVE_RPA3_COMPONENT),
        extensions: &[".rpy", ".rpyc"],
        patterns: &["**/*.rpy", "**/*.rpyc", "**/*.rpa"],
        name: "Ren’Py 无冲突混合资源",
        module: "renpy_mixed_adapter",
        component_files: RENPY_COMPILED_COMPONENTS,
        required_filter: None,
    },
    BundledTemplate {
        id: XP3_KIRIKIRI_KS_TEMPLATE,
        format: "KirikiriKs",
        archive_component: Some(ARCHIVE_XP3_COMPONENT),
        extensions: &[".ks"],
        patterns: &["**/*.xp3"],
        name: "无过滤器 XP3 + Kirikiri KS",
        module: "script_template",
        component_files: SCRIPT_TEMPLATE_COMPONENTS,
        required_filter: Some(("none", "XP3 模板要求已独立确认 filter=none。")),
    },
];

pub(crate) struct TemplateComposition {
    pub(crate) module: &'static str,
    pub(crate) pass_template_id_to_main: bool,
    pub(crate) writes_template_config: bool,
    pub(crate) embedded_script_template: bool,
    pub(crate) bind_vntextpatch_reference: bool,
    pub(crate) required_filter: Option<(&'static str, &'static str)>,
    pub(crate) component_files: Vec<&'static str>,
    pub(crate) optional_components: &'static [&'static str],
    pub(crate) limitations: &'static str,
}

pub(crate) fn template_composition(id: &str) -> Option<TemplateComposition> {
    if let Some(template) = ARCHIVE_TEMPLATES.iter().find(|template| template.id == id) {
        let mut component_files = Vec::new();
        if template.archive_component.is_some() {
            component_files.push(ENGINE_ARCHIVE_COMPONENT_FILE);
        }
        component_files.extend_from_slice(template.component_files);
        let (_, module) = template
            .source_module
            .rsplit_once('.')
            .unwrap_or(("", template.source_module));
        return Some(TemplateComposition {
            module,
            pass_template_id_to_main: template.pass_template_id_to_main,
            writes_template_config: false,
            embedded_script_template: false,
            bind_vntextpatch_reference: template.bind_vntextpatch_reference,
            required_filter: None,
            component_files,
            optional_components: template.optional_components,
            limitations: template.limitations,
        });
    }
    let template = BUNDLED_TEMPLATES
        .iter()
        .find(|template| template.id == id)?;
    Some(TemplateComposition {
        module: template.module,
        pass_template_id_to_main: false,
        writes_template_config: true,
        embedded_script_template: template.module == "script_template",
        bind_vntextpatch_reference: true,
        required_filter: template.required_filter,
        component_files: template.component_files.to_vec(),
        optional_components: &[],
        limitations: DEFAULT_TEMPLATE_LIMITATIONS,
    })
}

pub(crate) fn check_reused_archive_scope(
    adapter_id: &str,
    required_files: &[String],
) -> Result<(), EngineError> {
    // Check old published versions whose probe predates the template's scope check.
    let Some(template) = adapter_id.strip_prefix("template.").and_then(|id| {
        ARCHIVE_TEMPLATES
            .iter()
            .find(|template| template.id == id && template.distinct_volume_names)
    }) else {
        return Ok(());
    };
    let mut by_name = BTreeMap::new();
    for path in required_files.iter().filter(|path| {
        template
            .patterns
            .iter()
            .any(|pattern| glob_match(pattern, path))
    }) {
        let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
        if let Some(other) = by_name.insert(name.to_lowercase(), path) {
            return Err(EngineError::Incompatible {
                stage: "probe",
                message: format!(
                    "不同目录的同名脚本卷可能属于不同启动范围，请先选择当前游戏加载的卷：{other}、{path}"
                ),
            });
        }
    }
    Ok(())
}

fn template_description(
    id: &str,
    format: &str,
    archive: Option<&str>,
    extensions: &[&str],
    patterns: &[&str],
    name: &str,
) -> Value {
    json!({"id":id,"version":1,"format":format,"archiveComponent":archive,
        "scriptExtensions":extensions,"resourcePatterns":patterns,
        "family":{"kind":"template","key":id,"name":name,"adapterId":format!("template.{id}")}})
}

pub(crate) fn template_catalog() -> Vec<Value> {
    let bundled = BUNDLED_TEMPLATES.iter().map(|template| {
        template_description(
            template.id,
            template.format,
            template.archive_component,
            template.extensions,
            template.patterns,
            template.name,
        )
    });
    let archives = ARCHIVE_TEMPLATES.iter().map(|template| {
        let mut description = template_description(
            template.id,
            template.format,
            template.archive_component,
            template.extensions,
            template.patterns,
            template.name,
        );
        if let Some(recognition) = &template.recognition {
            description["recognition"] = recognition.description(template.patterns);
        }
        if let Some(component) = template.script_component {
            description["scriptComponent"] = json!(component);
        }
        description
    });
    bundled.chain(archives).collect()
}

pub(crate) fn engine_components() -> Vec<Value> {
    ARCHIVE_COMPONENT_SPECS
        .iter()
        .map(ArchiveComponentSpec::description)
        .collect()
}

fn page_source(
    format: &str,
    path: &str,
    content: &str,
    args: &Value,
) -> Result<Value, EngineError> {
    let number = |key: &str, default: u64, min: u64, max: u64| -> Result<usize, EngineError> {
        let value = match args.get(key) {
            Some(value) => value
                .as_u64()
                .ok_or_else(|| EngineError::Protocol(format!("{key} 必须为整数。")))?,
            None => default,
        };
        if !(min..=max).contains(&value) {
            return Err(EngineError::Protocol(format!("{key} 超出允许范围。")));
        }
        Ok(value as usize)
    };
    let units: Vec<_> = content.encode_utf16().collect();
    let start = number("offset", 0, 0, i32::MAX as u64)?.min(units.len());
    let end = (start + number("length", 12000, 1, 24000)?).min(units.len());
    Ok(
        json!({"format":format,"path":path,"offset":start,"length":end-start,"totalLength":units.len(),"nextOffset":end,"truncated":end<units.len(),"content":String::from_utf16_lossy(&units[start..end])}),
    )
}

pub(crate) async fn inspect_builtin(
    service: &EngineService,
    request: &AdaptationRequest<'_>,
    state: &Session,
    args: &Value,
    cancellation: &CancellationToken,
) -> Result<Value, EngineError> {
    let key = text(args, "format")?;
    if let Some((_, support)) = crate::service::builtins::adaptation_support()
        .find(|(adapter, support)| key.eq_ignore_ascii_case(support.format) || key == adapter.id)
    {
        return support.inspect(service, args, cancellation).await;
    }
    if key.eq_ignore_ascii_case("NekoSDK") {
        return Ok(
            json!({"format":key,"status":"component","engine":"nekosdk","archiveComponent":"archive.nekopack4a","scriptComponent":"nekosdk-script","template":"nekopack4a-advscript2","usage":"先复用 automaticArchiveTrials 或对完整 ADVSCRIPT2 成员试用 nekosdk-script。组合模板按 CP932 提取、回填和复提；按游戏确认选项、界面和中文运行。"}),
        );
    }
    if key.eq_ignore_ascii_case("BSScriptRev6") || key == "reference.bsscript-rev6" {
        return Ok(json!({
            "format": "BSScriptRev6",
            "status": "reference-only",
            "usage": crate::reference_knowledge::guidance_note("bsscript"),
        }));
    }
    let format = BUILTIN_FORMATS
        .iter()
        .find(|format| format.key.eq_ignore_ascii_case(key))
        .ok_or_else(|| EngineError::Protocol(format!("未知内置脚本格式：{key}")))?;
    let key = format.key;
    let knowledge = parser_reference::knowledge(key);
    let parser_type = knowledge.parser_type(key);
    let binary = service.tools.vntextpatch();
    let bundle = binary
        .parent()
        .unwrap_or(Path::new("."))
        .join("sources.zip");
    if let Some(path) = args.get("path") {
        let path = path
            .as_str()
            .ok_or_else(|| EngineError::Protocol("path 必须为字符串。".into()))?
            .replace('\\', "/");
        if path == "tools/gamel10n_host.py" {
            return page_source(key, &path, ADAPTER_HOST_SOURCE, args);
        }
        if let Some((reference, content)) = knowledge
            .reference
            .filter(|(reference, _)| *reference == path)
        {
            return page_source(key, reference, content, args);
        }
        let mut params = args.clone();
        params["operation"] = json!("builtin_sources");
        params["format"] = json!(key);
        params["path"] = json!(path);
        params["bundle"] = json!(bundle);
        params["sourceScope"] = knowledge.source_scope(key);
        return service.helper(&params, cancellation).await;
    }
    let source = service
        .helper(
            &json!({
                "operation": "builtin_sources",
                "bundle": bundle,
                "sourceScope": knowledge.source_scope(key),
            }),
            cancellation,
        )
        .await;
    if matches!(source, Err(EngineError::Cancelled)) {
        return Err(EngineError::Cancelled);
    }
    let mut files = source
        .as_ref()
        .ok()
        .and_then(|source| source["sourceFiles"].as_array())
        .cloned()
        .unwrap_or_default();
    files.push(json!({"path":"tools/gamel10n_host.py","bytes":ADAPTER_HOST_SOURCE.len()}));
    if let Some((path, content)) = knowledge.reference {
        files.push(json!({"path":path,"bytes":content.len()}));
    }
    files.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    let issue = source.as_ref().err().map(|error| {
        json!({
            "code": if bundle.is_file() { "corrupt" } else { "missing" },
            "asset": "sources.zip",
            "message": error.to_string(),
            "recovery": "源码包故障不代表引擎不受支持。binaryAvailable=true 时，继续用 try_builtin_adapter 验证兼容性，并以 copy_adapter 复用固定解析器；恢复源码包后可读取结构参考，新增逻辑使用 Python。",
        })
    });
    let limitations = [
        "仅提供已解包脚本的提取、回填和复提校验；资源包的解包/重打包、运行时编码补丁、启动代理及字体支持需要由适配器实现并验证。",
        knowledge.encoding_limit,
        "生成适配器的 probe 只获得最多 65536 字节文件头，必须由 Python 按签名、长度和版本识别；调用桥禁止直接使用整文件解析器执行 probe。",
        "解析器源码仅供了解格式；发行包不含 C# 编译器，需要修改的适配逻辑使用 Python，固定解析器通过预编译组件调用。",
        knowledge.format_limit,
    ];
    let guidance = knowledge.guidance(&request.game_directory, state, cancellation)?;
    let catalog = builtin_catalog()
        .into_iter()
        .find(|format| format["format"] == key)
        .unwrap();
    let usage = format!(
        "在 src/adapter.py 实现协议入口。from tools.gamel10n_host import parser, write_response；parser(request, '{key}') 调用固定解析器并返回响应字典。"
    ) + "先解包到独立工作目录，再传入该目录及相对 resourceFiles；build 的 outputDirectory 必须与 sourceDirectory 分开，随后按已确认的加载规则重封包或生成增量覆盖包，声明所有最终输出。"
        + "登记当前安装的共享解析工具，由预编译宿主通过进程协议调用，不复制到项目。解析器不支持的逻辑使用 Python 实现。"
        + "最终响应用 write_response(request, response) 写入 responseFile；诊断写 stderr。probe 由入口独立实现，不能用整文件解析器猜测截断输入。";
    let example = format!(
        "from tools.gamel10n_host import parser, write_response\n# Implement bounded probe separately; this full parser handles extract/build/validate.\nresponse = parser(request, \"{key}\", sourceDirectory=unpacked_scripts_directory,\n                  resourceFiles=script_relative_paths, responseFile=None)\n# Build also needs outputDirectory and translationsFile (or translations).\n# Repack into the game's resource format and return final resource paths before write_response."
    );
    Ok(json!({
        "format": key,
        "name": format.name,
        "parserType": parser_type,
        "upstreamCommit": "c173e4d6aa73090fef9da66229a1eee06eed675f",
        "extensions": catalog["extensions"],
        "companionFileNames": catalog["companions"],
        "operations": ["extract", "build", "validate"],
        "binaryAvailable": binary.is_file(),
        "sourceAvailable": source.is_ok(),
        "sourceBundleIssue": issue,
        "sourceFiles": files,
        "limitations": limitations,
        "usage": usage,
        "example": example,
        "engineGuidance": guidance,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn bitmap_font_sampler_selects_verified_inputs_and_prefers_the_adapter() {
        let mut probe: crate::protocol::ProbeResult = serde_json::from_value(json!({
            "engineId":"fixture","adapterId":"fixture","adapterVersion":"1","description":"fixture",
            "requiredFiles":["dialogue","atlas"], "buildHints":{"fontArchive":"outside"}
        }))
        .unwrap();
        let mut files: BTreeMap<_, _> = [
            "src/font_atlas_patch.py",
            "src/png_atlas.py",
            "tools/NotoSansSC.ttf",
        ]
        .map(|name| (name.to_owned(), String::new()))
        .into();
        assert!(bitmap_font_sampler(&files, &probe).is_none());
        probe
            .build_hints
            .insert("fontArchive".into(), json!("atlas"));
        let registered = bitmap_font_sampler(&files, &probe).unwrap();
        assert!(registered.bridge.is_some());
        assert_eq!(registered.resources, ["atlas"]);
        files.remove("src/png_atlas.py");
        assert!(bitmap_font_sampler(&files, &probe).is_none());
        files.insert("src/png_atlas.py".into(), String::new());
        files.insert("src/bitmap_font_samples.py".into(), String::new());
        let supplied = bitmap_font_sampler(&files, &probe).unwrap();
        assert!(supplied.bridge.is_none());
        assert_eq!(supplied.resources, probe.required_files);
    }

    #[test]
    fn kaguya_inspects_only_discovered_samples_and_neighbor_libraries() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("script")).unwrap();
        fs::write(
            root.path().join("script/message.dat"),
            b"[SCR-MESSAGE]ver4.0",
        )
        .unwrap();
        fs::write(root.path().join("Graphics.dll"), b"unknown runtime").unwrap();
        fs::create_dir_all(root.path().join("unrelated")).unwrap();
        fs::write(
            root.path().join("unrelated/Graphics.dll"),
            b"must not inspect",
        )
        .unwrap();
        let mut state = Session::default();
        state.extra.insert(
            "builtinDiscovery".into(),
            json!({"candidates":[{"format":"Kaguya","sampleFiles":["script/message.dat"]}]}),
        );
        let result =
            parser_reference::kaguya_inspection(root.path(), &state, &CancellationToken::new())
                .unwrap();
        assert_eq!(result["status"], "message40-only");
        assert_eq!(result["graphicsLibraries"].as_array().unwrap().len(), 1);
        assert_eq!(result["graphicsLibraries"][0]["path"], "Graphics.dll");
        assert_eq!(result["knownRuntime"], Value::Null);
        assert_eq!(
            fs::read(root.path().join("Graphics.dll")).unwrap(),
            b"unknown runtime"
        );
    }

    #[test]
    fn archive_component_specs_match_catalog_and_bound_only_in_memory_archives() {
        let mut catalog_ids = BTreeSet::new();
        for entry in engine_components() {
            let id = entry["id"].as_str().unwrap();
            assert!(
                catalog_ids.insert(id.to_owned()),
                "duplicate archive component {id}"
            );
        }
        let mut spec_ids = BTreeSet::new();
        for spec in ARCHIVE_COMPONENT_SPECS {
            assert!(
                spec_ids.insert(spec.id.to_owned()),
                "duplicate archive component spec {}",
                spec.id
            );
        }
        assert_eq!(catalog_ids, spec_ids);
        let rpa = archive_component_spec("archive.rpa3").unwrap();
        assert_eq!(rpa.max_input_bytes, None);
        assert_eq!(rpa.required_filter, None);
        let xp3 = archive_component_spec("archive.xp3").unwrap();
        assert_eq!(xp3.max_input_bytes, Some(512 << 20));
        assert_eq!(xp3.required_filter.map(|(value, _)| value), Some("none"));
        let kif = archive_component_spec("archive.kif").unwrap();
        assert_eq!(kif.extra_inputs.len(), 1);
        assert_eq!(kif.extra_inputs[0].arg, "keyExecutable");
        let whale = archive_component_spec("archive.whale-dat").unwrap();
        assert_eq!(whale.extra_inputs.len(), 1);
        assert_eq!(whale.extra_inputs[0].arg, "filenameManifest");
    }

    #[test]
    fn template_composition_covers_catalog_and_preserves_entry_contracts() {
        let adapters = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(crate::service::ADAPTERS_DIR);
        let mut ids = BTreeSet::new();
        for template in template_catalog() {
            let id = template["id"].as_str().unwrap();
            assert!(ids.insert(id.to_owned()), "duplicate template {id}");
            let composition =
                template_composition(id).unwrap_or_else(|| panic!("missing spec for {id}"));
            assert!(!composition.module.is_empty());
            for path in composition.component_files {
                assert!(adapters.join(path).is_file(), "{id}: missing {path}");
            }
        }
        for template in ARCHIVE_TEMPLATES {
            let entry = format!("{}.py", template.source_module.replace('.', "/"));
            assert!(template.component_files.contains(&entry.as_str()), "{entry}");
        }
        let check_entry = |id: &str, expected: &str| {
            let composition = template_composition(id).unwrap();
            let args = if composition.pass_template_id_to_main {
                format!("{id:?}")
            } else {
                String::new()
            };
            let entry = format!(
                "import sys\nfrom tools.{} import main\nsys.exit(main({args}))\n",
                composition.module
            );
            assert_eq!(entry, expected, "entry mismatch for {id}");
        };
        check_entry(
            "loose-renpy",
            "import sys\nfrom tools.script_template import main\nsys.exit(main())\n",
        );
        check_entry(
            "rpa3-renpy-rpyc",
            "import sys\nfrom tools.renpy_rpyc_adapter import main\nsys.exit(main())\n",
        );
        check_entry(
            "renpy-mixed",
            "import sys\nfrom tools.renpy_mixed_adapter import main\nsys.exit(main())\n",
        );
        check_entry(
            "qlie-pack31-imos",
            "import sys\nfrom tools.qlie_pack_adapter import main\nsys.exit(main(\"qlie-pack31-imos\"))\n",
        );
        assert_eq!(
            template_composition("xp3-kirikiri-ks")
                .unwrap()
                .required_filter
                .map(|(value, _)| value),
            Some("none")
        );
    }

    #[test]
    fn shared_format_and_sample_specs_preserve_engine_policies() {
        let root = tempfile::tempdir().unwrap();
        let ystb = root.path().join("scene.ybn");
        let other = root.path().join("other.ybn");
        fs::write(&ystb, b"YSTB\x00\x00").unwrap();
        fs::write(&other, b"YSCM\x00\x00").unwrap();
        assert_eq!(
            companion_requirement("Softpal", &other).unwrap(),
            CompanionRequirement::Required
        );
        assert_eq!(
            companion_requirement("Yuris", &ystb).unwrap(),
            CompanionRequirement::Required
        );
        assert_eq!(
            companion_requirement("Yuris", &other).unwrap(),
            CompanionRequirement::Skip
        );
        assert_eq!(
            companion_requirement("Renpy", &other).unwrap(),
            CompanionRequirement::Optional
        );

        let retry = archive_member_retry_spec("root.PFS").unwrap();
        assert_eq!(retry.format, "ArtemisAst");
        assert_eq!(retry.fixture_file, "fixture.pfs");
        assert_eq!((retry.member_name)("scene.AST:block:42"), Some("scene.AST"));
        assert_eq!((retry.member_name)("scene.txt:block:42"), None);
        assert_eq!((retry.member_name)("scene.ast:42"), None);
        assert!(archive_member_retry_spec("archive.rpa").is_none());

        assert!(archive_sample_spec("CatSystem").scan_sibling_executables);
        assert_eq!(
            archive_sample_spec("ArtemisAst").fallback_sample_name,
            "sample.ast"
        );
        assert_eq!(
            archive_sample_spec("eagls-script").sample_component,
            Some("eagls-script")
        );
        assert_eq!(
            archive_sample_spec("willplus-wsc").sample_component,
            Some("willplus-wsc")
        );
        for version in [466, 474, 481, 482, 487] {
            assert!(
                archive_sample_next_action("Yuris", &json!({"version":version}), true)
                    .unwrap()
                    .contains("archive.ypf")
            );
        }
        assert!(archive_sample_next_action("Yuris", &json!({"version":500}), true).is_none());
        assert!(
            archive_sample_next_action("Yuris", &json!({"keyExecutable": "game.exe"}), false)
                .is_none()
        );
        assert!(
            archive_sample_next_action("CatSystem", &json!({"keyExecutable": "game.exe"}), false)
                .unwrap()
                .contains("archive.kif")
        );
        let (path, content) = parser_reference::knowledge("Renpy")
            .reference
            .expect("renpy runtime reference");
        assert_eq!(path, "reference/Renpy_runtime.md");
        assert!(content.contains("force_archives"));
        let (path, content) = parser_reference::knowledge("Ethornell")
            .reference
            .expect("BGI runtime reference");
        assert_eq!(path, "reference/Ethornell_runtime.md");
        assert!(content.contains("PROFILE_VNTEXTPATCH"));
        assert!(
            archive_sample_next_action("Ethornell", &json!({"version":2}), true)
                .unwrap()
                .contains(path)
        );
    }
}
