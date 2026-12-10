// SPDX-License-Identifier: MIT
//! Windows x86 GDI SJIS-tunnel and private-font bridge.
//!
//! Decodes SJIS-tunnel (`sjis_ext.bin`) and CP932 strings directly to GDI `*W`
//! calls without proportional coordinate rewriting, and optionally redirects
//! font creation to a private font while preserving original `lfWeight` and
//! rendering attributes.

#![deny(unsafe_op_in_unsafe_fn)]

mod ffi;

use std::ffi::c_void;
use std::mem::MaybeUninit;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{self, null, null_mut};
use std::slice;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicPtr, Ordering};

use ffi::*;

const AVOID_LOW_BYTES: [u8; 5] = [9, 10, 13, 32, 44];
const MAX_TUNNEL_SLOTS: usize = 59 * 58;
const MAX_MAPPING_BYTES: usize = MAX_TUNNEL_SLOTS * 2;
const STACK_WIDE_CAP: usize = 128;

static MODULE_HANDLE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static CONFIGURATION: OnceLock<Configuration> = OnceLock::new();

struct Configuration {
    mappings: Vec<u16>,
    font_face: Vec<u16>,
    match_face: Vec<u16>,
    weight: i32,
    font_ready: bool,
}

impl Default for Configuration {
    fn default() -> Self {
        Self {
            mappings: Vec::new(),
            font_face: vec![0],
            match_face: vec![0],
            weight: 0,
            font_ready: false,
        }
    }
}

const fn wide<const N: usize>(ascii: &[u8; N]) -> [u16; N] {
    let mut result = [0; N];
    let mut index = 0;
    while index < N {
        result[index] = ascii[index] as u16;
        index += 1;
    }
    result
}

fn zeroed_vec<T: Copy + Default>(length: usize) -> Option<Vec<T>> {
    let mut values = Vec::new();
    values.try_reserve_exact(length).ok()?;
    values.resize(length, T::default());
    Some(values)
}

fn joined_path(directory: &[u16], filename: &[u16]) -> Option<Vec<u16>> {
    let length = directory.len().checked_add(filename.len())?.checked_add(1)?;
    let mut path = Vec::new();
    path.try_reserve_exact(length).ok()?;
    path.extend_from_slice(directory);
    path.extend_from_slice(filename);
    path.push(0);
    Some(path)
}

fn equal_face(left: &[u16], right: *const u16) -> bool {
    // SAFETY: Internal slices are NUL-terminated; right is a checked NUL-terminated face buffer.
    unsafe { CompareStringOrdinal(left.as_ptr(), -1, right, -1, 1) == CSTR_EQUAL }
}

fn trim_setting(buffer: &mut Vec<u16>, length: usize) {
    let whitespace = |value: &u16| matches!(*value, 32 | 9 | 13 | 10);
    let first = buffer[..length]
        .iter()
        .position(|value| !whitespace(value))
        .unwrap_or(length);
    let last = buffer[..length]
        .iter()
        .rposition(|value| !whitespace(value))
        .map_or(first, |position| position + 1);
    buffer.copy_within(first..last, 0);
    buffer.truncate(last - first);
    buffer.push(0);
}

fn read_setting(ini: &[u16], key: &[u16], default: &[u16]) -> Option<Vec<u16>> {
    let mut buffer = zeroed_vec::<u16>(32768)?;
    // SAFETY: All strings are NUL-terminated and buffer capacity matches the passed length.
    let length = unsafe {
        GetPrivateProfileStringW(
            wide(b"Bridge\0").as_ptr(),
            key.as_ptr(),
            default.as_ptr(),
            buffer.as_mut_ptr(),
            buffer.len() as DWORD,
            ini.as_ptr(),
        )
    } as usize;
    if length >= buffer.len() - 1 {
        return None;
    }
    trim_setting(&mut buffer, length);
    Some(buffer)
}

fn valid_relative_path(path: &mut [u16]) -> bool {
    if path.is_empty() || matches!(path[0], 47 | 92) {
        return false;
    }
    for value in path.iter_mut() {
        if matches!(*value, 58 | 60 | 62 | 34 | 124 | 63 | 42) {
            return false;
        }
        if *value == 47 {
            *value = 92;
        }
    }
    path.split(|value| *value == 92).all(|segment| {
        !segment.is_empty()
            && segment != [46]
            && segment != [46, 46]
            && !matches!(segment.last(), Some(46 | 32))
    })
}

