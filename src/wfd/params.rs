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
pub fn m3_query_body() -> &'static str {
    "wfd_client_rtp_ports\r\n\
     wfd_audio_codecs\r\n\
     wfd_video_formats\r\n\
     wfd_display_edid\r\n\
     wfd_idr_request_capability\r\n"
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
