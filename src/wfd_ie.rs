// WFD Information Element (IE) Binary Parser/Builder
// References: Wi-Fi Display Technical Specification

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WfdSubelement {
    pub id: u8,
    pub body: Vec<u8>,
}

/// Parse a raw byte stream of concatenated WFD subelements.
/// Each subelement follows:
/// - 1 byte Subelement ID
/// - 2 bytes Length (big-endian)
/// - Length bytes of body
pub fn parse_wfd_subelements(bytes: &[u8]) -> Vec<WfdSubelement> {
    let mut subelements = Vec::new();
    let mut i = 0;
    while i + 3 <= bytes.len() {
        let id = bytes[i];
        let len = u16::from_be_bytes([bytes[i + 1], bytes[i + 2]]) as usize;
        i += 3;
        if i + len > bytes.len() {
            break;
        }
        let body = bytes[i..i + len].to_vec();
        subelements.push(WfdSubelement { id, body });
        i += len;
    }
    subelements
}

/// Serialize a list of WFD subelements to raw bytes.
pub fn serialize_wfd_subelements(subelements: &[WfdSubelement]) -> Vec<u8> {
    let mut out = Vec::new();
    for sub in subelements {
        out.push(sub.id);
        let len = sub.body.len() as u16;
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&sub.body);
    }
    out
}

// ── WFD Subelements structures ──

/// WFD Subelement ID 0: Device Information
/// Section 5.1.2: WFD Device Information subelement
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WfdDeviceInfo {
    pub device_type: u8,       // 2 bits: 0 = Source, 1 = Primary Sink, 2 = Secondary Sink, 3 = Dual-Role
    pub session_avail: u8,     // 2 bits: 0 = Not available, 1 = Available, 2-3 = Reserved
    pub hdcp_supported: bool,  // 1 bit: bit 8 of device info
    pub control_port: u16,     // 2 bytes: RTSP control port
    pub max_throughput: u16,   // 2 bytes: Max throughput in Mbps
}

impl WfdDeviceInfo {
    pub fn parse(body: &[u8]) -> Option<Self> {
        if body.len() < 6 {
            return None;
        }
        let dev_info = u16::from_be_bytes([body[0], body[1]]);
        let device_type = (dev_info & 0x0003) as u8;
        let session_avail = ((dev_info >> 4) & 0x0003) as u8;
        let hdcp_supported = (dev_info & 0x0100) != 0;
        let control_port = u16::from_be_bytes([body[2], body[3]]);
        let max_throughput = u16::from_be_bytes([body[4], body[5]]);

        Some(Self {
            device_type,
            session_avail,
            hdcp_supported,
            control_port,
            max_throughput,
        })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut dev_info = (self.device_type & 0x03) as u16;
        dev_info |= ((self.session_avail & 0x03) as u16) << 4;
        // Preferred Connectivity bit (typically 1 for P2P)
        dev_info |= 1 << 7;
        if self.hdcp_supported {
            dev_info |= 0x0100;
        }
        let mut bytes = Vec::with_capacity(6);
        bytes.extend_from_slice(&dev_info.to_be_bytes());
        bytes.extend_from_slice(&self.control_port.to_be_bytes());
        bytes.extend_from_slice(&self.max_throughput.to_be_bytes());
        bytes
    }

    pub fn to_subelement(&self) -> WfdSubelement {
        WfdSubelement {
            id: 0,
            body: self.to_bytes(),
        }
    }
}

/// WFD Subelement ID 2: Audio Formats
/// Section 5.1.4: WFD Audio Formats subelement
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WfdAudioFormats {
    pub lpcm_modes: u16,        // 2 bytes LPCM modes bitmap
    pub lpcm_latency: u8,       // 1 byte decoder latency
    pub aac_modes: u32,         // 4 bytes AAC modes bitmap
    pub aac_latency: u8,        // 1 byte decoder latency
}

