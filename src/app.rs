//! Application state machine and egui UI.
//!
//! Owns `AppPage` state and channels from `p2p.rs`, `wfd/rtsp.rs`, and `encoder.rs` stats.
//!
//! Full connect flow:
//! `Scan` → user picks peer → `p2p::connect()` → on P2P link up, start RTSP server
//! and wait for sink to drive M1–M5 → on M5 trigger, start `virtual_display` (if configured)
//! → `capture` → `encoder` → `wfd::stream` → move to `Streaming`.
//!
//! Any stage failure moves to `Error(message)` and unwinds every stage already started,
//! in reverse order. Must not block the UI thread; all stage transitions happen on tokio
//! tasks communicating back via channels + `request_repaint`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use eframe::egui;
use tokio::sync::mpsc;
use tracing::{error, info, warn};

use crate::capture::ScreenCapture;
use crate::config::Config;
use crate::encoder::{EncodedPacket, Encoder};
use crate::mice;
use crate::p2p::{P2PManager, P2PPeer, PeerTransport};
use crate::virtual_display;
use crate::wfd::rtsp::{wfd_negotiate, RtspStepUpdate, WfdRtspDaemon};
use crate::wfd::WfdParams;

// ── Colors ──

const ACCENT: egui::Color32 = egui::Color32::from_rgb(53, 132, 228);
const ACCENT_HOVER: egui::Color32 = egui::Color32::from_rgb(38, 114, 210);
const BG_DARK: egui::Color32 = egui::Color32::from_rgb(30, 30, 30);
const CARD_BG: egui::Color32 = egui::Color32::from_rgb(42, 42, 42);
const CARD_BORDER: egui::Color32 = egui::Color32::from_rgb(60, 60, 60);
const TEXT_PRIMARY: egui::Color32 = egui::Color32::from_rgb(240, 240, 240);
const TEXT_SECONDARY: egui::Color32 = egui::Color32::from_rgb(160, 160, 160);
const ERROR_COLOR: egui::Color32 = egui::Color32::from_rgb(224, 68, 68);
const SUCCESS_COLOR: egui::Color32 = egui::Color32::from_rgb(46, 194, 126);

// ── State Machine ──

/// Application page state machine.
/// Transitions are driven by background task messages via `BgMessage`.
#[derive(Debug, Clone, PartialEq)]
enum AppPage {
    /// No P2P-capable Wi-Fi adapter found. Polls periodically.
    NoAdapter,
    /// List of discovered WFD sinks with Scan button.
    Sinks,
    /// P2P pairing + RTSP M1–M5 negotiation in progress.
    Connecting,
    /// Actively streaming to the sink.
    Streaming,
    /// An error occurred; shows message + Return button.
    Error(String),
}

/// Live streaming statistics.
#[derive(Debug, Clone, Default)]
struct StreamStats {
    fps: f64,
    bitrate_kbps: f64,
    encode_latency_ms: f64,
    rtp_latency_ms: f64,
    resolution: String,
    sink_name: String,
}

/// Messages from background tasks to the UI.
enum BgMessage {
    /// P2P adapter check result.
    AdapterAvailable(bool),
    /// Discovery completed with list of peers.
    DiscoveryDone(Vec<P2PPeer>),
    /// Live peer discovered during scan (stream in as they arrive).
    PeerFound(P2PPeer),
    /// RTSP negotiation step update for the Connecting page.
    RtspStep(RtspStepUpdate),
    /// Stream is ready, transition to Streaming page.
    StreamReady,
    /// An error occurred.
    Error(String),
    /// Stream stopped cleanly.
    Stopped,
}

pub struct App {
    tk: tokio::runtime::Handle,
    config: Config,
    page: AppPage,
    stats: Arc<Mutex<StreamStats>>,
    bg_tx: mpsc::UnboundedSender<BgMessage>,
    bg_rx: mpsc::UnboundedReceiver<BgMessage>,

    // Adapter polling
    adapter_check_pending: bool,
    last_adapter_check: Instant,

    // Discovery state
    enable_dummy: bool,
    enable_mice: bool,
    discovered_peers: Vec<P2PPeer>,
    discovering: bool,
    selected_peer: Option<P2PPeer>,

    // Connection state
    connect_steps: Vec<String>,
    current_step: String,

    // Streaming control
    stop_flag: Arc<AtomicBool>,
    _bg_task: Option<tokio::task::JoinHandle<()>>,
}

