//! 开机自启：读写当前用户的 Run 注册表项。
//!
//! 用 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 而不是计划任务或
//! 启动文件夹：这是 Windows 上最标准、最不需要管理员权限的做法，任务管理器
//! 的「启动」页也能直接看到并禁用。
//!
//! 注册表是唯一真相来源。`Settings.autolaunch` 只记录用户最后一次的选择，
//! 真正决定开机是否启动的是这里——所以 UI 必须读注册表，不能读那个字段。

/// 注册表里的值名。用程序名，任务管理器里显示的就是它。
///
/// 只在 Windows 实现里用得到；其它平台没有注册表，留着只会变成 dead_code。
#[cfg(windows)]
const VALUE_NAME: &str = "LeanDeck";

/// Run 键的完整路径。同样只在 Windows 实现里用得到。
#[cfg(windows)]
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

#[cfg(windows)]
mod imp {
    use super::{RUN_KEY, VALUE_NAME};
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW,
        RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// 打开 Run 键。`write` 为真时要写权限。
    fn open(write: bool) -> Option<windows_sys::Win32::System::Registry::HKEY> {
        let path = wide(RUN_KEY);
        let mut key = std::ptr::null_mut();
        let access = if write {
            KEY_SET_VALUE | KEY_QUERY_VALUE
        } else {
            KEY_QUERY_VALUE
        };
        let rc = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, path.as_ptr(), 0, access, &mut key) };
        if rc == ERROR_SUCCESS {
            Some(key)
        } else {
            None
        }
    }

    pub fn is_enabled() -> bool {
        let Some(key) = open(false) else {
            return false;
        };
        let name = wide(VALUE_NAME);
        let mut size = 0u32;
        let rc = unsafe {
            RegQueryValueExW(
                key,
                name.as_ptr(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut size,
            )
        };
        unsafe { RegCloseKey(key) };
        rc == ERROR_SUCCESS
    }

    pub fn set_enabled(on: bool) -> Result<(), String> {
        // 先取路径再开注册表键：`current_exe` 失败时要提前返回，
        // 那时还没拿到 HKEY，就不会漏掉 RegCloseKey。
        // HKEY 是裸指针，没有 Drop，任何一条 `open(true)` 之后的早退都会泄漏句柄。
        let exe = if on {
            Some(std::env::current_exe().map_err(|e| format!("取不到自身路径：{e}"))?)
        } else {
            None
        };

        let Some(key) = open(true) else {
            return Err("打不开注册表 Run 键".to_owned());
        };
        let name = wide(VALUE_NAME);

        if let Some(exe) = exe {
            // 带引号：路径含空格时（"C:\Program Files\..."）不带引号会被
            // 拆成多个参数，开机时启动失败。
            let value = format!("\"{}\"", exe.display());
            let data = wide(&value);

            let rc = unsafe {
                RegSetValueExW(
                    key,
                    name.as_ptr(),
                    0,
                    REG_SZ,
                    data.as_ptr() as *const u8,
                    (data.len() * std::mem::size_of::<u16>()) as u32,
                )
            };
            unsafe { RegCloseKey(key) };
            if rc == ERROR_SUCCESS {
                Ok(())
            } else {
                Err(format!("写注册表失败（代码 {rc}）"))
            }
        } else {
            let rc = unsafe { RegDeleteValueW(key, name.as_ptr()) };
            unsafe { RegCloseKey(key) };
            // 值本来就不存在也算成功。
            if rc == ERROR_SUCCESS || rc == ERROR_FILE_NOT_FOUND {
                Ok(())
            } else {
                Err(format!("删注册表值失败（代码 {rc}）"))
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn is_enabled() -> bool {
        false
    }
    pub fn set_enabled(_on: bool) -> Result<(), String> {
        Err("只有 Windows 支持开机自启".to_owned())
    }
}

pub use imp::{is_enabled, set_enabled};

#[cfg(all(test, windows))]
mod tests {
    use super::{is_enabled, set_enabled};

    /// 这个测试动的是真实注册表。用 Drop 守卫还原，断言失败 panic 时也会跑，
    /// 否则一次测试失败就会把用户自己的自启设置留在错误状态。
    struct Restore(bool);

    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = set_enabled(self.0);
        }
    }

    // 默认不跑：它会改用户真实的开机自启项。手动跑 `cargo test -- --ignored`。
    #[test]
    #[ignore = "会改真实注册表，需手动执行 cargo test -- --ignored"]
    fn toggle_writes_run_key() {
        let before = is_enabled();
        let _guard = Restore(before);

        set_enabled(true).expect("开启自启应成功");
        assert!(is_enabled(), "写入后应读到已开启");

        set_enabled(false).expect("关闭自启应成功");
        assert!(!is_enabled(), "删除后应读到已关闭");
    }
}
