use std::process::Command;

fn main() {
    // 只取短 commit hash，用于「关于」页面。失败就算了。
    let hash = Command::new("git")
        .args(["rev-parse", "--short=7", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if let Some(h) = hash {
        println!("cargo:rustc-env=LEANDECK_GIT_HASH={h}");
    }

    println!("cargo:rerun-if-changed=build.rs");
}
