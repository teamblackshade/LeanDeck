//! 把 `ActionInstance` 渲染成可以直接写到设备的图。
//!
//! 这一层对应原版 Svelte 的 `renderImage()`：给定一个动作实例，
//! 输出一张 144×144 的 JPEG data URI。
//!
//! ```text
//! ActionInstance
//!   └─ states[current_state]
//!        ├─ image_override / image   → 解码 → 按 image_scale 缩放居中
//!        ├─ background_colour        → 先铺底
//!        ├─ text / text_override     → 按 alignment 画（带描边/下划线）
//!        └─ → 144×144 JPEG data URI
//! ```

use image::RgbaImage;

use crate::render::{self, Align, TextSpec};
use image::Rgba;
use crate::shared::ActionInstance;

/// 把实例当前状态渲染成 data URI。
///
/// 返回 `None` 表示这个实例没有任何可画的内容（连背景色都没有），
/// 调用方应该清空该键而不是画一张黑图。
pub fn render_instance(instance: &ActionInstance) -> Option<String> {
    let state = instance
        .states
        .get(instance.current_state as usize)
        .or_else(|| instance.states.first())?;

    let mut canvas = RgbaImage::new(render::KEY_SIZE, render::KEY_SIZE);

    // 1) 背景色。Elgato 的默认值是 "#000000"，那种情况跳过（保持透明/黑）。
    let background = render::parse_colour(&state.background_colour);
    let has_background = background.is_some_and(|c| c != Rgba([0, 0, 0, 255]));

    // 2) 主图
    let image_source = state
        .image_override
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&state.image);

    let picture = if image_source.trim().is_empty() {
        None
    } else {
        crate::image_source::resolve_image_bytes(image_source)
            .ok()
            .and_then(|bytes| image::load_from_memory(&bytes).ok())
    };

    // 标题文字。
    //
    // Elgato 的 `show` 语义是「有图标时是否叠加标题」。迁移过来的内置动作
    // （openapp / hotkey / openchild …）在官方数据里只有 `Title`，图标由
    // Elgato 程序自带的资源提供，我们没有那份资源，所以这些键 `show=false`
    // 且没有图。此时若还遵守 `show` 就会得到纯黑键——用户完全认不出按键。
    // 因此：只有在「确实有图或背景色」时才尊重 `show`，否则退回显示标题。
    let title = state
        .text_override
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&state.text);
    let has_title = !title.trim().is_empty();

    let draw_title = has_title && (state.show || (picture.is_none() && !has_background));

    if picture.is_none() && !has_background && !draw_title {
        return None;
    }

    if let Some(colour) = background {
        if has_background {
            for pixel in canvas.pixels_mut() {
                *pixel = colour;
            }
        }
    }

    if let Some(picture) = &picture {
        draw_picture(&mut canvas, picture, state.image_scale);
    }

    // 3) 标题
    if draw_title {
        let colour = render::parse_colour(&state.colour).unwrap_or(Rgba([255, 255, 255, 255]));
        let stroke = render::parse_colour(&state.stroke_colour).unwrap_or(Rgba([0, 0, 0, 255]));

        render::draw_text(
            &mut canvas,
            &TextSpec {
                text: title,
                // Elgato 的 FontSize 是「逻辑像素」，键面是 144 而 UI 预览是 72，
                // 所以这里乘 2。
                px: f32::from(state.size.0).clamp(6.0, 96.0) * 2.0,
                colour,
                stroke_colour: stroke,
                stroke_px: f32::from(state.stroke_size.0),
                align: Align::from_str(&state.alignment),
                bold: state.style.to_lowercase().contains("bold"),
                underline: state.underline,
            },
        );
    }

    Some(render::to_data_uri(&canvas))
}

