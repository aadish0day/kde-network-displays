//! Application configuration with JSON persistence under XDG config dir.
//!
//! Tolerates missing or corrupt config files by falling back to `Default`
//! with a logged warning.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tracing::{info, warn};

/// What to capture for streaming.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CaptureTarget {
    /// Create/use a VKMS virtual output (extend desktop to a dummy monitor).
    VirtualDisplay,
    /// Capture the physical display (mirror the laptop screen).
    PhysicalDisplay,
}

impl Default for CaptureTarget {
    fn default() -> Self {
        Self::VirtualDisplay
    }
}

/// Where to place the VKMS virtual output relative to the primary display
/// when acting as an *extended* (not mirrored) second monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExtendPosition {
    Left,
    Right,
    Above,
    Below,
}

impl Default for ExtendPosition {
    fn default() -> Self {
        Self::Right
    }
}

impl ExtendPosition {
    /// Parse from a lowercase string (used by the config file).
    pub fn from_str(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "left" => Self::Left,
            "above" | "top" => Self::Above,
            "below" | "bottom" => Self::Below,
            _ => Self::Right,
        }
    }
}

/// Persisted application configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// H.264 encoder backend name (e.g. "libx264", "h264_vaapi", "h264_nvenc").
    pub encoder_backend: String,
    /// Target bitrate in kbps.
    pub bitrate_kbps: u32,
    /// Whether to stream a virtual display or the physical one.
    pub capture_target: CaptureTarget,
    /// Preferred resolution as "WIDTHxHEIGHT" (e.g. "1920x1080").
    pub preferred_resolution: String,
    /// RTSP control port (WFD default: 7236).
    pub rtsp_port: u16,
    /// RTP port for media streaming.
    pub rtp_port: u16,
    /// Target framerate.
    pub framerate: u32,
    /// Where to position the extended virtual output relative to the primary.
    pub extend_position: ExtendPosition,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            encoder_backend: "libx264".into(),
            bitrate_kbps: 5000,
            capture_target: CaptureTarget::VirtualDisplay,
            preferred_resolution: "1920x1080".into(),
            rtsp_port: 7236,
            rtp_port: 16384,
            framerate: 30,
            extend_position: ExtendPosition::Right,
        }
    }
}

impl Config {
    /// Returns the XDG config file path for this application.
    fn config_path() -> Option<PathBuf> {
        dirs::config_dir().map(|d| d.join("kde-second-screen").join("config.json"))
    }

    /// Load config from XDG config dir. Falls back to `Default` on any error.
    pub fn load() -> Self {
        let path = match Self::config_path() {
            Some(p) => p,
            None => {
                warn!("Could not determine XDG config directory, using defaults");
                return Self::default();
            }
        };

        if !path.exists() {
            info!("No config file at {}, using defaults", path.display());
            return Self::default();
        }

        match std::fs::read_to_string(&path) {
            Ok(contents) => match serde_json::from_str::<Config>(&contents) {
                Ok(config) => {
                    info!("Loaded config from {}", path.display());
                    config
                }
                Err(e) => {
                    warn!(
                        "Config file {} is corrupt ({}), using defaults",
                        path.display(),
                        e
                    );
                    Self::default()
                }
            },
            Err(e) => {
                warn!(
                    "Failed to read config file {} ({}), using defaults",
                    path.display(),
                    e
                );
                Self::default()
            }
        }
    }

    /// Save config to XDG config dir. Logs warning on failure but never panics.
    pub fn save(&self) {
        let path = match Self::config_path() {
            Some(p) => p,
            None => {
                warn!("Could not determine XDG config directory, config not saved");
                return;
            }
        };

        if let Some(parent) = path.parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                warn!("Failed to create config directory {}: {e}", parent.display());
                return;
            }
        }

        match serde_json::to_string_pretty(self) {
            Ok(json) => {
                if let Err(e) = std::fs::write(&path, json) {
                    warn!("Failed to write config to {}: {e}", path.display());
                } else {
                    info!("Config saved to {}", path.display());
                }
            }
            Err(e) => warn!("Failed to serialize config: {e}"),
        }
    }

    /// Parse preferred resolution into (width, height).
    pub fn resolution_wh(&self) -> (u32, u32) {
        let parts: Vec<&str> = self.preferred_resolution.split('x').collect();
        if parts.len() == 2 {
            let w = parts[0].parse().unwrap_or(1920);
            let h = parts[1].parse().unwrap_or(1080);
            (w, h)
        } else {
            (1920, 1080)
        }
    }

    /// Bitrate in bits per second.
    pub fn bitrate_bps(&self) -> u64 {
        self.bitrate_kbps as u64 * 1000
    }
}

/// Available encoder presets for the settings UI.
pub const ENCODERS: &[&str] = &["libx264", "h264_vaapi", "h264_nvenc"];

/// Available resolution presets.
pub const RESOLUTIONS: &[(&str, u32, u32)] = &[
    ("1280x720", 1280, 720),
    ("1366x768", 1366, 768),
    ("1600x900", 1600, 900),
    ("1920x1080", 1920, 1080),
    ("2560x1440", 2560, 1440),
];
