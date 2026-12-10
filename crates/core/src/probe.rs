use std::time::{Duration, Instant};

use tokio::net::TcpStream;
use tokio::process::Command;

use crate::config::SshHost;
use crate::wol::mac_for_ip;

/// Stato sintetico di un host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostStatus {
    Unknown,
    Offline,
    SshUnreachable,
    AuthFailed,
    Online,
}

impl HostStatus {
    pub fn label(self) -> &'static str {
        match self {
            HostStatus::Unknown => "in attesa",
            HostStatus::Offline => "spento",
            HostStatus::SshUnreachable => "acceso, SSH non risponde",
            HostStatus::AuthFailed => "SSH: autenticazione fallita",
            HostStatus::Online => "online",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            HostStatus::Unknown => "…",
            HostStatus::Offline => "spento",
            HostStatus::SshUnreachable => "ssh giù",
            HostStatus::AuthFailed => "auth",
            HostStatus::Online => "online",
        }
    }

    pub fn is_online(self) -> bool {
        matches!(self, HostStatus::Online)
    }
}

#[derive(Debug, Clone)]
pub struct ProbeResult {
    pub status: HostStatus,
    pub latency_ms: Option<u128>,
    pub detail: Option<String>,
    pub mac: Option<[u8; 6]>,
}

impl ProbeResult {
    pub fn pending() -> Self {
        Self {
            status: HostStatus::Unknown,
            latency_ms: None,
            detail: None,
            mac: None,
        }
    }

    fn new(status: HostStatus, latency_ms: Option<u128>, detail: Option<String>) -> Self {
        Self {
            status,
            latency_ms,
            detail,
            mac: None,
        }
    }
}

/// Sonda un host: TCP sulla porta SSH, poi autenticazione batch; se la porta
/// non risponde prova un ping per distinguere spento da SSH non attivo.
pub async fn probe_host(host: &SshHost, tcp_timeout: Duration) -> ProbeResult {
    let started = Instant::now();
    let endpoint = host.endpoint();

    match tokio::time::timeout(tcp_timeout, TcpStream::connect(&endpoint)).await {
        Ok(Ok(_stream)) => {
            let latency = started.elapsed().as_millis();
            match ssh_auth_check(host).await {
                Ok(()) => {
                    let mut result = ProbeResult::new(HostStatus::Online, Some(latency), None);
                    result.mac = mac_for_ip(&host.host_name).await;
                    result
                }
                Err(detail) => {
                    ProbeResult::new(HostStatus::AuthFailed, Some(latency), Some(detail))
                }
            }
        }
        Ok(Err(error)) => {
            let awake = ping_host(&host.host_name).await;
            let status = if awake {
                HostStatus::SshUnreachable
            } else {
                HostStatus::Offline
            };
            ProbeResult::new(status, None, Some(error.to_string()))
        }
        Err(_) => {
            let awake = ping_host(&host.host_name).await;
            let status = if awake {
                HostStatus::SshUnreachable
            } else {
                HostStatus::Offline
            };
            ProbeResult::new(status, None, Some(format!("timeout TCP su {endpoint}")))
        }
    }
}

async fn ssh_auth_check(host: &SshHost) -> Result<(), String> {
    let mut command = Command::new("ssh");
    command
        .arg("-o")
        .arg("BatchMode=yes")
        .arg("-o")
        .arg("ConnectTimeout=4")
        .arg("-o")
        .arg("StrictHostKeyChecking=accept-new")
        .arg("-p")
        .arg(host.port.to_string());
    if let Some(identity) = &host.identity_file {
        command.arg("-i").arg(identity);
    }
    command
        .arg(host.ssh_target())
        .arg("exit 0")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());

    match tokio::time::timeout(Duration::from_secs(8), command.output()).await {
        Ok(Ok(output)) if output.status.success() => Ok(()),
        Ok(Ok(output)) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let message = stderr
                .lines()
                .rev()
                .find(|line| !line.trim().is_empty())
                .map(|line| line.trim().to_string())
                .unwrap_or_else(|| format!("ssh è uscito con {}", output.status));
            Err(message)
        }
        Ok(Err(error)) => Err(format!("impossibile avviare ssh: {error}")),
        Err(_) => Err("ssh: timeout".to_string()),
    }
}

pub async fn ping_host(host: &str) -> bool {
    let mut command = Command::new("ping");
    if cfg!(windows) {
        command.args(["-n", "1", "-w", "1200"]);
    } else {
        command.args(["-c", "1", "-W", "2"]);
    }
    command
        .arg(host)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    matches!(command.status().await, Ok(status) if status.success())
}
