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

/// 没有显式背景色、也没有图时的键面底色。
///
/// 取深灰而不是纯黑：Elgato 的键帽本身是深色的，纯黑会让整块板子远看
/// 像没通电。这个值接近 Elgato 官方默认键面的观感。
const DEFAULT_KEY_BACKGROUND: Rgba<u8> = Rgba([38, 38, 38, 255]);

/// 渲染缓存上限（按「设备/页/键位」分条，不是按内容签名）。
///
/// 之前按内容签名存、到 1024 条才整体清空：时钟键每分钟一个新签名，
/// 硬件监控键每秒一个新签名，旧签名永远不淘汰——长跑几小时能吃掉
/// 几十 MB。现在每个键位只保留「当前这一张」，新内容直接覆盖旧条目，
/// 条目数 = 见过的键位数，天然有界。
const RENDER_CACHE_LIMIT: usize = 256;

struct CacheEntry {
    signature: String,
    canvas: std::sync::Arc<RgbaImage>,
    /// 最近一次被 GUI 命中的序号，逼近上限时淘汰最久未用的。
    tick: u64,
}

/// 渲染缓存：`设备.页.控制器.位置.子序号` → 当前画布。
///
/// ## 为什么需要
///
/// [`render_canvas`] 一次要做：解码图片、Lanczos 缩放、文字光栅化、
/// （时钟还要取天气）、编码。硬件只在「键面变了」的时候调一次，没问题。
/// 但 GUI 是**每帧**重绘，60 帧/秒 × 32 键 = 每秒近两千次，会把界面拖死。
///
/// 所以缓存一层：键位不变且内容签名不变就直接复用上一张画布。存 `Arc`
/// 是为了让 GUI 和缓存共享同一份像素，不用每帧克隆 83 KB × 32。
static RENDER_CACHE: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, CacheEntry>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));
static RENDER_TICK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 一张渲染好的键面，带它的内容签名。
///
/// GUI 用 `signature` 当纹理缓存的键：签名不变就不用重建纹理。
pub struct RenderedKey {
    pub signature: String,
    pub canvas: std::sync::Arc<RgbaImage>,
}

/// 这个实例当前该长什么样，用一串短字符串概括。
///
/// 只要签名不变，画出来的图就一定不变。签名覆盖所有会影响像素的输入：
/// 当前状态、图片、文字、颜色、字号、对齐、设置，以及**动态内容的时间戳**
/// （时钟、运行绿点）。
///
/// 天气不参与签名：它有自己的 600 秒缓存，而且由后台 ticker 触发重画，
/// 不需要 GUI 这边感知。
fn render_signature(instance: &ActionInstance) -> String {
    use std::fmt::Write as _;

    let mut sig = String::with_capacity(128);
    let _ = write!(
        sig,
        "{}|{}|{}|",
        instance.context.device, instance.context.profile, instance.context.position
    );

    // Toggle Action 键面显示当前子动作，签名也要跟着当前子动作变化。
    if instance.action.uuid == "opendeck.toggleaction"
        && let Some(child) = instance
            .children
            .as_ref()
            .and_then(|children| children.get(instance.current_state as usize))
    {
        let _ = write!(
            sig,
            "toggle|{}|{}",
            instance.current_state,
            render_signature(child)
        );
        return sig;
    }

    // 时钟：动态内容。
    //
    // 这里**不能**调 `clock::face` 再拿 `face.time` 当签名——那要算时区、
    // 查天气，每次签名都要几十微秒，32 键 × 60 帧就白白烧掉几十毫秒。
    // 直接用「当前时间戳的档位」更便宜，效果一样：
    // - 显示秒 → 按秒分档，每档重画一次
    // - 冒号闪烁 → 按 2 秒分档（闪烁的周期就是 2 秒）
    // - 其余 → 按分钟分档
    if is_clock(instance) {
        let settings = crate::clock::ClockSettings::from_settings(&instance.settings);
        let now = chrono::Utc::now().timestamp();
        let tick = if settings.show_seconds {
            1
        } else if settings.flash_colons {
            2
        } else {
            60
        };
        let _ = write!(sig, "clock|{}|{now}|", instance.settings);
        let _ = write!(sig, "t{}", now / tick);
        return sig;
    }

    let _ = write!(sig, "{}|{}|", instance.action.uuid, instance.current_state);

    // Page Indicator 显示的是页组位置，页码变化必须让签名变化。
    if instance.action.uuid == "com.elgato.streamdeck.page.indicator" {
        let (current, total) = crate::events::frontend::profiles::remembered_page_number(&instance.context.device)
            .unwrap_or((1, 1));
        let _ = write!(sig, "page|{current}/{total}|");
    }

    if let Some(state) = instance
        .states
        .get(instance.current_state as usize)
        .or_else(|| instance.states.first())
    {
        let _ = write!(
            sig,
            "{}|{:?}|{}|{}|{}|{:?}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|",
            state.image,
            state.image_override,
            state.image_scale,
            state.background_colour,
            state.text,
            state.text_override,
            state.show,
            state.colour,
            state.stroke_colour,
            state.alignment,
            state.family,
            state.style,
            state.size.0,
            state.stroke_size.0,
            state.underline,
            state.name,
        );
    }

    // 设置会影响图标识别（截图/语音输入靠 Hotkeys 判断）和启动路径。
    let _ = write!(sig, "{}|", instance.settings);

    // 运行绿点：进程状态变了必须重画。
    if let Some(path) = launch_path(instance) {
        let _ = write!(sig, "{}|{}", path, crate::app_running::is_running(&path));
    }

    sig
}