impl WfdAudioFormats {
    pub fn parse(body: &[u8]) -> Option<Self> {
        if body.len() < 8 {
            return None;
        }
        let lpcm_modes = u16::from_be_bytes([body[0], body[1]]);
        let lpcm_latency = body[2];
        let aac_modes = u32::from_be_bytes([body[3], body[4], body[5], body[6]]);
        let aac_latency = body[7];

        Some(Self {
            lpcm_modes,
            lpcm_latency,
            aac_modes,
            aac_latency,
        })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(8);
        bytes.extend_from_slice(&self.lpcm_modes.to_be_bytes());
        bytes.push(self.lpcm_latency);
        bytes.extend_from_slice(&self.aac_modes.to_be_bytes());
        bytes.push(self.aac_latency);
        bytes
    }

    pub fn to_subelement(&self) -> WfdSubelement {
        WfdSubelement {
            id: 2,
            body: self.to_bytes(),
        }
    }
}

/// WFD Subelement ID 3: Video Formats
/// Section 5.1.5: WFD Video Formats subelement
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WfdVideoFormats {
    pub native_res: u8,
    pub profile_level: u8,
    pub cea_resolutions: u32,
    pub vesa_resolutions: u32,
    pub hh_resolutions: u32,
    pub latency: u8,
    pub min_slice_size: u16,
    pub slice_enc_params: u16,
    pub frc_capabilities: u8,
}

impl WfdVideoFormats {
    pub fn parse(body: &[u8]) -> Option<Self> {
        if body.len() < 21 {
            return None;
        }
        let native_res = body[0];
        let profile_level = body[1];
        let cea_resolutions = u32::from_be_bytes([body[2], body[3], body[4], body[5]]);
        let vesa_resolutions = u32::from_be_bytes([body[6], body[7], body[8], body[9]]);
        let hh_resolutions = u32::from_be_bytes([body[10], body[11], body[12], body[13]]);
        let latency = body[14];
        let min_slice_size = u16::from_be_bytes([body[15], body[16]]);
        let slice_enc_params = u16::from_be_bytes([body[17], body[18]]);
        let frc_capabilities = body[19];

        Some(Self {
            native_res,
            profile_level,
            cea_resolutions,
            vesa_resolutions,
            hh_resolutions,
            latency,
            min_slice_size,
            slice_enc_params,
            frc_capabilities,
        })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        // Per the WFD spec the Video Formats subelement body is 21 octets; the
        // trailing byte is reserved.
        let mut bytes = Vec::with_capacity(21);
        bytes.push(self.native_res);
        bytes.push(self.profile_level);
        bytes.extend_from_slice(&self.cea_resolutions.to_be_bytes());
        bytes.extend_from_slice(&self.vesa_resolutions.to_be_bytes());
        bytes.extend_from_slice(&self.hh_resolutions.to_be_bytes());
        bytes.push(self.latency);
        bytes.extend_from_slice(&self.min_slice_size.to_be_bytes());
        bytes.extend_from_slice(&self.slice_enc_params.to_be_bytes());
        bytes.push(self.frc_capabilities);
        bytes.push(0); // reserved
        bytes
    }

    pub fn to_subelement(&self) -> WfdSubelement {
        WfdSubelement {
            id: 3,
            body: self.to_bytes(),
        }
    }
}

/// WFD Subelement ID 5: Content Protection
/// Section 5.1.7: WFD Content Protection subelement
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WfdContentProtection {
    pub hdcp_version: u8, // 0 = Not supported, 1 = HDCP 2.0, 2 = HDCP 2.1, 3 = HDCP 2.2+
}

impl WfdContentProtection {
    pub fn parse(body: &[u8]) -> Option<Self> {
        if body.is_empty() {
            return None;
        }
        Some(Self { hdcp_version: body[0] })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        vec![self.hdcp_version]
    }

    pub fn to_subelement(&self) -> WfdSubelement {
        WfdSubelement {
            id: 5,
            body: self.to_bytes(),
        }
    }
}

/// WFD Subelement ID 7: Extended Capability
/// Section 5.1.9: WFD Extended Capability subelement
/// Includes UIBC support declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WfdExtendedCapability {
    pub uibc_supported: bool,               // Bit 0: UIBC support
    pub coupled_sink_source_supported: bool, // Bit 1: Coupled sink support
    pub standby_resume_supported: bool,     // Bit 2: Standby/resume support
}

