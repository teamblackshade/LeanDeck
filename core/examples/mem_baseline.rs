//! 内存基线：只启动 core 后端，不建窗口，然后常驻。
//!
//! 用来把总内存拆成「core 后端」和「GUI」两部分。
//!
//! 用法：`cargo run --release --example mem_baseline`

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use leandeck_core::ui_sink::{UiSink, set_ui};

struct NoopSink {
    config: PathBuf,
    logs: PathBuf,
}

impl UiSink for NoopSink {
    fn emit(&self, _event: &str, _payload: serde_json::Value) {}
    fn config_dir(&self) -> PathBuf {
        self.config.clone()
    }
    fn log_dir(&self) -> PathBuf {
        self.logs.clone()
    }
    fn wants_events(&self) -> bool {
        false
    }
}

fn main() {
    let config = std::env::var_os("APPDATA")
        .map(|b| PathBuf::from(b).join("opendeck"))
        .unwrap_or_else(|| PathBuf::from("./opendeck"));
    let logs = config.join("logs");
    std::fs::create_dir_all(&config).ok();

    set_ui(Box::new(NoopSink {
        config: config.clone(),
        logs,
    }))
    .ok();

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime");

    runtime.spawn(async {
        leandeck_core::plugin::initialise_plugins().await;
        loop {
            leandeck_core::device::initialise_devices().await;
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        }
    });

    println!("core 后端常驻中，PID={}", std::process::id());
    println!("配置: {}", config.display());

    // 常驻，等外部测量
    let _keep = Arc::new(AtomicBool::new(true));
    loop {
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
}
