use std::io::Write as _;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::net::TcpStream;
use tokio::process::Command;

use crate::config::{
    endpoint_label, home_dir, parse_ssh_aliases, resolve_profile, ssh_config_path, SshHost,
};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SshEndpoint {
    host: String,
    port: u16,
}

impl SshEndpoint {
    /// Accetta un indirizzo IP o nome DNS e una porta, anche con IPv6 tra parentesi.
    pub fn new(host: &str, port: u16) -> Option<Self> {
        let host = host.trim();
        let host = host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .unwrap_or(host);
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

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn ipv4(&self) -> Option<Ipv4Addr> {
        self.host.parse().ok()
    }

    pub fn is_configured(&self, hosts: &[SshHost]) -> bool {
        hosts.iter().any(|host| self.matches_profile(host))
    }

    pub fn matches_profile(&self, host: &SshHost) -> bool {
        host.is_direct()
            && host.port == self.port
            && (Self::new(&host.host_name, host.port).as_ref() == Some(self)
                || host.has_alias(&self.host))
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
    pub hostname: Option<String>,
}

fn discovery_name(name: &str) -> Option<String> {
    let name = name.trim_end_matches('.');
    if name.parse::<IpAddr>().is_ok() {
        return None;
    }
    let short = name.split('.').next()?;
    let valid = !short.is_empty()
        && short.len() <= 63
        && short.as_bytes()[0].is_ascii_alphanumeric()
        && short
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte));
    valid.then(|| short.to_string())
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

/// Controlla solo il banner del servizio SSH, senza autenticarsi.
pub async fn probe_ssh_endpoint(endpoint: SshEndpoint) -> Option<DiscoveredHost> {
    let stream = tokio::time::timeout(
        Duration::from_millis(750),
        TcpStream::connect((endpoint.host.as_str(), endpoint.port)),
    )
    .await
    .ok()?
    .ok()?;
    let peer = stream.peer_addr().ok();
    let banner = tokio::time::timeout(Duration::from_millis(900), read_banner(stream))
        .await
        .ok()??;
    let hostname = if let Some(peer) = peer {
        let lookup = tokio::task::spawn_blocking(move || dns_lookup::lookup_addr(&peer.ip()));
        tokio::time::timeout(Duration::from_millis(800), lookup)
            .await
            .ok()
            .and_then(Result::ok)
            .and_then(Result::ok)
            .and_then(|name| discovery_name(&name))
    } else {
        None
    };
    Some(DiscoveredHost {
        endpoint,
        banner,
        hostname,
    })
}

/// Controlla un endpoint ADB (porta 5555): TCP, poi stato del device via adb.
/// Restituisce anche i device non ancora autorizzati, da mostrare in UI come
/// «da autorizzare» invece di fingere che non esistano.
pub async fn probe_adb_endpoint(endpoint: SshEndpoint) -> Option<DiscoveredHost> {
    use crate::config::client_command;
    use crate::probe::{adb_device_state, AdbDeviceState};
    let stream = tokio::time::timeout(
        Duration::from_millis(750),
        TcpStream::connect((endpoint.host.as_str(), endpoint.port)),
    )
    .await
    .ok()?
    .ok()?;
    drop(stream);
    let serial = endpoint.label();
    let (banner, hostname) = match adb_device_state(&serial).await {
        AdbDeviceState::Device => {
            let mut command = Command::from(client_command("adb"));
            command
                .args(["-s", &serial, "shell", "--", "getprop ro.product.model"])
                .kill_on_drop(true)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null());
            let model = match tokio::time::timeout(Duration::from_secs(3), command.output()).await {
                Ok(Ok(output)) if output.status.success() => {
                    String::from_utf8_lossy(&output.stdout).trim().to_string()
                }
                _ => String::new(),
            };
            let hostname = (!model.is_empty()
                && model.len() <= 63
                && model
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)))
            .then_some(model);
            ("ADB · Android".to_string(), hostname)
        }
        AdbDeviceState::Unauthorized => ("ADB · da autorizzare sul device".to_string(), None),
        AdbDeviceState::Unavailable(_) => return None,
    };
    Some(DiscoveredHost {
        endpoint,
        banner,
        hostname,
    })
}

pub fn discovery_ports(extra: &str) -> Result<Vec<u16>, &'static str> {
    // 5555 = ADB TCP: la scansione segnala i device Android, autorizzati o no.
    let mut ports = vec![22, 2222, 22222, 5555];
    for token in extra.split(|c: char| c.is_whitespace() || c == ',' || c == ';') {
        if token.is_empty() {
            continue;
        }
        let port = token
            .parse::<u16>()
            .ok()
            .filter(|port| *port != 0)
            .ok_or("Inserisci porte tra 1 e 65535, separate da virgole.")?;
        if !ports.contains(&port) {
            if ports.len() >= 11 {
                return Err("Puoi aggiungere fino a 8 porte per scansione.");
            }
            ports.push(port);
        }
    }
    Ok(ports)
}

