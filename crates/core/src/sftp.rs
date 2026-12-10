use std::path::Path;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::config::{ssh_client, SshHost};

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
    let output = run_sftp(host, &format!("ls -l {}\n", quote(&resolved)?)).await?;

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
    if tokens.len() < 9 {
        return None;
    }
    let permissions = tokens[0];
    if permissions.len() < 5 || !permissions.starts_with(['d', '-', 'l', 'b', 'c', 'p', 's']) {
        return None;
    }
    let size: u64 = tokens[4].parse().ok()?;
    let modified = tokens[5..8].join(" ");
    let name = tokens[8..].join(" ");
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
    run_sftp_with_timeout(
        host,
        &format!("get {} {}\n", quote(remote_path)?, local_arg(&staged)?),
        TRANSFER_TIMEOUT,
    )
    .await?;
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
    run_sftp_with_timeout(
        host,
        &format!("put {} {}\n", local_arg(local_path)?, quote(remote_path)?),
        TRANSFER_TIMEOUT,
    )
    .await?;
    Ok(())
}

pub async fn delete_remote(host: &SshHost, remote_path: &str, is_dir: bool) -> Result<(), String> {
    let command = if is_dir { "rmdir" } else { "rm" };
    run_sftp(host, &format!("{command} {}\n", quote(remote_path)?)).await?;
    Ok(())
}

pub async fn make_remote_dir(host: &SshHost, remote_path: &str) -> Result<(), String> {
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
    fn quote_rejects_breaking_characters() {
        assert_eq!(quote("/a b/c").unwrap(), "\"/a b/c\"");
        assert!(quote("evil\"\nrm").is_err());
        assert!(quote("a\nb").is_err());
    }
}
