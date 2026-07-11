//! Wi-Fi Direct (P2P) management via NetworkManager + wpa_supplicant.
//!
//! Vendor-IE injection strategy (Samsung Smart View compatibility):
//! ------------------------------------------------------------------
//! Samsung's stock Miracast client is picky: it refuses to *list* a source
//! whose WFD Device Information IE is absent from P2P probe responses/beacons.
//! NetworkManager exposes the WFD IE only through the `wfd-ies` field of the
//! P2P connection setting (which we also set in `connect_peer`), but that is
//! not guaranteed to reach the already-running supplicant's probe responses.
//!
//! We therefore use the **preferred** two-pronged approach the spec calls for:
//!   1. Keep setting the D-Bus `fi.w1.wpa_supplicant1.WFDIEs` property
//!      (the same mechanism GNOME Network Displays relies on — it is proven
//!      against real hardware including Samsung), and
//!   2. ALSO talk to `wpa_supplicant` directly over its Unix control socket
//!      for the `P2P_SET vendor_elem` calls that pin the WFD IE into P2P
//!      probe responses (frame type 2) and beacons (frame type 0). This is
//!      the part NetworkManager does not expose over D-Bus, so we drive it
//!      through the control interface while still using NM D-Bus for scan,
//!      connect, and group lifecycle.
//!
//! This matches the reference repos: where the base approach and gnome-network-displays
//! disagree, we follow gnome-network-displays (which uses the `wfd-ies` NM setting +
//! supplicant `WFDIEs` property) and *add* the control-socket injection the spec
//! flags as non-optional for Samsung.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use zbus::{Connection, Proxy};
use zvariant::Value;
use anyhow::{Result, Context, bail};
use tracing::{debug, info, warn};

use crate::wfd_ie::{build_wfd_vendor_ie, default_source_device_info, parse_wfd_subelements, WfdDeviceInfo};

/// How a discovered sink is reached. P2P = Wi-Fi Direct (WFD vendor IE);
/// MICE = Miracast over Infrastructure (mDNS `_display._tcp` + TCP/7250
/// `SOURCE_READY`); Dummy = local loopback test sink.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerTransport {
    P2P,
    MICE,
    Dummy,
}

#[derive(Debug, Clone)]
pub struct P2PPeer {
    pub path: String,
    pub name: String,
    pub mac_address: String,
    pub wfd_ies: Vec<u8>,
    pub transport: PeerTransport,
}

pub struct P2PManager {
    conn: Connection,
}

impl P2PManager {
    pub async fn new() -> Result<Self> {
        let conn = Connection::system().await.context("Failed to connect to system D-Bus")?;
        Ok(Self { conn })
    }

    /// Set global WFD IEs on wpa_supplicant so that other devices discover us as a Source.
    pub async fn set_global_wfd_ies(&self, wfd_ies: &[u8]) -> Result<()> {
        let wpas_proxy = Proxy::new(
            &self.conn,
            "fi.w1.wpa_supplicant1",
            "/fi/w1/wpa_supplicant1",
            "org.freedesktop.DBus.Properties",
        ).await?;
        
        let val = Value::from(wfd_ies.to_vec());
        let args = ("fi.w1.wpa_supplicant1", "WFDIEs", val);
        match wpas_proxy.call::<_, _, ()>("Set", &args).await {
            Ok(_) => {
                info!("Successfully set global WFDIEs on wpa_supplicant");
                Ok(())
            }
            Err(e) => {
                warn!("Failed to set global WFDIEs on wpa_supplicant (might lack permissions or WFD support): {e}");
                Ok(()) // Treat as non-fatal warning
            }
        }
    }

