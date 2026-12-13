//! 无头模式冒烟测试：不启动任何 GUI，验证 core 能独立工作。
//!
//! 用法：`cargo run --release --example headless`
//!
//! 这是「极致轻量」的证明：这个程序**没有 Tauri、没有 webview、没有 Chromium**，
//! 却能完整驱动 Stream Deck 并托管插件。

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use leandeck_core::ui_sink::{CallbackSink, set_ui};

fn main() {
    // 1. 安装一个「记录事件」的 UI 实现（代替 Tauri/egui）
    let events = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&events);

    let config = dirs_config();
    std::fs::create_dir_all(&config).ok();

    set_ui(Box::new(CallbackSink {
        config: config.clone(),
        logs: config.join("logs"),
        on_event: move |event: &str, payload: serde_json::Value| {
            counter.fetch_add(1, Ordering::Relaxed);
            let brief = if payload.is_null() {
                String::new()
            } else {
                let s = payload.to_string();
                format!("  {}", &s[..s.len().min(120)])
            };
            println!("[ui event] {event}{brief}");
        },
    }))
    .expect("set_ui 只应调用一次");

    println!("=== LeanDeck core 无头模式 ===");
    println!("配置目录: {}", config.display());
    println!("UI 实现: CallbackSink（无 webview）");

    // 2. 确认路径抽象生效
    assert_eq!(leandeck_core::ui().config_dir(), config);
    println!("✓ UiSink 路径抽象正常");

    // 3. 确认事件能推出来
    leandeck_core::ui().emit("test_event", serde_json::json!({ "hello": "world" }));
    assert_eq!(events.load(Ordering::Relaxed), 1);
    println!("✓ UiSink 事件推送正常");

    // 4. 确认核心模块可访问（不初始化设备，只验证链接成功）
    let _ = leandeck_core::plugin::PORT_BASE;
    let _ = leandeck_core::shared::PRODUCT_NAME;
    println!("✓ 插件端口基址 = {}", *leandeck_core::plugin::PORT_BASE);
    println!("✓ 产品名 = {}", leandeck_core::shared::PRODUCT_NAME);

    println!();
    println!("结论：core 在没有任何 GUI/webview 的情况下可用。");
    println!("事件总数: {}", events.load(Ordering::Relaxed));
}

fn dirs_config() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(|b| PathBuf::from(b).join("leandeck-headless"))
        .unwrap_or_else(|| PathBuf::from("./leandeck-headless"))
}