/// Controlla le porte SSH predefinite nella sola sottorete IPv4 /24 selezionata.
pub async fn discover_ssh_hosts(base: Ipv4Addr) -> Vec<DiscoveredHost> {
    discover_ssh_hosts_on_ports(base, vec![22, 2222, 22222, 5555]).await
}

pub async fn discover_ssh_hosts_on_ports(base: Ipv4Addr, ports: Vec<u16>) -> Vec<DiscoveredHost> {
    scan_discovery_ports(base, 1..=254, ports).await
}

async fn scan_discovery_ports(
    base: Ipv4Addr,
    addresses: std::ops::RangeInclusive<u8>,
    mut ports: Vec<u16>,
) -> Vec<DiscoveredHost> {
    const PARALLEL_PROBES: usize = 64;
    let [a, b, c, _] = base.octets();
    ports.retain(|port| *port != 0);
    ports.sort_unstable();
    ports.dedup();
    let mut endpoints =
        addresses.flat_map(|last| ports.iter().copied().map(move |port| (last, port)));
    let mut tasks = tokio::task::JoinSet::new();
    let probe = move |(last, port)| async move {
        let endpoint = SshEndpoint {
            host: Ipv4Addr::new(a, b, c, last).to_string(),
            port,
        };
        let found = if port == 5555 {
            probe_adb_endpoint(endpoint).await
        } else {
            probe_ssh_endpoint(endpoint).await
        };
        found.map(|host| ((last, port), host))
    };
    for endpoint in endpoints.by_ref().take(PARALLEL_PROBES) {
        tasks.spawn(probe(endpoint));
    }
    let mut found = Vec::new();
    while let Some(result) = tasks.join_next().await {
        if let Ok(Some(item)) = result {
            found.push(item);
        }
        if let Some(endpoint) = endpoints.next() {
            tasks.spawn(probe(endpoint));
        }
    }
    found.sort_unstable_by_key(|(endpoint, _)| *endpoint);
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

fn config_block_for(
    alias: &str,
    endpoint: &SshEndpoint,
    user: &str,
    identity: Option<&str>,
) -> String {
    let mut block = format!(
        "Host {alias}\n    HostName {}\n    Port {}\n",
        endpoint.host, endpoint.port
    );
    if !user.is_empty() {
        block.push_str(&format!("    User \"{user}\"\n"));
    }
    if let Some(identity) = identity {
        block.push_str(&format!(
            "    IdentityFile \"{identity}\"\n    IdentitiesOnly yes\n"
        ));
    }
    block.push_str("    ServerAliveInterval 30\n    ServerAliveCountMax 3\n");
    block
}

fn identity_option(path: &Path) -> Result<String, String> {
    let raw = path
        .to_str()
        .ok_or_else(|| "Percorso della chiave non valido".to_string())?;
    if !path.is_absolute()
        || !path.is_file()
        || path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("pub"))
    {
        return Err("Scegli un file di chiave privata esistente".into());
    }
    if raw.chars().any(|c| c.is_control() || c == '"')
        || raw.contains("\x24{")
        || raw.ends_with('\\')
    {
        return Err("Il percorso della chiave contiene caratteri non supportati".into());
    }
    #[cfg(windows)]
    let raw = raw.replace('\\', "/");
    Ok(raw.replace('%', "%%"))
}

#[derive(Debug)]
pub struct ImportedHost {
    pub alias: String,
    pub backup: Option<PathBuf>,
}

pub async fn import_discovered_host(
    endpoint: &SshEndpoint,
    user: &str,
    identity: Option<&Path>,
    other_network_aliases: &[String],
) -> Result<ImportedHost, String> {
    let path = ssh_config_path().ok_or_else(|| "Home dell'utente non disponibile".to_string())?;
    import_host(
        &path,
        endpoint,
        user,
        identity,
        false,
        other_network_aliases,
    )
    .await
}

