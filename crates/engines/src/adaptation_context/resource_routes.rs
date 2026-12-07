//! Recognition of packaged resources from bounded header/footer samples.
use serde_json::{Value, json};
use std::collections::BTreeMap;

const LOCRES: &[u8] = b"\x0e\x14\x74\x75\x67\x4a\x03\xfc\x4a\x15\x90\x9d\xc3\x37\x7f\x1b";
const UNITYFS_EXTENSIONS: &[&str] = &["bundle", "assetbundle", "unity3d", "ab"];
const UNITYFS_SIGNATURE: &[u8] = b"UnityFS\0";
const UNITYFS_MAX_PREFIX: usize = 4096;
const UNITYFS_VERSION_LIMITS: [usize; 2] = [32, 64];

pub(super) fn wants_file(name: &str, extension: &str) -> bool {
    UNITYFS_EXTENSIONS.contains(&extension)
        || matches!(extension, "locres" | "utoc" | "assets" | "fnl")
        || name == "globalgamemanagers"
        || name
            .strip_prefix("level")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
}

pub(super) fn head_size(extension: &str) -> usize {
    if UNITYFS_EXTENSIONS.contains(&extension) {
        // Include the format version, both terminated version strings and the declared length.
        UNITYFS_MAX_PREFIX
            + UNITYFS_SIGNATURE.len()
            + 4
            + UNITYFS_VERSION_LIMITS.iter().sum::<usize>()
            + 2
            + 8
    } else {
        258
    }
}

pub(super) fn tail_size(extension: &str) -> usize {
    if extension == "pak" { 222 } else { 64 }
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

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Route {
    Locres,
    LegacyLocresHint,
    Pak,
    IoStore,
    Unity22,
    Unity20,
    UnityBundle,
    System4Fnl,
}

impl Route {
    fn identify(ext: &str, head: &[u8], tail: &[u8], length: u64) -> Option<Self> {
        if ext == "fnl"
            && head.starts_with(b"FNA\0\0\0\0\0")
            && let Some((declared, remaining)) = head[8..].split_first_chunk::<4>()
            && let Some(index) = remaining.first_chunk::<4>()
            && u64::from(u32::from_le_bytes(*declared)) == length
            && (4..=length.saturating_sub(16)).contains(&u64::from(u32::from_le_bytes(*index)))
        {
            return Some(Self::System4Fnl);
        }
        if head.starts_with(LOCRES) {
            return Some(Self::Locres);
        }
        // Legacy resources lack the GUID. The component validates the complete directory.
        if ext == "locres"
            && head.first_chunk::<4>().is_some_and(|count| {
                let count = u32::from_le_bytes(*count);
                count > 0 && u64::from(count) <= length.saturating_sub(4) / 8
            })
        {
            return Some(Self::LegacyLocresHint);
        }
        if head.starts_with(b"-==--==--==--==-") {
            return Some(Self::IoStore);
        }
        if ext == "pak" && unreal_pak(tail, length) {
            return Some(Self::Pak);
        }
        if unityfs(head, length) {
            return Some(Self::UnityBundle);
        }
        let version = head.get(8..12)?;
        if head.get(16) != Some(&0) {
            return None;
        }
        let (route, header, meta, end, data) = match version {
            [0, 0, 0, 22] => (
                Self::Unity22,
                48,
                head.get(20..24)?,
                head.get(24..32)?,
                head.get(32..40)?,
            ),
            [0, 0, 0, 20] => (
                Self::Unity20,
                20,
                head.get(..4)?,
                head.get(4..8)?,
                head.get(12..16)?,
            ),
            _ => return None,
        };
        let be = |b: &[u8]| b.iter().fold(0u64, |v, n| (v << 8) | u64::from(*n));
        let metadata = be(meta);
        (metadata > 0 && be(end) == length && header + metadata <= be(data) && be(data) <= length)
            .then_some(route)
    }

    fn description(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::System4Fnl => (
                "System4",
                "FNL 点阵字库",
                "用 system4-fnl-glyph 列出原字库的字体和字号。确认对白使用的字号和脚本码位后，回读试译补丁的字槽，补字与生成的预期位图对照。",
            ),
            Self::LegacyLocresHint => (
                "Unreal",
                "Legacy LocRes 候选",
                "无版本签名的 .locres。用 unreal-locres 核对完整条目结构和中文回读。",
            ),
            Self::Locres => (
                "Unreal",
                "LocRes",
                "复制 unreal-locres，在源语言资源上运行中文回读小样，按本地化目标、命名空间与键保持条目身份。",
            ),
            Self::Pak => (
                "Unreal",
                "Pak",
                "读取 Pak 成员索引，优先定位 Content/Localization 下的语言文件。解出实际源语言 .locres 后可复用 unreal-locres。",
            ),
            Self::IoStore => (
                "Unreal",
                "IoStore",
                "UTOC 是 IoStore 索引，配对同名 UCAS 数据。先查相邻 Pak 或松散 Localization 资源；确认成员和挂载位置后选择补丁路径。",
            ),
            Self::Unity22 => (
                "Unity",
                "SerializedFile v22",
                "用 unity-serialized-file 探测 TextAsset、已解析的本地化表和外部脚本依赖。",
            ),
            Self::Unity20 => (
                "Unity",
                "SerializedFile v20",
                "inspect_engine_reference(engine='unity') 提供 v20 索引读取器。剥离 TypeTree 且实际引用 Utage.AdvImportBook 时可复用 unity_utage_extract。",
            ),
            Self::UnityBundle => (
                "Unity",
                "UnityFS",
                "用 unityfs-bundle 分页列出节点，取出需要的 SerializedFile，再按其版本选择读写器。Addressables 游戏同时核对 catalog 引用。",
            ),
        }
    }
}

#[derive(Default)]
pub(super) struct Routes(BTreeMap<Route, Vec<String>>);

impl Routes {
    pub(super) fn observe(
        &mut self,
        path: &str,
        ext: &str,
        head: &[u8],
        tail: &[u8],
        length: u64,
    ) -> bool {
        let Some(route) = Route::identify(ext, head, tail, length) else {
            return false;
        };
        let paths = self.0.entry(route).or_default();
        if paths.len() < 2 {
            paths.push(path.to_owned());
        }
        true
    }

    pub(super) fn candidates(self) -> impl Iterator<Item = Value> {
        self.0.into_iter().map(|(route, paths)| {
            let (family, kind, action) = route.description();
            let evidence = if route == Route::LegacyLocresHint {
                "extension-hint"
            } else {
                "format-signature"
            };
            let mut candidate = json!({"format":family,"name":kind,"evidenceKind":evidence,
                "sampleFiles":paths,"evidence":[action]});
            let component = match route {
                Route::Locres | Route::LegacyLocresHint => Some("unreal-locres"),
                Route::Unity22 => Some("unity-serialized-file"),
                Route::UnityBundle => Some("unityfs-bundle"),
                Route::System4Fnl => Some("system4-fnl-glyph"),
                _ => None,
            };
            if let Some(id) = component {
                candidate["inspectCall"] =
                    json!({"tool":"inspect_adapter_component","arguments":{"id":id}});
            }
            candidate
        })
    }
}
