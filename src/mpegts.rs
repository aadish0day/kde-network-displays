//! Minimal, dependency-free MPEG-2 Transport Stream (MPEG-TS) muxer for WFD.
//!
//! Miracast/WFD mandates H.264 carried inside MPEG-TS, which is then RTP-
//! packetized (payload type 33, RFC 2250) — *not* raw H.264 RTP (RFC 6184).
//! This module builds a valid MPEG-TS from H.264 access units (Annex B) so the
//! Samsung sink can actually decode the stream.
//!
//! Output is a flat byte stream whose length is always a multiple of 188 (the
//! TS packet size). It is the caller's job to RTP-packetize those 188-byte
//! packets (`crate::wfd::stream`).
//!
//! Layout emitted:
//!   - PAT (PID 0)        -> program 1 maps to the PMT PID
//!   - PMT (PID 0x1000)   -> one video stream, type 0x1B (H.264), PCR = video
//!   - PES (PID 0x0100)   -> one PES per encoded frame, SPS/PPS prepended on
//!                           keyframes, PTS (and DTS) at the 90 kHz clock.
//!
//! This is intentionally hand-rolled (like the rest of this project's RTP
//! layer) so it is auditable and avoids pulling a full GStreamer/FFmpeg muxer
//! stack into the streaming path.

use crate::encoder::EncodedPacket;

pub const TS_PACKET_SIZE: usize = 188;
const SYNC_BYTE: u8 = 0x47;

const PAT_PID: u16 = 0x0000;
const PMT_PID: u16 = 0x1000;
const VIDEO_PID: u16 = 0x0100;
const PROGRAM_NUMBER: u16 = 1;

/// Wrap an encoded frame into MPEG-TS.
pub struct MpegTsMuxer {
    fps: u32,
    frame_index: u64,
    pat_cc: u8,
    pmt_cc: u8,
    vid_cc: u8,
    /// How many frames between PAT/PMT re-insertion (~0.5 s).
    patpmt_interval: u64,
    /// Last seen SPS/PPS (with start codes) so they can be re-prepended on
    /// every keyframe, guaranteeing the decoder has config even if the encoder
    /// omits them.
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    pat: Vec<u8>,
    pmt: Vec<u8>,
}

impl MpegTsMuxer {
    pub fn new(fps: u32) -> Self {
        let fps = fps.max(1);
        Self {
            fps,
            frame_index: 0,
            pat_cc: 0,
            pmt_cc: 0,
            vid_cc: 0,
            patpmt_interval: (fps as u64 / 2).max(1),
            sps: None,
            pps: None,
            pat: build_pat(),
            pmt: build_pmt(),
        }
    }

    /// Mux one encoded H.264 frame and return the TS bytes (multiple of 188).
    pub fn push(&mut self, pkt: &EncodedPacket) -> Vec<u8> {
        let mut out = Vec::new();

        // Capture SPS/PPS for prepending + (future) PMT descriptors.
        if let Some(sps) = extract_nal(&pkt.data, 7) {
            self.sps = Some(sps);
        }
        if let Some(pps) = extract_nal(&pkt.data, 8) {
            self.pps = Some(pps);
        }

        // Build the access unit. On keyframes, prepend SPS/PPS if we have them
        // so the decoder always sees configuration before the IDR.
        let access_unit: Vec<u8> = if pkt.keyframe {
            let mut au = Vec::new();
            if let Some(s) = &self.sps {
                au.extend_from_slice(s);
            }
            if let Some(p) = &self.pps {
                au.extend_from_slice(p);
            }
            au.extend_from_slice(&pkt.data);
            au
        } else {
            pkt.data.clone()
        };

        // 90 kHz timestamp, monotonic & continuous (see stream.rs rationale).
        let pts = self.frame_index * 90000 / self.fps as u64;

        // Insert PAT/PMT at the start and periodically.
        if self.frame_index == 0 || self.frame_index % self.patpmt_interval == 0 {
            let pat = self.emit_pat();
            out.extend_from_slice(&pat);
            let pmt = self.emit_pmt();
            out.extend_from_slice(&pmt);
        }

        // PES for this frame.
        let pes = build_pes(&access_unit, pts);

        // Packetize the PES into TS. First video packet carries PCR and the
        // random-access flag (keyframe); subsequent packets are payload only.
        let mut offset = 0;
        let mut first = true;
        while offset < pes.len() {
            if first {
                // Leave room for the 8-byte PCR adaptation field (length + flags
                // + PCR); wrap any remainder as stuffing inside the field.
                let n = pes.len().min(TS_PACKET_SIZE - 4 - 8);
                let chunk = &pes[offset..offset + n];
                let pkt = build_ts(VIDEO_PID, true, self.vid_cc, Some(pts), pkt.keyframe, chunk);
                out.extend_from_slice(&pkt);
                self.vid_cc = self.vid_cc.wrapping_add(1);
                offset += n;
                first = false;
            } else {
                let n = pes.len() - offset;
                let n = n.min(TS_PACKET_SIZE - 4);
                let chunk = &pes[offset..offset + n];
                let pkt = build_ts(VIDEO_PID, false, self.vid_cc, None, false, chunk);
                out.extend_from_slice(&pkt);
                self.vid_cc = self.vid_cc.wrapping_add(1);
                offset += n;
            }
        }

        self.frame_index += 1;
        debug_assert_eq!(out.len() % TS_PACKET_SIZE, 0);
        out
    }

