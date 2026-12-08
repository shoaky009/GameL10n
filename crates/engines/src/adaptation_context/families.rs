//! Bounded recognition rules and sample descriptions supplied by engine families.
use super::{diagnostic, kirikiri, priority, warn};
use crate::{EngineError, discovery::resolve_relative};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::Read,
    path::Path,
};

struct Signature {
    magic: &'static [u8],
    format: &'static str,
    detail: &'static str,
    container: bool,
    compiled: bool,
}

impl Signature {
    fn matches(&self, head: &[u8]) -> bool {
        head.starts_with(self.magic)
    }
}

// Higher-confidence leading signatures retain precedence over footer matches.
const SIGNATURES: &[Signature] = &[
    Signature {
        magic: b"XP3\r\n \n\x1a\x8bg\x01",
        format: "KirikiriKs",
        detail: "文件头匹配 XP3 签名（58 50 33 0D 0A 20 0A 1A 8B 67 01）",
        container: true,
        compiled: false,
    },
    Signature {
        magic: b"RPA-2.0 ",
        format: "Renpy",
        detail: "文件头匹配 RPA-2.0／RPA-3.0 封包签名",
        container: true,
        compiled: false,
    },
    Signature {
        magic: b"RPA-3.0 ",
        format: "Renpy",
        detail: "文件头匹配 RPA-2.0／RPA-3.0 封包签名",
        container: true,
        compiled: false,
    },
    Signature {
        magic: b"ARC-3.0 ",
        format: "Renpy",
        detail: "文件头匹配 ARC-3.0 封包签名",
        container: true,
        compiled: false,
    },
    Signature {
        magic: b"RENPY RPC2",
        format: "Renpy",
        detail: "文件头匹配 RPYC2；可通过固定模板验证编译脚本文本回填，无需反编译源码",
        container: false,
        compiled: true,
    },
];

pub(super) struct ExtensionHint {
    pub extension: &'static str,
    pub format: &'static str,
    pub detail: &'static str,
    pub container: bool,
    pub compiled: bool,
}

pub(super) const EXTENSION_HINTS: &[ExtensionHint] = &[
    ExtensionHint {
        extension: "xp3",
        format: "KirikiriKs",
        detail: "只有 .xp3 后缀线索，未确认 XP3 签名",
        container: true,
        compiled: false,
    },
    ExtensionHint {
        extension: "rpa",
        format: "Renpy",
        detail: "只有 .rpa 后缀线索，未确认 RPA 签名",
        container: true,
        compiled: false,
    },
    ExtensionHint {
        extension: "rpyc",
        format: "Renpy",
        detail: ".rpyc 编译脚本后缀；需确认是否为固定流程支持的 RPYC2",
        container: false,
        compiled: true,
    },
];

pub(super) fn wants_file(name: &str, ext: &str) -> bool {
    matches!(ext, "swf" | "ain")
        || component_sample_extensions().any(|extension| extension == ext)
        || component_sample_names().any(|known| known.eq_ignore_ascii_case(name))
        || name == "scpack.idx"
        || name.rsplit_once(".pfs.").is_some_and(|(_, suffix)| {
            suffix.len() == 3 && suffix.bytes().all(|byte| byte.is_ascii_digit())
        })
}

pub(super) const CONTAINER_EXTENSIONS: &[&str] = &[
    "xp3", "rpa", "rpyc", "pack", "pak", "arc", "ypf", "int", "pfs",
];

pub(crate) fn coverage_extensions() -> BTreeSet<&'static str> {
    crate::vntextpatch::BUILTIN_FORMATS
        .iter()
        .flat_map(|format| format.extensions.iter().copied())
        .filter(|extension| !matches!(*extension, "" | "txt" | "bin" | "dat" | "map"))
        .chain(CONTAINER_EXTENSIONS.iter().copied())
        .chain(["rpym", "rpymc", "scn", "pck"])
        .collect()
}

pub(crate) fn uncovered_script_name(path: &str) -> bool {
    // Ren'Py source outside the supported dialogue-script suffixes.
    path.to_lowercase().ends_with("_ren.py")
}

