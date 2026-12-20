//! 内置动作的矢量图标。
//!
//! 迁移过来的 Elgato 按键只有标题，图标是 Elgato 运行时从自己的资源包里
//! 取的。我们拿不到那份资源，而这些「功能类」按键（截图 / 语音输入 /
//! 熄屏 / 翻页）只靠文字很难一眼看懂，所以这里用代码画简单图标——不引入
//! 任何图片文件，也就没有解码和内存开销。
//!
//! 每个图标画在 144×144 的画布上（Stream Deck XL 的键面是 96×96 物理像素，
//! 144 是 Elgato 自己的逻辑尺寸，最后统一缩放）。由 [`crate::key_render`]
//! 在「这个键没有图片」时调用。

use image::{Rgba, RgbaImage};

/// 图标主色：接近纯白，在深灰键面上对比最强。
const FG: Rgba<u8> = Rgba([236, 242, 250, 255]);

/// 强调色：淡蓝，用来区分次要信息（取景框四角、麦克风拾音弧等）。
const ACCENT: Rgba<u8> = Rgba([120, 190, 255, 255]);

/// 需要图标的「功能键」种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Glyph {
    /// 截屏：取景框 + 四角。
    Screenshot,
    /// 语音输入：麦克风。
    Microphone,
    /// 熄屏：显示器 + 月亮。
    Sleep,
    /// 下一页：向右的箭头。
    PageNext,
    /// 上一页：向左的箭头。
    PagePrevious,
    /// 多动作：叠放的方块。
    MultiAction,
    /// 切换动作：循环箭头。
    ToggleAction,
}

/// 这个动作该用哪个图标。返回 `None` 表示不该画图标。
///
/// `hotkey` 是特例：它可能绑任何快捷键，只有识别出「截图」「语音输入」
/// 这类常见组合才画图标，其余保持纯文字。给自定义快捷键猜图标，猜错
/// 比不画更糟——用户按下去发现行为和图标不符。
pub fn glyph_for(uuid: &str, settings: &serde_json::Value) -> Option<Glyph> {
    match uuid {
        "com.elgato.streamdeck.system.sleep" => Some(Glyph::Sleep),
        "com.elgato.streamdeck.page.next" => Some(Glyph::PageNext),
        "com.elgato.streamdeck.page.previous" => Some(Glyph::PagePrevious),
        "opendeck.multiaction" => Some(Glyph::MultiAction),
        "opendeck.multiaction_switch" => Some(Glyph::ToggleAction),
        "opendeck.randomaction" => Some(Glyph::MultiAction),
        "opendeck.toggleaction" => Some(Glyph::ToggleAction),
        "com.elgato.streamdeck.system.hotkey" => hotkey_glyph(settings),
        _ => None,
    }
}

/// 从 `Hotkeys` 里识别常见快捷键。
///
/// Elgato 的字段含义：
/// - `NativeCode`：Windows 虚拟键码（`VK_S` = 83，`VK_SPACE` = 32）
/// - `KeyCmd`：Win 键
/// - `KeyShift` / `KeyCtrl` / `KeyOption`(Alt)
///
/// 只取第一个热键：Elgato 的 `Hotkeys` 数组允许绑定多个组合键，但第一个
/// 才是用户在主键面上看到的那个，后面的通常只是补充触发方式。
fn hotkey_glyph(settings: &serde_json::Value) -> Option<Glyph> {
    let first = settings.get("Hotkeys")?.as_array()?.first()?;

    let code = first.get("NativeCode").and_then(|v| v.as_i64())?;
    let shift = first.get("KeyShift").and_then(|v| v.as_bool()).unwrap_or(false);
    let cmd = first.get("KeyCmd").and_then(|v| v.as_bool()).unwrap_or(false);
    let alt = first.get("KeyOption").and_then(|v| v.as_bool()).unwrap_or(false);

    // Win + Shift + S = 系统截图（Windows 10 及以上）
    if cmd && shift && code == 83 {
        return Some(Glyph::Screenshot);
    }

    // Alt + Space = 输入法的语音输入（国内常见绑法）
    if alt && !cmd && !shift && code == 32 {
        return Some(Glyph::Microphone);
    }

    None
}

