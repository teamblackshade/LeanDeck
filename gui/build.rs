//! 把 logo 编进 exe 资源。
//!
//! 不这么做的话，资源管理器、任务管理器、快捷方式里显示的都是 Rust 默认的
//! 空白图标——用户会以为这是个没名字的野程序。窗口标题栏的图标走的是
//! `egui::ViewportBuilder::with_icon`，那条路和这里互不影响：这条管的是
//! 「文件本身长什么样」。
//!
//! 用 `winres` 生成 `.res` 再交给链接器。只在 Windows 上做，别的平台跳过。

fn main() {
    #[cfg(windows)]
    {
        let mut res = winres::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        // 版本信息也会显示在文件属性里，顺手填上，看起来像个正经程序。
        res.set("ProductName", "LeanDeck");
        res.set("FileDescription", "LeanDeck — Stream Deck 上位机");
        res.set("LegalCopyright", "GPL-3.0-or-later");
        if let Err(error) = res.compile() {
            // 编译资源失败不该让整个构建失败：没有图标也能跑，只是丑一点。
            println!("cargo:warning=嵌入 exe 图标失败: {error}");
        }
    }

    // 图标改了要重新编译资源。
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=assets/icon.png");
}
