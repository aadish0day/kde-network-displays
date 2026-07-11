#[derive(Debug, Clone)]
pub struct StreamConfig {
    pub port: u16,
    pub wfd_port: u16,
    pub rtp_port: u16,
    pub use_wfd: bool,
    pub sink_addr: String,
    pub bitrate: u64,
    pub width: u32,
    pub height: u32,
    pub framerate: u32,
    pub encoder: String,
    pub output_name: Option<String>,
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            port: 8888,
            wfd_port: 7236,
            rtp_port: 16384,
            use_wfd: false,
            sink_addr: "0.0.0.0".into(),
            bitrate: 5_000_000,
            width: 1920,
            height: 1080,
            framerate: 60,
            encoder: "libx264".into(),
            output_name: None,
        }
    }
}

pub type Config = StreamConfig;

pub const RESOLUTIONS: &[(u32, u32, &str)] = &[
    (1280, 720, "720p"),
    (1366, 768, "768p"),
    (1600, 900, "900p"),
    (1920, 1080, "1080p"),
    (2560, 1440, "1440p"),
];

pub const ENCODERS: &[&str] = &[
    "libx264",
    "h264_vaapi",
    "h264_nvenc",
    "h264_amf",
];
