//! VKMS virtual display management.
//!
//! Responsibilities:
//! - Verify `vkms` kernel module is loaded (prompts user rather than attempting sudo)
//! - Find/enable/configure the VKMS output via `kscreen-doctor`
//! - Restore prior output state on teardown
//!
//! When the user opts to stream the physical display instead of a virtual one
//! (a real "mirror my laptop" use case), this module is skipped entirely via
//! the `CaptureTarget` config flag.

use std::process::Command;
use tracing::{info, warn};

use crate::config::{CaptureTarget, Config, ExtendPosition};

/// State needed to restore the display configuration on teardown.
#[derive(Debug)]
pub struct VkmsState {
    /// Whether we enabled the VKMS output (so we know to disable it on drop).
    enabled_by_us: bool,
    /// The resolution we configured.
    width: u32,
    height: u32,
}

impl Drop for VkmsState {
    fn drop(&mut self) {
        if self.enabled_by_us {
            info!("Restoring VKMS output state: disabling VKMS-1");
            let out = Command::new("kscreen-doctor")
                .args(["output.VKMS-1.disable"])
                .output();
            match out {
                Ok(o) if o.status.success() => info!("VKMS-1 disabled on teardown"),
                Ok(o) => warn!(
                    "kscreen-doctor disable failed: {}",
                    String::from_utf8_lossy(&o.stderr)
                ),
                Err(e) => warn!("kscreen-doctor not available for teardown: {e}"),
            }
        }
    }
}

/// Check if the VKMS module is loaded. If not, instruct the user to load it.
pub async fn check_vkms_loaded() -> anyhow::Result<()> {
    let modules = tokio::fs::read_to_string("/proc/modules").await?;
    if modules.lines().any(|l| l.starts_with("vkms")) {
        info!("VKMS module is already loaded");
        Ok(())
    } else {
        Err(anyhow::anyhow!(
            "VKMS module is not loaded. Please run: sudo modprobe vkms"
        ))
    }
}

/// Set up the virtual display if the config requests it.
/// Returns a `VkmsState` guard that restores the output on drop.
/// Returns `None` if the config says to capture the physical display.
pub async fn setup_virtual_display(config: &Config) -> anyhow::Result<Option<VkmsState>> {
    if config.capture_target == CaptureTarget::PhysicalDisplay {
        info!("Capture target is PhysicalDisplay — skipping VKMS setup");
        return Ok(None);
    }

    check_vkms_loaded().await?;

    let (w, h) = config.resolution_wh();
    configure_virtual_output(w, h, config.extend_position);

    Ok(Some(VkmsState {
        enabled_by_us: true,
        width: w,
        height: h,
    }))
}

/// Query the primary output's geometry from `kscreen-doctor -j`.
/// Returns `(x, y, width, height)` or `None` if it can't be determined.
fn query_primary_geometry() -> Option<(i64, i64, i64, i64)> {
    let out = Command::new("kscreen-doctor").arg("-j").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    for output in v.get("outputs")?.as_array()? {
        let primary = output.get("primary").and_then(|p| p.as_bool()).unwrap_or(false);
        if !primary {
            continue;
        }
        let g = output.get("geometry")?;
        let x = g.get("x")?.as_i64()?;
        let y = g.get("y")?.as_i64()?;
        let w = g.get("width")?.as_i64()?;
        let h = g.get("height")?.as_i64()?;
        return Some((x, y, w, h));
    }
    None
}

/// Configure the VKMS virtual output via kscreen-doctor, positioning it as an
/// *extended* monitor relative to the primary display.
pub fn configure_virtual_output(width: u32, height: u32, position: ExtendPosition) {
    info!("Configuring virtual output: {width}x{height}@60, position {position:?}");

    // Default to placing it to the right of (0,0) if we can't read geometry.
    let (px, py, pw, ph) = query_primary_geometry().unwrap_or((0, 0, 0, 0));
    let (vx, vy) = match position {
        ExtendPosition::Right => (px + pw, py),
        ExtendPosition::Left => (px - width as i64, py),
        ExtendPosition::Above => (px, py - height as i64),
        ExtendPosition::Below => (px, py + ph),
    };

    let out = Command::new("kscreen-doctor")
        .args([
            "output.VKMS-1.enable",
            &format!("output.VKMS-1.mode.{width}x{height}@60"),
            &format!("output.VKMS-1.position.{vx},{vy}"),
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
