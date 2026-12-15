//! 天气：从 Open-Meteo 拉当前天气，并画成键面背景。
//!
//! ## 为什么自己实现
//!
//! 官方天气插件（`com.teamblackshade.weather`）是独立进程 + 独立渲染，
//! 没法把「天气图 + 时钟」合成到同一张键面上。这里把取数和绘图收进 core，
//! 时钟键就能自己决定背景画什么。
//!
//! ## 内存取舍
//!
//! 天气图标是**代码画的矢量图形**，不加载图片、不放 GIF 帧序列：
//!
//! - 一张 144×144 的 RGBA 图 ≈ 83 KB
//! - 缓存 1 份天气数据（几百字节）+ 1 份渲染结果
//!
//! 换 GIF 动画要缓存几十帧，直接多占几 MB，收益只是「云会动」。
//! 这里选择静态图 + 每 10 分钟更新，够用且几乎不占内存。

use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use image::{Rgba, RgbaImage};

/// 天气刷新间隔。Open-Meteo 免费额度够用，10 分钟一次既及时又省流量。
const REFRESH: Duration = Duration::from_secs(600);

/// WMO 天气代码归类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Condition {
    Clear,
    PartlyCloudy,
    Cloudy,
    Fog,
    Drizzle,
    Rain,
    /// 雨夹雪：冻雨 / 冻毛毛雨。
    Sleet,
    Snow,
    Thunder,
}

impl Condition {
    pub fn from_code(code: u8) -> Self {
        match code {
            0 => Self::Clear,
            1 | 2 => Self::PartlyCloudy,
            3 => Self::Cloudy,
            45 | 48 => Self::Fog,
            // WMO 56/57 是冻毛毛雨、66/67 是冻雨——体感就是雨夹雪。
            // 必须排在 Drizzle / Rain 之前，否则会被 51..=57 先吃掉。
            56 | 57 | 66 | 67 => Self::Sleet,
            51..=55 => Self::Drizzle,
            61..=65 | 80..=82 => Self::Rain,
            71..=77 | 85 | 86 => Self::Snow,
            95..=99 => Self::Thunder,
            _ => Self::Cloudy,
        }
    }
}

/// 一份天气快照。
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub temp: f32,
    pub code: u8,
    pub is_day: bool,
}

impl Snapshot {
    pub fn condition(&self) -> Condition {
        Condition::from_code(self.code)
    }
}

struct Cache {
    place: String,
    value: Option<Snapshot>,
    fetched: Option<Instant>,
    /// 是否已有后台线程在拉取。
    ///
    /// 没有这个标记，每个 GUI 帧都会因为「缓存还没填上」而再起一个线程，
    /// 一秒钟能起六十个 HTTP 请求。
    fetching: bool,
}

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(|| {
    Mutex::new(Cache {
        place: String::new(),
        value: None,
        fetched: None,
        fetching: false,
    })
});

/// 取当前天气。返回缓存值；过期才真的发请求。
///
/// `place` 变化时立即重新拉取。
///
/// ## 为什么可能返回 `None`
///
/// 首次调用、或者缓存过期时，这里**不会**同步等 HTTP——那会让调用方
/// 卡住好几秒。GUI 是每帧调用的，一次卡顿就是整个界面冻结。
///
/// 所以：有缓存就返回缓存（哪怕已过期，先顶着用）；没有缓存就立刻返回
/// `None`，同时在后台起一个线程去拉，拉到了下一次调用就有了。
///
/// 硬件那边由后台 ticker 驱动重画，所以「晚一两秒才出天气」用户看不到。
pub fn current(place: &str) -> Option<Snapshot> {
    let place = place.trim();
    if place.is_empty() {
        return None;
    }

    let (need_fetch, cached, already_fetching) = {
        let Ok(cache) = CACHE.lock() else {
            return None;
        };
        let same_place = cache.place == place;
        let stale = cache.fetched.is_none_or(|t| t.elapsed() >= REFRESH);
        (same_place && stale || !same_place, cache.value.clone(), cache.fetching)
    };

    if !need_fetch {
        return cached;
    }

    // 已经有线程在拉了，别重复发。
    if already_fetching {
        return cached;
    }

    if let Ok(mut cache) = CACHE.lock() {
        cache.fetching = true;
    }

    let place_owned = place.to_owned();
    std::thread::spawn(move || {
        let fetched = fetch(&place_owned);

        if let Ok(mut cache) = CACHE.lock() {
            cache.place = place_owned;
            cache.fetched = Some(Instant::now());
            cache.fetching = false;
            if fetched.is_some() {
                cache.value = fetched;
            }
        }
    });

    // 拉取失败时退回旧值，总比什么都没有强。
    cached
}