/// 按 `image_scale` 把图片缩放居中画到画布。
fn draw_picture(canvas: &mut RgbaImage, picture: &image::DynamicImage, scale: u8) {
    let scale = if scale == 0 { 100 } else { scale };
    let factor = (scale.max(10) as f32) / 100.0;
    let target_w = (canvas.width() as f32 * factor).round().max(1.0) as u32;
    let target_h = (canvas.height() as f32 * factor).round().max(1.0) as u32;

    let resized = picture.resize_exact(target_w, target_h, image::imageops::FilterType::Lanczos3);
    let rgba = resized.to_rgba8();

    let x_off = (canvas.width() as i64 - target_w as i64) / 2;
    let y_off = (canvas.height() as i64 - target_h as i64) / 2;

    for (sx, sy, src) in rgba.enumerate_pixels() {
        let dx = x_off + sx as i64;
        let dy = y_off + sy as i64;
        if dx < 0 || dy < 0 || dx >= canvas.width() as i64 || dy >= canvas.height() as i64 {
            continue;
        }
        let dst = canvas.get_pixel_mut(dx as u32, dy as u32);
        let a = src[3] as f32 / 255.0;
        if a >= 0.999 {
            *dst = *src;
        } else if a > 0.001 {
            for i in 0..3 {
                dst[i] = (src[i] as f32 * a + dst[i] as f32 * (1.0 - a)).round() as u8;
            }
            dst[3] = 255;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::{Action, ActionContext, ActionInstance, ActionState};

    fn instance_with(state: ActionState) -> ActionInstance {
        ActionInstance {
            action: Action {
                name: "Test".to_owned(),
                uuid: "test.action".to_owned(),
                plugin: "test".to_owned(),
                tooltip: String::new(),
                icon: String::new(),
                disable_automatic_states: false,
                visible_in_action_list: true,
                supported_in_multi_actions: true,
                property_inspector: String::new(),
                controllers: vec!["Keypad".to_owned()],
                encoder: None,
                states: vec![state.clone()],
            },
            context: ActionContext {
                device: "sd-test".to_owned(),
                profile: "Default".to_owned(),
                controller: "Keypad".to_owned(),
                position: 0,
                index: 0,
            },
            states: vec![state],
            current_state: 0,
            settings: serde_json::Value::Null,
            children: None,
        }
    }

    /// 完全没有内容的实例应该返回 None（调用方据此清空键）。
    #[test]
    fn empty_state_renders_nothing() {
        let inst = instance_with(ActionState::default());
        assert!(render_instance(&inst).is_none());
    }

    /// 只有背景色也应该渲染出图。
    #[test]
    fn background_only_renders() {
        let state = ActionState {
            background_colour: "#1e88e5".to_owned(),
            ..Default::default()
        };
        let inst = instance_with(state);
        let uri = render_instance(&inst).expect("有背景色就该出图");
        assert!(uri.starts_with("data:image/jpeg;base64,"));
    }

    /// 只有文字也应该渲染出图。
    #[test]
    fn text_only_renders() {
        let state = ActionState {
            show: true,
            text: "Hello".to_owned(),
            colour: "#ffffff".to_owned(),
            size: crate::shared::FontSize(12),
            ..Default::default()
        };
        let inst = instance_with(state);
        let uri = render_instance(&inst).expect("有文字就该出图");
        assert!(uri.starts_with("data:image/jpeg;base64,"));
    }

    /// `show: false` + 无图无背景 + 有文字 → 仍要渲染标题。
    ///
    /// 迁移过来的 Elgato 内置动作（openapp / hotkey …）就是这种：
    /// 官方数据里只有 `Title`，图标由 Elgato 自带资源提供，我们没有。
    /// 如果遵守 `show` 就会得到纯黑键，用户完全认不出按键。
    #[test]
    fn hidden_title_still_renders_without_picture() {
        let state = ActionState {
            show: false,
            text: "Magpie".to_owned(),
            colour: "#ffffff".to_owned(),
            size: crate::shared::FontSize(12),
            ..Default::default()
        };
        let inst = instance_with(state);
        let uri = render_instance(&inst).expect("无图无背景时标题要顶上");
        assert!(uri.starts_with("data:image/jpeg;base64,"));
    }

    /// `show: false` 但有背景色 → 只画背景，不画标题（尊重 show）。
    #[test]
    fn hidden_title_is_respected_when_background_exists() {
        let with_title = ActionState {
            show: false,
            text: "Magpie".to_owned(),
            colour: "#ffffff".to_owned(),
            background_colour: "#1e88e5".to_owned(),
            size: crate::shared::FontSize(12),
            ..Default::default()
        };
        let without_title = ActionState {
            text: String::new(),
            ..with_title.clone()
        };

        let a = render_instance(&instance_with(with_title)).expect("有背景色就该出图");
        let b = render_instance(&instance_with(without_title)).expect("有背景色就该出图");
        assert_eq!(a, b, "show=false 时不应该画标题");
    }
}