    async fn get_p2p_device_path(&self) -> Result<zbus::zvariant::OwnedObjectPath> {
        let nm_proxy = Proxy::new(
            &self.conn,
            "org.freedesktop.NetworkManager",
            "/org/freedesktop/NetworkManager",
            "org.freedesktop.NetworkManager",
        ).await?;

        let devices: Vec<zbus::zvariant::OwnedObjectPath> = nm_proxy.call("GetDevices", &()).await?;
        for dev_path in devices {
            let dev_proxy = Proxy::new(
                &self.conn,
                "org.freedesktop.NetworkManager",
                &dev_path,
                "org.freedesktop.NetworkManager.Device",
            ).await?;
            let dev_type: u32 = dev_proxy.get_property("DeviceType").await?;
            if dev_type == 30 { // NM_DEVICE_TYPE_WIFI_P2P
                return Ok(dev_path);
            }
        }
        Err(anyhow::anyhow!("No WifiP2P device found managed by NetworkManager"))
    }

    pub async fn start_find(&self, timeout_secs: i32) -> Result<()> {
        let dev_path = self.get_p2p_device_path().await?;
        let p2p_proxy = Proxy::new(
            &self.conn,
            "org.freedesktop.NetworkManager",
            &dev_path,
            "org.freedesktop.NetworkManager.Device.WifiP2P",
        ).await?;

        let mut options = HashMap::new();
        options.insert("timeout".to_string(), Value::from(timeout_secs));

        let result = tokio::time::timeout(
            Duration::from_secs(5),
            p2p_proxy.call::<_, _, ()>("StartFind", &(options)),
        ).await;
        match result {
            Ok(Ok(_)) => {
                info!("P2P find started successfully");
                Ok(())
            }
            Ok(Err(e)) => Err(anyhow::anyhow!("P2P StartFind failed: {e}")),
            Err(_) => Err(anyhow::anyhow!("P2P StartFind timed out after 5 seconds")),
        }
    }

    pub async fn stop_find(&self) -> Result<()> {
        let dev_path = self.get_p2p_device_path().await?;
        let p2p_proxy = Proxy::new(
            &self.conn,
            "org.freedesktop.NetworkManager",
            &dev_path,
            "org.freedesktop.NetworkManager.Device.WifiP2P",
        ).await?;

        let result = tokio::time::timeout(
            Duration::from_secs(3),
            p2p_proxy.call::<_, _, ()>("StopFind", &()),
        ).await;
        match result {
            Ok(Ok(_)) => {
                info!("P2P find stopped");
                Ok(())
            }
            Ok(Err(e)) => Err(anyhow::anyhow!("P2P StopFind failed: {e}")),
            Err(_) => Err(anyhow::anyhow!("P2P StopFind timed out after 3 seconds")),
        }
    }

    pub async fn get_wfd_peers(&self) -> Result<Vec<P2PPeer>> {
        let dev_path = self.get_p2p_device_path().await?;
        let p2p_proxy = Proxy::new(
            &self.conn,
            "org.freedesktop.NetworkManager",
            &dev_path,
            "org.freedesktop.NetworkManager.Device.WifiP2P",
        ).await?;

        let peers: Vec<zbus::zvariant::OwnedObjectPath> = p2p_proxy.get_property("Peers").await
            .context("Failed to get peers property from WifiP2P device")?;

        let mut wfd_peers = Vec::new();
        for peer_path in peers {
            let peer_proxy = Proxy::new(
                &self.conn,
                "org.freedesktop.NetworkManager",
                &peer_path,
                "org.freedesktop.NetworkManager.WifiP2PPeer",
            ).await?;

            let name: String = peer_proxy.get_property("Name").await.unwrap_or_default();
            let hw_address: String = peer_proxy.get_property("HwAddress").await.unwrap_or_default();
            let wfd_ies: Vec<u8> = peer_proxy.get_property("WfdIEs").await.unwrap_or_default();

            // Filter for peers with valid WFD Device Information elements
            if !wfd_ies.is_empty() {
                let subelems = parse_wfd_subelements(&wfd_ies);
                if subelems.iter().any(|sub| sub.id == 0 && WfdDeviceInfo::parse(&sub.body).is_some()) {
                    wfd_peers.push(P2PPeer {
                        path: peer_path.to_string(),
                        name,
                        mac_address: hw_address,
                        wfd_ies,
                        transport: PeerTransport::P2P,
                    });
                }
            }
        }
        Ok(wfd_peers)
    }