fn parse_weight(setting: &[u16]) -> i32 {
    let text = setting.strip_suffix(&[0]).unwrap_or(setting);
    if text.is_empty() {
        return 0;
    }
    let mut value: i32 = 0;
    for &unit in text {
        if !(b'0' as u16..=b'9' as u16).contains(&unit) {
            return 0;
        }
        value = match value
            .checked_mul(10)
            .and_then(|v| v.checked_add((unit - b'0' as u16) as i32))
        {
            Some(next) if next <= 1000 => next,
            _ => return 0,
        };
    }
    value
}

fn load_mapping(path: &[u16]) -> Vec<u16> {
    // SAFETY: path is a NUL-terminated UTF-16 path; handles are always closed before return.
    unsafe {
        let attributes = GetFileAttributesW(path.as_ptr());
        if attributes == INVALID_FILE_ATTRIBUTES || (attributes & FILE_ATTRIBUTE_DIRECTORY) != 0 {
            return Vec::new();
        }
        let handle = CreateFileW(
            path.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ,
            null_mut(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        );
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return Vec::new();
        }
        let mut size = 0i64;
        let ok = GetFileSizeEx(handle, &mut size) != 0;
        if !ok || size <= 0 || size as usize > MAX_MAPPING_BYTES || size % 2 != 0 {
            CloseHandle(handle);
            return Vec::new();
        }
        let Some(mut raw) = zeroed_vec::<u8>(size as usize) else {
            CloseHandle(handle);
            return Vec::new();
        };
        let mut total = 0usize;
        while total < raw.len() {
            let mut chunk = 0u32;
            let remaining = (raw.len() - total) as DWORD;
            if ReadFile(
                handle,
                raw[total..].as_mut_ptr().cast(),
                remaining,
                &mut chunk,
                null_mut(),
            ) == 0
                || chunk == 0
            {
                CloseHandle(handle);
                return Vec::new();
            }
            total += chunk as usize;
        }
        CloseHandle(handle);
        let Some(mut units) = zeroed_vec::<u16>(raw.len() / 2) else {
            return Vec::new();
        };
        for (dst, pair) in units.iter_mut().zip(raw.chunks_exact(2)) {
            let unit = u16::from_le_bytes([pair[0], pair[1]]);
            if unit == 0 || (0xD800..=0xDFFF).contains(&unit) {
                return Vec::new();
            }
            *dst = unit;
        }
        units
    }
}

fn module_directory() -> Option<Vec<u16>> {
    let mut path = zeroed_vec::<u16>(32768)?;
    // SAFETY: DllMain stores MODULE_HANDLE on DLL_PROCESS_ATTACH before exports run.
    let length = unsafe {
        GetModuleFileNameW(
            MODULE_HANDLE.load(Ordering::Relaxed),
            path.as_mut_ptr(),
            path.len() as DWORD,
        )
    } as usize;
    if length == 0 || length >= path.len() {
        return None;
    }
    path.truncate(length);
    let slash = path.iter().rposition(|value| matches!(*value, 47 | 92))?;
    path.truncate(slash + 1);
    Some(path)
}