async fn import_host(
    path: &Path,
    endpoint: &SshEndpoint,
    user: &str,
    identity: Option<&Path>,
    explicit_path: bool,
    other_network_aliases: &[String],
) -> Result<ImportedHost, String> {
    let user = user.trim();
    if user.chars().any(|c| c.is_control() || c == '"') || user.ends_with('\\') {
        return Err("Nome utente SSH non valido".into());
    }
    let identity = identity.map(identity_option).transpose()?;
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
    let matching: Vec<_> = hosts
        .iter()
        .filter(|host| endpoint.matches_profile(host))
        .collect();
    if matching.iter().any(|host| {
        !other_network_aliases
            .iter()
            .any(|alias| host.has_alias(alias))
    }) {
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
    let mut block = config_block_for(&alias, endpoint, user, identity.as_deref());
    if !matching.is_empty() {
        // Distinct LANs can reuse an IP, but must never share a trusted host key.
        block.push_str(&format!("    HostKeyAlias {alias}\n    CheckHostIP no\n"));
    }
    // OpenSSH usa il primo valore: utente e chiave devono precedere gli eventuali default.
    // Host * riapre il contesto globale prima delle direttive originali.
    let contents = if config.is_empty() {
        block
    } else {
        format!("{block}\nHost *\n{config}")
    };
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let parent = path
        .parent()
        .ok_or_else(|| "Cartella SSH non disponibile".to_string())?;
    std::fs::create_dir_all(parent)
        .map_err(|error| format!("creazione cartella SSH fallita: {error}"))?;
    let mut draft = tempfile::Builder::new()
        .prefix(".config-ssh-dash-")
        .tempfile_in(parent)
        .map_err(|error| format!("creazione profilo SSH di prova fallita: {error}"))?;
    draft
        .write_all(contents.as_bytes())
        .and_then(|_| draft.as_file().sync_all())
        .map_err(|error| format!("scrittura profilo SSH di prova fallita: {error}"))?;
    let draft = draft.into_temp_path();
    let resolved = resolve_profile(&alias, Some(&draft)).await?;
    if !resolved.is_direct()
        || SshEndpoint::new(&resolved.host_name, resolved.port).as_ref() != Some(endpoint)
        || (!user.is_empty() && resolved.user.as_deref() != Some(user))
        || identity.as_ref().is_some_and(|identity| {
            !resolved.identities_only
                || resolved.identity_file.as_deref() != Some(Path::new(identity))
        })
    {
        return Err(
            "Le regole del config SSH cambiano la destinazione, l’utente o la chiave scelti".into(),
        );
    }

    // Il lock è separato perché Windows non consente di sostituire un file bloccato.
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_file_name(".config-ssh-dash.lock"))
        .map_err(|error| format!("apertura del lock SSH fallita: {error}"))?;
    lock.try_lock()
        .map_err(|error| format!("config SSH in uso: {error}"))?;
    let backup = match original {
        Some(original) => {
            let current = std::fs::read(path)
                .map_err(|error| format!("rilettura del config SSH fallita: {error}"))?;
            if current != original.as_bytes() {
                return Err("Il config SSH è cambiato durante l’importazione. Riprova.".into());
            }
            let backup = path.with_file_name(format!("config-backup-{stamp}"));
            write_new(&backup, &current)
                .map_err(|error| format!("backup del config SSH fallito: {error}"))?;
            std::fs::set_permissions(
                &draft,
                std::fs::metadata(path)
                    .map_err(|error| error.to_string())?
                    .permissions(),
            )
            .map_err(|error| format!("permessi del config SSH non applicati: {error}"))?;
            draft.persist(path).map_err(|error| {
                format!("aggiornamento del config SSH fallito: {}", error.error)
            })?;
            Some(backup)
        }
        None => {
            draft
                .persist_noclobber(path)
                .map_err(|error| format!("creazione del config SSH fallita: {}", error.error))?;
            None
        }
    };
    Ok(ImportedHost { alias, backup })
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
        assert!(config_block_for(&a.generated_alias(), &a, "example", None)
            .contains("Port 2200\n    User \"example\""));
    }

    #[tokio::test]
    async fn imports_user_and_key_before_defaults_and_preserves_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config");
        let text = concat!(
            "Host *\n    User fallback\n    IdentitiesOnly no\n    IdentityFile ~/.ssh/example-default-key\n",
            "Host office reception\n    HostName 192.0.2.10\n",
            "Host family family-desktop\n    HostName 192.0.2.20\n",
            "Host office-desktop office-lan\n    HostName 192.0.2.10\n"
        );
        write_new(&path, text.as_bytes()).unwrap();
        let key = dir.path().join("identity with spaces");
        write_new(&key, b"fixture file without private material").unwrap();
        let hosts = crate::config::load_profiles(&path, true).await.unwrap();
        assert_eq!(hosts.len(), 2);
        assert!(hosts[0].has_alias("office-lan"));
        assert_eq!(hosts[1].alternate_aliases(), ["family-desktop"]);

        let endpoint = SshEndpoint::new("192.0.2.10", 2222).unwrap();
        let result = import_host(&path, &endpoint, "operator", Some(&key), true, &[])
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(result.backup.unwrap()).unwrap(),
            text
        );
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.ends_with(text));
        let imported = resolve_profile(&result.alias, Some(&path)).await.unwrap();
        assert_eq!(imported.user.as_deref(), Some("operator"));
        assert_eq!(imported.port, 2222);
        assert_eq!(
            imported.identity_file.as_deref(),
            Some(Path::new(&identity_option(&key).unwrap()))
        );
        assert!(imported.identities_only);
        let office = resolve_profile("office", Some(&path)).await.unwrap();
        assert_eq!(office.user.as_deref(), Some("fallback"));
        assert!(!office.identities_only);

        assert!(
            import_host(&path, &endpoint, "operator", Some(&key), true, &[])
                .await
                .is_err()
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
    }

    #[tokio::test]
    async fn probes_an_explicit_port_and_accepts_only_ssh() {
        use tokio::io::AsyncWriteExt as _;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint =
            SshEndpoint::new("127.0.0.1", listener.local_addr().unwrap().port()).unwrap();
        for banner in [
            b"HTTP/1.1 200 OK\r\n".as_slice(),
            b"SSH-2.0-Fixture\r\n".as_slice(),
        ] {
            let (found, ()) = tokio::join!(probe_ssh_endpoint(endpoint.clone()), async {
                let (mut client, _) = listener.accept().await.unwrap();
                client.write_all(banner).await.unwrap();
            });
            assert_eq!(found.is_some(), banner.starts_with(b"SSH-"));
        }
    }

    #[test]
    fn refuses_public_files_for_the_private_identity() {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("example.PUB");
        write_new(&key, b"fixture").unwrap();
        assert!(identity_option(&key).is_err());
    }

    #[test]
    fn subnet_base_zeroes_last_octet() {
        assert_eq!(
            subnet_base(Ipv4Addr::new(192, 0, 2, 42)),
            Ipv4Addr::new(192, 0, 2, 0)
        );
    }
}
#[tokio::test]
async fn separates_host_keys_for_the_same_address_on_different_networks() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("config");
    std::fs::write(
        &config,
        "Host office\n    HostName 192.0.2.21\n    User operator\n",
    )
    .unwrap();
    let endpoint = SshEndpoint::new("192.0.2.21", 22).unwrap();
    assert!(import_host(&config, &endpoint, "operator", None, true, &[])
        .await
        .is_err());
    let home = import_host(
        &config,
        &endpoint,
        "operator",
        None,
        true,
        &["office".into()],
    )
    .await
    .unwrap();
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(text.contains(&format!("HostKeyAlias {}", home.alias)));
    assert_eq!(
        crate::config::load_profiles(&config, true)
            .await
            .unwrap()
            .len(),
        2
    );
    assert!(import_host(
        &config,
        &endpoint,
        "operator",
        None,
        true,
        &["office".into()]
    )
    .await
    .is_err());
}
#[test]
fn normalizes_discovered_hostname_and_ignores_numeric_fallback() {
    assert_eq!(discovery_name("Desk.home.").as_deref(), Some("Desk"));
    assert_eq!(discovery_name("192.0.2.45"), None);
    assert_eq!(discovery_name("bad name.home"), None);
    assert_eq!(discovery_name(".home"), None);
}
#[test]
fn scan_ports_include_defaults_and_reject_invalid_entries() {
    assert_eq!(discovery_ports("").unwrap(), [22, 2222, 22222, 5555]);
    assert_eq!(
        discovery_ports(" 2200, 22222; 2200 65535 ").unwrap(),
        [22, 2222, 22222, 5555, 2200, 65535]
    );
    for invalid in ["0", "65536", "22-30", "ssh", "1 2 3 4 5 6 7 8 9"] {
        assert!(discovery_ports(invalid).is_err(), "{invalid}");
    }
}

#[tokio::test]
async fn subnet_scanner_preserves_nonstandard_ssh_port_and_ignores_other_protocols() {
    use tokio::io::AsyncWriteExt;
    let ssh = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let other = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ssh_port = ssh.local_addr().unwrap().port();
    let other_port = other.local_addr().unwrap().port();
    let (found, (), ()) = tokio::join!(
        scan_discovery_ports(Ipv4Addr::LOCALHOST, 1..=1, vec![ssh_port, other_port]),
        async {
            let (mut client, _) = ssh.accept().await.unwrap();
            client.write_all(b"SSH-2.0-Fixture\r\n").await.unwrap();
        },
        async {
            let (mut client, _) = other.accept().await.unwrap();
            client.write_all(b"HTTP/1.1 200 OK\r\n").await.unwrap();
        }
    );
    assert_eq!(found.len(), 1);
    assert_eq!(
        found[0].endpoint,
        SshEndpoint::new("127.0.0.1", ssh_port).unwrap()
    );
}
