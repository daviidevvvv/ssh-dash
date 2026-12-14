use std::path::Path;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::config::{client_command, ssh_client, SshHost};
use crate::probe::{adb_device_state, AdbDeviceState};

mod preview;

pub use preview::read_remote_text;

const SFTP_TIMEOUT: Duration = Duration::from_secs(30);
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Una voce di una cartella remota.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: String,
}

/// Risultato del listing di una cartella remota.
#[derive(Debug, Clone)]
pub struct RemoteListing {
    pub path: String,
    pub entries: Vec<RemoteEntry>,
}

/// Quoting per un percorso passato alla shell Android: solo apici singoli,
/// niente apici o newline nel nome (parita' con quote() di SFTP).
fn quote_adb_path(path: &str) -> Result<String, String> {
    if path.contains('\'') || path.contains('\n') || path.contains('\r') {
        return Err(format!("nome non supportato (apici o newline): {path}"));
    }
    Ok(format!("'{path}'"))
}

async fn require_adb_device(host: &SshHost) -> Result<(), String> {
    match adb_device_state(&host.adb_serial()).await {
        AdbDeviceState::Device => Ok(()),
        AdbDeviceState::Unauthorized => {
            Err("ADB non autorizzato: consenti il debug ADB sullo schermo del device".to_string())
        }
        AdbDeviceState::Unavailable(detail) => Err(format!("ADB non disponibile: {detail}")),
    }
}

/// Esegue `adb -s <serial> <args...>` e restituisce stdout+stderr in caso di errore.
async fn run_adb(host: &SshHost, args: &[&str], timeout: Duration) -> Result<String, String> {
    require_adb_device(host).await?;
    let mut command = Command::from(client_command("adb"));
    command
        .args(["-s", &host.adb_serial()])
        .args(args)
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let output = match tokio::time::timeout(timeout, command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => return Err(format!("impossibile avviare adb: {error}")),
        Err(_) => return Err(format!("adb: tempo scaduto ({} s)", timeout.as_secs())),
    };
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Err(clean_error(
            &combined,
            &format!("adb uscito con {}", output.status),
        ))
    }
}

/// `adb shell -- <command>` sul device (la shell Android valuta `;`, glob, ecc.).
async fn adb_shell_output(
    host: &SshHost,
    remote_command: &str,
    timeout: Duration,
) -> Result<String, String> {
    run_adb(host, &["shell", "--", remote_command], timeout).await
}

fn sftp_command(host: &SshHost) -> Command {
    let target = if host.alias.contains(':') {
        format!("[{}]", host.alias)
    } else {
        host.alias.clone()
    };
    let mut command = Command::from(ssh_client("sftp", true));
    command
        .args(["-q", "-b", "-", "--", &target])
        .kill_on_drop(true)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    command
}

async fn run_sftp(host: &SshHost, script: &str) -> Result<String, String> {
    run_sftp_with_timeout(host, script, SFTP_TIMEOUT).await
}

async fn run_sftp_with_timeout(
    host: &SshHost,
    script: &str,
    timeout: Duration,
) -> Result<String, String> {
    let run = async {
        let mut child = sftp_command(host)
            .spawn()
            .map_err(|error| format!("impossibile avviare sftp: {error}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(script.as_bytes())
                .await
                .map_err(|error| format!("invio comandi sftp fallito: {error}"))?;
        }
        child
            .wait_with_output()
            .await
            .map_err(|error| format!("sftp in attesa fallito: {error}"))
    };

    match tokio::time::timeout(timeout, run).await {
        Ok(Ok(output)) if output.status.success() => {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        }
        Ok(Ok(output)) => {
            let combined = format!(
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            Err(clean_error(
                &combined,
                &format!("sftp uscito con {}", output.status),
            ))
        }
        Ok(Err(error)) => Err(error),
        Err(_) => Err(format!("sftp: tempo scaduto ({} s)", timeout.as_secs())),
    }
}

fn clean_error(text: &str, fallback: &str) -> String {
    let meaningful: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| {
            !line.is_empty()
                && !line.starts_with("Connected to")
                && *line != "sftp>"
                && !line.starts_with("sftp> ")
        })
        .collect();
    match meaningful.last() {
        Some(line) => line.to_string(),
        None => fallback.to_string(),
    }
}

fn quote(path: &str) -> Result<String, String> {
    if path.contains('"') || path.contains('\n') || path.contains('\r') {
        return Err(format!(
            "nome non supportato (virgolette o newline): {path}"
        ));
    }
    Ok(format!("\"{path}\""))
}

fn local_arg(path: &Path) -> Result<String, String> {
    let text = path.to_string_lossy().replace('\\', "/");
    quote(&text)
}

pub fn join_remote(base: &str, name: &str) -> String {
    if base.is_empty() || base == "/" {
        format!("/{name}")
    } else if let Some(stripped) = base.strip_suffix('/') {
        format!("{stripped}/{name}")
    } else {
        format!("{base}/{name}")
    }
}

pub fn parent_remote(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return "/".to_string();
    }
    match trimmed.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(index) => trimmed[..index].to_string(),
    }
}

