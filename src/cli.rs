//! Headless test harness for the Miracast-over-Infrastructure (MICE) path.
//!
//! Lets us exercise the full discovery → `SOURCE_READY` → RTSP M1–M5 flow from
//! the command line (no GUI/display needed) so protocol errors against a real
//! Samsung tablet are visible in the logs. Run with:
//!
//! ```text
//! RUST_LOG=debug cargo run -- --mice-test [scan_seconds]
//! ```

use std::time::Duration;

use mdns_sd::{ServiceDaemon, ServiceEvent};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tracing::{error, info};

use crate::config::Config;
use crate::encoder::EncodedPacket;
use crate::mice;
use crate::wfd::rtsp::{wfd_negotiate, RtspStepUpdate, WfdRtspDaemon};
use crate::wfd::WfdParams;

/// Enumerate *every* mDNS service type on the local network so we can see what
/// a Samsung tablet actually advertises (it may not use `_display._tcp`).
pub async fn run_headless_browse_all(ty: &str, secs: u64) -> anyhow::Result<()> {
    let daemon = ServiceDaemon::new()
        .map_err(|e| anyhow::anyhow!("mDNS daemon init failed: {e}"))?;
    let receiver = daemon
        .browse(ty)
        .map_err(|e| anyhow::anyhow!("mDNS browse failed: {e}"))?;

    println!("[browse] browsing {ty} for {secs}s ...");
    let start = std::time::Instant::now();
    loop {
        let remaining = match secs.checked_sub(start.elapsed().as_secs()) {
            Some(r) => r,
            None => break,
        };
        match tokio::time::timeout(
            Duration::from_secs(remaining.min(1)),
            receiver.recv_async(),
        )
        .await
        {
            Ok(Ok(ServiceEvent::ServiceFound(subtype, name))) => {
                println!("[browse] FOUND type={subtype} name={name}");
            }
            Ok(Ok(ServiceEvent::ServiceResolved(info))) => {
                let addrs: Vec<String> =
                    info.get_addresses().iter().map(|a| a.to_string()).collect();
                let props = format!("{:?}", info.get_properties());
                println!(
                    "[browse] RESOLVED {} -> port {} addrs={:?} txt={}",
                    info.get_fullname(),
                    info.get_port(),
                    addrs,
                    props
                );
            }
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                error!("mDNS recv error: {e}");
                break;
            }
            Err(_) => break,
        }
    }
    let _ = daemon.shutdown();
    Ok(())
}


pub async fn run_headless_mice_test(scan_secs: u64) -> anyhow::Result<()> {
    let config = Config::default();

    println!("[mice] scanning mDNS _display._tcp.local for {scan_secs}s ...");
    let sinks = mice::discover_mice_sinks(Duration::from_secs(scan_secs)).await?;
    if sinks.is_empty() {
        println!(
            "[mice] NO sinks discovered. Verify the tablet's Second Screen app is open \
             and both devices are on the same Wi-Fi."
        );
        return Ok(());
    }
    for s in &sinks {
        println!("[mice] found sink: {} ({})", s.name, s.path);
    }

    let peer = sinks.into_iter().next().unwrap();
    let sink_ip = peer
        .path
        .strip_prefix("mice://")
        .unwrap_or(&peer.mac_address)
        .to_string();

    let local_ip = match mice::local_ip_for(&sink_ip) {
        Ok(ip) => ip,
        Err(e) => {
            error!("local_ip_for failed: {e}");
            return Err(e);
        }
    };
    println!("[mice] local IP = {local_ip}, sink = {sink_ip}");

    let listener = TcpListener::bind(("0.0.0.0", config.rtsp_port)).await?;
    println!("[mice] RTSP server bound on 0.0.0.0:{}", config.rtsp_port);

    println!("[mice] sending SOURCE_READY to {sink_ip}:7250 ...");
    mice::send_source_ready(
        &sink_ip,
        config.rtsp_port,
        "KDE Second Screen",
        &uuid::Uuid::new_v4().to_string(),
    )
    .await?;

    println!("[mice] waiting for sink to connect back (20s) ...");
    let (stream, addr) = match tokio::time::timeout(Duration::from_secs(20), listener.accept()).await {
        Ok(Ok(v)) => {
            println!("[mice] sink connected from {}", v.1);
            v
        }
        Ok(Err(e)) => {
            error!("accept failed: {e}");
            return Err(anyhow::anyhow!("accept failed: {e}"));
        }
        Err(_) => {
            println!(
                "[mice] TIMEOUT: sink never connected back. Either SOURCE_READY was \
                 rejected, or the RTSP-Port TLV byte order is wrong on the tablet."
            );
            return Ok(());
        }
    };

    let (step_tx, mut step_rx) = mpsc::unbounded_channel::<RtspStepUpdate>();
    tokio::spawn(async move {
        while let Some(s) = step_rx.recv().await {
            println!("[rtsp] step: {s:?}");
        }
    });

    let params = WfdParams::default();
    println!("[rtsp] running M1–M5 negotiation ...");
    match wfd_negotiate(stream, &local_ip, &config, &params, step_tx).await {
        Ok((neg, stream)) => {
            println!(
                "[rtsp] NEGOTIATION OK: {}x{}@{} rtp_port={}",
                neg.resolution.width, neg.resolution.height, neg.resolution.fps, neg.rtp_port
            );
            // Drive the sink-side SETUP/PLAY with an empty packet channel so we
            // can observe whether the tablet reaches PLAY (media path is the
            // next step; connection success is what we're debugging here).
            let (_tx, rx) = mpsc::channel::<EncodedPacket>(8);
            let mut daemon = WfdRtspDaemon::new(&config, addr.ip().to_string());
            daemon.start_server_with_stream(stream, rx).await;
            println!("[rtsp] server-side handling started; waiting for sink SETUP/PLAY (30s) ...");
            tokio::time::sleep(Duration::from_secs(30)).await;
            println!("[rtsp] done waiting.");
        }
        Err(e) => {
            error!("negotiation failed: {e}");
            println!("[rtsp] NEGOTIATION FAILED: {e}");
        }
    }
    Ok(())
}