struct CapabilityHint {
    format: &'static str,
    applies: fn(bool, bool) -> bool,
    text: &'static str,
}
const CAPABILITY_HINTS: &[CapabilityHint] = &[
    CapabilityHint {
        format: "KirikiriKs",
        applies: |container, _| container,
        text: "待确认包内脚本：KS／SOC／TJS 使用对应内置解析器；PSB SCN 使用 kirikiri-scn-text 组件。封包或过滤器失败不代表脚本解析器不可用。",
    },
    CapabilityHint {
        format: "Renpy",
        applies: |container, compiled| container || compiled,
        text: "待确认：源码／编译脚本与加载顺序；RPYC2 可走固定模板，未知槽、对象结构或混用资源仍需调查。",
    },
];

pub(super) fn capability_hints(
    format: &str,
    container: bool,
    compiled: bool,
) -> impl Iterator<Item = &'static str> {
    CAPABILITY_HINTS
        .iter()
        .filter(move |hint| hint.format == format && (hint.applies)(container, compiled))
        .map(|hint| hint.text)
}

struct DirectoryLayout {
    report_key: &'static str,
    knowledge_key: &'static str,
    inspect: fn(&Path, &[String]) -> Option<Value>,
}

const DIRECTORY_LAYOUTS: &[DirectoryLayout] = &[DirectoryLayout {
    report_key: "tyranoScript",
    knowledge_key: "TyranoScript",
    inspect: tyrano_layout,
}];

pub(super) fn layout_evidence(
    root: &Path,
    files: &[String],
) -> impl Iterator<Item = (&'static str, Value)> {
    DIRECTORY_LAYOUTS
        .iter()
        .filter_map(move |layout| Some((layout.report_key, (layout.inspect)(root, files)?)))
}

pub(super) fn layout_knowledge_keys(report: &Value) -> impl Iterator<Item = &'static str> {
    DIRECTORY_LAYOUTS
        .iter()
        .filter(move |layout| report[layout.report_key].is_object())
        .map(|layout| layout.knowledge_key)
}

fn tyrano_layout(root: &Path, files: &[String]) -> Option<Value> {
    let tyrano = crate::tyrano::TyranoData::from_resources(root, files);
    (!tyrano.directories.is_empty()).then(|| json!({"dataDirectories":tyrano.directories,"evidence":"相邻的 tyrano/tyrano.js 和 tyrano/plugins/kag/kag.js。按 TyranoScript 检查 data/scenario 剧本的实际编码和标签，区分对白、插件示例和脚本注释。"}))
}

struct FileSample<'a> {
    path: &'a str,
    extension: &'a str,
    head: &'a [u8],
}

#[derive(Clone, Copy)]
enum Claim {
    None,
    Always,
    Retained,
}

struct SampleRule {
    component_extensions: &'static [&'static str],
    component_names: &'static [&'static str],
    matches: fn(&FileSample<'_>) -> bool,
    limit: usize,
    claim: Claim,
    terminal: bool,
    describe: fn(&[String], &mut SupplementalReport),
}

