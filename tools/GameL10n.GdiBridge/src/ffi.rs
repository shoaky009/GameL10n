// SPDX-License-Identifier: MIT
//! Windows x86 ABI declarations shared by the GDI text bridge and its native checks.

// The names match the Windows SDK; each consumer uses a different API subset.
#![allow(
    non_snake_case,
    non_upper_case_globals,
    clippy::upper_case_acronyms,
    dead_code
)]

use std::ffi::{c_char, c_void};

pub type BOOL = i32;
pub type DWORD = u32;
pub type UINT = u32;
pub type HANDLE = *mut c_void;
pub type HDC = *mut c_void;
pub type HMODULE = *mut c_void;
pub type HFONT = *mut c_void;
pub type HBITMAP = *mut c_void;
pub type HPEN = *mut c_void;
pub type HBRUSH = *mut c_void;
pub type HGDIOBJ = *mut c_void;
pub type COLORREF = u32;

pub const LF_FACESIZE: usize = 32;
pub const FW_NORMAL: i32 = 400;
pub const FW_BOLD: i32 = 700;
pub const DEFAULT_CHARSET: u8 = 1;
pub const SHIFTJIS_CHARSET: u8 = 128;
pub const ANTIALIASED_QUALITY: u8 = 4;
pub const FR_PRIVATE: DWORD = 0x10;
pub const CP_ACP: UINT = 0;
pub const CP_SJIS: UINT = 932;
pub const MB_ERR_INVALID_CHARS: DWORD = 0x0000_0008;
pub const CSTR_EQUAL: i32 = 2;
pub const INVALID_FILE_ATTRIBUTES: DWORD = u32::MAX;
pub const FILE_ATTRIBUTE_DIRECTORY: DWORD = 0x10;
pub const INVALID_HANDLE_VALUE: HANDLE = -1isize as HANDLE;
pub const GENERIC_READ: DWORD = 0x8000_0000;
pub const FILE_SHARE_READ: DWORD = 0x0000_0001;
pub const OPEN_EXISTING: DWORD = 3;
pub const FILE_ATTRIBUTE_NORMAL: DWORD = 0x80;
pub const DLL_PROCESS_ATTACH: DWORD = 1;
pub const ETO_GLYPH_INDEX: UINT = 0x0010;
pub const ETO_PDY: UINT = 0x2000;
pub const GGO_METRICS: UINT = 0;
pub const GGO_GRAY8_BITMAP: UINT = 6;
pub const GGO_GLYPH_INDEX: UINT = 0x0080;
pub const GGI_MARK_NONEXISTING_GLYPHS: DWORD = 1;
pub const GDI_ERROR: DWORD = 0xFFFF_FFFF;
pub const TRANSPARENT: i32 = 1;
pub const PS_SOLID: i32 = 0;
pub const DIB_RGB_COLORS: UINT = 0;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct LOGFONTA {
    pub lfHeight: i32,
    pub lfWidth: i32,
    pub lfEscapement: i32,
    pub lfOrientation: i32,
    pub lfWeight: i32,
    pub lfItalic: u8,
    pub lfUnderline: u8,
    pub lfStrikeOut: u8,
    pub lfCharSet: u8,
    pub lfOutPrecision: u8,
    pub lfClipPrecision: u8,
    pub lfQuality: u8,
    pub lfPitchAndFamily: u8,
    pub lfFaceName: [u8; LF_FACESIZE],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct LOGFONTW {
    pub lfHeight: i32,
    pub lfWidth: i32,
    pub lfEscapement: i32,
    pub lfOrientation: i32,
    pub lfWeight: i32,
    pub lfItalic: u8,
    pub lfUnderline: u8,
    pub lfStrikeOut: u8,
    pub lfCharSet: u8,
    pub lfOutPrecision: u8,
    pub lfClipPrecision: u8,
    pub lfQuality: u8,
    pub lfPitchAndFamily: u8,
    pub lfFaceName: [u16; LF_FACESIZE],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SIZE {
    pub cx: i32,
    pub cy: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct RECT {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct POINT {
    pub x: i32,
    pub y: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GLYPHMETRICS {
    pub gmBlackBoxX: UINT,
    pub gmBlackBoxY: UINT,
    pub gmptGlyphOrigin: POINT,
    pub gmCellIncX: i16,
    pub gmCellIncY: i16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FIXED {
    pub fract: u16,
    pub value: i16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MAT2 {
    pub eM11: FIXED,
    pub eM12: FIXED,
    pub eM21: FIXED,
    pub eM22: FIXED,
}

#[repr(C)]
#[derive(Default)]
pub struct TEXTMETRICW {
    pub tmHeight: i32,
    pub tmAscent: i32,
    pub tmDescent: i32,
    pub tmInternalLeading: i32,
    pub tmExternalLeading: i32,
    pub tmAveCharWidth: i32,
    pub tmMaxCharWidth: i32,
    pub tmWeight: i32,
    pub tmOverhang: i32,
    pub tmDigitizedAspectX: i32,
    pub tmDigitizedAspectY: i32,
    pub tmFirstChar: u16,
    pub tmLastChar: u16,
    pub tmDefaultChar: u16,
    pub tmBreakChar: u16,
    pub tmItalic: u8,
    pub tmUnderlined: u8,
    pub tmStruckOut: u8,
    pub tmPitchAndFamily: u8,
    pub tmCharSet: u8,
}

#[repr(C)]
#[derive(Default)]
pub struct BITMAPINFOHEADER {
    pub biSize: DWORD,
    pub biWidth: i32,
    pub biHeight: i32,
    pub biPlanes: u16,
    pub biBitCount: u16,
    pub biCompression: DWORD,
    pub biSizeImage: DWORD,
    pub biXPelsPerMeter: i32,
    pub biYPelsPerMeter: i32,
    pub biClrUsed: DWORD,
    pub biClrImportant: DWORD,
}

// Compile-time ABI layout checks against Windows x86 SDK definitions.
const _: () = {
    assert!(size_of::<usize>() == 4);
    assert!(size_of::<LOGFONTA>() == 60);
    assert!(size_of::<LOGFONTW>() == 92);
    assert!(std::mem::offset_of!(LOGFONTA, lfFaceName) == 28);
    assert!(std::mem::offset_of!(LOGFONTW, lfFaceName) == 28);
    assert!(size_of::<SIZE>() == 8);
    assert!(size_of::<RECT>() == 16);
    assert!(size_of::<POINT>() == 8);
    assert!(size_of::<GLYPHMETRICS>() == 20);
    assert!(size_of::<MAT2>() == 16);
    assert!(size_of::<TEXTMETRICW>() == 60);
    assert!(size_of::<BITMAPINFOHEADER>() == 40);
};

#[link(name = "kernel32")]
unsafe extern "system" {
    pub fn GetModuleFileNameW(module: HMODULE, filename: *mut u16, size: DWORD) -> DWORD;
    pub fn GetProcAddress(module: HMODULE, name: *const c_char) -> *mut c_void;
    pub fn LoadLibraryW(name: *const u16) -> HMODULE;
    pub fn GetPrivateProfileStringW(
        section: *const u16,
        key: *const u16,
        default: *const u16,
        value: *mut u16,
        size: DWORD,
        filename: *const u16,
    ) -> DWORD;
    pub fn GetFileAttributesW(filename: *const u16) -> DWORD;
    pub fn CompareStringOrdinal(
        left: *const u16,
        left_count: i32,
        right: *const u16,
        right_count: i32,
        ignore_case: BOOL,
    ) -> i32;
    pub fn MultiByteToWideChar(
        code_page: UINT,
        flags: DWORD,
        input: *const u8,
        input_count: i32,
        output: *mut u16,
        output_count: i32,
    ) -> i32;
    pub fn CreateFileW(
        filename: *const u16,
        access: DWORD,
        share_mode: DWORD,
        security: *mut c_void,
        disposition: DWORD,
        flags: DWORD,
        template: HANDLE,
    ) -> HANDLE;
    pub fn GetFileSizeEx(file: HANDLE, size: *mut i64) -> BOOL;
    pub fn ReadFile(
        file: HANDLE,
        buffer: *mut c_void,
        length: DWORD,
        read: *mut DWORD,
        overlapped: *mut c_void,
    ) -> BOOL;
    pub fn CloseHandle(handle: HANDLE) -> BOOL;
}

#[link(name = "gdi32")]
unsafe extern "system" {
    pub fn AddFontResourceExW(name: *const u16, flags: DWORD, reserved: *mut c_void) -> i32;
    pub fn CreateFontA(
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
    ) -> HFONT;
    pub fn CreateFontW(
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
    ) -> HFONT;
    pub fn CreateFontIndirectA(font: *const LOGFONTA) -> HFONT;
    pub fn CreateFontIndirectW(font: *const LOGFONTW) -> HFONT;
    pub fn TextOutA(dc: HDC, x: i32, y: i32, text: *const u8, length: i32) -> BOOL;
    pub fn TextOutW(dc: HDC, x: i32, y: i32, text: *const u16, length: i32) -> BOOL;
    pub fn ExtTextOutA(
        dc: HDC,
        x: i32,
        y: i32,
        options: UINT,
        rect: *const RECT,
        text: *const u8,
        length: UINT,
        dx: *const i32,
    ) -> BOOL;
    pub fn ExtTextOutW(
        dc: HDC,
        x: i32,
        y: i32,
        options: UINT,
        rect: *const RECT,
        text: *const u16,
        length: UINT,
        dx: *const i32,
    ) -> BOOL;
    pub fn GetGlyphOutlineA(
        dc: HDC,
        character: UINT,
        format: UINT,
        metrics: *mut GLYPHMETRICS,
        buffer_size: DWORD,
        buffer: *mut c_void,
        matrix: *const MAT2,
    ) -> DWORD;
    pub fn GetGlyphOutlineW(
        dc: HDC,
        character: UINT,
        format: UINT,
        metrics: *mut GLYPHMETRICS,
        buffer_size: DWORD,
        buffer: *mut c_void,
        matrix: *const MAT2,
    ) -> DWORD;
    pub fn GetTextExtentPointA(dc: HDC, text: *const u8, length: i32, size: *mut SIZE) -> BOOL;
    pub fn GetTextExtentPointW(dc: HDC, text: *const u16, length: i32, size: *mut SIZE) -> BOOL;
    pub fn GetTextExtentPoint32A(dc: HDC, text: *const u8, length: i32, size: *mut SIZE) -> BOOL;
    pub fn GetTextExtentPoint32W(dc: HDC, text: *const u16, length: i32, size: *mut SIZE) -> BOOL;
    pub fn GetTextExtentExPointA(
        dc: HDC,
        text: *const u8,
        length: i32,
        max_extent: i32,
        fit: *mut i32,
        dx: *mut i32,
        size: *mut SIZE,
    ) -> BOOL;
    pub fn GetTextExtentExPointW(
        dc: HDC,
        text: *const u16,
        length: i32,
        max_extent: i32,
        fit: *mut i32,
        dx: *mut i32,
        size: *mut SIZE,
    ) -> BOOL;
    pub fn CreateCompatibleDC(dc: HDC) -> HDC;
    pub fn DeleteDC(dc: HDC) -> BOOL;
    pub fn SelectObject(dc: HDC, object: HGDIOBJ) -> HGDIOBJ;
    pub fn DeleteObject(object: HGDIOBJ) -> BOOL;
    pub fn GetTextFaceW(dc: HDC, count: i32, name: *mut u16) -> i32;
    pub fn GetTextMetricsW(dc: HDC, metrics: *mut TEXTMETRICW) -> BOOL;
    pub fn GetGlyphIndicesW(
        dc: HDC,
        text: *const u16,
        count: i32,
        indices: *mut u16,
        flags: DWORD,
    ) -> DWORD;
    pub fn CreateDIBSection(
        dc: HDC,
        info: *const BITMAPINFOHEADER,
        usage: UINT,
        bits: *mut *mut c_void,
        section: HANDLE,
        offset: DWORD,
    ) -> HBITMAP;
    pub fn BeginPath(dc: HDC) -> BOOL;
    pub fn EndPath(dc: HDC) -> BOOL;
    pub fn StrokeAndFillPath(dc: HDC) -> BOOL;
    pub fn GdiFlush() -> BOOL;
    pub fn CreatePen(style: i32, width: i32, color: COLORREF) -> HPEN;
    pub fn CreateSolidBrush(color: COLORREF) -> HBRUSH;
    pub fn SetBkMode(dc: HDC, mode: i32) -> i32;
    pub fn SetTextColor(dc: HDC, color: COLORREF) -> COLORREF;
}