fn initialize() -> Configuration {
    let Some(directory) = module_directory() else {
        return Configuration::default();
    };
    let Some(ini) = joined_path(&directory, &wide(b"GameL10n.GdiBridge.ini")) else {
        return Configuration::default();
    };
    // SAFETY: ini is a NUL-terminated UTF-16 path.
    let has_ini = unsafe { GetFileAttributesW(ini.as_ptr()) } != INVALID_FILE_ATTRIBUTES;
    if !has_ini {
        let mappings = joined_path(&directory, &wide(b"sjis_ext.bin"))
            .map(|path| load_mapping(&path))
            .unwrap_or_default();
        return Configuration {
            mappings,
            ..Configuration::default()
        };
    }

    let mut mapping_name =
        read_setting(&ini, &wide(b"Mapping\0"), &wide(b"sjis_ext.bin\0")).unwrap_or_else(|| vec![0]);
    let mut font_file =
        read_setting(&ini, &wide(b"FontFile\0"), &wide(b"\0")).unwrap_or_else(|| vec![0]);
    let font_face =
        read_setting(&ini, &wide(b"FontFace\0"), &wide(b"\0")).unwrap_or_else(|| vec![0]);
    let match_face =
        read_setting(&ini, &wide(b"MatchFace\0"), &wide(b"\0")).unwrap_or_else(|| vec![0]);
    let weight_setting =
        read_setting(&ini, &wide(b"Weight\0"), &wide(b"0\0")).unwrap_or_else(|| vec![0]);

    let mapping_len = mapping_name.len().saturating_sub(1);
    let mappings = if mapping_len > 0 && valid_relative_path(&mut mapping_name[..mapping_len]) {
        joined_path(&directory, &mapping_name[..mapping_len])
            .map(|path| load_mapping(&path))
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let font_file_len = font_file.len().saturating_sub(1);
    let mut font_file_ok = true;
    if font_file_len > 0 {
        font_file_ok = false;
        if valid_relative_path(&mut font_file[..font_file_len])
            && let Some(font_path) = joined_path(&directory, &font_file[..font_file_len])
        {
            // SAFETY: font_path is a NUL-terminated UTF-16 path.
            unsafe {
                let attrs = GetFileAttributesW(font_path.as_ptr());
                if attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_DIRECTORY) == 0 {
                    font_file_ok = AddFontResourceExW(font_path.as_ptr(), FR_PRIVATE, null_mut()) > 0;
                }
            }
        }
    }

    let face_valid = font_face.len() > 1 && font_face.len() <= LF_FACESIZE;
    let match_valid = match_face.len() <= LF_FACESIZE;
    let font_ready = face_valid && match_valid && font_file_ok;

    Configuration {
        mappings,
        font_face: if font_ready { font_face } else { vec![0] },
        match_face: if font_ready { match_face } else { vec![0] },
        weight: if font_ready {
            parse_weight(&weight_setting)
        } else {
            0
        },
        font_ready,
    }
}

fn configuration() -> &'static Configuration {
    CONFIGURATION.get_or_init(|| catch_unwind(initialize).unwrap_or_default())
}

#[inline]
fn is_sjis_lead(byte: u8) -> bool {
    (0x81..=0x9F).contains(&byte) || (0xE0..=0xFC).contains(&byte)
}

#[inline]
fn tunnel_mapping_index(high: u8, low: u8) -> Option<usize> {
    if !is_sjis_lead(high) || low == 0 || low >= 0x40 || AVOID_LOW_BYTES.contains(&low) {
        return None;
    }
    let hi = if high < 0xA0 {
        (high - 0x81) as usize
    } else {
        31 + (high - 0xE0) as usize
    };
    let skipped = AVOID_LOW_BYTES.iter().filter(|&&b| b < low).count();
    let index = hi * 58 + (low as usize) - 1 - skipped;
    (index < MAX_TUNNEL_SLOTS).then_some(index)
}

fn decode_cp932_chunk(chunk: &[u8], out: &mut [u16; 2]) -> usize {
    // SAFETY: chunk and out have valid pointers and lengths for MultiByteToWideChar.
    let count = unsafe {
        MultiByteToWideChar(
            CP_SJIS,
            0,
            chunk.as_ptr(),
            chunk.len() as i32,
            out.as_mut_ptr(),
            out.len() as i32,
        )
    };
    if count > 0 {
        count as usize
    } else {
        out[0] = 0xFFFD;
        1
    }
}

/// Decodes SJIS-tunnel and CP932 bytes into UTF-16 code units, recording each
/// emitted UTF-16 unit's `(start_byte, end_byte)` span when `spans` is `Some`.
fn decode_bytes(
    bytes: &[u8],
    mappings: &[u16],
    mut emit: impl FnMut(u16, usize, usize),
) {
    let mut pos = 0usize;
    while pos < bytes.len() {
        let b0 = bytes[pos];
        if b0 < 0x80 {
            emit(b0 as u16, pos, pos + 1);
            pos += 1;
            continue;
        }
        if is_sjis_lead(b0) && pos + 1 < bytes.len() {
            let b1 = bytes[pos + 1];
            if let Some(index) = tunnel_mapping_index(b0, b1)
                && let Some(&mapped) = mappings.get(index)
            {
                emit(mapped, pos, pos + 2);
                pos += 2;
                continue;
            }
            let mut wide_buf = [0u16; 2];
            let count = decode_cp932_chunk(&bytes[pos..pos + 2], &mut wide_buf);
            for &unit in &wide_buf[..count] {
                emit(unit, pos, pos + 2);
            }
            pos += 2;
            continue;
        }
        let mut wide_buf = [0u16; 2];
        let count = decode_cp932_chunk(&bytes[pos..pos + 1], &mut wide_buf);
        for &unit in &wide_buf[..count] {
            emit(unit, pos, pos + 1);
        }
        pos += 1;
    }
}

