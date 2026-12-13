//! 编译期信息。
//!
//! 原 OpenDeck 用 `built` crate 生成完整信息（含 git2 依赖、依赖树字符串）。
//! 那是为了在「关于」页面显示，代价是把 git2 链进二进制。
//!
//! LeanDeck 只需要三样：版本、目标平台、是否有 commit hash。
//! 全部在编译期常量里，**零运行时开销、零额外依赖**。

/// 包版本。
pub const PKG_VERSION: &str = env!("CARGO_PKG_VERSION");

/// 目标平台三元组（如 `x86_64-pc-windows-msvc`）。
pub const TARGET: &str = std::env::consts::ARCH;

/// 短 commit hash。构建时由 build.rs 注入，没有就是 `None`。
pub const GIT_COMMIT_HASH_SHORT: Option<&str> = option_env!("LEANDECK_GIT_HASH");

/// 依赖列表。LeanDeck 不展示这个，留空以保持接口兼容。
pub const DIRECT_DEPENDENCIES_STR: &str = "";
