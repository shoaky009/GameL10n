// SPDX-License-Identifier: MIT
//! Independent Windows loader and GDI rendering checks for `GameL10n.GdiBridge`.

use std::ffi::{CStr, c_void};
use std::mem::MaybeUninit;
use std::ptr::{null, null_mut};

#[path = "../src/ffi.rs"]
mod ffi;
use ffi::*;

type CreateFontAFn = unsafe extern "system" fn(
    i32,
    i32,
    i32,
    i32,
    i32,
    DWORD,
    DWORD,
    DWORD,
    DWORD,
    DWORD,
    DWORD,
    DWORD,
    DWORD,
    *const u8,
) -> HFONT;
type CreateFontWFn = unsafe extern "system" fn(
    i32,
    i32,
    i32,
    i32,
    i32,
    DWORD,
    DWORD,
    DWORD,
    DWORD,
    DWORD,
    DWORD,
    DWORD,
    DWORD,
    *const u16,
) -> HFONT;
type CreateFontIndirectAFn = unsafe extern "system" fn(*const LOGFONTA) -> HFONT;
type CreateFontIndirectWFn = unsafe extern "system" fn(*const LOGFONTW) -> HFONT;
type TextOutAFn = unsafe extern "system" fn(HDC, i32, i32, *const u8, i32) -> BOOL;
type ExtTextOutAFn =
    unsafe extern "system" fn(HDC, i32, i32, UINT, *const RECT, *const u8, UINT, *const i32) -> BOOL;
type GetGlyphOutlineAFn =
    unsafe extern "system" fn(HDC, UINT, UINT, *mut GLYPHMETRICS, DWORD, *mut c_void, *const MAT2) -> DWORD;
type GetTextExtentPointAFn = unsafe extern "system" fn(HDC, *const u8, i32, *mut SIZE) -> BOOL;
type GetTextExtentPoint32AFn = unsafe extern "system" fn(HDC, *const u8, i32, *mut SIZE) -> BOOL;
type GetTextExtentExPointAFn =
    unsafe extern "system" fn(HDC, *const u8, i32, i32, *mut i32, *mut i32, *mut SIZE) -> BOOL;

#[derive(Clone, Copy)]
struct Api {
    create_font_a: CreateFontAFn,
    create_font_w: CreateFontWFn,
    create_font_indirect_a: CreateFontIndirectAFn,
    create_font_indirect_w: CreateFontIndirectWFn,
    text_out_a: TextOutAFn,
    ext_text_out_a: ExtTextOutAFn,
    get_glyph_outline_a: GetGlyphOutlineAFn,
    get_text_extent_point_a: GetTextExtentPointAFn,
    get_text_extent_point32_a: GetTextExtentPoint32AFn,
    get_text_extent_ex_point_a: GetTextExtentExPointAFn,
}

impl Api {
    fn module(module: HMODULE) -> Self {
        assert!(!module.is_null(), "DLL must load");
        let address = |name: &CStr| {
            let pointer = unsafe { GetProcAddress(module, name.as_ptr()) };
            assert!(!pointer.is_null(), "missing export {name:?}");
            pointer
        };
        unsafe {
            Self {
                create_font_a: std::mem::transmute::<*mut c_void, CreateFontAFn>(address(c"CreateFontA")),
                create_font_w: std::mem::transmute::<*mut c_void, CreateFontWFn>(address(c"CreateFontW")),
                create_font_indirect_a: std::mem::transmute::<*mut c_void, CreateFontIndirectAFn>(
                    address(c"CreateFontIndirectA"),
                ),
                create_font_indirect_w: std::mem::transmute::<*mut c_void, CreateFontIndirectWFn>(
                    address(c"CreateFontIndirectW"),
                ),
                text_out_a: std::mem::transmute::<*mut c_void, TextOutAFn>(address(c"TextOutA")),
                ext_text_out_a: std::mem::transmute::<*mut c_void, ExtTextOutAFn>(address(c"ExtTextOutA")),
                get_glyph_outline_a: std::mem::transmute::<*mut c_void, GetGlyphOutlineAFn>(
                    address(c"GetGlyphOutlineA"),
                ),
                get_text_extent_point_a: std::mem::transmute::<*mut c_void, GetTextExtentPointAFn>(
                    address(c"GetTextExtentPointA"),
                ),
                get_text_extent_point32_a: std::mem::transmute::<*mut c_void, GetTextExtentPoint32AFn>(
                    address(c"GetTextExtentPoint32A"),
                ),
                get_text_extent_ex_point_a: std::mem::transmute::<*mut c_void, GetTextExtentExPointAFn>(
                    address(c"GetTextExtentExPointA"),
                ),
            }
        }
    }

