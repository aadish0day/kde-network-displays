use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use eframe::egui;
use tokio::sync::mpsc;
use tokio::io::{AsyncReadExt, AsyncBufReadExt, AsyncWriteExt};
use tracing::{info, error};

use crate::capture::ScreenCapture;
use crate::config::StreamConfig;
use crate::encoder::{EncodedPacket, Encoder};
use crate::virtual_display;
use crate::wfd::rtsp::{wfd_negotiate, WfdRtspDaemon};
use crate::wfd::WfdParams;
use crate::p2p::{P2PManager, P2PPeer};

const ADAWAY_BG: egui::Color32 = egui::Color32::from_rgb(246, 246, 246);
const WHITE: egui::Color32 = egui::Color32::WHITE;
const BORDER: egui::Color32 = egui::Color32::from_rgb(220, 220, 220);
const GRAY_TEXT: egui::Color32 = egui::Color32::from_rgb(100, 100, 100);
const ADAWAY_BLUE: egui::Color32 = egui::Color32::from_rgb(53, 132, 228);

#[derive(Debug, Clone, Copy, PartialEq)]
enum Page {
    Find,
    Connect,
    Stream,
    Error,
}

#[derive(Debug, Clone, Default)]
struct StreamStats {
    fps: f64,
    bitrate_kbps: f64,
    encode_latency_ms: f64,
    resolution: String,
    sink_name: String,
}

enum BgMessage {
    DiscoveryDone(Vec<P2PPeer>),
    StreamReady,
    Error(String),
    Stopped,
}

pub struct App {
    tk: tokio::runtime::Handle,
    page: Page,
    stats: Arc<Mutex<StreamStats>>,
    bg_tx: mpsc::UnboundedSender<BgMessage>,
    bg_rx: mpsc::UnboundedReceiver<BgMessage>,

    source_type: SourceType,
    manual_ip: String,
    show_manual: bool,
    enable_dummy: bool,
    p2p_init_failed: bool,

    discovered_peers: Vec<P2PPeer>,
    discovering: bool,
    selected_peer: Option<P2PPeer>,

    error_message: String,

    stop_flag: Arc<AtomicBool>,
    _bg_task: Option<tokio::task::JoinHandle<()>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum SourceType {
    Monitor,
    Window,
}

impl App {
    pub fn new(tk: tokio::runtime::Handle) -> Self {
        let (bg_tx, bg_rx) = mpsc::unbounded_channel();
        Self {
            tk,
            page: Page::Find,
            stats: Arc::new(Mutex::new(StreamStats::default())),
            bg_tx,
            bg_rx,
            source_type: SourceType::Monitor,
            manual_ip: String::new(),
            show_manual: false,
            enable_dummy: false,
            p2p_init_failed: false,
            discovered_peers: vec![],
            discovering: false,
            selected_peer: None,
            error_message: String::new(),
            stop_flag: Arc::new(AtomicBool::new(false)),
            _bg_task: None,
        }
    }

    fn start_discovery(&mut self) {
        if self.discovering {
            return;
        }
        self.discovering = true;
        self.p2p_init_failed = false;
        self.discovered_peers.clear();
        self.selected_peer = None;

        let bg_tx = self.bg_tx.clone();
        let enable_dummy = self.enable_dummy;

        self.tk.spawn(async move {
            let mut peers = Vec::new();

            if enable_dummy {
                info!("Discovery: Injecting Dummy Samsung Tab for local testing");
                peers.push(P2PPeer {
                    path: "/dummy".to_string(),
                    name: "Dummy Samsung Tab (Localhost)".to_string(),
                    mac_address: "00:11:22:33:44:55".to_string(),
                    wfd_ies: vec![],
                });
            }

            match P2PManager::new().await {
                Ok(manager) => {
                    let source_dev_info = crate::wfd::ie::WfdDeviceInfo {
                        device_type: 0,
                        session_avail: 1,
                        hdcp_supported: false,
                        control_port: 7236,
                        max_throughput: 200,
                    };
                    let raw_ies = crate::wfd::ie::serialize_wfd_subelements(&[
                        source_dev_info.to_subelement()
                    ]);
                    let _ = manager.set_global_wfd_ies(&raw_ies).await;

                    if let Err(e) = manager.start_find(10).await {
                        info!("P2P start_find not supported or failed (likely running as VM/no physical Wi-Fi): {e}");
                    } else {
                        let scan_start = Instant::now();
                        let mut found_peers = std::collections::HashMap::new();
                        while scan_start.elapsed() < std::time::Duration::from_secs(10) {
                            if let Ok(list) = manager.get_wfd_peers().await {
                                for p in list {
                                    found_peers.insert(p.mac_address.clone(), p);
                                }
                            }
                            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                        }
                        let _ = manager.stop_find().await;
                        peers.extend(found_peers.into_values());
                    }
                }
                Err(e) => {
                    info!("NetworkManager P2P manager init failed (normal on VM or non-Linux): {e}");
                }
            }

            let _ = bg_tx.send(BgMessage::DiscoveryDone(peers));
        });
    }

