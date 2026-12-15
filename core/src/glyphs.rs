//! 内置动作的矢量图标。
//!
//! 迁移过来的 Elgato 按键只有标题，图标是 Elgato 运行时提供的。这些
//! 「功能类」按键（截图 / 语音输入 / 熄屏 / 翻页）用文字表达很难一眼看懂，
//! 所以这里用代码画简单图标——不引入任何图片文件，零内存开销。
//!
//! 每个图标画在 144×144 画布上，由 [`crate::key_render`] 调用。

use image::{Rgba, RgbaImage};

/// 图标主题色。
const FG: Rgba<u8> = Rgba([236, 242, 250, 255]);
const ACCENT: Rgba<u8> = Rgba([120, 190, 255, 255]);

/// 需要图标的「功能键」种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Glyph {
    /// 截屏：取景框 + 四角。
    Screenshot,
    /// 语音输入：麦克风。
    Microphone,
    /// 熄屏：月亮。
    Moon,
    /// 下一页：右箭头。
    PageNext,
    /// 上一页：左箭头。
    PagePrevious,
}

/// 这个动作该用哪个图标。返回 `None` 表示不该画图标。
///
/// `hotkey` 是特例：它可能绑任何快捷键，只有识别出「截图」「语音输入」
/// 这类常见组合才画图标，其余保持纯文字（用户自定义的快捷键画错更糟）。
pub fn glyph_for(uuid: &str, settings: &serde_json::Value) -> Option<Glyph> {
    match uuid {
        "com.elgato.streamdeck.system.sleep" => Some(Glyph::Moon),
        "com.elgato.streamdeck.page.next" => Some(Glyph::PageNext),
        "com.elgato.streamdeck.page.previous" => Some(Glyph::PagePrevious),
        "com.elgato.streamdeck.system.hotkey" => hotkey_glyph(settings),
        _ => None,
    }
}

/// 从 `Hotkeys` 里识别常见快捷键。
///
/// Elgato 的字段：`NativeCode` 是虚拟键码，`KeyShift` / `KeyCtrl` /
/// `KeyOption`(Alt) / `KeyCmd`(Win) 是修饰键。
fn hotkey_glyph(settings: &serde_json::Value) -> Option<Glyph> {
    let first = settings.get("Hotkeys")?.as_array()?.first()?;

    let code = first.get("NativeCode").and_then(|v| v.as_i64())?;
    let shift = first.get("KeyShift").and_then(|v| v.as_bool()).unwrap_or(false);
    let cmd = first.get("KeyCmd").and_then(|v| v.as_bool()).unwrap_or(false);
    let alt = first.get("KeyOption").and_then(|v| v.as_bool()).unwrap_or(false);

    // Win + Shift + S = 系统截图
    if cmd && shift && code == 83 {
        return Some(Glyph::Screenshot);
    }

    // Alt + Space = 输入法语音输入
    if alt && !cmd && !shift && code == 32 {
        return Some(Glyph::Microphone);
    }

    None
}

/// 把图标画到画布中央。
pub fn draw(canvas: &mut RgbaImage, glyph: Glyph) {
    let size = canvas.width() as f32;

    match glyph {
        Glyph::Screenshot => draw_screenshot(canvas, size),
        Glyph::Microphone => draw_microphone(canvas, size),
        Glyph::Moon => draw_moon(canvas, size),
        Glyph::PageNext => draw_chevron(canvas, size, true),
        Glyph::PagePrevious => draw_chevron(canvas, size, false),
    }
}

/// 截屏：一个取景框，四角加粗。
fn draw_screenshot(canvas: &mut RgbaImage, size: f32) {
    let cx = size * 0.5;
    let cy = size * 0.42;
    let half = size * 0.24;
    let thick = (size * 0.035).max(2.0);
    let arm = size * 0.11;

    let left = cx - half;
    let right = cx + half;
    let top = cy - half;
    let bottom = cy + half;

    // 四条边的中段（留出四角）
    line_h(canvas, left + arm, right - arm, top, thick, FG);
    line_h(canvas, left + arm, right - arm, bottom, thick, FG);
    line_v(canvas, top + arm, bottom - arm, left, thick, FG);
    line_v(canvas, top + arm, bottom - arm, right, thick, FG);

    // 四角加粗
    for (x, y, dx, dy) in [
        (left, top, 1.0, 1.0),
        (right, top, -1.0, 1.0),
        (left, bottom, 1.0, -1.0),
        (right, bottom, -1.0, -1.0),
    ] {
        line_h(canvas, x, x + dx * arm, y, thick * 1.6, ACCENT);
        line_v(canvas, y, y + dy * arm, x, thick * 1.6, ACCENT);
    }
}

