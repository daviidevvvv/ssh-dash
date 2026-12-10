use std::io::Write as _;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;

use crate::config::{home_dir, ssh_config_path};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredHost {
    pub ip: String,
    pub banner: String,
}

pub fn local_ipv4() -> Option<Ipv4Addr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    match socket.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(ip) => Some(ip),
        _ => None,
    }
}

pub fn subnet_base(ip: Ipv4Addr) -> Ipv4Addr {
    let octets = ip.octets();
    Ipv4Addr::new(octets[0], octets[1], octets[2], 0)
}

async fn probe_one(ip: Ipv4Addr) -> Option<DiscoveredHost> {
    let mut stream = tokio::time::timeout(Duration::from_millis(450), TcpStream::connect((ip, 22)))
        .await
        .ok()?
        .ok()?;
    let mut buf = [0u8; 128];
    let mut text = String::new();
    let _ = tokio::time::timeout(Duration::from_millis(700), async {
        loop {
            match stream.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    text.push_str(&String::from_utf8_lossy(&buf[..n]));
                    if text.contains('\n') || text.len() > 120 {
                        break;
                    }
                }
            }
        }
    })
    .await;
    let banner = text
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .chars()
        .take(90)
        .collect();
    Some(DiscoveredHost {
        ip: ip.to_string(),
        banner,
    })
}

/// Scansiona la sottorete /24 con base 0 (es. 192.168.1.0) sulla porta 22.
pub async fn discover_ssh_hosts(base: Ipv4Addr) -> Vec<DiscoveredHost> {
    let octets = base.octets();
    let mut handles = Vec::with_capacity(254);
    for last in 1..=254u8 {
        let ip = Ipv4Addr::new(octets[0], octets[1], octets[2], last);
        handles.push(tokio::spawn(async move { probe_one(ip).await }));
    }
    let mut found = Vec::new();
    for handle in handles {
        if let Ok(Some(host)) = handle.await {
            found.push(host);
        }
    }
    found
}

pub fn parse_known_hosts(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(first) = parts.next() else {
            continue;
        };
        let token = if first.starts_with('@') {
            match parts.next() {
                Some(next) => next,
                None => continue,
            }
        } else {
            first
        };
        for candidate in token.split(',') {
            let mut cand = candidate.trim().trim_start_matches('[');
            if let Some(end) = cand.find(']') {
                cand = &cand[..end];
            }
            if cand.starts_with('|') || cand.contains('*') || cand.contains('?') || cand.is_empty()
            {
                continue;
            }
            if !out.iter().any(|existing| existing == cand) {
                out.push(cand.to_string());
            }
        }
    }
    out
}

pub fn known_host_entries() -> Vec<String> {
    let Some(home) = home_dir() else {
        return Vec::new();
    };
    match std::fs::read_to_string(home.join(".ssh").join("known_hosts")) {
        Ok(text) => parse_known_hosts(&text),
        Err(_) => Vec::new(),
    }
}

pub fn generated_alias(ip: &str) -> String {
    let last = ip.rsplit('.').next().unwrap_or("0");
    format!("discovered-{last}")
}

pub fn config_block_for(alias: &str, ip: &str, user: &str) -> String {
    let mut block = format!("\nHost {alias}\n    HostName {ip}\n");
    let user = user.trim();
    if !user.is_empty() {
        block.push_str(&format!("    User {user}\n"));
    }
    block.push_str("    ServerAliveInterval 30\n    ServerAliveCountMax 3\n");
    block
}

pub fn append_host_to_config(alias: &str, ip: &str, user: &str) -> Result<PathBuf, String> {
    let path = ssh_config_path().ok_or_else(|| "USERPROFILE non disponibile".to_string())?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("creazione {} fallita: {error}", parent.display()))?;
    }
    if path.is_file() {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let file_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "config".to_string());
        let backup = path.with_file_name(format!("{file_name}-backup-{secs}"));
        std::fs::copy(&path, &backup).map_err(|error| format!("backup config fallito: {error}"))?;
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|error| format!("apertura {} fallita: {error}", path.display()))?;
    file.write_all(config_block_for(alias, ip, user).as_bytes())
        .map_err(|error| format!("scrittura {} fallita: {error}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_known_hosts_variants() {
        let text = "192.168.1.170 ssh-ed25519 AAAA\n[10.0.0.5]:2222 ssh-rsa BBBB\n|1|hashedhash ssh-ed25519 CCCC\nhost1,192.168.1.9 ssh-ed25519 DDDD\n@cert-authority *.example.com ssh-ed25519 EEEE\n# commento";
        let entries = parse_known_hosts(text);
        assert_eq!(
            entries,
            vec!["192.168.1.170", "10.0.0.5", "host1", "192.168.1.9"]
        );
    }

    #[test]
    fn config_block_includes_user_only_when_present() {
        let with_user = config_block_for("discovered-9", "192.168.1.9", "mario");
        assert!(with_user.contains("Host discovered-9"));
        assert!(with_user.contains("User mario"));
        let without = config_block_for("discovered-9", "192.168.1.9", "  ");
        assert!(!without.contains("User "));
        assert_eq!(generated_alias("192.168.1.9"), "discovered-9");
    }

    #[test]
    fn subnet_base_zeroes_last_octet() {
        assert_eq!(
            subnet_base(Ipv4Addr::new(192, 168, 1, 42)),
            Ipv4Addr::new(192, 168, 1, 0)
        );
    }
}