impl App {
    pub fn new(tk: tokio::runtime::Handle, config: Config) -> Self {
        let (bg_tx, bg_rx) = mpsc::unbounded_channel();

        // Start initial adapter check
        let tx = bg_tx.clone();
        tk.spawn(async move {
            let has_adapter = check_p2p_adapter().await;
            let _ = tx.send(BgMessage::AdapterAvailable(has_adapter));
        });

        Self {
            tk,
            config,
            page: AppPage::NoAdapter, // Start here, transition when adapter check completes
            stats: Arc::new(Mutex::new(StreamStats::default())),
            bg_tx,
            bg_rx,
            adapter_check_pending: true,
            last_adapter_check: Instant::now(),
            enable_dummy: false,
            enable_mice: false,
            discovered_peers: vec![],
            discovering: false,
            selected_peer: None,
            connect_steps: vec![],
            current_step: String::new(),
            stop_flag: Arc::new(AtomicBool::new(false)),
            _bg_task: None,
        }
    }

    fn start_discovery(&mut self) {
        if self.discovering {
            return;
        }
        self.discovering = true;
        self.discovered_peers.clear();
        self.selected_peer = None;

        let bg_tx = self.bg_tx.clone();
        let enable_dummy = self.enable_dummy;
        let enable_mice = self.enable_mice;

        info!("Starting WFD peer discovery");

        self.tk.spawn(async move {
            let mut peers = Vec::new();

            if enable_dummy {
                info!("Discovery: Injecting Dummy Samsung Tab for local testing");
                let dummy = P2PPeer {
                    path: "/dummy".to_string(),
                    name: "Dummy Samsung Tab (Localhost)".to_string(),
                    mac_address: "00:11:22:33:44:55".to_string(),
                    wfd_ies: vec![],
                    transport: PeerTransport::Dummy,
                };
                let _ = bg_tx.send(BgMessage::PeerFound(dummy.clone()));
                peers.push(dummy);
            }

            // Miracast over Infrastructure: discover sinks via mDNS instead of
            // Wi-Fi Direct. No P2P group is formed.
            if enable_mice {
                info!("Discovery: MICE (mDNS _display._tcp) scan");
                match mice::discover_mice_sinks(std::time::Duration::from_secs(10)).await {
                    Ok(sinks) => {
                        for s in &sinks {
                            let _ = bg_tx.send(BgMessage::PeerFound(s.clone()));
                        }
                        peers.extend(sinks);
                    }
                    Err(e) => info!("MICE discovery failed: {e}"),
                }
                let _ = bg_tx.send(BgMessage::DiscoveryDone(peers));
                return;
            }

                match P2PManager::new().await {
                    Ok(manager) => {
                    // The WFD IE is delivered through NetworkManager's `wfd-ies`
                    // setting on the wifi-p2p connection at connect time (see
                    // `connect_peer`), exactly like gnome-network-displays — no
                    // root/wpa_cli/pkexec prompt required. We deliberately do NOT
                    // inject via the supplicant socket here, which would pop a
                    // password dialog and is unnecessary.

                    if let Err(e) = manager.start_find(10).await {
                        info!("P2P start_find failed: {e}");
                    } else {
                        let scan_start = Instant::now();
                        let mut found_peers = std::collections::HashMap::new();
                        while scan_start.elapsed() < std::time::Duration::from_secs(10) {
                            if let Ok(list) = manager.get_wfd_peers().await {
                                for p in list {
                                    if !found_peers.contains_key(&p.mac_address) {
                                        let _ = bg_tx.send(BgMessage::PeerFound(p.clone()));
                                        found_peers.insert(p.mac_address.clone(), p);
                                    }
                                }
                            }
                            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                        }
                        let _ = manager.stop_find().await;
                        peers.extend(found_peers.into_values());
                    }
                }
                Err(e) => {
                    info!("P2P manager init failed: {e}");
                }
            }

            let _ = bg_tx.send(BgMessage::DiscoveryDone(peers));
        });
    }

    fn start_stream(&mut self) {
        let peer = match self.selected_peer.clone() {
            Some(p) => p,
            None => return,
        };

        let peer_name = peer.name.clone();
        self.stats.lock().unwrap().sink_name = peer_name.clone();
        self.page = AppPage::Connecting;
        self.connect_steps.clear();
        self.current_step = "Initiating P2P connection...".into();
        self.stop_flag.store(false, Ordering::SeqCst);

        info!("Starting connection to {peer_name}");

        let stop = self.stop_flag.clone();
        let stats = self.stats.clone();
        let bg_tx = self.bg_tx.clone();
        let config = self.config.clone();

        self._bg_task = Some(self.tk.spawn(async move {
            if let Err(e) = run_stream_pipeline(peer, config, stop, stats, bg_tx.clone()).await {
                error!("Stream pipeline failed: {e:#}");
                let _ = bg_tx.send(BgMessage::Error(format!("{e:#}")));
            }
        }));
    }

    fn stop_stream(&mut self) {
        info!("User requested stream stop");
        self.stop_flag.store(true, Ordering::SeqCst);
    }

