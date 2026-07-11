//! RTP/UDP streaming for WFD.
//!
//! Implements **MPEG-TS-over-RTP** (RFC 2250, payload type 33) — the container
//! Miracast/WFD mandates. Each encoded H.264 frame is first muxed into MPEG-TS
//! by [`crate::mpegts::MpegTsMuxer`], and the resulting 188-byte TS packets are
//! wrapped into RTP packets (an integer number of TS packets per RTP packet).
//!
//! Uses a minimal hand-rolled RTP payloader rather than pulling a full WebRTC
//! stack — for one-way RTP-over-UDP this is more auditable and avoids heavy
//! transitive dependencies (DTLS, ICE, SCTP, etc.) that WFD doesn't need.
//!
//! No retransmission: WFD is UDP best-effort. Frames that can't be flushed
//! fast enough are dropped with a logged warning rather than growing an
//! unbounded queue.
//!
//! RTP timestamp continuity:
//! --------------------------
//! Samsung Smart View is known to silently freeze/drop a session when the 90 kHz
//! RTP clock stalls or resets. We therefore derive every RTP timestamp from an
//! internal, strictly-monotonic frame counter advancing at the negotiated
//! framerate (`frame_index * 90000 / fps`), *not* from wall-clock deltas or
//! per-frame encoder PTS, which can jump if a frame is dropped or the encoder
//! hiccups. This guarantees a never-decreasing, gap-free clock regardless of
//! capture/encode jitter. The same monotonic 90 kHz value is used as the TS
//! PCR/PTS so the sink's render clock stays consistent with the RTP clock.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::atomic::AtomicU64;
use std::sync::Mutex;

use tokio::net::UdpSocket;
use tracing::{info, warn};

use crate::encoder::EncodedPacket;
use crate::mpegts::{MpegTsMuxer, TS_PACKET_SIZE};

const RTP_VERSION: u8 = 2;
/// Default MTU budget for one RTP packet (leaving room for IP/UDP headers).
const RTP_MTU: usize = 1400;

/// RTP/MPEG-TS streaming sender.
/// Muxes H.264 into MPEG-TS then wraps 188-byte TS packets into RTP (RFC 2250)
/// and sends over UDP.
pub struct WfdRtpStream {
    socket: UdpSocket,
    seq: AtomicU16,
    ts_offset: u32,
    ssrc: u32,
    _dest: SocketAddr,
    pt: u8,
    fps: u32,
    /// Monotonic frame counter used to derive continuous RTP timestamps.
    frame_index: AtomicU64,
    /// MPEG-TS muxer (stateful: PAT/PMT/PES continuity + SPS/PPS tracking).
    muxer: Mutex<MpegTsMuxer>,
}

impl WfdRtpStream {
    /// Connect with a default framerate assumption (30 fps).
    pub async fn connect(dest: SocketAddr, local_port: u16, pt: u8) -> anyhow::Result<Self> {
        Self::connect_with_fps(dest, local_port, pt, 30).await
    }

    /// Connect, binding `local_port` locally and targeting `dest`. `fps` is the
    /// negotiated streaming framerate, used to advance the RTP 90 kHz clock
    /// monotonically and continuously.
    pub async fn connect_with_fps(
        dest: SocketAddr,
        local_port: u16,
        pt: u8,
        fps: u32,
    ) -> anyhow::Result<Self> {
        let bind_addr = format!("0.0.0.0:{local_port}");
        let socket = UdpSocket::bind(&bind_addr).await?;
        socket.connect(dest).await?;
        info!("RTP stream: local {bind_addr} → {dest}, payload type {pt}, fps {fps}");

        Ok(Self {
            socket,
            seq: AtomicU16::new(1),
            ts_offset: rand_ts(),
            ssrc: rand_ssrc(),
            _dest: dest,
            pt,
            fps: fps.max(1),
            frame_index: AtomicU64::new(0),
            muxer: Mutex::new(MpegTsMuxer::new(fps.max(1))),
        })
    }

    /// Send an encoded H.264 frame: mux to MPEG-TS, then RTP-packetize.
    /// Assigns a monotonically-advancing RTP timestamp (see module docs); all
    /// RTP packets for a single frame share that timestamp.
    pub async fn send_packet(&self, pkt: &EncodedPacket) {
        if pkt.data.is_empty() {
            return;
        }

        let frame_index = self.frame_index.fetch_add(1, Ordering::Relaxed);
        // 90 kHz clock; one timestamp tick per frame at the negotiated fps.
        let ts = self
            .ts_offset
            .wrapping_add((frame_index * 90000 / self.fps as u64) as u32);

        // Mux to MPEG-TS (188-byte aligned).
        let ts_bytes = {
            let mut muxer = self.muxer.lock().expect("mpegts muxer poisoned");
            muxer.push(pkt)
        };

        // How many 188-byte TS packets fit in one RTP packet (minus RTP header).
        let ts_per_rtp = ((RTP_MTU - 12) / TS_PACKET_SIZE).max(1);
        let total_ts = ts_bytes.len() / TS_PACKET_SIZE;
        let n_rtp = total_ts.div_ceil(ts_per_rtp).max(1);

        let seq_start = self.seq.fetch_add(n_rtp as u16, Ordering::AcqRel);
        let packets = packetize_ts(&ts_bytes, seq_start, ts, self.ssrc, self.pt, ts_per_rtp);
        for buf in packets {
            if let Err(e) = self.socket.send(&buf).await {
                warn!("RTP send error: {e}");
                break;
            }
        }
    }
}

