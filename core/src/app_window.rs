//! 应用窗口操作：切到前台、强制退出。
//!
//! Elgato 的「Open Application」按键有两条原生行为：
//!
//! - **短按**：应用没启动就启动；**已经在运行则什么都不做**
//!   （用户要求：不能把正在用的窗口抢到前台）
//! - **长按**：强制退出该应用（对应 `long_press: "quit"`）
//!
//! [`activate`] 仍然保留：它是通用工具，短按路径不再调用它。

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
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::core::BOOL;
    use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM};
    use windows_sys::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible, SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW, SetForegroundWindow, ShowWindow, SW_RESTORE, WM_GETTEXT,
    };

    fn wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    /// 枚举窗口时收集到的候选：(hwnd, pid)
    struct Found {
        pid: u32,
        hwnd: HWND,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let out = unsafe { &mut *(lparam as *mut Vec<Found>) };

        if unsafe { IsWindowVisible(hwnd) } == 0 {
            return 1;
        }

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

        out.push(Found { pid, hwnd });
        1
    }

    /// 列出所有「可见且有标题」的顶层窗口及其进程 id。
    fn visible_windows() -> Vec<Found> {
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

    /// 把匹配 `exe` 的窗口切到前台并给焦点。
    ///
    /// 返回是否找到并激活了窗口。
    pub fn bring_to_front(exe: &str) -> bool {
        // `process_exe` 返回全小写路径，比较时也要归一化。
        let target = exe.replace('/', "\\").to_lowercase();

        for window in visible_windows() {
            let Some(path) = process_exe(window.pid) else {
                continue;
            };
            if !path.ends_with(&target) {
                continue;
            }

            unsafe {
                // 最小化的窗口先还原，否则 SetForegroundWindow 无效。
                ShowWindow(window.hwnd, SW_RESTORE);
                SetForegroundWindow(window.hwnd);
            }
            return true;
        }

        false
    }

    /// 结束所有 exe 名匹配的进程。返回结束的数量。
    ///
    /// 注意：只杀「有可见窗口」的进程是不够的。很多应用（Orca、Electron
    /// 系、带 daemon 的软件）会有多个后台进程，杀掉主进程后其余进程
    /// 仍然存活，用户会看到「进程还在」。所以这里**按 exe 名扫全部进程**。
    pub fn quit(exe_name: &str) -> usize {
        let target = exe_name.to_lowercase();
        let mut killed = 0;

        // 第一轮：按可见窗口定位，能拿到准确的进程。
        for window in visible_windows() {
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

    #[allow(dead_code)]
    fn _assert_wide_used() {
        let _ = wide("x");
    }

    /// 调试用：列出可见窗口所属的 exe 路径。
    pub fn debug_visible_exes() -> Vec<String> {
        visible_windows()
            .into_iter()
            .filter_map(|w| process_exe(w.pid))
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
}
