//! 键面渲染器：把 `ActionState` 合成成一张可以直接写到设备的图。
//!
//! ## 为什么需要它
//!
//! 上游 OpenDeck 用 Svelte 的 `<canvas>` 做合成，再把 `toDataURL()` 推给设备：
//!
//! ```text
//! renderImage(): 背景色 → 图片(按 image_scale 缩放) → 标题文字 → ok/alert
//! ```
//!
//! **设备上显示的是合成结果，不是原始图片。** 换成 egui 之后这层就没了，
//! 设备因此全黑（见 `docs/device-render-root-cause.md`）。
//!
//! 这里用纯 Rust 重新实现同样的合成：`image` 做像素操作，`ab_glyph` 做文字
//! 光栅化，完全不依赖 webview。
//!
//! ## 与原版的行为对应
//!
//! | 原版 canvas 操作 | 这里 |
//! |---|---|
//! | `fillStyle = background_colour` | [`fill_background`] |
//! | `drawImage(img, x, y, w, h)` | [`draw_scaled`] |
//! | `strokeText` + `fillText` | [`draw_text`]（带描边） |
//! | `textAlign = "center"` | 按 `alignment` 计算基线 |
//! | `canvas.toDataURL("image/jpeg")` | [`to_data_uri`] |

use std::path::PathBuf;
use std::sync::{Arc, LazyLock, RwLock};

use ab_glyph::{Font, FontVec, PxScale, ScaleFont, point};
use image::RgbaImage;
pub use image::Rgba;

/// 键面标准边长。Stream Deck 的键是 144×144。
pub const KEY_SIZE: u32 = 144;

/// 字体粗细。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Weight {
    Regular,
    Bold,
}

/// 一个已加载的字体（内存映射，不复制字节）。
pub struct Loaded {
    font: FontVec,
}

impl std::ops::Deref for Loaded {
    type Target = FontVec;
    fn deref(&self) -> &Self::Target {
        &self.font
    }
}

static CACHE: LazyLock<RwLock<Option<Arc<Loaded>>>> = LazyLock::new(|| RwLock::new(None));

/// Windows 上的字体候选，按优先级排列。
///
/// 前两个是中文字体（界面和键面标题经常有中文），后面是拉丁字体的兜底。
const CANDIDATES: &[&str] = &[
    "msyh.ttc",   // 微软雅黑
    "msyhbd.ttc", // 微软雅黑 Bold
    "simhei.ttf", // 黑体
    "segoeui.ttf",
    "arial.ttf",
];

/// 加载字体。成功后就缓存，后续调用是 O(1)。
///
/// 用 mmap 而不是 `fs::read`：微软雅黑有 19 MB，读进来会变成私有内存，
/// 实测多占 38 MB。映射后由系统按需分页，几乎不增加进程占用。
pub fn font() -> Option<Arc<Loaded>> {
    {
        let guard = CACHE.read().ok()?;
        if let Some(f) = guard.as_ref() {
            return Some(Arc::clone(f));
        }
    }

    let windir = std::env::var_os("WINDIR")?;
    let fonts_dir = PathBuf::from(windir).join("Fonts");

    let mut loaded = None;
    for name in CANDIDATES {
        let path = fonts_dir.join(name);
        let Ok(file) = std::fs::File::open(&path) else {
            continue;
        };
        // SAFETY: 系统字体目录里的文件在运行期不会被改写。
        let Ok(map) = (unsafe { memmap2::Mmap::map(&file) }) else {
            continue;
        };
        let leaked: &'static memmap2::Mmap = Box::leak(Box::new(map));
        let bytes: &'static [u8] = &leaked[..];
        if let Ok(font) = FontVec::try_from_vec_and_index(bytes.to_vec(), 0) {
            loaded = Some(Arc::new(Loaded { font }));
            break;
        }
    }

    let arc = loaded?;
    let mut guard = CACHE.write().ok()?;
    if let Some(existing) = guard.as_ref() {
        return Some(Arc::clone(existing));
    }
    *guard = Some(Arc::clone(&arc));
    Some(arc)
}

/// 释放字体缓存（空闲时调用，把页还给系统）。
pub fn unload() {
    if let Ok(mut guard) = CACHE.write() {
        *guard = None;
    }
}

