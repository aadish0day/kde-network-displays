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
}