    fn return_to_sinks(&mut self) {
        self.stop_stream();
        self.connect_steps.clear();
        self.current_step.clear();
        self.page = AppPage::Sinks;
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Request periodic repaint for live stats and adapter polling
        ctx.request_repaint_after(std::time::Duration::from_millis(250));

        // Set up dark theme visuals
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = BG_DARK;
        visuals.window_fill = BG_DARK;
        visuals.widgets.active.bg_fill = ACCENT;
        visuals.widgets.active.fg_stroke = egui::Stroke::new(1.0, egui::Color32::WHITE);
        visuals.widgets.hovered.bg_fill = ACCENT_HOVER;
        visuals.widgets.inactive.bg_fill = egui::Color32::from_rgb(50, 50, 50);
        visuals.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, TEXT_PRIMARY);
        visuals.widgets.inactive.corner_radius = egui::CornerRadius::same(6);
        visuals.widgets.hovered.corner_radius = egui::CornerRadius::same(6);
        visuals.widgets.active.corner_radius = egui::CornerRadius::same(6);
        ctx.set_visuals(visuals);

        // Process background messages
        while let Ok(msg) = self.bg_rx.try_recv() {
            match msg {
                BgMessage::AdapterAvailable(available) => {
                    self.adapter_check_pending = false;
                    if available || self.enable_dummy {
                        if self.page == AppPage::NoAdapter {
                            info!("P2P adapter found, transitioning to Sinks page");
                            self.page = AppPage::Sinks;
                        }
                    } else {
                        info!("No P2P adapter found");
                        self.page = AppPage::NoAdapter;
                    }
                }
                BgMessage::PeerFound(peer) => {
                    if !self.discovered_peers.iter().any(|p| p.mac_address == peer.mac_address) {
                        info!("Peer discovered: {} ({})", peer.name, peer.mac_address);
                        self.discovered_peers.push(peer);
                    }
                }
                BgMessage::DiscoveryDone(peers) => {
                    self.discovering = false;
                    // Merge any peers not already in the list
                    for p in peers {
                        if !self.discovered_peers.iter().any(|ep| ep.mac_address == p.mac_address) {
                            self.discovered_peers.push(p);
                        }
                    }
                    info!("Discovery complete: {} peer(s) found", self.discovered_peers.len());
                }
                BgMessage::RtspStep(step) => {
                    let step_str = match &step {
                        RtspStepUpdate::WaitingForSink => "Waiting for sink to connect...".into(),
                        RtspStepUpdate::M1OptionsReceived => "M1: OPTIONS received from sink".into(),
                        RtspStepUpdate::M2OptionsSent => "M2: OPTIONS sent to sink".into(),
                        RtspStepUpdate::M3CapabilityExchange => "M3: Capability exchange".into(),
                        RtspStepUpdate::M4FormatNegotiated { resolution } => {
                            format!("M4: Format negotiated ({resolution})")
                        }
                        RtspStepUpdate::M5TriggerSetup => "M5: Trigger SETUP sent".into(),
                        RtspStepUpdate::SetupComplete => "SETUP complete".into(),
                        RtspStepUpdate::PlayStarted => "PLAY — streaming started".into(),
                        RtspStepUpdate::Error(e) => format!("RTSP Error: {e}"),
                    };
                    info!("RTSP step: {step_str}");
                    self.connect_steps.push(step_str.clone());
                    self.current_step = step_str;
                }
                BgMessage::StreamReady => {
                    info!("Stream ready, transitioning to Streaming page");
                    self.page = AppPage::Streaming;
                }
                BgMessage::Error(e) => {
                    error!("Background error: {e}");
                    self.page = AppPage::Error(e);
                }
                BgMessage::Stopped => {
                    info!("Stream stopped");
                    self.page = AppPage::Sinks;
                }
            }
        }

        // Periodic adapter polling when on NoAdapter page
        if self.page == AppPage::NoAdapter
            && !self.adapter_check_pending
            && self.last_adapter_check.elapsed() > std::time::Duration::from_secs(3)
        {
            self.last_adapter_check = Instant::now();
            self.adapter_check_pending = true;
            let tx = self.bg_tx.clone();
            self.tk.spawn(async move {
                let has = check_p2p_adapter().await;
                let _ = tx.send(BgMessage::AdapterAvailable(has));
            });
        }