/// 清空键面渲染缓存。切页时调用：旧页的画布不再显示，没必要继续占内存。
pub fn clear_render_cache() {
    if let Ok(mut cache) = RENDER_CACHE.lock() {
        cache.clear();
    }
}

/// 带缓存的画布渲染。
///
/// GUI 每帧调用这个，硬件走 [`render_instance`]。两者画出来的像素完全
/// 一致——GUI 用同一份画布，只是不经过 JPEG 编码。
pub fn render_canvas_cached(instance: &ActionInstance) -> Option<RenderedKey> {
    let key = instance.context.to_string();
    let signature = render_signature(instance);
    let tick = RENDER_TICK.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

    if let Ok(mut cache) = RENDER_CACHE.lock()
        && let Some(entry) = cache.get_mut(&key)
        && entry.signature == signature
    {
        entry.tick = tick;
        return Some(RenderedKey {
            signature,
            canvas: entry.canvas.clone(),
        });
    }

    let canvas = std::sync::Arc::new(render_canvas(instance)?);

    if let Ok(mut cache) = RENDER_CACHE.lock() {
        // 新键位且已满：淘汰最久没被 GUI 看到的那一条。
        if !cache.contains_key(&key) && cache.len() >= RENDER_CACHE_LIMIT
            && let Some(victim) = cache.iter().min_by_key(|(_, e)| e.tick).map(|(k, _)| k.clone())
        {
            cache.remove(&victim);
        }
        // 同键位新内容：覆盖旧条目，不新增。
        cache.insert(
            key,
            CacheEntry {
                signature: signature.clone(),
                canvas: canvas.clone(),
                tick,
            },
        );
    }

    Some(RenderedKey { signature, canvas })
}

/// 把实例当前状态渲染成 data URI。
///
/// 返回 `None` 表示这个实例没有任何可画的内容（连背景色都没有），
/// 调用方应该清空该键而不是画一张黑图。
pub fn render_instance(instance: &ActionInstance) -> Option<String> {
    render_canvas(instance).map(|canvas| render::to_data_uri(&canvas))
}

