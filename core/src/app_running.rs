//! 检测某个可执行文件当前是否正在运行。
//!
//! Elgato 的「Open Application」按键右上角有一个小绿点，表示该应用已经
//! 在运行。这是 Elgato 官方软件的行为，用户会依赖它判断「要不要再点一次」。
//!
//! ## 实现
//!
//! 用 `sysinfo` 枚举进程，按 exe 文件名比对。查询本身不便宜（要遍历所有
//! 进程），所以：
//!
//! - 结果按 exe 名缓存 3 秒
//! - 一次刷新算完所有已注册的 exe，避免每个键单独扫一遍

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};

/// 缓存有效期。绿点不需要秒级准确，3 秒足够跟手又不浪费 CPU。
const TTL: Duration = Duration::from_secs(3);

struct Cache {
    /// exe 名（小写）→ 是否在运行
    running: HashMap<String, bool>,
    refreshed: Option<Instant>,
    system: System,
}

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(|| {
    Mutex::new(Cache {
        running: HashMap::new(),
        refreshed: None,
        system: System::new(),
    })
});

/// 把路径归一成「小写 exe 文件名」，用于比对进程名。
///
/// `C:/Program Files/RustDesk/RustDesk.exe` → `rustdesk.exe`
fn exe_name(path: &str) -> Option<String> {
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

/// 这个可执行文件当前是否在运行。
///
/// 路径无效或不是 .exe 时返回 `false`（不显示绿点）。
pub fn is_running(path: &str) -> bool {
    let Some(name) = exe_name(path) else {
        return false;
    };

    let Ok(mut cache) = CACHE.lock() else {
        return false;
    };

    let stale = cache.refreshed.is_none_or(|t| t.elapsed() >= TTL);
    if stale {
        cache
            .system
            .refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing().without_tasks());

        // 只关心我们被问过的那些 exe 名，避免为每个进程都建字符串。
        for value in cache.running.values_mut() {
            *value = false;
        }

        // 先收集进程名，避免在遍历 system 时可变借用 cache。
        let mut seen: Vec<String> = Vec::new();
        for process in cache.system.processes().values() {
            if let Some(proc_name) = process.name().to_str() {
                seen.push(proc_name.to_lowercase());
            }
        }
        for name in seen {
            if let Some(slot) = cache.running.get_mut(&name) {
                *slot = true;
            }
        }

        cache.refreshed = Some(Instant::now());
    }

    // 第一次问到这个 exe 时，缓存里还没有它，需要补一次查询。
    if !cache.running.contains_key(&name) {
        cache.running.insert(name.clone(), false);
        cache
            .system
            .refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing().without_tasks());
        let found = cache.system.processes().values().any(|p| {
            p.name()
                .to_str()
                .map(|n| n.to_lowercase() == name)
                .unwrap_or(false)
        });
        cache.running.insert(name.clone(), found);
        cache.refreshed = Some(Instant::now());
    }

    cache.running.get(&name).copied().unwrap_or(false)
}

/// 清空缓存（空闲时释放内存）。
pub fn unload() {
    if let Ok(mut cache) = CACHE.lock() {
        cache.running.clear();
        cache.refreshed = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalises_windows_paths() {
        assert_eq!(exe_name("C:/Program Files/RustDesk/RustDesk.exe").as_deref(), Some("rustdesk.exe"));
        assert_eq!(exe_name(r"C:\Windows\notepad.exe").as_deref(), Some("notepad.exe"));
        assert_eq!(exe_name("\"C:/a/b/App.EXE\"").as_deref(), Some("app.exe"));
    }

    #[test]
    fn rejects_non_exe() {
        assert!(exe_name("C:/a/b/readme.txt").is_none());
        assert!(exe_name("").is_none());
    }

    #[test]
    fn current_process_is_running() {
        // 测试进程自己一定在跑。
        let exe = std::env::current_exe().unwrap();
        let name = exe.file_name().unwrap().to_str().unwrap();
        assert!(is_running(name), "自己的进程应该被检测到");
    }
}
