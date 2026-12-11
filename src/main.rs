//! SimpleGamesLinux: one launcher for Windows (.exe) and Linux games.

mod app;
mod art;
mod deps;
mod launch;
mod log;
mod model;
mod mods;
mod net;
mod nexus;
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
use std::io::Write;
use std::os::unix::net::UnixStream;

fn main() -> eframe::Result<()> {
    let mut initial_nxm = None;
    if let Some(arg) = std::env::args().nth(1) {
        if arg.starts_with("nxm://") {
            let sock = paths::Paths::new().data.join("nxm.sock");
            if let Ok(mut stream) = UnixStream::connect(&sock) {
                let _ = writeln!(stream, "{arg}");
                return Ok(());
            }
            initial_nxm = Some(arg);
        } else {
            match arg.as_str() {
                "--version" | "-V" => {
                    println!("simplegameslinux {}", env!("CARGO_PKG_VERSION"));
                    return Ok(());
                }
                _ => {
                    println!(
                        "SimpleGamesLinux {}\nA launcher for Windows and Linux games.\n\nRun it with no arguments to open the window.\n  --version   print the version\n  nxm://...   handle a Nexus Mods download link",
                        env!("CARGO_PKG_VERSION")
                    );
                    return Ok(());
                }
            }
        }
    }

    log::init(&paths::Paths::new().logs);
    if let Some(uri) = &initial_nxm {
        log::info(format!("Started with Nexus link {}", uri.split('?').next().unwrap_or(uri)));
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
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, initial_nxm)))),
    )
}