        // Header bar
        egui::TopBottomPanel::top("header")
            .frame(
                egui::Frame::NONE
                    .fill(egui::Color32::from_rgb(36, 36, 36))
                    .stroke(egui::Stroke::new(1.0, CARD_BORDER))
                    .inner_margin(egui::Margin::symmetric(16, 10)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let show_back = matches!(
                        self.page,
                        AppPage::Connecting | AppPage::Streaming | AppPage::Error(_)
                    );
                    if show_back {
                        if ui
                            .button(egui::RichText::new("⏴").size(16.0).color(TEXT_PRIMARY))
                            .clicked()
                        {
                            self.return_to_sinks();
                        }
                        ui.add_space(8.0);
                    }
                    ui.with_layout(
                        egui::Layout::centered_and_justified(egui::Direction::LeftToRight),
                        |ui| {
                            ui.label(
                                egui::RichText::new("Network Displays")
                                    .strong()
                                    .size(15.0)
                                    .color(TEXT_PRIMARY),
                            );
                        },
                    );
                });
            });

        // Page content
        match self.page.clone() {
            AppPage::NoAdapter => self.ui_no_adapter(ctx),
            AppPage::Sinks => self.ui_sinks(ctx),
            AppPage::Connecting => self.ui_connecting(ctx),
            AppPage::Streaming => self.ui_streaming(ctx),
            AppPage::Error(msg) => self.ui_error(ctx, &msg),
        }
    }
}

// ── UI Helper Functions ──

fn card(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::NONE
        .fill(CARD_BG)
        .stroke(egui::Stroke::new(1.0, CARD_BORDER))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add_contents(ui);
        });
}

fn clamped_area(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    let width = ui.available_width().min(420.0);
    ui.allocate_ui_with_layout(
        egui::vec2(width, ui.available_height()),
        egui::Layout::top_down(egui::Align::Center),
        |ui| {
            egui::Frame::NONE
                .inner_margin(egui::Margin::symmetric(32, 32))
                .show(ui, |ui| {
                    ui.set_width(width - 64.0);
                    add_contents(ui);
                });
        },
    );
}

// ── Page Implementations ──

