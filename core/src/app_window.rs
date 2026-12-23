//! 应用窗口操作：切到前台、强制退出。
//!
//! Elgato 的「Open Application」按键有两条原生行为：
//!
//! - **短按**：应用没启动就启动；已经在运行且 `bring_to_front` 为真
//!   （官方默认）则把主窗口切到前台并给键盘焦点；显式设为 `false` 时
//!   保持后台。
//! - **长按**：强制退出该应用（对应 `long_press: "quit"`）

use std::time::Duration;

/// 长按判定阈值。Elgato 官方约 500ms，这里取 600ms 避免误触。
pub const LONG_PRESS: Duration = Duration::from_millis(600);

/// 取 exe 文件名（小写），用于匹配进程。
pub fn exe_name(path: &str) -> Option<String> {
    let name = path
        .trim()
        .trim_matches('"')
        .replace('/', "\\")
        .rsplit('\\')
        .next()?
        .to_lowercase();

    if name.is_empty() || !name.ends_with(".exe") {
        return None;
    }
    Some(name)
}

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;

    use windows_sys::core::BOOL;
    use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
    use windows_sys::Win32::System::Threading::{
        AttachThreadInput, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, EnumWindows, GWL_EXSTYLE, GW_OWNER, GetForegroundWindow, GetWindow,
        GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, HWND_NOTOPMOST, HWND_TOPMOST,
        IsIconic, IsWindowVisible, SMTO_ABORTIFHUNG, SMTO_BLOCK, SW_RESTORE, SW_SHOW,
        SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SendMessageTimeoutW, SetForegroundWindow,
        SetWindowPos, ShowWindow, SwitchToThisWindow, WM_GETTEXT, WS_EX_TOOLWINDOW,
    };

    /// 枚举窗口时收集到的候选。
    pub(super) struct Found {
        pub(super) pid: u32,
        pub(super) hwnd: HWND,
        pub(super) visible: bool,
        pub(super) iconic: bool,
        pub(super) area: i64,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let out = unsafe { &mut *(lparam as *mut Vec<Found>) };

        // 跳过有 owner 的弹窗/工具窗口。主窗口应是独立的顶层窗口。
        if !unsafe { GetWindow(hwnd, GW_OWNER) }.is_null() {
            return 1;
        }
        let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
        if ex_style & WS_EX_TOOLWINDOW != 0 {
            return 1;
        }

        let mut rect = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
            return 1;
        }
        let area = (i64::from(rect.right - rect.left).max(0))
            * (i64::from(rect.bottom - rect.top).max(0));

        let mut pid: u32 = 0;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid == 0 {
            return 1;
        }

        // 只看有标题的顶层窗口，避免把工具窗口当成主窗口。
        // 不能用无超时的 GetWindowTextW：它给别的线程窗口发 WM_GETTEXT，窗口无响应时会卡死。
        let mut title = [0u16; 512];
        let mut copied: usize = 0;
        let ok = unsafe {
            SendMessageTimeoutW(
                hwnd,
                WM_GETTEXT,
                title.len(),
                title.as_mut_ptr() as isize,
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                50,
                &mut copied,
            )
        };
        if ok == 0 || copied == 0 {
            return 1;
        }

        out.push(Found {
            pid,
            hwnd,
            visible: unsafe { IsWindowVisible(hwnd) } != 0,
            iconic: unsafe { IsIconic(hwnd) } != 0,
            area,
        });
        1
    }

    /// 从候选中挑最像主窗口的那个：优先面积大，其次可见。
    ///
    /// 不能简单按 EnumWindows 顺序取第一个：网易云有桌面歌词、迷你播放器、
    /// SMTC 隐藏窗口等，它们可能先出现；桌面歌词/迷你播放器是工具窗口已被
    /// 过滤，主窗口隐藏到托盘时体积仍最大，也仍能选中。
    pub(super) fn pick_main_window(windows: Vec<Found>) -> Option<Found> {
        windows.into_iter().max_by_key(|w| (w.area, w.visible, !w.iconic))
    }

    /// 列出所有符合主窗口特征的顶层窗口及其进程 id。
    fn candidate_windows() -> Vec<Found> {
        let mut found: Vec<Found> = Vec::new();
        unsafe {
            EnumWindows(Some(enum_proc), &mut found as *mut _ as LPARAM);
        }
        found
    }

    /// 取某个进程的可执行文件全路径（小写）。
    fn process_exe(pid: u32) -> Option<String> {
        let handle = unsafe { OpenProcess(0x1000, 0, pid) }; // PROCESS_QUERY_LIMITED_INFORMATION
        if handle.is_null() {
            return None;
        }

        let mut buf = [0u16; 1024];
        let mut size = buf.len() as u32;
        let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size) };
        unsafe { CloseHandle(handle) };

        if ok == 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..size as usize]).to_lowercase())
    }

    /// 找到进程可执行文件路径以 `target`（全小写）结尾的主窗口。
    pub(super) fn find_main_window(target: &str) -> Option<Found> {
        let candidates = candidate_windows();
        let mut exe_cache: HashMap<u32, Option<String>> = HashMap::new();
        let matched: Vec<Found> = candidates
            .into_iter()
            .filter(|window| {
                let exe = exe_cache
                    .entry(window.pid)
                    .or_insert_with(|| process_exe(window.pid));
                exe.as_deref().is_some_and(|path| path.ends_with(target))
            })
            .collect();
        pick_main_window(matched)
    }

    /// 把指定窗口显示出来、切到前台并把键盘焦点给它。
    ///
    /// 关键点（Windows 前台锁）：
    /// - 后台进程直接调用 `SetForegroundWindow` 经常被系统拒绝，尤其当前台是
    ///   浏览器/终端时。先把当前线程的输入队列临时挂到「当前前台线程」和
    ///   「目标窗口线程」上，再 `BringWindowToTop` / `SetForegroundWindow` /
    ///   `SetFocus`，最后按相反顺序解除挂接。
    /// - 最小化用 `SW_RESTORE`；被关到托盘（不可见）用 `SW_SHOW`。
    /// - 若仍没拿到前台，依次退回 `SwitchToThisWindow` 与 topmost 翻转。
    fn activate_window(hwnd: HWND) -> bool {
        unsafe {
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            } else if IsWindowVisible(hwnd) == 0 {
                ShowWindow(hwnd, SW_SHOW);
            }

            let foreground = GetForegroundWindow();
            let foreground_tid = if foreground.is_null() {
                0
            } else {
                GetWindowThreadProcessId(foreground, std::ptr::null_mut())
            };
            let target_tid = GetWindowThreadProcessId(hwnd, std::ptr::null_mut());
            let current_tid = GetCurrentThreadId();

            let mut attached = Vec::new();
            for tid in [foreground_tid, target_tid] {
                if tid != 0 && tid != current_tid && !attached.contains(&tid) {
                    if AttachThreadInput(current_tid, tid, 1) != 0 {
                        attached.push(tid);
                    }
                }
            }

            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
            let mut focused = GetForegroundWindow() == hwnd;
            if !focused {
                SwitchToThisWindow(hwnd, 1);
                focused = GetForegroundWindow() == hwnd;
            }
            if !focused {
                // 最后手段：短暂置顶再取消置顶，迫使窗口管理器把它带到最前。
                SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                );
                SetWindowPos(
                    hwnd,
                    HWND_NOTOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                );
                let _ = SetForegroundWindow(hwnd);
                focused = GetForegroundWindow() == hwnd;
            }
            if focused {
                let _ = SetFocus(hwnd);
            }

            for tid in attached.into_iter().rev() {
                AttachThreadInput(current_tid, tid, 0);
            }

            if !focused {
                log::warn!("切到前台失败：窗口 {hwnd:p} 未能成为前台窗口");
            }
            focused
        }
    }

    /// 把匹配 `exe` 的主窗口切到前台并给焦点。
    ///
    /// 返回是否成功激活了前台窗口（窗口不存在或系统拒绝均为 false）。
    pub fn bring_to_front(exe: &str) -> bool {
        // `process_exe` 返回全小写路径，比较时也要归一化。
        let target = exe.replace('/', "\\").to_lowercase();
        let Some(window) = find_main_window(&target) else {
            log::debug!("切到前台：没有找到 {exe} 的主窗口");
            return false;
        };
        log::debug!(
            "切到前台：{exe} hwnd={:p} area={} visible={} iconic={}",
            window.hwnd,
            window.area,
            window.visible,
            window.iconic
        );
        activate_window(window.hwnd)
    }

    /// 结束所有 exe 名匹配的进程。返回结束的数量。
    ///
    /// 注意：只杀「有可见窗口」的进程是不够的。很多应用（Orca、Electron
    /// 系、带 daemon 的软件）会有多个后台进程，杀掉主进程后其余进程
    /// 仍然存活，用户会看到「进程还在」。所以这里**按 exe 名扫全部进程**。
    pub fn quit(exe_name: &str) -> usize {
        let target = exe_name.to_lowercase();
        let mut killed = 0;

        // 第一轮：按可见主窗口定位，能拿到准确的进程。
        for window in candidate_windows().into_iter().filter(|window| window.visible) {
            let Some(path) = process_exe(window.pid) else {
                continue;
            };
            if !path.ends_with(&target) {
                continue;
            }
            if terminate(window.pid) {
                killed += 1;
            }
        }

        // 第二轮：按进程名扫，兜住没有窗口的后台/子进程。
        killed += quit_by_scan(&target);

        killed
    }

    fn terminate(pid: u32) -> bool {
        use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};

        let handle = unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) };
        if handle.is_null() {
            return false;
        }
        let ok = unsafe { TerminateProcess(handle, 0) };
        unsafe { CloseHandle(handle) };
        ok != 0
    }

    /// 兜底：用 sysinfo 扫所有进程，按 exe 名结束。
    fn quit_by_scan(exe_name: &str) -> usize {
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};

        let mut system = System::new();
        system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().without_tasks(),
        );

        let mut killed = 0;
        for process in system.processes().values() {
            let Some(name) = process.name().to_str() else {
                continue;
            };
            if name.to_lowercase() != exe_name {
                continue;
            }
            if terminate(process.pid().as_u32()) {
                killed += 1;
            }
        }
        killed
    }

    /// 调试用：列出可见窗口所属的 exe 路径。
    pub fn debug_visible_exes() -> Vec<String> {
        candidate_windows()
            .into_iter()
            .filter(|window| window.visible)
            .filter_map(|window| process_exe(window.pid))
            .collect()
    }
}

