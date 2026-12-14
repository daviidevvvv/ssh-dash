use std::time::Duration;

use tokio::process::Command;

use crate::config::{client_command, ssh_client, SshHost};
use crate::probe::{adb_device_state, AdbDeviceState};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_OUTPUT_CHARS: usize = 16384;

#[derive(Debug, Clone)]
pub struct RemoteCommandOutput {
    pub success: bool,
    pub text: String,
}

fn ssh_command() -> Command {
    let mut command = Command::from(ssh_client("ssh", true));
    command
        .args(["-T", "-o", "SessionType=default"])
        .kill_on_drop(true);
    command
}

/// Comando per una shell interattiva persistente (stdin/stdout pipe):
/// OpenSSH per gli host SSH, `adb shell` per i device Android.
pub fn ssh_shell_command(host: &SshHost) -> Command {
    if host.is_adb() {
        let mut command = Command::from(client_command("adb"));
        command
            .args(["-s", &host.adb_serial(), "shell"])
            .kill_on_drop(true)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        return command;
    }
    let mut command = ssh_command();
    command
        .args(["--", &host.alias])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    command
}

/// Esegue un singolo comando remoto via SSH e restituisce output (stdout,
/// piu' stderr in caso di errore) troncato. Ok anche con exit code != 0:
/// il chiamante decide come interpretare success=false.
pub async fn run_remote_command(
    host: &SshHost,
    remote_command: &str,
) -> Result<RemoteCommandOutput, String> {
    run_remote_command_timeout(host, remote_command, COMMAND_TIMEOUT).await
}

/// Esegue un comando su Android via `adb shell`: il device riceve l'intera
/// stringa come un unico argomento dopo `--`, quindi `;`, `|` e `$(...)`
/// vengono valutati dalla shell del device. Su Windows il quoting degli
/// argomenti con spazi/virgolette resta best-effort (limite di adb.exe).
async fn run_adb_command(
    host: &SshHost,
    remote_command: &str,
    timeout: Duration,
) -> Result<RemoteCommandOutput, String> {
    match adb_device_state(&host.adb_serial()).await {
        AdbDeviceState::Device => {}
        AdbDeviceState::Unauthorized => {
            return Err(
                "ADB non autorizzato: consenti il debug ADB sullo schermo del device".to_string(),
            );
        }
        AdbDeviceState::Unavailable(detail) => {
            return Err(format!("ADB non disponibile: {detail}"));
        }
    }
    let mut command = Command::from(client_command("adb"));
    command
        .args(["-s", &host.adb_serial(), "shell", "--", remote_command])
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null());
    let output = match tokio::time::timeout(timeout, command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => return Err(format!("impossibile avviare adb: {error}")),
        Err(_) => return Err("adb: timeout del comando".to_string()),
    };
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() && !stderr.trim().is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str("[stderr] ");
        text.push_str(stderr.trim());
    }
    Ok(RemoteCommandOutput {
        success: output.status.success(),
        text: truncate_chars(&text, MAX_OUTPUT_CHARS),
    })
}

pub async fn run_remote_command_timeout(
    host: &SshHost,
    remote_command: &str,
    timeout: Duration,
) -> Result<RemoteCommandOutput, String> {
    if host.is_adb() {
        return run_adb_command(host, remote_command, timeout).await;
    }
    let mut command = ssh_command();
    command.args(["--", &host.alias, remote_command]);
    let run = command.output();
    let output = match tokio::time::timeout(timeout, run).await {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => return Err(format!("impossibile avviare ssh: {error}")),
        Err(_) => return Err("ssh: timeout del comando".to_string()),
    };
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() && !stderr.trim().is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str("[stderr] ");
        text.push_str(stderr.trim());
    }
    Ok(RemoteCommandOutput {
        success: output.status.success(),
        text: truncate_chars(&text, MAX_OUTPUT_CHARS),
    })
}

pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let head: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{head}…")
}

#[derive(Debug, Clone, Default)]
pub struct RemoteMetrics {
    pub hostname: String,
    pub os: String,
    pub uptime: String,
    pub cpu: String,
    pub memory: String,
    pub disk: String,
    pub memory_used_pct: Option<f64>,
    pub disk_used_pct: Option<f64>,
}

fn base64_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Comando powershell remoto via -EncodedCommand (base64 UTF-16LE):
/// nessun problema di quoting attraverso cmd.exe, ssh e shell remota.
pub fn powershell_encoded_command(script: &str) -> String {
    let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    format!(
        "powershell -NoProfile -NonInteractive -EncodedCommand {}",
        base64_encode(&utf16)
    )
}