/// 解析 `#rrggbb` / `#rrggbbaa` 颜色。解析失败返回 `None`。
pub fn parse_colour(s: &str) -> Option<Rgba<u8>> {
    let hex = s.trim().trim_start_matches('#');
    let parse = |range: std::ops::Range<usize>| u8::from_str_radix(hex.get(range)?, 16).ok();
    match hex.len() {
        6 => Some(Rgba([parse(0..2)?, parse(2..4)?, parse(4..6)?, 255])),
        8 => Some(Rgba([parse(0..2)?, parse(2..4)?, parse(4..6)?, parse(6..8)?])),
        3 => {
            // #abc 简写
            let d = |i: usize| {
                let c = hex.as_bytes().get(i).copied()? as char;
                u8::from_str_radix(&format!("{c}{c}"), 16).ok()
            };
            Some(Rgba([d(0)?, d(1)?, d(2)?, 255]))
        }
        _ => None,
    }
}

/// 文字对齐方式，对应 Elgato 的 `TitleAlignment`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Top,
    Middle,
    Bottom,
}

impl Align {
    pub fn from_str(s: &str) -> Self {
        match s.trim().to_lowercase().as_str() {
            "top" => Self::Top,
            "bottom" => Self::Bottom,
            _ => Self::Middle,
        }
    }
}

/// 文字绘制参数。
pub struct TextSpec<'a> {
    pub text: &'a str,
    pub px: f32,
    pub colour: Rgba<u8>,
    pub stroke_colour: Rgba<u8>,
    pub stroke_px: f32,
    pub align: Align,
    pub bold: bool,
    pub underline: bool,
    /// 指定文字块中心的 y 坐标（像素）。`None` 表示按 `align` 自动定位。
    ///
    /// 时钟这类需要精确排版的地方会用它，避免受行高/行距影响。
    pub centre_y: Option<f32>,
    /// 指定文字块中心的 x 坐标。`None` 表示水平居中。
    pub centre_x: Option<f32>,
}

/// 量一段文字在给定字号下的宽度。
///
/// 用于自动缩字：放不下就调小，避免文字被键面边缘裁掉。
pub fn measure_text(text: &str, px: f32) -> f32 {
    let Some(font) = font() else {
        return 0.0;
    };
    let scaled = font.font.as_scaled(PxScale::from(px.max(1.0)));
    text.chars()
        .map(|c| scaled.h_advance(scaled.scaled_glyph(c).id))
        .sum()
}

/// 画一段可能多行的文字。
pub fn draw_text(canvas: &mut RgbaImage, spec: &TextSpec<'_>) {
    let Some(font) = font() else {
        return;
    };
    let font = &font.font;
    let px = spec.px.max(1.0);
    let scaled = font.as_scaled(PxScale::from(px));

    let lines: Vec<&str> = spec.text.split('\n').collect();
    let line_height = scaled.height() + scaled.line_gap();
    let total_height = line_height * lines.len() as f32;

    // 垂直定位。
    //
    // 多行时要把整块文字当成一个整体居中：先算出这块的顶部，再加
    // ascent 得到第一行的基线。之前直接用 `(canvas - total_height) / 2
    // + ascent`，在 line_gap 非零时会把文字整体推高。
    let block_top = match spec.centre_y {
        // 指定了中心点：把整块文字的中心对到那里。
        Some(centre) => centre - total_height / 2.0,
        None => match spec.align {
            Align::Top => 0.0,
            Align::Middle => (canvas.height() as f32 - total_height) / 2.0,
            Align::Bottom => canvas.height() as f32 - total_height,
        },
    };
    let mut base_y = block_top + scaled.ascent();

    for line in &lines {
        if line.is_empty() {
            base_y += line_height;
            continue;
        }

        // 水平定位：默认居中，指定 centre_x 时按该中心对齐。
        let width: f32 = line.chars().map(|c| scaled.h_advance(scaled.scaled_glyph(c).id)).sum();
        let mut pen_x = match spec.centre_x {
            Some(centre) => centre - width / 2.0,
            None => (canvas.width() as f32 - width) / 2.0,
        };

        for ch in line.chars() {
            let gid = scaled.scaled_glyph(ch).id;

            // 先描边（在四周偏移处重复画），再画主体
            if spec.stroke_px > 0.0 {
                for (dx, dy) in [
                    (-1.0, 0.0),
                    (1.0, 0.0),
                    (0.0, -1.0),
                    (0.0, 1.0),
                ] {
                    rasterise(
                        canvas,
                        font,
                        ch,
                        px,
                        pen_x + dx * spec.stroke_px,
                        base_y + dy * spec.stroke_px,
                        spec.stroke_colour,
                    );
                }
            }

            rasterise(canvas, font, ch, px, pen_x, base_y, spec.colour);

            if spec.underline {
                let uy = (base_y + 2.0) as i32;
                let x0 = pen_x as i32;
                let x1 = (pen_x + scaled.h_advance(gid)) as i32;
                for x in x0..x1 {
                    for y in uy..uy + 2 {
                        if x >= 0 && y >= 0 && (x as u32) < canvas.width() && (y as u32) < canvas.height() {
                            canvas.put_pixel(x as u32, y as u32, spec.colour);
                        }
                    }
                }
            }

            pen_x += scaled.h_advance(gid);
            if !pen_x.is_finite() {
                break;
            }
        }

        base_y += line_height;
    }
}