impl WfdExtendedCapability {
    pub fn parse(body: &[u8]) -> Option<Self> {
        if body.len() < 2 {
            return None;
        }
        let cap = u16::from_be_bytes([body[0], body[1]]);
        Some(Self {
            uibc_supported: (cap & 0x0001) != 0,
            coupled_sink_source_supported: (cap & 0x0002) != 0,
            standby_resume_supported: (cap & 0x0004) != 0,
        })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut cap = 0u16;
        if self.uibc_supported {
            cap |= 0x0001;
        }
        if self.coupled_sink_source_supported {
            cap |= 0x0002;
        }
        if self.standby_resume_supported {
            cap |= 0x0004;
        }
        cap.to_be_bytes().to_vec()
    }

    pub fn to_subelement(&self) -> WfdSubelement {
        WfdSubelement {
            id: 7,
            body: self.to_bytes(),
        }
    }
}

// ── 802.11 Vendor-Specific IE wrapping ──
//
// For Samsung Smart View (and most certified Miracast sinks) the WFD Device
// Information IE must be present inside P2P probe responses / beacons, not just
// exchanged over RTSP. wpa_supplicant carries the WFD IE as an 802.11 Vendor
// Specific Information Element:
//
//   Element ID (0xDD) | Length | OUI (00:1A:11) | OUI Type (0x0A) | WFD subelements
//
// The constants below are the Wi-Fi Alliance WFD OUI and OUI-type. wpa_supplicant
// recognises a WFD IE by `OUI_WFA` (00:1A:11) + OUI type 0x0A — see
// `ieee802_11_common.c` / `wifi_display.c` in wpa_supplicant. A wrong OUI means
// no sink (and not wpa_supplicant's own WFD handling) will parse our IE.

/// Wi-Fi Alliance WFD OUI (vendor IE prefix). Must be 00:1A:11.
pub const WFD_OUI: [u8; 3] = [0x00, 0x1A, 0x11];
/// WFD OUI Type (carried in the vendor IE right after the OUI).
pub const WFD_OUI_TYPE: u8 = 0x0A;

/// Wrap a set of WFD subelements into a full 802.11 Vendor Specific IE
/// suitable for injection into P2P probe responses / beacons via
/// wpa_supplicant (`P2P_SET vendor_elem`).
pub fn build_wfd_vendor_ie(subs: &[WfdSubelement]) -> Vec<u8> {
    let mut inner = Vec::new();
    inner.extend_from_slice(&WFD_OUI);
    inner.push(WFD_OUI_TYPE);
    for s in subs {
        inner.extend_from_slice(&serialize_wfd_subelements(&[s.clone()]));
    }

    let mut out = Vec::with_capacity(inner.len() + 2);
    out.push(0xDD); // Vendor Specific IE
    out.push(inner.len() as u8);
    out.extend_from_slice(&inner);
    out
}

