use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Mutex};
use tracing::{debug, error, info, warn};

use crate::config::Config;
use crate::encoder::EncodedPacket;
use crate::wfd::params::{
    format_rtp_ports, format_video_formats, m3_query_body, none_audio_codecs, parse_video_formats,
};
use crate::wfd::stream::WfdRtpStream;
use crate::wfd::{H264Profile, Resolution, VideoCodec, WfdParams};

#[derive(Debug, Clone)]
pub struct RtspRequest {
    pub method: String,
    pub uri: String,
    pub headers: HashMap<String, String>,
    pub body: String,
}

#[derive(Debug, Clone)]
pub struct RtspResponse {
    pub status_code: u16,
    pub reason: String,
    pub headers: HashMap<String, String>,
    pub body: String,
}

#[allow(dead_code)]
struct WfdSession {
    phase: SessionPhase,
    sink_conn: Option<SinkConnection>,
    instance_id: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
enum SessionPhase {
    Init,
    M2OptionsReceived,
    M3GetParamSent,
    M4SetParamSent,
    M5TriggerSent,
    SetupDone,
    Playing,
}

#[allow(dead_code)]
struct SinkConnection {
    stream: Arc<Mutex<TcpStream>>,
    remote_addr: String,
}

#[derive(Debug, Clone)]
pub struct NegotiatedParams {
    pub resolution: Resolution,
    pub profile: H264Profile,
    pub rtp_port: u16,
}

/// Discrete M1–M5 handshake steps, surfaced to the UI so a failed Samsung
/// handshake is diagnosable ("stalled at M3" vs "stalled at M4" point to
/// different problems — capability mismatch vs. format rejection).
#[derive(Debug, Clone)]
pub enum RtspStepUpdate {
    WaitingForSink,
    M1OptionsReceived,
    M2OptionsSent,
    M3CapabilityExchange,
    M4FormatNegotiated { resolution: String },
    M5TriggerSetup,
    SetupComplete,
    PlayStarted,
    Error(String),
}

pub struct WfdRtspDaemon {
    config: Config,
    _sink_addr: String,
    params: WfdParams,
    _rtp_stream: Option<WfdRtpStream>,
    _session: Option<WfdSession>,
    _server_handle: Option<tokio::task::JoinHandle<()>>,
    _client_handle: Option<tokio::task::JoinHandle<()>>,
}

impl WfdRtspDaemon {
    pub fn new(config: &Config, sink_addr: String) -> Self {
        let rtp_port = config.rtp_port;
        // Advertise a conservative, known-Samsung-compatible capability set:
        // H.264 Constrained Baseline (0x01) up to level 3.2, CEA 1280x720p30
        // and 1920x1080p30. This is the superset we validate the sink's M4
        // choice against (see `validate_sink_video_formats`).
        let advertised = vec![
            "00 00 01 20 000000A0 00000000 00000000 00 0000 0000 00 none none".to_string(),
        ];
        Self {
            config: config.clone(),
            _sink_addr: sink_addr,
            params: WfdParams {
                primary_rtp_port: rtp_port,
                secondary_rtp_port: rtp_port + 1,
                advertised_video_formats: advertised,
                ..Default::default()
            },
            _rtp_stream: None,
            _session: None,
            _server_handle: None,
            _client_handle: None,
        }
    }

    #[allow(dead_code)]
    pub fn config(&self) -> &Config {
        &self.config
    }

    #[allow(dead_code)]
    pub fn rtp_port(&self) -> u16 {
        self.config.rtp_port
    }

    pub async fn start_server(&mut self, packet_rx: tokio::sync::mpsc::Receiver<EncodedPacket>) {
        let server_port = self.config.rtsp_port;
        let sink_addr = self._sink_addr.clone();
        let params = self.params.clone();

        let packet_rx = Arc::new(Mutex::new(Some(packet_rx)));

        let server_task = tokio::spawn(async move {
            rtsp_server(server_port, packet_rx, &sink_addr, &params).await;
        });

        self._server_handle = Some(server_task);
    }

    pub async fn start_server_with_stream(
        &mut self,
        stream: TcpStream,
        packet_rx: tokio::sync::mpsc::Receiver<EncodedPacket>,
    ) {
        let sink_addr = self._sink_addr.clone();
        let params = self.params.clone();
        let packet_rx = Arc::new(Mutex::new(Some(packet_rx)));
        let peer_addr = stream.peer_addr().unwrap_or_else(|_| {
            std::net::SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::new(0, 0, 0, 0)), 0)
        });

        let server_task = tokio::spawn(async move {
            handle_sink_connection(stream, peer_addr, &params, &sink_addr, packet_rx, ServerPhase::AwaitingSetup).await;
        });

        self._server_handle = Some(server_task);
    }

    #[allow(dead_code)]
    pub async fn stop(&mut self) {
        if let Some(h) = self._server_handle.take() {
            h.abort();
        }
        if let Some(h) = self._client_handle.take() {
            h.abort();
        }
    }
}

