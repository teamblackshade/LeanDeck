//! 后端与 UI 之间唯一的接触面。
//!
//! ## 设计目标
//!
//! 后端（设备、插件、profile）需要两样东西：
//!
//! 1. **把状态变化告诉 UI**（设备列表变了、profile 切了、要弹提示）
//! 2. **问 UI 要路径**（配置目录、日志目录由宿主决定）
//!
//! 原来这两件事都直接调 `crate::UiSink`。现在抽成 trait，
//! Tauri 版实现它、egui 版也实现它，**后端代码一行不用改**。
//!
//! ## 为什么不用 channel
//!
//! UI 事件是「尽力而为」的：UI 没开的时候丢掉就行，不该让后端阻塞。
//! 所以 `emit` 是同步、非阻塞、可失败的。egui 版内部会往 mpsc 里塞，
//! 满了就丢——这比「等 UI 消费」更符合后台守护进程的语义。

use std::path::PathBuf;
use std::sync::OnceLock;

/// UI 需要实现的最小接口。
pub trait UiSink: Send + Sync {
    /// 推一个事件给 UI。UI 不在时直接丢弃。
    ///
    /// `event` 是事件名（见 [`crate::events`] 里的 `emit` 调用点），
    /// `payload` 是 JSON 值。
    fn emit(&self, event: &str, payload: serde_json::Value);

    /// 配置目录（profiles / settings 存这里）。
    fn config_dir(&self) -> PathBuf;

    /// 日志目录。
    fn log_dir(&self) -> PathBuf;

    /// 让 UI 显示一个「确定」对话框（可选，默认只记日志）。
    fn show_message(&self, title: &str, message: &str) {
        log::info!("[{title}] {message}");
    }

    /// 让 UI 弹一个文件选择框，返回用户选的路径（默认不支持）。
    fn pick_file(&self, _title: &str) -> Option<PathBuf> {
        None
    }

    /// 带文件类型过滤的文件选择框。默认退回 [`Self::pick_file`]。
    fn pick_file_filtered(&self, title: &str, _filter: &str) -> Option<PathBuf> {
        self.pick_file(title)
    }

    /// 让 UI 弹一个「另存为」对话框。默认不支持。
    fn pick_save_file(&self, _title: &str, _suggested_name: &str, _filter: &str) -> Option<PathBuf> {
        None
    }

    /// 让 UI 弹一个目录选择框（默认不支持）。
    fn pick_directory(&self, _title: &str) -> Option<PathBuf> {
        None
    }

    /// 打开一个 URL（可选，默认什么都不做）。
    fn open_url(&self, url: &str) {
        log::info!("open_url: {url}");
    }

    /// 是否希望收到高频事件（egui 关窗口时可以返回 false 省 CPU）。
    fn wants_events(&self) -> bool {
        true
    }
}

static SINK: OnceLock<Box<dyn UiSink>> = OnceLock::new();

/// 安装 UI 实现。整个进程只能装一次。
pub fn set_ui(sink: Box<dyn UiSink>) -> Result<(), &'static str> {
    SINK.set(sink).map_err(|_| "UiSink 已经被设置过了")
}

/// 取当前 UI。未安装时返回一个空实现，保证后端永不 panic。
pub fn ui() -> &'static dyn UiSink {
    static NULL: NullSink = NullSink;
    SINK.get().map(|b| b.as_ref()).unwrap_or(&NULL)
}

/// 没有 UI 时的兜底：丢掉所有事件，路径用系统默认。
struct NullSink;

impl UiSink for NullSink {
    fn emit(&self, _event: &str, _payload: serde_json::Value) {}

    fn config_dir(&self) -> PathBuf {
        // 和 Tauri 的 app_config_dir 对齐，避免无 UI 时写到别处。
        if let Some(base) = std::env::var_os("APPDATA") {
            PathBuf::from(base).join("opendeck")
        } else {
            PathBuf::from(".")
        }
    }

    fn log_dir(&self) -> PathBuf {
        if let Some(base) = std::env::var_os("LOCALAPPDATA") {
            PathBuf::from(base).join("opendeck").join("logs")
        } else {
            PathBuf::from(".")
        }
    }

    fn wants_events(&self) -> bool {
        false
    }
}

/// 一个把事件转成回调的简单实现，测试和无头模式用。
pub struct CallbackSink<F>
where
    F: Fn(&str, serde_json::Value) + Send + Sync,
{
    pub config: PathBuf,
    pub logs: PathBuf,
    pub on_event: F,
}

impl<F> UiSink for CallbackSink<F>
where
    F: Fn(&str, serde_json::Value) + Send + Sync,
{
    fn emit(&self, event: &str, payload: serde_json::Value) {
        (self.on_event)(event, payload)
    }

    fn config_dir(&self) -> PathBuf {
        self.config.clone()
    }

    fn log_dir(&self) -> PathBuf {
        self.logs.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn null_sink_never_panics() {
        let sink = NullSink;
        sink.emit("x", serde_json::json!({}));
        assert!(!sink.config_dir().as_os_str().is_empty());
        assert!(!sink.log_dir().as_os_str().is_empty());
        assert!(!sink.wants_events());
    }

    #[test]
    fn callback_sink_forwards_events() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let count = Arc::new(AtomicUsize::new(0));
        let c = Arc::clone(&count);
        let sink = CallbackSink {
            config: PathBuf::from("c"),
            logs: PathBuf::from("l"),
            on_event: move |_e: &str, _p: serde_json::Value| {
                c.fetch_add(1, Ordering::SeqCst);
            },
        };
        sink.emit("a", serde_json::json!(1));
        sink.emit("b", serde_json::json!(2));
        assert_eq!(count.load(Ordering::SeqCst), 2);
        assert_eq!(sink.config_dir(), PathBuf::from("c"));
    }

    /// 未安装 UI 时 `ui()` 必须返回可用对象，不能 panic。
    #[test]
    fn ui_falls_back_to_null_sink() {
        let u = ui();
        u.emit("test", serde_json::json!(null));
    }
}