const WINDOWS_METRICS_SCRIPT: &str = "$os=Get-CimInstance Win32_OperatingSystem; $d=Get-PSDrive C; Write-Output \"__HOST__=$env:COMPUTERNAME\"; Write-Output \"__OS__=$env:OS\"; Write-Output \"__UPTIME__=$((Get-Date)-$os.LastBootUpTime)\"; Write-Output \"__CPU__=$([math]::Round((Get-CimInstance Win32_Processor | Measure-Object -Property LoadPercentage -Average).Average))\"; Write-Output \"__MEM__=$($os.TotalVisibleMemorySize) $($os.FreePhysicalMemory)\"; Write-Output \"__DISK__=$($d.Used) $($d.Free)\"";

const UNIX_METRICS_SCRIPT: &str = "echo __HOST__=$(hostname); echo __OS__=$(uname -sr); echo __UPTIME__=$(uptime -p 2>/dev/null || uptime); awk '/MemTotal/{print \"__MEMKB__=\" $2}' /proc/meminfo 2>/dev/null; cat /proc/loadavg 2>/dev/null | awk '{print \"__CPU__=\" $1\" \"$2\" \"$3}'; free -m 2>/dev/null | awk '/Mem:/{print \"__MEM__=\" $2\" \"$3}'; df -h / 2>/dev/null | awk 'NR==2{print \"__DISK__=\" $2\" \"$3\" \"$5}'";

fn humanize_timespan(value: &str) -> String {
    let (days, rest) = match value.split_once('.') {
        Some((head, rest))
            if !head.is_empty()
                && head.chars().all(|c| c.is_ascii_digit())
                && rest.contains(':') =>
        {
            (head.parse::<u64>().unwrap_or(0), rest)
        }
        _ => (0, value),
    };
    let parts: Vec<&str> = rest.split(':').collect();
    if parts.len() != 3 {
        return value.to_string();
    }
    let hours: u64 = parts[0].parse().unwrap_or(0);
    let minutes: u64 = parts[1].parse().unwrap_or(0);
    let seconds: u64 = parts[2]
        .split('.')
        .next()
        .unwrap_or("0")
        .parse()
        .unwrap_or(0);
    if days > 0 {
        format!("{days}g {hours}h {minutes}m")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else {
        format!("{minutes}m {seconds}s")
    }
}

fn memory_from_kb(total_kb: u64, free_kb: u64) -> String {
    let used = total_kb.saturating_sub(free_kb);
    format!(
        "{:.1} / {:.1} GB",
        used as f64 / 1048576.0,
        total_kb as f64 / 1048576.0
    )
}

fn disk_from_bytes(used: u64, free: u64) -> String {
    let total = used + free;
    let pct = (used * 100).checked_div(total).unwrap_or(0);
    format!(
        "{:.0} GB usati di {:.0} GB ({pct}%)",
        used as f64 / 1073741824.0,
        total as f64 / 1073741824.0
    )
}

fn parse_markers(text: &str, windows: bool) -> Option<RemoteMetrics> {
    let mut metrics = RemoteMetrics {
        hostname: "-".to_string(),
        os: "-".to_string(),
        uptime: "-".to_string(),
        cpu: "-".to_string(),
        memory: "-".to_string(),
        disk: "-".to_string(),
        memory_used_pct: None,
        disk_used_pct: None,
    };
    let mut saw_host = false;
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix("__") else {
            continue;
        };
        let Some((key, value)) = rest.split_once('=') else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        match key {
            "HOST__" => {
                metrics.hostname = value.to_string();
                saw_host = true;
            }
            "OS__" => metrics.os = value.to_string(),
            "UPTIME__" => {
                metrics.uptime = if windows {
                    humanize_timespan(value)
                } else {
                    value.to_string()
                };
            }
            "CPU__" => {
                metrics.cpu = if windows {
                    format!("{value} % (media CPU)")
                } else {
                    format!("{value} (1/5/15 min)")
                };
            }
            "MEMKB__" => {
                if let Ok(total) = value.parse::<u64>() {
                    metrics.memory = format!("{} KB totali (MemTotal)", total);
                }
            }
            "MEM__" => {
                let fields: Vec<&str> = value.split_whitespace().collect();
                if windows {
                    if let (Some(total), Some(free)) = (
                        fields.first().and_then(|f| f.parse::<u64>().ok()),
                        fields.get(1).and_then(|f| f.parse::<u64>().ok()),
                    ) {
                        metrics.memory = memory_from_kb(total, free);
                        metrics.memory_used_pct = (total > 0)
                            .then(|| total.saturating_sub(free) as f64 * 100.0 / total as f64);
                    }
                } else if fields.len() >= 2 {
                    metrics.memory = format!("{} / {} MiB", fields[1], fields[0]);
                    metrics.memory_used_pct =
                        match (fields[0].parse::<f64>(), fields[1].parse::<f64>()) {
                            (Ok(total), Ok(used)) if total > 0.0 => Some(used * 100.0 / total),
                            _ => None,
                        };
                }
            }
            "DISK__" => {
                let fields: Vec<&str> = value.split_whitespace().collect();
                if windows {
                    if let (Some(used), Some(free)) = (
                        fields.first().and_then(|f| f.parse::<u64>().ok()),
                        fields.get(1).and_then(|f| f.parse::<u64>().ok()),
                    ) {
                        metrics.disk = disk_from_bytes(used, free);
                        metrics.disk_used_pct =
                            (used + free > 0).then(|| used as f64 * 100.0 / (used + free) as f64);
                    }
                } else if fields.len() >= 3 {
                    metrics.disk = format!("{} usati di {} ({})", fields[1], fields[0], fields[2]);
                    metrics.disk_used_pct = fields[2].trim_end_matches('%').parse::<f64>().ok();
                }
            }
            _ => {}
        }
    }
    saw_host.then_some(metrics)
}