/// 把实例当前状态渲染成像素画布。
///
/// 硬件走 [`render_instance`]（要 JPEG data URI），GUI 走这里直接拿像素
/// 建纹理——省掉一次 JPEG 编码再解码的往返，也保证两边画面**完全一致**。
pub fn render_canvas(instance: &ActionInstance) -> Option<RgbaImage> {
    // Toggle Action 的键面跟当前选中的子动作一致。
    if instance.action.uuid == "opendeck.toggleaction"
        && let Some(child) = instance
            .children
            .as_ref()
            .and_then(|children| children.get(instance.current_state as usize))
    {
        return render_canvas(child);
    }

    let state = instance
        .states
        .get(instance.current_state as usize)
        .or_else(|| instance.states.first())?;

    let mut canvas = RgbaImage::new(render::KEY_SIZE, render::KEY_SIZE);

    // 1) 背景色。
    //
    // Elgato 的默认值是 "#000000"（或空），这种情况在官方软件里显示为
    // **深灰键面**而不是纯黑——因为 Elgato 的键帽本身有底色，纯黑看起来
    // 像坏键。迁移过来的内置动作大多没有背景色，如果照搬纯黑，整块板子
    // 远看就是「一片黑」。
    //
    // 所以：没有显式背景色时铺一层深灰，让每个键都有实体感。
    let background = render::parse_colour(&state.background_colour);
    let has_background = background.is_some_and(|c| c != Rgba([0, 0, 0, 255]));

    // 2) 主图
    let image_source = state
        .image_override
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&state.image);

    let mut picture = if image_source.trim().is_empty() {
        None
    } else {
        crate::image_source::resolve_image_bytes(image_source)
            .ok()
            .and_then(|bytes| image::load_from_memory(&bytes).ok())
    };

    // 时钟是动态内容：画布上直接写字，不走「图片」路径。
    if is_clock(instance) {
        return Some(render_clock(instance));
    }

    // 官方 Page Indicator：键面显示当前页码（1/3），不需要配置。
    if instance.action.uuid == "com.elgato.streamdeck.page.indicator" {
        return Some(render_page_indicator(instance));
    }

    // 没有图片时，如果是「打开应用」动作，从 exe/lnk 里提取系统图标。
    //
    // Elgato 官方按键显示的是应用图标 + 名称，图标是运行时从系统取的，
    // 迁移过来的数据里没有图片文件。不补这一步，所有快捷启动键都只有文字。
    if picture.is_none()
        && let Some(icon) = app_icon_for(instance)
    {
        picture = Some(icon);
    }

    // 还没有图时，给「功能键」画矢量图标。
    //
    // 截屏 / 语音输入 / 熄屏 / 翻页这些动作在 Elgato 官方是带图标的，图标
    // 在 Elgato 自己的资源包里。迁移过来的数据只有标题，键面就是一片深灰
    // 加几个字——用户明确要求补图标。
    //
    // 只在完全没有图时补：用户自己配了图的键不动。
    let glyph = if picture.is_none() {
        crate::glyphs::glyph_for(&instance.action.uuid, &instance.settings)
    } else {
        None
    };

    // Elgato 的 `show` 语义是「有图标时是否叠加标题」。
    //
    // 迁移过来的内置动作（openapp / hotkey / openchild …）在官方数据里只有
    // `Title`，图标由 Elgato 自带资源提供，我们没有那份资源。这些键
    // `show=false` 且没有图——若严格遵守 `show` 就只剩底色，用户认不出按键。
    //
    // 规则：
    // - 有图 且 show=true  → 图标 + 标题（官方标准布局）
    // - 有图 且 show=false → 只有图标
    // - 没图               → 只有标题（标题是唯一信息）
    //
    // 注意 `picture` 此时可能来自 app_icon_for（系统图标），那种情况下
    // 图标是「我们补的」而不是用户配置的，标题仍然要画——否则快捷启动键
    // 只剩下一个图标，看不出是哪个应用。
    let title = display_title(instance, state);
    let has_title = !title.trim().is_empty();

    let icon_is_synthesised = picture.is_some() && state.image.trim().is_empty() && state.image_override.is_none();
    let draw_title = has_title && (state.show || picture.is_none() || icon_is_synthesised);

    // 空键（无图、无背景、无标题、无图标）才返回 None 交给调用方清空。
    // 其余一律出图：即使只有标题，也要配上深灰底，否则就是黑键。
    if picture.is_none() && glyph.is_none() && !has_background && !has_title {
        return None;
    }

    if has_background {
        let colour = background.unwrap();
        for pixel in canvas.pixels_mut() {
            *pixel = colour;
        }
    } else if picture.is_none() {
        // 没有图、也没有有效背景色（空 / 纯黑）：铺深灰键面，
        // 避免整块板子看起来是黑的。有图时不铺，让图自己带背景。
        for pixel in canvas.pixels_mut() {
            *pixel = DEFAULT_KEY_BACKGROUND;
        }
    }

    if let Some(picture) = &picture {
        // 图标大小由用户的 image_scale 决定（10%–200%，100% 铺满键面）。
        let scale = if state.image_scale == 0 { 100 } else { state.image_scale };
        draw_picture_at(&mut canvas, picture, scale, false);
    }

    // 功能键的矢量图标：画在上半部分，给底部标题留位置。
    if let Some(glyph) = glyph {
        crate::glyphs::draw(&mut canvas, glyph);
    }

    // 3) 标题
    if draw_title {
        let colour = render::parse_colour(&state.colour).unwrap_or(Rgba([255, 255, 255, 255]));
        let stroke = render::parse_colour(&state.stroke_colour).unwrap_or(Rgba([0, 0, 0, 255]));
        let align = if picture.is_none() && glyph.is_some() {
            Align::Bottom
        } else if is_launch_action(instance) {
            // 快捷启动键：官方布局是「图标居中 + 标题贴底」。老数据/旧默认值
            // 存的 `middle` 要按底部画，显式的 `top` 才保留。
            launch_title_align(&state.alignment)
        } else {
            Align::from_str(&state.alignment)
        };

        // 图标铺满时，只有文字也贴底才铺半透明黑带；top/middle 对齐不铺。
        if picture.is_some() && matches!(align, Align::Bottom) {
            draw_title_backdrop(&mut canvas);
        }

        // Elgato 的 FontSize 是 72px 预览下的逻辑像素，键面是 144px 所以乘 2。
        // 再乘 1.15 补偿 ab_glyph 的 em 高度与可见字高之间的差距。
        let base_px = f32::from(state.size.0).clamp(6.0, 96.0) * 2.0 * 1.15;

        // 自动缩字：最长的行放不下就逐步缩小，避免文字被键面裁掉。
        let padding = render::KEY_SIZE as f32 * 0.08;
        let max_width = render::KEY_SIZE as f32 - padding * 2.0;
        let mut px = base_px;
        while px > 8.0 {
            let widest = title
                .split('\n')
                .map(|line| render::measure_text(line, px))
                .fold(0.0_f32, f32::max);
            if widest <= max_width {
                break;
            }
            px *= 0.92;
        }

        render::draw_text(
            &mut canvas,
            &TextSpec {
                text: title,
                px,
                colour,
                stroke_colour: stroke,
                stroke_px: f32::from(state.stroke_size.0),
                // 用户设置的标题对齐方式（迁移的 Elgato 布局已写入 alignment）。
                align,
                bold: state.style.to_lowercase().contains("bold"),
                underline: state.underline,
                centre_y: None,
                centre_x: None,
            },
        );
    }

    // 4) 运行状态绿点。
    //
    // Elgato 官方会在「已运行的应用」右上角画一个小绿点。用户靠它判断
    // 要不要再点一次，所以这是功能而不是装饰。
    if let Some(path) = launch_path(instance)
        && crate::app_running::is_running(&path)
    {
        draw_status_dot(&mut canvas);
    }

    Some(canvas)
}

