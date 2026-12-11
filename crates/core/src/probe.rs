use std::time::{Duration, Instant};

use tokio::net::TcpStream;
use tokio::process::Command;

use crate::config::{client_command, ssh_client, SshHost};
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
            HostStatus::Offline => "host non raggiungibile",
            HostStatus::SshUnreachable => "SSH non disponibile",
            HostStatus::AuthFailed => "SSH: autenticazione fallita",
            HostStatus::Online => "online",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            HostStatus::Unknown => "…",
            HostStatus::Offline => "host non raggiungibile",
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
    if let Some(error) = &host.config_error {
        return ProbeResult::new(HostStatus::SshUnreachable, None, Some(error.clone()));
    }

    let latency = if host.is_direct() {
        let started = Instant::now();
        match tokio::time::timeout(
            tcp_timeout,
            TcpStream::connect((host.host_name.as_str(), host.port)),
        )
        .await
        {
            Ok(Ok(_)) => Some(started.elapsed().as_millis()),
            failure => {
                let detail = match failure {
                    Ok(Err(error)) => error.to_string(),
                    Err(_) => format!("timeout TCP su {}", host.endpoint()),
                    Ok(Ok(_)) => unreachable!(),
                };
                let status = if ping_host(&host.host_name).await {
                    HostStatus::SshUnreachable
                } else {
                    HostStatus::Offline
                };
                return ProbeResult::new(status, None, Some(detail));
            }
        }
    } else {
        None
    };

    match ssh_auth_check(host, false).await {
        Ok(()) => {
            let mut result = ProbeResult::new(HostStatus::Online, latency, None);
            if host.is_direct() {
                result.mac = mac_for_ip(&host.host_name).await;
            }
            result
        }
        Err(detail) => {
            let status = if detail.contains("Permission denied") {
                HostStatus::AuthFailed
            } else {
                HostStatus::SshUnreachable
            };
            ProbeResult::new(status, latency, Some(detail))
        }
    }
}

/// Checks a saved peer for LAN identification. Only an already trusted
/// SSH identity can provide evidence of the current group.
pub async fn confirms_network_host(host: &SshHost) -> bool {
    host.is_direct() && ssh_auth_check(host, true).await.is_ok()
}

async fn ssh_auth_check(host: &SshHost, require_known_key: bool) -> Result<(), String> {
    let mut command = Command::from(ssh_client("ssh", true));
    if require_known_key {
        command.args([
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "VerifyHostKeyDNS=no",
            "-o",
            "UpdateHostKeys=no",
        ]);
    }
    command
        .args([
            "-T",
            "-o",
            "SessionType=default",
            "--",
            &host.alias,
            "exit 0",
        ])
        .kill_on_drop(true)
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
    let mut command = Command::from(client_command("ping"));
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