    fn start_stream(&mut self) {
        let peer = self.selected_peer.clone();
        if peer.is_none() && self.manual_ip.is_empty() {
            return;
        }

        let peer_name = peer.as_ref()
            .map(|p| p.name.clone())
            .unwrap_or_else(|| self.manual_ip.clone());

        self.stats.lock().unwrap().sink_name = peer_name.clone();
        self.page = Page::Connect;
        self.stop_flag.store(false, Ordering::SeqCst);

        let stop = self.stop_flag.clone();
        let stats = self.stats.clone();
        let bg_tx = self.bg_tx.clone();
        let manual_ip = self.manual_ip.clone();
        let wfd_port = StreamConfig::default().wfd_port;

        self._bg_task = Some(self.tk.spawn(async move {
            let mut sink_addr = manual_ip;
            let mut local_ip = "127.0.0.1".to_string();
            let is_dummy = peer.as_ref().map(|p| p.path == "/dummy").unwrap_or(false);

            let listener = match tokio::net::TcpListener::bind("0.0.0.0:7236").await {
                Ok(l) => l,
                Err(e) => {
                    let _ = bg_tx.send(BgMessage::Error(format!("Failed to bind RTSP server port 7236: {e}")));
                    return;
                }
            };

            if let Some(p) = peer {
                if is_dummy {
                    info!("Phase 1 (Dummy): Bypassing P2P group formation, returning loopback");
                    sink_addr = "127.0.0.1".to_string();
                    local_ip = "127.0.0.1".to_string();
                    tokio::spawn(run_dummy_sink_rtsp_client(wfd_port));
                } else {
                    info!("Phase 1: Starting NetworkManager P2P group formation with {} ({})", p.name, p.mac_address);
                    let manager = match P2PManager::new().await {
                        Ok(m) => m,
                        Err(e) => {
                            let _ = bg_tx.send(BgMessage::Error(format!("Couldn't pair with {}: {e}", p.name)));
                            return;
                        }
                    };

                    let source_dev_info = crate::wfd::ie::WfdDeviceInfo {
                        device_type: 0,
                        session_avail: 1,
                        hdcp_supported: false,
                        control_port: 7236,
                        max_throughput: 200,
                    };
                    let raw_ies = crate::wfd::ie::serialize_wfd_subelements(&[
                        source_dev_info.to_subelement()
                    ]);

                    match manager.connect_peer(&p, &raw_ies).await {
                        Ok((iface, lip, pip)) => {
                            info!("P2P active on iface {}. Local IP: {}, Peer IP: {}", iface, lip, pip);
                            sink_addr = pip;
                            local_ip = lip;
                        }
                        Err(e) => {
                            error!("P2P pairing failed: {e}");
                            let _ = bg_tx.send(BgMessage::Error(format!("Couldn't pair with {}", p.name)));
                            return;
                        }
                    }
                }
            }

            info!("Waiting for RTSP connection from sink on port 7236...");
            let (stream, peer_addr) = match tokio::time::timeout(std::time::Duration::from_secs(20), listener.accept()).await {
                Ok(Ok((s, a))) => (s, a),
                Ok(Err(e)) => {
                    let _ = bg_tx.send(BgMessage::Error(format!("RTSP accept failed: {e}")));
                    return;
                }
                Err(_) => {
                    let _ = bg_tx.send(BgMessage::Error("Timeout waiting for sink to connect to RTSP server".to_string()));
                    return;
                }
            };

            sink_addr = peer_addr.ip().to_string();
            info!("Accepted RTSP connection from sink at {}", sink_addr);

            info!("Phase 2: Initiating RTSP negotiation over accepted stream...");
            let config = StreamConfig {
                sink_addr: sink_addr.clone(),
                ..Default::default()
            };
            let params = WfdParams::default();

            let (negotiated, stream) = match wfd_negotiate(stream, &local_ip, &config, &params).await {
                Ok((n, s)) => (n, s),
                Err(e) => {
                    error!("RTSP negotiation failed: {e}");
                    let target_name = stats.lock().unwrap().sink_name.clone();
                    let _ = bg_tx.send(BgMessage::Error(format!("Couldn't negotiate capabilities with {target_name}: {e}")));
                    return;
                }
            };

            info!("Negotiated: {}x{}@{} on RTP port {}",
                negotiated.resolution.width,
                negotiated.resolution.height,
                negotiated.resolution.fps,
                negotiated.rtp_port,
            );

            let res_w = negotiated.resolution.width;
            let res_h = negotiated.resolution.height;
            let res_fps = negotiated.resolution.fps;

            info!("VKMS setup...");
            if let Err(e) = virtual_display::setup_virtual_display(&config).await {
                let _ = bg_tx.send(BgMessage::Error(format!("VKMS: {e}")));
                return;
            }
            virtual_display::configure_virtual_output(res_w, res_h);

            info!("Initializing encoder...");
            let mut enc = match Encoder::new(
                res_w, res_h, config.bitrate, res_fps, &config.encoder,
            ) {
                Ok(e) => e,
                Err(e) => {
                    let _ = bg_tx.send(BgMessage::Error(format!("Encoder: {e}")));
                    return;
                }
            };

            info!("Starting capture...");
            let mut capture = match ScreenCapture::new().await {
                Ok(c) => c,
                Err(e) => {
                    let _ = bg_tx.send(BgMessage::Error(format!("Capture init: {e}")));
                    return;
                }
            };
            if let Err(e) = capture.start_capture().await {
                let _ = bg_tx.send(BgMessage::Error(format!("Capture start: {e}")));
                return;
            }

            let (enc_tx, enc_rx) = mpsc::channel::<EncodedPacket>(8);
            let mut daemon = WfdRtspDaemon::new(config.clone(), sink_addr.clone());
            daemon.start_server_with_stream(stream, enc_rx).await;

            let _ = bg_tx.send(BgMessage::StreamReady);
            {
                let mut s = stats.lock().unwrap();
                s.resolution = format!("{}x{}@{}", res_w, res_h, res_fps);
            }

            let mut frame_count: u64 = 0;
            let mut byte_count: u64 = 0;
            let mut last_stats = Instant::now();

            loop {
                tokio::select! {
                    Some(frame) = capture.rx.recv() => {
                        let t0 = Instant::now();
                        match enc.encode(&frame) {
                            Ok(Some(pkt)) => {
                                let elapsed = t0.elapsed().as_secs_f64() * 1000.0;
                                byte_count += pkt.data.len() as u64;
                                let _ = enc_tx.try_send(pkt);
                                frame_count += 1;

                                let now = Instant::now();
                                if now.duration_since(last_stats).as_secs_f64() >= 1.0 {
                                    let dt = now.duration_since(last_stats).as_secs_f64();
                                    if let Ok(mut s) = stats.lock() {
                                        s.fps = frame_count as f64 / dt;
                                        s.bitrate_kbps = (byte_count as f64 * 8.0) / (dt * 1000.0);
                                        s.encode_latency_ms = elapsed;
                                    }
                                    frame_count = 0;
                                    byte_count = 0;
                                    last_stats = now;
                                }
                            }
                            Ok(None) => {}
                            Err(e) => tracing::error!("Encode: {e}"),
                        }
                    }
                    _ = async {
                        while !stop.load(Ordering::SeqCst) {
                            tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
                        }
                    } => {
                        info!("Stop stream signal received");
                        capture.stop();
                        let _ = bg_tx.send(BgMessage::Stopped);
                        break;
                    }
                }
            }
            info!("Session ended");
        }));
    }