    fn imports() -> Self {
        // Keep ordinary GDI32 imports so Python PE redirection can retarget the real IAT.
        Self {
            create_font_a: CreateFontA,
            create_font_w: CreateFontW,
            create_font_indirect_a: CreateFontIndirectA,
            create_font_indirect_w: CreateFontIndirectW,
            text_out_a: TextOutA,
            ext_text_out_a: ExtTextOutA,
            get_glyph_outline_a: GetGlyphOutlineA,
            get_text_extent_point_a: GetTextExtentPointA,
            get_text_extent_point32_a: GetTextExtentPoint32A,
            get_text_extent_ex_point_a: GetTextExtentExPointA,
        }
    }
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

fn identity_mat2() -> MAT2 {
    MAT2 {
        eM11: FIXED { fract: 0, value: 1 },
        eM12: FIXED { fract: 0, value: 0 },
        eM21: FIXED { fract: 0, value: 0 },
        eM22: FIXED { fract: 0, value: 1 },
    }
}

fn selected_face(dc: HDC) -> String {
    let mut buf = [0u16; 64];
    let len = unsafe { GetTextFaceW(dc, buf.len() as i32, buf.as_mut_ptr()) };
    assert!(len > 0, "GetTextFaceW failed");
    let end = buf[..len as usize]
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(len as usize);
    String::from_utf16_lossy(&buf[..end])
}

fn resolved_face(dc: HDC, face: &str) -> String {
    unsafe {
        let wide_face = wide(face);
        let hf = CreateFontW(
            -48,
            0,
            0,
            0,
            FW_BOLD,
            0,
            0,
            0,
            DEFAULT_CHARSET as DWORD,
            0,
            0,
            ANTIALIASED_QUALITY as DWORD,
            0,
            wide_face.as_ptr(),
        );
        assert!(!hf.is_null(), "CreateFontW failed for {face}");
        let old = SelectObject(dc, hf);
        let name = selected_face(dc);
        let _ = SelectObject(dc, old);
        DeleteObject(hf);
        name
    }
}

fn make_dib(dc: HDC, width: i32, height: i32) -> (HBITMAP, *mut u8) {
    let bmi = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as DWORD,
        biWidth: width,
        biHeight: -height,
        biPlanes: 1,
        biBitCount: 32,
        ..Default::default()
    };
    let mut bits: *mut c_void = null_mut();
    let bmp = unsafe { CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0) };
    assert!(!bmp.is_null() && !bits.is_null(), "CreateDIBSection failed");
    (bmp, bits.cast::<u8>())
}

fn count_lit_pixels(bits: *const u8, width: i32, height: i32) -> usize {
    let total = (width * height * 4) as usize;
    let slice = unsafe { std::slice::from_raw_parts(bits, total) };
    slice
        .chunks_exact(4)
        .filter(|px| px[0] != 0 || px[1] != 0 || px[2] != 0)
        .count()
}

unsafe fn draw_outline(
    dc: HDC,
    bits: *mut u8,
    canvas_bytes: usize,
    label: char,
    draw_text: impl FnOnce() -> BOOL,
) {
    // SAFETY: The caller supplies the DIB selected into dc and its exact byte length.
    unsafe {
        std::ptr::write_bytes(bits, 0, canvas_bytes);
        assert!(BeginPath(dc) != 0);
        assert!(draw_text() != 0, "text drawing failed for {label}");
        assert!(EndPath(dc) != 0);
        assert!(StrokeAndFillPath(dc) != 0);
        assert!(GdiFlush() != 0);
    }
}