/// 取出「打开应用」动作的当前启动路径，供图标和绿点共用。
fn launch_path(instance: &ActionInstance) -> Option<String> {
    if !is_launch_action(instance) {
        return None;
    }

    crate::builtin_actions::resolve_open_app_path(&instance.settings)
}

/// 这个动作是否属于「启动类」（打开应用 / 打开文件 / 打开网址）。
///
/// 这些键在官方软件里都是「图标居中 + 标题贴底」的布局。
fn is_launch_action(instance: &ActionInstance) -> bool {
    let uuid = instance.action.uuid.as_str();
    uuid.ends_with("system.openapp") || uuid.ends_with("system.open") || uuid.ends_with("system.website")
}

/// 启动类动作的标题对齐方式。
///
/// Elgato 官方布局把标题放在键面底部，而旧数据（以及 `ActionState::default`）
/// 里存的是 `middle`。两者无法区分，所以这里把空值 / `middle` / `bottom`
/// 一律当底部处理，只有显式的 `top` 保留为顶部。
fn launch_title_align(alignment: &str) -> Align {
    match alignment.trim().to_lowercase().as_str() {
        "top" => Align::Top,
        _ => Align::Bottom,
    }
}

/// 按键上实际显示的标题。
///
/// 新放置的「Open Application」默认标题就是动作名；用户填好应用名后，
/// 用 `settings.app_name` 替换这个占位标题，避免每个键都写着 Open Application。
fn display_title<'a>(instance: &'a ActionInstance, state: &'a crate::shared::ActionState) -> &'a str {
    let raw = state
        .text_override
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&state.text);
    if instance.action.uuid == "com.elgato.streamdeck.system.openapp"
        && (raw.trim().is_empty() || raw == instance.action.name)
        && let Some(name) = instance
            .settings
            .get("app_name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        return name;
    }
    raw
}