    fn stop_stream(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        ctx.request_repaint();

        let mut visuals = egui::Visuals::light();
        visuals.panel_fill = ADAWAY_BG;
        visuals.window_fill = ADAWAY_BG;
        visuals.widgets.active.bg_fill = ADAWAY_BLUE;
        visuals.widgets.active.fg_stroke = egui::Stroke::new(1.0, egui::Color32::WHITE);
        visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(225, 225, 225);
        visuals.widgets.inactive.bg_fill = WHITE;
        visuals.widgets.inactive.corner_radius = egui::CornerRadius::same(6);
        visuals.widgets.hovered.corner_radius = egui::CornerRadius::same(6);
        visuals.widgets.active.corner_radius = egui::CornerRadius::same(6);
        ctx.set_visuals(visuals);

        while let Ok(msg) = self.bg_rx.try_recv() {
            match msg {
                BgMessage::DiscoveryDone(peers) => {
                    self.discovering = false;
                    self.discovered_peers = peers;
                    if self.discovered_peers.is_empty() && !self.enable_dummy {
                        self.p2p_init_failed = true;
                    }
                    info!("Discovery done: {} peer(s) found", self.discovered_peers.len());
                }
                BgMessage::StreamReady => {
                    self.page = Page::Stream;
                    info!("Streaming ready");
                }
                BgMessage::Error(e) => {
                    self.error_message = e;
                    self.page = Page::Error;
                }
                BgMessage::Stopped => {
                    self.page = Page::Find;
                    info!("Stream stopped by user");
                }
            }
        }

        egui::TopBottomPanel::top("header")
            .frame(egui::Frame::NONE
                .fill(WHITE)
                .stroke(egui::Stroke::new(1.0, BORDER))
                .inner_margin(egui::Margin::symmetric(16, 10))
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if self.page != Page::Find {
                        if ui.button("\u{23f4}").clicked() {
                            self.page = Page::Find;
                            self.stop_stream();
                        }
                    }
                    ui.with_layout(egui::Layout::centered_and_justified(egui::Direction::LeftToRight), |ui| {
                        ui.label(egui::RichText::new("Network Displays").strong().size(15.0));
                    });
                });
            });

        match self.page {
            Page::Find => self.ui_find(ctx),
            Page::Connect => self.ui_connect(ctx),
            Page::Stream => self.ui_stream(ctx),
            Page::Error => self.ui_error(ctx),
        }
    }
}