/// 把图标画到画布上。
///
/// 各图标的构图都在自己的函数里说明；这里只负责分发。
pub fn draw(canvas: &mut RgbaImage, glyph: Glyph) {
    let size = canvas.width() as f32;

    match glyph {
        Glyph::Screenshot => draw_screenshot(canvas, size),
        Glyph::Microphone => draw_microphone(canvas, size),
        Glyph::Sleep => draw_sleep(canvas, size),
        Glyph::PageNext => draw_arrow(canvas, size, true),
        Glyph::PagePrevious => draw_arrow(canvas, size, false),
        Glyph::MultiAction => draw_multi_action(canvas, size),
        Glyph::ToggleAction => draw_toggle_action(canvas, size),
    }
}

// ─────────────────── 各个图标 ───────────────────

/// 截屏：一个取景框，四角用强调色加粗。
///
/// 取景框整体上移，给底部标题留位置。四条边的中段用主色、四角用强调色，
/// 这样即使键面很小，也能一眼看出是「框」而不是一个方块。
fn draw_screenshot(canvas: &mut RgbaImage, size: f32) {
    let cx = size * 0.5;
    let cy = size * 0.42;
    let half = size * 0.24;
    let thick = (size * 0.035).max(2.0);
    // 四角的「拐角」长度：比边框粗，形成 L 形
    let arm = size * 0.11;

    let left = cx - half;
    let right = cx + half;
    let top = cy - half;
    let bottom = cy + half;

    // 四条边的中段（中间留出拐角的位置，避免和四角重叠）
    line_h(canvas, left + arm, right - arm, top, thick, FG);
    line_h(canvas, left + arm, right - arm, bottom, thick, FG);
    line_v(canvas, top + arm, bottom - arm, left, thick, FG);
    line_v(canvas, top + arm, bottom - arm, right, thick, FG);

    // 四角：每个角画一条横 + 一条竖，组成 L 形，用强调色加粗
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

/// 语音输入：麦克风。
///
/// 由三部分组成：话筒主体（圆角胶囊）、外围的拾音弧、底部支架。
/// 拾音弧用一串小圆点连成——比画真正的圆弧代码短，视觉上也更柔和。
fn draw_microphone(canvas: &mut RgbaImage, size: f32) {
    let cx = size * 0.5;
    let cap_w = size * 0.13;
    let cap_top = size * 0.22;
    let cap_bottom = size * 0.52;

    // 话筒主体（圆角胶囊）
    rounded_rect(canvas, cx - cap_w / 2.0, cap_top, cap_w, cap_bottom - cap_top, cap_w / 2.0, FG);

    // 拾音弧：以话筒中下部为圆心，从 20° 扫到 160°（下半圆）
    let arc_r = size * 0.17;
    let arc_cy = size * 0.46;
    for angle in 20..=160 {
        let a = (angle as f32).to_radians();
        let x = cx + a.cos() * arc_r;
        let y = arc_cy + a.sin() * arc_r;
        disc(canvas, x, y, size * 0.018, ACCENT);
    }

    // 支架：一根竖杆 + 一条底座横线
    let stem_w = (size * 0.028).max(2.0);
    line_v(canvas, size * 0.60, size * 0.72, cx, stem_w, FG);
    line_h(canvas, cx - size * 0.09, cx + size * 0.09, size * 0.72, stem_w, FG);
}

/// 熄屏：显示器里有一弯月亮。
///
/// 单纯一个月亮太抽象——用户看到月牙会想到「夜间模式」或者「深色主题」，
/// 不一定会想到「关掉 Stream Deck 的屏幕」。加一个显示器外框，含义就变成
/// 「这块屏幕要休息了」，指向明确。
///
/// 构图：显示器外框（圆角矩形描边）+ 底座，框内居中放一弯月牙。
fn draw_sleep(canvas: &mut RgbaImage, size: f32) {
    let thick = (size * 0.042).max(2.0);

    // 显示器外框：左右各留 14%，上下 12%~62%（下方留给底座和标题）
    let frame_left = size * 0.14;
    let frame_top = size * 0.12;
    let frame_w = size * 0.72;
    let frame_h = size * 0.50;

    rounded_rect_ring(
        canvas,
        frame_left,
        frame_top,
        frame_w,
        frame_h,
        size * 0.05,
        thick,
        FG,
    );

    // 底座：竖杆 + 横线
    line_v(canvas, frame_top + frame_h, frame_top + frame_h + size * 0.08, size * 0.5, thick, FG);
    line_h(canvas, size * 0.34, size * 0.66, frame_top + frame_h + size * 0.08, thick, FG);

    // 框内的月牙：位于外框中心，半径留足余量，不能碰到边框。
    //
    // 之前半径取到 0.145 而外框半高只有 0.25，月牙被边框切掉一块，
    // 看起来像「显示器里有一坨白斑」。现在半径收到 0.115，月牙完整。
    //
    // `cut_r` 比外圆小、偏移 0.58，剩下的部分才够饱满：被挖掉的圆和
    // 外圆一样大时只剩一条细牙，远看像个括号，认不出是月亮。
    let moon_cx = frame_left + frame_w * 0.5;
    let moon_cy = frame_top + frame_h * 0.5;
    crescent(canvas, moon_cx, moon_cy, size * 0.115, size * 0.100, 0.58, -0.30, FG);
}

/// 翻页：一个居中的箭头。
///
/// 用户要求「简洁一点，一个箭头就行，要居中」。所以只画一根带箭头的横线：
/// 横杆 + 两条斜线组成的箭尖，整个图形以键面中心为对称中心。
///
/// 坐标用 `0 ..= 宽-1` 的参数化，而不是 `0 ..= 宽`：像素下标本身就是
/// 绘制坐标系，只有这样才能保证左右两个箭头严格互为镜像（镜像下标是
/// `宽-1-x`）。用 `宽` 会整体偏半个像素，左右箭头差一格。
///
/// `right` 为真时向右，否则向左。
fn draw_multi_action(canvas: &mut RgbaImage, size: f32) {
    let thick = (size * 0.035).max(2.0);
    let w = size * 0.42;
    let h = size * 0.26;
    let left = size * 0.29;
    let top = size * 0.20;

    for offset in 0..3 {
        let dy = top + offset as f32 * size * 0.14;
        rounded_rect_ring(canvas, left, dy, w, h, size * 0.04, thick, FG);
    }
}

/// 切换动作：两个循环箭头，表示「在多个动作间循环」。
fn draw_toggle_action(canvas: &mut RgbaImage, size: f32) {
    let thick = (size * 0.045).max(2.0);
    let cx = size * 0.5;
    let cy = size * 0.48;
    let radius = size * 0.22;

    for (start, end) in [
        (std::f32::consts::PI * 0.15, std::f32::consts::PI * 0.85),
        (std::f32::consts::PI * 1.15, std::f32::consts::PI * 1.85),
    ] {
        let steps = 28;
        let mut prev: Option<(f32, f32)> = None;
        for i in 0..=steps {
            let t = start + (end - start) * i as f32 / steps as f32;
            let p = (cx + radius * t.cos(), cy + radius * t.sin());
            if let Some((px, py)) = prev {
                line(canvas, px, py, p.0, p.1, thick, FG);
            }
            prev = Some(p);
        }
        // 箭头头部：沿圆弧切线方向张开。
        if let Some((px, py)) = prev {
            let arm = size * 0.09;
            let tangent = if end < std::f32::consts::PI {
                end + std::f32::consts::FRAC_PI_2
            } else {
                end - std::f32::consts::FRAC_PI_2
            };
            for spread in [-0.6f32, 0.6] {
                line(
                    canvas,
                    px,
                    py,
                    px + arm * (tangent + spread).cos(),
                    py + arm * (tangent + spread).sin(),
                    thick,
                    FG,
                );
            }
        }
    }
}

fn draw_arrow(canvas: &mut RgbaImage, size: f32, right: bool) {
    let thick = (size * 0.05).max(2.0);
    let w = canvas.width() as f32 - 1.0;
    let h = canvas.height() as f32 - 1.0;
    let cy = h * 0.5;

    // 横杆两端。`lo + hi == w`，所以两者关于中心严格对称。
    let lo = w * 0.20;
    let hi = w * 0.80;

    // 箭尖：从横杆末端往回 head_len，上下张开 ±spread。
    let spread = h * 0.20;
    let head_len = w * 0.22;

    if right {
        line_h(canvas, lo, hi, cy, thick, FG);
        line(canvas, hi - head_len, cy - spread, hi, cy, thick, FG);
        line(canvas, hi, cy, hi - head_len, cy + spread, thick, FG);
    } else {
        line_h(canvas, hi, lo, cy, thick, FG);
        line(canvas, lo + head_len, cy - spread, lo, cy, thick, FG);
        line(canvas, lo, cy, lo + head_len, cy + spread, thick, FG);
    }

    // 横杆两端补上圆头。
    //
    // `line_h` 画的是方头，而箭尖（`line` 用圆点铺成）是圆头，向外多伸
    // 半个线宽。两端头部形状不同会让包围盒左右不对称，视觉上箭头会「偏」。
    // 统一成圆头后，包围盒左右各多出 `thick/2`，仍然严格对称。
    let cap = thick / 2.0;
    disc(canvas, lo, cy, cap, FG);
    disc(canvas, hi, cy, cap, FG);
}

// ─────────────────── 基础图元 ───────────────────

/// 把一个像素按 alpha 混到画布上（`alpha` 为 1.0 时就是直接覆盖）。
///
/// 越界的坐标直接丢弃，这样调用方画图形时不用自己裁剪边界。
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

/// 实心圆。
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

/// 实心圆角矩形。
///
/// `r` 是圆角半径，会自动收敛到不超过宽高的一半。
fn rounded_rect(canvas: &mut RgbaImage, x: f32, y: f32, w: f32, h: f32, r: f32, colour: Rgba<u8>) {
    let r = r.min(w / 2.0).min(h / 2.0);
    for py in y as i32..(y + h) as i32 {
        for px in x as i32..(x + w) as i32 {
            let fx = px as f32 + 0.5;
            let fy = py as f32 + 0.5;

            // 判断这个像素是否落在四个圆角区域之外
            let near_left = fx < x + r;
            let near_right = fx > x + w - r;
            let near_top = fy < y + r;
            let near_bottom = fy > y + h - r;

            let corner_x = if near_left {
                x + r
            } else if near_right {
                x + w - r
            } else {
                fx
            };
            let corner_y = if near_top {
                y + r
            } else if near_bottom {
                y + h - r
            } else {
                fy
            };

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

/// 圆角矩形的**描边**（空心）。
///
/// 做法：像素落在「外圆角矩形」内、且不在「向内收缩 `thick` 的内圆角矩形」
/// 内，就上色。比拼接直线和圆弧简单，转角也不会出现缝隙。
fn rounded_rect_ring(
    canvas: &mut RgbaImage,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    thick: f32,
    colour: Rgba<u8>,
) {
    let outer_r = r.min(w / 2.0).min(h / 2.0);
    let inner_x = x + thick;
    let inner_y = y + thick;
    let inner_w = w - thick * 2.0;
    let inner_h = h - thick * 2.0;
    let inner_r = (r - thick).max(0.0);

    for py in y as i32..(y + h).ceil() as i32 {
        for px in x as i32..(x + w).ceil() as i32 {
            let fx = px as f32 + 0.5;
            let fy = py as f32 + 0.5;

            if !inside_rounded_rect(fx, fy, x, y, w, h, outer_r) {
                continue;
            }
            // 内框比外框小一圈，落在内框里的像素就是「空心」部分
            if inner_w > 0.0
                && inner_h > 0.0
                && inside_rounded_rect(fx, fy, inner_x, inner_y, inner_w, inner_h, inner_r)
            {
                continue;
            }
            blend_px(canvas, px, py, colour, 1.0);
        }
    }
}

/// 点是否落在圆角矩形内。
fn inside_rounded_rect(px: f32, py: f32, x: f32, y: f32, w: f32, h: f32, r: f32) -> bool {
    if px < x || py < y || px > x + w || py > y + h {
        return false;
    }
    let r = r.min(w / 2.0).min(h / 2.0);

    // 先算出最近的圆角圆心，再看距离
    let cx = px.clamp(x + r, x + w - r);
    let cy = py.clamp(y + r, y + h - r);
    let dx = px - cx;
    let dy = py - cy;
    dx * dx + dy * dy <= r * r
}

/// 月牙：一个大圆减去一个偏移的小圆。
///
/// - `r`：外圆半径
/// - `cut_r`：被挖掉的那个圆的半径
/// - `offset_x` / `offset_y`：挖掉圆相对外圆圆心的偏移（单位是半径的倍数）
///
/// 偏移量决定月牙的「胖瘦」：偏移越大，剩下的部分越细。
fn crescent(
    canvas: &mut RgbaImage,
    cx: f32,
    cy: f32,
    r: f32,
    cut_r: f32,
    offset_x: f32,
    offset_y: f32,
    colour: Rgba<u8>,
) {
    let cut_cx = cx + r * offset_x;
    let cut_cy = cy + r * offset_y;

    let x0 = (cx - r).floor() as i32;
    let x1 = (cx + r).ceil() as i32;
    let y0 = (cy - r).floor() as i32;
    let y1 = (cy + r).ceil() as i32;

    for y in y0..=y1 {
        for x in x0..=x1 {
            let dx = x as f32 - cx;
            let dy = y as f32 - cy;
            if dx * dx + dy * dy > r * r {
                continue;
            }

            let cdx = x as f32 - cut_cx;
            let cdy = y as f32 - cut_cy;
            if cdx * cdx + cdy * cdy <= cut_r * cut_r {
                continue;
            }

            blend_px(canvas, x, y, colour, 1.0);
        }
    }
}

/// 水平线段（带粗细）。
///
/// 端点可能反向传入（画右侧拐角时会给出 `x0 > x1`），必须先归一化，
/// 否则 `x_start..=x_end` 是空区间，整条线画不出来。
fn line_h(canvas: &mut RgbaImage, x0: f32, x1: f32, y: f32, thick: f32, colour: Rgba<u8>) {
    let half = thick / 2.0;
    let y_start = (y - half).round() as i32;
    let y_end = (y + half).round() as i32;
    let x_start = x0.min(x1).round() as i32;
    let x_end = x0.max(x1).round() as i32;

    for py in y_start..=y_end {
        for px in x_start..=x_end {
            blend_px(canvas, px, py, colour, 1.0);
        }
    }
}

/// 垂直线段（带粗细）。同样要归一化端点顺序。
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
///
/// 沿线段等距铺一串实心圆点。步数按线段长度取，保证不会出现断点。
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

    /// 造一块深灰底画布，和真实键面的底色一致。
    fn blank() -> RgbaImage {
        RgbaImage::from_pixel(144, 144, Rgba([30, 30, 30, 255]))
    }

    /// 数一下有多少像素被点亮了，用来判断图标有没有画出来。
    fn painted(img: &RgbaImage) -> usize {
        img.pixels().filter(|p| p[0] > 60 || p[1] > 60 || p[2] > 60).count()
    }

    /// 被点亮像素的包围盒 `(左, 上, 右, 下)`，闭区间。
    fn bounds(img: &RgbaImage) -> (u32, u32, u32, u32) {
        let lit = |p: &Rgba<u8>| p[0] > 60 || p[1] > 60 || p[2] > 60;
        let xs: Vec<u32> = img.enumerate_pixels().filter(|(_, _, p)| lit(p)).map(|(x, _, _)| x).collect();
        let ys: Vec<u32> = img.enumerate_pixels().filter(|(_, _, p)| lit(p)).map(|(_, y, _)| y).collect();
        (
            *xs.iter().min().unwrap(),
            *ys.iter().min().unwrap(),
            *xs.iter().max().unwrap(),
            *ys.iter().max().unwrap(),
        )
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
        assert_eq!(glyph_for("com.elgato.streamdeck.system.sleep", &none), Some(Glyph::Sleep));
        assert_eq!(glyph_for("com.elgato.streamdeck.page.next", &none), Some(Glyph::PageNext));
        assert_eq!(
            glyph_for("com.elgato.streamdeck.page.previous", &none),
            Some(Glyph::PagePrevious)
        );
    }

    #[test]
    fn every_glyph_draws_something() {
        for glyph in [
            Glyph::Screenshot,
            Glyph::Microphone,
            Glyph::Sleep,
            Glyph::PageNext,
            Glyph::PagePrevious,
            Glyph::MultiAction,
            Glyph::ToggleAction,
        ] {
            let mut canvas = blank();
            draw(&mut canvas, glyph);
            assert!(painted(&canvas) > 200, "{glyph:?} 画得太少了");
        }
    }

    #[test]
    fn multi_and_toggle_actions_have_glyphs() {
        let none = serde_json::json!({});
        assert_eq!(glyph_for("opendeck.multiaction", &none), Some(Glyph::MultiAction));
        assert_eq!(glyph_for("opendeck.multiaction_switch", &none), Some(Glyph::ToggleAction));
        assert_eq!(glyph_for("opendeck.randomaction", &none), Some(Glyph::MultiAction));
        assert_eq!(glyph_for("opendeck.toggleaction", &none), Some(Glyph::ToggleAction));
    }

    /// 翻页箭头必须视觉居中——用户明确要求过。
    ///
    /// 判据是**包围盒**居中，不是重心：箭尖那一段像素比横杆密集得多，
    /// 重心天然偏向前方，用重心判断会误报。
    #[test]
    fn page_arrows_are_centred() {
        let last = 143.0;
        for glyph in [Glyph::PageNext, Glyph::PagePrevious] {
            let mut canvas = blank();
            draw(&mut canvas, glyph);
            let (left, top, right, bottom) = bounds(&canvas);

            let mid_x = (left as f32 + right as f32) / 2.0;
            let mid_y = (top as f32 + bottom as f32) / 2.0;
            assert!(
                (mid_x - last / 2.0).abs() <= 1.0,
                "{glyph:?} 水平没居中：包围盒 {left}..{right}"
            );
            assert!(
                (mid_y - last / 2.0).abs() <= 1.0,
                "{glyph:?} 垂直没居中：包围盒 {top}..{bottom}"
            );
        }
    }

    /// 左右两个箭头必须互为镜像。
    #[test]
    fn page_arrows_mirror_each_other() {
        let mut left = blank();
        let mut right = blank();
        draw(&mut left, Glyph::PagePrevious);
        draw(&mut right, Glyph::PageNext);

        for (x, y, p) in left.enumerate_pixels() {
            let mirrored = right.get_pixel(143 - x, y);
            assert_eq!(
                p[0] > 60,
                mirrored[0] > 60,
                "({x}, {y}) 不是镜像"
            );
        }
    }
}