fn parse_rtsp_request(buf: &str) -> Option<RtspRequest> {
    let mut lines = buf.lines();
    let request_line = lines.next()?;
    let parts: Vec<&str> = request_line.splitn(3, ' ').collect();
    if parts.len() < 3 {
        return None;
    }
    let method = parts[0].to_string();
    let uri = parts[1].to_string();

    let mut headers = HashMap::new();
    let mut body_lines = Vec::new();
    let mut seen_empty_line = false;

    for line in lines {
        if seen_empty_line {
            body_lines.push(line);
            continue;
        }
        if line.is_empty() || line == "\r" {
            seen_empty_line = true;
            continue;
        }
        if let Some(col) = line.find(':') {
            let key = line[..col].trim().to_string();
            let value = line[col + 1..].trim().to_string();
            headers.insert(key, value);
        }
    }

    let body = body_lines.join("\n");
    Some(RtspRequest {
        method,
        uri,
        headers,
        body,
    })
}

fn format_rtsp_response(resp: &RtspResponse) -> String {
    let mut out = format!("RTSP/1.0 {} {}\r\n", resp.status_code, resp.reason);
    for (k, v) in &resp.headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("\r\n");
    if !resp.body.is_empty() {
        out.push_str(&resp.body);
    }
    out
}

fn format_rtsp_request(req: &RtspRequest) -> String {
    let mut out = format!("{} {} RTSP/1.0\r\n", req.method, req.uri);
    for (k, v) in &req.headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("\r\n");
    if !req.body.is_empty() {
        out.push_str(&req.body);
    }
    out
}

fn build_options_response(public: &str) -> RtspResponse {
    let mut headers = HashMap::new();
    headers.insert("Public".to_string(), public.to_string());
    headers.insert("Require".to_string(), "org.wfa.wfd1.0".to_string());
    RtspResponse {
        status_code: 200,
        reason: "OK".to_string(),
        headers,
        body: String::new(),
    }
}

fn build_get_parameter_response(body: &str) -> RtspResponse {
    let mut headers = HashMap::new();
    headers.insert("Content-Type".to_string(), "text/parameters".to_string());
    headers.insert("Content-Length".to_string(), body.len().to_string());
    RtspResponse {
        status_code: 200,
        reason: "OK".to_string(),
        headers,
        body: body.to_string(),
    }
}

fn build_set_parameter_response() -> RtspResponse {
    RtspResponse {
        status_code: 200,
        reason: "OK".to_string(),
        headers: HashMap::new(),
        body: String::new(),
    }
}

fn build_setup_response(
    dest_addr: &str,
    server_port: u16,
    client_port: u16,
    session_id: &str,
) -> RtspResponse {
    let mut headers = HashMap::new();
    headers.insert(
        "Transport".to_string(),
        format!("RTP/AVP/UDP;unicast;destination={dest_addr};source={dest_addr};client_port={client_port}-{};server_port={server_port}-{}", client_port + 1, server_port + 1),
    );
    headers.insert("Session".to_string(), session_id.to_string());
    RtspResponse {
        status_code: 200,
        reason: "OK".to_string(),
        headers,
        body: String::new(),
    }
}

fn build_play_response(session_id: &str) -> RtspResponse {
    let mut headers = HashMap::new();
    headers.insert("Session".to_string(), session_id.to_string());
    headers.insert("RTP-Info".to_string(), "seq=0;rtptime=0".to_string());
    RtspResponse {
        status_code: 200,
        reason: "OK".to_string(),
        headers,
        body: String::new(),
    }
}

fn generate_session_id() -> String {
    format!("{:010x}", rand::random::<u32>())
}

#[allow(dead_code)]
fn parse_params_body(body: &str) -> HashMap<String, String> {
    let mut params = HashMap::new();
    for line in body.lines() {
        if let Some(col) = line.find(':') {
            let key = line[..col].trim().to_string();
            let value = line[col + 1..].trim().to_string();
            params.insert(key, value);
        }
    }
    params
}

