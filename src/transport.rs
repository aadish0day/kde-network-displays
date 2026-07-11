use std::net::SocketAddr;

use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tracing::{info, warn};

use crate::encoder::EncodedPacket;

pub struct TcpSender {
    listener: TcpListener,
    clients: Vec<(tokio::net::TcpStream, SocketAddr)>,
    buf: Vec<u8>,
}

impl TcpSender {
    pub async fn bind(port: u16) -> anyhow::Result<Self> {
        let addr = format!("0.0.0.0:{port}");
        let listener = TcpListener::bind(&addr).await?;
        info!("TCP listening on {addr}");
        Ok(Self {
            listener,
            clients: vec![],
            buf: Vec::with_capacity(1024 * 64),
        })
    }

    pub async fn accept_new(&mut self) {
        match self.listener.accept().await {
            Ok((stream, addr)) => {
                info!("Android client connected: {addr}");
                if let Err(e) = stream.set_nodelay(true) {
                    warn!("set_nodelay failed: {e}");
                }
                self.clients.push((stream, addr));
            }
            Err(e) => warn!("Accept error: {e}"),
        }
    }

    pub fn send_frame(&mut self, pkt: &EncodedPacket) {
        let data = &pkt.data;
        let len = data.len() as u32 + 9;
        self.buf.clear();
        self.buf.extend_from_slice(&len.to_le_bytes());
        self.buf.extend_from_slice(&pkt.pts.to_le_bytes());
        self.buf.push(if pkt.keyframe { 1u8 } else { 0u8 });
        self.buf.extend_from_slice(data);

        let packet = &self.buf;
        self.clients.retain(|(stream, addr)| {
            match stream.try_write(packet) {
                Ok(n) if n == packet.len() => true,
                Ok(_) => {
                    warn!("Partial write to {addr}, dropping client");
                    false
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    warn!("Client {addr} congested, dropping");
                    false
                }
                Err(e) => {
                    warn!("Client {addr} error: {e}");
                    false
                }
            }
        });
    }

    pub fn client_count(&self) -> usize {
        self.clients.len()
    }
}

pub fn spawn_sender(
    port: u16,
    mut rx: mpsc::Receiver<EncodedPacket>,
    clients: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut sender = match TcpSender::bind(port).await {
            Ok(s) => s,
            Err(e) => {
                tracing::error!("Failed to bind TCP: {e}");
                return;
            }
        };

        loop {
            tokio::select! {
                _ = sender.accept_new() => {
                    clients.store(sender.client_count(), std::sync::atomic::Ordering::Relaxed);
                }
                Some(pkt) = rx.recv() => {
                    if sender.client_count() > 0 {
                        sender.send_frame(&pkt);
                    }
                    clients.store(sender.client_count(), std::sync::atomic::Ordering::Relaxed);
                }
                _ = async {
                    while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
                    }
                } => {
                    break;
                }
            }
        }

        info!("TCP sender stopped");
    })
}