/// 麦克风：胶囊 + 支架。
fn draw_microphone(canvas: &mut RgbaImage, size: f32) {
    let cx = size * 0.5;
    let cap_w = size * 0.13;
    let cap_top = size * 0.22;
    let cap_bottom = size * 0.52;

    // 话筒主体（圆角胶囊）
    rounded_rect(canvas, cx - cap_w / 2.0, cap_top, cap_w, cap_bottom - cap_top, cap_w / 2.0, FG);

    // 拾音弧线
    let arc_r = size * 0.17;
    let arc_cy = size * 0.46;
    for angle in 20..=160 {
        let a = (angle as f32).to_radians();
        let x = cx + a.cos() * arc_r;
        let y = arc_cy + a.sin() * arc_r;
        disc(canvas, x, y, size * 0.018, ACCENT);
    }

    // 支架
    let stem_w = (size * 0.028).max(2.0);
    line_v(canvas, size * 0.60, size * 0.72, cx, stem_w, FG);
    line_h(canvas, cx - size * 0.09, cx + size * 0.09, size * 0.72, stem_w, FG);
}

/// 熄屏：月亮。
fn draw_moon(canvas: &mut RgbaImage, size: f32) {
    let cx = size * 0.48;
    let cy = size * 0.44;
    let r = size * 0.22;

    // 用「大圆减去偏移圆」拼出月牙
    let cut_cx = cx + r * 0.55;
    let cut_cy = cy - r * 0.30;

    for y in 0..canvas.height() {
        for x in 0..canvas.width() {
            let dx = x as f32 - cx;
            let dy = y as f32 - cy;
            let in_outer = dx * dx + dy * dy <= r * r;

            let cdx = x as f32 - cut_cx;
            let cdy = y as f32 - cut_cy;
            let in_cut = cdx * cdx + cdy * cdy <= (r * 0.92) * (r * 0.92);

            if in_outer && !in_cut {
                let px = canvas.get_pixel_mut(x, y);
                *px = FG;
            }
        }
    }

    // 几颗星
    for (sx, sy, sr) in [(0.72, 0.26, 0.018), (0.80, 0.42, 0.013), (0.66, 0.60, 0.011)] {
        disc(canvas, size * sx, size * sy, size * sr, ACCENT);
    }
}

/// 翻页：一页纸 + 箭头。
///
/// 单纯一个 `>` 在 Stream Deck 上会被读成「播放」或「下一个」。加一张纸
/// 的轮廓才能明确是「换一页」。
fn draw_chevron(canvas: &mut RgbaImage, size: f32, right: bool) {
    let thick = (size * 0.032).max(2.0);
    let thin = (size * 0.026).max(2.0);

    // 纸张轮廓（左侧），箭头方向决定纸张在左还是在右。
    let page_left = if right { size * 0.10 } else { size * 0.40 };
    let page_right = page_left + size * 0.34;
    let page_top = size * 0.16;
    let page_bottom = size * 0.66;

    line_h(canvas, page_left, page_right, page_top, thick, FG);
    line_h(canvas, page_left, page_right, page_bottom, thick, FG);
    line_v(canvas, page_top, page_bottom, page_left, thick, FG);
    line_v(canvas, page_top, page_bottom, page_right, thick, FG);

    // 纸上的两行「内容」
    line_h(canvas, page_left + size * 0.08, page_right - size * 0.08, page_top + size * 0.16, thin, ACCENT);
    line_h(canvas, page_left + size * 0.08, page_right - size * 0.16, page_top + size * 0.29, thin, ACCENT);

    // 箭头：从纸张旁边伸出。
    let (tail, head_x, tip) = if right {
        (page_right + size * 0.04, size * 0.92, 1.0)
    } else {
        (page_left - size * 0.04, size * 0.08, -1.0)
    };
    let mid_y = (page_top + page_bottom) / 2.0;

    line_h(canvas, tail, head_x, mid_y, thick, FG);
    line(canvas, head_x - tip * size * 0.13, mid_y - size * 0.11, head_x, mid_y, thick, FG);
    line(canvas, head_x, mid_y, head_x - tip * size * 0.13, mid_y + size * 0.11, thick, FG);
}

// ─────────────────── 基础图元 ───────────────────

fn blend_px(canvas: &mut RgbaImage, x: i32, y: i32, colour: Rgba<u8>, alpha: f32) {
    if x < 0 || y < 0 || x as u32 >= canvas.width() || y as u32 >= canvas.height() {
        return;
    }
    let a = alpha.clamp(0.0, 1.0);
    let dst = canvas.get_pixel_mut(x as u32, y as u32);
    for i in 0..3 {
        dst[i] = (colour[i] as f32 * a + dst[i] as f32 * (1.0 - a)).round() as u8;
    }
    dst[3] = 255;
}

fn disc(canvas: &mut RgbaImage, cx: f32, cy: f32, r: f32, colour: Rgba<u8>) {
    let r2 = r * r;
    let x0 = (cx - r).floor() as i32;
    let x1 = (cx + r).ceil() as i32;
    let y0 = (cy - r).floor() as i32;
    let y1 = (cy + r).ceil() as i32;

    for y in y0..=y1 {
        for x in x0..=x1 {
            let dx = x as f32 - cx;
            let dy = y as f32 - cy;
            if dx * dx + dy * dy <= r2 {
                blend_px(canvas, x, y, colour, 1.0);
            }
        }
    }
}

