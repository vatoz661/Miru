#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod lan;
mod mpv_ipc;
mod net;
mod theme;
mod transfer;
mod upnp;
mod video_host;

use std::sync::Arc;

use app::IzlemeApp;
use eframe::egui;

const APP_ICON_RGBA: &[u8] = include_bytes!("../assets/icon_64.rgba");

fn main() -> eframe::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "izleme_client=info".into()),
        )
        .init();

    let icon = egui::IconData {
        rgba: APP_ICON_RGBA.to_vec(),
        width: 64,
        height: 64,
    };

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Izleme — Birlikte Anime & Film")
            .with_inner_size([1320.0, 780.0])
            .with_min_inner_size([920.0, 560.0])
            .with_icon(Arc::new(icon)),
        ..Default::default()
    };

    eframe::run_native(
        "Izleme",
        native_options,
        Box::new(|cc| Ok(Box::new(IzlemeApp::new(cc)))),
    )
}