// Supplementary observations are emitted in deterministic order. The archive
// and format tables below can contribute independently to the same resource.
const SAMPLE_RULES: &[SampleRule] = &[
    SampleRule {
        component_extensions: &[],
        component_names: &[kirikiri::DIALOGUE_FONT_FILE_NAME],
        matches: |s| kirikiri::is_dialogue_font_sample(s.path, s.head),
        limit: usize::MAX,
        claim: Claim::None,
        terminal: false,
        describe: |samples, report| report.components.extend(
            samples.iter().map(|path| kirikiri::describe_dialogue_font_sample(path)),
        ),
    },
    SampleRule {
        component_extensions: &["scn", "psb"],
        component_names: &[],
        matches: |s| s.head.starts_with(b"PSB\0"),
        limit: 2,
        claim: Claim::Always,
        terminal: true,
        describe: describe_scn,
    },
    SampleRule {
        component_extensions: &[],
        component_names: &[],
        matches: |s| {
            [
                b"NEKOPACK4A".as_slice(),
                b"NEKOPACK4S",
                b"NEKOSDK_ADVSCRIPT2",
            ]
            .iter()
            .any(|magic| s.head.starts_with(magic))
        },
        limit: usize::MAX,
        claim: Claim::Always,
        terminal: false,
        describe: describe_neko,
    },
    SampleRule {
        component_extensions: &[],
        component_names: &[],
        matches: |s| {
            s.extension == "swf"
                && s.head.len() >= 8
                && s.head[3] >= 8
                && matches!(&s.head[..3], b"FWS" | b"CWS")
        },
        limit: 4,
        claim: Claim::None,
        terminal: false,
        describe: describe_flash,
    },
    SampleRule {
        component_extensions: &[],
        component_names: &[],
        matches: |s| s.extension == "ain" && s.head.starts_with(b"AI2\0"),
        limit: 4,
        claim: Claim::None,
        terminal: false,
        describe: describe_ain,
    },
    SampleRule {
        component_extensions: &[],
        component_names: &[],
        matches: |s| s.head.starts_with(b"pf8"),
        limit: 2,
        claim: Claim::None,
        terminal: false,
        describe: |samples, report| {
            report.fields.insert("pfsArchives".into(), json!(samples));
        },
    },
    SampleRule {
        component_extensions: &[],
        component_names: &[],
        matches: |s| s.head.starts_with(b"BSScript Rev.6\0"),
        limit: 4,
        claim: Claim::Always,
        terminal: false,
        describe: describe_bsscript,
    },
    SampleRule {
        component_extensions: &["txt"],
        component_names: &[],
        matches: |s| s.head.starts_with(b"NEKOSDK_ADVSCRIPT2\0"),
        limit: 4,
        claim: Claim::None,
        terminal: false,
        describe: describe_nekosdk,
    },
    SampleRule {
        component_extensions: &["mes"],
        component_names: &[],
        matches: |s| s.extension == "mes" && ai5v_dictionary_header(s.head),
        limit: 2,
        claim: Claim::None,
        terminal: false,
        describe: describe_ai5v,
    },
    SampleRule {
        component_extensions: &[],
        component_names: &[],
        matches: |s| s.extension == "dat" && whale_dat_header(s.head),
        limit: 4,
        claim: Claim::Retained,
        terminal: false,
        describe: describe_whale,
    },
    SampleRule {
        component_extensions: &["script"],
        component_names: &[],
        matches: |s| {
            s.extension == "script"
                && !s.head.is_empty()
                && !s.head.contains(&0)
                && Path::new(s.path)
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .is_some_and(|stem| {
                        stem.len() == 16 && stem.bytes().all(|byte| byte.is_ascii_hexdigit())
                    })
        },
        limit: 2,
        claim: Claim::None,
        terminal: false,
        describe: describe_whale_script,
    },
];

pub(super) fn component_sample_extensions() -> impl Iterator<Item = &'static str> {
    SAMPLE_RULES
        .iter()
        .flat_map(|rule| rule.component_extensions.iter().copied())
}

pub(super) fn component_sample_names() -> impl Iterator<Item = &'static str> {
    SAMPLE_RULES
        .iter()
        .flat_map(|rule| rule.component_names.iter().copied())
}

struct ArchiveRule {
    format: &'static str,
    matches: fn(&FileSample<'_>) -> bool,
}

const ARCHIVE_RULES: &[ArchiveRule] = &[
    ArchiveRule {
        format: "Ethornell",
        matches: |s| s.head.starts_with(b"PackFile    ") || s.head.starts_with(b"BURIKO ARC20"),
    },
    ArchiveRule {
        format: "CatSystem",
        matches: |s| s.head.starts_with(b"KIF\0"),
    },
    ArchiveRule {
        format: "Yuris",
        matches: |s| {
            s.head.starts_with(b"YPF\0")
                && crate::adaptation_assets::YPF_VERSIONS
                    .iter()
                    .any(|v| s.head.get(4..8) == Some(&v.to_le_bytes()))
        },
    },
    ArchiveRule {
        format: "willplus-wsc",
        matches: |s| s.extension == "arc" && will_wsc_directory(s.head),
    },
    ArchiveRule {
        format: "NekoSDK",
        matches: |s| s.head.starts_with(b"NEKOPACK4A"),
    },
];

pub(crate) struct ArchiveSample<'a> {
    pub format: &'a str,
    pub archive: &'a str,
    pub index: Option<&'a str>,
}

