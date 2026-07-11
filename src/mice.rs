//! Miracast over Infrastructure (MICE / MS-MICE) support.
//!
//! Samsung's "Second Screen" (One UI 3.1+) and Windows' wireless display use
//! MICE by default: the media stream rides the *existing* Wi-Fi instead of a
//! dedicated Wi-Fi Direct (P2P) link. The protocol is:
//!
//! 1. **Discovery** — browse mDNS for `_display._tcp.local`. The sink's SRV
//!    record carries the TCP control port (7250).
//! 2. **Signalling** — the source opens TCP to `<sink>:7250` and sends a
//!    `SOURCE_READY` (command 0x01) message. The sink then connects back to our
//!    RTSP server (the port advertised in the `RTSP-Port` TLV) and runs the
//!    standard WFD M1–M5 RTSP handshake.
//! 3. **Media** — H.264 in MPEG-TS over RTP (payload 33), exactly like P2P.
//!
//! The RTSP server (already present in `wfd::rtsp`) and the MPEG-TS muxer
//! (`mpegts`) are reused unchanged — only discovery and the 7250 `SOURCE_READY`
//! handshake are MICE-specific.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use mdns_sd::{ServiceDaemon, ServiceEvent};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tracing::{error, info, warn};

use crate::p2p::{PeerTransport, P2PPeer};

/// mDNS service type advertised by MICE sinks.
pub const MICE_SERVICE_TYPE: &str = "_display._tcp.local.";

/// TCP control port a MICE sink listens on (per MS-MICE).
pub const MICE_TCP_PORT: u16 = 7250;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MiceCommand {
    /// Source tells the sink it is ready to project; sink should connect back.
    SourceReady = 0x01,
    /// Source tells the sink to stop the current projection.
    StopProjection = 0x02,
}

/// TLV type tags in a MS-MICE control message.
const TLV_FRIENDLY_NAME: u8 = 0x00;
const TLV_RTS_PORT: u8 = 0x02;
const TLV_SOURCE_ID: u8 = 0x03;

/// Encode `s` as a null-terminated UTF-16LE string with a byte-order mark, as
/// required by the MS-MICE `FRIENDLY_NAME` and `SOURCE_ID` TLVs.
fn utf16le_with_bom(s: &str) -> Vec<u8> {
    let mut out = vec![0xFF, 0xFE]; // UTF-16LE BOM
    for unit in s.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out.extend_from_slice(&[0x00, 0x00]); // null terminator
    out
}

/// Append one TLV: 1-byte type, 2-byte big-endian length, then value.
fn append_tlv(buf: &mut Vec<u8>, tag: u8, value: &[u8]) {
    buf.push(tag);
    buf.extend_from_slice(&(value.len() as u16).to_be_bytes());
    buf.extend_from_slice(value);
}

/// Build a MS-MICE control message.
///
/// `version` is always `0x01`. `command` is one of [`MiceCommand`].
/// The TLVs are: `FRIENDLY_NAME` (UTF-16LE+BOM), `RTSP_PORT` (2-byte
/// big-endian), `SOURCE_ID` (UTF-16LE+BOM). The order matches MS-MICE.
pub fn build_mice_message(
    command: MiceCommand,
    friendly_name: &str,
    rtsp_port: u16,
    source_id: &str,
) -> Vec<u8> {
    let mut buf = vec![0x01, command as u8];

    append_tlv(&mut buf, TLV_FRIENDLY_NAME, &utf16le_with_bom(friendly_name));

    let mut port = Vec::with_capacity(2);
    port.extend_from_slice(&rtsp_port.to_be_bytes());
    append_tlv(&mut buf, TLV_RTS_PORT, &port);

    append_tlv(&mut buf, TLV_SOURCE_ID, &utf16le_with_bom(source_id));

    buf
}

/// Send `SOURCE_READY` to a MICE sink so it connects back to our RTSP server.
pub async fn send_source_ready(
    sink_addr: &str,
    rtsp_port: u16,
    friendly_name: &str,
    source_id: &str,
) -> anyhow::Result<()> {
    let mut stream = TcpStream::connect((sink_addr, MICE_TCP_PORT))
        .await
        .map_err(|e| anyhow::anyhow!("MICE: failed to reach sink {sink_addr}:{MICE_TCP_PORT}: {e}"))?;

    let msg = build_mice_message(MiceCommand::SourceReady, friendly_name, rtsp_port, source_id);
    stream.write_all(&msg).await?;
    stream.flush().await?;

    // The sink may answer with a short ack (or nothing). Drain up to 1s so we
    // don't leave the connection hanging, but don't block on it.
    let _ = tokio::time::timeout(Duration::from_secs(1), async {
        let mut buf = [0u8; 64];
        let _ = stream.read(&mut buf).await;
    })
    .await;

    info!("MICE: sent SOURCE_READY to {sink_addr}:{MICE_TCP_PORT} (RTSP port {rtsp_port})");
    Ok(())
}