fn humanize_android_uptime(seconds: f64) -> String {
    let total = seconds.max(0.0) as u64;
    let days = total / 86400;
    let hours = (total % 86400) / 3600;
    let minutes = (total % 3600) / 60;
    let secs = total % 60;
    if days > 0 {
        format!("{days}g {hours}h {minutes}m")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m {secs}s")
    } else {
        format!("{secs}s")
    }
}

fn parse_android_meminfo(text: &str) -> Option<(u64, u64)> {
    let mut total = None;
    let mut available = None;
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        match (parts.next(), parts.next()) {
            (Some("MemTotal:"), Some(value)) => total = value.parse().ok(),
            (Some("MemAvailable:"), Some(value)) => available = value.parse().ok(),
            _ => {}
        }
    }
    match (total, available) {
        (Some(total), Some(available)) if total > 0 => Some((total, available)),
        _ => None,
    }
}

fn parse_android_df(text: &str) -> Option<(u64, u64, String)> {
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 5 || fields[0] == "Filesystem" {
            continue;
        }
        if let (Ok(total_kb), Ok(used_kb)) = (fields[1].parse::<u64>(), fields[2].parse::<u64>()) {
            return Some((used_kb, total_kb, fields[4].to_string()));
        }
    }
    None
}

fn gb_from_kb(kb_as_f64: f64) -> String {
    format!("{:.1}", kb_as_f64 / 1048576.0)
}

/// Metriche Android con comandi singoli semplici (niente quoting annidato):
/// getprop, /proc/loadavg, /proc/meminfo, df /data.
async fn fetch_android_metrics(host: &SshHost) -> Result<RemoteMetrics, String> {
    let model = run_remote_command(host, "getprop ro.product.model").await?;
    let hostname = model.text.trim().to_string();
    if hostname.is_empty() {
        return Err(format!(
            "impossibile leggere le metriche ADB da {}: {}",
            host.adb_serial(),
            model.text.trim()
        ));
    }
    let mut metrics = RemoteMetrics {
        hostname,
        os: "-".to_string(),
        uptime: "-".to_string(),
        cpu: "-".to_string(),
        memory: "-".to_string(),
        disk: "-".to_string(),
        memory_used_pct: None,
        disk_used_pct: None,
    };
    let release = run_remote_command(host, "getprop ro.build.version.release").await?;
    let sdk = run_remote_command(host, "getprop ro.build.version.sdk").await?;
    let manufacturer = run_remote_command(host, "getprop ro.product.manufacturer").await?;
    let release = release.text.trim();
    let sdk = sdk.text.trim();
    let brand = manufacturer.text.trim();
    metrics.os = match (release.is_empty(), sdk.is_empty(), brand.is_empty()) {
        (false, false, false) => format!("Android {release} (API {sdk}) · {brand}"),
        (false, _, _) => format!("Android {release}"),
        _ => "Android".to_string(),
    };
    if let Ok(uptime) = run_remote_command(host, "cat /proc/uptime").await {
        if let Some(first) = uptime.text.split_whitespace().next() {
            if let Ok(seconds) = first.parse::<f64>() {
                metrics.uptime = humanize_android_uptime(seconds);
            }
        }
    }
    if let Ok(loadavg) = run_remote_command(host, "cat /proc/loadavg").await {
        let fields: Vec<&str> = loadavg.text.split_whitespace().collect();
        if fields.len() >= 3 {
            metrics.cpu = format!("{} {} {} (1/5/15 min)", fields[0], fields[1], fields[2]);
        }
    }
    if let Ok(meminfo) = run_remote_command(host, "cat /proc/meminfo").await {
        if let Some((total_kb, available_kb)) = parse_android_meminfo(&meminfo.text) {
            metrics.memory = memory_from_kb(total_kb, available_kb);
            metrics.memory_used_pct =
                Some(total_kb.saturating_sub(available_kb) as f64 * 100.0 / total_kb as f64);
        }
    }
    if let Ok(df) = run_remote_command(host, "df /data").await {
        if let Some((used_kb, total_kb, pct)) = parse_android_df(&df.text) {
            metrics.disk = format!(
                "{} GB usati di {} GB ({})",
                gb_from_kb(used_kb as f64),
                gb_from_kb(total_kb as f64),
                pct
            );
            metrics.disk_used_pct = pct.trim_end_matches('%').parse().ok();
        }
    }
    Ok(metrics)
}

