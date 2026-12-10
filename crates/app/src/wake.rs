use std::future::Future;
use std::net::Ipv4Addr;
use std::time::Duration;

use ssh_dash_core::{mac_for_ip, probe_host, wake_on_lan, HostStatus, ProbeResult, SshHost};
use tokio::time::{sleep, timeout_at, Instant};

const WAIT: Duration = Duration::from_secs(90);
const RETRY: Duration = Duration::from_secs(3);
const CONNECT_TIMEOUT: Duration = Duration::from_millis(1500);

pub(crate) struct WakeResult {
    pub(crate) mac: Option<[u8; 6]>,
    pub(crate) status: WaitResult,
}

pub(crate) enum WaitResult {
    Connected(ProbeResult),
    AuthFailed(ProbeResult),
    TimedOut(ProbeResult),
}

pub(crate) async fn wake_and_wait(
    host: &SshHost,
    cached_mac: Option<[u8; 6]>,
) -> Result<WakeResult, String> {
    let first = probe_host(host, CONNECT_TIMEOUT).await;
    match first.status {
        HostStatus::Online => {
            return Ok(WakeResult {
                mac: first.mac,
                status: WaitResult::Connected(first),
            })
        }
        HostStatus::AuthFailed => {
            return Ok(WakeResult {
                mac: cached_mac,
                status: WaitResult::AuthFailed(first),
            })
        }
        _ => {}
    }
    let mac = match cached_mac {
        Some(mac) => mac,
        None => mac_for_ip(&host.host_name).await.ok_or_else(|| {
            format!(
                "MAC non trovato per {}. Serve una voce ARP recente per inviare il Wake-on-LAN.",
                host.alias
            )
        })?,
    };
    wake_on_lan(mac, Ipv4Addr::BROADCAST)
        .await
        .map_err(|error| format!("Invio del pacchetto Wake-on-LAN fallito: {error}"))?;
    let status = wait_for_ssh(first, WAIT, RETRY, || probe_host(host, CONNECT_TIMEOUT)).await;
    Ok(WakeResult {
        mac: Some(mac),
        status,
    })
}

async fn wait_for_ssh<F, Fut>(
    mut last: ProbeResult,
    limit: Duration,
    interval: Duration,
    mut probe: F,
) -> WaitResult
where
    F: FnMut() -> Fut,
    Fut: Future<Output = ProbeResult>,
{
    let deadline = Instant::now() + limit;
    while let Ok(result) = timeout_at(deadline, probe()).await {
        match result.status {
            HostStatus::Online => return WaitResult::Connected(result),
            HostStatus::AuthFailed => return WaitResult::AuthFailed(result),
            _ => last = result,
        }
        if timeout_at(deadline, sleep(interval)).await.is_err() {
            break;
        }
    }
    WaitResult::TimedOut(last)
}

#[cfg(test)]
mod tests {
    use super::{wait_for_ssh, HostStatus, ProbeResult, WaitResult};
    use std::future::ready;
    use std::time::Duration;

    fn result(status: HostStatus) -> ProbeResult {
        ProbeResult {
            status,
            ..ProbeResult::pending()
        }
    }

    #[tokio::test]
    async fn retries_until_ssh_is_online() {
        let mut statuses = [
            HostStatus::Offline,
            HostStatus::SshUnreachable,
            HostStatus::Online,
        ]
        .into_iter();
        let status = wait_for_ssh(
            result(HostStatus::Offline),
            Duration::from_secs(1),
            Duration::ZERO,
            || ready(result(statuses.next().unwrap())),
        )
        .await;
        assert!(matches!(status, WaitResult::Connected(_)));
    }

    #[tokio::test]
    async fn reports_authentication_failure_without_retrying() {
        let result = wait_for_ssh(
            result(HostStatus::Offline),
            Duration::from_secs(1),
            Duration::ZERO,
            || ready(result(HostStatus::AuthFailed)),
        )
        .await;
        assert!(matches!(result, WaitResult::AuthFailed(_)));
    }

    #[tokio::test]
    async fn stops_when_ssh_is_still_unavailable_at_the_deadline() {
        let result = wait_for_ssh(
            result(HostStatus::Offline),
            Duration::from_millis(10),
            Duration::from_secs(1),
            || ready(result(HostStatus::SshUnreachable)),
        )
        .await;
        assert!(
            matches!(result, WaitResult::TimedOut(last) if last.status == HostStatus::SshUnreachable)
        );
    }
}