type ArchiveSampleReader = for<'a> fn(&'a Value, &mut Vec<ArchiveSample<'a>>);

const ARCHIVE_SAMPLE_READERS: &[ArchiveSampleReader] = &[
    read_eagls_samples,
    read_artemis_samples,
    read_script_archives,
];

pub(crate) fn archive_samples(report: &Value) -> Vec<ArchiveSample<'_>> {
    let mut candidates = Vec::new();
    for read in ARCHIVE_SAMPLE_READERS {
        read(report, &mut candidates);
    }
    candidates
}

fn read_eagls_samples<'a>(report: &'a Value, result: &mut Vec<ArchiveSample<'a>>) {
    let candidate = report["candidates"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|candidate| candidate["format"] == "Eagls");
    result.extend(
        candidate
            .into_iter()
            .flat_map(|candidate| candidate["archivePairs"].as_array().into_iter().flatten())
            .filter_map(|pair| {
                Some(ArchiveSample {
                    format: "eagls-script",
                    archive: pair["archive"].as_str()?,
                    index: Some(pair["index"].as_str()?),
                })
            }),
    );
}

fn read_artemis_samples<'a>(report: &'a Value, result: &mut Vec<ArchiveSample<'a>>) {
    result.extend(
        report["pfsArchives"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|archive| {
                Some(ArchiveSample {
                    format: "ArtemisAst",
                    archive: archive.as_str()?,
                    index: None,
                })
            }),
    );
}

fn read_script_archives<'a>(report: &'a Value, result: &mut Vec<ArchiveSample<'a>>) {
    result.extend(
        report["scriptArchives"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|candidate| {
                Some(ArchiveSample {
                    format: candidate["format"].as_str()?,
                    archive: candidate["archive"].as_str()?,
                    index: None,
                })
            }),
    );
}

struct DirectoryRule {
    inspect: fn(&Path, &[String], bool, &mut SupplementalReport, &mut Vec<String>, &mut bool),
}

const DIRECTORY_RULES_BEFORE_SAMPLES: &[DirectoryRule] = &[DirectoryRule {
    inspect: |_, files, _, report, _, _| describe_eagls(files, report),
}];
const DIRECTORY_RULES_AFTER_SAMPLES: &[DirectoryRule] = &[DirectoryRule {
    inspect: |root, _, selected, report, warnings, partial| {
        describe_siglus(root, selected, report, warnings, partial)
    },
}];

#[derive(Default)]
pub(super) struct SupplementalReport {
    pub(super) candidates: Vec<Value>,
    pub(super) components: Vec<Value>,
    pub(super) fields: BTreeMap<String, Value>,
}

pub(super) struct Samples {
    retained: Vec<Vec<String>>,
    archives: Vec<(bool, Value)>,
}

impl Default for Samples {
    fn default() -> Self {
        Self {
            retained: vec![Vec::new(); SAMPLE_RULES.len()],
            archives: Vec::new(),
        }
    }
}

impl Samples {
    /// Returns whether the path is identified, and whether its signature must
    /// be excluded from ordinary native parser recognition.
    pub(super) fn observe(&mut self, path: &str, extension: &str, head: &[u8]) -> (bool, bool) {
        let sample = FileSample {
            path,
            extension,
            head,
        };
        let archive_format = crate::adaptation_assets::archive_index_format(head).or_else(|| {
            ARCHIVE_RULES
                .iter()
                .find(|rule| (rule.matches)(&sample))
                .map(|rule| rule.format)
        });
        if let Some(format) = archive_format {
            let hint = crate::adaptation_assets::archive_has_script_hint(format, head);
            self.archives
                .push((hint, json!({"format":format,"archive":path})));
        }
        let mut identified = false;
        for (rule, samples) in SAMPLE_RULES.iter().zip(&mut self.retained) {
            if !(rule.matches)(&sample) {
                continue;
            }
            let retained = samples.len() < rule.limit;
            if retained {
                samples.push(path.to_owned());
            }
            identified |= matches!(rule.claim, Claim::Always)
                || retained && matches!(rule.claim, Claim::Retained);
            if rule.terminal {
                return (identified, true);
            }
        }
        (identified, false)
    }

