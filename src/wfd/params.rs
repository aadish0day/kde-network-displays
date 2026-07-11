#![allow(dead_code)]

use crate::wfd::{resolution_bitpos, AudioCodec, AudioCodecType, H264Profile, Resolution, VideoCodec};

const RES_TABLE: [(u8, &str); 3] = [(0, "00"), (2, "02"), (1, "01")];

/// Parse a `wfd_video_formats` value from sink's M3 response.
/// Format: `native preferred_display_mode codec1,codec2,...`
pub fn parse_video_formats(val: &str) -> Vec<VideoCodec> {
    let mut codecs = Vec::new();
    let parts: Vec<&str> = val.splitn(3, ' ').collect();
    if parts.len() < 3 {
        return codecs;
    }
    let native = u16::from_str_radix(parts[0], 16).unwrap_or(0);
    let codec_strs = parts[2].split(',');
    for s in codec_strs {
        let s = s.trim();
        if s.is_empty() || s == "none" {
            continue;
        }
        if let Some(c) = parse_codec_desc(s, native) {
            codecs.push(c);
        }
    }
    codecs
}

fn parse_codec_desc(desc: &str, _native: u16) -> Option<VideoCodec> {
    let tokens: Vec<&str> = desc.splitn(11, ' ').collect();
    if tokens.len() < 9 {
        return None;
    }

    let profile_val = u8::from_str_radix(tokens[0], 16).ok()?;
    let profile = if profile_val & 0x02 != 0 {
        H264Profile::High
    } else {
        H264Profile::ConstrainedBaseline
    };

    let level = u8::from_str_radix(tokens[1], 16).ok()?;
    let cea_sup = u32::from_str_radix(tokens[2], 16).ok()?;
    let vesa_sup = u32::from_str_radix(tokens[3], 16).ok()?;
    let hh_sup = u32::from_str_radix(tokens[4], 16).ok()?;
    let latency = u8::from_str_radix(tokens[5], 16).unwrap_or(0);
    let min_slice_size = u32::from_str_radix(tokens[6], 16).unwrap_or(0);
    let slice_enc = u32::from_str_radix(tokens[7], 16).unwrap_or(0);
    let max_slice_num = ((slice_enc & 0x1ff) + 1) as u16;
    let frc = u8::from_str_radix(tokens[8], 16).unwrap_or(0);

    Some(VideoCodec {
        profile,
        level,
        latency,
        cea_sup,
        vesa_sup,
        hh_sup,
        min_slice_size,
        max_slice_num,
        frame_skipping: (frc & 0x01) != 0,
    })
}

/// Build a `wfd_video_formats` string for the SET_PARAMETER (M4) response.
pub fn format_video_formats(codec: &VideoCodec, resolution: &Resolution) -> String {
    let native_table = find_native_table(resolution);
    let native_code = (native_table as u16) | ((find_resolution_offset(resolution).unwrap_or(0) as u16) << 3);

    let cea = resolution_bitpos(0, resolution).unwrap_or(codec.cea_sup);
    let vesa = resolution_bitpos(2, resolution).unwrap_or(codec.vesa_sup);
    let hh = resolution_bitpos(1, resolution).unwrap_or(codec.hh_sup);

    let slice_enc = ((codec.max_slice_num as u32 - 1) & 0x1ff) | (0 << 10);
    let frc = if codec.frame_skipping { 0x01 } else { 0x00 };

    format!(
        "{:02x} 00 {:02x} {:02x} {:08x} {:08x} {:08x} {:02x} {:04x} {:04x} {:02x} none none",
        native_code,
        codec.profile as u8,
        codec.level,
        cea,
        vesa,
        hh,
        codec.latency,
        codec.min_slice_size,
        slice_enc,
        frc,
    )
}

/// Parse `wfd_audio_codecs` value.
pub fn parse_audio_codecs(val: &str) -> Vec<AudioCodec> {
    let mut codecs = Vec::new();
    if val == "none" {
        return codecs;
    }
    for s in val.split(',') {
        let s = s.trim();
        if s.is_empty() {
            continue;
        }
        if let Some(c) = parse_audio_desc(s) {
            codecs.push(c);
        }
    }
    codecs
}

fn parse_audio_desc(desc: &str) -> Option<AudioCodec> {
    let parts: Vec<&str> = desc.splitn(3, ' ').collect();
    if parts.len() < 2 {
        return None;
    }
    let type_val = u8::from_str_radix(parts[0], 16).ok()?;
    let modes = u32::from_str_radix(parts[1], 16).ok()?;
    let codec_type = match type_val {
        0 => AudioCodecType::LPCM,
        1 => AudioCodecType::AAC,
        2 => AudioCodecType::AC3,
        _ => return None,
    };
    Some(AudioCodec { codec_type, modes })
}

/// Format audio codec descriptor for SET_PARAMETER.
pub fn format_audio_codec(codec: &AudioCodec) -> String {
    let type_val = match codec.codec_type {
        AudioCodecType::LPCM => 0u8,
        AudioCodecType::AAC => 1,
        AudioCodecType::AC3 => 2,
    };
    format!("{:02x} {:08x}", type_val, codec.modes)
}

/// Parse `wfd_client_rtp_ports` value.
pub fn parse_rtp_ports(val: &str) -> Option<(u16, u16)> {
    let parts: Vec<&str> = val.split(' ').collect();
    if parts.len() < 4 {
        return None;
    }
    if parts[0] != "RTP/AVP/UDP;unicast" {
        return None;
    }
    if parts[3] != "mode=play" {
        return None;
    }
    let primary = parts[1].parse::<u16>().ok()?;
    let secondary = parts[2].parse::<u16>().ok()?;
    let secondary = if secondary == 0 || secondary == primary {
        primary + 1
    } else {
        secondary
    };
    Some((primary, secondary))
}

