use std::io::{Read as _, Seek as _, Write as _};
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::net::TcpStream;

use crate::config::{
    endpoint_label, home_dir, parse_ssh_aliases, resolve_profile, ssh_config_path, SshHost,
};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SshEndpoint {
    host: String,
    port: u16,
}

impl SshEndpoint {
    fn new(host: &str, port: u16) -> Option<Self> {
        if host.is_empty() || port == 0 {
            return None;
        }
        let host = match host.parse::<IpAddr>() {
            Ok(ip) => ip.to_string(),
            Err(_)
                if host
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                    && !host.starts_with(['-', '.']) =>
            {
                host.trim_end_matches('.').to_ascii_lowercase()
            }
            Err(_) => return None,
        };
        Some(Self { host, port })
    }

    pub fn label(&self) -> String {
        endpoint_label(&self.host, self.port)
    }

    pub fn is_configured(&self, hosts: &[SshHost]) -> bool {
        hosts
            .iter()
            .filter(|host| host.is_direct() && host.port == self.port)
            .any(|host| {
                Self::new(&host.host_name, host.port).as_ref() == Some(self)
                    || host.has_alias(&self.host)
            })
    }

    fn from_known_hosts(token: &str) -> Option<Self> {
        match token.strip_prefix('[') {
            Some(entry) => {
                let (host, port) = entry.rsplit_once("]:")?;
                Self::new(host, port.parse().ok()?)
            }
            None => Self::new(token, 22),
        }
    }

    fn generated_alias(&self) -> String {
        format!(
            "discovered-{}-{}",
            self.host.replace(['.', ':'], "-"),
            self.port
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredHost {
    pub endpoint: SshEndpoint,
    pub banner: String,
}

pub fn local_ipv4() -> Option<Ipv4Addr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) => Some(ip),
        _ => None,
    }
}

pub fn subnet_base(ip: Ipv4Addr) -> Ipv4Addr {
    let octets = ip.octets();
    Ipv4Addr::new(octets[0], octets[1], octets[2], 0)
}

async fn read_banner(reader: impl tokio::io::AsyncRead + Unpin) -> Option<String> {
    let mut reader = BufReader::new(reader.take(4096));
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line).await.ok()? != 0 {
        if let Ok(text) = std::str::from_utf8(&line) {
            let text = text.trim_end_matches(['\n', '\r']);
            if line.ends_with(b"\n")
                && line.len() <= 255
                && text.is_ascii()
                && text
                    .strip_prefix("SSH-2.0-")
                    .or_else(|| text.strip_prefix("SSH-1.99-"))
                    .and_then(|version| version.split_ascii_whitespace().next())
                    .is_some()
                && !text.bytes().any(|byte| byte.is_ascii_control())
            {
                return Some(text.chars().take(90).collect());
            }
        }
        line.clear();
    }
    None
}

async fn probe_one(ip: Ipv4Addr) -> Option<DiscoveredHost> {
    let stream = tokio::time::timeout(Duration::from_millis(450), TcpStream::connect((ip, 22)))
        .await
        .ok()?
        .ok()?;
    let banner = tokio::time::timeout(Duration::from_millis(700), read_banner(stream))
        .await
        .ok()??;
    Some(DiscoveredHost {
        endpoint: SshEndpoint {
            host: ip.to_string(),
            port: 22,
        },
        banner,
    })
}

/// Scansiona la sottorete /24 con base 0 (es. 192.0.2.0) sulla porta 22.
pub async fn discover_ssh_hosts(base: Ipv4Addr) -> Vec<DiscoveredHost> {
    let octets = base.octets();
    let mut tasks = tokio::task::JoinSet::new();
    for last in 1..=254u8 {
        let ip = Ipv4Addr::new(octets[0], octets[1], octets[2], last);
        tasks.spawn(async move { probe_one(ip).await.map(|host| (last, host)) });
    }
    let mut found = Vec::new();
    while let Some(result) = tasks.join_next().await {
        if let Ok(Some(item)) = result {
            found.push(item);
        }
    }
    found.sort_unstable_by_key(|(last, _)| *last);
    found.into_iter().map(|(_, host)| host).collect()
}

pub fn parse_known_hosts(text: &str) -> Vec<SshEndpoint> {
    let mut seen = std::collections::HashSet::new();
    let mut endpoints = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(token) = parts.next() else {
            continue;
        };
        let token = if token.starts_with('@') {
            continue; // marcatori di autorità (CA) e revoca, non host da importare
        } else {
            token
        };
        for endpoint in token.split(',').filter_map(SshEndpoint::from_known_hosts) {
            if seen.insert(endpoint.clone()) {
                endpoints.push(endpoint);
            }
        }
    }
    endpoints
}

