//! 迁移 Elgato 官方配置到 LeanDeck。
//!
//! 用法：
//!
//! ```text
//! cargo run --release --example migrate -- <设备序列号> [--dry-run]
//! ```
//!
//! 设备序列号就是 `%APPDATA%\Elgato\StreamDeck\ProfilesV3\*\manifest.json`
//! 里 `Device.UUID` 方括号中的那串（例如 `A00NA44333P0PM`）。

use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let serial = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .cloned()
        .unwrap_or_else(|| {
            eprintln!("用法: migrate <设备序列号> [--dry-run]");
            eprintln!("提示: 序列号在 Elgato 的 manifest.json 里，形如 A00NA44333P0PM");
            std::process::exit(1);
        });
    let dry_run = args.iter().any(|a| a == "--dry-run");

    let device = format!("sd-{serial}");
    println!("目标设备: {device}");
    println!("配置目录: {}", leandeck_core::shared::config_dir().display());

    let Some(elgato) = leandeck_core::migrate::elgato_profiles_dir() else {
        eprintln!("找不到 Elgato 的 ProfilesV3 目录");
        std::process::exit(1);
    };
    println!("Elgato 目录: {}\n", elgato.display());

    let profiles = leandeck_core::migrate::list_elgato_profiles();
    if profiles.is_empty() {
        println!("没有找到可迁移的 profile");
        return;
    }

    println!("发现 {} 个 Elgato profile：", profiles.len());
    for (name, path) in &profiles {
        println!(
            "  {name:<32} {}",
            path.file_name().unwrap_or_default().to_string_lossy()
        );
    }
    println!();

    if dry_run {
        println!("--dry-run：不写入任何文件");
        return;
    }

    // Stream Deck XL：8 列 4 行
    let (columns, rows) = (8u8, 4u8);
    let mut total_keys = 0;
    let mut total_images = 0;
    let mut page_groups: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    let mut current_profile: Option<String> = None;

    for (name, path) in &profiles {
        println!("迁移 {name} …");
        match leandeck_core::migrate::migrate_profile(path, &device, columns, rows) {
            Ok(report) => {
                println!("  {}", report.summary());
                for w in &report.warnings {
                    println!("  ! {w}");
                }
                total_keys += report.keys_migrated;
                total_images += report.images_copied;

                // 同一组内每一页都指向整组，翻页时任意一页都能找到同组邻居。
                for page in &report.pages {
                    page_groups.insert(page.clone(), report.pages.clone());
                }
                if current_profile.is_none() {
                    current_profile = report.current_profile.clone();
                }
            }
            Err(error) => println!("  失败: {error}"),
        }
    }

    // 写入页分组 + 默认选中页，翻页才能按 Elgato 原顺序走。
    if let Ok(runtime) = tokio::runtime::Runtime::new() {
        runtime.block_on(async {
            let mut stores = leandeck_core::store::profiles::DEVICE_STORES.write().await;
            let _ = stores.set_page_groups(&device, page_groups.clone());
            if let Some(current) = current_profile {
                let _ = stores.set_selected_profile(&device, current);
            }
        });
    }

    println!();
    println!("完成：共 {total_keys} 个按键、{total_images} 张图");
    let mut groups: Vec<_> = page_groups.into_values().collect();
    groups.sort_by_key(|g| std::cmp::Reverse(g.len()));
    groups.dedup();
    for group in groups {
        println!("页组：{}", group.join(" → "));
    }
    println!(
        "profile 目录: {}",
        PathBuf::from(leandeck_core::shared::config_dir())
            .join("profiles")
            .join(&device)
            .display()
    );
}
