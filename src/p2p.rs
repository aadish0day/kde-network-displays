use std::collections::HashMap;
use std::time::{Duration, Instant};
use zbus::{Connection, Proxy};
use zvariant::Value;
use anyhow::{Result, Context};
use tracing::{info, warn};

use crate::wfd::ie::{parse_wfd_subelements, WfdDeviceInfo};

#[derive(Debug, Clone)]
pub struct P2PPeer {
    pub path: String,
    pub name: String,
    pub mac_address: String,
    pub wfd_ies: Vec<u8>,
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

        let _: () = p2p_proxy.call("StartFind", &(options)).await
            .context("Failed to start P2P scan via NetworkManager")?;
        info!("P2P find started successfully");
        Ok(())
    }

    pub async fn stop_find(&self) -> Result<()> {
        let dev_path = self.get_p2p_device_path().await?;
        let p2p_proxy = Proxy::new(
            &self.conn,
            "org.freedesktop.NetworkManager",
            &dev_path,
            "org.freedesktop.NetworkManager.Device.WifiP2P",
        ).await?;

        let _: () = p2p_proxy.call("StopFind", &()).await
            .context("Failed to stop P2P scan")?;
        info!("P2P find stopped");
        Ok(())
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
                    });
                }
            }
        }
        Ok(wfd_peers)
    }

    /// Initiates P2P group formation with the peer and resolves the local/peer IP address.
    /// Returns: `(interface_name, local_ip_address, peer_ip_address)`
    pub async fn connect_peer(&self, peer: &P2PPeer, our_wfd_ies: &[u8]) -> Result<(String, String, String)> {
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
        let timeout = Duration::from_secs(15);
        let resolved_iface;
        let mut resolved_local_ip = String::new();
        let mut resolved_peer_ip = String::new();

        loop {
            if start_time.elapsed() > timeout {
                return Err(anyhow::anyhow!("Timeout waiting for P2P connection to activate"));
            }

            let state: u32 = ac_proxy.get_property("State").await
                .context("Failed to get ActiveConnection state")?;

            info!("Active connection state: {state}");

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

                    // Read IP config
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

                        let gateway: String = ip_proxy.get_property("Gateway").await.unwrap_or_default();
                        if !gateway.is_empty() && gateway != "0.0.0.0" {
                            resolved_peer_ip = gateway;
                            info!("Resolved peer IP from Gateway: {resolved_peer_ip}");
                        }

                        // Read local IP
                        let address_data: Vec<HashMap<String, zbus::zvariant::OwnedValue>> = ip_proxy.get_property("AddressData").await.unwrap_or_default();
                        if !address_data.is_empty() {
                            if let Some(addr_val) = address_data[0].get("address") {
                                // Convert OwnedValue to String
                                if let Ok(val_ref) = <&str>::try_from(addr_val) {
                                    resolved_local_ip = val_ref.to_string();
                                    info!("Resolved local IP: {resolved_local_ip}");
                                } else if let Ok(val_str) = <String>::try_from(addr_val.clone()) {
                                    resolved_local_ip = val_str;
                                    info!("Resolved local IP (owned): {resolved_local_ip}");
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

        // 4. Fallback to ARP table if Peer IP is still unresolved (e.g. we are the Group Owner / GO)
        if resolved_peer_ip.is_empty() {
            info!("Gateway IP is unresolved. Attempting ARP resolution on interface: {resolved_iface}");
            let target_mac = peer.mac_address.to_lowercase().replace('-', ":");
            
            // Poll ARP table for up to 3 seconds for peer registration
            let arp_start = Instant::now();
            while arp_start.elapsed() < Duration::from_secs(3) {
                if let Ok(arp_content) = std::fs::read_to_string("/proc/net/arp") {
                    for line in arp_content.lines().skip(1) {
                        let parts: Vec<&str> = line.split_whitespace().collect();
                        if parts.len() >= 6 {
                            let ip = parts[0];
                            let hw_addr = parts[3].to_lowercase();
                            let dev = parts[5];
                            if dev == resolved_iface && (hw_addr == target_mac || target_mac.is_empty()) {
                                resolved_peer_ip = ip.to_string();
                                info!("Resolved peer IP from ARP table: {resolved_peer_ip}");
                                break;
                            }
                        }
                    }
                }
                if !resolved_peer_ip.is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        }

        if resolved_peer_ip.is_empty() {
            // Last fallback: default to standard GO/GC subnet gateway address if we are GC, or .100 if we are GO
            resolved_peer_ip = "192.168.49.1".to_string();
            warn!("ARP resolution failed. Defaulting peer IP to: {resolved_peer_ip}");
        }

        Ok((resolved_iface, resolved_local_ip, resolved_peer_ip))
    }
}
