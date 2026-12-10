use crate::NetError;
use std::net::UdpSocket;

/// Parse a MAC address string (`AA:BB:CC:DD:EE:FF` or `AA-BB-CC-DD-EE-FF`) into 6 raw bytes.
pub fn parse_mac_address(mac: &str) -> Result<[u8; 6], NetError> {
    let cleaned = mac.trim().replace('-', ":");
    let parts: Vec<&str> = cleaned.split(':').collect();
    if parts.len() != 6 {
        return Err(NetError::InvalidPath(format!(
            "无效的 MAC 地址格式: {mac}"
        )));
    }
    let mut out = [0u8; 6];
    for (i, part) in parts.iter().enumerate() {
        out[i] = u8::from_str_radix(part, 16)
            .map_err(|_| NetError::InvalidPath(format!("无效的 MAC 字节: {part}")))?;
    }
    Ok(out)
}

/// Build the standard 102-byte IEEE Wake-on-LAN magic packet (`6x 0xFF` + `16x MAC`).
pub fn build_wol_packet(mac: [u8; 6]) -> [u8; 102] {
    let mut pkt = [0u8; 102];
    pkt[..6].fill(0xFF);
    for i in 0..16 {
        let start = 6 + i * 6;
        pkt[start..start + 6].copy_from_slice(&mac);
    }
    pkt
}

/// Broadcast a Wake-on-LAN magic packet over UDP port 9 (and port 7) to wake a sleeping/powered-off LAN peer.
pub fn send_wol_magic_packet(mac: &str, peer_ip: Option<&str>) -> Result<(), NetError> {
    let mac_bytes = parse_mac_address(mac)?;
    let packet = build_wol_packet(mac_bytes);

    let sock = UdpSocket::bind("0.0.0.0:0")?;
    sock.set_broadcast(true)?;

    let mut targets = vec![
        "255.255.255.255:9".to_string(),
        "255.255.255.255:7".to_string(),
    ];
    if let Some(ip) = peer_ip {
        let octets: Vec<&str> = ip.trim().split('.').collect();
        if octets.len() == 4 {
            targets.push(format!("{}.{}.{}.255:9", octets[0], octets[1], octets[2]));
        }
    }

    let mut any_ok = false;
    for target in targets {
        if sock.send_to(&packet, &target).is_ok() {
            any_ok = true;
        }
    }
    if any_ok {
        Ok(())
    } else {
        Err(NetError::Io(std::io::Error::new(
            std::io::ErrorKind::Other,
            "无法发送 Wake-on-LAN 魔术包",
        )))
    }
}

/// Detect the local machine's primary LAN interface MAC address (`AA:BB:CC:DD:EE:FF`).
pub fn local_primary_mac_address() -> Option<String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Command;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let out = Command::new("getmac")
            .args(["/fo", "csv", "/nh"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.contains("Disconnected") || trimmed.contains("媒体已断开") {
                continue;
            }
            if let Some(first) = trimmed.split(',').next() {
                let mac = first.trim_matches('"').replace('-', ":").to_uppercase();
                if parse_mac_address(&mac).is_ok() && mac != "00:00:00:00:00:00" {
                    return Some(mac);
                }
            }
        }
        None
    }

    #[cfg(target_os = "macos")]
    {
        use std::process::Command;
        for iface in ["en0", "en1", "en2"] {
            if let Ok(out) = Command::new("ifconfig").arg(iface).output() {
                let text = String::from_utf8_lossy(&out.stdout);
                for line in text.lines() {
                    let trimmed = line.trim();
                    if let Some(rest) = trimmed.strip_prefix("ether ") {
                        let mac = rest.split_whitespace().next().unwrap_or("").to_uppercase();
                        if parse_mac_address(&mac).is_ok() && mac != "00:00:00:00:00:00" {
                            return Some(mac);
                        }
                    }
                }
            }
        }
        None
    }

    #[cfg(target_os = "linux")]
    {
        if let Ok(entries) = std::fs::read_dir("/sys/class/net") {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name == "lo" || name.starts_with("docker") || name.starts_with("veth") {
                    continue;
                }
                let operstate = std::fs::read_to_string(entry.path().join("operstate"))
                    .unwrap_or_default();
                if operstate.trim() != "up" {
                    continue;
                }
                if let Ok(raw) = std::fs::read_to_string(entry.path().join("address")) {
                    let mac = raw.trim().to_uppercase();
                    if parse_mac_address(&mac).is_ok() && mac != "00:00:00:00:00:00" {
                        return Some(mac);
                    }
                }
            }
        }
        None
    }

    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wol_magic_packet_layout_is_valid() {
        let mac = parse_mac_address("aa-bb-cc-dd-ee-ff").unwrap();
        assert_eq!(mac, [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]);
        let pkt = build_wol_packet(mac);
        assert_eq!(&pkt[..6], &[0xFF; 6]);
        for i in 0..16 {
            assert_eq!(&pkt[6 + i * 6..12 + i * 6], &mac);
        }
    }
}