pub fn known_host_entries() -> Vec<SshEndpoint> {
    home_dir()
        .and_then(|home| std::fs::read_to_string(home.join(".ssh").join("known_hosts")).ok())
        .map(|text| parse_known_hosts(&text))
        .unwrap_or_default()
}

fn config_block_for(alias: &str, endpoint: &SshEndpoint, user: &str) -> String {
    let mut block = format!(
        "\nHost {alias}\n    HostName {}\n    Port {}\n",
        endpoint.host, endpoint.port
    );
    if !user.is_empty() {
        block.push_str(&format!("    User {user}\n"));
    }
    block.push_str("    ServerAliveInterval 30\n    ServerAliveCountMax 3\n");
    block
}

#[derive(Debug)]
pub struct ImportedHost {
    pub alias: String,
    pub backup: Option<PathBuf>,
}

pub async fn append_host_to_config(
    endpoint: &SshEndpoint,
    user: &str,
) -> Result<ImportedHost, String> {
    let path = ssh_config_path().ok_or_else(|| "Home dell'utente non disponibile".to_string())?;
    import_host(&path, endpoint, user, false).await
}

async fn import_host(
    path: &Path,
    endpoint: &SshEndpoint,
    user: &str,
    explicit_path: bool,
) -> Result<ImportedHost, String> {
    let user = user.trim();
    if !user
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || b".@_-\\".contains(&c))
    {
        return Err("Nome utente SSH non valido".to_string());
    }
    let original = match std::fs::read_to_string(path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(format!("lettura del config SSH fallita: {error}")),
    };
    let config = original.as_deref().unwrap_or_default();
    let aliases = parse_ssh_aliases(config);
    let hosts = crate::config::load_profiles(path, explicit_path)
        .await
        .map_err(|error| format!("lettura del config SSH fallita: {error}"))?;
    if hosts.iter().any(|host| host.config_error.is_some()) {
        return Err("Correggi gli errori del config SSH prima di importare un host".to_string());
    }
    if endpoint.is_configured(&hosts) {
        return Err(format!("{} è già configurato", endpoint.label()));
    }
    let base_alias = endpoint.generated_alias();
    let mut alias = base_alias.clone();
    for suffix in 2.. {
        if !aliases.iter().any(|name| name.eq_ignore_ascii_case(&alias)) {
            break;
        }
        alias = format!("{base_alias}-{suffix}");
    }
    let block = config_block_for(&alias, endpoint, user);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("creazione cartella SSH fallita: {error}"))?;
    }
    let draft_path =
        path.with_file_name(format!(".config-ssh-dash-{}-{stamp}", std::process::id()));
    write_new(&draft_path, format!("{config}{block}").as_bytes())
        .map_err(|error| format!("validazione del config SSH fallita: {error}"))?;
    let draft = Draft(draft_path);
    let resolved = resolve_profile(&alias, Some(&draft.0)).await?;
    if !resolved.is_direct()
        || SshEndpoint::new(&resolved.host_name, resolved.port).as_ref() != Some(endpoint)
        || (!user.is_empty() && resolved.user.as_deref() != Some(user))
    {
        return Err(
            "Le regole del config SSH cambiano la destinazione o l'utente di questo host"
                .to_string(),
        );
    }

    let backup = match original {
        Some(original) => {
            let mut file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .map_err(|error| format!("apertura del config SSH fallita: {error}"))?;
            file.try_lock()
                .map_err(|error| format!("config SSH in uso: {error}"))?;
            let mut current = Vec::new();
            file.read_to_end(&mut current)
                .map_err(|error| format!("rilettura del config SSH fallita: {error}"))?;
            if current != original.as_bytes() {
                return Err("Il config SSH è cambiato durante l'importazione. Riprova.".to_string());
            }
            let backup = path.with_file_name(format!("config-backup-{stamp}"));
            write_new(&backup, &current)
                .map_err(|error| format!("backup del config SSH fallito: {error}"))?;
            if let Err(error) = file
                .seek(std::io::SeekFrom::End(0))
                .and_then(|_| file.write_all(block.as_bytes()))
                .and_then(|_| file.sync_all())
            {
                let restored = file
                    .set_len(current.len() as u64)
                    .and_then(|_| file.sync_all());
                return Err(match restored {
                    Ok(()) => format!("scrittura del config SSH fallita: {error}"),
                    Err(restore_error) => format!(
                        "scrittura del config SSH fallita: {error}. Ripristino fallito: {restore_error}. Backup: {}",
                        backup.display()
                    ),
                });
            }
            Some(backup)
        }
        None => {
            write_new(path, block.as_bytes())
                .map_err(|error| format!("creazione del config SSH fallita: {error}"))?;
            None
        }
    };
    Ok(ImportedHost { alias, backup })
}