impl App {
    /// NoAdapter page: shown when no P2P Wi-Fi adapter is detected.
    /// Polls every 3 seconds so the user can plug in an adapter without restarting.
    fn ui_no_adapter(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(80.0);
                ui.label(
                    egui::RichText::new("📡")
                        .size(48.0)
                        .color(TEXT_SECONDARY),
                );
                ui.add_space(16.0);
                ui.label(
                    egui::RichText::new("No Wi‑Fi P2P Adapter Found")
                        .strong()
                        .size(16.0)
                        .color(TEXT_PRIMARY),
                );
                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new(
                        "No usable wireless adapters were found.\n\
                         Please verify that Wi‑Fi is enabled and Wi‑Fi P2P\n\
                         operations are available in NetworkManager.",
                    )
                    .color(TEXT_SECONDARY)
                    .size(13.0),
                );
                ui.add_space(16.0);
                if self.adapter_check_pending {
                    ui.add(egui::Spinner::new().size(20.0));
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new("Checking for adapters...")
                            .color(TEXT_SECONDARY)
                            .size(12.0),
                    );
                } else {
                    ui.label(
                        egui::RichText::new("Polling every 3 seconds...")
                            .color(TEXT_SECONDARY)
                            .size(12.0),
                    );
                }
                ui.add_space(16.0);
                ui.checkbox(&mut self.enable_dummy, "Enable dummy sink (testing)");
                if self.enable_dummy {
                    if ui.button("Continue with dummy").clicked() {
                        self.page = AppPage::Sinks;
                    }
                }
            });
        });
    }

    /// Sinks page: list of discovered WFD peers with Scan button.
    fn ui_sinks(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                clamped_area(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("Available Video Sinks")
                                .strong()
                                .size(14.0)
                                .color(TEXT_PRIMARY),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if self.discovering {
                                ui.add(egui::Spinner::new().size(16.0));
                                ui.label(
                                    egui::RichText::new("Scanning...")
                                        .color(TEXT_SECONDARY)
                                        .size(12.0),
                                );
                            } else if ui.button("Scan").clicked() {
                                self.start_discovery();
                            }
                        });
                    });

                    ui.add_space(8.0);

                    card(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .max_height(220.0)
                            .show(ui, |ui| {
                                if self.discovered_peers.is_empty() {
                                    ui.vertical_centered(|ui| {
                                        ui.add_space(20.0);
                                        ui.label(
                                            egui::RichText::new(if self.discovering {
                                                "Searching for devices..."
                                            } else {
                                                "No devices found. Click Scan to search."
                                            })
                                            .color(TEXT_SECONDARY),
                                        );
                                        ui.add_space(20.0);
                                    });
                                } else {
                                    let peers = self.discovered_peers.clone();
                                    for (i, peer) in peers.iter().enumerate() {
                                        let selected = self
                                            .selected_peer
                                            .as_ref()
                                            .map_or(false, |p| p.mac_address == peer.mac_address);

                                        let bg = if selected {
                                            ACCENT
                                        } else {
                                            egui::Color32::TRANSPARENT
                                        };
                                        let fg = TEXT_PRIMARY;
                                        let sub_fg = if selected {
                                            egui::Color32::from_rgb(200, 220, 255)
                                        } else {
                                            TEXT_SECONDARY
                                        };

                                        let response = egui::Frame::NONE
                                            .fill(bg)
                                            .corner_radius(egui::CornerRadius::same(4))
                                            .inner_margin(egui::Margin::symmetric(8, 6))
                                            .show(ui, |ui| {
                                                ui.vertical(|ui| {
                                                    ui.label(
                                                        egui::RichText::new(&peer.name)
                                                            .color(fg)
                                                            .size(14.0),
                                                    );
                                                    ui.label(
                                                        egui::RichText::new(&peer.mac_address)
                                                            .color(sub_fg)
                                                            .size(11.0),
                                                    );
                                                });
                                            });
                                        let sense = ui.interact(
                                            response.response.rect,
                                            ui.next_auto_id(),
                                            egui::Sense::click(),
                                        );
                                        if sense.clicked() {
                                            self.selected_peer = Some(peer.clone());
                                            self.start_stream();
                                        }

                                        if i < peers.len() - 1 {
                                            ui.add(egui::Separator::default().spacing(2.0));
                                        }
                                    }
                                }
                            });
                    });

                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.checkbox(&mut self.enable_mice, "Wi‑Fi network (MICE)");
                            ui.checkbox(&mut self.enable_dummy, "Dummy Sink");
                        });
                    });
                });
            });
        });
    }

    /// Connecting page: shows P2P pairing → RTSP M1–M5 as discrete steps.
    fn ui_connecting(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                clamped_area(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(18.0));
                        ui.add_space(8.0);
                        ui.label(
                            egui::RichText::new("Connecting")
                                .strong()
                                .size(16.0)
                                .color(TEXT_PRIMARY),
                        );
                    });

                    ui.add_space(12.0);

                    // Sink name card
                    card(ui, |ui| {
                        let name = self.stats.lock().unwrap().sink_name.clone();
                        ui.label(
                            egui::RichText::new(&name)
                                .size(14.0)
                                .color(TEXT_PRIMARY),
                        );
                        ui.label(
                            egui::RichText::new(&self.current_step)
                                .color(ACCENT)
                                .size(12.0),
                        );
                    });

                    ui.add_space(12.0);

                    // Step progress list
                    card(ui, |ui| {
                        ui.label(
                            egui::RichText::new("Negotiation Steps")
                                .strong()
                                .size(12.0)
                                .color(TEXT_SECONDARY),
                        );
                        ui.add_space(4.0);
                        for (i, step) in self.connect_steps.iter().enumerate() {
                            let is_current = i == self.connect_steps.len() - 1;
                            let icon = if is_current { "▸" } else { "✓" };
                            let color = if is_current { ACCENT } else { SUCCESS_COLOR };
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(icon)
                                        .color(color)
                                        .size(12.0),
                                );
                                ui.label(
                                    egui::RichText::new(step)
                                        .color(if is_current {
                                            TEXT_PRIMARY
                                        } else {
                                            TEXT_SECONDARY
                                        })
                                        .size(12.0),
                                );
                            });
                        }
                        if self.connect_steps.is_empty() {
                            ui.label(
                                egui::RichText::new("Initiating P2P connection...")
                                    .color(TEXT_SECONDARY)
                                    .size(12.0),
                            );
                        }
                    });

                    ui.add_space(20.0);
                    if ui.button("Cancel").clicked() {
                        self.return_to_sinks();
                    }
                });
            });
        });
    }

    /// Streaming page: live stats + Disconnect button.
    fn ui_streaming(&mut self, ctx: &egui::Context) {
        let stats = self.stats.lock().unwrap().clone();

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                clamped_area(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("●")
                                .color(SUCCESS_COLOR)
                                .size(14.0),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            egui::RichText::new("Streaming")
                                .strong()
                                .size(16.0)
                                .color(TEXT_PRIMARY),
                        );
                    });

                    ui.add_space(12.0);

                    // Sink info
                    card(ui, |ui| {
                        ui.label(
                            egui::RichText::new(&stats.sink_name)
                                .size(14.0)
                                .color(TEXT_PRIMARY),
                        );
                        ui.label(
                            egui::RichText::new(&stats.resolution)
                                .color(SUCCESS_COLOR)
                                .size(12.0),
                        );
                    });

                    ui.add_space(12.0);

                    // Stats grid
                    card(ui, |ui| {
                        egui::Grid::new("stream_stats")
                            .striped(true)
                            .min_col_width(140.0)
                            .show(ui, |ui| {
                                stat_row(ui, "Resolution", &stats.resolution);
                                stat_row(ui, "Framerate", &format!("{:.1} fps", stats.fps));
                                stat_row(
                                    ui,
                                    "Bitrate",
                                    &format!("{:.0} kbps", stats.bitrate_kbps),
                                );
                                stat_row(
                                    ui,
                                    "Encode Latency",
                                    &format!("{:.1} ms", stats.encode_latency_ms),
                                );
                                stat_row(
                                    ui,
                                    "RTP Latency",
                                    &format!("{:.1} ms", stats.rtp_latency_ms),
                                );
                            });
                    });

                    ui.add_space(20.0);
                    let btn = ui.button(
                        egui::RichText::new("Disconnect")
                            .size(14.0),
                    );
                    if btn.clicked() {
                        self.return_to_sinks();
                    }
                });
            });
        });
    }

    /// Error page: error message + Return button.
    fn ui_error(&mut self, ctx: &egui::Context, error_msg: &str) {
        let error_msg = error_msg.to_string();
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                clamped_area(ui, |ui| {
                    ui.label(
                        egui::RichText::new("Connection Failed")
                            .strong()
                            .size(16.0)
                            .color(ERROR_COLOR),
                    );

                    ui.add_space(12.0);

                    // Sink name
                    card(ui, |ui| {
                        let name = self.stats.lock().unwrap().sink_name.clone();
                        if !name.is_empty() {
                            ui.label(
                                egui::RichText::new(&name)
                                    .size(14.0)
                                    .color(TEXT_PRIMARY),
                            );
                        }
                        ui.label(
                            egui::RichText::new("Error")
                                .color(ERROR_COLOR)
                                .size(12.0),
                        );
                    });

                    ui.add_space(12.0);

                    // Error details
                    card(ui, |ui| {
                        ui.label(
                            egui::RichText::new(&error_msg)
                                .color(ERROR_COLOR)
                                .size(13.0),
                        );
                    });

                    ui.add_space(20.0);
                    if ui.button("Return").clicked() {
                        self.return_to_sinks();
                    }
                });
            });
        });
    }
}

