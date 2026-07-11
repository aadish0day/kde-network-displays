use ffmpeg_next::codec;
use ffmpeg_next::format::Pixel;
use ffmpeg_next::software::scaling::context::Context as Scaler;
use ffmpeg_next::software::scaling::flag::Flags as ScalerFlags;
use ffmpeg_next::util::frame::video::Video;
use ffmpeg_next::Dictionary;
use ffmpeg_next::{self as ffmpeg, Error};
use tracing::{error, info};

use crate::capture::CapturedFrame;

pub struct EncodedPacket {
    pub data: Vec<u8>,
    pub pts: u64,
    pub keyframe: bool,
}

pub struct Encoder {
    enc: codec::encoder::Video,
    scaler: Scaler,
    output_width: u32,
    output_height: u32,
    frame_count: i64,
}

impl Encoder {
    pub fn new(
        width: u32,
        height: u32,
        bitrate: u64,
        framerate: u32,
        encoder_name: &str,
        negotiated_profile: Option<&str>,
    ) -> anyhow::Result<Self> {
        ffmpeg::init()?;

        let codec = codec::encoder::find_by_name(encoder_name)
            .or_else(|| codec::encoder::find_by_name("libx264"))
            .ok_or_else(|| anyhow::anyhow!("No usable H.264 encoder found"))?;

        let codec_name = codec.name();
        info!("Using encoder: {codec_name}");

        let mut vid = codec::Context::new().encoder().video()?;
        vid.set_width(width);
        vid.set_height(height);
        vid.set_format(Pixel::YUV420P);
        vid.set_gop(framerate); // 1-second GOP
        vid.set_bit_rate(bitrate as usize);
        vid.set_max_bit_rate((bitrate as f64 * 1.2) as usize);
        vid.set_time_base((1, framerate as i32 * 1000));
        vid.set_frame_rate(Some((framerate as i32, 1)));

        // Use negotiated profile if provided, otherwise default to baseline
        let profile_str = negotiated_profile.unwrap_or("baseline");

        let mut opts = Dictionary::new();

        if encoder_name.starts_with("h264_vaapi") {
            opts.set("rc_mode", "CBR");
            opts.set("async_depth", "1");
        } else if encoder_name.starts_with("h264_nvenc") {
            opts.set("preset", "llhp");
            opts.set("tune", "ull");
            opts.set("zerolatency", "1");
            opts.set("rc", "cbr");
            opts.set("b_ref_mode", "0");
            opts.set("profile", profile_str);
        } else {
            opts.set("preset", "ultrafast");
            opts.set("tune", "zerolatency");
            opts.set("profile", profile_str);
            opts.set("g", &framerate.to_string());
            opts.set("qmin", "10");
            opts.set("qmax", "50");
        }

        let enc = vid.open_as_with(codec, opts).map_err(|e| {
            error!("Encoder open failed: {e}");
            e
        })?;

        let scaler = Scaler::get(
            Pixel::BGRZ,
            width,
            height,
            Pixel::YUV420P,
            width,
            height,
            ScalerFlags::BILINEAR,
        )
        .map_err(|e| {
            error!("Scaler init failed (BGRZ→YUV420P): {e}");
            e
        })?;

        Ok(Self {
            enc,
            scaler,
            output_width: width,
            output_height: height,
            frame_count: 0,
        })
    }

    /// Create encoder with automatic fallback to software x264.
    pub fn new_with_fallback(
        width: u32,
        height: u32,
        bitrate: u64,
        framerate: u32,
        encoder_name: &str,
        negotiated_profile: Option<&str>,
    ) -> anyhow::Result<Self> {
        match Self::new(width, height, bitrate, framerate, encoder_name, negotiated_profile) {
            Ok(enc) => Ok(enc),
            Err(e) if encoder_name != "libx264" => {
                tracing::warn!(
                    "Hardware encoder '{encoder_name}' failed ({e:#}), falling back to libx264"
                );
                Self::new(width, height, bitrate, framerate, "libx264", negotiated_profile)
            }
            Err(e) => Err(e),
        }
    }

    pub fn encode(&mut self, frame: &CapturedFrame) -> anyhow::Result<Option<EncodedPacket>> {
        let mut src = Video::new(Pixel::BGRZ, self.output_width, self.output_height);
        src.data_mut(0).copy_from_slice(&frame.data);

        let mut yuv = Video::new(Pixel::YUV420P, self.output_width, self.output_height);
        self.scaler.run(&src, &mut yuv)?;

        yuv.set_pts(Some(self.frame_count));
        self.frame_count += 1;

        loop {
            match self.enc.send_frame(&yuv) {
                Ok(()) => break,
                Err(Error::Other {
                    errno: ffmpeg::error::EAGAIN,
                }) => {
                    if let Some(pkt) = self.drain_one()? {
                        return Ok(Some(pkt));
                    }
                    continue;
                }
                Err(e) => {
                    error!("send_frame: {e}");
                    return Ok(None);
                }
            }
        }

        self.drain_one()
    }

    fn drain_one(&mut self) -> anyhow::Result<Option<EncodedPacket>> {
        let mut packet = codec::packet::Packet::empty();
        match self.enc.receive_packet(&mut packet) {
            Ok(()) => {
                let data = packet.data().unwrap_or(&[]).to_vec();
                let pts = packet.pts().unwrap_or(0) as u64;
                let keyframe = packet.is_key();
                Ok(Some(EncodedPacket { data, pts, keyframe }))
            }
            Err(Error::Eof) | Err(Error::Other { .. }) => Ok(None),
            Err(e) => {
                error!("receive_packet: {e}");
                Ok(None)
            }
        }
    }

    #[allow(dead_code)]
    pub fn flush(&mut self) -> anyhow::Result<Vec<u8>> {

        self.enc.send_eof()?;
        let mut result = Vec::new();
        let mut packet = codec::packet::Packet::empty();
        loop {
            match self.enc.receive_packet(&mut packet) {
                Ok(()) => {
                    result.extend_from_slice(packet.data().unwrap_or(&[]));
                    packet = codec::packet::Packet::empty();
                }
                Err(Error::Eof) | Err(Error::Other { .. }) => break,
                Err(e) => {
                    error!("flush receive_packet: {e}");
                    break;
                }
            }
        }
        Ok(result)
    }
}

// Safety: Encoder is only used from one thread at a time.
// The underlying FFmpeg contexts are just pointer handles and are
// safe to move between threads as long as they're not used concurrently.
unsafe impl Send for Encoder {}
unsafe impl Sync for Encoder {}
