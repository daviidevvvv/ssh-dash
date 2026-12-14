use std::net::Ipv4Addr;
use std::time::Duration;

use tokio::net::UdpSocket;

/// Accetta "AA-BB-CC-DD-EE-FF", "aa:bb:cc:dd:ee:ff" o varianti senza separatori.
pub fn parse_mac(input: &str) -> Option<[u8; 6]> {
    let hex: String = input.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if hex.len() != 12 {
        return None;
    }
    let mut mac = [0u8; 6];
    for (index, byte) in mac.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(mac)
}

pub fn format_mac(mac: [u8; 6]) -> String {
    mac.iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join(":")
}

pub fn magic_packet(mac: [u8; 6]) -> [u8; 102] {
    let mut packet = [0u8; 102];
    packet[..6].fill(0xFF);
    for chunk in packet[6..].chunks_mut(6) {
        chunk.copy_from_slice(&mac);
    }
    packet
}

pub async fn wake_on_lan(mac: [u8; 6], broadcast: Ipv4Addr) -> std::io::Result<()> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
    socket.set_broadcast(true)?;
    socket.send_to(&magic_packet(mac), (broadcast, 9)).await?;
    Ok(())
}

#[cfg(any(not(windows), test))]
fn parse_arp_output(text: &str, ip: &str) -> Option<[u8; 6]> {
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        if parts.next() == Some(ip) {
            if let Some(mac) = parts.next().and_then(parse_mac) {
                return Some(mac);
            }
        }
    }
    None
}

/// Legge il MAC di un host tramite API ARP nativa su Windows (senza spawn di `arp.exe`).
#[cfg(windows)]
pub async fn mac_for_ip(ip: &str) -> Option<[u8; 6]> {
    use windows::Win32::NetworkManagement::IpHelper::SendARP;

    let addr = ip.trim().parse::<Ipv4Addr>().ok()?;
    if addr.is_unspecified() || addr.is_loopback() || addr.is_multicast() {
        return None;
    }
    let dest = u32::from_ne_bytes(addr.octets());
    tokio::time::timeout(
        Duration::from_secs(2),
        tokio::task::spawn_blocking(move || {
            let mut bytes = [0u32; 2];
            let mut len = 8u32;
            // SAFETY: `bytes` is a 2x u32 (8-byte) aligned buffer matching SendARP's output size.
            let status = unsafe { SendARP(dest, 0, bytes.as_mut_ptr().cast(), &mut len) };
            if status != 0 || len != 6 {
                return None;
            }
            let [a, b, c, d] = bytes[0].to_ne_bytes();
            let [e, f, ..] = bytes[1].to_ne_bytes();
            let mac = [a, b, c, d, e, f];
            if mac == [0; 6] || mac[0] & 1 != 0 {
                return None;
            }
            Some(mac)
        }),
    )
    .await
    .ok()?
    .ok()?
}

/// Legge il MAC di un host dalla tabella ARP locale.
#[cfg(not(windows))]
pub async fn mac_for_ip(ip: &str) -> Option<[u8; 6]> {
    use std::process::Stdio;
    use tokio::process::Command;

    let mut command = Command::from(crate::config::client_command("arp"));
    command
        .arg("-a")
        .kill_on_drop(true)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let output = tokio::time::timeout(Duration::from_secs(3), command.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    parse_arp_output(&text, ip)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_mac_formats() {
        let expected = [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF];
        assert_eq!(parse_mac("AA-BB-CC-DD-EE-FF"), Some(expected));
        assert_eq!(parse_mac("aa:bb:cc:dd:ee:ff"), Some(expected));
        assert_eq!(parse_mac("aabb.ccdd.eeff"), Some(expected));
        assert_eq!(parse_mac("non è un mac"), None);
    }

    #[test]
    fn magic_packet_has_sync_header_and_repeated_mac() {
        let mac = [1, 2, 3, 4, 5, 6];
        let packet = magic_packet(mac);
        assert_eq!(packet.len(), 102);
        assert_eq!(&packet[..6], &[0xFF; 6]);
        for chunk in packet[6..].chunks(6) {
            assert_eq!(chunk, mac);
        }
    }

    #[test]
    fn parses_arp_table_entry() {
        let table = "\
Interfaccia: 192.168.1.154 --- 0xd
  192.168.1.155         08-9b-27-c3-3b-07     dinamico
  192.168.1.166         0c-cd-b4-2b-41-a4     dinamico
";
        assert_eq!(
            parse_arp_output(table, "192.168.1.155"),
            Some([0x08, 0x9b, 0x27, 0xc3, 0x3b, 0x07])
        );
        assert_eq!(parse_arp_output(table, "192.168.1.199"), None);
    }
}
