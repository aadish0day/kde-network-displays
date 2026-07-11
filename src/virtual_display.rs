use std::process::Command;
use tracing::{info, warn};

use crate::config::Config;

pub async fn setup_virtual_display(config: &Config) -> anyhow::Result<()> {
    if let Some(name) = &config.output_name {
        info!("Using existing output: {name}");
        return Ok(());
    }

    info!("Checking for VKMS virtual display...");

    let lsmod = tokio::fs::read_to_string("/proc/modules").await?;
    if !lsmod.lines().any(|l| l.starts_with("vkms")) {
        info!("VKMS module not loaded. Attempting to load it (may need sudo)...");
        let status = Command::new("sudo")
            .args(["modprobe", "vkms"])
            .status();
        match status {
            Ok(s) if s.success() => info!("VKMS loaded. KWin should detect it shortly."),
            _ => warn!(
                "Could not load VKMS. Create a virtual display manually:\n  \
                 sudo modprobe vkms\n  \
                 kscreen-doctor output.VKMS-1.enable output.VKMS-1.mode.{h}x{w}@60",
                h = config.height, w = config.width
            ),
        }
    } else {
        info!("VKMS already loaded");
    }

    Ok(())
}

pub fn configure_virtual_output(width: u32, height: u32) {
    info!("Configuring virtual output...");
    let out = Command::new("kscreen-doctor")
        .args([
            "output.VKMS-1.enable",
            &format!("output.VKMS-1.mode.{width}x{height}@60"),
            "output.VKMS-1.position.1920,0",
        ])
        .output();

    match out {
        Ok(o) if o.status.success() => info!("Virtual output configured successfully"),
        Ok(o) => warn!(
            "kscreen-doctor: {}",
            String::from_utf8_lossy(&o.stderr)
        ),
        Err(e) => warn!("kscreen-doctor not available: {e}"),
    }
}