pub async fn remote_home(host: &SshHost) -> Result<String, String> {
    if host.is_adb() {
        // La home della shell ADB e' `/`: il punto utile sul device e' /sdcard.
        return Ok("/sdcard".to_string());
    }
    let output = run_sftp(host, "pwd\n").await?;
    for line in output.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("Remote working directory:") {
            let home = rest.trim();
            if !home.is_empty() {
                return Ok(home.to_string());
            }
        }
    }
    Err("impossibile determinare la home remota (pwd senza risposta)".to_string())
}

pub async fn list_remote_dir(host: &SshHost, remote_path: &str) -> Result<RemoteListing, String> {
    let resolved = if remote_path.trim().is_empty() {
        remote_home(host).await?
    } else {
        remote_path.to_string()
    };
    let output = if host.is_adb() {
        // `ls -l /sdcard` senza slash mostra il symlink stesso: con lo slash
        // elenca il contenuto, come ci si aspetta aprendo una cartella.
        let target = if resolved.ends_with('/') {
            resolved.clone()
        } else {
            format!("{resolved}/")
        };
        adb_shell_output(
            host,
            &format!("ls -l {}", quote_adb_path(&target)?),
            SFTP_TIMEOUT,
        )
        .await?
    } else {
        run_sftp(host, &format!("ls -l {}\n", quote(&resolved)?)).await?
    };

    let mut entries: Vec<RemoteEntry> = Vec::new();
    for line in output.lines() {
        let line = line.trim_end();
        if line.is_empty() || line.starts_with("sftp>") || line.starts_with("Connected to") {
            continue;
        }
        if let Some(mut entry) = parse_ls_line(line) {
            if entry.name == "." || entry.name == ".." {
                continue;
            }
            entry.path = join_remote(&resolved, &entry.name);
            entries.push(entry);
        }
    }
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(RemoteListing {
        path: resolved,
        entries,
    })
}

fn parse_ls_line(line: &str) -> Option<RemoteEntry> {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    if tokens.len() < 8 {
        return None;
    }
    let permissions = tokens[0];
    if permissions.len() < 5 || !permissions.starts_with(['d', '-', 'l', 'b', 'c', 'p', 's']) {
        return None;
    }
    let size: u64 = tokens[4].parse().ok()?;
    // Android (toybox) usa date ISO `2024-09-09 10:58` (2 token) invece del
    // formato Unix `Sep 9 10:58` (3 token): il nome inizia un token prima.
    let iso_date = tokens[5].len() == 10
        && tokens[5].contains('-')
        && tokens[5].chars().all(|c| c.is_ascii_digit() || c == '-');
    let (modified, name) = if iso_date {
        (tokens[5..7].join(" "), tokens[7..].join(" "))
    } else {
        if tokens.len() < 9 {
            return None;
        }
        (tokens[5..8].join(" "), tokens[8..].join(" "))
    };
    if name.is_empty() {
        return None;
    }
    Some(RemoteEntry {
        name,
        path: String::new(),
        is_dir: permissions.starts_with('d'),
        size,
        modified,
    })
}

pub async fn download_file(
    host: &SshHost,
    remote_path: &str,
    local_path: &Path,
) -> Result<(), String> {
    let directory = local_path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let staged = tempfile::Builder::new()
        .prefix(".ssh-dash-download-")
        .tempfile_in(directory)
        .map_err(|error| format!("impossibile preparare il download: {error}"))?
        .into_temp_path();
    if host.is_adb() {
        // adb pull non accetta bene un file temporaneo gia' esistente ovunque:
        // lo rimuoviamo e lasciamo che pull crei la destinazione.
        let staged_path: &Path = staged.as_ref();
        let local = staged_path.to_string_lossy().replace('\\', "/");
        let _ = std::fs::remove_file(staged_path);
        run_adb(host, &["pull", remote_path, &local], TRANSFER_TIMEOUT).await?;
    } else {
        run_sftp_with_timeout(
            host,
            &format!("get {} {}\n", quote(remote_path)?, local_arg(&staged)?),
            TRANSFER_TIMEOUT,
        )
        .await?;
    }
    staged
        .persist(local_path)
        .map_err(|error| format!("impossibile salvare il download: {error}"))?;
    Ok(())
}