fn with_decoded_wide<T>(
    bytes: &[u8],
    mappings: &[u16],
    action: impl FnOnce(&[u16]) -> T,
) -> Option<T> {
    if bytes.len() <= STACK_WIDE_CAP {
        let mut buf = [0u16; STACK_WIDE_CAP];
        let mut len = 0usize;
        let mut overflow = false;
        decode_bytes(bytes, mappings, |unit, _, _| {
            if len < STACK_WIDE_CAP {
                buf[len] = unit;
                len += 1;
            } else {
                overflow = true;
            }
        });
        if !overflow {
            return Some(action(&buf[..len]));
        }
    }
    let mut vec = Vec::new();
    vec.try_reserve(bytes.len()).ok()?;
    decode_bytes(bytes, mappings, |unit, _, _| vec.push(unit));
    Some(action(&vec))
}

fn decode_ansi_face(bytes: &[u8]) -> [u16; LF_FACESIZE] {
    let mut face = [0u16; LF_FACESIZE];
    let len = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    if len == 0 {
        return face;
    }
    // SAFETY: bytes[..len] is valid; face has room for LF_FACESIZE - 1 units plus NUL.
    unsafe {
        let max_out = (LF_FACESIZE - 1) as i32;
        let mut written = MultiByteToWideChar(
            CP_SJIS,
            MB_ERR_INVALID_CHARS,
            bytes.as_ptr(),
            len as i32,
            face.as_mut_ptr(),
            max_out,
        );
        if written == 0 {
            written = MultiByteToWideChar(
                CP_ACP,
                0,
                bytes.as_ptr(),
                len as i32,
                face.as_mut_ptr(),
                max_out,
            );
        }
        if written == 0 {
            written = MultiByteToWideChar(
                CP_SJIS,
                0,
                bytes.as_ptr(),
                len as i32,
                face.as_mut_ptr(),
                max_out,
            );
        }
        let clamped = (written.max(0) as usize).min(LF_FACESIZE - 1);
        face[clamped] = 0;
    }
    face
}

fn face_matches(requested: &[u16; LF_FACESIZE], target: &[u16]) -> bool {
    if equal_face(target, requested.as_ptr()) {
        return true;
    }
    requested[0] == b'@' as u16 && equal_face(target, requested[1..].as_ptr())
}

fn apply_font_override(font: &mut LOGFONTW, cfg: &Configuration) -> bool {
    if !cfg.font_ready {
        return false;
    }
    // Guarantee NUL termination before reading lfFaceName.
    if !font.lfFaceName.contains(&0) {
        font.lfFaceName[LF_FACESIZE - 1] = 0;
    }
    let should_replace = cfg.match_face.len() <= 1
        || face_matches(&font.lfFaceName, &cfg.match_face)
        || face_matches(&font.lfFaceName, &cfg.font_face);
    if !should_replace {
        return false;
    }
    let vertical = font.lfFaceName[0] == b'@' as u16 && cfg.font_face[0] != b'@' as u16;
    let face_units = &cfg.font_face[..cfg.font_face.len() - 1];
    font.lfFaceName.fill(0);
    if vertical && face_units.len() + 1 < LF_FACESIZE {
        font.lfFaceName[0] = b'@' as u16;
        font.lfFaceName[1..1 + face_units.len()].copy_from_slice(face_units);
    } else {
        let count = face_units.len().min(LF_FACESIZE - 1);
        font.lfFaceName[..count].copy_from_slice(&face_units[..count]);
    }
    font.lfCharSet = DEFAULT_CHARSET;
    if cfg.weight > 0 {
        font.lfWeight = cfg.weight;
    }
    true
}

fn ffi_guard<T>(fallback: T, action: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(action)).unwrap_or(fallback)
}