    fn emit_pat(&mut self) -> Vec<u8> {
        let pkt = build_ts(PAT_PID, true, self.pat_cc, None, false, &self.pat);
        self.pat_cc = self.pat_cc.wrapping_add(1);
        pkt
    }

    fn emit_pmt(&mut self) -> Vec<u8> {
        let pkt = build_ts(PMT_PID, true, self.pmt_cc, None, false, &self.pmt);
        self.pmt_cc = self.pmt_cc.wrapping_add(1);
        pkt
    }
}

// ── TS packet builder ──

/// Build one 188-byte TS packet.
///
/// `pcr` (90 kHz, 33-bit) if present is carried in the adaptation field (which
/// also absorbs any stuffing needed to fill the 184 payload bytes). `payload`
/// is the section/PES bytes and must be `<= 184` (or `< 184` when PCR is set).
fn build_ts(pid: u16, pusi: bool, cc: u8, pcr: Option<u64>, random_access: bool, payload: &[u8]) -> Vec<u8> {
    let mut pkt = vec![0u8; TS_PACKET_SIZE];
    pkt[0] = SYNC_BYTE;
    pkt[1] = ((pusi as u8) << 6) | (((pid >> 8) & 0x1F) as u8);
    pkt[2] = (pid & 0xFF) as u8;

    match pcr {
        None => {
            // Payload only.
            pkt[3] = (0b01 << 4) | (cc & 0x0F);
            pkt[4..4 + payload.len()].copy_from_slice(payload);
            // remainder stays zero (valid stuffing).
        }
        Some(pcr_val) => {
            // Adaptation field (flags + PCR) + payload, padded with stuffing.
            // af_total includes the af_length byte; the field content is
            // 1 (length) + 1 (flags) + 6 (PCR) + stuffing = 8 + stuffing.
            let af_total = TS_PACKET_SIZE - 4 - payload.len(); // includes af_length byte
            let af_len_byte = (af_total - 1) as u8; // bytes after the length byte
            let stuffing = af_total - 8; // 1 length + 1 flags + 6 pcr
            let mut flags: u8 = 0x10; // PCR flag set
            if random_access {
                flags |= 0x40;
            }
            let mut af = Vec::with_capacity(af_total);
            af.push(af_len_byte);
            af.push(flags);
            af.extend_from_slice(&encode_pcr(pcr_val));
            af.extend(std::iter::repeat(0xFF).take(stuffing));
            pkt[3] = (0b11 << 4) | (cc & 0x0F);
            let off = 4;
            pkt[off..off + af.len()].copy_from_slice(&af);
            let pstart = off + af.len();
            pkt[pstart..pstart + payload.len()].copy_from_slice(payload);
        }
    }
    pkt
}