/// 把匹配路径的应用切到前台。返回是否成功。
#[cfg(windows)]
pub fn activate(path: &str) -> bool {
    let native = path.trim().trim_matches('"').replace('/', "\\");
    imp::bring_to_front(&native)
}

#[cfg(not(windows))]
pub fn activate(_path: &str) -> bool {
    false
}

/// 强制退出匹配路径的应用。返回结束的进程数。
#[cfg(windows)]
pub fn force_quit(path: &str) -> usize {
    match exe_name(path) {
        Some(name) => imp::quit(&name),
        None => 0,
    }
}

#[cfg(not(windows))]
pub fn force_quit(_path: &str) -> usize {
    0
}

/// 调试用：列出可见窗口所属的 exe 路径。
#[cfg(windows)]
pub fn debug_visible_exes() -> Vec<String> {
    imp::debug_visible_exes()
}

#[cfg(not(windows))]
pub fn debug_visible_exes() -> Vec<String> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_exe_name() {
        assert_eq!(exe_name("C:/Program Files/RustDesk/RustDesk.exe").as_deref(), Some("rustdesk.exe"));
        assert_eq!(exe_name(r"C:\Windows\notepad.exe").as_deref(), Some("notepad.exe"));
        assert_eq!(exe_name("\"C:/a/b/App.EXE\"").as_deref(), Some("app.exe"));
    }

    #[test]
    fn rejects_non_exe_paths() {
        assert!(exe_name("C:/a/b/readme.txt").is_none());
        assert!(exe_name("").is_none());
    }

    #[test]
    fn long_press_threshold_is_reasonable() {
        assert!(LONG_PRESS >= Duration::from_millis(400));
        assert!(LONG_PRESS <= Duration::from_millis(1000));
    }

    #[cfg(windows)]
    #[test]
    fn pick_main_window_prefers_the_large_window_over_small_tool_windows() {
        use windows_sys::Win32::Foundation::HWND;

        let main = imp::Found {
            pid: 10,
            hwnd: 0x100 as HWND,
            visible: false, // 主窗口被收进托盘
            iconic: false,
            area: 1_200_000,
        };
        let lyric = imp::Found {
            pid: 10,
            hwnd: 0x200 as HWND,
            visible: true, // 歌词窗口可见，但面积很小
            iconic: false,
            area: 70_000,
        };
        let mini = imp::Found {
            pid: 10,
            hwnd: 0x300 as HWND,
            visible: true,
            iconic: false,
            area: 14_000,
        };
        let picked = imp::pick_main_window(vec![lyric, mini, main]).unwrap();
        assert_eq!(picked.hwnd, 0x100 as HWND, "必须选主窗口，不能选歌词或迷你播放器");
    }

    #[cfg(windows)]
    #[test]
    fn finds_a_hidden_top_level_window_of_the_current_process() {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WS_OVERLAPPEDWINDOW,
        };

        let title = format!("LeanDeck Focus Probe {}", std::process::id());
        let wide = |text: &str| -> Vec<u16> {
            OsStr::new(text).encode_wide().chain(std::iter::once(0)).collect()
        };
        let class = wide("STATIC");
        let title_w = wide(&title);
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                title_w.as_ptr(),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                320,
                180,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        assert!(!hwnd.is_null(), "创建隐藏测试窗口失败: {}", std::io::Error::last_os_error());
        assert_eq!(unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(hwnd) }, 0);

        let exe = std::env::current_exe().unwrap();
        let target = exe.to_string_lossy().replace('/', "\\").to_lowercase();
        let found = imp::find_main_window(&target);
        let found_hwnd = found.as_ref().map(|window| window.hwnd);
        unsafe { DestroyWindow(hwnd) };

        assert_eq!(
            found_hwnd,
            Some(hwnd),
            "主窗口隐藏到托盘时也必须能被找到（返回值: {:?}）",
            found_hwnd
        );
    }

    #[cfg(windows)]
    #[test]
    fn activating_an_unknown_executable_is_a_clean_failure() {
        assert!(
            !activate(r"C:\Program Files\LeanDeck-Test\No-Such-App-7f3c.exe"),
            "不存在的 exe 不应报告切换成功"
        );
    }
}
