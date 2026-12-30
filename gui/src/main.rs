//! LeanDeck 原生 GUI（egui）。
//!
//! 零 webview：没有 WebView2、没有 Chromium 子进程、没有渲染器池。
//! 空闲时不重绘，后台内存由有界事件队列保证不会无限增长。

// 这是 GUI 程序，不是控制台程序。没有这一行 Windows 会给每个进程
// 配一个 cmd 窗口（PE Subsystem = 3），启动时一闪而过很碍眼。
#![windows_subsystem = "windows"]

mod app;
mod autostart;
mod editor;
mod hotkey;
mod icon;
mod schema_form;
mod sink;
mod tray;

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
        leandeck_core::plugin::initialise_plugins().await;
        // 时钟键需要随时间自己刷新。
        leandeck_core::renderer::spawn_clock_ticker();
        leandeck_core::device_sleep::init_device_sleep();
        // 先把第一次设备枚举与连接发出去，再初始化电源事件、应用联动等后台监控；
        // 硬件就绪不再等待这些与首帧无关的子系统。
        leandeck_core::device::initialise_devices().await;
        leandeck_core::power_events::init_power_events();
        leandeck_core::application_watcher::init_application_watcher();
        // 插件推来的标题/图片只标了 stale；定期落盘，重启后不丢。
        tokio::spawn(async {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(15)).await;
                let _ = leandeck_core::store::profiles::flush_stale_profiles().await;
            }
        });
        // 设备热插拔轮询
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            leandeck_core::device::initialise_devices().await;
        }
    });

    let options = eframe::NativeOptions {
        viewport: {
            let mut vp = egui::ViewportBuilder::default()
                // 窗口尺寸直接影响 GL 帧缓冲（实测 1100×720 → 400×300 省 7 MB）。
                // 默认给一个够用但不浪费的尺寸。
                .with_inner_size([960.0, 640.0])
                .with_min_inner_size([820.0, 520.0])
                .with_title("LeanDeck");
            // 窗口/任务栏图标。解不出来就不设，退回系统默认。
            if let Some(icon) = icon::window_icon() {
                vp = vp.with_icon(icon);
            }
            vp
        },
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

/// 文件日志。
///
/// 这个程序是 `windows_subsystem = "windows"`，没有控制台，`eprintln!` 的
/// 输出会直接丢掉。所以写到 `logs/leandeck.log`，排障时看这个文件。
///
/// 有 8 MB 上限：超过就滚动一次（`.1`），避免长期运行把盘写满。
fn init_logging() {
    use std::io::Write;
    use std::sync::Mutex;

    struct FileLogger {
        file: Mutex<Option<std::fs::File>>,
    }

    impl log::Log for FileLogger {
        fn enabled(&self, meta: &log::Metadata) -> bool {
            meta.level() <= log::Level::Info
        }

        fn log(&self, record: &log::Record) {
            if !self.enabled(record.metadata()) {
                return;
            }
            if let Ok(mut guard) = self.file.lock() {
                if let Some(file) = guard.as_mut() {
                    let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
                    let _ = writeln!(file, "[{now}] [{}] {}", record.level(), record.args());
                    let _ = file.flush();
                }
            }
        }

        fn flush(&self) {}
    }

    const MAX_LOG_BYTES: u64 = 8 * 1024 * 1024;

    let dir = log_dir();
    std::fs::create_dir_all(&dir).ok();
    let path = dir.join("leandeck.log");

    // 超过上限就滚动
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() > MAX_LOG_BYTES {
            let _ = std::fs::rename(&path, dir.join("leandeck.log.1"));
        }
    }

    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .ok();

    static LOGGER: std::sync::OnceLock<FileLogger> = std::sync::OnceLock::new();
    let logger = LOGGER.get_or_init(|| FileLogger {
        file: Mutex::new(file),
    });

    let _ = log::set_logger(logger);
    log::set_max_level(log::LevelFilter::Info);
}
