//! 系统托盘图标。
//!
//! 没有用现成的托盘 crate：`windows-sys` 已经是依赖，而托盘只需要
//! `Shell_NotifyIconW` + 一个自定义窗口消息，加一个新 crate 不划算。
//!
//! ## 窗口过程替换
//!
//! 托盘点击是通过窗口消息送到窗口过程（WndProc）的，而 eframe/winit 有
//! 自己的过程函数。所以这里用 `SetWindowLongPtrW(GWLP_WNDPROC)` 把自己的
//! 过程挂上去，**未处理的消息全部转发给原过程**——不转发的话窗口会失去
//! 拖动、缩放、最小化等所有默认行为。
//!
//! ## 为什么要主动「踢一帧」
//!
//! 窗口收进托盘后是 `SW_HIDE` 状态，而 **Windows 不会给隐藏窗口发
//! `WM_PAINT`**（实测：隐藏窗口上 `RedrawWindow(RDW_INTERNALPAINT)` 一帧
//! 都不产生，`PostMessageW(WM_PAINT)` 才会）。eframe 只在 `WM_PAINT` 里跑
//! `update`，所以隐藏之后 `ctx.request_repaint()` 也唤不醒 UI 线程。
//!
//! 后果是：托盘菜单点了「退出」只写了个标志，而没有任何一帧去读它，进程
//! 就永远挂在那里。因此托盘消息处理完之后必须 `PostMessageW(WM_PAINT)`
//! 主动制造一帧，让 `update` 有机会取走命令。
//!
//! ## 退出
//!
//! 托盘的「退出」不直接 `process::exit`：那会跳过 `deactivate_plugins`，
//! 留下抢占 UUID 的插件子进程。这里只置一个标志，由主循环去正常关窗。

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

/// 待处理的托盘命令。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    Show,
    Quit,
}

/// 用户点了托盘的「退出」。
static QUIT_REQUESTED: AtomicBool = AtomicBool::new(false);
/// 待处理的命令，0 = 无，1 = 显示，2 = 退出。
static PENDING: AtomicIsize = AtomicIsize::new(0);

/// 取走待处理的命令。
pub fn poll() -> Option<TrayCommand> {
    match PENDING.swap(0, Ordering::Relaxed) {
        1 => Some(TrayCommand::Show),
        2 => Some(TrayCommand::Quit),
        _ => None,
    }
}

/// 主循环查询：用户是否要求退出。
pub fn take_quit_request() -> bool {
    QUIT_REQUESTED.swap(false, Ordering::Relaxed)
}

/// 请求退出（供托盘菜单和其他入口调用）。
pub fn request_quit() {
    QUIT_REQUESTED.store(true, Ordering::Relaxed);
}

