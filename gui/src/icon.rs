//! 应用图标：窗口标题栏和任务栏用同一张 PNG。
//!
//! 用 `include_bytes!` 把图编进二进制，而不是运行时从磁盘读：
//! 用户把 exe 拷走单跑时不该因为缺 assets 目录而变成默认图标。
//!
//! 只做一件事：把 PNG 解成 egui 要的 RGBA。托盘图标走的是另一条路
//! （Win32 `LoadImageW` 直接读 ICO），不经过这里。

/// 编进二进制的 256×256 图标。
const ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");

/// 解成 egui 的 `IconData`。解码失败时返回 `None`，窗口退回系统默认图标。
pub fn window_icon() -> Option<egui::IconData> {
    let img = image::load_from_memory(ICON_PNG).ok()?.to_rgba8();
    let (width, height) = img.dimensions();
    Some(egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    })
}
