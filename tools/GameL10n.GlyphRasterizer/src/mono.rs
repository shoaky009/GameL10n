use crate::font::Glyph;

/// Fits an outline glyph into the ink bounds of a bottom-up, 1-bpp FNL cell.
pub(crate) fn fit_reference(
    glyph: &Glyph,
    width: usize,
    height: usize,
    reference: &[u8],
) -> Result<Vec<u8>, String> {
    if !(1..=512).contains(&width) || !(1..=512).contains(&height) {
        return Err("FNL cell dimensions must be in 1..512".into());
    }
    let stride = width.div_ceil(32) * 4;
    if reference.len() != stride * height {
        return Err("reference bitmap length does not match the FNL cell".into());
    }
    let (mut left, mut right, mut top, mut bottom) = (width, 0, height, 0);
    for (y, row) in reference.rchunks_exact(stride).enumerate() {
        for x in 0..width {
            if row[x / 8] & (0x80 >> (x % 8)) != 0 {
                left = left.min(x);
                right = right.max(x);
                top = top.min(y);
                bottom = bottom.max(y);
            }
        }
    }
    if left == width {
        return Err("reference bitmap contains no visible ink".into());
    }
    if glyph.width == 0 || glyph.height == 0 {
        return Err("glyph contains no ink to fit to the reference cell".into());
    }
    let box_width = right - left + 1;
    let box_height = bottom - top + 1;
    let scale =
        (box_width as f64 / glyph.width as f64).min(box_height as f64 / glyph.height as f64);
    let scaled_width = ((glyph.width as f64 * scale).round() as usize).clamp(1, box_width);
    let scaled_height = ((glyph.height as f64 * scale).round() as usize).clamp(1, box_height);
    left += (box_width - scaled_width) / 2;
    top += (box_height - scaled_height) / 2;
    let mut bitmap = vec![0; stride * height];
    for y in 0..scaled_height {
        let source_y = (2 * y + 1) * glyph.height / (2 * scaled_height);
        let row = (height - 1 - (top + y)) * stride;
        for x in 0..scaled_width {
            let source_x = (2 * x + 1) * glyph.width / (2 * scaled_width);
            if glyph.pixels[source_y * glyph.width + source_x] >= 32 {
                let cell_x = left + x;
                bitmap[row + cell_x / 8] |= 0x80 >> (cell_x % 8);
            }
        }
    }
    if bitmap.iter().all(|&byte| byte == 0) {
        return Err("scaled glyph contains no visible monochrome pixels".into());
    }
    Ok(bitmap)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asymmetric_glyph_keeps_its_orientation_in_bottom_up_storage() {
        let glyph = Glyph {
            width: 3,
            height: 2,
            origin_x: 0,
            origin_y: 2,
            advance_x: 4,
            pixels: vec![64, 31, 0, 32, 0, 48],
        };
        // Three visible pixels per row, with ink-like values in the four-byte row padding.
        let reference = [0b1111_1111, 255, 255, 255, 0b1111_1111, 255, 255, 255];
        assert_eq!(
            fit_reference(&glyph, 3, 2, &reference).unwrap(),
            [0b1010_0000, 0, 0, 0, 0b1000_0000, 0, 0, 0]
        );
    }
}