    pub(super) fn finish(
        self,
        root: &Path,
        files: &[String],
        selected: bool,
        report: &mut SupplementalReport,
        warnings: &mut Vec<String>,
        partial: &mut bool,
    ) {
        for rule in DIRECTORY_RULES_BEFORE_SAMPLES {
            (rule.inspect)(root, files, selected, report, warnings, partial);
        }
        for (rule, samples) in SAMPLE_RULES.iter().zip(&self.retained) {
            (rule.describe)(samples, report);
        }
        for rule in DIRECTORY_RULES_AFTER_SAMPLES {
            (rule.inspect)(root, files, selected, report, warnings, partial);
        }
        let mut archives = self.archives;
        archives.sort_by_key(|(hint, _)| !hint);
        report.fields.insert(
            "scriptArchives".into(),
            json!(
                archives
                    .into_iter()
                    .take(12)
                    .map(|(_, archive)| archive)
                    .collect::<Vec<_>>()
            ),
        );
    }
}

fn ai5v_dictionary_header(head: &[u8]) -> bool {
    let Some(size) = head.first_chunk::<2>().map(|raw| u16::from_le_bytes(*raw)) else {
        return false;
    };
    let size = usize::from(size);
    if !(4..=258).contains(&size) || size % 2 != 0 {
        return false;
    }
    head.get(2..size).is_some_and(|dictionary| {
        dictionary.chunks_exact(2).all(|pair| {
            matches!(pair[0], 0x81..=0x9f | 0xe0..=0xfc)
                && matches!(pair[1], 0x40..=0x7e | 0x80..=0xfc)
        })
    })
}

fn whale_dat_header(head: &[u8]) -> bool {
    let Some(count) = head
        .first_chunk::<4>()
        .map(|raw| u32::from_le_bytes(*raw) ^ 0x26ac_a46e)
    else {
        return false;
    };
    (1..=10_000).contains(&count) && head.len() >= 25 && (head[12] ^ head[4]) <= 2
}

fn will_wsc_directory(head: &[u8]) -> bool {
    let Some((count, directory)) = head.split_first_chunk::<4>() else {
        return false;
    };
    let groups = u32::from_le_bytes(*count) as usize;
    (1..=255).contains(&groups)
        && directory.chunks_exact(12).take(groups).any(|row| {
            row[..4].eq_ignore_ascii_case(b"WSC\0")
                && row[4..8] != [0; 4]
                && u32::from_le_bytes([row[8], row[9], row[10], row[11]]) as usize
                    >= 4 + groups * 12
        })
}

pub(crate) const BSSCRIPT_GUIDANCE: &str = concat!(
    "BSScript Rev.6 不是 Bishop GSC 或 KaGuYa 的同一脚本格式，不能按厂商或可见日文直接套解析器。",
    "先确认头部各段边界、字符串偏移表与池；已有读写和原字节往返结论时直接复用，继续按指令引用区分对白、名称、选择项与资源路径。",
    "严格 CP932 无法编码简体中文是预期限制；用 inspect_pe_imports 查询实际字体/编码导入和候选调用位置，再确认字节遍历、字符范围及字形路径。",
    "可检查 cp932-glyph-map 组件，但须验证当前引擎的可用码位和字体映射，不能仅改成 CP936 或把尚未实现的环节判为不支持。"
);

pub(crate) const QLIE_FILEPACK_FOOTER_BYTES: usize = 28;

pub(crate) fn filepack_version(tail: &[u8]) -> Option<&str> {
    let signature = tail
        .get(tail.len().checked_sub(QLIE_FILEPACK_FOOTER_BYTES)?..)?
        .get(..16)?;
    let version = signature
        .strip_prefix(b"FilePackVer")?
        .strip_suffix(b"\0\0")?;
    if version.len() == 3
        && version[0].is_ascii_digit()
        && version[1] == b'.'
        && version[2].is_ascii_digit()
    {
        std::str::from_utf8(version).ok()
    } else {
        None
    }
}

