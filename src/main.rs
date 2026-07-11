mod app;
mod capture;
mod cli;
mod config;
mod encoder;
mod mice;
mod mpegts;
mod p2p;
mod virtual_display;
mod wfd;
mod wfd_ie;

use anyhow::Result;
use eframe::egui;
use tracing_subscriber::EnvFilter;

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    // Headless MICE test mode (no GUI): `cargo run -- --mice-test [scan_seconds]`
    let args: Vec<String> = std::env::args().collect();
    if let Some(pos) = args.iter().position(|a| a == "--mice-test") {
        let scan_secs = args
            .get(pos + 1)
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(15);
        let rt = tokio::runtime::Runtime::new().expect("Failed to create tokio runtime");
        return rt.block_on(cli::run_headless_mice_test(scan_secs));
    }

    if let Some(pos) = args.iter().position(|a| a == "--mice-browse") {
        let mut secs = 15u64;
        let mut ty = "_services._dns-sd._udp.local.".to_string();
        for a in &args[pos + 1..] {
            if let Ok(n) = a.parse::<u64>() {
                secs = n;
            } else {
                ty = a.clone();
            }
        }
        let rt = tokio::runtime::Runtime::new().expect("Failed to create tokio runtime");
        return rt.block_on(cli::run_headless_browse_all(&ty, secs));
    }

    // Load config at startup (tolerates missing/corrupt file)
    let config = config::Config::load();
    tracing::info!("Config loaded: encoder={}, capture={:?}, resolution={}, rtsp_port={}",
        config.encoder_backend, config.capture_target,
        config.preferred_resolution, config.rtsp_port);

    let rt = tokio::runtime::Runtime::new().expect("Failed to create tokio runtime");
    let _guard = rt.enter();

    let app = app::App::new(rt.handle().clone(), config);

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([520.0, 440.0])
            .with_min_inner_size([480.0, 360.0])
            .with_title("KDE Second Screen"),
        ..Default::default()
    };

    if let Err(e) = eframe::run_native(
        "Network Displays",
        native_options,
        Box::new(|_cc| Ok(Box::new(app))),
    ) {
        eprintln!("GUI error: {e}");
        std::process::exit(1);
    }
    Ok(())
}