    /// Initiates P2P group formation with the peer and resolves the local/peer IP address.
    /// Returns: `(interface_name, local_ip_address, peer_ip_address, active_conn_path)`
    pub async fn connect_peer(&self, peer: &P2PPeer, our_wfd_ies: &[u8]) -> Result<(String, String, String, String)> {
        let p2p_device_path = self.get_p2p_device_path().await?;
        let peer_obj_path = zbus::zvariant::ObjectPath::try_from(peer.path.as_str())?;

        let nm_proxy = Proxy::new(
            &self.conn,
            "org.freedesktop.NetworkManager",
            "/org/freedesktop/NetworkManager",
            "org.freedesktop.NetworkManager",
        ).await?;

        // 1. Build the simple volatile wifi-p2p connection settings profile
        let mut connection = HashMap::new();

        // connection section
        let mut conn_sect = HashMap::new();
        conn_sect.insert("type".to_string(), Value::from("wifi-p2p"));
        conn_sect.insert("id".to_string(), Value::from("p2p-connection"));
        conn_sect.insert("uuid".to_string(), Value::from(uuid::Uuid::new_v4().to_string()));
        connection.insert("connection".to_string(), conn_sect);

        // wifi-p2p section
        let mut p2p_sect = HashMap::new();
        p2p_sect.insert("peer".to_string(), Value::from(peer.mac_address.clone()));
        p2p_sect.insert("wfd-ies".to_string(), Value::from(our_wfd_ies.to_vec()));
        connection.insert("wifi-p2p".to_string(), p2p_sect);

        // ipv4 section: auto config, never route default traffic over it
        let mut ipv4_sect = HashMap::new();
        ipv4_sect.insert("method".to_string(), Value::from("auto"));
        ipv4_sect.insert("never-default".to_string(), Value::from(true));
        connection.insert("ipv4".to_string(), ipv4_sect);

        // ipv6 section: auto config, non-default, may fail
        let mut ipv6_sect = HashMap::new();
        ipv6_sect.insert("method".to_string(), Value::from("auto"));
        ipv6_sect.insert("never-default".to_string(), Value::from(true));
        ipv6_sect.insert("may-fail".to_string(), Value::from(true));
        connection.insert("ipv6".to_string(), ipv6_sect);

        // 2. Set volatile & dbus-client options so the profile is temporary
        let mut options = HashMap::new();
        options.insert("bind-activation".to_string(), Value::from("dbus-client"));
        options.insert("persist".to_string(), Value::from("volatile"));

        info!("Calling AddAndActivateConnection2 for peer {} ({})", peer.name, peer.mac_address);
        let (_conn_path, active_conn_path, _out_params): (
            zbus::zvariant::OwnedObjectPath,
            zbus::zvariant::OwnedObjectPath,
            HashMap<String, zvariant::OwnedValue>
        ) = nm_proxy.call(
            "AddAndActivateConnection2",
            &(connection, &p2p_device_path, &peer_obj_path, options)
        ).await.context("AddAndActivateConnection2 D-Bus call failed")?;

        info!("Active connection path: {}", active_conn_path);

        // 3. Monitor ActiveConnection state until activated (state = 2)
        let ac_proxy = Proxy::new(
            &self.conn,
            "org.freedesktop.NetworkManager",
            &active_conn_path,
            "org.freedesktop.NetworkManager.Connection.Active",
        ).await?;

        let start_time = Instant::now();
        let timeout = Duration::from_secs(60);
        let resolved_iface;
        let mut resolved_local_ip = String::new();
        let mut resolved_peer_ip = String::new();

        loop {
            if start_time.elapsed() > timeout {
                return Err(anyhow::anyhow!("Timeout waiting for P2P connection to activate"));
            }

            let state: u32 = ac_proxy.get_property("State").await
                .context("Failed to get ActiveConnection state")?;

            debug!("Active connection state: {state}");

            match state {
                2 => { // Activated
                    info!("P2P connection activated!");
                    
                    // Retrieve P2P group interface device
                    let devices: Vec<zbus::zvariant::OwnedObjectPath> = ac_proxy.get_property("Devices").await
                        .context("Failed to get Devices from active connection")?;
                    
                    if devices.is_empty() {
                        return Err(anyhow::anyhow!("Active connection has no associated devices"));
                    }

                    let dev_proxy = Proxy::new(
                        &self.conn,
                        "org.freedesktop.NetworkManager",
                        &devices[0],
                        "org.freedesktop.NetworkManager.Device",
                    ).await?;

                    let iface: String = dev_proxy.get_property("Interface").await
                        .context("Failed to get Device interface name")?;
                    resolved_iface = iface;

                    // Read IP config. After the link reaches "activated" the IP
                    // may still be settling (DHCP lease / GO address assignment),
                    // so retry for a few seconds before giving up.
                    let ip4_config_path: zbus::zvariant::OwnedObjectPath = match ac_proxy.get_property("Ip4Config").await {
                        Ok(path) => path,
                        Err(_) => dev_proxy.get_property("Ip4Config").await.unwrap_or_else(|_| zbus::zvariant::OwnedObjectPath::from(zbus::zvariant::ObjectPath::from_str_unchecked("/"))),
                    };

                    if ip4_config_path.as_str() != "/" {
                        let ip_proxy = Proxy::new(
                            &self.conn,
                            "org.freedesktop.NetworkManager",
                            &ip4_config_path,
                            "org.freedesktop.NetworkManager.IP4Config",
                        ).await?;

                        // Retry the IP config a handful of times: the address is
                        // often not populated on the very first poll after
                        // activation.
                        for _ in 0..10 {
                            if resolved_peer_ip.is_empty() {
                                let gateway: String = ip_proxy.get_property("Gateway").await.unwrap_or_default();
                                if !gateway.is_empty() && gateway != "0.0.0.0" {
                                    resolved_peer_ip = gateway.clone();
                                    info!("Resolved peer IP from Gateway: {resolved_peer_ip}");
                                }
                            }
                            if resolved_local_ip.is_empty() {
                                let address_data: Vec<HashMap<String, zbus::zvariant::OwnedValue>> =
                                    ip_proxy.get_property("AddressData").await.unwrap_or_default();
                                if !address_data.is_empty() {
                                    if let Some(addr_val) = address_data[0].get("address") {
                                        if let Ok(val_ref) = <&str>::try_from(addr_val) {
                                            resolved_local_ip = val_ref.to_string();
                                        } else if let Ok(val_str) = <String>::try_from(addr_val.clone()) {
                                            resolved_local_ip = val_str;
                                        }
                                        if !resolved_local_ip.is_empty() {
                                            info!("Resolved local IP: {resolved_local_ip}");
                                        }
                                    }
                                }
                            }
                            if !resolved_local_ip.is_empty() && !resolved_peer_ip.is_empty() {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(400)).await;
                        }
                    }

                    // Fallback: derive the local IP from `ip addr` if NM did not
                    // expose it (common right after activation).
                    if resolved_local_ip.is_empty() {
                        if let Ok(out) = std::process::Command::new("ip")
                            .args(["-4", "addr", "show", resolved_iface.as_str()])
                            .output()
                        {
                            let s = String::from_utf8_lossy(&out.stdout);
                            for line in s.lines() {
                                if line.trim_start().starts_with("inet ") {
                                    if let Some(ip) = line.split_whitespace().nth(1) {
                                        resolved_local_ip =
                                            ip.split('/').next().unwrap_or(ip).to_string();
                                        info!("Resolved local IP via `ip addr`: {resolved_local_ip}");
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    break;
                }
                3 | 4 => { // Deactivating or Deactivated
                    return Err(anyhow::anyhow!("P2P group formation failed or disconnected prematurely (state={state})"));
                }
                _ => {}
            }

            tokio::time::sleep(Duration::from_millis(300)).await;
        }

        if resolved_iface.is_empty() {
            return Err(anyhow::anyhow!("Failed to resolve P2P interface name"));
        }

        if resolved_local_ip.is_empty() {
            // Default to standard GO address if we are GO, otherwise GC will be configured via DHCP
            resolved_local_ip = "192.168.49.1".to_string();
            info!("Defaulting local IP to {resolved_local_ip}");
        }

        // 4. Fallback to the neighbor table if the peer IP is still unresolved
        //    (e.g. we are the Group Owner / GO and there is no gateway).
        //
        // NOTE: Wi-Fi Direct randomises the *group* MAC, so matching by the
        // discovered device MAC never works here. Instead we pick the other
        // host on the 192.168.49.0/24 P2P subnet (anything that is not our own
        // address). The Group Client (the sink) is almost always .2.
        if resolved_peer_ip.is_empty() {
            info!("Gateway IP is unresolved (likely Group Owner). Scanning neighbor table on {resolved_iface} for the peer");

            let arp_start = Instant::now();
            while arp_start.elapsed() < Duration::from_secs(10) {
                if let Ok(arp_content) = std::fs::read_to_string("/proc/net/arp") {
                    for line in arp_content.lines().skip(1) {
                        let parts: Vec<&str> = line.split_whitespace().collect();
                        if parts.len() >= 6 {
                            let ip = parts[0];
                            let dev = parts[5];
                            if dev == resolved_iface
                                && ip.starts_with("192.168.49.")
                                && ip != resolved_local_ip
                            {
                                resolved_peer_ip = ip.to_string();
                                info!("Resolved peer IP from neighbor table: {resolved_peer_ip}");
                                break;
                            }
                        }
                    }
                }
                if !resolved_peer_ip.is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(400)).await;
            }
        }

        if resolved_peer_ip.is_empty() {
            // Last fallback: the Group Client (sink) is almost always .2.
            resolved_peer_ip = "192.168.49.2".to_string();
            warn!("Peer IP unresolved; defaulting to {resolved_peer_ip} (GC address)");
        }

        Ok((resolved_iface, resolved_local_ip, resolved_peer_ip, active_conn_path.to_string()))
    }

    /// Tear down the active P2P group cleanly.
    /// Deactivates the active connection to avoid leaving a dangling P2P group.
    pub async fn disconnect(&self, active_conn_path: &str) -> Result<()> {
        info!("Disconnecting P2P group via {active_conn_path}");
        let nm_proxy = Proxy::new(
            &self.conn,
            "org.freedesktop.NetworkManager",
            "/org/freedesktop/NetworkManager",
            "org.freedesktop.NetworkManager",
        ).await?;

        let obj_path = zbus::zvariant::ObjectPath::try_from(active_conn_path)
            .context("Invalid active connection path")?;

        match nm_proxy.call::<_, _, ()>("DeactivateConnection", &(obj_path)).await {
            Ok(_) => info!("P2P connection deactivated successfully"),
            Err(e) => warn!("P2P disconnect failed (may already be disconnected): {e}"),
        }
        Ok(())
    }

    /// Resolve the *physical* Wi-Fi interface name (e.g. `wlan0`) that
    /// wpa_supplicant is managing. P2P runs over this same interface, so the
    /// supplicant control socket is `/run/wpa_supplicant/<iface>`.
    async fn get_physical_wifi_iface(&self) -> Result<String> {
        let nm_proxy = Proxy::new(
            &self.conn,
            "org.freedesktop.NetworkManager",
            "/org/freedesktop/NetworkManager",
            "org.freedesktop.NetworkManager",
        )
        .await?;
        let devices: Vec<zbus::zvariant::OwnedObjectPath> = nm_proxy.call("GetDevices", &()).await?;
        for dev_path in devices {
            let dev_proxy = Proxy::new(
                &self.conn,
                "org.freedesktop.NetworkManager",
                &dev_path,
                "org.freedesktop.NetworkManager.Device",
            )
            .await?;
            let dev_type: u32 = dev_proxy.get_property("DeviceType").await.unwrap_or(0);
            if dev_type == 2 {
                // NM_DEVICE_TYPE_WIFI
                let iface: String = dev_proxy.get_property("Interface").await?;
                if !iface.is_empty() {
                    return Ok(iface);
                }
            }
        }
        bail!("No physical Wi-Fi device found managed by NetworkManager")
    }
}

/// Minimal wpa_supplicant control-interface client (Unix domain socket).
///
/// Only the handful of commands we need are implemented. Responses are a single
/// line (e.g. `OK` / `FAIL` / ``<2>` for unsolicited events`); we read until the
/// first newline and ignore the leading `> ` prompt character.
struct WpaCtrl {
    stream: UnixStream,
}

impl WpaCtrl {
    /// Connect to the supplicant control socket for `iface` (e.g. `wlan0`).
    /// Tries the standard runtime dirs used by both NM-managed and standalone
    /// wpa_supplicant instances.
    fn connect(iface: &str) -> Result<Self> {
        let candidates: Vec<PathBuf> = vec![
            PathBuf::from("/run/wpa_supplicant").join(iface),
            PathBuf::from("/var/run/wpa_supplicant").join(iface),
        ];
        let mut last_err = None;
        for path in candidates {
            match UnixStream::connect(&path) {
                Ok(mut stream) => {
                    stream
                        .set_read_timeout(Some(Duration::from_secs(3)))
                        .ok();
                    stream
                        .set_write_timeout(Some(Duration::from_secs(3)))
                        .ok();
                    // Drain the initial `> ` prompt so the first read is clean.
                    let mut buf = [0u8; 16];
                    let _ = stream.set_nonblocking(true);
                    let _ = stream.read(&mut buf);
                    let _ = stream.set_nonblocking(false);
                    return Ok(Self { stream });
                }
                Err(e) => last_err = Some(e),
            }
        }
        bail!(
            "Could not connect to wpa_supplicant control socket for '{iface}' \
             (tried /run and /var/run/wpa_supplicant). Is wpa_supplicant running? ({last_err:?})"
        )
    }

    /// Send a single command and return the first response line.
    fn command(&mut self, cmd: &str) -> Result<String> {
        self.stream
            .write_all(format!("{cmd}\n").as_bytes())
            .context("writing wpa_supplicant command")?;
        let mut resp = String::new();
        let mut byte = [0u8; 1];
        loop {
            match self.stream.read(&mut byte) {
                Ok(0) => break,
                Ok(_) => {
                    if byte[0] == b'\n' {
                        break;
                    }
                    resp.push(byte[0] as char);
                }
                Err(_) => break,
            }
        }
        // Strip the interactive prompt marker and trailing whitespace.
        let resp = resp.trim_start_matches('>').trim().to_string();
        Ok(resp)
    }

    /// Pin the WFD vendor IE into the given P2P frame type via
    /// `P2P_SET vendor_elem <type> <hex>`.
    ///   type 0 = Beacon,  type 2 = Probe Response (the one Smart View needs).
    fn set_vendor_elem(&mut self, frame_type: u8, ie: &[u8]) -> Result<()> {
        let hex: String = ie.iter().map(|b| format!("{b:02x}")).collect();
        let cmd = format!("P2P_SET vendor_elem {frame_type} {hex}");
        let resp = self.command(&cmd)?;
        if resp.starts_with("FAIL") {
            bail!("wpa_supplicant rejected '{cmd}': {resp}");
        }
        info!("wpa_supplicant vendor_elem (type {frame_type}) set: {resp}");
        Ok(())
    }
}

/// Build the WFD vendor IE for this source and inject it into P2P probe
/// responses and beacons so Samsung Smart View lists us during discovery.
///
/// This is the Samsung-critical step: without the IE in the probe response the
/// tablet silently never shows the source in its Smart View device list.
///
/// The supplicant control socket (`/run/wpa_supplicant/<iface>`) is normally
/// root-owned, so a plain user cannot open it. We therefore first try a direct
/// connection (works if the user is in the `wpa_supplicant` group or the socket
/// is world-readable), and fall back to driving `wpa_cli` as root via `pkexec`
/// (GUI password prompt) or `sudo` so the IE still reaches the probe responses.
pub async fn inject_wfd_vendor_ie(rtsp_port: u16) -> Result<()> {
    let iface = {
        let mgr = P2PManager::new().await?;
        mgr.get_physical_wifi_iface().await?
    };

    let dev = default_source_device_info(rtsp_port, 200);
    let ie = build_wfd_vendor_ie(&[dev.to_subelement()]);
    let ie_hex = ie.iter().map(|b| format!("{b:02x}")).collect::<String>();
    info!(
        "Injecting WFD vendor IE into P2P frames on '{iface}': {}",
        ie.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ")
    );

    // 1. Direct control-socket connection (works if we can open the socket).
    match WpaCtrl::connect(&iface) {
        Ok(mut ctrl) => {
            ctrl.set_vendor_elem(2, &ie)?;
            let _ = ctrl.set_vendor_elem(0, &ie);
            return Ok(());
        }
        Err(e) => {
            warn!(
                "Direct wpa_supplicant socket injection failed ({e}); \
                 attempting privilege escalation"
            );
        }
    }

    // 2. Fall back to wpa_cli as root (Samsung-critical path).
    inject_via_wpa_cli_root(&iface, &ie_hex).await
}

/// Run `wpa_cli -i <iface> P2P_SET vendor_elem <type> <hex>` as root through
/// `pkexec` (preferred, prompts a GUI password dialog) and then `sudo`, so the
/// root-owned control socket can be opened and the WFD IE pinned into P2P
/// probe responses (type 2) and beacons (type 0).
async fn inject_via_wpa_cli_root(iface: &str, ie_hex: &str) -> Result<()> {
    for runner in ["pkexec", "sudo"] {
        if !command_exists(runner) {
            continue;
        }
        info!("Attempting WFD vendor IE injection via '{runner} wpa_cli'");
        let ok_probe = run_wpa_cli_as_root(runner, iface, 2, ie_hex).await?;
        let ok_beacon = run_wpa_cli_as_root(runner, iface, 0, ie_hex).await?;
        if ok_probe && ok_beacon {
            info!("WFD vendor IE injected as root via {runner}");
            return Ok(());
        }
        // If pkexec failed (e.g. auth cancelled), don't waste time on sudo in a
        // GUI session where it has no tty to prompt on; report and stop.
        if runner == "pkexec" {
            bail!(
                "Privilege escalation via pkexec failed. Authorize the prompt (or run the \
                 app as root) so the WFD IE can be injected into P2P probe responses."
            );
        }
    }
    bail!(
        "Could not inject WFD vendor IE: direct socket access denied and no usable \
         privilege escalation (pkexec/sudo) is available"
    )
}

/// Spawn `wpa_cli` as root (via `runner`) to send one `P2P_SET vendor_elem`
/// command. Returns Ok(true) on success, Ok(false) on a non-fatal command
/// failure, Err on spawn/timeout errors.
async fn run_wpa_cli_as_root(
    runner: &str,
    iface: &str,
    frame_type: u8,
    ie_hex: &str,
) -> Result<bool> {
    let fut = tokio::process::Command::new(runner)
        .args([
            "wpa_cli",
            "-i",
            iface,
            "P2P_SET",
            "vendor_elem",
            &frame_type.to_string(),
            ie_hex,
        ])
        .output();
    let output = match tokio::time::timeout(Duration::from_secs(120), fut).await {
        Ok(res) => res.context("spawning wpa_cli via {runner}")?,
        Err(_) => {
            warn!("{runner} wpa_cli timed out (authorization dialog not answered?)");
            return Ok(false);
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if output.status.success() && !stdout.contains("FAIL") {
        info!(
            "{runner} wpa_cli vendor_elem type {frame_type}: {}",
            stdout.trim()
        );
        Ok(true)
    } else {
        warn!(
            "{runner} wpa_cli vendor_elem type {frame_type} failed: stdout='{}' stderr='{}'",
            stdout.trim(),
            stderr.trim()
        );
        Ok(false)
    }
}

/// Whether an executable is present on PATH.
fn command_exists(name: &str) -> bool {
    if let Ok(paths) = std::env::var("PATH") {
        for p in paths.split(':') {
            if std::path::Path::new(p).join(name).is_file() {
                return true;
            }
        }
    }
    false
}