fn card(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::NONE
        .fill(WHITE)
        .stroke(egui::Stroke::new(1.0, BORDER))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(0, 0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add_contents(ui);
        });
}

impl App {
    fn ui_find(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(16.0);

            if self.p2p_init_failed && self.discovered_peers.is_empty() && !self.enable_dummy {
                ui.vertical_centered(|ui| {
                    ui.add_space(40.0);
                    ui.label(egui::RichText::new("\u{1f5e7}").size(60.0).color(egui::Color32::from_rgb(150, 150, 150)));
                    ui.add_space(12.0);
                    ui.label(egui::RichText::new("No Wi-Fi P2P Adapter Found").strong().size(18.0));
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new("No usable wireless adapters were found. Please verify that Wi-Fi is enabled and Wi-Fi P2P operations are available in both NetworkManager and wpa_supplicant.")
                            .color(GRAY_TEXT)
                            .size(13.0)
                    );
                    ui.add_space(24.0);
                    ui.checkbox(&mut self.enable_dummy, "Enable Dummy Sink");
                    ui.add_space(8.0);
                    if ui.button("Retry Scan").clicked() {
                        self.start_discovery();
                    }
                });
                return;
            }

            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Available Video Sinks").strong().size(14.0));
                if self.discovering {
                    ui.add(egui::Spinner::new());
                } else {
                    if ui.button("Scan").clicked() {
                        self.start_discovery();
                    }
                }
            });

            ui.add_space(8.0);

            card(ui, |ui| {
                egui::ScrollArea::vertical().max_height(160.0).show(ui, |ui| {
                    if self.discovered_peers.is_empty() {
                        ui.vertical_centered(|ui| {
                            ui.add_space(16.0);
                            ui.colored_label(GRAY_TEXT, "No devices found nearby. Check 'Dummy Mode' and click Scan to test loopback.");
                            ui.add_space(16.0);
                        });
                    } else {
                        let peers = self.discovered_peers.clone();
                        for (i, peer) in peers.iter().enumerate() {
                            let selected = self.selected_peer.as_ref().map_or(false, |p| p.mac_address == peer.mac_address);
                            let bg = if selected { ADAWAY_BLUE } else { egui::Color32::TRANSPARENT };
                            let fg = if selected { egui::Color32::WHITE } else { egui::Color32::BLACK };
                            let response = egui::Frame::NONE
                                .fill(bg)
                                .inner_margin(egui::Margin::symmetric(12, 8))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(egui::RichText::new("\u{1f5a5}").color(fg));
                                        ui.add_space(4.0);
                                        ui.label(egui::RichText::new(&peer.name).color(fg));
                                    });
                                });
                            let sense = ui.interact(response.response.rect, ui.next_auto_id(), egui::Sense::click());
                            if sense.clicked() {
                                self.selected_peer = Some(peer.clone());
                                self.start_stream();
                            }
                            if i < peers.len() - 1 {
                                ui.separator();
                            }
                        }
                    }
                });
            });

            ui.add_space(12.0);

            card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.checkbox(&mut self.enable_dummy, "Dummy");
                    });
                });
            });
        });
    }

    fn ui_connect(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(32.0);
            ui.vertical_centered(|ui| {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new());
                    ui.add_space(8.0);
                    let name = self.stats.lock().unwrap().sink_name.clone();
                    ui.label(egui::RichText::new(format!("Connecting to {name}")).strong().size(15.0));
                });

                ui.add_space(20.0);

                card(ui, |ui| {
                    let name = self.stats.lock().unwrap().sink_name.clone();
                    ui.horizontal(|ui| {
                        ui.label("\u{1f5a5}");
                        ui.add_space(8.0);
                        ui.label(&name);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.colored_label(GRAY_TEXT, "Connecting\u{2026}");
                        });
                    });
                });

                ui.add_space(24.0);
                if ui.button("Cancel").clicked() {
                    self.stop_stream();
                }
            });
        });
    }

    fn ui_stream(&mut self, ctx: &egui::Context) {
        let stats = self.stats.lock().unwrap().clone();

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(format!("Streaming to {}", stats.sink_name)).strong().size(15.0));
                });

                ui.add_space(16.0);

                card(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("\u{1f5a5}");
                        ui.add_space(8.0);
                        ui.label(&stats.sink_name);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.colored_label(GRAY_TEXT, "Streaming\u{2026}");
                        });
                    });
                });

                ui.add_space(16.0);

                card(ui, |ui| {
                    egui::Grid::new("stream_details")
                        .striped(true)
                        .min_col_width(120.0)
                        .show(ui, |ui| {
                            ui.label("Resolution:");
                            ui.label(&stats.resolution);
                            ui.end_row();
                            ui.label("Framerate:");
                            ui.label(format!("{:.1} fps", stats.fps));
                            ui.end_row();
                            ui.label("Bitrate:");
                            ui.label(format!("{:.0} kbps", stats.bitrate_kbps));
                            ui.end_row();
                            ui.label("Latency:");
                            ui.label(format!("{:.1} ms", stats.encode_latency_ms));
                            ui.end_row();
                        });
                });

                ui.add_space(28.0);
                if ui.button("Disconnect").clicked() {
                    self.stop_stream();
                }
            });
        });
    }

    fn ui_error(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Error").strong().size(15.0));
                });

                ui.add_space(12.0);

                card(ui, |ui| {
                    let name = self.stats.lock().unwrap().sink_name.clone();
                    ui.horizontal(|ui| {
                        ui.label("\u{1f5a5}");
                        ui.add_space(8.0);
                        ui.label(&name);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.colored_label(egui::Color32::from_rgb(200, 50, 50), "Error");
                        });
                    });
                });

                ui.add_space(16.0);

                card(ui, |ui| {
                    ui.colored_label(egui::Color32::from_rgb(180, 50, 50), &self.error_message);
                });

                ui.add_space(24.0);
                if ui.button("Return").clicked() {
                    self.page = Page::Find;
                }
            });
        });
    }
}