pub async fn fetch_metrics(host: &SshHost) -> Result<RemoteMetrics, String> {
    if host.is_adb() {
        return fetch_android_metrics(host).await;
    }
    let windows_command = powershell_encoded_command(WINDOWS_METRICS_SCRIPT);
    if let Ok(output) = run_remote_command(host, &windows_command).await {
        if output.success {
            if let Some(metrics) = parse_markers(&output.text, true) {
                return Ok(metrics);
            }
        }
    }
    let output = run_remote_command(host, UNIX_METRICS_SCRIPT).await?;
    if output.success {
        if let Some(metrics) = parse_markers(&output.text, false) {
            return Ok(metrics);
        }
    }
    Err("impossibile leggere le metriche: piattaforma non riconosciuta".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_known_vectors() {
        assert_eq!(base64_encode(b"hello"), "aGVsbG8=");
        assert_eq!(base64_encode(b"A\0"), "QQA=");
        assert!(powershell_encoded_command("Write-Output 1")
            .starts_with("powershell -NoProfile -NonInteractive -EncodedCommand "));
    }

    #[test]
    fn parses_windows_markers() {
        let text = "__HOST__=DESKTOP-X\n__OS__=Windows_NT\n__UPTIME__=1.02:03:04\n__MEM__=16777216 4194304\n__DISK__=107374182400 107374182400";
        let m = parse_markers(text, true).unwrap();
        assert_eq!(m.hostname, "DESKTOP-X");
        assert_eq!(m.os, "Windows_NT");
        assert_eq!(m.memory, "12.0 / 16.0 GB");
        assert_eq!(m.disk, "100 GB usati di 200 GB (50%)");
    }

    #[test]
    fn parses_unix_markers() {
        let text = "__HOST__=pi\n__OS__=Linux aarch64\n__UPTIME__=up 3 days\n__CPU__=0.10 0.20 0.30\n__MEM__=16000 4200\n__DISK__=100G 42G 42%";
        let m = parse_markers(text, false).unwrap();
        assert_eq!(m.memory, "4200 / 16000 MiB");
        assert_eq!(m.disk, "42G usati di 100G (42%)");
        assert!(m.cpu.contains("0.10"));
    }

    #[test]
    fn markers_require_hostname() {
        assert!(parse_markers("__OS__=Windows_NT", true).is_none());
        assert!(parse_markers("garbage\nnessun marcatore", false).is_none());
    }

    #[test]
    fn humanizes_timespan() {
        assert_eq!(humanize_timespan("20:07:39.5801285"), "20h 7m");
        assert_eq!(humanize_timespan("1.02:03:04.5"), "1g 2h 3m");
        assert_eq!(humanize_timespan("0:05:09.1"), "5m 9s");
        assert_eq!(humanize_timespan("boh"), "boh");
    }

    #[test]
    fn parses_android_metrics_fields() {
        let (total, available) = parse_android_meminfo(
            "MemTotal: 4003212 kB\nMemFree: 1 kB\nMemAvailable: 2568072 kB\n",
        )
        .unwrap();
        assert_eq!((total, available), (4003212, 2568072));
        let text = "Filesystem 1K-blocks Used Available Use% Mounted on\n/dev/block/mmcblk2p14 53870640 12202572 41520612 23% /storage/emulated/0/Android/obb";
        let (used, total, pct) = parse_android_df(text).unwrap();
        assert_eq!((used, total, pct.as_str()), (12202572, 53870640, "23%"));
        assert_eq!(humanize_android_uptime(461569.0), "5g 8h 12m");
        assert_eq!(humanize_android_uptime(125.0), "2m 5s");
        assert_eq!(humanize_android_uptime(0.0), "0s");
    }

    #[test]
    fn truncates_by_chars() {
        let text = "a".repeat(10);
        assert_eq!(truncate_chars(&text, 5).chars().count(), 5);
        assert_eq!(truncate_chars("ciao", 10), "ciao");
    }
}