/// 在键面底部铺一条半透明黑带，让叠在图标上的标题可读。
fn draw_title_backdrop(canvas: &mut RgbaImage) {
    let height = canvas.height() as f32;
    let start = (height * 0.62) as u32;

    for y in start..canvas.height() {
        // 从上到下渐深，避免生硬的横线。
        let t = (y - start) as f32 / (canvas.height() - start).max(1) as f32;
        let alpha = (t * 0.78).clamp(0.0, 0.78);

        for x in 0..canvas.width() {
            let dst = canvas.get_pixel_mut(x, y);
            for i in 0..3 {
                dst[i] = (dst[i] as f32 * (1.0 - alpha)).round() as u8;
            }
            dst[3] = 255;
        }
    }
}

/// 这个动作是不是时钟。
fn is_clock(instance: &ActionInstance) -> bool {
    instance.action.uuid == "com.elgato.clocks.action" || instance.action.uuid == "opendeck.clock"
}

/// `Page Indicator`：深灰键面 + 居中页码（`1/3`）。
///
/// 官方帮助中心说明它「显示当前 profile 的页码，无需配置」，所以这里不读
/// 用户标题，直接用页组位置。没有页组信息时显示 `1/1`。
fn render_page_indicator(instance: &ActionInstance) -> RgbaImage {
    let state = instance
        .states
        .get(instance.current_state as usize)
        .or_else(|| instance.states.first());
    let mut canvas = RgbaImage::new(render::KEY_SIZE, render::KEY_SIZE);

    // 背景：尊重用户设置的背景色，没有就用默认深灰。
    let background = state
        .and_then(|state| render::parse_colour(&state.background_colour))
        .filter(|colour| *colour != Rgba([0, 0, 0, 255]))
        .unwrap_or(DEFAULT_KEY_BACKGROUND);
    for pixel in canvas.pixels_mut() {
        *pixel = background;
    }

    // 用户自己配了图就先用图（官方也允许给 Page Indicator 换图）。
    let image_source = state.and_then(|state| {
        state
            .image_override
            .as_deref()
            .filter(|path| !path.trim().is_empty())
            .or(Some(state.image.as_str()))
            .filter(|path| !path.trim().is_empty())
    });
    if let Some(source) = image_source
        && let Ok(bytes) = crate::image_source::resolve_image_bytes(source)
        && let Ok(picture) = image::load_from_memory(&bytes)
    {
        let scale = state.map(|state| state.image_scale).filter(|scale| *scale > 0).unwrap_or(100);
        draw_picture_at(&mut canvas, &picture, scale, false);
    }

    let (current, total) = crate::events::frontend::profiles::remembered_page_number(&instance.context.device)
        .unwrap_or((1, 1));
    let title = crate::page_nav::indicator_title(crate::page_nav::PagePosition {
        index: current.saturating_sub(1),
        total,
    });

    let padding = render::KEY_SIZE as f32 * 0.08;
    let max_width = render::KEY_SIZE as f32 - padding * 2.0;
    let mut px = render::KEY_SIZE as f32 * 0.42;
    while px > 8.0 && render::measure_text(&title, px) > max_width {
        px *= 0.92;
    }

    let colour = state
        .and_then(|state| render::parse_colour(&state.colour))
        .unwrap_or(Rgba([236, 242, 250, 255]));
    render::draw_text(
        &mut canvas,
        &TextSpec {
            text: &title,
            px,
            colour,
            stroke_colour: Rgba([0, 0, 0, 255]),
            stroke_px: 0.0,
            align: Align::Middle,
            bold: true,
            underline: false,
            centre_y: None,
            centre_x: None,
        },
    );
    canvas
}