pub fn format_rtp_ports(primary: u16, secondary: u16) -> String {
    format!("RTP/AVP/UDP;unicast {} {} mode=play", primary, secondary)
}

/// Build the M3 query body (what we request from the sink).
///
/// We explicitly query audio, video, UIBC and content-protection so the sink
/// reports its real capabilities. Note we deliberately do NOT request
/// `wfd_display_edid` — it's large, irrelevant for an extended virtual monitor,
/// and some sinks choke on it.
pub fn m3_query_body() -> &'static str {
    "wfd_client_rtp_ports\r\n\
     wfd_audio_codecs\r\n\
     wfd_video_formats\r\n\
     wfd_uibc_capability\r\n\
     wfd_content_protection\r\n\
     wfd_idr_request_capability\r\n"
}

/// Build the source's default video-format capability string advertised in M4.
///
/// This is intentionally conservative and known-compatible with Samsung sinks:
/// H.264 Constrained Baseline Profile (CBP), level 3.1/3.2, native 1920x1080,
/// supporting CEA 1280x720p30/p60 and 1920x1080p30. We bias toward 1080p30 to
/// match the tablet's actual panel while staying inside a bitrate the encoder
/// and a P2P link can realistically sustain.
pub fn default_source_video_formats() -> String {
    // CBP profile (0x01), level 3.2 (0x20 in this implementation's level map),
    // CEA bitmask covering 720p30 (bit 5) and 1080p30 (bit 7).
    let codec = VideoCodec {
        profile: crate::wfd::H264Profile::ConstrainedBaseline,
        level: 0x20,
        latency: 0,
        cea_sup: 0x000000A0,
        vesa_sup: 0,
        hh_sup: 0,
        min_slice_size: 0,
        max_slice_num: 1,
        frame_skipping: true,
    };
    let res = Resolution {
        width: 1920,
        height: 1080,
        fps: 30,
        interlaced: false,
    };
    format_video_formats(&codec, &res)
}

/// The source's explicit "no audio" advertisement. Some sinks treat a *missing*
/// audio line as malformed rather than "no audio", so we always send a valid
/// line. This app does not forward audio to the tablet.
pub fn none_audio_codecs() -> &'static str {
    "none"
}

/// The source's explicit UIBC (input back-channel) capability: unsupported.
/// This app only streams *out* to the tablet; it does not forward touch/pen
/// input from the tablet back to the laptop. Implementing UIBC would be a
/// separate, much larger feature and is intentionally out of scope here.
pub fn unsupported_uibc() -> &'static str {
    "input_category=none"
}

/// The source does not support HDCP / WFD content protection.
pub fn no_content_protection() -> &'static str {
    "none"
}

fn find_native_table(res: &Resolution) -> u8 {
    for &(table, _) in &RES_TABLE {
        if resolution_bitpos(table, res).is_some() {
            return table;
        }
    }
    0
}

fn find_resolution_offset(res: &Resolution) -> Option<usize> {
    for &(table, _) in &RES_TABLE {
        if let Some(_) = resolution_bitpos(table, res) {
            let list = match table {
                0 => super::CEA,
                2 => super::VESA,
                1 => super::HH,
                _ => return None,
            };
            for (i, r) in list.iter().enumerate() {
                if r.width == res.width && r.height == res.height && r.fps == res.fps {
                    return Some(i);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wfd::H264Profile;

    #[test]
    fn test_video_formats_parse_bitmask() {
        // CBP (profile byte 0x01), level 0x10, CEA bits for 720p30 (bit5=0x20)
        // and 1080p30 (bit7=0x80) => 0x000000A0.
        let s = "00 00 01 10 000000A0 00000000 00000000 00 0000 0000 00 none none";
        let codecs = parse_video_formats(s);
        assert_eq!(codecs.len(), 1);
        let c = &codecs[0];
        assert_eq!(c.profile, H264Profile::ConstrainedBaseline);
        assert_eq!(c.level, 0x10);
        assert_eq!(c.cea_sup, 0x000000A0);
        assert_eq!(c.vesa_sup, 0);
        assert_eq!(c.hh_sup, 0);
    }

    #[test]
    fn test_video_formats_roundtrip() {
        let res = Resolution { width: 1920, height: 1080, fps: 30, interlaced: false };
        let codec = VideoCodec {
            profile: H264Profile::ConstrainedBaseline,
            level: 0x20,
            latency: 0,
            cea_sup: 0,
            vesa_sup: 0,
            hh_sup: 0,
            min_slice_size: 0,
            max_slice_num: 1,
            frame_skipping: true,
        };
        let s = format_video_formats(&codec, &res);
        let parsed = parse_video_formats(&s);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].profile, H264Profile::ConstrainedBaseline);
        // `format_video_formats` derives the CEA bitmask from the resolution
        // (1080p30 -> bit 7 = 0x80), overriding the codec's superset.
        assert_eq!(parsed[0].cea_sup, 0x00000080);
        assert_eq!(parsed[0].vesa_sup, 0);
        assert_eq!(parsed[0].hh_sup, 0);
    }

    #[test]
    fn test_audio_none_parse() {
        // Explicit "none" must parse to an empty codec list (no panic).
        let codecs = parse_audio_codecs("none");
        assert!(codecs.is_empty());
        let codecs = parse_audio_codecs("");
        assert!(codecs.is_empty());
    }

    #[test]
    fn test_rtp_ports_roundtrip() {
        let s = format_rtp_ports(16384, 16385);
        let (p, s2) = parse_rtp_ports(&s).unwrap();
        assert_eq!(p, 16384);
        assert_eq!(s2, 16385);
    }
}