/// 向 Open-Meteo 查一次天气。
///
/// 两步：地名 → 经纬度（geocoding），经纬度 → 天气（forecast）。
fn fetch(place: &str) -> Option<Snapshot> {
    let query = url_encode(place);
    let geo = format!("/v1/search?name={query}&count=1&language=zh&format=json");
    let body = http_get("geocoding-api.open-meteo.com", &geo)?;
    log::debug!("weather: geocoding 返回 {} 字节", body.len());

    let json: serde_json::Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(error) => {
            log::debug!("weather: geocoding JSON 解析失败: {error}；前 200 字: {}", &body[..body.len().min(200)]);
            return None;
        }
    };

    let Some(first) = json.get("results").and_then(|r| r.get(0)) else {
        log::debug!("weather: 地名 {place} 没有匹配结果");
        return None;
    };
    let lat = first.get("latitude")?.as_f64()?;
    let lon = first.get("longitude")?.as_f64()?;

    let forecast = format!(
        "/v1/forecast?latitude={lat}&longitude={lon}&current=temperature_2m,weather_code,is_day"
    );
    let body = http_get("api.open-meteo.com", &forecast)?;
    log::debug!("weather: forecast 返回 {} 字节", body.len());

    let json: serde_json::Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(error) => {
            log::debug!("weather: forecast JSON 解析失败: {error}");
            return None;
        }
    };
    let current = json.get("current")?;

    Some(Snapshot {
        temp: current.get("temperature_2m")?.as_f64()? as f32,
        code: current.get("weather_code")?.as_u64()? as u8,
        is_day: current.get("is_day").and_then(|v| v.as_u64()).unwrap_or(1) == 1,
    })
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for byte in s.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(*byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// 从注册表读系统代理（IE/系统设置里那个）。
///
/// 返回 `host:port` 形式；没开代理返回 `None`。
#[cfg(windows)]
fn system_proxy() -> Option<String> {
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegOpenKeyExW, RegQueryValueExW, REG_SZ,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    let subkey = wide(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings");

    unsafe {
        let mut key = std::mem::zeroed();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut key) != 0 {
            return None;
        }

        // 先看 ProxyEnable
        let enable_name = wide("ProxyEnable");
        let mut enable: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        let mut kind: u32 = 0;
        let ok = RegQueryValueExW(
            key,
            enable_name.as_ptr(),
            std::ptr::null(),
            &mut kind,
            &mut enable as *mut u32 as *mut u8,
            &mut size,
        ) == 0;

        if !ok || enable == 0 {
            RegCloseKey(key);
            return None;
        }

        // 再读 ProxyServer
        let server_name = wide("ProxyServer");
        let mut buffer = [0u16; 512];
        let mut size = (buffer.len() * 2) as u32;
        let mut kind: u32 = 0;
        let ok = RegQueryValueExW(
            key,
            server_name.as_ptr(),
            std::ptr::null(),
            &mut kind,
            buffer.as_mut_ptr() as *mut u8,
            &mut size,
        ) == 0;

        RegCloseKey(key);

        if !ok || kind != REG_SZ {
            return None;
        }

        let len = (size as usize / 2).saturating_sub(1);
        let value = String::from_utf16_lossy(&buffer[..len.min(buffer.len())]);
        let value = value.trim().to_owned();

        if value.is_empty() {
            return None;
        }

        // 有的系统写 "http=host:port;https=host:port"，取 https 那段。
        if let Some(rest) = value.split(';').find(|p| p.trim_start().starts_with("https=")) {
            return Some(rest.trim_start().trim_start_matches("https=").to_owned());
        }
        if let Some(rest) = value.split(';').find(|p| p.trim_start().starts_with("http=")) {
            return Some(rest.trim_start().trim_start_matches("http=").to_owned());
        }

        Some(value)
    }
}

#[cfg(not(windows))]
fn system_proxy() -> Option<String> {
    None
}

/// HTTPS GET（走系统代理，和 media-keys / weather 插件一致）。
#[cfg(windows)]
fn http_get(host: &str, path: &str) -> Option<String> {
    use windows_sys::Win32::Networking::WinHttp::*;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    let agent = wide("LeanDeck");
    let host_w = wide(host);
    let path_w = wide(path);
    let get_w = wide("GET");
    let null: *const u16 = std::ptr::null();

    // 系统代理：`AUTOMATIC_PROXY` 在不少机器上读不到 IE 设置（实测
    // Win10/11 + Clash 这类场景会静默失败），所以显式从注册表取。
    let proxy = system_proxy();
    let proxy_w = proxy.as_deref().map(wide);

    unsafe {
        let (access_type, proxy_ptr) = match proxy_w.as_ref() {
            Some(p) => (WINHTTP_ACCESS_TYPE_NAMED_PROXY, p.as_ptr()),
            None => (WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null),
        };

        let session = WinHttpOpen(agent.as_ptr(), access_type, proxy_ptr, null, 0);
        if session.is_null() {
            return None;
        }

        let connect = WinHttpConnect(session, host_w.as_ptr(), 443, 0);
        if connect.is_null() {
            WinHttpCloseHandle(session);
            return None;
        }

        let request = WinHttpOpenRequest(
            connect,
            get_w.as_ptr(),
            path_w.as_ptr(),
            null,
            null,
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        if request.is_null() {
            WinHttpCloseHandle(connect);
            WinHttpCloseHandle(session);
            return None;
        }

        let mut ok = WinHttpSendRequest(request, null, 0, std::ptr::null(), 0, 0, 0) != 0
            && WinHttpReceiveResponse(request, std::ptr::null_mut()) != 0;

        let mut body = Vec::new();
        if ok {
            loop {
                let mut available: u32 = 0;
                if WinHttpQueryDataAvailable(request, &mut available) == 0 || available == 0 {
                    break;
                }
                let mut chunk = vec![0u8; available as usize];
                let mut read: u32 = 0;
                if WinHttpReadData(request, chunk.as_mut_ptr() as *mut _, available, &mut read) == 0 {
                    ok = false;
                    break;
                }
                chunk.truncate(read as usize);
                body.extend_from_slice(&chunk);
            }
        }

        WinHttpCloseHandle(request);
        WinHttpCloseHandle(connect);
        WinHttpCloseHandle(session);

        if !ok || body.is_empty() {
            log::debug!("weather: {host}{path} 返回空 body（ok={ok}）");
            return None;
        }
        match String::from_utf8(body) {
            Ok(text) => Some(text),
            Err(error) => {
                log::debug!("weather: body 不是 UTF-8: {error}");
                None
            }
        }
    }
}

#[cfg(not(windows))]
fn http_get(_host: &str, _path: &str) -> Option<String> {
    None
}

// ─────────────────────── 绘图 ───────────────────────

/// 把天气画成键面**背景**。
///
/// 设计原则：天气是氛围，不是内容。
///
/// - 天空渐变保持低饱和，别和白色文字抢注意力
/// - 天气图标画在**上半部分**，并整体压暗到 ~45% 不透明度
/// - 下半部分额外压暗，给时间/日期留一块干净的底
///
/// 时间由 [`crate::key_render`] 叠在最上层，永远是视觉焦点。
pub fn draw_background(canvas: &mut RgbaImage, snapshot: &Snapshot) {
    let condition = snapshot.condition();
    let (top, bottom) = sky_colours(condition, snapshot.is_day);

    // 竖向渐变天空
    let height = canvas.height().max(1);
    for y in 0..height {
        let t = y as f32 / height as f32;
        let colour = lerp_colour(top, bottom, t);
        for x in 0..canvas.width() {
            canvas.put_pixel(x, y, colour);
        }
    }

    // 天气图标：画到独立画布上，再按低透明度合成。
    //
    // 直接画在背景上会太实、太抢眼。独立画布 + alpha 合成能精确控制
    // 「有天气感但不干扰文字」。
    let mut icon = RgbaImage::new(canvas.width(), canvas.height());
    let size = canvas.width() as f32;
    let cx = (size * 0.5) as i32;
    let cy = (size * 0.27) as i32;
    draw_condition(&mut icon, condition, cx, cy, size * 0.40, snapshot.is_day);

    // 合成：图标 45% 不透明度
    for (x, y, src) in icon.enumerate_pixels() {
        if src[3] == 0 {
            continue;
        }
        blend(canvas, x as i32, y as i32, *src, 0.45);
    }

    // 下半部分压暗，形成「暗底 + 亮字」的对比。
    draw_lower_scrim(canvas, 0.42, 0.55);
}

/// 从画布某个高度开始向下渐深地压暗。
fn draw_lower_scrim(canvas: &mut RgbaImage, from: f32, max_alpha: f32) {
    let height = canvas.height() as f32;
    let start = (height * from) as u32;

    for y in start..canvas.height() {
        let t = (y - start) as f32 / (canvas.height() - start).max(1) as f32;
        let alpha = (t * max_alpha).clamp(0.0, max_alpha);

        for x in 0..canvas.width() {
            let dst = canvas.get_pixel_mut(x, y);
            for i in 0..3 {
                dst[i] = (dst[i] as f32 * (1.0 - alpha)).round() as u8;
            }
            dst[3] = 255;
        }
    }
}

/// 天空配色。
///
/// 刻意压低饱和度：背景要「有天气感」，但不能比前景的时间更亮。
fn sky_colours(condition: Condition, is_day: bool) -> (Rgba<u8>, Rgba<u8>) {
    if !is_day {
        // 夜间：深蓝到墨蓝，几乎接近黑，时间白字最跳
        return (Rgba([16, 22, 40, 255]), Rgba([28, 34, 56, 255]));
    }
    match condition {
        Condition::Clear => (Rgba([44, 96, 152, 255]), Rgba([86, 134, 182, 255])),
        Condition::PartlyCloudy => (Rgba([56, 92, 132, 255]), Rgba([100, 132, 166, 255])),
        Condition::Cloudy => (Rgba([74, 82, 96, 255]), Rgba([108, 116, 130, 255])),
        Condition::Fog => (Rgba([84, 88, 94, 255]), Rgba([122, 126, 132, 255])),
        Condition::Drizzle | Condition::Rain => (Rgba([48, 64, 82, 255]), Rgba([80, 98, 118, 255])),
        Condition::Sleet => (Rgba([62, 74, 88, 255]), Rgba([96, 110, 126, 255])),
        Condition::Snow => (Rgba([86, 98, 114, 255]), Rgba([132, 146, 164, 255])),
        Condition::Thunder => (Rgba([32, 34, 52, 255]), Rgba([62, 66, 88, 255])),
    }
}

fn lerp_colour(a: Rgba<u8>, b: Rgba<u8>, t: f32) -> Rgba<u8> {
    let t = t.clamp(0.0, 1.0);
    Rgba([
        (a[0] as f32 + (b[0] as f32 - a[0] as f32) * t).round() as u8,
        (a[1] as f32 + (b[1] as f32 - a[1] as f32) * t).round() as u8,
        (a[2] as f32 + (b[2] as f32 - a[2] as f32) * t).round() as u8,
        255,
    ])
}

fn draw_condition(canvas: &mut RgbaImage, cond: Condition, cx: i32, cy: i32, size: f32, is_day: bool) {
    let sun = if is_day {
        Rgba([255, 214, 92, 255])
    } else {
        Rgba([228, 232, 248, 255])
    };
    let cloud = Rgba([246, 249, 255, 255]);
    let dark_cloud = Rgba([176, 186, 202, 255]);
    let rain = Rgba([150, 205, 255, 255]);
    let snow = Rgba([248, 252, 255, 255]);

    match cond {
        Condition::Clear => draw_sun(canvas, cx, cy, size * 0.28, sun, true),
        Condition::PartlyCloudy => {
            draw_sun(canvas, cx - size as i32 / 5, cy - size as i32 / 5, size * 0.20, sun, true);
            draw_cloud(canvas, cx + size as i32 / 8, cy + size as i32 / 10, size * 0.32, cloud);
        }
        Condition::Cloudy => draw_cloud(canvas, cx, cy, size * 0.38, cloud),
        Condition::Fog => {
            draw_cloud(canvas, cx, cy - size as i32 / 8, size * 0.32, dark_cloud);
            for i in 0..3 {
                let y = cy + size as i32 / 5 + i * (size as i32 / 9);
                let w = (size * 0.55) as i32;
                fill_rect(canvas, cx - w / 2, y, w, 3, Rgba([214, 220, 232, 220]));
            }
        }
        Condition::Drizzle | Condition::Rain => {
            draw_cloud(canvas, cx, cy - size as i32 / 6, size * 0.34, dark_cloud);
            let n = if cond == Condition::Rain { 4 } else { 2 };
            for i in 0..n {
                let x = cx - (size as i32 / 3) + i * (size as i32 / 4);
                let y = cy + size as i32 / 5;
                draw_segment(canvas, x, y, x - 4, y + 10, rain);
            }
        }
        Condition::Snow => {
            draw_cloud(canvas, cx, cy - size as i32 / 6, size * 0.34, dark_cloud);
            for i in 0..3 {
                let x = cx - (size as i32 / 3) + i * (size as i32 / 3);
                let y = cy + size as i32 / 4;
                draw_disc(canvas, x, y, 3.0, snow);
            }
        }
        Condition::Sleet => {
            // 雨夹雪：左边雨丝、右边雪点
            draw_cloud(canvas, cx, cy - size as i32 / 6, size * 0.34, dark_cloud);
            for i in 0..2 {
                let x = cx - (size as i32 / 3) + i * (size as i32 / 5);
                let y = cy + size as i32 / 5;
                draw_segment(canvas, x, y, x - 4, y + 10, rain);
            }
            for i in 0..2 {
                let x = cx + (size as i32 / 10) + i * (size as i32 / 5);
                let y = cy + size as i32 / 4;
                draw_disc(canvas, x, y, 3.0, snow);
            }
        }
        Condition::Thunder => {
            draw_cloud(canvas, cx, cy - size as i32 / 6, size * 0.34, dark_cloud);
            let x = cx;
            let y = cy + size as i32 / 8;
            let step = (size / 8.0) as i32;
            let bolt = Rgba([255, 224, 96, 255]);
            draw_segment(canvas, x, y, x + step, y + step * 2, bolt);
            draw_segment(canvas, x + step, y + step * 2, x - step / 2, y + step * 2, bolt);
            draw_segment(canvas, x - step / 2, y + step * 2, x + step / 2, y + step * 4, bolt);
        }
    }
}

fn draw_sun(canvas: &mut RgbaImage, cx: i32, cy: i32, r: f32, colour: Rgba<u8>, rays: bool) {
    draw_disc(canvas, cx, cy, r, colour);
    if rays {
        for i in 0..8 {
            let angle = i as f32 * std::f32::consts::PI / 4.0;
            let (sin, cos) = angle.sin_cos();
            let x0 = cx as f32 + cos * r * 1.35;
            let y0 = cy as f32 + sin * r * 1.35;
            let x1 = cx as f32 + cos * r * 1.85;
            let y1 = cy as f32 + sin * r * 1.85;
            draw_segment(canvas, x0 as i32, y0 as i32, x1 as i32, y1 as i32, colour);
        }
    }
}

fn draw_cloud(canvas: &mut RgbaImage, cx: i32, cy: i32, r: f32, colour: Rgba<u8>) {
    draw_disc(canvas, cx, cy, r, colour);
    draw_disc(canvas, cx - (r * 0.85) as i32, cy + (r * 0.28) as i32, r * 0.72, colour);
    draw_disc(canvas, cx + (r * 0.85) as i32, cy + (r * 0.28) as i32, r * 0.78, colour);
    fill_rect(
        canvas,
        cx - (r * 1.5) as i32,
        cy + (r * 0.3) as i32,
        (r * 3.0) as i32,
        (r * 0.72) as i32,
        colour,
    );
}

fn draw_disc(canvas: &mut RgbaImage, cx: i32, cy: i32, r: f32, colour: Rgba<u8>) {
    let r2 = r * r;
    let x0 = (cx as f32 - r).floor() as i32;
    let x1 = (cx as f32 + r).ceil() as i32;
    let y0 = (cy as f32 - r).floor() as i32;
    let y1 = (cy as f32 + r).ceil() as i32;

    for y in y0..=y1 {
        for x in x0..=x1 {
            let dx = (x - cx) as f32;
            let dy = (y - cy) as f32;
            if dx * dx + dy * dy <= r2 {
                blend(canvas, x, y, colour, 1.0);
            }
        }
    }
}

fn draw_segment(canvas: &mut RgbaImage, x0: i32, y0: i32, x1: i32, y1: i32, colour: Rgba<u8>) {
    let steps = (x1 - x0).abs().max((y1 - y0).abs()).max(1);
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let x = x0 as f32 + (x1 - x0) as f32 * t;
        let y = y0 as f32 + (y1 - y0) as f32 * t;
        blend(canvas, x as i32, y as i32, colour, 1.0);
    }
}

fn fill_rect(canvas: &mut RgbaImage, x: i32, y: i32, w: i32, h: i32, colour: Rgba<u8>) {
    for yy in y..y + h {
        for xx in x..x + w {
            blend(canvas, xx, yy, colour, 1.0);
        }
    }
}

fn blend(canvas: &mut RgbaImage, x: i32, y: i32, colour: Rgba<u8>, alpha: f32) {
    if x < 0 || y < 0 || x as u32 >= canvas.width() || y as u32 >= canvas.height() {
        return;
    }
    let a = (alpha * colour[3] as f32 / 255.0).clamp(0.0, 1.0);
    if a <= 0.001 {
        return;
    }
    let dst = canvas.get_pixel_mut(x as u32, y as u32);
    for i in 0..3 {
        dst[i] = (colour[i] as f32 * a + dst[i] as f32 * (1.0 - a)).round() as u8;
    }
    dst[3] = 255;
}

/// 清空缓存（空闲时释放）。
pub fn unload() {
    if let Ok(mut cache) = CACHE.lock() {
        cache.value = None;
        cache.fetched = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wmo_codes_map_to_conditions() {
        assert_eq!(Condition::from_code(0), Condition::Clear);
        assert_eq!(Condition::from_code(2), Condition::PartlyCloudy);
        assert_eq!(Condition::from_code(3), Condition::Cloudy);
        assert_eq!(Condition::from_code(45), Condition::Fog);
        assert_eq!(Condition::from_code(61), Condition::Rain);
        assert_eq!(Condition::from_code(71), Condition::Snow);
        assert_eq!(Condition::from_code(95), Condition::Thunder);
        assert_eq!(Condition::from_code(200), Condition::Cloudy, "未知码不该 panic");
    }

    #[test]
    fn url_encodes_chinese() {
        assert_eq!(url_encode("上海"), "%E4%B8%8A%E6%B5%B7");
        assert_eq!(url_encode("abc-1_2"), "abc-1_2");
    }

    #[test]
    fn background_paints_whole_canvas() {
        let mut canvas = RgbaImage::new(144, 144);
        let snapshot = Snapshot {
            temp: 20.0,
            code: 0,
            is_day: true,
        };
        draw_background(&mut canvas, &snapshot);
        // 每个像素都应该被涂过（不透明）
        assert!(canvas.pixels().all(|p| p[3] == 255));
        // 天空应该是有颜色的，不是纯黑
        let avg: u32 = canvas.pixels().map(|p| p[0] as u32).sum::<u32>() / (144 * 144);
        assert!(avg > 20, "天空应该偏蓝而不是黑");
    }

    #[test]
    fn night_is_darker_than_day() {
        let mut day = RgbaImage::new(144, 144);
        let mut night = RgbaImage::new(144, 144);
        let base = Snapshot { temp: 10.0, code: 0, is_day: true };
        draw_background(&mut day, &base);
        draw_background(&mut night, &Snapshot { is_day: false, ..base });

        let brightness = |img: &RgbaImage| -> u32 {
            img.pixels().map(|p| p[0] as u32 + p[1] as u32 + p[2] as u32).sum::<u32>()
        };
        assert!(brightness(&night) < brightness(&day), "夜间应该更暗");
    }
}