/// Wrap MPEG-TS bytes into RTP packets (RFC 2250).
///
/// Each RTP packet carries an integer number of 188-byte TS packets (up to
/// `ts_per_rtp`). All packets produced from one call share the same RTP
/// timestamp. `seq_start` is the sequence number of the first packet; the
/// function advances it internally and the caller must have reserved `n` such
/// numbers (which `send_packet` does via `fetch_add`).
///
/// This is a pure function so the RTP framing can be unit tested without a
/// socket.
pub fn packetize_ts(
    ts: &[u8],
    seq_start: u16,
    ts_val: u32,
    ssrc: u32,
    pt: u8,
    ts_per_rtp: usize,
) -> Vec<Vec<u8>> {
    assert_eq!(ts.len() % TS_PACKET_SIZE, 0, "TS byte stream must be 188-aligned");
    let mut out = Vec::new();
    let mut seq = seq_start;
    let mut i = 0;
    while i < ts.len() {
        let take = (ts_per_rtp * TS_PACKET_SIZE).min(ts.len() - i);
        let chunk = &ts[i..i + take];
        let mut buf = Vec::with_capacity(12 + chunk.len());
        write_rtp_header(&mut buf, RTP_VERSION, 0, 0, 0, pt, seq, ts_val, ssrc);
        // Marker bit: 0 for MPEG-TS (RFC 2250 does not use it per packet).
        buf.extend_from_slice(chunk);
        out.push(buf);
        seq = seq.wrapping_add(1);
        i += take;
    }
    out
}

fn write_rtp_header(
    buf: &mut Vec<u8>,
    version: u8,
    padding: u8,
    extension: u8,
    csrc_count: u8,
    pt: u8,
    seq: u16,
    ts: u32,
    ssrc: u32,
) {
    buf.push((version << 6) | (padding << 5) | (extension << 4) | csrc_count);
    buf.push(pt & 0x7f); // marker bit clear by default, set explicitly when needed
    buf.extend_from_slice(&seq.to_be_bytes());
    buf.extend_from_slice(&ts.to_be_bytes());
    buf.extend_from_slice(&ssrc.to_be_bytes());
}

fn rand_ts() -> u32 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos()
}

fn rand_ssrc() -> u32 {
    (std::process::id()).wrapping_mul(2654435761)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_single_rtp_ts_packet() {
        // 3 TS packets (must be a multiple of 188).
        let ts_data = vec![0u8; 3 * TS_PACKET_SIZE];
        let packets = packetize_ts(&ts_data, 100, 12345, 0xDEAD, 33, 7);
        assert_eq!(packets.len(), 1, "3 TS packets fit in one RTP packet");
        let p = &packets[0];
        // Marker bit must be clear for MPEG-TS.
        assert_eq!(p[1] & 0x80, 0x00);
        // Payload type 33 (MP2T).
        assert_eq!(p[1] & 0x7f, 33);
        // Sequence number 100.
        assert_eq!(u16::from_be_bytes([p[2], p[3]]), 100);
        // Timestamp.
        assert_eq!(u32::from_be_bytes([p[4], p[5], p[6], p[7]]), 12345);
        // SSRC.
        assert_eq!(u32::from_be_bytes([p[8], p[9], p[10], p[11]]), 0xDEAD);
        // Payload is exactly the 3 TS packets (564 bytes).
        assert_eq!(p.len() - 12, 3 * TS_PACKET_SIZE);
        assert_eq!(&p[12..], &ts_data[..]);
    }

    #[test]
    fn test_rtp_ts_fragmentation_boundaries() {
        // More TS packets than fit in one RTP packet (ts_per_rtp = 2).
        let ts_per_rtp = 2;
        let n_ts = 7;
        let ts_data = vec![0xABu8; n_ts * TS_PACKET_SIZE];
        let packets = packetize_ts(&ts_data, 1, 999, 0x42, 33, ts_per_rtp);
        // 7 TS packets at 2 per RTP -> 4 RTP packets (2+2+2+1).
        assert_eq!(packets.len(), 4, "RTP packet count mismatch");

        // Sequence numbers must be contiguous starting at 1.
        for (i, p) in packets.iter().enumerate() {
            assert_eq!(u16::from_be_bytes([p[2], p[3]]), 1 + i as u16);
            // All packets share the same timestamp.
            assert_eq!(u32::from_be_bytes([p[4], p[5], p[6], p[7]]), 999);
            // Marker bit always clear.
            assert_eq!(p[1] & 0x80, 0x00);
        }

        // Last RTP packet carries only 1 TS packet; earlier ones carry 2.
        assert_eq!(packets[0].len() - 12, 2 * TS_PACKET_SIZE);
        assert_eq!(packets[3].len() - 12, 1 * TS_PACKET_SIZE);

        // Reassembled payload must equal the original TS stream.
        let mut reassembled = Vec::new();
        for p in &packets {
            reassembled.extend_from_slice(&p[12..]);
        }
        assert_eq!(reassembled.len(), n_ts * TS_PACKET_SIZE);
        assert_eq!(&reassembled[..], &ts_data[..]);
    }

    #[test]
    fn test_rtp_ts_rejects_unaligned() {
        let bad = vec![0u8; 100]; // not a multiple of 188
        let result = std::panic::catch_unwind(|| {
            packetize_ts(&bad, 0, 0, 0, 33, 7);
        });
        assert!(result.is_err(), "must panic on non-188-aligned TS input");
    }
}
