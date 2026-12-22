//! LeanDeck core: 设备控制、插件托管、profile 存储、事件路由。
//!
//! ## 为什么要独立成 crate
//!
//! 原来的 OpenDeck 把业务逻辑和 Tauri（GUI 框架）写在同一棵树里，
//! 结果「换 UI」等于「重写整个后端」。
//!
//! 这里把**所有与 GUI 无关的东西**抽出来：
//!
//! - 设备层：[`device`]（HID、图像上传、按键事件）
//! - 插件托管：[`plugin`]（WebSocket 服务端、进程生命周期、静态资源）
//! - 持久化：[`store`]（profile / settings / 应用关联）
//! - 事件路由：[`events`]（inbound / outbound）
//!
//! 与 UI 的唯一接触面是 [`UiSink`]：后端只负责「发事件」和「要路径」，
//! 不关心对面是 Tauri、egui 还是命令行。
//!
//! ## 性能约束
//!
//! - **不引入 webview**：本 crate 不依赖 tauri，也不依赖任何浏览器引擎。
//! - **图像只过一遍**：插件推来的 base64 直接解码后写设备，不额外缓存。
//! - **空闲不烧 CPU**：所有轮询都有节流，无设备时直接返回。

pub mod application_watcher;
pub mod app_icon;
pub mod app_running;
pub mod app_window;
pub mod builtin_actions;
pub mod builtin_schema;
pub mod built_info;
pub mod clock;
pub mod device;
pub mod device_sleep;
pub mod encoder_layouts;
pub mod events;
pub mod folder_nav;
pub mod glyphs;
pub mod hotkey;
pub mod image_source;
pub mod key_render;
pub mod migrate;
pub mod multi_action;
pub mod page_nav;
pub mod render;
pub mod renderer;
pub mod plugin;
pub mod profile_archive;
pub mod power_events;
pub mod shared;
pub mod store;
pub mod ui_sink;
pub mod weather;
pub mod zip_extract;

pub use shared::*;
pub use ui_sink::{set_ui, ui, UiSink};

/// 让 `crate::APP_HANDLE` 这个旧名字继续可用（后端代码大量引用）。
///
/// 指向的是 [`UiSink`] 而不是 Tauri 的 &dyn crate::UiSink。
pub fn app_handle() -> &'static dyn UiSink {
    ui()
}