async fn run_dummy_sink_rtsp_client(_wfd_port: u16) {
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let stream = loop {
        match tokio::net::TcpStream::connect("127.0.0.1:7236").await {
            Ok(s) => break s,
            Err(_) => {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }
    };

    let (reader, mut writer) = stream.into_split();
    let mut reader = tokio::io::BufReader::new(reader);
    let mut line = String::new();

    loop {
        line.clear();
        if reader.read_line(&mut line).await.is_err() || line == "\r\n" || line == "\n" {
            break;
        }
    }
    let _ = writer.write_all(b"RTSP/1.0 200 OK\r\nPublic: org.wfa.wfd1.0, SETUP, PLAY, TEARDOWN, GET_PARAMETER, SET_PARAMETER\r\nRequire: org.wfa.wfd1.0\r\nCSeq: 1\r\n\r\n").await;
    let _ = writer.flush().await;

    let _ = writer.write_all(b"OPTIONS rtsp://localhost/wfd1.0 RTSP/1.0\r\nCSeq: 1\r\nRequire: org.wfa.wfd1.0\r\n\r\n").await;
    let _ = writer.flush().await;

    loop {
        line.clear();
        if reader.read_line(&mut line).await.is_err() || line == "\r\n" || line == "\n" {
            break;
        }
    }

    loop {
        line.clear();
        if reader.read_line(&mut line).await.is_err() || line == "\r\n" || line == "\n" {
            break;
        }
    }
    let mut body_buf = vec![0u8; 100];
    let _ = reader.read(&mut body_buf).await;

    let mock_m3_body = "wfd_video_formats: 00 00 30 00 00000001 00000000 00000000 00 0000 0000 00 none none\r\nwfd_audio_codecs: 00 00000003\r\nwfd_client_rtp_ports: RTP/AVP/UDP;unicast 16384 0 mode=play\r\n";
    let m3_resp = format!("RTSP/1.0 200 OK\r\nCSeq: 2\r\nContent-Type: text/parameters\r\nContent-Length: {}\r\n\r\n{}", mock_m3_body.len(), mock_m3_body);
    let _ = writer.write_all(m3_resp.as_bytes()).await;
    let _ = writer.flush().await;

    loop {
        line.clear();
        if reader.read_line(&mut line).await.is_err() || line == "\r\n" || line == "\n" {
            break;
        }
    }
    let mut body_buf = vec![0u8; 300];
    let _ = reader.read(&mut body_buf).await;

    let _ = writer.write_all(b"RTSP/1.0 200 OK\r\nCSeq: 3\r\n\r\n").await;
    let _ = writer.flush().await;

    loop {
        line.clear();
        if reader.read_line(&mut line).await.is_err() || line == "\r\n" || line == "\n" {
            break;
        }
    }
    let mut body_buf = vec![0u8; 100];
    let _ = reader.read(&mut body_buf).await;

    let _ = writer.write_all(b"RTSP/1.0 200 OK\r\nCSeq: 4\r\n\r\n").await;
    let _ = writer.flush().await;

    let setup_req = format!("SETUP rtsp://localhost/wfd1.0/streamid=0 RTSP/1.0\r\nCSeq: 1\r\nTransport: RTP/AVP/UDP;unicast;client_port=16384-16385;server_port=16384-16385\r\n\r\n");
    let _ = writer.write_all(setup_req.as_bytes()).await;
    let _ = writer.flush().await;

    loop {
        line.clear();
        if reader.read_line(&mut line).await.is_err() || line == "\r\n" || line == "\n" {
            break;
        }
    }

    let play_req = "PLAY rtsp://localhost/wfd1.0/streamid=0 RTSP/1.0\r\nCSeq: 2\r\nSession: 12345678\r\n\r\n";
    let _ = writer.write_all(play_req.as_bytes()).await;
    let _ = writer.flush().await;
}