fn stat_row(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.label(egui::RichText::new(label).color(TEXT_SECONDARY).size(13.0));
    ui.label(egui::RichText::new(value).color(TEXT_PRIMARY).size(13.0));
    ui.end_row();
}

// ── Background Pipeline ──

/// Check if a P2P Wi-Fi adapter is available via NetworkManager.
async fn check_p2p_adapter() -> bool {
    match P2PManager::new().await {
        Ok(manager) => {
            // Try to find a P2P device — if start_find succeeds or the device
            // type query returns a P2P device, we have an adapter
            match manager.start_find(1).await {
                Ok(_) => {
                    let _ = manager.stop_find().await;
                    true
                }
                Err(_) => false,
            }
        }
        Err(_) => false,
    }
}

/// The full streaming pipeline, run on a background tokio task.
/// Tears down in reverse order on failure or stop.
async fn run_stream_pipeline(
    peer: P2PPeer,
    config: Config,
    stop: Arc<AtomicBool>,
    stats: Arc<Mutex<StreamStats>>,
    bg_tx: mpsc::UnboundedSender<BgMessage>,
) -> anyhow::Result<()> {
    let transport = peer.transport;

    // ── Phase 1: RTSP server bind ──
    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{}", config.rtsp_port))
        .await
        .map_err(|e| anyhow::anyhow!("Failed to bind RTSP port {}: {e}", config.rtsp_port))?;

    // ── Phase 2: establish a path to the sink (P2P, MICE, or dummy) ──
    let mut local_ip = "127.0.0.1".to_string();
    let mut _active_conn_path: Option<String> = None;
    let mut mice_sink_ip: Option<String> = None;

    match transport {
        PeerTransport::Dummy => {
            info!("Phase 2 (Dummy): Bypassing P2P, returning loopback");
            tokio::spawn(run_dummy_sink_rtsp_client(config.rtsp_port));
        }
        PeerTransport::MICE => {
            let sink_ip = peer
                .path
                .strip_prefix("mice://")
                .unwrap_or(&peer.mac_address)
                .to_string();
            match mice::local_ip_for(&sink_ip) {
                Ok(lip) => {
                    info!("MICE: local IP reachable by sink {sink_ip} is {lip}");
                    local_ip = lip;
                }
                Err(e) => warn!("MICE: could not determine local IP: {e:#}"),
            }
            mice_sink_ip = Some(sink_ip);
        }
        PeerTransport::P2P => {
            info!(
                "Phase 2: P2P group formation with {} ({})",
                peer.name, peer.mac_address
            );
            let manager = P2PManager::new().await?;

            let raw_ies = crate::wfd_ie::serialize_wfd_subelements(&[
                crate::wfd_ie::default_source_device_info(config.rtsp_port, 200).to_subelement(),
            ]);

            // The WFD IE is carried by NetworkManager via the `wfd-ies`
            // setting on the wifi-p2p connection (see `connect_peer`), which
            // runs as the normal user — no root/pkexec prompt needed. We do
            // NOT inject via wpa_cli socket (that requires root and a password
            // prompt, and gnome-network-displays does not do it either).

            match manager.connect_peer(&peer, &raw_ies).await {
                Ok((iface, lip, pip, acp)) => {
                    info!("P2P active on {iface}. Local: {lip}, Peer: {pip}");
                    local_ip = lip;
                    _active_conn_path = Some(acp);
                }
                Err(e) => {
                    error!("P2P pairing failed: {e:#}");
                    return Err(anyhow::anyhow!("Couldn't pair with {}: {e:#}", peer.name));
                }
            }
        }
    }

    // ── Phase 2b: MICE signalling — tell the sink to connect back to our RTSP ──
    if let Some(sink_ip) = mice_sink_ip {
        let source_id = uuid::Uuid::new_v4().to_string();
        if let Err(e) = mice::send_source_ready(
            &sink_ip,
            config.rtsp_port,
            "KDE Second Screen",
            &source_id,
        )
        .await
        {
            return Err(anyhow::anyhow!("MICE SOURCE_READY failed: {e:#}"));
        }
    }

    // ── Phase 3: RTSP negotiation ──
    let _ = bg_tx.send(BgMessage::RtspStep(RtspStepUpdate::WaitingForSink));

    let (stream, peer_addr) = match tokio::time::timeout(
        std::time::Duration::from_secs(20),
        listener.accept(),
    )
    .await
    {
        Ok(Ok((s, a))) => (s, a),
        Ok(Err(e)) => return Err(anyhow::anyhow!("RTSP accept failed: {e}")),
        Err(_) => {
            return Err(anyhow::anyhow!(
                "Timeout waiting for sink to connect to RTSP server"
            ))
        }
    };

    info!("Accepted RTSP connection from {peer_addr}");

    let (step_tx, mut step_rx) = mpsc::unbounded_channel();
    let bg_tx_steps = bg_tx.clone();

    // Forward RTSP step updates to UI
    tokio::spawn(async move {
        while let Some(step) = step_rx.recv().await {
            let _ = bg_tx_steps.send(BgMessage::RtspStep(step));
        }
    });

    let params = WfdParams::default();
    let (negotiated, stream) = wfd_negotiate(stream, &local_ip, &config, &params, step_tx)
        .await
        .map_err(|e| anyhow::anyhow!("RTSP negotiation failed: {e}"))?;

    info!(
        "Negotiated: {}x{}@{} on RTP port {}",
        negotiated.resolution.width,
        negotiated.resolution.height,
        negotiated.resolution.fps,
        negotiated.rtp_port,
    );

    let res_w = negotiated.resolution.width;
    let res_h = negotiated.resolution.height;
    let res_fps = negotiated.resolution.fps;
    let sink_addr = peer_addr.ip().to_string();

    // ── Phase 4: Virtual display (if configured) ──
    // The RAII guard will restore state on drop
    let _vkms_guard = virtual_display::setup_virtual_display(&config).await?;
    if _vkms_guard.is_some() {
        virtual_display::configure_virtual_output(res_w, res_h, config.extend_position);
    }

    // ── Phase 5: Encoder ──
    info!("Initializing encoder: {}", config.encoder_backend);
    let mut enc = Encoder::new_with_fallback(
        res_w,
        res_h,
        config.bitrate_bps(),
        res_fps,
        &config.encoder_backend,
        None, // Use negotiated profile when available
    )?;

    // ── Phase 6: Capture ──
    info!("Starting screen capture");
    let mut capture = ScreenCapture::new().await?;
    capture.start_capture().await?;

    // ── Phase 7: RTP streaming ──
    let (enc_tx, enc_rx) = mpsc::channel::<EncodedPacket>(8);
    let mut daemon = WfdRtspDaemon::new(&config, sink_addr.clone());
    daemon.start_server_with_stream(stream, enc_rx).await;

    let _ = bg_tx.send(BgMessage::StreamReady);
    {
        let mut s = stats.lock().unwrap();
        s.resolution = format!("{res_w}x{res_h}@{res_fps}");
    }

    // ── Encode/stream loop ──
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
                        // Drop-and-log on backpressure rather than blocking
                        if enc_tx.try_send(pkt).is_err() {
                            tracing::warn!("RTP send queue full, dropping encoded frame");
                        }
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
                    Err(e) => tracing::error!("Encode error: {e:#}"),
                }
            }
            _ = async {
                while !stop.load(Ordering::SeqCst) {
                    tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
                }
            } => {
                info!("Stop signal received, tearing down pipeline");
                // Reverse-order teardown:
                // 1. Stop capture
                capture.stop();
                // 2. VKMS guard drops automatically (RAII)
                drop(_vkms_guard);
                // 3. P2P disconnect
                if let Some(acp) = _active_conn_path {
                    if let Ok(mgr) = P2PManager::new().await {
                        let _ = mgr.disconnect(&acp).await;
                    }
                }
                let _ = bg_tx.send(BgMessage::Stopped);
                break;
            }
        }
    }
    info!("Session ended");
    Ok(())
}