pub(super) fn identify(head: &[u8], tail: &[u8]) -> Option<(&'static str, String, bool, bool)> {
    if let Some(signature) = SIGNATURES.iter().find(|signature| signature.matches(head)) {
        return Some((
            signature.format,
            signature.detail.into(),
            signature.container,
            signature.compiled,
        ));
    }
    if let Some(version) = filepack_version(tail) {
        return Some((
            "Qlie",
            format!("文件末尾 -28 字节处匹配 FilePackVer{version}"),
            true,
            false,
        ));
    }
    let signatures: &[(&[u8], &str, &str, bool, usize)] = &[
        (
            b"MajiroArcV1.000\0",
            "Majiro",
            "文件头匹配 MajiroArc 封包签名",
            true,
            0,
        ),
        (
            b"MajiroArcV2.000\0",
            "Majiro",
            "文件头匹配 MajiroArc 封包签名",
            true,
            0,
        ),
        (
            b"MajiroArcV3.000\0",
            "Majiro",
            "文件头匹配 MajiroArc 封包签名",
            true,
            0,
        ),
        (b"YPF\0", "Yuris", "文件头匹配 YPF 封包签名", true, 8),
        (b"KIF\0", "CatSystem", "文件头匹配 KIF 封包签名", true, 8),
        (
            b"PackFile    ",
            "Ethornell",
            "文件头匹配 PackFile 封包签名",
            true,
            0,
        ),
        (
            b"BURIKO ARC20",
            "Ethornell",
            "文件头匹配 BURIKO ARC20 封包签名",
            true,
            0,
        ),
        (
            b"CatScene",
            "CatSystem",
            "文件头匹配 CatScene 脚本签名",
            false,
            0,
        ),
        (
            b"[SCR-MESSAGE]ver4.0",
            "Kaguya",
            "文件头匹配 [SCR-MESSAGE]ver4.0 消息表签名",
            false,
            0,
        ),
        (
            b"BurikoCompiledScriptVer1.00\0",
            "Ethornell",
            "文件头匹配 BurikoCompiledScriptVer1.00 脚本签名",
            false,
            0,
        ),
        (
            b"TJS2100\0",
            "KirikiriTjs",
            "文件头匹配 TJS2100 编译脚本签名",
            false,
            0,
        ),
        (
            b"MajiroObjV1.000\0",
            "Majiro",
            "文件头匹配 MajiroObj 脚本签名",
            false,
            0,
        ),
        (
            b"MajiroObjX1.000\0",
            "Majiro",
            "文件头匹配 MajiroObj 脚本签名",
            false,
            0,
        ),
        (
            b"SHSysSC\0",
            "ShSystem",
            "文件头匹配 SHSysSC 脚本签名",
            false,
            0,
        ),
        (
            b"ASB\0\0",
            "ArtemisAsb",
            "文件头匹配 ASB 脚本签名",
            false,
            9,
        ),
        (
            b"SYS4",
            "Age",
            "文件头匹配 ArcGameEngine SYS4 签名（不是 System4 AIN）",
            false,
            8,
        ),
        (
            b"YSTB",
            "Yuris",
            "文件头匹配 YU-RIS YSTB／YSCF 脚本签名",
            false,
            8,
        ),
        (
            b"YSCF",
            "Yuris",
            "文件头匹配 YU-RIS YSTB／YSCF 脚本签名",
            false,
            8,
        ),
    ];
    signatures
        .iter()
        .find(|(signature, _, _, _, minimum)| head.len() >= *minimum && head.starts_with(signature))
        .map(|(_, key, detail, container, _)| (*key, (*detail).into(), *container, false))
}