/// Send `STOP_PROJECTION` to a MICE sink (best-effort teardown).
pub async fn send_stop_projection(sink_addr: &str) -> anyhow::Result<()> {
    let mut stream = TcpStream::connect((sink_addr, MICE_TCP_PORT)).await?;
    let msg = build_mice_message(MiceCommand::StopProjection, "", 0, "");
    stream.write_all(&msg).await?;
    stream.flush().await?;
    Ok(())
}

/// Determine the local IP that can reach `peer_ip` (so the sink can connect
/// back to our RTSP server). Uses the standard "UDP connect, read local addr"
/// trick — no packet is actually sent.
pub fn local_ip_for(peer_ip: &str) -> anyhow::Result<String> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0")?;
    socket.connect((peer_ip, MICE_TCP_PORT))?;
    let local = socket.local_addr()?.ip().to_string();
    Ok(local)
}

/// Browse mDNS for MICE sinks for `timeout`, returning unique peers.
///
/// Each returned `P2PPeer` carries `transport = PeerTransport::MICE` and a
/// `path` of `mice://<ip>` so the pipeline can reach it without P2P.
pub async fn discover_mice_sinks(timeout: Duration) -> anyhow::Result<Vec<P2PPeer>> {
    let daemon = ServiceDaemon::new()
        .map_err(|e| anyhow::anyhow!("MICE: mDNS daemon init failed: {e}"))?;

    let receiver = daemon
        .browse(MICE_SERVICE_TYPE)
        .map_err(|e| anyhow::anyhow!("MICE: mDNS browse failed: {e}"))?;

    let mut found: HashMap<String, P2PPeer> = HashMap::new();
    let start = Instant::now();

    loop {
        let remaining = match timeout.checked_sub(start.elapsed()) {
            Some(r) => r,
            None => break,
        };
        let recv = tokio::time::timeout(remaining.min(Duration::from_millis(500)), receiver.recv_async());
        match recv.await {
            Ok(Ok(ServiceEvent::ServiceResolved(info))) => {
                let fullname = info.get_fullname().to_string();
                for addr in info.get_addresses().iter() {
                    let ip = *addr;
                    if ip.is_unspecified() || ip.is_loopback() || ip.is_multicast() {
                        continue;
                    }
                    let sink_ip = ip.to_string();
                    let mut name = fullname
                        .trim_end_matches(MICE_SERVICE_TYPE)
                        .trim_end_matches('.')
                        .to_string();
                    if name.is_empty() {
                        name = sink_ip.clone();
                    }
                    found.insert(
                        sink_ip.clone(),
                        P2PPeer {
                            path: format!("mice://{sink_ip}"),
                            name,
                            mac_address: sink_ip.clone(),
                            wfd_ies: vec![],
                            transport: PeerTransport::MICE,
                        },
                    );
                }
            }
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                error!("MICE: mDNS receiver error: {e}");
                break;
            }
            Err(_) => break, // browse window elapsed
        }
    }

    // Best-effort shutdown of the mDNS daemon.
    let _ = daemon.shutdown();

    if found.is_empty() {
        warn!("MICE: no `_display._tcp` sinks discovered in {timeout:?}");
    } else {
        info!("MICE: discovered {} sink(s)", found.len());
    }
    Ok(found.into_values().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_source_ready_structure() {
        let msg = build_mice_message(MiceCommand::SourceReady, "KDE", 7236, "abc-123");
        // version + command
        assert_eq!(msg[0], 0x01);
        assert_eq!(msg[1], 0x01);

        let mut i = 2;
        // TLV 0: FRIENDLY_NAME
        assert_eq!(msg[i], TLV_FRIENDLY_NAME);
        let len = u16::from_be_bytes([msg[i + 1], msg[i + 2]]) as usize;
        i += 3;
        assert_eq!(&msg[i..i + 2], &[0xFF, 0xFE]); // BOM
        // "KDE" = 4 UTF-16 units + null => 10 bytes value
        assert_eq!(len, 10);
        i += len;

        // TLV 2: RTSP_PORT (2 bytes BE)
        assert_eq!(msg[i], TLV_RTS_PORT);
        let plen = u16::from_be_bytes([msg[i + 1], msg[i + 2]]) as usize;
        assert_eq!(plen, 2);
        let port = u16::from_be_bytes([msg[i + 3], msg[i + 4]]);
        assert_eq!(port, 7236);
        i += 3 + plen;

        // TLV 3: SOURCE_ID
        assert_eq!(msg[i], TLV_SOURCE_ID);
        let slen = u16::from_be_bytes([msg[i + 1], msg[i + 2]]) as usize;
        assert_eq!(slen, 2 + 14 + 2); // BOM + "abc-123"(7 units * 2) + null
        i += 3 + slen;

        assert_eq!(i, msg.len());
    }

    #[test]
    fn test_stop_projection_command() {
        let msg = build_mice_message(MiceCommand::StopProjection, "", 0, "");
        assert_eq!(msg[0], 0x01);
        assert_eq!(msg[1], 0x02);
        // Empty strings => only BOM+null (4 bytes) each.
        assert_eq!(msg.len(), 2 + (3 + 4) + (3 + 2) + (3 + 4));
    }
}