struct Draft(PathBuf);

impl Drop for Draft {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn write_new(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    if let Err(error) = file.write_all(contents).and_then(|_| file.sync_all()) {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_ports_and_canonicalizes_known_host_entries() {
        let text = concat!(
            "family.example,192.0.2.4 ssh-ed25519 AAAA\n",
            "FAMILY.EXAMPLE.,[192.0.2.4]:22 ssh-ed25519 AAAA\n",
            "[192.0.2.4]:2222,[2001:0db8::1]:2200 ssh-rsa BBBB\n",
            "|1|hash ssh-rsa CCCC\n@revoked old.example ssh-rsa CCCC\n",
            "[broken]:nope,*.example,[192.0.2.4]:0 ssh-rsa DDDD\n"
        );
        let labels: Vec<_> = parse_known_hosts(text)
            .iter()
            .map(SshEndpoint::label)
            .collect();
        assert_eq!(
            labels,
            [
                "family.example:22",
                "192.0.2.4:22",
                "192.0.2.4:2222",
                "[2001:db8::1]:2200"
            ]
        );
    }

    #[tokio::test]
    async fn accepts_complete_ssh_identification_only() {
        assert_eq!(
            read_banner(&b"greeting\r\nSSH-2.0-OpenSSH_test\r\n"[..])
                .await
                .as_deref(),
            Some("SSH-2.0-OpenSSH_test")
        );
        for input in [
            "",
            "HTTP/1.1 200 OK\r\n",
            "SSH-2.0-\r\n",
            "SSH-2.0-test",
            "SSH-2.0-test\0\r\n",
        ] {
            assert_eq!(read_banner(input.as_bytes()).await, None, "{input:?}");
        }
    }

    #[test]
    fn generated_alias_includes_the_endpoint() {
        let a = SshEndpoint::new("192.0.2.9", 2200).unwrap();
        let b = SshEndpoint::new("192.0.3.9", 22).unwrap();
        assert_eq!(a.generated_alias(), "discovered-192-0-2-9-2200");
        assert_ne!(a.generated_alias(), b.generated_alias());
        assert!(config_block_for(&a.generated_alias(), &a, "example")
            .contains("Port 2200\n    User example"));
    }

    #[tokio::test]
    async fn imports_once_preserving_port_and_config_backup() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("ssh-dash-test-{}-{stamp}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("config");
        let text = concat!(
            "Host office reception\n    HostName 192.0.2.10\n    User operator\n",
            "Host family family-desktop\n    HostName 192.0.2.20\n    User operator\n",
            "Host office-desktop office-lan\n    HostName 192.0.2.10\n    User operator\n",
            "Host *\n    IdentityFile ~/.ssh/example-test-key\n"
        );
        write_new(&path, text.as_bytes()).unwrap();
        let hosts = crate::config::load_profiles(&path, true).await.unwrap();
        assert_eq!(hosts.len(), 2);
        assert!(hosts[0].has_alias("office-lan"));
        assert_eq!(hosts[1].alternate_aliases(), ["family-desktop"]);

        let endpoint = SshEndpoint::new("192.0.2.10", 2222).unwrap();
        let result = import_host(&path, &endpoint, "operator", true)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(result.backup.unwrap()).unwrap(),
            text
        );
        let hosts = crate::config::load_profiles(&path, true).await.unwrap();
        assert!(endpoint.is_configured(&hosts));
        assert_eq!(hosts.last().unwrap().alias, result.alias);

        let after = std::fs::read(&path).unwrap();
        assert!(import_host(&path, &endpoint, "operator", true)
            .await
            .is_err());
        assert_eq!(std::fs::read(&path).unwrap(), after);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn subnet_base_zeroes_last_octet() {
        assert_eq!(
            subnet_base(Ipv4Addr::new(192, 0, 2, 42)),
            Ipv4Addr::new(192, 0, 2, 0)
        );
    }
}