/// Redirects `CreateFontIndirectA`, preserving original weight and style unless configured.
///
/// # Safety
/// Pointer must satisfy `CreateFontIndirectA`'s Windows ABI contract.
#[unsafe(export_name = "BridgeCreateFontIndirectA")]
unsafe extern "system" fn bridge_create_font_indirect_a(font: *const LOGFONTA) -> HFONT {
    ffi_guard(null_mut(), || unsafe {
        if font.is_null() {
            return CreateFontIndirectA(font);
        }
        let cfg = configuration();
        if !cfg.font_ready {
            return CreateFontIndirectA(font);
        }
        let mut wide = LOGFONTW::default();
        ptr::copy_nonoverlapping(
            font.cast::<u8>(),
            (&mut wide as *mut LOGFONTW).cast::<u8>(),
            std::mem::offset_of!(LOGFONTA, lfFaceName),
        );
        wide.lfFaceName = decode_ansi_face(&(*font).lfFaceName);
        if apply_font_override(&mut wide, cfg) {
            CreateFontIndirectW(&wide)
        } else {
            CreateFontIndirectA(font)
        }
    })
}

/// Redirects `CreateFontIndirectW`, preserving original weight and style unless configured.
///
/// # Safety
/// Pointer must satisfy `CreateFontIndirectW`'s Windows ABI contract.
#[unsafe(export_name = "BridgeCreateFontIndirectW")]
unsafe extern "system" fn bridge_create_font_indirect_w(font: *const LOGFONTW) -> HFONT {
    ffi_guard(null_mut(), || unsafe {
        if font.is_null() {
            return CreateFontIndirectW(font);
        }
        let cfg = configuration();
        if !cfg.font_ready {
            return CreateFontIndirectW(font);
        }
        let mut wide = *font;
        if apply_font_override(&mut wide, cfg) {
            CreateFontIndirectW(&wide)
        } else {
            CreateFontIndirectW(font)
        }
    })
}

/// Redirects `CreateFontA`, preserving original weight and style unless configured.
///
/// # Safety
/// `face_name` must be null or a NUL-terminated ANSI string.
#[unsafe(export_name = "BridgeCreateFontA")]
#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn bridge_create_font_a(
    height: i32,
    width: i32,
    escapement: i32,
    orientation: i32,
    weight: i32,
    italic: DWORD,
    underline: DWORD,
    strike_out: DWORD,
    char_set: DWORD,
    out_precision: DWORD,
    clip_precision: DWORD,
    quality: DWORD,
    pitch_and_family: DWORD,
    face_name: *const u8,
) -> HFONT {
    ffi_guard(null_mut(), || unsafe {
        let cfg = configuration();
        if !cfg.font_ready {
            return CreateFontA(
                height,
                width,
                escapement,
                orientation,
                weight,
                italic,
                underline,
                strike_out,
                char_set,
                out_precision,
                clip_precision,
                quality,
                pitch_and_family,
                face_name,
            );
        }
        let mut wide = LOGFONTW {
            lfHeight: height,
            lfWidth: width,
            lfEscapement: escapement,
            lfOrientation: orientation,
            lfWeight: weight,
            lfItalic: italic as u8,
            lfUnderline: underline as u8,
            lfStrikeOut: strike_out as u8,
            lfCharSet: char_set as u8,
            lfOutPrecision: out_precision as u8,
            lfClipPrecision: clip_precision as u8,
            lfQuality: quality as u8,
            lfPitchAndFamily: pitch_and_family as u8,
            lfFaceName: [0; LF_FACESIZE],
        };
        if !face_name.is_null() {
            let mut raw = [0u8; LF_FACESIZE];
            for (index, slot) in raw.iter_mut().enumerate().take(LF_FACESIZE - 1) {
                let byte = *face_name.add(index);
                if byte == 0 {
                    break;
                }
                *slot = byte;
            }
            wide.lfFaceName = decode_ansi_face(&raw);
        }
        if apply_font_override(&mut wide, cfg) {
            CreateFontIndirectW(&wide)
        } else {
            CreateFontA(
                height,
                width,
                escapement,
                orientation,
                weight,
                italic,
                underline,
                strike_out,
                char_set,
                out_precision,
                clip_precision,
                quality,
                pitch_and_family,
                face_name,
            )
        }
    })
}