fn describe_neko(samples: &[String], report: &mut SupplementalReport) {
    if samples.is_empty() {
        return;
    }
    let mut samples = samples.to_vec();
    samples.sort_by_key(|path| (priority(path), path.to_lowercase()));
    samples.truncate(4);
    report.candidates.insert(0,json!({"format":"NekoSDK","adapterId":"reference.nekosdk","name":"NekoSDK / NEKOPACK4 / ADVSCRIPT2","evidenceKind":"format-signature",
            "evidence":["文件头匹配 NEKOPACK4A/S 或 NEKOSDK_ADVSCRIPT2。复用首轮 archive.nekopack4a 成员试验或对完整成员试用 nekosdk-script。"],"sampleFiles":samples,
            "scriptComponent":"nekosdk-script",
            "missingCapabilities":["NEKOPACK4A 脚本可用 nekopack4a-advscript2 模板按记录读写。选项、界面资源和译文显示须分别确认。"]}));
}
fn describe_flash(samples: &[String], report: &mut SupplementalReport) {
    report.fields.insert("flashMovies".into(), json!(samples));
    if samples.is_empty() {
        return;
    }
    let template = crate::adaptation_assets::FLASH_POOL_TEMPLATE;
    report.candidates.push(json!({"format":"FlashAvm1","adapterId":format!("template.{template}"),"name":"Flash SWF",
            "evidenceKind":"movie-container","sampleFiles":samples,"scriptComponent":"flash-avm1",
            "evidence":["FWS/CWS 文件头，仅为容器线索。按顶层动作及常量池确认 AVM1 文本。"],
            "template":template,"missingCapabilities":["嵌套影片、独立界面和中文运行显示需核对。"]}));
}
fn describe_ain(samples: &[String], report: &mut SupplementalReport) {
    report.fields.insert("ainScripts".into(), json!(samples));
    if samples.is_empty() {
        return;
    }
    let template = crate::adaptation_assets::SYSTEM4_AIN_TEMPLATE;
    report.candidates.push(
        json!({"format":"System4Ain","adapterId":format!("template.{template}"),
            "name":"AliceSoft System4 AIN","evidenceKind":"script-signature","sampleFiles":samples,
            "evidence":[".ain 文件头匹配 AI2，按解压后的 VERS、CODE 和 MSG1 表确认布局。"],
            "scriptComponent":"system4-ain","template":template,
            "missingCapabilities":["核对独立界面文字、EX 和字库及游戏内显示。"]}),
    );
}
fn describe_bsscript(samples: &[String], report: &mut SupplementalReport) {
    if samples.is_empty() {
        return;
    }
    report.candidates.insert(0,json!({"format":"BSScriptRev6","adapterId":"reference.bsscript-rev6","name":"BSScript Rev.6","evidenceKind":"script-signature",
            "evidence":["文件头匹配 BSScript Rev.6；这是格式线索，尚未内置完整适配器。",BSSCRIPT_GUIDANCE],"sampleFiles":samples,"missingCapabilities":["指令引用分类、变长回填和中文运行支持仍需验证。"]}));
}
fn describe_whale(samples: &[String], report: &mut SupplementalReport) {
    if samples.is_empty() {
        return;
    }
    report.candidates.insert(0,json!({"format":"Whale","adapterId":"reference.whale","name":"Whale DAT v2",
            "evidenceKind":"container-header","evidence":["DAT 的成员计数与首项类型符合 CRC64 索引布局，请用 archive.whale-dat 验证索引。"],
            "sampleFiles":samples,"archiveComponent":"archive.whale-dat","scriptComponent":"whale-script",
            "missingCapabilities":["用确认的原始 gameTitle 试解压脚本。提取产生的 filenameManifest 可用于后续资产封包哈希匹配。"]}));
}
fn describe_scn(samples: &[String], report: &mut SupplementalReport) {
    if samples.is_empty() {
        return;
    }
    report.components.push(
            json!({"id":"kirikiri-scn-text","sampleFiles":samples,
            "evidence":"文件头匹配 PSB；仅是格式线索，不能证明全文已解密或 SCN 布局受支持。",
            "inspectCall":{"tool":"inspect_adapter_component","arguments":{"id":"kirikiri-scn-text"}},
            "nextAction":"先复用组件检查已解密、无资源的 PSB v2/v3 SCN，再定位过滤器或布局缺口；不要重新实现 PSB 字符串池和偏移表。"}),
        );
}
fn describe_nekosdk(samples: &[String], report: &mut SupplementalReport) {
    if samples.is_empty() {
        return;
    }
    report.components.push(json!({"id":"nekosdk-script","sampleFiles":samples,
            "evidence":"脚本头匹配 NEKOSDK_ADVSCRIPT2，按记录检查提取和回填。",
            "inspectCall":{"tool":"inspect_adapter_component","arguments":{"id":"nekosdk-script"}}}));
}
fn describe_ai5v(samples: &[String], report: &mut SupplementalReport) {
    if samples.is_empty() {
        return;
    }
    report
        .components
        .push(json!({"id":"ai5v-mes","sampleFiles":samples,
            "evidence":"MES 头部符合 CP932 字表布局，请用完整字节码和往返确认 AI5V 方言。",
            "inspectCall":{"tool":"inspect_adapter_component","arguments":{"id":"ai5v-mes"}}}));
}
fn describe_whale_script(samples: &[String], report: &mut SupplementalReport) {
    if samples.is_empty() {
        return;
    }
    report
        .components
        .push(json!({"id":"whale-script","sampleFiles":samples,
            "evidence":"完整的哈希命名脚本可试用 Whale CP932 文本解析。",
            "inspectCall":{"tool":"inspect_adapter_component","arguments":{"id":"whale-script"}}}));
}
fn describe_eagls(files: &[String], report: &mut SupplementalReport) {
    let eagls_pairs: Vec<_> = files
        .iter()
        .filter(|path| {
            Path::new(path)
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case("SCPACK.idx"))
        })
        .filter_map(|index| {
            let pak = Path::new(index)
                .with_file_name("SCPACK.pak")
                .to_string_lossy()
                .replace('\\', "/");
            files
                .iter()
                .find(|file| file.eq_ignore_ascii_case(&pak))
                .map(|pak| json!({"index":index,"archive":pak}))
        })
        .take(2)
        .collect();
    if !eagls_pairs.is_empty() {
        report.candidates.insert(0,json!({"format":"Eagls","adapterId":"reference.eagls","name":"EAGLS / ALIS SCPACK",
            "evidenceKind":"container-pair","evidence":["同目录存在 SCPACK.idx 与 SCPACK.pak；仅为配对线索，须校验索引、成员边界及脚本参数。"],
            "archivePairs":eagls_pairs,"scriptComponent":"eagls-script",
            "missingCapabilities":["优先复用 automaticArchiveTrials 的索引、成员和脚本试验结果。","用 **/SCPACK.idx 和 **/SCPACK.pak 限定候选，probe 与暂存使用同目录的已验证脚本对。媒体包可能共享索引结构，按成员的脚本证据选择 requiredFiles。","resourcePath 指外层 PAK，成员身份放入 locator/context；界面文字、姓名引用与运行编码须单独确认。"]}));
    }
}
fn describe_siglus(
    root: &Path,
    selected: bool,
    report: &mut SupplementalReport,
    warnings: &mut Vec<String>,
    partial: &mut bool,
) {
    if !selected && root.join("Scene.pck").is_file() && root.join("Gameexe.dat").is_file() {
        let read = || -> Result<bool, EngineError> {
            const SIGLUS_SCENE_HEADER_BYTES: usize = 92;
            let mut input = File::open(resolve_relative(root, "Scene.pck")?)?;
            let mut header = [0; SIGLUS_SCENE_HEADER_BYTES];
            let count = input.read(&mut header)?;
            Ok(count == SIGLUS_SCENE_HEADER_BYTES
                && header[..4] == (SIGLUS_SCENE_HEADER_BYTES as u32).to_le_bytes())
        };
        match read() {
            Ok(true)=>report.candidates.insert(0,json!({"format":"Siglus","adapterId":crate::discovery::SIGLUS.id,"name":crate::discovery::SIGLUS.name,"evidenceKind":"container-header",
                "evidence":["Scene.pck 的 92 字节文件头与 Gameexe.dat；可调用 inspect_siglus_game 检查实际场景和显示模板。"],"sampleFiles":["Scene.pck","Gameexe.dat"],"missingCapabilities":["需要检查当前版本的文本调用和中文字库。"]})),
            Ok(false)=>{},
            Err(error)=>warn(warnings,partial,format!("无法检查 Siglus：{}",diagnostic(error))),
        }
    }
}