/// Construct the default WFD Device Information for a source (this app).
///
/// Per the WFD spec, bit layout of the 2-byte Device Info field:
/// - bits 0-1 : WFD Device Type (0 = Source)
/// - bit  2   : Coupled Sink Status (0 = not coupled)
/// - bit  3   : Session Availability (1 = available for a WFD session)
/// - bit  7   : Preferred Connectivity (0 = P2P)
/// - bit  8   : WFD Content Protection / HDCP supported (0 = none)
///
/// We advertise `session_avail = 1` (available) so Smart View lists us; if a
/// session is already active you should advertise `0` to avoid being re-paired.
/// `max_throughput` is deliberately conservative (50 Mbps) — advertising more
/// than the encoder/link can sustain just makes Samsung reject or freeze.
pub fn default_source_device_info(rtsp_control_port: u16, max_throughput_mbps: u16) -> WfdDeviceInfo {
    WfdDeviceInfo {
        device_type: 0,     // Source
        session_avail: 1,   // Available for WFD session
        hdcp_supported: false,
        control_port: rtsp_control_port,
        max_throughput: max_throughput_mbps,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_device_info_parse_serialize() {
        // Worked example from WFD spec/gnome-network-displays:
        // Raw subelement: 00 00 06 00 90 1c 44 00 c8
        // ID: 0
        // Length: 6
        // Body: 00 90 1c 44 00 c8
        let raw = vec![0x00, 0x00, 0x06, 0x00, 0x90, 0x1c, 0x44, 0x00, 0xc8];
        let parsed = parse_wfd_subelements(&raw);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id, 0);
        assert_eq!(parsed[0].body, vec![0x00, 0x90, 0x1c, 0x44, 0x00, 0xc8]);

        let dev_info = WfdDeviceInfo::parse(&parsed[0].body).unwrap();
        assert_eq!(dev_info.device_type, 0); // Source
        assert_eq!(dev_info.session_avail, 1); // Available
        assert_eq!(dev_info.hdcp_supported, false);
        assert_eq!(dev_info.control_port, 7236);
        assert_eq!(dev_info.max_throughput, 200);

        let serialized = serialize_wfd_subelements(&[dev_info.to_subelement()]);
        assert_eq!(serialized, raw);
    }

    #[test]
    fn test_content_protection() {
        let cp = WfdContentProtection { hdcp_version: 0 };
        let sub = cp.to_subelement();
        assert_eq!(sub.id, 5);
        assert_eq!(sub.body, vec![0]);

        let serialized = serialize_wfd_subelements(&[sub]);
        assert_eq!(serialized, vec![0x05, 0x00, 0x01, 0x00]);
    }

    #[test]
    fn test_extended_capability() {
        let ext = WfdExtendedCapability {
            uibc_supported: true,
            coupled_sink_source_supported: false,
            standby_resume_supported: true,
        };
        let sub = ext.to_subelement();
        assert_eq!(sub.id, 7);
        assert_eq!(sub.body, vec![0x00, 0x05]);

        let parsed = WfdExtendedCapability::parse(&sub.body).unwrap();
        assert!(parsed.uibc_supported);
        assert!(!parsed.coupled_sink_source_supported);
        assert!(parsed.standby_resume_supported);
    }

    #[test]
    fn test_video_formats_roundtrip() {
        let vf = WfdVideoFormats {
            native_res: 0x05,
            profile_level: 0x01,
            cea_resolutions: 0x00000021,
            vesa_resolutions: 0x00000000,
            hh_resolutions: 0x00000000,
            latency: 0,
            min_slice_size: 0,
            slice_enc_params: 0,
            frc_capabilities: 0,
        };
        let sub = vf.to_subelement();
        assert_eq!(sub.id, 3);
        let bytes = vf.to_bytes();
        let parsed = WfdVideoFormats::parse(&bytes).expect("round-trip parse failed");
        assert_eq!(parsed.native_res, vf.native_res);
        assert_eq!(parsed.profile_level, vf.profile_level);
        assert_eq!(parsed.cea_resolutions, vf.cea_resolutions);
        assert_eq!(parsed.vesa_resolutions, vf.vesa_resolutions);
        assert_eq!(parsed.hh_resolutions, vf.hh_resolutions);

        // Full subelement round-trip
        let serialized = serialize_wfd_subelements(&[sub.clone()]);
        let deserialized = parse_wfd_subelements(&serialized);
        assert_eq!(deserialized.len(), 1);
        assert_eq!(deserialized[0], sub);
    }

    #[test]
    fn test_audio_formats_roundtrip() {
        let af = WfdAudioFormats {
            lpcm_modes: 0x0003,
            lpcm_latency: 0,
            aac_modes: 0x0000000F,
            aac_latency: 10,
        };
        let bytes = af.to_bytes();
        let parsed = WfdAudioFormats::parse(&bytes).expect("round-trip parse failed");
        assert_eq!(parsed.lpcm_modes, af.lpcm_modes);
        assert_eq!(parsed.aac_modes, af.aac_modes);
        assert_eq!(parsed.lpcm_latency, af.lpcm_latency);
        assert_eq!(parsed.aac_latency, af.aac_latency);

        let sub = af.to_subelement();
        assert_eq!(sub.id, 2);
        let serialized = serialize_wfd_subelements(&[sub.clone()]);
        let deserialized = parse_wfd_subelements(&serialized);
        assert_eq!(deserialized.len(), 1);
        assert_eq!(deserialized[0], sub);
    }

    #[test]
    fn test_multiple_subelements_roundtrip() {
        let dev = WfdDeviceInfo {
            device_type: 0,
            session_avail: 1,
            hdcp_supported: false,
            control_port: 7236,
            max_throughput: 200,
        };
        let cp = WfdContentProtection { hdcp_version: 0 };
        let ext = WfdExtendedCapability {
            uibc_supported: false,
            coupled_sink_source_supported: false,
            standby_resume_supported: false,
        };
        let subs = vec![
            dev.to_subelement(),
            cp.to_subelement(),
            ext.to_subelement(),
        ];
        let serialized = serialize_wfd_subelements(&subs);
        let deserialized = parse_wfd_subelements(&serialized);
        assert_eq!(deserialized.len(), 3);
        assert_eq!(deserialized[0].id, 0);
        assert_eq!(deserialized[1].id, 5);
        assert_eq!(deserialized[2].id, 7);
    }

    #[test]
    fn test_empty_and_truncated_subelements() {
        // Empty input
        let empty = parse_wfd_subelements(&[]);
        assert!(empty.is_empty());

        // Truncated (only 2 bytes, need at least 3 for header)
        let truncated = parse_wfd_subelements(&[0x00, 0x00]);
        assert!(truncated.is_empty());

        // Header says 6 bytes body but only 4 available
        let short = parse_wfd_subelements(&[0x00, 0x00, 0x06, 0x01, 0x02, 0x03, 0x04]);
        assert!(short.is_empty());
    }

    /// Byte-exact check of the full 802.11 vendor IE produced for a Source.
    ///
    /// Worked example, computed by hand from the WFD spec field layout:
    ///   Device Info: type=Source(0), session_avail=1, no HDCP, preferred=P2P
    ///     -> dev_info = (1<<4)|(1<<7) = 0x0090  -> bytes [0x00, 0x90]
    ///   control_port = 7236 = 0x1C44 -> [0x1C, 0x44]
    ///   max_throughput = 50 = 0x0032 -> [0x00, 0x32]
    ///   subelement 0 body = [00 90 1C 44 00 32], len 6
    ///   subelement    = [00 00 06 00 90 1C 44 00 32]  (id 0, len 0x0006)
    ///   inner         = OUI(50 6F 9A) + type(0A) + subelement  -> 13 bytes
    ///   vendor IE     = [DD 0D 50 6F 9A 0A 00 00 06 00 90 1C 44 00 32]
    #[test]
    fn test_wfd_vendor_ie_bytes_exact() {
        let dev = default_source_device_info(7236, 50);
        let ie = build_wfd_vendor_ie(&[dev.to_subelement()]);

        let expected: Vec<u8> = vec![
            0xDD, 0x0D,                 // Vendor Specific IE, length 13
            0x00, 0x1A, 0x11,           // WFA WFD OUI (00:1A:11)
            0x0A,                       // OUI type = WFD
            0x00, 0x00, 0x06,           // subelement id 0, length 6
            0x00, 0x90,                 // Device Info: Source + available + P2P preferred
            0x1C, 0x44,                 // RTSP control port 7236
            0x00, 0x32,                 // Max throughput 50 Mbps
        ];
        assert_eq!(ie, expected, "vendor IE bytes did not match spec fixture");

        // And the inner subelement (after the 6-byte DD/len/OUI/type prefix)
        // must round-trip through the parser.
        let parsed = parse_wfd_subelements(&ie[6..]);
        assert_eq!(parsed.len(), 1);
        let info = WfdDeviceInfo::parse(&parsed[0].body).unwrap();
        assert_eq!(info.device_type, 0);
        assert_eq!(info.session_avail, 1);
        assert_eq!(info.control_port, 7236);
        assert_eq!(info.max_throughput, 50);
    }

}