#[allow(dead_code)]
fn parse_query_body(body: &str) -> Vec<String> {
    body.lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

async fn rtsp_server(
    port: u16,
    packet_rx: Arc<Mutex<Option<tokio::sync::mpsc::Receiver<EncodedPacket>>>>,
    sink_addr: &str,
    params: &WfdParams,
) {
    let bind_addr = format!("0.0.0.0:{port}");
    let listener = match TcpListener::bind(&bind_addr).await {
        Ok(l) => l,
        Err(e) => {
            error!("RTSP server bind failed on {bind_addr}: {e}");
            return;
        }
    };
    info!("RTSP server listening on {bind_addr}");

    let params = params.clone();
    let sink_addr = sink_addr.to_string();

    loop {
        let (stream, addr) = match listener.accept().await {
            Ok(s) => s,
            Err(e) => {
                warn!("RTSP accept error: {e}");
                continue;
            }
        };
        info!("RTSP connection from {addr}");

        let params = params.clone();
        let sink_addr = sink_addr.clone();
        let packet_rx = packet_rx.clone();

        tokio::spawn(async move {
            handle_sink_connection(stream, addr, &params, &sink_addr, packet_rx, ServerPhase::AwaitingOptions).await;
        });
    }
}

async fn handle_sink_connection(
    stream: TcpStream,
    addr: std::net::SocketAddr,
    params: &WfdParams,
    sink_addr: &str,
    packet_rx: Arc<Mutex<Option<tokio::sync::mpsc::Receiver<EncodedPacket>>>>,
    initial_phase: ServerPhase,
) {
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let session_id = generate_session_id();
    let mut client_port: Option<u16> = None;
    // Track handshake phase so we can reject out-of-order sink requests
    // (the classic "Samsung silently stalls at a step" failure mode).
    let mut phase = initial_phase;

    let mut rtp_stream: Option<WfdRtpStream> = None;
    let mut rtp_handle: Option<tokio::task::JoinHandle<()>> = None;

    loop {
        let mut buf = String::new();
        let mut line = String::new();

        loop {
            line.clear();
            match reader.read_line(&mut line).await {
                Ok(0) => return,
                Ok(_) => {}
                Err(e) => {
                    warn!("RTSP read error from {addr}: {e}");
                    return;
                }
            }
            if line == "\r\n" || line == "\n" {
                break;
            }
            buf.push_str(&line);
        }

        let request = match parse_rtsp_request(&buf) {
            Some(r) => r,
            None => {
                warn!("Failed to parse RTSP request from {addr}");
                let _ = writer
                    .write_all(
                        format_rtsp_response(&RtspResponse {
                            status_code: 400,
                            reason: "Bad Request".to_string(),
                            headers: HashMap::new(),
                            body: String::new(),
                        })
                        .as_bytes(),
                    )
                    .await;
                return;
            }
        };

        let mut body = String::new();
        if let Some(cl) = request.headers.get("Content-Length") {
            if let Ok(len) = cl.parse::<usize>() {
                if len > 0 {
                    let mut body_buf = vec![0u8; len];
                    if reader.read_exact(&mut body_buf).await.is_ok() {
                        body = String::from_utf8_lossy(&body_buf).to_string();
                    }
                }
            }
        }

        let mut full_req = request;
        debug!("←← RAW RTSP REQUEST (server side) ←←\n{buf}{body}");
        full_req.body = body;

        let cseq = full_req.headers.get("CSeq").cloned().unwrap_or_else(|| "1".to_string());

        // Enforce M1–M5 request ordering. A sink that jumps ahead (e.g. PLAY
        // before SETUP) is rejected with 461 and the connection is dropped.
        match phase.on_request(&full_req.method) {
            Some(next) => phase = next,
            None => {
                warn!(
                    "Rejecting out-of-order RTSP method '{}' in phase {phase:?} from {addr}",
                    full_req.method
                );
                let mut resp = RtspResponse {
                    status_code: 461,
                    reason: "Unsupported Transport".to_string(),
                    headers: HashMap::new(),
                    body: String::new(),
                };
                resp.headers.insert("CSeq".to_string(), cseq.clone());
                let _ = writer.write_all(format_rtsp_response(&resp).as_bytes()).await;
                return;
            }
        }

        info!("RTSP request: {} {} from {addr}", full_req.method, full_req.uri);

        match full_req.method.as_str() {
            "OPTIONS" => {
                let mut resp = build_options_response(
                    "org.wfa.wfd1.0, SETUP, PLAY, TEARDOWN, GET_PARAMETER, SET_PARAMETER",
                );
                resp.headers.insert("CSeq".to_string(), cseq);
                let _ = writer.write_all(format_rtsp_response(&resp).as_bytes()).await;
            }
            "SETUP" => {
                let transport = full_req
                    .headers
                    .get("Transport")
                    .cloned()
                    .unwrap_or_default();
                if let Some(port_str) = transport
                    .split(';')
                    .find(|s| s.starts_with("client_port="))
                    .and_then(|s| s.split('=').nth(1))
                    .and_then(|s| s.split('-').next())
                {
                    if let Ok(port) = port_str.parse::<u16>() {
                        client_port = Some(port);
                    }
                }

                let cp = client_port.unwrap_or(params.primary_rtp_port);
                let sp = params.primary_rtp_port;

                let mut resp = build_setup_response(sink_addr, sp, cp, &session_id);
                resp.headers.insert("CSeq".to_string(), cseq);
                let _ = writer.write_all(format_rtsp_response(&resp).as_bytes()).await;

                let dest = format!("{sink_addr}:{cp}");
                let dest_addr = match dest.parse::<std::net::SocketAddr>() {
                    Ok(a) => a,
                    Err(e) => {
                        error!("Invalid RTP destination '{dest}': {e}");
                        continue;
                    }
                };
                match WfdRtpStream::connect(
                    dest_addr,
                    sp,
                    crate::wfd::RTP_AVP_PAYLOAD_MP2T,
                )
                .await
                {
                    Ok(s) => {
                        info!("RTP stream connected: {sink_addr}:{cp}");
                        rtp_stream = Some(s);
                    }
                    Err(e) => {
                        error!("RTP stream connect failed: {e}");
                    }
                }
            }
            "PLAY" => {
                let mut resp = build_play_response(&session_id);
                resp.headers.insert("CSeq".to_string(), cseq);
                let _ = writer.write_all(format_rtsp_response(&resp).as_bytes()).await;

                if let Some(rtp) = rtp_stream.take() {
                    let rx_lock = packet_rx.clone();
                    rtp_handle = Some(tokio::spawn(async move {
                        let rx = {
                            let mut guard = rx_lock.lock().await;
                            guard.take()
                        };
                        let rx = match rx {
                            Some(r) => r,
                            None => {
                                error!("packet_rx already taken");
                                return;
                            }
                        };
                        rtp_stream_loop(rtp, rx).await;
                    }));
                }
            }
            "TEARDOWN" => {
                info!("TEARDOWN from {addr}");
                let mut resp = RtspResponse {
                    status_code: 200,
                    reason: "OK".to_string(),
                    headers: HashMap::new(),
                    body: String::new(),
                };
                resp.headers.insert("CSeq".to_string(), cseq);
                let _ = writer.write_all(format_rtsp_response(&resp).as_bytes()).await;
                if let Some(h) = rtp_handle {
                    h.abort();
                }
                return;
            }
            "GET_PARAMETER" => {
                let mut resp = build_get_parameter_response("");
                resp.headers.insert("CSeq".to_string(), cseq);
                let _ = writer.write_all(format_rtsp_response(&resp).as_bytes()).await;
            }
            "SET_PARAMETER" => {
                // Samsung-critical: if the sink tries to impose a
                // wfd_video_formats value we never advertised, reject it. A
                // format mismatch here is a known freeze/refusal trigger.
                if let Some(line) = full_req
                    .body
                    .lines()
                    .find(|l| l.trim_start().starts_with("wfd_video_formats:"))
                {
                    let val = line
                        .trim_start()
                        .trim_start_matches("wfd_video_formats:")
                        .trim();
                    if !validate_sink_video_formats(&params.advertised_video_formats, val) {
                        warn!("Rejecting sink-imposed wfd_video_formats we never advertised: {val}");
                        let mut resp = RtspResponse {
                            status_code: 461,
                            reason: "Unsupported Transport".to_string(),
                            headers: HashMap::new(),
                            body: String::new(),
                        };
                        resp.headers.insert("CSeq".to_string(), cseq.clone());
                        let _ = writer.write_all(format_rtsp_response(&resp).as_bytes()).await;
                        return;
                    }
                }
                let mut resp = build_set_parameter_response();
                resp.headers.insert("CSeq".to_string(), cseq);
                let _ = writer.write_all(format_rtsp_response(&resp).as_bytes()).await;
            }
            _ => {
                let mut resp = RtspResponse {
                    status_code: 405,
                    reason: "Method Not Allowed".to_string(),
                    headers: HashMap::new(),
                    body: String::new(),
                };
                resp.headers.insert("CSeq".to_string(), cseq);
                let _ = writer.write_all(format_rtsp_response(&resp).as_bytes()).await;
            }
        }
    }
}

#[allow(dead_code)]
async fn rtp_stream_loop(rtp: WfdRtpStream, mut rx: tokio::sync::mpsc::Receiver<EncodedPacket>) {
    use tokio::time::Instant;
    let mut last_report = Instant::now();
    let mut frame_count: u64 = 0;

    while let Some(pkt) = rx.recv().await {
        rtp.send_packet(&pkt).await;
        frame_count += 1;

        let now = Instant::now();
        if now.duration_since(last_report) >= Duration::from_secs(5) {
            info!(
                "RTP stream: {} frames sent in 5s ({:.1} fps)",
                frame_count,
                frame_count as f64 / 5.0
            );
            frame_count = 0;
            last_report = now;
        }
    }
    info!("RTP stream loop ended");
}

async fn send_request(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    req: &mut RtspRequest,
    cseq: u32,
) -> anyhow::Result<()> {
    req.headers.insert("CSeq".to_string(), cseq.to_string());
    let raw = format_rtsp_request(req);
    debug!("→→ RAW RTSP REQUEST →→\n{raw}");
    writer.write_all(raw.as_bytes()).await?;
    writer.flush().await?;
    info!("Sent: {} {} (CSeq: {})", req.method, req.uri, cseq);
    Ok(())
}

async fn read_response(reader: &mut BufReader<tokio::net::tcp::OwnedReadHalf>) -> anyhow::Result<RtspResponse> {
    let mut buf = String::new();
    let mut line = String::new();

    loop {
        line.clear();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            return Err(anyhow::anyhow!("Connection closed"));
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        buf.push_str(&line);
    }

    let lines: Vec<&str> = buf.lines().collect();
    if lines.is_empty() {
        return Err(anyhow::anyhow!("Empty response"));
    }

    let status_parts: Vec<&str> = lines[0].splitn(3, ' ').collect();
    if status_parts.len() < 2 {
        return Err(anyhow::anyhow!("Invalid status line"));
    }
    let status_code = status_parts[1].parse::<u16>().unwrap_or(500);
    let reason = status_parts.get(2).unwrap_or(&"Unknown").to_string();

    let mut headers = HashMap::new();
    for line in &lines[1..] {
        if let Some(col) = line.find(':') {
            let key = line[..col].trim().to_string();
            let value = line[col + 1..].trim().to_string();
            headers.insert(key, value);
        }
    }

    let body = if let Some(cl) = headers.get("Content-Length") {
        if let Ok(len) = cl.parse::<usize>() {
            if len > 0 {
                let mut body_buf = vec![0u8; len];
                reader.read_exact(&mut body_buf).await?;
                String::from_utf8_lossy(&body_buf).to_string()
            } else {
                String::new()
            }
        } else {
            String::new()
        }
    } else {
        String::new()
    };

    debug!("←← RAW RTSP RESPONSE ←←\n{buf}{body}");

    Ok(RtspResponse {
        status_code,
        reason,
        headers,
        body,
    })
}

/// Run WFD M1–M5 handshake against a sink, parse its caps, and return the
/// best mutually-supported resolution along with the RTP port to use.
pub async fn wfd_negotiate(
    stream: TcpStream,
    local_ip: &str,
    config: &Config,
    params: &WfdParams,
    step_tx: mpsc::UnboundedSender<RtspStepUpdate>,
) -> Result<(NegotiatedParams, TcpStream), String> {
    let peer_addr = stream.peer_addr().map_err(|e| format!("Failed to get peer address: {e}"))?;
    info!("RTSP connection active with peer at {peer_addr}");

    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let mut cseq = 1;

    // ── M1: OPTIONS * ──
    let mut m1 = RtspRequest {
        method: "OPTIONS".to_string(),
        uri: "*".to_string(),
        headers: {
            let mut h = HashMap::new();
            h.insert("Require".to_string(), "org.wfa.wfd1.0".to_string());
            h
        },
        body: String::new(),
    };
    send_request(&mut writer, &mut m1, cseq).await.map_err(|e| format!("M1 send failed: {e}"))?;
    cseq += 1;
    let _m1_resp = read_response(&mut reader).await.map_err(|e| format!("M1 read failed: {e}"))?;
    info!("M1 response: {} {}", _m1_resp.status_code, _m1_resp.reason);
    let _ = step_tx.send(RtspStepUpdate::M1OptionsReceived);

    // ── M2: Wait for sink OPTIONS ──
    info!("Waiting for sink OPTIONS...");
    let mut sink_req = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).await.map_err(|e| format!("M2 read error: {e}"))? == 0 {
            return Err("Connection closed before M2".into());
        }
        sink_req.push_str(&line);
        if line == "\r\n" || line == "\n" {
            break;
        }
    }

    let mut sink_cseq = "1".to_string();
    if let Some(req) = parse_rtsp_request(&sink_req) {
        if req.method == "OPTIONS" {
            info!("Received OPTIONS from sink");
            sink_cseq = req.headers.get("CSeq").cloned().unwrap_or_else(|| "1".to_string());
            let mut m2_resp = build_options_response(
                "org.wfa.wfd1.0, SETUP, PLAY, TEARDOWN, GET_PARAMETER, SET_PARAMETER",
            );
            m2_resp.headers.insert("CSeq".to_string(), sink_cseq.clone());
            writer
                .write_all(format_rtsp_response(&m2_resp).as_bytes())
                .await
                .map_err(|e| format!("M2 response write failed: {e}"))?;
            let _ = step_tx.send(RtspStepUpdate::M2OptionsSent);
        }
    }

    // ── M3: GET_PARAMETER (query sink caps) ──
    let query_body = m3_query_body().to_string();
    let mut m3 = RtspRequest {
        method: "GET_PARAMETER".to_string(),
        uri: "rtsp://localhost/wfd1.0".to_string(),
        headers: {
            let mut h = HashMap::new();
            h.insert("Content-Type".to_string(), "text/parameters".to_string());
            h.insert("Content-Length".to_string(), query_body.len().to_string());
            h
        },
        body: query_body,
    };
    send_request(&mut writer, &mut m3, cseq).await.map_err(|e| format!("M3 send failed: {e}"))?;
    cseq += 1;
    let m3_resp = read_response(&mut reader).await.map_err(|e| format!("M3 read failed: {e}"))?;
    info!("M3 response: {} {} ({} chars body)", m3_resp.status_code, m3_resp.reason, m3_resp.body.len());
    let _ = step_tx.send(RtspStepUpdate::M3CapabilityExchange);

    // Parse sink video caps from M3 body → select best resolution
    let sink_codec = parse_sink_video_formats(&m3_resp.body)
        .unwrap_or_else(|| VideoCodec {
            profile: crate::wfd::H264Profile::ConstrainedBaseline,
            level: 4,
            latency: 0,
            cea_sup: 0,
            vesa_sup: 0,
            hh_sup: 0,
            min_slice_size: 0,
            max_slice_num: 1,
            frame_skipping: true,
        });
    let negotiated_res = crate::wfd::select_best_resolution(&sink_codec)
        .copied()
        .unwrap_or(Resolution { width: 1280, height: 720, fps: 30, interlaced: false });

    info!("Negotiated resolution: {}x{}@{}", negotiated_res.width, negotiated_res.height, negotiated_res.fps);

    // ── M4: SET_PARAMETER (advertise our caps, primary rtp port = params.primary_rtp_port) ──
    let negotiated_level = std::cmp::min(
        match negotiated_res.height {
            480 => 2,
            720 => 4,
            1080 => 8,
            2160 => 16,
            _ => 4,
        },
        if sink_codec.level > 0 { sink_codec.level } else { 4 }
    );

    let codec = VideoCodec {
        profile: crate::wfd::H264Profile::ConstrainedBaseline,
        level: negotiated_level,
        latency: 0,
        cea_sup: resolution_bitpos_cea(&negotiated_res).unwrap_or(0),
        vesa_sup: resolution_bitpos_vesa(&negotiated_res).unwrap_or(0),
        hh_sup: resolution_bitpos_hh(&negotiated_res).unwrap_or(0),
        min_slice_size: 0,
        max_slice_num: 1,
        frame_skipping: true,
    };

    let video_descr = format_video_formats(&codec, &negotiated_res);
    // Explicit "no audio" — some sinks treat a missing audio line as malformed
    // rather than "no audio". We never forward audio to the tablet.
    let audio_descr = none_audio_codecs();
    let rtp_ports = format_rtp_ports(params.primary_rtp_port, params.secondary_rtp_port);
    let presentation_url = format!("rtsp://{local_ip}:{}/wfd1.0/streamid=0", config.rtsp_port);

    let m4_body = format!(
        "wfd_video_formats: {video_descr}\r\n\
         wfd_audio_codecs: {audio_descr}\r\n\
         wfd_presentation_URL: {presentation_url} none\r\n\
         wfd_client_rtp_ports: {rtp_ports}\r\n\
         wfd_uibc_capability: input_category=none\r\n\
         wfd_content_protection: none\r\n"
    );

    let mut m4 = RtspRequest {
        method: "SET_PARAMETER".to_string(),
        uri: "rtsp://localhost/wfd1.0".to_string(),
        headers: {
            let mut h = HashMap::new();
            h.insert("Content-Type".to_string(), "text/parameters".to_string());
            h.insert("Content-Length".to_string(), m4_body.len().to_string());
            h
        },
        body: m4_body,
    };
    send_request(&mut writer, &mut m4, cseq).await.map_err(|e| format!("M4 send failed: {e}"))?;
    cseq += 1;
    let _m4_resp = read_response(&mut reader).await.map_err(|e| format!("M4 read failed: {e}"))?;
    info!("M4 response: {} {}", _m4_resp.status_code, _m4_resp.reason);
    let _ = step_tx.send(RtspStepUpdate::M4FormatNegotiated {
        resolution: format!("{}x{}@{}", negotiated_res.width, negotiated_res.height, negotiated_res.fps),
    });

    // ── M5: wfd_trigger_method: SETUP ──
    let m5_body = "wfd_trigger_method: SETUP\r\n".to_string();
    let mut m5 = RtspRequest {
        method: "SET_PARAMETER".to_string(),
        uri: "rtsp://localhost/wfd1.0".to_string(),
        headers: {
            let mut h = HashMap::new();
            h.insert("Content-Type".to_string(), "text/parameters".to_string());
            h.insert("Content-Length".to_string(), m5_body.len().to_string());
            h
        },
        body: m5_body,
    };
    send_request(&mut writer, &mut m5, cseq).await.map_err(|e| format!("M5 send failed: {e}"))?;
    cseq += 1;
    let _m5_resp = read_response(&mut reader).await.map_err(|e| format!("M5 read failed: {e}"))?;
    info!("M5 response: {} {}", _m5_resp.status_code, _m5_resp.reason);
    let _ = step_tx.send(RtspStepUpdate::M5TriggerSetup);

    info!("WFD M1–M5 handshake complete. Negotiated {}x{}@{}",
        negotiated_res.width, negotiated_res.height, negotiated_res.fps);

    // TODO: spawn client-side keep-alive (currently relying on server-side keep-alive)

    let owned_read = reader.into_inner();
    let stream = owned_read.reunite(writer).map_err(|e| format!("Reunite failed: {e}"))?;

    Ok((NegotiatedParams {
        resolution: negotiated_res,
        profile: crate::wfd::H264Profile::ConstrainedBaseline,
        rtp_port: params.primary_rtp_port,
    }, stream))
}