/// Redirects `CreateFontW`, preserving original weight and style unless configured.
///
/// # Safety
/// `face_name` must be null or a NUL-terminated UTF-16 string.
#[unsafe(export_name = "BridgeCreateFontW")]
#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn bridge_create_font_w(
    height: i32,
    width: i32,
    escapement: i32,
    orientation: i32,
    weight: i32,
    italic: DWORD,
    underline: DWORD,
    strike_out: DWORD,
    char_set: DWORD,
    out_precision: DWORD,
    clip_precision: DWORD,
    quality: DWORD,
    pitch_and_family: DWORD,
    face_name: *const u16,
) -> HFONT {
    ffi_guard(null_mut(), || unsafe {
        let cfg = configuration();
        if !cfg.font_ready {
            return CreateFontW(
                height,
                width,
                escapement,
                orientation,
                weight,
                italic,
                underline,
                strike_out,
                char_set,
                out_precision,
                clip_precision,
                quality,
                pitch_and_family,
                face_name,
            );
        }
        let mut wide = LOGFONTW {
            lfHeight: height,
            lfWidth: width,
            lfEscapement: escapement,
            lfOrientation: orientation,
            lfWeight: weight,
            lfItalic: italic as u8,
            lfUnderline: underline as u8,
            lfStrikeOut: strike_out as u8,
            lfCharSet: char_set as u8,
            lfOutPrecision: out_precision as u8,
            lfClipPrecision: clip_precision as u8,
            lfQuality: quality as u8,
            lfPitchAndFamily: pitch_and_family as u8,
            lfFaceName: [0; LF_FACESIZE],
        };
        if !face_name.is_null() {
            for (index, slot) in wide.lfFaceName.iter_mut().enumerate().take(LF_FACESIZE - 1) {
                let unit = *face_name.add(index);
                if unit == 0 {
                    break;
                }
                *slot = unit;
            }
        }
        if apply_font_override(&mut wide, cfg) {
            CreateFontIndirectW(&wide)
        } else {
            CreateFontW(
                height,
                width,
                escapement,
                orientation,
                weight,
                italic,
                underline,
                strike_out,
                char_set,
                out_precision,
                clip_precision,
                quality,
                pitch_and_family,
                face_name,
            )
        }
    })
}

/// Decodes SJIS-tunnel and CP932 bytes and draws via `TextOutW` at the exact caller `(x, y)`.
///
/// # Safety
/// Arguments must satisfy `TextOutA`'s Windows ABI contract.
#[unsafe(export_name = "BridgeTextOutA")]
unsafe extern "system" fn bridge_text_out_a(
    dc: HDC,
    x: i32,
    y: i32,
    text: *const u8,
    length: i32,
) -> BOOL {
    ffi_guard(0, || unsafe {
        if text.is_null() || length <= 0 {
            return TextOutA(dc, x, y, text, length);
        }
        let bytes = slice::from_raw_parts(text, length as usize);
        let cfg = configuration();
        with_decoded_wide(bytes, &cfg.mappings, |slice| {
            TextOutW(dc, x, y, slice.as_ptr(), slice.len() as i32)
        })
        .unwrap_or_else(|| TextOutA(dc, x, y, text, length))
    })
}