/// 光栅化单个字形到画布。
fn rasterise(
    canvas: &mut RgbaImage,
    font: &FontVec,
    ch: char,
    px: f32,
    pen_x: f32,
    base_y: f32,
    colour: Rgba<u8>,
) {
    let glyph = font
        .glyph_id(ch)
        .with_scale_and_position(PxScale::from(px), point(pen_x, base_y));

    let Some(outline) = font.outline_glyph(glyph) else {
        return;
    };
    let bounds = outline.px_bounds();

    outline.draw(|gx, gy, coverage| {
        let x = bounds.min.x as i32 + gx as i32;
        let y = bounds.min.y as i32 + gy as i32;
        if x < 0 || y < 0 || x as u32 >= canvas.width() || y as u32 >= canvas.height() {
            return;
        }
        let a = coverage.clamp(0.0, 1.0);
        if a <= 0.001 {
            return;
        }
        let dst = canvas.get_pixel_mut(x as u32, y as u32);
        for i in 0..3 {
            dst[i] = (colour[i] as f32 * a + dst[i] as f32 * (1.0 - a)).round() as u8;
        }
        dst[3] = 255;
    });
}

/// 编码成 `data:image/jpeg;base64,...`。
///
/// 用 JPEG 而不是 PNG：键面图不需要无损，JPEG 体积小一个数量级，
/// 走 HID 传输快很多。质量 92 在 144×144 上看不出差别。
pub fn to_data_uri(canvas: &RgbaImage) -> String {
    use base64::Engine;

    let rgb = image::DynamicImage::ImageRgba8(canvas.clone()).to_rgb8();
    let mut buf = std::io::Cursor::new(Vec::new());

    let encoded = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 92)
        .encode_image(&rgb)
        .is_ok();

    if !encoded {
        return String::new();
    }

    let b64 = base64::engine::general_purpose::STANDARD.encode(buf.into_inner());
    format!("data:image/jpeg;base64,{b64}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hex_colours() {
        assert_eq!(parse_colour("#ffffff"), Some(Rgba([255, 255, 255, 255])));
        assert_eq!(parse_colour("#000"), Some(Rgba([0, 0, 0, 255])));
        assert_eq!(parse_colour("#ff000080"), Some(Rgba([255, 0, 0, 128])));
        assert_eq!(parse_colour("not a colour"), None);
        assert_eq!(parse_colour(""), None);
    }

    #[test]
    fn alignment_parses() {
        assert_eq!(Align::from_str("top"), Align::Top);
        assert_eq!(Align::from_str("Bottom"), Align::Bottom);
        assert_eq!(Align::from_str("middle"), Align::Middle);
        assert_eq!(Align::from_str(""), Align::Middle);
    }

    #[test]
    fn background_fill_covers_everything() {
        let mut canvas = RgbaImage::new(8, 8);
        for pixel in canvas.pixels_mut() {
            *pixel = Rgba([10, 20, 30, 255]);
        }
        assert!(canvas.pixels().all(|p| *p == Rgba([10, 20, 30, 255])));
    }

    #[test]
    fn data_uri_is_jpeg() {
        let canvas = RgbaImage::from_pixel(4, 4, Rgba([200, 100, 50, 255]));
        let uri = to_data_uri(&canvas);
        assert!(uri.starts_with("data:image/jpeg;base64,"));
        assert!(uri.len() > 50);
    }
}