async fn wfd_keep_alive(reader: tokio::net::tcp::OwnedReadHalf, mut writer: tokio::net::tcp::OwnedWriteHalf) {
    let mut buf_reader = BufReader::new(reader);
    let mut cseq = 1000;
    loop {
        tokio::time::sleep(Duration::from_secs(20)).await;
        let mut ka = RtspRequest {
            method: "GET_PARAMETER".to_string(),
            uri: "rtsp://localhost/wfd1.0".to_string(),
            headers: HashMap::new(),
            body: String::new(),
        };
        if let Err(e) = send_request(&mut writer, &mut ka, cseq).await {
            warn!("Keep-alive send failed: {e}");
        }
        cseq += 1;
        match read_response(&mut buf_reader).await {
            Ok(resp) => {
                if resp.status_code != 200 {
                    warn!("Keep-alive got {} {}, ending", resp.status_code, resp.reason);
                    return;
                }
            }
            Err(e) => {
                warn!("Keep-alive read failed: {e}, ending");
                return;
            }
        }
    }
}

/// Parse a *sink's* M3 `wfd_video_formats` response and return the first
/// advertised codec entry.  This is a minimal parser — a full implementation
/// would walk all codec entries and pick the best match.
fn parse_sink_video_formats(body: &str) -> Option<VideoCodec> {
    for line in body.lines() {
        let trimmed = line.trim();
        if let Some(val) = trimmed.strip_prefix("wfd_video_formats:") {
            let val = val.trim();
            let mut codecs = parse_video_formats(val);
            if !codecs.is_empty() {
                return Some(codecs.remove(0));
            }
        }
    }
    None
}