pub async fn upload_file(
    host: &SshHost,
    local_path: &Path,
    remote_path: &str,
) -> Result<(), String> {
    if host.is_adb() {
        let local = local_path.to_string_lossy().replace('\\', "/");
        run_adb(host, &["push", &local, remote_path], TRANSFER_TIMEOUT).await?;
        return Ok(());
    }
    run_sftp_with_timeout(
        host,
        &format!("put {} {}\n", local_arg(local_path)?, quote(remote_path)?),
        TRANSFER_TIMEOUT,
    )
    .await?;
    Ok(())
}

pub async fn delete_remote(host: &SshHost, remote_path: &str, is_dir: bool) -> Result<(), String> {
    if host.is_adb() {
        let command = if is_dir { "rmdir" } else { "rm" };
        adb_shell_output(
            host,
            &format!("{command} {}", quote_adb_path(remote_path)?),
            SFTP_TIMEOUT,
        )
        .await?;
        return Ok(());
    }
    let command = if is_dir { "rmdir" } else { "rm" };
    run_sftp(host, &format!("{command} {}\n", quote(remote_path)?)).await?;
    Ok(())
}

pub async fn make_remote_dir(host: &SshHost, remote_path: &str) -> Result<(), String> {
    if host.is_adb() {
        adb_shell_output(
            host,
            &format!("mkdir {}", quote_adb_path(remote_path)?),
            SFTP_TIMEOUT,
        )
        .await?;
        return Ok(());
    }
    run_sftp(host, &format!("mkdir {}\n", quote(remote_path)?)).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_linux_ls_line() {
        let entry = parse_ls_line("-rw-r--r-- 1 david david 4096 Dec  9 17:00 notes.txt").unwrap();
        assert!(!entry.is_dir);
        assert_eq!(entry.size, 4096);
        assert_eq!(entry.name, "notes.txt");
        assert_eq!(entry.modified, "Dec 9 17:00");
    }

    #[test]
    fn parses_windows_ls_line_with_spaces_in_name() {
        let entry =
            parse_ls_line("dr-x******    1 -        -               0 Jun 30  2023 3D Objects")
                .unwrap();
        assert!(entry.is_dir);
        assert_eq!(entry.name, "3D Objects");
        assert_eq!(entry.modified, "Jun 30 2023");
    }

    #[test]
    fn parses_android_iso_ls_line() {
        let entry =
            parse_ls_line("drwxrws--- 2 u0_a85 media_rw 4096 2024-09-09 10:58 Alarms").unwrap();
        assert!(entry.is_dir);
        assert_eq!(entry.size, 4096);
        assert_eq!(entry.modified, "2024-09-09 10:58");
        assert_eq!(entry.name, "Alarms");
        let named =
            parse_ls_line("-rw-r--r-- 1 root root 21 2009-01-01 00:00 My File.txt").unwrap();
        assert_eq!(named.name, "My File.txt");
    }

    #[test]
    fn rejects_garbage_lines() {
        assert!(parse_ls_line("total 42").is_none());
        assert!(parse_ls_line("").is_none());
    }

    #[test]
    fn joins_and_parents_remote_paths() {
        assert_eq!(join_remote("/", "etc"), "/etc");
        assert_eq!(
            join_remote("/C:/Users/PackardBell", "Downloads"),
            "/C:/Users/PackardBell/Downloads"
        );
        assert_eq!(join_remote("/home/david/", "x"), "/home/david/x");
        assert_eq!(parent_remote("/home/david/docs"), "/home/david");
        assert_eq!(parent_remote("/etc"), "/");
        assert_eq!(parent_remote("/"), "/");
        assert_eq!(parent_remote("/C:/Users/PackardBell"), "/C:/Users");
    }

    #[test]
    fn adb_path_quoting_uses_single_quotes() {
        assert_eq!(
            quote_adb_path("/sdcard/My Files").unwrap(),
            "'/sdcard/My Files'"
        );
        assert!(quote_adb_path("/sdcard/evil'file").is_err());
        assert!(quote_adb_path("/sdcard/a\nb").is_err());
    }

    #[test]
    fn quote_rejects_breaking_characters() {
        assert_eq!(quote("/a b/c").unwrap(), "\"/a b/c\"");
        assert!(quote("evil\"\nrm").is_err());
        assert!(quote("a\nb").is_err());
    }
}
