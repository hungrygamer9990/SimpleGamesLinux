//! SimpleGamesLinux: one launcher for Windows (.exe) and Linux games.

mod app;
mod art;
mod deps;
mod launch;
mod model;
mod mods;
mod net;
mod paths;
mod procs;
mod proton;
mod saves;
mod scan;
mod selfupdate;
mod steam;
mod theme;
mod wldnd;

use eframe::egui;

fn main() -> eframe::Result<()> {
    if let Some(arg) = std::env::args().nth(1) {
        match arg.as_str() {
            "--version" | "-V" => {
                println!("simplegameslinux {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            _ => {
                println!(
                    "SimpleGamesLinux {}\nA launcher for Windows and Linux games.\n\nRun it with no arguments to open the window.\n  --version   print the version",
                    env!("CARGO_PKG_VERSION")
                );
                return Ok(());
            }
        }
    }

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("SimpleGamesLinux")
        .with_app_id("simplegameslinux")
        .with_decorations(false)
        .with_inner_size([1160.0, 760.0])
        .with_min_inner_size([640.0, 460.0]);
    if let Ok(icon) =
        eframe::icon_data::from_png_bytes(include_bytes!("../assets/simplegameslinux.png"))
    {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "SimpleGamesLinux",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc)))),
    )
}