fn resolution_bitpos_cea(res: &Resolution) -> Option<u32> {
    crate::wfd::resolution_bitpos(0, res)
}
fn resolution_bitpos_vesa(res: &Resolution) -> Option<u32> {
    crate::wfd::resolution_bitpos(2, res)
}
fn resolution_bitpos_hh(res: &Resolution) -> Option<u32> {
    crate::wfd::resolution_bitpos(1, res)
}

// ── M1–M5 handshake ordering enforcement ──
//
// The source runs the RTSP server but *drives* the M1–M5 exchange (sending
// M1 OPTIONS, M3 GET_PARAMETER, M4/M5 SET_PARAMETER). The sink connects and
// sends its own requests (M2 OPTIONS, then SETUP/PLAY) to our server. A sink
// that fires requests out of order (e.g. PLAY before SETUP, or SETUP before
// it has even seen our OPTIONS) is exactly the kind of broken client that
// makes Samsung stall at a step with no visible error. We track the request
// phase and reject anything that jumps ahead.

/// Request phases seen from the perspective of our RTSP server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerPhase {
    /// Waiting for the sink's M2 OPTIONS.
    AwaitingOptions,
    /// OPTIONS seen; waiting for SETUP.
    AwaitingSetup,
    /// SETUP seen; waiting for PLAY.
    AwaitingPlay,
    /// PLAY seen; streaming.
    Streaming,
    /// TEARDOWN seen (or connection aborted).
    TornDown,
}