#[cfg(windows)]
mod imp {
    use super::{PENDING, QUIT_REQUESTED};
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CallWindowProcW, CreatePopupMenu, DestroyMenu, GWLP_WNDPROC, GetCursorPos,
        HICON, HMENU, IDI_APPLICATION, LoadIconW, MF_SEPARATOR, MF_STRING, PostMessageW,
        SetForegroundWindow, SetWindowLongPtrW, TrackPopupMenu, TPM_RETURNCMD, TPM_RIGHTBUTTON,
        WM_APP, WM_LBUTTONUP, WM_PAINT, WM_RBUTTONUP, WNDPROC,
    };

    /// 托盘回调消息号。`WM_APP + 1` 是文档建议的起点。
    const WM_TRAY: u32 = WM_APP + 1;
    const MENU_SHOW: usize = 1;
    const MENU_QUIT: usize = 2;

    static INSTALLED: AtomicBool = AtomicBool::new(false);

    /// 原来的窗口过程。
    ///
    /// 用 `AtomicIsize` 而不是 `static mut`：Rust 2024 把对 `static mut` 的
    /// 引用当成硬错误，而这里既要在替换时写、又要在每次转发时读。
    static ORIGINAL_WNDPROC: AtomicIsize = AtomicIsize::new(0);

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// 从 `eframe::Frame` 取 HWND。
    ///
    /// 放在这里而不是 `app.rs`：`RawWindowHandle::Win32` 只在 Windows 上存在，
    /// 写进跨平台文件就得再套一层 `cfg`。调用方只关心「有没有句柄」。
    pub fn hwnd_from(frame: &eframe::Frame) -> Option<isize> {
        use raw_window_handle::HasWindowHandle as _;

        let handle = frame.window_handle().ok()?;
        match handle.as_raw() {
            raw_window_handle::RawWindowHandle::Win32(win32) => Some(win32.hwnd.get()),
            _ => None,
        }
    }

    /// 让 UI 线程跑一帧。
    ///
    /// 隐藏窗口收不到 `WM_PAINT`，而 eframe 只在 `WM_PAINT` 里跑 `update`。
    /// 不主动投递这条消息，托盘命令就永远没人取走（详见模块注释）。
    fn wake(hwnd: HWND) {
        unsafe { PostMessageW(hwnd, WM_PAINT, 0, 0) };
    }

    /// 供 `update` 调用：再踢一帧。
    ///
    /// 「退出」要两帧：这一帧发 `ViewportCommand::Close`，下一帧
    /// `close_requested()` 才会变真。窗口此时是隐藏的，没有自发帧，
    /// 不补一帧进程就永远停在「等下一帧」上。
    pub fn kick_frame(hwnd: isize) {
        if hwnd != 0 {
            wake(hwnd as HWND);
        }
    }

    /// 我们的窗口过程：只处理托盘消息，其余全部转发。
    unsafe extern "system" fn wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_TRAY {
            match lparam as u32 {
                WM_LBUTTONUP => {
                    // 左键单击：直接恢复窗口，比弹菜单快。
                    PENDING.store(1, Ordering::Relaxed);
                    wake(hwnd);
                }
                WM_RBUTTONUP => {
                    unsafe { show_menu(hwnd) };
                }
                _ => {}
            }
            return 0;
        }

        let original = ORIGINAL_WNDPROC.load(Ordering::Relaxed);
        if original == 0 {
            // 原过程指针为 0 说明 `SetWindowLongPtrW` 失败。托盘图标此时
            // 已被撤掉，`install` 会返回失败，正常流程不会走到这里。
            // 仍然交给 DefWindowProc 兜底，绝不吞消息。
            return unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::DefWindowProcW(
                    hwnd, msg, wparam, lparam,
                )
            };
        }
        // SAFETY: `original` 是 `SetWindowLongPtrW` 返回的原过程地址，
        // 窗口存活期间一直有效，这正是这条消息本该去的地方。
        let original: WNDPROC = unsafe { std::mem::transmute(original) };
        unsafe { CallWindowProcW(original, hwnd, msg, wparam, lparam) }
    }

    /// 弹出右键菜单，选中项写进 `PENDING`。
    unsafe fn show_menu(hwnd: HWND) {
        let menu: HMENU = unsafe { CreatePopupMenu() };
        if menu.is_null() {
            return;
        }
        let show = wide("打开 LeanDeck");
        let quit = wide("退出");
        unsafe {
            AppendMenuW(menu, MF_STRING, MENU_SHOW, show.as_ptr());
            AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
            AppendMenuW(menu, MF_STRING, MENU_QUIT, quit.as_ptr());
        }

        let mut point = POINT { x: 0, y: 0 };
        unsafe { GetCursorPos(&mut point) };

        // 必须先 SetForegroundWindow，否则点菜单外面菜单不会消失
        // （这是 Shell_NotifyIcon 的经典坑，微软文档里有说明）。
        unsafe { SetForegroundWindow(hwnd) };
        unsafe {
            let cmd = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                point.x,
                point.y,
                0,
                hwnd,
                std::ptr::null(),
            );
            DestroyMenu(menu);

            // windows-sys 把返回值声明成 `BOOL`，但带 `TPM_RETURNCMD` 时
            // 真实返回值是菜单项 id，所以这里按整数比较，不能当布尔用。
            match cmd as usize {
                MENU_SHOW => PENDING.store(1, Ordering::Relaxed),
                MENU_QUIT => {
                    PENDING.store(2, Ordering::Relaxed);
                    QUIT_REQUESTED.store(true, Ordering::Relaxed);
                }
                _ => {}
            }
            // 菜单是在隐藏窗口上弹的，不会自发产生帧，必须主动踢一帧
            // 让 `update` 去取命令。
            wake(hwnd);
        }
    }

    fn notify_data(hwnd: HWND) -> NOTIFYICONDATAW {
        // 必须整体清零：`cbSize` 之外的字段若带垃圾，部分 Windows 版本会
        // 让 `NIM_ADD` 静默失败。
        let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = hwnd;
        data.uID = 1;
        data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        data.uCallbackMessage = WM_TRAY;
        data.hIcon = tray_icon().unwrap_or_else(|| unsafe { LoadIconW(std::ptr::null_mut(), IDI_APPLICATION) });

        let tip = wide("LeanDeck");
        let n = tip.len().min(data.szTip.len());
        data.szTip[..n].copy_from_slice(&tip[..n]);
        data
    }

    /// 从编进二进制的 ICO 里加载托盘图标。
    ///
    /// `LoadImageW` 只认文件路径，不认内存，所以先把 ICO 落到临时目录再读。
    /// 用固定文件名 + 先写后读：同一个进程只做一次，开销可忽略。
    /// 加载失败返回 `None`，调用方退回系统默认图标——托盘宁可丑也不能没有。
    fn tray_icon() -> Option<HICON> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            IMAGE_ICON, LR_DEFAULTSIZE, LR_LOADFROMFILE, LoadImageW,
        };

        static CACHED: AtomicIsize = AtomicIsize::new(0);
        let cached = CACHED.load(Ordering::Relaxed);
        if cached != 0 {
            return Some(cached as HICON);
        }

        // 图标资源编进 exe；落盘位置跟日志同目录，避免污染用户桌面。
        let path = crate::log_dir().join("leandeck-tray.ico");
        if std::fs::write(&path, include_bytes!("../assets/icon.ico")).is_err() {
            return None;
        }

        let wide_path = wide(&path.to_string_lossy());
        let icon = unsafe {
            LoadImageW(
                std::ptr::null_mut(),
                wide_path.as_ptr(),
                IMAGE_ICON,
                0,
                0,
                LR_LOADFROMFILE | LR_DEFAULTSIZE,
            )
        };
        if icon.is_null() {
            return None;
        }
        CACHED.store(icon as isize, Ordering::Relaxed);
        Some(icon as HICON)
    }

    pub fn install(hwnd: isize) -> bool {
        if INSTALLED.load(Ordering::Relaxed) {
            return true;
        }
        let hwnd = hwnd as HWND;

        let data = notify_data(hwnd);
        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &data) };
        if ok == 0 {
            return false;
        }

        // 挂上我们的过程，记住原来的。
        //
        // 先把函数项显式转成函数指针再转 `isize`：Rust 2024 起，函数项
        // 直接转整数是告警（函数项是零大小类型，直接转没有明确语义）。
        let proc: unsafe extern "system" fn(
            windows_sys::Win32::Foundation::HWND,
            u32,
            windows_sys::Win32::Foundation::WPARAM,
            windows_sys::Win32::Foundation::LPARAM,
        ) -> windows_sys::Win32::Foundation::LRESULT = wndproc;
        let previous = unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, proc as isize) };
        if previous == 0 {
            // 过程挂不上就等于图标点了没反应。此时必须撤掉图标并报失败，
            // 否则「关闭 = 收进托盘」会把窗口藏进一个点不开的图标后面。
            unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
            return false;
        }
        ORIGINAL_WNDPROC.store(previous, Ordering::Relaxed);

        INSTALLED.store(true, Ordering::Relaxed);
        true
    }

    pub fn remove(hwnd: isize) {
        if !INSTALLED.swap(false, Ordering::Relaxed) {
            return;
        }
        if hwnd == 0 {
            return;
        }
        let data = notify_data(hwnd as HWND);
        unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };

        // 把过程还回去：退出前窗口还要走一遍 winit 的正常关窗流程。
        let original = ORIGINAL_WNDPROC.swap(0, Ordering::Relaxed);
        if original != 0 {
            unsafe { SetWindowLongPtrW(hwnd as HWND, GWLP_WNDPROC, original) };
        }
    }

    /// 把窗口拉到前台。
    ///
    /// 只做「置前」，**不做 `ShowWindow`**：显示/隐藏必须走 egui 的
    /// `ViewportCommand::Visible`。直接 `ShowWindow` 会让 winit 缓存的可见性
    /// 标志与真实状态不一致，下一次「关闭 = 隐藏」会被判定成没有变化而失效。
    pub fn restore_window(hwnd: isize) {
        if hwnd != 0 {
            unsafe { SetForegroundWindow(hwnd as HWND) };
        }
    }
}

#[cfg(windows)]
pub use imp::{hwnd_from, install, kick_frame, remove, restore_window};

#[cfg(not(windows))]
pub fn hwnd_from(_frame: &eframe::Frame) -> Option<isize> {
    None
}
#[cfg(not(windows))]
pub fn install(_hwnd: isize) -> bool {
    false
}
#[cfg(not(windows))]
pub fn kick_frame(_hwnd: isize) {}
#[cfg(not(windows))]
pub fn remove(_hwnd: isize) {}
#[cfg(not(windows))]
pub fn restore_window(_hwnd: isize) {}
