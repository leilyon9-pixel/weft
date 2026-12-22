#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
mod ui;
fn main() -> eframe::Result<()> {
    let mut args: Vec<_> = std::env::args_os().skip(1).collect();
    // A test window: opens out of sight without taking focus, driven by
    // `weft-cli` alone.
    let background = args.first().is_some_and(|arg| arg == "--background");
    if background {
        args.remove(0);
        if std::env::var_os("WEFT_FLOW_HOME").is_none_or(|home| home.is_empty()) {
            eprintln!("--background 需要把 WEFT_FLOW_HOME 设为临时数据目录");
            std::process::exit(2);
        }
    }
    let start = args.into_iter().next().map(std::path::PathBuf::from);
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_decorations(!cfg!(windows))
        .with_inner_size([1180., 760.])
        .with_min_inner_size([820., 520.]);
    if background {
        viewport = viewport
            .with_active(false)
            .with_taskbar(false)
            .with_position([-20000., -20000.]);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "Weft",
        options,
        Box::new(move |cc| {
            let app = ui::App::new(cc, start);
            Ok(Box::new(if background {
                app.in_background()
            } else {
                app
            }))
        }),
    )
}
