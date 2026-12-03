//! File-based font coverage and glyph bitmaps over a single-request JSON CLI.
mod font;
mod mono;

use base64::{Engine, engine::general_purpose::STANDARD};
use font::Font;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    io::{self, Read, Write},
    path::PathBuf,
    process::ExitCode,
};

const MAX_REQUEST_BYTES: usize = 8 << 20;
const MAX_BITMAP_BYTES: usize = 16 << 20;
const MAX_BATCH: usize = 4096;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Request {
    font_path: PathBuf,
    #[serde(default)]
    face_index: u32,
    #[serde(flatten)]
    operation: Operation,
}

#[derive(Deserialize)]
#[serde(
    tag = "operation",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
enum Operation {
    Face,
    Coverage { text: String },
    Rasterize { text: String, pixel_size: u32 },
    RenderGlyphs { glyphs: Vec<MonoInput> },
}

#[derive(Deserialize)]
struct MonoInput {
    character: char,
    width: usize,
    height: usize,
    reference: String,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Response {
    Face {
        family: String,
        count: i64,
        bold: bool,
        italic: bool,
    },
    Coverage {
        missing: String,
    },
    Rasterized {
        glyphs: Vec<GrayGlyph>,
    },
    Mono {
        values: Vec<String>,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GrayGlyph {
    character: char,
    width: usize,
    height: usize,
    origin_x: i32,
    origin_y: i32,
    advance_x: i32,
    pixels: String,
}

fn unique(text: &str) -> impl Iterator<Item = char> + '_ {
    let mut seen = HashSet::new();
    text.chars().filter(move |ch| seen.insert(*ch))
}

fn encode_bitmap(pixels: &[u8], remaining: &mut usize) -> Result<String, String> {
    *remaining = remaining
        .checked_sub(pixels.len())
        .ok_or("本批位图超过 16 MiB，请分批渲染。")?;
    Ok(STANDARD.encode(pixels))
}

fn execute(request: Request) -> Result<Response, String> {
    let mut font = Font::open(&request.font_path, request.face_index)?;
    let mut remaining = MAX_BITMAP_BYTES;
    match request.operation {
        Operation::Face => Ok(font.info()),
        Operation::Coverage { text } => Ok(Response::Coverage {
            missing: unique(&text).filter(|&ch| !font.covers(ch)).collect(),
        }),
        Operation::Rasterize { text, pixel_size } => {
            if !(1..=1024).contains(&pixel_size) {
                return Err("pixelSize 须在 1 到 1024 之间。".into());
            }
            font.set_size(pixel_size)?;
            let mut glyphs = Vec::new();
            for character in unique(&text) {
                if glyphs.len() == MAX_BATCH {
                    return Err("每批最多渲染 4096 个字形。".into());
                }
                let glyph = font.render(character)?;
                glyphs.push(GrayGlyph {
                    character,
                    width: glyph.width,
                    height: glyph.height,
                    origin_x: glyph.origin_x,
                    origin_y: glyph.origin_y,
                    advance_x: glyph.advance_x,
                    pixels: encode_bitmap(&glyph.pixels, &mut remaining)?,
                });
            }
            Ok(Response::Rasterized { glyphs })
        }
        Operation::RenderGlyphs { glyphs } => {
            if glyphs.len() > MAX_BATCH {
                return Err("每批最多渲染 4096 个字形。".into());
            }
            let mut values = Vec::with_capacity(glyphs.len());
            for item in glyphs {
                if u32::from(item.character) > 0xffff
                    || !(1..=512).contains(&item.width)
                    || !(1..=512).contains(&item.height)
                {
                    return Err("单色字槽需要一个 BMP 字符，宽高须在 1 到 512 之间。".into());
                }
                let reference = STANDARD
                    .decode(item.reference)
                    .map_err(|error| format!("参考位图的 Base64 无效：{error}"))?;
                font.set_size(item.width as u32)?;
                let glyph = font.render(item.character)?;
                let bitmap = mono::fit_reference(&glyph, item.width, item.height, &reference)?;
                values.push(encode_bitmap(&bitmap, &mut remaining)?);
            }
            Ok(Response::Mono { values })
        }
    }
}

fn run() -> Result<(), String> {
    let mut input = Vec::new();
    io::stdin()
        .lock()
        .take((MAX_REQUEST_BYTES + 1) as u64)
        .read_to_end(&mut input)
        .map_err(|error| error.to_string())?;
    if input.len() > MAX_REQUEST_BYTES {
        return Err("请求超过 8 MiB，请分批处理。".into());
    }
    let request = serde_json::from_slice(&input).map_err(|error| error.to_string())?;
    let response = execute(request)?;
    let mut writer = io::BufWriter::new(io::stdout().lock());
    serde_json::to_writer(&mut writer, &response).map_err(|error| error.to_string())?;
    writer
        .write_all(b"\n")
        .and_then(|()| writer.flush())
        .map_err(|error| error.to_string())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
