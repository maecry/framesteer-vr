#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use eframe::egui;
use vr2normal::{App, APP_NAME};

fn main() -> eframe::Result {
    // `vr2normal <video>` opens it at startup.
    let open = std::env::args_os().nth(1).map(std::path::PathBuf::from);
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        viewport: egui::ViewportBuilder::default().with_inner_size([1400.0, 900.0]),
        ..Default::default()
    };
    let r = eframe::run_native(APP_NAME, options, Box::new(|cc| Ok(Box::new(App::new(cc, open)?))));
    // Release builds have no console, so an error would otherwise vanish.
    if let Err(e) = &r {
        rfd::MessageDialog::new().set_level(rfd::MessageLevel::Error).set_title(APP_NAME).set_description(e.to_string()).show();
    }
    r
}