/// Decodes SJIS-tunnel and CP932 bytes and draws via `ExtTextOutW` at the exact caller `(x, y)`.
///
/// # Safety
/// Arguments must satisfy `ExtTextOutA`'s Windows ABI contract.
#[unsafe(export_name = "BridgeExtTextOutA")]
#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn bridge_ext_text_out_a(
    dc: HDC,
    x: i32,
    y: i32,
    options: UINT,
    rect: *const RECT,
    text: *const u8,
    length: UINT,
    dx: *const i32,
) -> BOOL {
    ffi_guard(0, || unsafe {
        if (options & ETO_GLYPH_INDEX) != 0 || text.is_null() || length == 0 {
            return ExtTextOutA(dc, x, y, options, rect, text, length, dx);
        }
        let bytes = slice::from_raw_parts(text, length as usize);
        let cfg = configuration();
        if dx.is_null() {
            return with_decoded_wide(bytes, &cfg.mappings, |slice| {
                ExtTextOutW(
                    dc,
                    x,
                    y,
                    options,
                    rect,
                    slice.as_ptr(),
                    slice.len() as UINT,
                    null(),
                )
            })
            .unwrap_or_else(|| ExtTextOutA(dc, x, y, options, rect, text, length, dx));
        }
        let mut wide = Vec::new();
        let mut spans = Vec::new();
        if wide.try_reserve(bytes.len()).is_err() || spans.try_reserve(bytes.len()).is_err() {
            return ExtTextOutA(dc, x, y, options, rect, text, length, dx);
        }
        decode_bytes(bytes, &cfg.mappings, |unit, start, end| {
            wide.push(unit);
            spans.push((start, end));
        });
        let pdy = (options & ETO_PDY) != 0;
        let stride = if pdy { 2 } else { 1 };
        let src_dx = slice::from_raw_parts(dx, bytes.len() * stride);
        let mut wide_dx = Vec::new();
        if wide_dx.try_reserve_exact(wide.len() * stride).is_err() {
            return ExtTextOutA(dc, x, y, options, rect, text, length, dx);
        }
        let mut prev_span = (usize::MAX, usize::MAX);
        for &(start, end) in &spans {
            if (start, end) == prev_span {
                // Additional UTF-16 unit from the same ANSI span carries zero extra advance.
                wide_dx.extend(std::iter::repeat_n(0, stride));
                continue;
            }
            prev_span = (start, end);
            if pdy {
                let mut sum_x = 0i32;
                let mut sum_y = 0i32;
                for index in start..end {
                    sum_x = sum_x.saturating_add(src_dx[index * 2]);
                    sum_y = sum_y.saturating_add(src_dx[index * 2 + 1]);
                }
                wide_dx.push(sum_x);
                wide_dx.push(sum_y);
            } else {
                let mut sum_x = 0i32;
                for &delta in &src_dx[start..end] {
                    sum_x = sum_x.saturating_add(delta);
                }
                wide_dx.push(sum_x);
            }
        }
        ExtTextOutW(
            dc,
            x,
            y,
            options,
            rect,
            wide.as_ptr(),
            wide.len() as UINT,
            wide_dx.as_ptr(),
        )
    })
}

/// Decodes a 1- or 2-byte SJIS-tunnel/CP932 character and forwards to `GetGlyphOutlineW`.
///
/// # Safety
/// Arguments must satisfy `GetGlyphOutlineA`'s Windows ABI contract.
#[unsafe(export_name = "BridgeGetGlyphOutlineA")]
unsafe extern "system" fn bridge_get_glyph_outline_a(
    dc: HDC,
    character: UINT,
    format: UINT,
    metrics: *mut GLYPHMETRICS,
    buffer_size: DWORD,
    buffer: *mut c_void,
    matrix: *const MAT2,
) -> DWORD {
    ffi_guard(GDI_ERROR, || unsafe {
        if (format & GGO_GLYPH_INDEX) != 0 || character > 0xFFFF {
            return GetGlyphOutlineA(dc, character, format, metrics, buffer_size, buffer, matrix);
        }
        let wide_char = if character == 0 {
            0u16
        } else {
            let cfg = configuration();
            let (raw, len) = if character <= 0xFF {
                ([character as u8, 0], 1)
            } else {
                ([(character >> 8) as u8, (character & 0xFF) as u8], 2)
            };
            let mut decoded = 0u16;
            let mut has_value = false;
            decode_bytes(&raw[..len], &cfg.mappings, |unit, _, _| {
                if !has_value {
                    decoded = unit;
                    has_value = true;
                }
            });
            if has_value { decoded } else { character as u16 }
        };
        GetGlyphOutlineW(
            dc,
            wide_char as UINT,
            format,
            metrics,
            buffer_size,
            buffer,
            matrix,
        )
    })
}

/// Decodes SJIS-tunnel/CP932 text and forwards to `GetTextExtentPointW`.
///
/// # Safety
/// Arguments must satisfy `GetTextExtentPointA`'s Windows ABI contract.
#[unsafe(export_name = "BridgeGetTextExtentPointA")]
unsafe extern "system" fn bridge_get_text_extent_point_a(
    dc: HDC,
    text: *const u8,
    length: i32,
    size: *mut SIZE,
) -> BOOL {
    ffi_guard(0, || unsafe {
        if text.is_null() || length <= 0 {
            return GetTextExtentPointA(dc, text, length, size);
        }
        let bytes = slice::from_raw_parts(text, length as usize);
        let cfg = configuration();
        with_decoded_wide(bytes, &cfg.mappings, |slice| {
            GetTextExtentPointW(dc, slice.as_ptr(), slice.len() as i32, size)
        })
        .unwrap_or_else(|| GetTextExtentPointA(dc, text, length, size))
    })
}

