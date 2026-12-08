//! Recognition of packaged resources from bounded header/footer samples.
use serde_json::{Value, json};
use std::collections::BTreeMap;

const LOCRES: &[u8] = b"\x0e\x14\x74\x75\x67\x4a\x03\xfc\x4a\x15\x90\x9d\xc3\x37\x7f\x1b";
const UNITYFS_EXTENSIONS: &[&str] = &["bundle", "assetbundle", "unity3d", "ab"];
const UNITYFS_SIGNATURE: &[u8] = b"UnityFS\0";
const UNITYFS_MAX_PREFIX: usize = 4096;
const UNITYFS_VERSION_LIMITS: [usize; 2] = [32, 64];

const DEFAULT_HEAD_BYTES: usize = 258;
const DEFAULT_TAIL_BYTES: usize = 64;
const UNITYFS_HEAD_BYTES: usize = UNITYFS_MAX_PREFIX
    + UNITYFS_SIGNATURE.len()
    + 4
    + UNITYFS_VERSION_LIMITS[0]
    + UNITYFS_VERSION_LIMITS[1]
    + 2
    + 8;

#[derive(Clone, Copy)]
struct ResourceSelection {
    extensions: &'static [&'static str],
    name: Option<fn(&str) -> bool>,
    head_bytes: usize,
    tail_bytes: usize,
}

impl ResourceSelection {
    const fn extensions(extensions: &'static [&'static str]) -> Self {
        Self {
            extensions,
            name: None,
            head_bytes: DEFAULT_HEAD_BYTES,
            tail_bytes: DEFAULT_TAIL_BYTES,
        }
    }

    fn includes(&self, name: &str, extension: &str) -> bool {
        self.extensions.contains(&extension) || self.name.is_some_and(|matches| matches(name))
    }
}

pub(super) fn wants_file(name: &str, extension: &str) -> bool {
    ROUTES
        .iter()
        .any(|route| route.selection.includes(name, extension))
}

pub(super) fn head_size(extension: &str) -> usize {
    ROUTES
        .iter()
        .filter(|route| route.selection.extensions.contains(&extension))
        .map(|route| route.selection.head_bytes)
        .max()
        .unwrap_or(DEFAULT_HEAD_BYTES)
}

pub(super) fn tail_size(extension: &str) -> usize {
    ROUTES
        .iter()
        .filter(|route| route.selection.extensions.contains(&extension))
        .map(|route| route.selection.tail_bytes)
        .max()
        .unwrap_or(DEFAULT_TAIL_BYTES)
}

fn unityfs(head: &[u8], length: u64) -> bool {
    if head.starts_with(UNITYFS_SIGNATURE) {
        return true;
    }
    // A signature inside another resource can be a string literal. A prefixed
    // bundle declares its own size from the signature through end of file.
    let Some(start) = head
        .windows(UNITYFS_SIGNATURE.len())
        .take(UNITYFS_MAX_PREFIX + 1)
        .position(|window| window == UNITYFS_SIGNATURE)
    else {
        return false;
    };
    let Some(([0, 0, 0, 6..=8], header)) =
        head[start + UNITYFS_SIGNATURE.len()..].split_first_chunk::<4>()
    else {
        return false;
    };
    let mut fields = header.splitn(3, |&byte| byte == 0);
    for limit in UNITYFS_VERSION_LIMITS {
        if !fields.next().is_some_and(|version| {
            version.len() <= limit && version.iter().all(|byte| (32..127).contains(byte))
        }) {
            return false;
        }
    }
    fields
        .next()
        .and_then(|fields| fields.first_chunk::<8>())
        .is_some_and(|declared| {
            u64::from_be_bytes(*declared).checked_add(start as u64) == Some(length)
        })
}

