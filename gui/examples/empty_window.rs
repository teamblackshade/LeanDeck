//! 纯 eframe 空窗口的内存基线。用来确认 GUI 框架本身的开销。

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1100.0, 720.0])
            .with_title("baseline"),
        ..Default::default()
    };
    eframe::run_native(
        "baseline",
        options,
        Box::new(|cc| {
            cc.egui_ctx.set_visuals(egui::Visuals::dark());
            Ok(Box::new(Empty))
        }),
    )
}

struct Empty;

impl eframe::App for Empty {
    fn update(&mut self, ctx: &egui::Context, _f: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.label("empty");
        });
    }
}