/// 把时钟画成键面图。
///
/// 布局（用户指定）：
/// - 背景：天气图（天空渐变 + 天气图标），没配地名时用深灰底
/// - 前景：大号时间
/// - 底部：星期 + 日期
fn render_clock(instance: &ActionInstance) -> RgbaImage {
    let settings = crate::clock::ClockSettings::from_settings(&instance.settings);
    let now = chrono::Utc::now();
    let face = crate::clock::face(&settings, now);

    let mut canvas = RgbaImage::new(render::KEY_SIZE, render::KEY_SIZE);

    // 1) 背景：天气
    let snapshot = if settings.weather_place.is_empty() {
        None
    } else {
        crate::weather::current(&settings.weather_place)
    };

    match &snapshot {
        Some(snapshot) => {
            crate::weather::draw_background(&mut canvas, snapshot);
        }
        None => {
            for pixel in canvas.pixels_mut() {
                *pixel = DEFAULT_KEY_BACKGROUND;
            }
        }
    }

    // 有天气背景时，背景已经自带下半压暗，这里不再重复叠一层。
    let has_weather = snapshot.is_some();

    let size = canvas.width() as f32;

    // 时间是主角：占满可用宽度，字号取到最大。
    let time_px = if face.time.chars().count() <= 5 {
        size * 0.40
    } else if face.time.chars().count() <= 8 {
        size * 0.30
    } else {
        size * 0.22
    };

    let time_colour = Rgba([255, 255, 255, 255]);
    let subtitle_colour = if has_weather {
        Rgba([214, 228, 245, 255])
    } else {
        Rgba([120, 190, 255, 255])
    };

    let has_subtitle = !face.subtitle.is_empty();
    // 时间居中偏下，日期贴底。
    let time_centre_y = if has_subtitle { size * 0.60 } else { size * 0.52 };

    // 厚重描边：白色文字压在任意天气背景上都读得清。
    let stroke_px = if has_weather { 3.0 } else { 1.5 };

    render::draw_text(
        &mut canvas,
        &TextSpec {
            text: &face.time,
            px: time_px,
            colour: time_colour,
            stroke_colour: Rgba([0, 0, 0, 255]),
            stroke_px,
            align: Align::Middle,
            bold: true,
            underline: false,
            centre_y: Some(time_centre_y),
            centre_x: None,
        },
    );

    if has_subtitle {
        render::draw_text(
            &mut canvas,
            &TextSpec {
                text: &face.subtitle,
                px: size * 0.135,
                colour: subtitle_colour,
                stroke_colour: Rgba([0, 0, 0, 255]),
                stroke_px: if has_weather { 2.0 } else { 1.0 },
                align: Align::Middle,
                bold: false,
                underline: false,
                centre_y: Some(size * 0.88),
                centre_x: None,
            },
        );
    }

    // 温度放左上角，避开居中的时间。
    if let Some(snapshot) = &snapshot {
        render::draw_text(
            &mut canvas,
            &TextSpec {
                text: &format!("{:.0}°", snapshot.temp),
                px: size * 0.115,
                colour: Rgba([226, 238, 252, 255]),
                stroke_colour: Rgba([0, 0, 0, 255]),
                stroke_px: 2.0,
                align: Align::Middle,
                bold: true,
                underline: false,
                centre_y: Some(size * 0.09),
                // 左上角：留出 14% 左边距，避开居中的时间。
                centre_x: Some(size * 0.16),
            },
        );
    }

    // 记录这次画的是哪一分钟，后台据此判断是否需要重画。
    crate::clock::mark_drawn(instance, &settings, now);

    canvas
}