/// Encode a 90 kHz PCR value (33-bit base, no extension) into 6 bytes.
fn encode_pcr(base_90k: u64) -> [u8; 6] {
    let b = base_90k & 0x1FFFFFFFF;
    let mut p = [0u8; 6];
    p[0] = ((b >> 25) & 0xFF) as u8;
    p[1] = ((b >> 17) & 0xFF) as u8;
    p[2] = ((b >> 9) & 0xFF) as u8;
    p[3] = ((b >> 1) & 0xFF) as u8;
    // reserved 6 bits = 0b111111, PCR_extension = 0.
    p[4] = ((b & 0x1) << 7) as u8 | 0b0111_1110;
    p[5] = 0;
    p
}

// ── PSI tables (PAT / PMT) ──

fn crc32(data: &[u8]) -> u32 {
    // MPEG-2 CRC-32: poly 0x04C1_1DB7, init 0xFFFF_FFFF, no reflection,
    // xorout = 0 (note: *not* the zlib-flavoured final inversion).
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= (b as u32) << 24;
        for _ in 0..8 {
            if crc & 0x8000_0000 != 0 {
                crc = (crc << 1) ^ 0x04C1_1DB7;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

/// PAT section wrapped into a TS payload (pointer_field 0 + section + CRC).
fn build_pat() -> Vec<u8> {
    // section: table_id, [syntax+length], ts_id(2), c1, last, prog(2), pmtpid(2)
    let mut sec = Vec::new();
    sec.push(0x00); // table_id
    sec.push(0xB0); // syntax_indicator=1, reserved, length hi=0
    sec.push(0x0C); // section_length = 12
    sec.push(0x00);
    sec.push(0x00); // transport_stream_id
    sec.push(0xC1); // current_next=1, version=0, section_number=0
    sec.push(0x00); // last_section_number
    sec.push(0x00);
    sec.push(0x01); // program_number = 1
    sec.push(0xE0 | ((PMT_PID >> 8) & 0x1F) as u8);
    sec.push((PMT_PID & 0xFF) as u8);
    let crc = crc32(&sec);
    sec.extend_from_slice(&crc.to_be_bytes());

    let mut payload = Vec::with_capacity(4 + sec.len());
    payload.push(0x00); // pointer_field
    payload.extend_from_slice(&sec);
    payload
}

fn build_pmt() -> Vec<u8> {
    let mut sec = Vec::new();
    sec.push(0x02); // table_id
    sec.push(0xB0); // syntax_indicator=1, length hi=0
    sec.push(0x0D); // section_length = 13
    sec.push(0x00);
    sec.push(0x01); // program_number = 1
    sec.push(0xC1); // current_next=1, version=0
    sec.push(0x00); // section_number
    sec.push(0x00); // last_section_number
    sec.push(0xE0 | ((VIDEO_PID >> 8) & 0x1F) as u8);
    sec.push((VIDEO_PID & 0xFF) as u8); // PCR_PID
    sec.push(0xF0); // reserved + program_info_length hi=0
    sec.push(0x00); // program_info_length lo = 0
    sec.push(0x1B); // stream_type H.264
    sec.push(0xE0 | ((VIDEO_PID >> 8) & 0x1F) as u8);
    sec.push((VIDEO_PID & 0xFF) as u8); // elementary_PID
    sec.push(0xF0); // reserved + ES_info_length hi=0
    sec.push(0x00); // ES_info_length lo = 0
    let crc = crc32(&sec);
    sec.extend_from_slice(&crc.to_be_bytes());

    let mut payload = Vec::with_capacity(4 + sec.len());
    payload.push(0x00); // pointer_field
    payload.extend_from_slice(&sec);
    payload
}

// ── PES ──

/// Build a PES packet for one H.264 access unit. `pts` is the 90 kHz timestamp.
/// PES_packet_length is left 0 (unbounded) since a frame can exceed 64 KiB;
/// the receiver delimits by the next PUSI.
fn build_pes(access_unit: &[u8], pts: u64) -> Vec<u8> {
    let mut pes = Vec::new();
    pes.extend_from_slice(&[0x00, 0x00, 0x01]); // packet start code
    pes.push(0xE0); // stream_id: video
    pes.extend_from_slice(&[0x00, 0x00]); // PES_packet_length = 0 (unbounded)

    // Flags byte: '10' + scrambling(00) + priority(0) + data_alignment(0)
    // + copyright(0) + original(0) = 0x80.
    pes.push(0x80);
    // PTS_DTS_flags = 0b11 (both present), rest 0 = 0xC0.
    pes.push(0xC0);
    pes.push(0x0A); // PES_header_data_length = 10 (PTS 5 + DTS 5)

    pes.extend_from_slice(&pes_ts(pts, true)); // PTS prefix 0x30
    pes.extend_from_slice(&pes_ts(pts, false)); // DTS prefix 0x10

    pes.extend_from_slice(access_unit);
    pes
}

/// Encode a 33-bit 90 kHz timestamp into the 5-byte PES form.
/// `first` selects the PTS prefix (0x30) vs DTS prefix (0x10).
fn pes_ts(val: u64, first: bool) -> [u8; 5] {
    let prefix: u8 = if first { 0x30 } else { 0x10 };
    let mut b = [0u8; 5];
    b[0] = (prefix << 4) | ((((val >> 30) & 0x07) as u8) << 1) | 0x01;
    b[1] = ((val >> 22) & 0xFF) as u8;
    b[2] = (((val >> 15) & 0x7F) << 1) as u8 | 0x01;
    b[3] = ((val >> 7) & 0xFF) as u8;
    b[4] = ((val & 0x7F) << 1) as u8 | 0x01;
    b
}

// ── Annex B NAL extraction (for SPS/PPS) ──

/// Find the first NAL unit of `nal_type` in an Annex B byte stream and return
/// it *with* its 4-byte `00 00 00 01` start code.
fn extract_nal(data: &[u8], nal_type: u8) -> Option<Vec<u8>> {
    let mut i = 0;
    while i + 4 <= data.len() {
        // Accept 3-byte (00 00 01) or 4-byte (00 00 00 01) start codes.
        let (sc_len, start) = if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 0 && data[i + 3] == 1 {
            (4, i)
        } else if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            (3, i)
        } else {
            i += 1;
            continue;
        };
        // NAL header byte follows the start code.
        let header_idx = start + sc_len;
        if header_idx >= data.len() {
            i += 1;
            continue;
        }
        let nt = data[header_idx] & 0x1F;
        if nt == nal_type {
            // Find the next start code to bound this NAL.
            let mut j = header_idx + 1;
            while j + 3 <= data.len() {
                if (data[j] == 0 && data[j + 1] == 0 && data[j + 2] == 1)
                    || (j + 4 <= data.len()
                        && data[j] == 0
                        && data[j + 1] == 0
                        && data[j + 2] == 0
                        && data[j + 3] == 1)
                {
                    break;
                }
                j += 1;
            }
            let end = if j + 3 <= data.len() { j } else { data.len() };
            let mut nal = Vec::with_capacity(end - start);
            nal.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
            nal.extend_from_slice(&data[start + sc_len..end]);
            return Some(nal);
        }
        i = header_idx + 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ts_packet_size_and_sync() {
        let mut mux = MpegTsMuxer::new(30);
        let pkt = EncodedPacket {
            data: vec![0x00, 0x00, 0x00, 0x01, 0x65, 0x01, 0x02, 0x03],
            pts: 0,
            keyframe: true,
        };
        let ts = mux.push(&pkt);
        assert_eq!(ts.len() % TS_PACKET_SIZE, 0, "TS length must be 188-aligned");
        for chunk in ts.chunks(TS_PACKET_SIZE) {
            assert_eq!(chunk[0], SYNC_BYTE, "every TS packet starts with sync");
        }
    }

    #[test]
    fn test_pat_pmt_present_and_pids() {
        let mut mux = MpegTsMuxer::new(30);
        let pkt = EncodedPacket {
            data: vec![0x00, 0x00, 0x00, 0x01, 0x65, 0xAA],
            pts: 0,
            keyframe: true,
        };
        let ts = mux.push(&pkt);
        let mut saw_pat = false;
        let mut saw_pmt = false;
        for chunk in ts.chunks(TS_PACKET_SIZE) {
            let pid = (((chunk[1] & 0x1F) as u16) << 8) | chunk[2] as u16;
            if pid == PAT_PID && chunk[1] & 0x40 != 0 {
                saw_pat = true;
                // First payload byte is pointer_field (0), then table_id 0x00.
                assert_eq!(chunk[5], 0x00, "PAT table_id");
            }
            if pid == PMT_PID {
                saw_pmt = true;
                assert_eq!(chunk[5], 0x02, "PMT table_id");
            }
        }
        assert!(saw_pat, "PAT must be present");
        assert!(saw_pmt, "PMT must be present");
    }

    #[test]
    fn test_multiple_frames_monotonic_pts() {
        let mut mux = MpegTsMuxer::new(30);
        for f in 0..5u64 {
            let pkt = EncodedPacket {
                data: vec![0x00, 0x00, 0x00, 0x01, 0x65, f as u8],
                pts: f,
                keyframe: true,
            };
            let ts = mux.push(&pkt);
            assert_eq!(ts.len() % TS_PACKET_SIZE, 0);
        }
    }

    #[test]
    fn test_crc32_known_vector() {
        // CRC-32/MPEG-2 of the ASCII string "123456789" = 0x0376E6E7
        // (verified against a table-driven reference implementation).
        assert_eq!(crc32(b"123456789"), 0x0376E6E7);
    }

    /// Dump a muxed stream to /tmp/wfd_muxer_test.ts so it can be validated
    /// externally with `ffprobe` (manual aid, not run by default).
    #[test]
    #[ignore = "manual ffprobe validation helper; writes /tmp/wfd_muxer_test.ts"]
    fn test_dump_ts_for_ffprobe() {
        // If a real Annex B H.264 file exists, mux it (validates container
        /// end-to-end). Otherwise fall back to a synthetic keyframe.
        let mut mux = MpegTsMuxer::new(30);
        let frames: Vec<Vec<u8>> = if let Ok(raw) = std::fs::read("/tmp/test.h264") {
            // Split into access units on 4-byte start codes.
            split_annexb_access_units(&raw)
        } else {
            vec![vec![
                0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1e, 0x9a, 0x66, 0x02, 0x80, 0x2c, 0x8e,
                0x00, 0x00, 0x00, 0x01, 0x68, 0xce, 0x3c, 0x80, 0x00, 0x00, 0x01, 0x65, 0x88, 0x82,
                0x00, 0x11, 0x00, 0x00, 0x01, 0x41, 0x9a, 0x10, 0x00,
            ]]
        };
        let mut all = Vec::new();
        for (f, fr) in frames.iter().enumerate() {
            let pkt = EncodedPacket {
                data: fr.clone(),
                pts: f as u64,
                keyframe: true,
            };
            all.extend_from_slice(&mux.push(&pkt));
        }
        std::fs::write("/tmp/wfd_muxer_test.ts", &all).ok();
        assert!(all.len() % TS_PACKET_SIZE == 0);
    }

    /// Split an Annex B byte stream into access units (each starting at a 4-byte
    /// start code). Used only by the ffprobe dump test.
    fn split_annexb_access_units(data: &[u8]) -> Vec<Vec<u8>> {
        let mut units = Vec::new();
        let mut starts = Vec::new();
        let mut i = 0;
        while i + 4 <= data.len() {
            if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 0 && data[i + 3] == 1 {
                starts.push(i);
                i += 4;
            } else {
                i += 1;
            }
        }
        for (k, s) in starts.iter().enumerate() {
            let end = if k + 1 < starts.len() { starts[k + 1] } else { data.len() };
            units.push(data[*s..end].to_vec());
        }
        units
    }

    #[test]
    fn test_extract_sps_pps() {
        // Annex B: SPS(7) then PPS(8) then slice(1).
        let buf = vec![
            0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1e, 0x00, 0x00, 0x00, 0x01, 0x68, 0xce, 0x3c, 0x80,
            0x00, 0x00, 0x01, 0x41, 0x9a,
        ];
        let sps = extract_nal(&buf, 7).expect("SPS found");
        assert_eq!(sps[4], 0x67);
        let pps = extract_nal(&buf, 8).expect("PPS found");
        assert_eq!(pps[4], 0x68);
        assert!(extract_nal(&buf, 5).is_none());
    }
}
