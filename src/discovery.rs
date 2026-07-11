use std::time::Duration;

use mdns_sd::{ServiceDaemon, ServiceEvent};
use tokio::sync::mpsc;
use tracing::info;

#[derive(Debug, Clone)]
pub struct DiscoveredSink {
    pub name: String,
    pub addr: String,
    pub port: u16,
}

/// Browse for `_wfd._tcp` services on the local network for `timeout_secs`.
/// Results are sent through `tx` as they are resolved.
pub async fn discover_wfd_sinks(tx: mpsc::Sender<DiscoveredSink>, timeout_secs: u64) {
    let daemon = match ServiceDaemon::new() {
        Ok(d) => d,
        Err(e) => {
            info!("mDNS daemon init failed: {e}");
            return;
        }
    };

    let receiver = match daemon.browse("_wfd._tcp.local") {
        Ok(r) => r,
        Err(e) => {
            info!("mDNS browse _wfd._tcp failed: {e}");
            return;
        }
    };

    let deadline = std::time::Instant::now() + Duration::from_secs(timeout_secs);

    tokio::task::spawn_blocking(move || {
        loop {
            if std::time::Instant::now() >= deadline {
                break;
            }

            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let event = match receiver.recv_timeout(remaining) {
                Ok(e) => e,
                Err(_) => break,
            };

            match event {
                ServiceEvent::ServiceResolved(info) => {
                    let name = info.get_fullname().to_string();
                    let port = info.get_port();
                    for addr in info.get_addresses().iter() {
                        let addr_str = addr.to_string();
                        info!("Discovered WFD sink: {name} at {addr_str}:{port}");
                        let _ = tx.blocking_send(DiscoveredSink {
                            name: name.clone(),
                            addr: addr_str,
                            port,
                        });
                    }
                }
                _ => {}
            }
        }
    })
    .await
    .ok();
}
