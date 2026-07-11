use std::net::SocketAddr;
use std::sync::atomic::{AtomicU16, Ordering};

use tokio::net::UdpSocket;
use tracing::{info, warn};

use crate::encoder::EncodedPacket;

/// RTP/H.264 streaming sender.
/// Wraps H.264 NAL units in RTP packets (RFC 3984) and sends over UDP.
pub struct WfdRtpStream {
    socket: UdpSocket,
    seq: AtomicU16,
    ts_offset: u32,
    ssrc: u32,
    _dest: SocketAddr,
    pt: u8,
}

impl WfdRtpStream {
    pub async fn connect(dest: SocketAddr, local_port: u16, pt: u8) -> anyhow::Result<Self> {
        let bind_addr = format!("0.0.0.0:{local_port}");
        let socket = UdpSocket::bind(&bind_addr).await?;
        socket.connect(dest).await?;
        info!("RTP stream: local {bind_addr} → {dest}, payload type {pt}");

        Ok(Self {
            socket,
            seq: AtomicU16::new(1),
            ts_offset: rand_ts(),
            ssrc: rand_ssrc(),
            _dest: dest,
            pt,
        })
    }

    /// Send an encoded H.264 packet as RTP.
    /// Handles fragmentation (FU-A) for packets > 1400 bytes (MTU safe).
    pub async fn send_packet(&self, pkt: &EncodedPacket) {
        let data = &pkt.data;
        if data.is_empty() {
            return;
        }

        let mtu: usize = 1400;
        let ts = self.ts_offset.wrapping_add((pkt.pts as u32) * 90 / 1000); // 90kHz clock

        if data.len() <= mtu {
            // Single NAL unit packet
            let mut buf = Vec::with_capacity(12 + data.len());
            write_rtp_header(&mut buf, 2, 0, 0, 0, self.pt, self.seq.fetch_add(1, Ordering::AcqRel) as u16, ts, self.ssrc);
            buf.extend_from_slice(data);
            if let Err(e) = self.socket.send(&buf).await {
                warn!("RTP send error: {e}");
            }
        } else {
            // FU-A fragmentation
            let nal_type = data[0] & 0x1f;
            let nri = data[0] & 0x60;
            let start_seq = self.seq.fetch_add(1, Ordering::AcqRel);

            for (i, chunk) in data[1..].chunks(mtu - 2).enumerate() {
                let seq = if i == 0 {
                    start_seq
                } else {
                    self.seq.fetch_add(1, Ordering::AcqRel)
                };
                let is_first = i == 0;
                let is_last = i + 1 >= (data.len() - 1 + mtu - 2 - 1) / (mtu - 2);

                let mut buf = Vec::with_capacity(12 + 2 + chunk.len());
                write_rtp_header(&mut buf, 2, 0, 0, 0, self.pt, seq, ts, self.ssrc);

                // FU indicator
                buf.push(nri | 28); // FU-A type
                // FU header
                let mut fu_header = nal_type;
                if is_first {
                    fu_header |= 0x80; // S bit
                }
                if is_last {
                    fu_header |= 0x40; // E bit
                }
                // RTP marker bit on last fragment
                if is_last {
                    buf[1] |= 0x80;
                }
                buf.push(fu_header);
                buf.extend_from_slice(chunk);

                if let Err(e) = self.socket.send(&buf).await {
                    warn!("RTP FU-A send error: {e}");
                    break;
                }
            }
        }
    }
}

fn write_rtp_header(buf: &mut Vec<u8>, version: u8, padding: u8, extension: u8, csrc_count: u8, pt: u8, seq: u16, ts: u32, ssrc: u32) {
    buf.push((version << 6) | (padding << 5) | (extension << 4) | csrc_count);
    buf.push(pt | 0x80); // marker=0, payload type
    buf.extend_from_slice(&seq.to_be_bytes());
    buf.extend_from_slice(&ts.to_be_bytes());
    buf.extend_from_slice(&ssrc.to_be_bytes());
}

fn rand_ts() -> u32 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().subsec_nanos()
}

fn rand_ssrc() -> u32 {
    (std::process::id()).wrapping_mul(2654435761)
}