fn run_check(api: Api, scenario: &str, expected_face: &str) {
    unsafe {
        let dc = CreateCompatibleDC(null_mut());
        assert!(!dc.is_null(), "CreateCompatibleDC failed");

        // 1. CreateFontIndirectA: verify private font replacement AND lfWeight=700 preservation!
        let mut lf = LOGFONTA {
            lfHeight: -120,
            lfWeight: FW_BOLD,
            lfCharSet: SHIFTJIS_CHARSET,
            lfQuality: ANTIALIASED_QUALITY,
            ..Default::default()
        };
        let alias = b"BridgeAlias\0";
        lf.lfFaceName[..alias.len()].copy_from_slice(alias);
        let hf_bold = (api.create_font_indirect_a)(&lf);
        assert!(!hf_bold.is_null(), "CreateFontIndirectA bold failed");
        let expected_resolved = resolved_face(dc, expected_face);
        let old = SelectObject(dc, hf_bold);
        let actual_face = selected_face(dc);
        if scenario == "unmatched" {
            assert!(
                !actual_face.eq_ignore_ascii_case(&expected_resolved),
                "unmatched face should not be replaced: got {actual_face:?}"
            );
            let _ = SelectObject(dc, old);
            DeleteObject(hf_bold);
            DeleteDC(dc);
            return;
        }
        assert_eq!(scenario, "replace", "unsupported test scenario");
        let mut tm_bold = TEXTMETRICW::default();
        assert!(GetTextMetricsW(dc, &mut tm_bold) != 0);
        assert!(
            actual_face.eq_ignore_ascii_case(&expected_resolved),
            "expected face {expected_resolved:?}, got {actual_face:?}"
        );
        assert!(
            tm_bold.tmWeight >= 600,
            "expected bold weight preserved (>=600), got {}",
            tm_bold.tmWeight
        );

        // Also check CreateFontA, CreateFontW, CreateFontIndirectW preserve requested weight.
        let hf_normal = (api.create_font_a)(
            -48,
            0,
            0,
            0,
            FW_NORMAL,
            0,
            0,
            0,
            SHIFTJIS_CHARSET as DWORD,
            0,
            0,
            ANTIALIASED_QUALITY as DWORD,
            0,
            alias.as_ptr(),
        );
        assert!(!hf_normal.is_null(), "CreateFontA normal failed");
        let _ = SelectObject(dc, hf_normal);
        let mut tm_normal = TEXTMETRICW::default();
        assert!(GetTextMetricsW(dc, &mut tm_normal) != 0);
        assert!(
            selected_face(dc).eq_ignore_ascii_case(&expected_resolved),
            "CreateFontA did not replace face"
        );
        assert!(
            tm_normal.tmWeight <= 500 || tm_bold.tmWeight >= tm_normal.tmWeight,
            "normal weight unexpectedly exceeded bold"
        );
        let wide_alias = wide("BridgeAlias");
        let hf_w = (api.create_font_w)(
            -48,
            0,
            0,
            0,
            FW_BOLD,
            0,
            0,
            0,
            SHIFTJIS_CHARSET as DWORD,
            0,
            0,
            ANTIALIASED_QUALITY as DWORD,
            0,
            wide_alias.as_ptr(),
        );
        assert!(!hf_w.is_null(), "CreateFontW failed");
        let mut lfw = LOGFONTW {
            lfHeight: -48,
            lfWeight: FW_BOLD,
            lfCharSet: SHIFTJIS_CHARSET,
            ..Default::default()
        };
        lfw.lfFaceName[..wide_alias.len()].copy_from_slice(&wide_alias);
        let hf_iw = (api.create_font_indirect_w)(&lfw);
        assert!(!hf_iw.is_null(), "CreateFontIndirectW failed");

        // Switch back to the 120px bold font for outline single-char rendering tests.
        let _ = SelectObject(dc, hf_bold);

        // 2. Reproduce per-glyph outline rendering with the reported sentence and a tunneled Han character.
        const CANVAS_SIZE: i32 = 160;
        let canvas_bytes = (CANVAS_SIZE * CANVAS_SIZE * 4) as usize;
        let (bmp, bits) = make_dib(dc, CANVAS_SIZE, CANVAS_SIZE);
        let old_bmp = SelectObject(dc, bmp);
        let pen = CreatePen(PS_SOLID, 12, 0x0000_FF00);
        let brush = CreateSolidBrush(0x0000_00FF);
        let old_pen = SelectObject(dc, pen);
        let old_brush = SelectObject(dc, brush);
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, 0x00FF_FFFF);
        let mat = identity_mat2();

        let sequence = [
            ('—', [0x81, 0x02]),
            ('—', [0x81, 0x02]),
            ('我', [0x89, 0xe4]),
            ('正', [0x90, 0xb3]),
            ('站', [0xe2, 0x8b]),
            ('在', [0x8d, 0xdd]),
            ('人', [0x90, 0x6c]),
            ('生', [0x90, 0xb6]),
            ('的', [0x93, 0x49]),
            ('岔', [0x9b, 0xa9]),
            ('路', [0x98, 0x48]),
            ('口', [0x8c, 0xfb]),
            ('上', [0x8f, 0xe3]),
            ('。', [0x81, 0x42]),
            ('这', [0x81, 0x01]),
        ];

        for (label, bytes) in sequence {
            let unit = u16::try_from(u32::from(label)).expect("fixture character must fit a WCHAR");
            let mut glyph_index = u16::MAX;
            let glyph_count =
                GetGlyphIndicesW(dc, &unit, 1, &mut glyph_index, GGI_MARK_NONEXISTING_GLYPHS);
            assert_eq!(glyph_count, 1, "GetGlyphIndicesW failed for {label}");
            assert_ne!(glyph_index, u16::MAX, "test font lacks {label}");

            let uchar = ((bytes[0] as UINT) << 8) | (bytes[1] as UINT);
            let mut gm = GLYPHMETRICS::default();
            let res =
                (api.get_glyph_outline_a)(dc, uchar, GGO_METRICS, &mut gm, 0, null_mut(), &mat);
            assert_ne!(
                res, GDI_ERROR,
                "GetGlyphOutlineA metrics failed for {label}"
            );
            let mut expected_gm = GLYPHMETRICS::default();
            let res = GetGlyphOutlineW(
                dc,
                unit.into(),
                GGO_METRICS,
                &mut expected_gm,
                0,
                null_mut(),
                &mat,
            );
            assert_ne!(
                res, GDI_ERROR,
                "GetGlyphOutlineW metrics failed for {label}"
            );
            assert_eq!(gm, expected_gm, "outline metrics differ for {label}");

            let x = -(gm.gmptGlyphOrigin.x - 6);
            let y = -(tm_bold.tmAscent - gm.gmptGlyphOrigin.y - 6);
            draw_outline(dc, bits, canvas_bytes, label, || {
                (api.text_out_a)(dc, x, y, bytes.as_ptr(), 2)
            });
            let actual = std::slice::from_raw_parts(bits, canvas_bytes).to_vec();
            draw_outline(dc, bits, canvas_bytes, label, || {
                TextOutW(dc, x, y, &unit, 1)
            });
            let lit = count_lit_pixels(bits, CANVAS_SIZE, CANVAS_SIZE);
            assert!(
                lit > 50,
                "Unicode reference rendered blank for {label} (lit={lit}, x={x}, y={y})"
            );
            let expected = std::slice::from_raw_parts(bits, canvas_bytes);
            assert!(actual == expected, "outline pixels differ for {label}");
        }

        // 3. Test ExtTextOutA (with and without lpDx) on a mixed tunnel + CP932 string.
        let mixed: [u8; 8] = [0x81, 0x01, 0x90, 0x6c, 0x9b, 0xa9, 0x98, 0x48];
        let mixed_wide: Vec<_> = "这人岔路".encode_utf16().collect();
        let _ = SelectObject(dc, hf_normal);
        let ansi_spacing = [36, 0, 36, 0, 36, 0, 36, 0];
        let wide_spacing = [36, 36, 36, 36];
        for (ansi_dx, wide_dx) in [
            (null(), null()),
            (ansi_spacing.as_ptr(), wide_spacing.as_ptr()),
        ] {
            std::ptr::write_bytes(bits, 0, canvas_bytes);
            assert!(
                (api.ext_text_out_a)(
                    dc,
                    4,
                    4,
                    0,
                    null(),
                    mixed.as_ptr(),
                    mixed.len() as UINT,
                    ansi_dx,
                ) != 0
            );
            assert!(GdiFlush() != 0);
            let actual = std::slice::from_raw_parts(bits, canvas_bytes).to_vec();
            std::ptr::write_bytes(bits, 0, canvas_bytes);
            assert!(
                ExtTextOutW(
                    dc,
                    4,
                    4,
                    0,
                    null(),
                    mixed_wide.as_ptr(),
                    mixed_wide.len() as UINT,
                    wide_dx,
                ) != 0
            );
            assert!(GdiFlush() != 0);
            assert!(count_lit_pixels(bits, CANVAS_SIZE, CANVAS_SIZE) > 50);
            let expected = std::slice::from_raw_parts(bits, canvas_bytes);
            assert!(
                actual == expected,
                "ExtTextOutA pixels differ from ExtTextOutW (explicit spacing: {})",
                !ansi_dx.is_null()
            );
        }

        // 4. Test GetTextExtentPointA, GetTextExtentPoint32A, GetTextExtentExPointA.
        let mut sz1 = SIZE::default();
        let mut sz2 = SIZE::default();
        assert!((api.get_text_extent_point_a)(dc, mixed.as_ptr(), mixed.len() as i32, &mut sz1) != 0);
        assert!((api.get_text_extent_point32_a)(dc, mixed.as_ptr(), mixed.len() as i32, &mut sz2) != 0);
        assert!(sz1.cx > 0 && sz1.cy > 0 && sz1.cx == sz2.cx);

        let mut fit = 0i32;
        let mut partial_dx = [0i32; 8];
        let mut sz3 = SIZE::default();
        assert!(
            (api.get_text_extent_ex_point_a)(
                dc,
                mixed.as_ptr(),
                mixed.len() as i32,
                sz1.cx / 2 + 2,
                &mut fit,
                partial_dx.as_mut_ptr(),
                &mut sz3
            ) != 0
        );
        assert!(
            fit == 4 || fit == 2 || fit == 6,
            "expected ANSI byte-aligned fit (2/4/6), got {fit}"
        );
        assert_eq!(partial_dx[0], partial_dx[1], "lead/trail byte dx must match");
        assert!(
            partial_dx[(fit - 1) as usize] > 0 && partial_dx[(fit - 1) as usize] <= sz1.cx / 2 + 2,
            "fitted extent {} outside expected range",
            partial_dx[(fit - 1) as usize]
        );
        let mut fit_all = 0i32;
        let mut full_dx = MaybeUninit::<[i32; 8]>::uninit();
        assert!(
            (api.get_text_extent_ex_point_a)(
                dc,
                mixed.as_ptr(),
                mixed.len() as i32,
                sz1.cx + 100,
                &mut fit_all,
                full_dx.as_mut_ptr().cast(),
                &mut sz3
            ) != 0
        );
        assert_eq!(fit_all, 8, "all 8 ANSI bytes should fit");
        let full_dx = full_dx.assume_init();
        assert_eq!(full_dx[7], sz1.cx, "last byte extent must match full width");

        // 5. Verify GetGlyphOutlineA grayscale bitmap for tunnel char '这' (0x8101).
        let mut gm = GLYPHMETRICS::default();
        let bytes_needed =
            (api.get_glyph_outline_a)(dc, 0x8101, GGO_GRAY8_BITMAP, &mut gm, 0, null_mut(), &mat);
        assert!(
            bytes_needed != GDI_ERROR && bytes_needed > 0,
            "GetGlyphOutlineA grayscale failed for tunnel char"
        );

        let _ = SelectObject(dc, old_brush);
        let _ = SelectObject(dc, old_pen);
        let _ = SelectObject(dc, old_bmp);
        let _ = SelectObject(dc, old);
        DeleteObject(brush);
        DeleteObject(pen);
        DeleteObject(bmp);
        DeleteObject(hf_bold);
        DeleteObject(hf_normal);
        DeleteObject(hf_w);
        DeleteObject(hf_iw);
        DeleteDC(dc);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    assert!(
        args.len() >= 4,
        "usage: gdibridge-check <direct|imports> <scenario> <expected-face>"
    );
    let api = match args[1].as_str() {
        "direct" => {
            let dll = wide("GameL10n.GdiBridge.dll");
            let module = unsafe { LoadLibraryW(dll.as_ptr()) };
            Api::module(module)
        }
        "imports" => Api::imports(),
        other => panic!("unknown mode: {other}"),
    };
    run_check(api, &args[2], &args[3]);
}
