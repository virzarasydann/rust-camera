#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Entry point for the Prithalize Cam desktop utility.

mod app;
mod decoder;
mod settings;
mod theme;

use app::DesktopApp;
use eframe::egui;

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([960.0, 600.0])
            .with_min_inner_size([680.0, 480.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Prithalize Cam",
        options,
        Box::new(|cc| Ok(Box::new(DesktopApp::new(cc)))),
    )
}
