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

    fn pick_file(&self, title: &str) -> Option<PathBuf> {
        pick_file_dialog(title, false, None)
    }

    fn pick_file_filtered(&self, title: &str, filter: &str) -> Option<PathBuf> {
        pick_file_dialog(title, false, Some(filter))
    }

    fn pick_save_file(&self, title: &str, suggested_name: &str, filter: &str) -> Option<PathBuf> {
        pick_save_dialog(title, suggested_name, filter)
    }

    fn pick_directory(&self, title: &str) -> Option<PathBuf> {
        pick_file_dialog(title, true, None)
    }

    fn wants_events(&self) -> bool {
        self.visible.load(Ordering::Relaxed)
    }
}

#[cfg(windows)]
/// 打开系统文件选择框。`directory = true` 时选目录。
///
/// 用 `GetOpenFileNameW` 而不是第三方对话框 crate：只在设置页「备份/恢复配置」
/// 用一次，系统对话框最符合 Windows 用户习惯，也不增加依赖。
fn pick_file_dialog(title: &str, directory: bool, filter_text: Option<&str>) -> Option<PathBuf> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };
    use windows_sys::Win32::UI::Shell::{
        BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW, SHBrowseForFolderW,
        SHGetPathFromIDListW,
    };

    fn wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    if directory {
        let mut title_w = wide(title);
        let mut display = [0u16; 260];
        let mut browse: BROWSEINFOW = unsafe { std::mem::zeroed() };
        browse.hwndOwner = std::ptr::null_mut();
        browse.pszDisplayName = display.as_mut_ptr();
        browse.lpszTitle = title_w.as_mut_ptr();
        browse.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE;

        let pidl = unsafe { SHBrowseForFolderW(&browse) };
        if pidl.is_null() {
            return None;
        }
        let mut path = [0u16; 32768];
        let ok = unsafe { SHGetPathFromIDListW(pidl, path.as_mut_ptr()) } != 0;
        unsafe { windows_sys::Win32::System::Com::CoTaskMemFree(pidl as *const _) };
        if !ok {
            return None;
        }
        let len = path.iter().position(|&c| c == 0).unwrap_or(path.len());
        return (len > 0).then(|| PathBuf::from(String::from_utf16_lossy(&path[..len])));
    }

    let mut buffer = vec![0u16; 32768];
    let mut title_w = wide(title);
    let filter = filter_text.unwrap_or("配置备份 (*.zip)\0*.zip\0所有文件 (*.*)\0*.*\0");
    let mut filter: Vec<u16> = filter.encode_utf16().chain(std::iter::once(0)).collect();

    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.lpstrFilter = filter.as_mut_ptr();
    ofn.lpstrFile = buffer.as_mut_ptr();
    ofn.nMaxFile = buffer.len() as u32;
    ofn.lpstrTitle = title_w.as_mut_ptr();
    ofn.Flags = OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST | OFN_FILEMUSTEXIST;

    let ok = unsafe { GetOpenFileNameW(&mut ofn) } != 0;
    if !ok {
        return None;
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    if len == 0 {
        return None;
    }
    Some(PathBuf::from(String::from_utf16_lossy(&buffer[..len])))
}

#[cfg(not(windows))]
fn pick_file_dialog(_title: &str, _directory: bool, _filter: Option<&str>) -> Option<PathBuf> {
    None
}

#[cfg(windows)]
/// 「另存为」对话框：用于单档 Profile 导出。
fn pick_save_dialog(title: &str, suggested_name: &str, filter_text: &str) -> Option<PathBuf> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetSaveFileNameW, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };

    fn wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    let mut buffer = vec![0u16; 32768];
    for (slot, unit) in buffer.iter_mut().zip(suggested_name.encode_utf16()) {
        *slot = unit;
    }
    let mut title_w = wide(title);
    let mut filter: Vec<u16> = filter_text.encode_utf16().chain(std::iter::once(0)).collect();
    let mut default_ext = wide("streamDeckProfile");

    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.lpstrFilter = filter.as_mut_ptr();
    ofn.lpstrFile = buffer.as_mut_ptr();
    ofn.nMaxFile = buffer.len() as u32;
    ofn.lpstrTitle = title_w.as_mut_ptr();
    ofn.lpstrDefExt = default_ext.as_mut_ptr();
    ofn.Flags = OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST | OFN_OVERWRITEPROMPT;

    if unsafe { GetSaveFileNameW(&mut ofn) } == 0 {
        return None;
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    if len == 0 {
        return None;
    }
    Some(PathBuf::from(String::from_utf16_lossy(&buffer[..len])))
}

#[cfg(not(windows))]
fn pick_save_dialog(_title: &str, _suggested_name: &str, _filter: &str) -> Option<PathBuf> {
    None
}

/// 恢复配置后重新拉起自己。
///
/// `restore_config_directory` 会替换整个配置目录再退出进程；不重新启动，
/// 用户看到的就是「恢复后程序没了」。这里用同一个 exe 重新开一个实例。
#[cfg(windows)]
pub fn relaunch() {
    if let Ok(exe) = std::env::current_exe()
        && let Err(error) = std::process::Command::new(exe).spawn()
    {
        log::warn!("重启 LeanDeck 失败: {error}");
    }
}

#[cfg(not(windows))]
pub fn relaunch() {}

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
