//! LeanDeck GUI：egui 实现的 `UiSink`。
//!
//! ## 为什么用 egui
//!
//! 目标是**最小化后台内存**。egui 是立即模式 GUI：
//!
//! - 纯 Rust，**不需要系统 webview**（没有 WebView2 / Chromium 子进程）
//! - 单进程，没有多渲染器池
//! - 窗口最小化时直接跳过绘制，CPU 归零
//! - 不缓存上一帧的控件树，**不存在「渲染器缓存无限增长」**
//!
//! ## 线程模型
//!
//! ```text
//! ┌──────────────┐  emit(event)   ┌──────────────┐
//! │ core（tokio）│ ──────────────▶│ 有界 mpsc     │
//! └──────────────┘                └──────┬───────┘
//!                            request_repaint│
//!                                 ┌──────▼───────┐
//!                                 │ egui UI 线程  │
//!                                 └──────────────┘
//! ```
//!
//! **空闲时完全不重绘**：只有 core 发事件时才 `request_repaint`，
//! 所以窗口静止时 CPU 占用是 0，而不是像 webview 那样持续跑动画。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};

use leandeck_core::ui_sink::UiSink;

/// 一条 UI 事件。
#[derive(Debug, Clone)]
pub struct UiEvent {
    pub name: String,
    #[allow(dead_code)]
    pub payload: serde_json::Value,
}

/// 有界队列容量。UI 跟不上时丢事件，绝不无限堆积
/// （无限堆积正是 Elgato 渲染器涨到 GB 级的原因）。
const QUEUE_CAPACITY: usize = 512;

/// egui 版的 UiSink。
///
/// 内部只持有 `SyncSender` 和一个可选的 egui Context，可以安全地在
/// tokio 任务里使用。
pub struct EguiSink {
    tx: SyncSender<UiEvent>,
    config: PathBuf,
    logs: PathBuf,
    /// 用户是否打开了窗口。关掉/最小化后 `wants_events()` 返回 false，
    /// core 会跳过高频事件，省 CPU。
    visible: Arc<AtomicBool>,
    /// 创建窗口后才能拿到 egui Context，用于从后台线程唤醒 UI。
    ctx: Arc<Mutex<Option<egui::Context>>>,
}

impl EguiSink {
    pub fn new(
        config: PathBuf,
        logs: PathBuf,
    ) -> (Self, Receiver<UiEvent>, Arc<AtomicBool>, Arc<Mutex<Option<egui::Context>>>) {
        let (tx, rx) = sync_channel(QUEUE_CAPACITY);
        let visible = Arc::new(AtomicBool::new(true));
        let ctx = Arc::new(Mutex::new(None));
        (
            Self {
                tx,
                config,
                logs,
                visible: Arc::clone(&visible),
                ctx: Arc::clone(&ctx),
            },
            rx,
            visible,
            ctx,
        )
    }
}

impl UiSink for EguiSink {
    fn emit(&self, event: &str, payload: serde_json::Value) {
        let ev = UiEvent {
            name: event.to_owned(),
            payload,
        };
        match self.tx.try_send(ev) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                // UI 跟不上就丢。后台不该被 UI 拖慢。
            }
            Err(TrySendError::Disconnected(_)) => {}
        }

        // 唤醒 UI 线程。这样空闲时无需轮询重绘，CPU 为 0。
        if let Ok(guard) = self.ctx.lock() {
            if let Some(ctx) = guard.as_ref() {
                ctx.request_repaint();
            }
        }
    }

    fn config_dir(&self) -> PathBuf {
        self.config.clone()
    }

    fn log_dir(&self) -> PathBuf {
        self.logs.clone()
    }

    fn show_message(&self, title: &str, message: &str) {
        log::info!("[{title}] {message}");
        #[cfg(windows)]
        native_message_box(title, message);
        #[cfg(not(windows))]
        let _ = (title, message);
    }

    fn open_url(&self, url: &str) {
        let _ = open::that_detached(url);
    }

    fn wants_events(&self) -> bool {
        self.visible.load(Ordering::Relaxed)
    }
}

#[cfg(windows)]
fn native_message_box(title: &str, message: &str) {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    let wide = |s: &str| -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    };

    let (t, m) = (wide(title), wide(message));
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW(
            std::ptr::null_mut(),
            m.as_ptr(),
            t.as_ptr(),
            windows_sys::Win32::UI::WindowsAndMessaging::MB_OK
                | windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONINFORMATION,
        );
    }
}