/// 在键面右上角画一个绿色状态点。
fn draw_status_dot(canvas: &mut RgbaImage) {
    const GREEN: Rgba<u8> = Rgba([52, 211, 88, 255]);
    const RING: Rgba<u8> = Rgba([20, 24, 20, 255]);

    let size = canvas.width() as f32;
    let radius = size * 0.075;
    let centre_x = size - radius - size * 0.09;
    let centre_y = radius + size * 0.09;

    // 先画一圈深色描边，让绿点在浅色图标上也看得清。
    for dy in -(radius as i32 + 2)..=(radius as i32 + 2) {
        for dx in -(radius as i32 + 2)..=(radius as i32 + 2) {
            let x = centre_x as i32 + dx;
            let y = centre_y as i32 + dy;
            if x < 0 || y < 0 || x as u32 >= canvas.width() || y as u32 >= canvas.height() {
                continue;
            }
            let dist = ((dx * dx + dy * dy) as f32).sqrt();
            if dist <= radius + 2.0 {
                canvas.put_pixel(x as u32, y as u32, RING);
            }
        }
    }

    for dy in -(radius as i32)..=(radius as i32) {
        for dx in -(radius as i32)..=(radius as i32) {
            let x = centre_x as i32 + dx;
            let y = centre_y as i32 + dy;
            if x < 0 || y < 0 || x as u32 >= canvas.width() || y as u32 >= canvas.height() {
                continue;
            }
            if ((dx * dx + dy * dy) as f32).sqrt() <= radius {
                canvas.put_pixel(x as u32, y as u32, GREEN);
            }
        }
    }
}

/// 从「打开应用 / 打开文件」动作的 settings 里提取系统图标。
///
/// 只在没有显式图片时调用。字段顺序和 [`crate::builtin_actions`] 保持一致：
/// `exec` → `bundle_path` → `source`（.lnk）→ `path` → `app`。
fn app_icon_for(instance: &ActionInstance) -> Option<image::DynamicImage> {
    let path = launch_path(instance)?;
    let uri = crate::app_icon::icon_data_uri(&path)?;
    let bytes = crate::image_source::resolve_image_bytes(&uri).ok()?;
    image::load_from_memory(&bytes).ok()
}