impl ServerPhase {
    /// Advance the phase given a received RTSP request method.
    /// Returns `None` if the method is out of order for the current phase
    /// (the caller should reject with an RTSP error and drop the connection).
    pub fn on_request(self, method: &str) -> Option<ServerPhase> {
        match (self, method) {
            (ServerPhase::AwaitingOptions, "OPTIONS") => Some(ServerPhase::AwaitingSetup),
            (ServerPhase::AwaitingOptions, "TEARDOWN") => Some(ServerPhase::TornDown),
            // GET/SET_PARAMETER before OPTIONS is out of order.
            (ServerPhase::AwaitingOptions, _) => None,

            (ServerPhase::AwaitingSetup, "SETUP") => Some(ServerPhase::AwaitingPlay),
            (ServerPhase::AwaitingSetup, "OPTIONS") => Some(ServerPhase::AwaitingSetup),
            (ServerPhase::AwaitingSetup, "GET_PARAMETER") => Some(ServerPhase::AwaitingSetup),
            (ServerPhase::AwaitingSetup, "SET_PARAMETER") => Some(ServerPhase::AwaitingSetup),
            (ServerPhase::AwaitingSetup, "TEARDOWN") => Some(ServerPhase::TornDown),
            (ServerPhase::AwaitingSetup, _) => None,

            (ServerPhase::AwaitingPlay, "PLAY") => Some(ServerPhase::Streaming),
            (ServerPhase::AwaitingPlay, "SETUP") => Some(ServerPhase::AwaitingPlay),
            (ServerPhase::AwaitingPlay, "GET_PARAMETER") => Some(ServerPhase::AwaitingPlay),
            (ServerPhase::AwaitingPlay, "SET_PARAMETER") => Some(ServerPhase::AwaitingPlay),
            (ServerPhase::AwaitingPlay, "TEARDOWN") => Some(ServerPhase::TornDown),
            (ServerPhase::AwaitingPlay, _) => None,

            (ServerPhase::Streaming, "PLAY") => Some(ServerPhase::Streaming),
            (ServerPhase::Streaming, "GET_PARAMETER") => Some(ServerPhase::Streaming),
            (ServerPhase::Streaming, "SET_PARAMETER") => Some(ServerPhase::Streaming),
            (ServerPhase::Streaming, "TEARDOWN") => Some(ServerPhase::TornDown),
            (ServerPhase::Streaming, _) => None,

            (ServerPhase::TornDown, _) => Some(ServerPhase::TornDown),
        }
    }
}