fn unreal_pak(tail: &[u8], length: u64) -> bool {
    // Distance from the magic to EOF excludes the optional leading GUID and encryption flag.
    [
        (44, 1..=7),
        (172, 8..=8),
        (204, 8..=8),
        (205, 9..=9),
        (204, 10..=11),
    ]
    .into_iter()
    .any(|(size, versions)| {
        let Some(footer) = tail.len().checked_sub(size).map(|start| &tail[start..]) else {
            return false;
        };
        let [0xe1, 0x12, 0x6f, 0x5a, version, 0, 0, 0, fields @ ..] = footer else {
            return false;
        };
        let Some((offset, bytes)) = fields.split_first_chunk::<8>() else {
            return false;
        };
        let Some(bytes) = bytes.first_chunk::<8>().copied().map(u64::from_le_bytes) else {
            return false;
        };
        let prefix = match version {
            0..=3 => 0,
            4..=6 => 1,
            _ => 17,
        };
        versions.contains(version)
            && bytes > 0
            && u64::from_le_bytes(*offset)
                .checked_add(bytes)
                .zip(length.checked_sub(size as u64 + prefix))
                .is_some_and(|(end, footer_start)| end <= footer_start)
    })
}

struct Sample<'a> {
    ext: &'a str,
    head: &'a [u8],
    tail: &'a [u8],
    length: u64,
}

fn system4_fnl(sample: &Sample<'_>) -> bool {
    let Sample {
        ext, head, length, ..
    } = *sample;
    if ext != "fnl" || !head.starts_with(b"FNA\0\0\0\0\0") {
        return false;
    }
    let Some((declared, remaining)) = head[8..].split_first_chunk::<4>() else {
        return false;
    };
    let Some(index) = remaining.first_chunk::<4>() else {
        return false;
    };
    u64::from(u32::from_le_bytes(*declared)) == length
        && (4..=length.saturating_sub(16)).contains(&u64::from(u32::from_le_bytes(*index)))
}

fn legacy_locres(sample: &Sample<'_>) -> bool {
    let Sample {
        ext, head, length, ..
    } = *sample;
    ext == "locres"
        && head.first_chunk::<4>().is_some_and(|count| {
            let count = u32::from_le_bytes(*count);
            count > 0 && u64::from(count) <= length.saturating_sub(4) / 8
        })
}

fn unity_serialized_version(head: &[u8], length: u64) -> Option<u8> {
    let version = head.get(8..12)?;
    if head.get(16) != Some(&0) {
        return None;
    }
    let (route, header, meta, end, data) = match version {
        [0, 0, 0, 22] => (
            22,
            48,
            head.get(20..24)?,
            head.get(24..32)?,
            head.get(32..40)?,
        ),
        [0, 0, 0, 20] => (20, 20, head.get(..4)?, head.get(4..8)?, head.get(12..16)?),
        _ => return None,
    };
    let be = |b: &[u8]| b.iter().fold(0u64, |v, n| (v << 8) | u64::from(*n));
    let metadata = be(meta);
    (metadata > 0 && be(end) == length && header + metadata <= be(data) && be(data) <= length)
        .then_some(route)
}

