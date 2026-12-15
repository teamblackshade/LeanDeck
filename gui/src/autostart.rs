//! 开机自启：在「启动」文件夹里放一个快捷方式。
//!
//! 用 `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup\LeanDeck.lnk`
//! 而不是 `HKCU\...\Run`：快捷方式就在资源管理器里看得见，可以右键、改名、
//! 删除、复制，任务管理器的「启动」页也能直接禁用。注册表条目在资源管理器里
//! 摸不到，用户没法自己管理。
//!
//! 启动文件夹是唯一真相来源。`Settings.autolaunch` 只记录用户最后一次的
//! 选择，真正决定开机是否启动的是这里——所以 UI 必须读快捷方式是否存在。
//!
//! 快捷方式通过 PowerShell 的 `WScript.Shell` COM 创建：windows-sys 不带
//! COM 接口的 vtable 封装，手写 IShellLinkW 太啰嗦，而 PowerShell 一次调用
//! 就能完成。加 `CREATE_NO_WINDOW`，不弹窗、不抢焦点。

/// 旧版本写在 `HKCU\...\Run` 里的值名。保留它只为了升级时清理掉，避免
/// 启动文件夹和注册表两处同时生效、开机启动两次。
#[cfg(windows)]
const LEGACY_VALUE_NAME: &str = "LeanDeck";

/// 旧版 Run 键路径，仅清理用。
#[cfg(windows)]
const LEGACY_RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// 启动文件夹里快捷方式的名字。
#[cfg(windows)]
const SHORTCUT_NAME: &str = "LeanDeck.lnk";

#[cfg(windows)]
mod imp {
    use super::{LEGACY_RUN_KEY, LEGACY_VALUE_NAME, SHORTCUT_NAME};
    use std::path::PathBuf;
    use std::process::Command;

    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, KEY_SET_VALUE, RegCloseKey, RegDeleteValueW, RegOpenKeyExW,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// 当前用户的启动文件夹。
    fn startup_dir() -> PathBuf {
        let appdata = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_default();
        appdata
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join("Startup")
    }

    fn shortcut_path() -> PathBuf {
        startup_dir().join(SHORTCUT_NAME)
    }

    /// 删掉旧版本写在 Run 键里的条目。没有也算是成功。
    fn remove_legacy_run_value() -> Result<(), String> {
        let path = wide(LEGACY_RUN_KEY);
        let mut key = std::ptr::null_mut();
        let rc = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                path.as_ptr(),
                0,
                KEY_SET_VALUE,
                &mut key,
            )
        };
        if rc != ERROR_SUCCESS {
            // 打不开 Run 键（极罕见）不代表快捷方式方案失败，忽略即可。
            return Ok(());
        }
        let name = wide(LEGACY_VALUE_NAME);
        let rc = unsafe { RegDeleteValueW(key, name.as_ptr()) };
        unsafe { RegCloseKey(key) };
        if rc == ERROR_SUCCESS || rc == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(format!("清理旧注册表启动项失败（代码 {rc}）"))
        }
    }

    pub fn is_enabled() -> bool {
        shortcut_path().is_file()
    }

    pub fn set_enabled(on: bool) -> Result<(), String> {
        // 不管开还是关，都先把旧版 Run 键条目清掉：
        // 开着时清是为了不重复启动，关着时清是为了彻底关干净。
        let _ = remove_legacy_run_value();

        let lnk = shortcut_path();
        if !on {
            if lnk.exists() {
                std::fs::remove_file(&lnk).map_err(|e| format!("删除启动快捷方式失败：{e}"))?;
            }
            return Ok(());
        }

        let exe = std::env::current_exe().map_err(|e| format!("取不到自身路径：{e}"))?;
        let dir = exe
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| exe.clone());

        std::fs::create_dir_all(startup_dir()).map_err(|e| format!("创建启动文件夹失败：{e}"))?;

        // PowerShell 单引号字符串里只需把单引号翻倍。
        let quote = |s: &str| s.replace('\'', "''");
        let script = format!(
            "$ws = New-Object -ComObject WScript.Shell; \
             $s = $ws.CreateShortcut('{}'); \
             $s.TargetPath = '{}'; \
             $s.WorkingDirectory = '{}'; \
             $s.Description = 'LeanDeck'; \
             $s.Save()",
            quote(&lnk.to_string_lossy()),
            quote(&exe.to_string_lossy()),
            quote(&dir.to_string_lossy()),
        );

        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let out = Command::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                &script,
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("调用 PowerShell 创建快捷方式失败：{e}"))?;

        if !out.status.success() || !lnk.is_file() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(format!("创建启动快捷方式失败：{}", stderr.trim()));
        }
        Ok(())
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

    /// 这个测试动的是真实的启动文件夹。用 Drop 守卫还原，断言失败 panic 时
    /// 也会跑，否则一次测试失败就会把用户自己的自启设置留在错误状态。
    struct Restore(bool);

    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = set_enabled(self.0);
        }
    }

    // 默认不跑：它会改用户真实的开机自启项。手动跑 `cargo test -- --ignored`。
    #[test]
    #[ignore = "会改真实启动文件夹，需手动执行 cargo test -- --ignored"]
    fn toggle_writes_startup_shortcut() {
        let before = is_enabled();
        let _guard = Restore(before);

        set_enabled(true).expect("开启自启应成功");
        assert!(is_enabled(), "创建后应读到已开启");

        set_enabled(false).expect("关闭自启应成功");
        assert!(!is_enabled(), "删除后应读到已关闭");
    }
}