/// Decodes SJIS-tunnel/CP932 text and forwards to `GetTextExtentPoint32W`.
///
/// # Safety
/// Arguments must satisfy `GetTextExtentPoint32A`'s Windows ABI contract.
#[unsafe(export_name = "BridgeGetTextExtentPoint32A")]
unsafe extern "system" fn bridge_get_text_extent_point32_a(
    dc: HDC,
    text: *const u8,
    length: i32,
    size: *mut SIZE,
) -> BOOL {
    ffi_guard(0, || unsafe {
        if text.is_null() || length <= 0 {
            return GetTextExtentPoint32A(dc, text, length, size);
        }
        let bytes = slice::from_raw_parts(text, length as usize);
        let cfg = configuration();
        with_decoded_wide(bytes, &cfg.mappings, |slice| {
            GetTextExtentPoint32W(dc, slice.as_ptr(), slice.len() as i32, size)
        })
        .unwrap_or_else(|| GetTextExtentPoint32A(dc, text, length, size))
    })
}

/// Decodes SJIS-tunnel/CP932 text and forwards to `GetTextExtentExPointW`, mapping
/// `fit` and partial extents back to ANSI byte offsets.
///
/// # Safety
/// Arguments must satisfy `GetTextExtentExPointA`'s Windows ABI contract.
#[unsafe(export_name = "BridgeGetTextExtentExPointA")]
unsafe extern "system" fn bridge_get_text_extent_ex_point_a(
    dc: HDC,
    text: *const u8,
    length: i32,
    max_extent: i32,
    fit: *mut i32,
    dx: *mut i32,
    size: *mut SIZE,
) -> BOOL {
    ffi_guard(0, || unsafe {
        if text.is_null() || length <= 0 {
            return GetTextExtentExPointA(dc, text, length, max_extent, fit, dx, size);
        }
        let bytes = slice::from_raw_parts(text, length as usize);
        let cfg = configuration();
        let mut wide = Vec::new();
        let mut spans = Vec::new();
        if wide.try_reserve(bytes.len()).is_err() || spans.try_reserve(bytes.len()).is_err() {
            return GetTextExtentExPointA(dc, text, length, max_extent, fit, dx, size);
        }
        decode_bytes(bytes, &cfg.mappings, |unit, start, end| {
            wide.push(unit);
            spans.push((start, end));
        });
        let mut wide_fit = 0i32;
        let fit_ptr = if fit.is_null() {
            null_mut()
        } else {
            &mut wide_fit as *mut i32
        };
        let mut wide_dx = if dx.is_null() {
            Vec::new()
        } else {
            match zeroed_vec::<i32>(wide.len()) {
                Some(buf) => buf,
                None => return GetTextExtentExPointA(dc, text, length, max_extent, fit, dx, size),
            }
        };
        let dx_ptr = if dx.is_null() {
            null_mut()
        } else {
            wide_dx.as_mut_ptr()
        };
        let ok = GetTextExtentExPointW(
            dc,
            wide.as_ptr(),
            wide.len() as i32,
            max_extent,
            fit_ptr,
            dx_ptr,
            size,
        );
        if ok != 0 {
            if !fit.is_null() {
                let count = (wide_fit.max(0) as usize).min(spans.len());
                *fit = if count == 0 {
                    0
                } else {
                    spans[count - 1].1 as i32
                };
            }
            if !dx.is_null() {
                // The caller supplies writable space and may leave its elements uninitialized.
                let out_dx = slice::from_raw_parts_mut(dx.cast::<MaybeUninit<i32>>(), bytes.len());
                for (&extent, &(start, end)) in wide_dx.iter().zip(&spans) {
                    out_dx[start..end].fill(MaybeUninit::new(extent));
                }
            }
        }
        ok
    })
}

// SAFETY: The CRT invokes this Windows entry point; it only stores the module handle
// and performs no I/O or GDI work under the OS loader lock.
#[unsafe(no_mangle)]
unsafe extern "system" fn DllMain(instance: HMODULE, reason: DWORD, _: *mut c_void) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
        MODULE_HANDLE.store(instance, Ordering::Relaxed);
    }
    1
}
