#![allow(dead_code)]

pub mod params;
pub mod rtsp;
pub mod stream;

// ── Resolution tables (CEA, VESA, HH) ──

#[derive(Debug, Clone, Copy)]
pub struct Resolution {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub interlaced: bool,
}

const CEA: &[Resolution] = &[
    Resolution { width: 640, height: 480, fps: 60, interlaced: false },
    Resolution { width: 720, height: 480, fps: 60, interlaced: false },
    Resolution { width: 720, height: 480, fps: 60, interlaced: true },
    Resolution { width: 720, height: 576, fps: 50, interlaced: false },
    Resolution { width: 720, height: 576, fps: 50, interlaced: true },
    Resolution { width: 1280, height: 720, fps: 30, interlaced: false },
    Resolution { width: 1280, height: 720, fps: 60, interlaced: false },
    Resolution { width: 1920, height: 1080, fps: 30, interlaced: false },
    Resolution { width: 1920, height: 1080, fps: 60, interlaced: false },
    Resolution { width: 1920, height: 1080, fps: 60, interlaced: true },
    Resolution { width: 1280, height: 720, fps: 25, interlaced: false },
    Resolution { width: 1280, height: 720, fps: 50, interlaced: false },
    Resolution { width: 1920, height: 1080, fps: 25, interlaced: false },
    Resolution { width: 1920, height: 1080, fps: 50, interlaced: false },
    Resolution { width: 1920, height: 1080, fps: 50, interlaced: true },
    Resolution { width: 1280, height: 720, fps: 24, interlaced: false },
    Resolution { width: 1920, height: 1080, fps: 25, interlaced: false },
    Resolution { width: 3840, height: 2160, fps: 24, interlaced: false },
    Resolution { width: 3840, height: 2160, fps: 25, interlaced: false },
    Resolution { width: 3840, height: 2160, fps: 30, interlaced: false },
    Resolution { width: 3840, height: 2160, fps: 50, interlaced: false },
    Resolution { width: 3840, height: 2160, fps: 60, interlaced: false },
    Resolution { width: 4096, height: 2160, fps: 24, interlaced: false },
    Resolution { width: 4096, height: 2160, fps: 25, interlaced: false },
    Resolution { width: 4096, height: 2160, fps: 30, interlaced: false },
    Resolution { width: 4096, height: 2160, fps: 50, interlaced: false },
    Resolution { width: 4096, height: 2160, fps: 60, interlaced: false },
];

const VESA: &[Resolution] = &[
    Resolution { width: 800, height: 600, fps: 30, interlaced: false },
    Resolution { width: 800, height: 600, fps: 60, interlaced: false },
    Resolution { width: 1024, height: 768, fps: 30, interlaced: false },
    Resolution { width: 1024, height: 768, fps: 60, interlaced: false },
    Resolution { width: 1152, height: 864, fps: 30, interlaced: false },
    Resolution { width: 1152, height: 864, fps: 60, interlaced: false },
    Resolution { width: 1280, height: 768, fps: 30, interlaced: false },
    Resolution { width: 1280, height: 768, fps: 60, interlaced: false },
    Resolution { width: 1280, height: 800, fps: 30, interlaced: false },
    Resolution { width: 1280, height: 800, fps: 60, interlaced: false },
    Resolution { width: 1360, height: 768, fps: 30, interlaced: false },
    Resolution { width: 1360, height: 768, fps: 60, interlaced: false },
    Resolution { width: 1366, height: 768, fps: 30, interlaced: false },
    Resolution { width: 1366, height: 768, fps: 60, interlaced: false },
    Resolution { width: 1280, height: 1024, fps: 30, interlaced: false },
    Resolution { width: 1280, height: 1024, fps: 60, interlaced: false },
    Resolution { width: 1400, height: 1050, fps: 30, interlaced: false },
    Resolution { width: 1400, height: 1050, fps: 60, interlaced: false },
    Resolution { width: 1440, height: 900, fps: 30, interlaced: false },
    Resolution { width: 1440, height: 900, fps: 60, interlaced: false },
    Resolution { width: 1600, height: 900, fps: 30, interlaced: false },
    Resolution { width: 1600, height: 900, fps: 60, interlaced: false },
    Resolution { width: 1600, height: 1200, fps: 30, interlaced: false },
    Resolution { width: 1600, height: 1200, fps: 60, interlaced: false },
    Resolution { width: 1680, height: 1050, fps: 30, interlaced: false },
    Resolution { width: 1680, height: 1050, fps: 60, interlaced: false },
    Resolution { width: 1920, height: 1200, fps: 30, interlaced: false },
    Resolution { width: 2560, height: 1440, fps: 30, interlaced: false },
    Resolution { width: 2560, height: 1440, fps: 60, interlaced: false },
    Resolution { width: 2560, height: 1600, fps: 30, interlaced: false },
    Resolution { width: 2560, height: 1600, fps: 60, interlaced: false },
];

const HH: &[Resolution] = &[
    Resolution { width: 800, height: 480, fps: 30, interlaced: false },
    Resolution { width: 800, height: 480, fps: 60, interlaced: false },
    Resolution { width: 854, height: 480, fps: 30, interlaced: false },
    Resolution { width: 854, height: 480, fps: 60, interlaced: false },
    Resolution { width: 864, height: 480, fps: 30, interlaced: false },
    Resolution { width: 864, height: 480, fps: 60, interlaced: false },
    Resolution { width: 640, height: 360, fps: 30, interlaced: false },
    Resolution { width: 640, height: 360, fps: 60, interlaced: false },
    Resolution { width: 960, height: 540, fps: 30, interlaced: false },
    Resolution { width: 960, height: 540, fps: 60, interlaced: false },
    Resolution { width: 848, height: 480, fps: 30, interlaced: false },
    Resolution { width: 848, height: 480, fps: 60, interlaced: false },
];

