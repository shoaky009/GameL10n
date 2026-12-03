use std::{fs, path::Path};

use freetype::{Bitmap, Face, Library, RenderMode, bitmap::PixelMode, face::LoadFlag, ffi};

const MAX_GLYPH_PIXELS: usize = 1 << 20;

pub(crate) struct Font(Face);

pub(crate) struct Glyph {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) origin_x: i32,
    pub(crate) origin_y: i32,
    pub(crate) advance_x: i32,
    pub(crate) pixels: Vec<u8>,
}

impl Font {
    pub(crate) fn open(path: &Path, face_index: u32) -> Result<Self, String> {
        // FreeType packs named variation instances into the upper bits of its face index.
        let index = u16::try_from(face_index).map_err(|_| "字体面索引不能超过 65535。")?;
        let metadata =
            fs::metadata(path).map_err(|e| format!("无法读取字体 {}：{e}", path.display()))?;
        if !metadata.is_file() {
            return Err("需要普通字体文件。".into());
        }
        let library = Library::init().map_err(|e| e.to_string())?;
        let face = library
            .new_face(path, index as isize)
            .map_err(|e| format!("无法打开字体面 {face_index}：{e}"))?;
        if !face.is_sfnt() || !face.is_scalable() {
            return Err("需要可缩放的 OpenType 或 TrueType 字体面。".into());
        }
        // On open, FreeType selects the best available Unicode cmap (preferring full UCS-4).
        let unicode = (0..face.num_charmaps()).any(|i| {
            let map = face.get_charmap(i as isize);
            map.raw() == face.raw().charmap && map.encoding() == ffi::FT_ENCODING_UNICODE
        });
        if !unicode {
            return Err("字体面缺少 Unicode 字符映射。".into());
        }
        Ok(Self(face))
    }

    pub(crate) fn info(&self) -> super::Response {
        let flags = self.0.style_flags();
        super::Response::Face {
            family: self.0.family_name().unwrap_or_default(),
            count: i64::from(self.0.num_faces()),
            bold: flags.contains(freetype::face::StyleFlag::BOLD),
            italic: flags.contains(freetype::face::StyleFlag::ITALIC),
        }
    }

    pub(crate) fn covers(&self, ch: char) -> bool {
        self.0.get_char_index(ch as usize).is_some()
    }

    pub(crate) fn set_size(&mut self, em_pixels: u32) -> Result<(), String> {
        self.0
            .set_pixel_sizes(0, em_pixels)
            .map_err(|e| e.to_string())
    }

    pub(crate) fn render(&self, ch: char) -> Result<Glyph, String> {
        let index = self
            .0
            .get_char_index(ch as usize)
            .ok_or_else(|| format!("字体面缺少字符 U+{:04X}。", ch as u32))?;
        self.0
            .load_glyph(index, LoadFlag::NO_BITMAP)
            .map_err(|e| format!("无法载入字形 U+{:04X}：{e}", ch as u32))?;
        let slot = self.0.glyph();
        // Bound FreeType's raster allocation before rendering irregular, oversized outlines.
        let bounds = slot
            .get_glyph()
            .map_err(|e| e.to_string())?
            .get_cbox(ffi::FT_GLYPH_BBOX_PIXELS);
        let width = bounds.xMax.abs_diff(bounds.xMin) as usize;
        let height = bounds.yMax.abs_diff(bounds.yMin) as usize;
        if width.saturating_mul(height) > MAX_GLYPH_PIXELS {
            return Err("单个字形位图超过 1,048,576 像素。".into());
        }
        slot.render_glyph(RenderMode::Normal)
            .map_err(|e| format!("无法绘制字形 U+{:04X}：{e}", ch as u32))?;
        let bitmap = slot.bitmap();
        let width = usize::try_from(bitmap.width()).map_err(|_| "字形宽度无效。")?;
        let height = usize::try_from(bitmap.rows()).map_err(|_| "字形高度无效。")?;
        let pixels = gray_pixels(&bitmap, width, height)?;
        Ok(Glyph {
            width,
            height,
            origin_x: slot.bitmap_left(),
            origin_y: slot.bitmap_top(),
            advance_x: i32::try_from(slot.advance().x / 64)
                .map_err(|_| "字形推进宽度超出范围。")?,
            pixels,
        })
    }
}

fn gray_pixels(bitmap: &Bitmap, width: usize, height: usize) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Ok(Vec::new());
    }
    let pitch = bitmap.pitch();
    let stride = pitch.unsigned_abs() as usize;
    if bitmap.pixel_mode().map_err(|e| e.to_string())? != PixelMode::Gray
        || stride < width
        || stride.saturating_mul(height) > MAX_GLYPH_PIXELS
    {
        return Err("灰度字形位图布局无效。".into());
    }
    let levels = bitmap.raw().num_grays;
    if !(2..=256).contains(&levels) {
        return Err("字形位图的灰阶数无效。".into());
    }
    let max_gray = (levels - 1) as u16;
    let data = bitmap.buffer();
    let mut pixels = Vec::with_capacity(width * height);
    for y in 0..height {
        let row = if pitch < 0 { height - 1 - y } else { y };
        let start = row * stride;
        pixels.extend(
            data[start..start + width].iter().map(|&value| {
                ((u16::from(value).min(max_gray) * 64 + max_gray / 2) / max_gray) as u8
            }),
        );
    }
    Ok(pixels)
}
