mod app;
mod capture;
mod config;
mod discovery;
mod encoder;
mod p2p;
mod transport;
mod virtual_display;
mod wfd;

use eframe::egui;
use tracing_subscriber::EnvFilter;

fn main() -> eframe::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let rt = tokio::runtime::Runtime::new().expect("Failed to create tokio runtime");
    let _guard = rt.enter();

    let app = app::App::new(rt.handle().clone());

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([480.0, 360.0])
            .with_min_inner_size([480.0, 360.0])
            .with_title("Network Displays"),
        ..Default::default()
    };

    eframe::run_native(
        "Network Displays",
        native_options,
        Box::new(|_cc| Ok(Box::new(app))),
    )
}