fn rounded_rect(canvas: &mut RgbaImage, x: f32, y: f32, w: f32, h: f32, r: f32, colour: Rgba<u8>) {
    let r = r.min(w / 2.0).min(h / 2.0);
    for py in y as i32..(y + h) as i32 {
        for px in x as i32..(x + w) as i32 {
            let fx = px as f32 + 0.5;
            let fy = py as f32 + 0.5;

            // 到矩形内缩边的距离，超过 r 的部分按圆角处理
            let near_left = fx < x + r;
            let near_right = fx > x + w - r;
            let near_top = fy < y + r;
            let near_bottom = fy > y + h - r;

            let corner_x = if near_left { x + r } else if near_right { x + w - r } else { fx };
            let corner_y = if near_top { y + r } else if near_bottom { y + h - r } else { fy };

            let inside_corner = (near_left || near_right) && (near_top || near_bottom);
            if inside_corner {
                let dx = fx - corner_x;
                let dy = fy - corner_y;
                if dx * dx + dy * dy > r * r {
                    continue;
                }
            }
            blend_px(canvas, px, py, colour, 1.0);
        }
    }
}

fn line_h(canvas: &mut RgbaImage, x0: f32, x1: f32, y: f32, thick: f32, colour: Rgba<u8>) {
    let half = thick / 2.0;
    let y_start = (y - half).round() as i32;
    let y_end = (y + half).round() as i32;
    // 端点可能反向传入（画右侧角时 x0 > x1），必须归一化，
    // 否则 `x_start..=x_end` 是空区间，整条线画不出来。
    let x_start = x0.min(x1).round() as i32;
    let x_end = x0.max(x1).round() as i32;

    for py in y_start..=y_end {
        for px in x_start..=x_end {
            blend_px(canvas, px, py, colour, 1.0);
        }
    }
}

fn line_v(canvas: &mut RgbaImage, y0: f32, y1: f32, x: f32, thick: f32, colour: Rgba<u8>) {
    let half = thick / 2.0;
    let x_start = (x - half).round() as i32;
    let x_end = (x + half).round() as i32;
    let y_start = y0.min(y1).round() as i32;
    let y_end = y0.max(y1).round() as i32;

    for py in y_start..=y_end {
        for px in x_start..=x_end {
            blend_px(canvas, px, py, colour, 1.0);
        }
    }
}

/// 任意方向线段（带粗细）。
fn line(canvas: &mut RgbaImage, x0: f32, y0: f32, x1: f32, y1: f32, thick: f32, colour: Rgba<u8>) {
    let steps = ((x1 - x0).abs().max((y1 - y0).abs()) * 2.0).max(1.0) as i32;
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let x = x0 + (x1 - x0) * t;
        let y = y0 + (y1 - y0) * t;
        disc(canvas, x, y, thick / 2.0, colour);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blank() -> RgbaImage {
        RgbaImage::from_pixel(144, 144, Rgba([30, 30, 30, 255]))
    }

    fn painted(img: &RgbaImage) -> usize {
        img.pixels().filter(|p| p[0] > 60 || p[1] > 60 || p[2] > 60).count()
    }

    #[test]
    fn identifies_screenshot_hotkey() {
        let settings = serde_json::json!({
            "Hotkeys": [{"NativeCode": 83, "KeyCmd": true, "KeyShift": true, "KeyCtrl": false, "KeyOption": false}]
        });
        assert_eq!(
            glyph_for("com.elgato.streamdeck.system.hotkey", &settings),
            Some(Glyph::Screenshot)
        );
    }

    #[test]
    fn identifies_microphone_hotkey() {
        let settings = serde_json::json!({
            "Hotkeys": [{"NativeCode": 32, "KeyCmd": false, "KeyShift": false, "KeyCtrl": false, "KeyOption": true}]
        });
        assert_eq!(
            glyph_for("com.elgato.streamdeck.system.hotkey", &settings),
            Some(Glyph::Microphone)
        );
    }

    #[test]
    fn unknown_hotkey_gets_no_glyph() {
        // Ctrl+Z：自定义快捷键，不该画图标
        let settings = serde_json::json!({
            "Hotkeys": [{"NativeCode": 90, "KeyCmd": false, "KeyShift": false, "KeyCtrl": true, "KeyOption": false}]
        });
        assert_eq!(glyph_for("com.elgato.streamdeck.system.hotkey", &settings), None);
    }

    #[test]
    fn sleep_and_pages_have_glyphs() {
        let none = serde_json::json!({});
        assert_eq!(glyph_for("com.elgato.streamdeck.system.sleep", &none), Some(Glyph::Moon));
        assert_eq!(glyph_for("com.elgato.streamdeck.page.next", &none), Some(Glyph::PageNext));
        assert_eq!(glyph_for("com.elgato.streamdeck.page.previous", &none), Some(Glyph::PagePrevious));
    }

    #[test]
    fn every_glyph_draws_something() {
        for glyph in [
            Glyph::Screenshot,
            Glyph::Microphone,
            Glyph::Moon,
            Glyph::PageNext,
            Glyph::PagePrevious,
        ] {
            let mut canvas = blank();
            draw(&mut canvas, glyph);
            assert!(painted(&canvas) > 200, "{glyph:?} 画得太少了");
        }
    }
}