pub fn lookup_resolution(table: u8, offset: usize) -> Option<&'static Resolution> {
    match table {
        0 => CEA.get(offset),
        1 => HH.get(offset),
        2 => VESA.get(offset),
        _ => None,
    }
}

pub fn resolution_bitpos(table: u8, res: &Resolution) -> Option<u32> {
    let list = match table {
        0 => CEA,
        1 => HH,
        2 => VESA,
        _ => return None,
    };
    for (i, r) in list.iter().enumerate() {
        if r.width == res.width && r.height == res.height && r.fps == res.fps && r.interlaced == res.interlaced {
            return Some(1 << i);
        }
    }
    None
}

// ── H.264 Profile ──

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum H264Profile {
    ConstrainedBaseline = 0x01,
    High = 0x02,
}

// ── Video Codec ──

#[derive(Debug, Clone)]
pub struct VideoCodec {
    pub profile: H264Profile,
    pub level: u8,
    pub latency: u8,
    pub cea_sup: u32,
    pub vesa_sup: u32,
    pub hh_sup: u32,
    pub min_slice_size: u32,
    pub max_slice_num: u16,
    pub frame_skipping: bool,
}

impl VideoCodec {
    pub fn max_bitrate_kbps(&self) -> u32 {
        let base = match self.level {
            0 => 14000,
            1 => 14000,
            2 => 20000,
            4 => 20000,
            8 => 50000,
            16 => 50000,
            _ => 14000,
        };
        if self.profile == H264Profile::High {
            (base as f64 * 1.25) as u32
        } else {
            base
        }
    }
}

// ── Audio Codec ──

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioCodecType {
    LPCM,
    AAC,
    AC3,
}

#[derive(Debug, Clone)]
pub struct AudioCodec {
    pub codec_type: AudioCodecType,
    pub modes: u32,
}

// ── WFD Parameters (negotiated session) ──

#[derive(Debug, Clone)]
pub struct WfdParams {
    pub primary_rtp_port: u16,
    pub secondary_rtp_port: u16,
    pub video_codecs: Vec<VideoCodec>,
    pub audio_codecs: Vec<AudioCodec>,
    pub selected_codec: Option<VideoCodec>,
    pub selected_resolution: Option<Resolution>,
    pub idr_request_capable: bool,
    /// The `wfd_video_formats` strings we advertised (M3/M4). Used to reject a
    /// sink that tries to impose a format we never offered (a known Samsung
    /// freeze/refusal trigger). Empty means "don't enforce".
    pub advertised_video_formats: Vec<String>,
}

impl Default for WfdParams {
    fn default() -> Self {
        Self {
            primary_rtp_port: 16384,
            secondary_rtp_port: 16385,
            video_codecs: vec![],
            audio_codecs: vec![],
            selected_codec: None,
            selected_resolution: None,
            idr_request_capable: false,
            advertised_video_formats: vec![],
        }
    }
}

impl Resolution {
    pub fn pixels(&self) -> u64 {
        self.width as u64 * self.height as u64
    }
}

/// Pick the highest-resolution progressive-scan format from `codec`'s supported
/// bitmask, preferring CEA > VESA > HH. Returns `None` if nothing found.
pub fn select_best_resolution(codec: &VideoCodec) -> Option<&'static Resolution> {
    let tables: [(u8, &[Resolution], u32); 3] = [
        (0, CEA, codec.cea_sup),
        (2, VESA, codec.vesa_sup),
        (1, HH, codec.hh_sup),
    ];
    let mut best: Option<&'static Resolution> = None;
    for (_id, list, bitmask) in tables {
        for (i, res) in list.iter().enumerate() {
            if (bitmask & (1u32 << i)) != 0 && !res.interlaced {
                match best {
                    Some(cur) => {
                        if res.pixels() > cur.pixels()
                            || (res.pixels() == cur.pixels() && res.fps > cur.fps)
                        {
                            best = Some(res);
                        }
                    }
                    None => best = Some(res),
                }
            }
        }
    }
    best
}

// ── RTP constants ──

pub const RTP_AVP_PAYLOAD_MP2T: u8 = 33;
pub const RTP_AVP_PAYLOAD_H264: u8 = 96;

// ── WFD Protocol Constants ──

/// Default RTSP control port per WFD specification.
pub const WFD_DEFAULT_RTSP_PORT: u16 = 7236;

/// WFD OUI for P2P beacon/probe frames (Wi-Fi Alliance, 00:1A:11).
/// Note: `crate::wfd_ie::WFD_OUI` is the one actually used to build the IE; this
/// duplicate is kept only for reference and kept in sync.
pub const WFD_OUI: [u8; 3] = [0x00, 0x1A, 0x11];

/// WFD OUI Type for WFD Information Element.
pub const WFD_OUI_TYPE: u8 = 0x0A;

/// Audio codec bitmask: no audio support.
/// Used in negotiation when audio is not implemented.
pub const WFD_AUDIO_NONE: u32 = 0x00000000;

/// Audio codec bitmask: LPCM 48kHz stereo (mandatory baseline).
pub const WFD_AUDIO_LPCM_48K: u32 = 0x00000001;

/// Audio codec bitmask: LPCM 44.1kHz stereo.
pub const WFD_AUDIO_LPCM_44K: u32 = 0x00000002;