/// Validate that a `wfd_video_formats` *value* the sink imposes (in M4/M5
/// SET_PARAMETER) is actually within the set we advertised. We parse the
/// proposed value and require its profile/level/resolution bitmask to be a
/// subset of one of the advertised entries.
///
/// Returns `true` if the value is acceptable (or we have nothing advertised to
/// check against). Returns `false` if the sink demands a format we never
/// offered — which on Samsung silently freezes the session.
pub fn validate_sink_video_formats(advertised: &[String], proposed: &str) -> bool {
    if advertised.is_empty() {
        return true;
    }
    let proposed_codecs = parse_video_formats(proposed);
    if proposed_codecs.is_empty() {
        // The sink offered "none" or an empty format — accept; we'll fall back
        // to our own selection.
        return true;
    }
    for adv in advertised {
        let adv_codecs = parse_video_formats(adv);
        for adv_c in &adv_codecs {
            for prop in &proposed_codecs {
                let profile_ok = prop.profile == adv_c.profile;
                let level_ok = prop.level <= adv_c.level;
                let res_subset = (prop.cea_sup & adv_c.cea_sup) == prop.cea_sup
                    && (prop.vesa_sup & adv_c.vesa_sup) == prop.vesa_sup
                    && (prop.hh_sup & adv_c.hh_sup) == prop.hh_sup;
                if profile_ok && level_ok && res_subset {
                    return true;
                }
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_handshake_in_order_accepted() {
        let mut p = ServerPhase::AwaitingOptions;
        p = p.on_request("OPTIONS").expect("OPTIONS should be accepted");
        p = p.on_request("SETUP").expect("SETUP should be accepted");
        p = p.on_request("PLAY").expect("PLAY should be accepted");
        p = p.on_request("GET_PARAMETER").expect("keepalive allowed");
        p = p.on_request("TEARDOWN").expect("TEARDOWN allowed");
        assert_eq!(p, ServerPhase::TornDown);
    }

    #[test]
    fn test_handshake_out_of_order_rejected() {
        // PLAY before SETUP must be rejected.
        assert!(ServerPhase::AwaitingSetup.on_request("PLAY").is_none());
        // SETUP before OPTIONS must be rejected.
        assert!(ServerPhase::AwaitingOptions.on_request("SETUP").is_none());
        // PLAY before OPTIONS must be rejected.
        assert!(ServerPhase::AwaitingOptions.on_request("PLAY").is_none());
        // Any stray method before OPTIONS is rejected.
        assert!(ServerPhase::AwaitingOptions.on_request("GET_PARAMETER").is_none());
    }

    #[test]
    fn test_sink_format_validation() {
        // Advertise a CBP L3.1 1080p30 / 720p60 capability string.
        let adv = vec![
            "00 00 10 00 00000001 00000000 00000000 00 0000 0000 00 none none".to_string(),
        ];
        // Sink chooses a format within it (same profile/level, subset of res).
        let good = "00 00 10 00 00000001 00000000 00000000 00 0000 0000 00 none none";
        assert!(validate_sink_video_formats(&adv, good));

        // Sink demands a higher level than advertised -> reject.
        let too_high = "00 00 01 40 000000A0 00000000 00000000 00 0000 0000 00 none none";
        assert!(!validate_sink_video_formats(&adv, too_high));

        // Empty advertised set => anything accepted (no enforcement).
        assert!(validate_sink_video_formats(&[], too_high));
    }
}