// ── Dummy sink for local testing ──

async fn run_dummy_sink_rtsp_client(wfd_port: u16) {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let stream = loop {
        match tokio::net::TcpStream::connect(format!("127.0.0.1:{wfd_port}")).await {
            Ok(s) => break s,
            Err(_) => {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }
    };

    let (reader, mut writer) = stream.into_split();
    let mut reader = tokio::io::BufReader::new(reader);
    let mut line = String::new();

    // Read source's M1 OPTIONS
    loop {
        line.clear();
        if reader.read_line(&mut line).await.is_err() || line == "\r\n" || line == "\n" {
            break;
        }
    }
    // Respond to M1
    let _ = writer.write_all(b"RTSP/1.0 200 OK\r\nPublic: org.wfa.wfd1.0, SETUP, PLAY, TEARDOWN, GET_PARAMETER, SET_PARAMETER\r\nRequire: org.wfa.wfd1.0\r\nCSeq: 1\r\n\r\n").await;
    let _ = writer.flush().await;

    // Send M2 OPTIONS to source
    let _ = writer.write_all(b"OPTIONS rtsp://localhost/wfd1.0 RTSP/1.0\r\nCSeq: 1\r\nRequire: org.wfa.wfd1.0\r\n\r\n").await;
    let _ = writer.flush().await;

    // Read M2 response
    loop {
        line.clear();
        if reader.read_line(&mut line).await.is_err() || line == "\r\n" || line == "\n" {
            break;
        }
    }

    // Read M3 GET_PARAMETER
    loop {
        line.clear();
        if reader.read_line(&mut line).await.is_err() || line == "\r\n" || line == "\n" {
            break;
        }
    }
    let mut body_buf = vec![0u8; 200];
    let _ = reader.read(&mut body_buf).await;

    // Respond to M3 with sink caps
    let mock_m3_body = "wfd_video_formats: 00 00 30 00 00000001 00000000 00000000 00 0000 0000 00 none none\r\nwfd_audio_codecs: 00 00000003\r\nwfd_client_rtp_ports: RTP/AVP/UDP;unicast 16384 0 mode=play\r\n";
    let m3_resp = format!(
        "RTSP/1.0 200 OK\r\nCSeq: 2\r\nContent-Type: text/parameters\r\nContent-Length: {}\r\n\r\n{}",
        mock_m3_body.len(),
        mock_m3_body
    );
    let _ = writer.write_all(m3_resp.as_bytes()).await;
    let _ = writer.flush().await;

    // Read M4 SET_PARAMETER
    loop {
        line.clear();
        if reader.read_line(&mut line).await.is_err() || line == "\r\n" || line == "\n" {
            break;
        }
    }
    let mut body_buf = vec![0u8; 500];
    let _ = reader.read(&mut body_buf).await;

    // Respond to M4
    let _ = writer
        .write_all(b"RTSP/1.0 200 OK\r\nCSeq: 3\r\n\r\n")
        .await;
    let _ = writer.flush().await;

    // Read M5 SET_PARAMETER (trigger SETUP)
    loop {
        line.clear();
        if reader.read_line(&mut line).await.is_err() || line == "\r\n" || line == "\n" {
            break;
        }
    }
    let mut body_buf = vec![0u8; 200];
    let _ = reader.read(&mut body_buf).await;

    // Respond to M5
    let _ = writer
        .write_all(b"RTSP/1.0 200 OK\r\nCSeq: 4\r\n\r\n")
        .await;
    let _ = writer.flush().await;

    // Send SETUP
    let setup_req = "SETUP rtsp://localhost/wfd1.0/streamid=0 RTSP/1.0\r\nCSeq: 1\r\nTransport: RTP/AVP/UDP;unicast;client_port=16384-16385;server_port=16384-16385\r\n\r\n";
    let _ = writer.write_all(setup_req.as_bytes()).await;
    let _ = writer.flush().await;

    // Read SETUP response
    loop {
        line.clear();
        if reader.read_line(&mut line).await.is_err() || line == "\r\n" || line == "\n" {
            break;
        }
    }

    // Send PLAY
    let play_req = "PLAY rtsp://localhost/wfd1.0/streamid=0 RTSP/1.0\r\nCSeq: 2\r\nSession: 12345678\r\n\r\n";
    let _ = writer.write_all(play_req.as_bytes()).await;
    let _ = writer.flush().await;
}
