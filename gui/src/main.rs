//! LeanDeck 原生 GUI（egui）。
//!
//! 零 webview：没有 WebView2、没有 Chromium 子进程、没有渲染器池。
//! 空闲时不重绘，后台内存由有界事件队列保证不会无限增长。

mod app;
mod editor;
mod schema_form;
mod sink;

use std::path::PathBuf;
use std::sync::OnceLock;

use leandeck_core::ui_sink::set_ui;

/// 全局 tokio runtime handle。egui 是同步的，需要它来 block_on。
static RT_HANDLE: OnceLock<tokio::runtime::Handle> = OnceLock::new();

/// 取 runtime handle。未初始化时 panic（只会在启动前误用）。
pub fn rt() -> &'static tokio::runtime::Handle {
    RT_HANDLE.get().expect("tokio runtime 尚未初始化")
}

fn main() -> eframe::Result<()> {
    init_logging();

    let config = config_dir();
    let logs = log_dir();
    std::fs::create_dir_all(&config).ok();
    std::fs::create_dir_all(&logs).ok();

    let (sink, rx, visible, ctx_slot) = sink::EguiSink::new(config.clone(), logs.clone());
    if set_ui(Box::new(sink)).is_err() {
        eprintln!("UiSink 已安装过，退出");
        std::process::exit(1);
    }

    // 后台 runtime：设备轮询 + 插件 WebSocket 服务。
    // 2 个 worker 足够（core 只有低频轮询）。
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");
    let _ = RT_HANDLE.set(runtime.handle().clone());

    runtime.spawn(async {
        leandeck_core::plugin::initialise_plugins();
        // 设备热插拔轮询
        loop {
            leandeck_core::device::initialise_devices().await;
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        }
    });

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            // 窗口尺寸直接影响 GL 帧缓冲（实测 1100×720 → 400×300 省 7 MB）。
            // 默认给一个够用但不浪费的尺寸。
            .with_inner_size([960.0, 640.0])
            .with_min_inner_size([820.0, 520.0])
            .with_title("LeanDeck"),
        ..Default::default()
    };

    let result = eframe::run_native(
        "LeanDeck",
        options,
        Box::new(move |cc| {
            Ok(Box::new(app::LeanDeckApp::new(
                cc, rx, visible, ctx_slot, config, logs,
            )))
        }),
    );

    let _ = runtime.block_on(leandeck_core::plugin::deactivate_plugins());
    drop(runtime);

    result
}

fn config_dir() -> PathBuf {
    // 沿用 opendeck 目录，复用已有的 profile 与插件
    std::env::var_os("APPDATA")
        .map(|b| PathBuf::from(b).join("opendeck"))
        .unwrap_or_else(|| PathBuf::from("./opendeck"))
}

fn log_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(|b| PathBuf::from(b).join("opendeck").join("logs"))
        .unwrap_or_else(|| PathBuf::from("./opendeck/logs"))
}

fn init_logging() {
    struct SimpleLogger;

    impl log::Log for SimpleLogger {
        fn enabled(&self, meta: &log::Metadata) -> bool {
            meta.level() <= log::Level::Debug
        }
        fn log(&self, record: &log::Record) {
            if self.enabled(record.metadata()) {
                eprintln!("[{}] {}", record.level(), record.args());
            }
        }
        fn flush(&self) {}
    }

    static LOGGER: SimpleLogger = SimpleLogger;
    let _ = log::set_logger(&LOGGER);
    log::set_max_level(log::LevelFilter::Info);
}
