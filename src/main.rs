#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
use pinode::{project, runner};
mod ui;
fn main() -> eframe::Result<()> {
    let start = std::env::args_os().nth(1).map(std::path::PathBuf::from);
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_decorations(!cfg!(windows))
            .with_inner_size([1180., 760.])
            .with_min_inner_size([820., 520.]),
        ..Default::default()
    };
    eframe::run_native(
        "PiNode",
        options,
        Box::new(move |cc| Ok(Box::new(ui::App::new(cc, start)))),
    )
}