struct Route {
    report_order: u8,
    selection: ResourceSelection,
    matches: fn(&Sample<'_>) -> bool,
    family: &'static str,
    kind: &'static str,
    evidence: &'static str,
    action: &'static str,
    component: Option<&'static str>,
}

const LOCRES_SELECTION: ResourceSelection = ResourceSelection::extensions(&["locres"]);
const SERIALIZED_SELECTION: ResourceSelection = ResourceSelection {
    name: Some(|name| {
        name == "globalgamemanagers"
            || name
                .strip_prefix("level")
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
    }),
    ..ResourceSelection::extensions(&["assets"])
};

const SIGNATURE_EVIDENCE: &str = "format-signature";

// The first matching rule wins; report order preserves previously recorded
// candidate ordering independently of matching priority.
const ROUTES: &[Route] = &[
    Route {
        report_order: 7,
        selection: ResourceSelection::extensions(&["fnl"]),
        matches: system4_fnl,
        family: "System4",
        kind: "FNL 点阵字库",
        evidence: SIGNATURE_EVIDENCE,
        action: "用 system4-fnl-glyph 列出原字库的字体和字号。确认对白使用的字号和脚本码位后，回读试译补丁的字槽，补字与生成的预期位图对照。",
        component: Some("system4-fnl-glyph"),
    },
    Route {
        report_order: 0,
        selection: LOCRES_SELECTION,
        matches: |s| s.head.starts_with(LOCRES),
        family: "Unreal",
        kind: "LocRes",
        evidence: SIGNATURE_EVIDENCE,
        action: "复制 unreal-locres，在源语言资源上运行中文回读小样，按本地化目标、命名空间与键保持条目身份。",
        component: Some("unreal-locres"),
    },
    Route {
        report_order: 1,
        selection: LOCRES_SELECTION,
        matches: legacy_locres,
        family: "Unreal",
        kind: "Legacy LocRes 候选",
        evidence: "extension-hint",
        action: "无版本签名的 .locres。用 unreal-locres 核对完整条目结构和中文回读。",
        component: Some("unreal-locres"),
    },
    Route {
        report_order: 3,
        selection: ResourceSelection::extensions(&["utoc"]),
        matches: |s| s.head.starts_with(b"-==--==--==--==-"),
        family: "Unreal",
        kind: "IoStore",
        evidence: SIGNATURE_EVIDENCE,
        action: "UTOC 是 IoStore 索引，配对同名 UCAS 数据。先查相邻 Pak 或松散 Localization 资源；确认成员和挂载位置后选择补丁路径。",
        component: None,
    },
    Route {
        report_order: 2,
        selection: ResourceSelection {
            tail_bytes: 222,
            ..ResourceSelection::extensions(&["pak"])
        },
        matches: |s| s.ext == "pak" && unreal_pak(s.tail, s.length),
        family: "Unreal",
        kind: "Pak",
        evidence: SIGNATURE_EVIDENCE,
        action: "读取 Pak 成员索引，优先定位 Content/Localization 下的语言文件。解出实际源语言 .locres 后可复用 unreal-locres。",
        component: None,
    },
    Route {
        report_order: 6,
        selection: ResourceSelection {
            head_bytes: UNITYFS_HEAD_BYTES,
            ..ResourceSelection::extensions(UNITYFS_EXTENSIONS)
        },
        matches: |s| unityfs(s.head, s.length),
        family: "Unity",
        kind: "UnityFS",
        evidence: SIGNATURE_EVIDENCE,
        action: "用 unityfs-bundle 分页列出节点，取出需要的 SerializedFile，再按其版本选择读写器。Addressables 游戏同时核对 catalog 引用。",
        component: Some("unityfs-bundle"),
    },
    Route {
        report_order: 4,
        selection: SERIALIZED_SELECTION,
        matches: |s| unity_serialized_version(s.head, s.length) == Some(22),
        family: "Unity",
        kind: "SerializedFile v22",
        evidence: SIGNATURE_EVIDENCE,
        action: "用 unity-serialized-file 探测 TextAsset、已解析的本地化表和外部脚本依赖。",
        component: Some("unity-serialized-file"),
    },
    Route {
        report_order: 5,
        selection: SERIALIZED_SELECTION,
        matches: |s| unity_serialized_version(s.head, s.length) == Some(20),
        family: "Unity",
        kind: "SerializedFile v20",
        evidence: SIGNATURE_EVIDENCE,
        action: "inspect_engine_reference(engine='unity') 提供 v20 索引读取器。剥离 TypeTree 且实际引用 Utage.AdvImportBook 时可复用 unity_utage_extract。",
        component: None,
    },
];

#[derive(Default)]
pub(super) struct Routes(BTreeMap<u8, (&'static Route, Vec<String>)>);

impl Routes {
    pub(super) fn observe(
        &mut self,
        path: &str,
        ext: &str,
        head: &[u8],
        tail: &[u8],
        length: u64,
    ) -> bool {
        let sample = Sample {
            ext,
            head,
            tail,
            length,
        };
        let Some(route) = ROUTES.iter().find(|route| (route.matches)(&sample)) else {
            return false;
        };
        let (_, paths) = self
            .0
            .entry(route.report_order)
            .or_insert_with(|| (route, Vec::new()));
        if paths.len() < 2 {
            paths.push(path.to_owned());
        }
        true
    }

    pub(super) fn candidates(self) -> impl Iterator<Item = Value> {
        self.0.into_values().map(|(route, paths)| {
            let mut candidate = json!({"format":route.family,"name":route.kind,"evidenceKind":route.evidence,
                "sampleFiles":paths,"evidence":[route.action]});
            if let Some(id) = route.component {
                candidate["inspectCall"] = json!({"tool":"inspect_adapter_component","arguments":{"id":id}});
            }
            candidate
        })
    }
}