/// 按 `image_scale` 把图片缩放画到画布。
///
/// `above_title` 为真时把图标放在上半部分，给底部标题留空间。
fn draw_picture_at(canvas: &mut RgbaImage, picture: &image::DynamicImage, scale: u8, above_title: bool) {
    let scale = if scale == 0 { 100 } else { scale };
    let factor = (scale.max(10) as f32) / 100.0;
    let target_w = (canvas.width() as f32 * factor).round().max(1.0) as u32;
    let target_h = (canvas.height() as f32 * factor).round().max(1.0) as u32;

    let resized = picture.resize_exact(target_w, target_h, image::imageops::FilterType::Lanczos3);
    let rgba = resized.to_rgba8();

    let x_off = (canvas.width() as i64 - target_w as i64) / 2;
    let y_off = if above_title {
        // 图标靠上：留 6% 顶部边距
        (canvas.height() as f32 * 0.06) as i64
    } else {
        (canvas.height() as i64 - target_h as i64) / 2
    };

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
            override_state: None,
            multi_action_delays: None,
            sequence: 0,
            auto_exit: None,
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

    /// `show: false` + 有背景色 + 有文字 → 仍要画标题。
    ///
    /// 迁移过来的内置动作没有图标，标题是唯一的信息来源。只有「有图」
    /// 的时候 `show=false` 才意味着「不要文字」。
    #[test]
    fn hidden_title_is_drawn_when_there_is_no_picture() {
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
        assert_ne!(a, b, "没有图时标题必须画出来");
    }

    #[test]
    fn toggle_action_renders_active_child() {
        let mut first = instance_with(ActionState {
            text: "First".to_owned(),
            colour: "#ffffff".to_owned(),
            ..Default::default()
        });
        first.action.uuid = "test.first".to_owned();
        first.action.name = "First".to_owned();
        first.context.index = 1;

        let mut second = instance_with(ActionState {
            text: "Second".to_owned(),
            colour: "#00ff00".to_owned(),
            ..Default::default()
        });
        second.action.uuid = "test.second".to_owned();
        second.action.name = "Second".to_owned();
        second.context.index = 2;

        let mut toggle = instance_with(ActionState {
            text: "Toggle Action".to_owned(),
            ..Default::default()
        });
        toggle.action.uuid = "opendeck.toggleaction".to_owned();
        toggle.action.name = "Toggle Action".to_owned();
        toggle.children = Some(vec![first.clone(), second.clone()]);
        toggle.current_state = 0;
        assert_eq!(render_canvas(&toggle), render_canvas(&first));
        let sig0 = render_signature(&toggle);
        toggle.current_state = 1;
        assert_eq!(render_canvas(&toggle), render_canvas(&second));
        assert_ne!(sig0, render_signature(&toggle), "切换子动作后签名必须变化");
    }

    #[test]
    fn open_app_uses_configured_app_name_for_default_title() {
        let mut state = ActionState {
            show: true,
            text: "Open Application".to_owned(),
            colour: "#ffffff".to_owned(),
            ..Default::default()
        };
        let mut inst = instance_with(state.clone());
        inst.action.uuid = "com.elgato.streamdeck.system.openapp".to_owned();
        inst.action.name = "Open Application".to_owned();
        inst.settings = serde_json::json!({ "app_name": "OpenCode" });
        assert_eq!(display_title(&inst, &state), "OpenCode");

        state.text = "我的应用".to_owned();
        assert_eq!(display_title(&inst, &state), "我的应用");
    }

    /// 快捷启动键的标题对齐：老数据里的 `middle` / 空值都按底部画，
    /// 只有显式的 `top` 保留。
    #[test]
    fn launch_action_title_defaults_to_bottom() {
        assert_eq!(launch_title_align("middle"), Align::Bottom);
        assert_eq!(launch_title_align(""), Align::Bottom);
        assert_eq!(launch_title_align("bottom"), Align::Bottom);
        assert_eq!(launch_title_align("Bottom"), Align::Bottom);
        assert_eq!(launch_title_align("top"), Align::Top);
        assert_eq!(launch_title_align("Top"), Align::Top);
    }

    #[test]
    fn launch_action_detection_covers_launch_uuids() {
        let mut inst = instance_with(ActionState::default());
        for uuid in [
            "com.elgato.streamdeck.system.openapp",
            "com.elgato.streamdeck.system.open",
            "com.elgato.streamdeck.system.website",
        ] {
            inst.action.uuid = uuid.to_owned();
            assert!(is_launch_action(&inst), "{uuid} 应算启动类动作");
        }
        inst.action.uuid = "com.elgato.streamdeck.system.hotkey".to_owned();
        assert!(!is_launch_action(&inst));
    }

    /// openapp 状态里存的是旧默认值 `middle` 时，标题像素要和显式 `bottom`
    /// 完全一致（即渲染层确实按底部画），而不是居中。
    #[test]
    fn page_indicator_renders_without_settings() {
        let mut inst = instance_with(ActionState {
            background_colour: "#000000".to_owned(),
            ..Default::default()
        });
        inst.action.uuid = "com.elgato.streamdeck.page.indicator".to_owned();
        inst.states[0].text.clear();
        let canvas = render_canvas(&inst).expect("page indicator always renders");
        assert_eq!(canvas.dimensions(), (144, 144));
    }

    #[test]
    fn open_app_with_legacy_middle_alignment_renders_like_bottom() {
        let base = ActionState {
            show: true,
            text: "OpenCode".to_owned(),
            colour: "#ffffff".to_owned(),
            background_colour: "#1e88e5".to_owned(),
            size: crate::shared::FontSize(12),
            alignment: "middle".to_owned(),
            ..Default::default()
        };
        let mut legacy = instance_with(base.clone());
        legacy.action.uuid = "com.elgato.streamdeck.system.openapp".to_owned();

        let mut bottom_state = base.clone();
        bottom_state.alignment = "bottom".to_owned();
        let mut bottom = instance_with(bottom_state);
        bottom.action.uuid = "com.elgato.streamdeck.system.openapp".to_owned();

        assert_eq!(
            render_canvas(&legacy),
            render_canvas(&bottom),
            "openapp 的 middle 应回退成底部标题"
        );

        // 对照：非启动类动作仍然尊重 middle。
        let mut plain = instance_with(base);
        plain.action.uuid = "test.action".to_owned();
        assert_ne!(render_canvas(&plain), render_canvas(&bottom));
    }
}
