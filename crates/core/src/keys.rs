use std::path::PathBuf;

use tokio::process::Command;

use crate::config::{client_command, home_dir, SshHost};
use crate::remote::{powershell_encoded_command, run_remote_command};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyInfo {
    pub name: String,
    pub private_path: Option<PathBuf>,
    pub public_path: PathBuf,
    pub key_type: String,
    pub comment: String,
    pub fingerprint: String,
}

pub fn ssh_dir() -> Option<PathBuf> {
    home_dir().map(|home| home.join(".ssh"))
}

pub fn validate_key_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("nome chiave vuoto".to_string());
    }
    if name.contains('/') || name.contains('\\') || name.contains("..") {
        return Err("nome chiave non valido".to_string());
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c))
    {
        return Err("nome chiave: solo lettere, numeri, trattino, underscore e punto".to_string());
    }
    Ok(name.to_string())
}

pub fn validate_public_key(text: &str) -> Result<String, String> {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .ok_or_else(|| "chiave pubblica vuota".to_string())?;
    if line.contains('\'') {
        return Err("chiave pubblica con apici singoli: non supportata".to_string());
    }
    let mut parts = line.split_whitespace();
    let key_type = parts.next().unwrap_or_default();
    let blob = parts.next().unwrap_or_default();
    const ALLOWED: [&str; 8] = [
        "ssh-ed25519",
        "ssh-rsa",
        "ecdsa-sha2-nistp256",
        "ecdsa-sha2-nistp384",
        "ecdsa-sha2-nistp521",
        "sk-ssh-ed25519@openssh.com",
        "sk-ecdsa-sha2-nistp256@openssh.com",
        "ssh-dss",
    ];
    if !ALLOWED.contains(&key_type) {
        return Err(format!("tipo chiave non riconosciuto: {key_type}"));
    }
    if blob.len() < 16
        || !blob
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+/=".contains(c))
    {
        return Err("blob della chiave pubblica non valido".to_string());
    }
    Ok(line.to_string())
}

pub fn unix_install_command(key: &str) -> String {
    format!(
        "mkdir -p ~/.ssh && chmod 700 ~/.ssh && touch ~/.ssh/authorized_keys && (grep -qxF '{key}' ~/.ssh/authorized_keys || echo '{key}' >> ~/.ssh/authorized_keys) && chmod 600 ~/.ssh/authorized_keys && echo __INSTALLED__"
    )
}

pub fn windows_install_script(key: &str) -> String {
    let escaped = key.replace('\'', "''");
    format!(
        "$key='{escaped}'; $paths=@(\"$env:USERPROFILE/.ssh/authorized_keys\"); $admin=([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator); if($admin){{$paths+='C:/ProgramData/ssh/administrators_authorized_keys'}}; foreach($p in $paths){{$dir=Split-Path $p; if(!(Test-Path $dir)){{New-Item -ItemType Directory -Force $dir | Out-Null}}; if(!(Test-Path $p)){{New-Item -ItemType File -Force $p | Out-Null}}; if(-not (Select-String -Path $p -SimpleMatch -Quiet $key)){{Add-Content -Path $p -Value $key}}}}; Write-Output \"__INSTALLED__\""
    )
}

pub async fn install_public_key(host: &SshHost, public_key: &str) -> Result<(), String> {
    if host.is_adb() {
        return Err(
            "Gli host Android (ADB) non hanno authorized_keys SSH: installazione chiave non applicabile"
                .to_string(),
        );
    }
    let key = validate_public_key(public_key)?;
    let windows_command = powershell_encoded_command(&windows_install_script(&key));
    let windows_result = run_remote_command(host, &windows_command).await;
    if let Ok(output) = &windows_result {
        if output.success && output.text.contains("__INSTALLED__") {
            return Ok(());
        }
    }
    let unix_result = run_remote_command(host, &unix_install_command(&key)).await;
    if let Ok(output) = &unix_result {
        if output.success && output.text.contains("__INSTALLED__") {
            return Ok(());
        }
    }
    let describe = |result: &Result<crate::remote::RemoteCommandOutput, String>| match result {
        Ok(output) => format!(
            "exit ok={} out={}",
            output.success,
            output.text.trim().chars().take(120).collect::<String>()
        ),
        Err(error) => error.clone(),
    };
    Err(format!(
        "installazione chiave non riuscita. Tentativo Windows: {}. Tentativo Unix: {}",
        describe(&windows_result),
        describe(&unix_result)
    ))
}

async fn fingerprint_of(public_path: &std::path::Path) -> String {
    let mut command = Command::from(client_command("ssh-keygen"));
    command
        .arg("-lf")
        .arg(public_path)
        .kill_on_drop(true)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let output = tokio::time::timeout(std::time::Duration::from_secs(5), command.output()).await;
    match output {
        Ok(Ok(output)) if output.status.success() => {
            let text = String::from_utf8_lossy(&output.stdout);
            text.split_whitespace().nth(1).unwrap_or("-").to_string()
        }
        _ => "-".to_string(),
    }
}

pub async fn load_local_keys() -> Result<Vec<KeyInfo>, String> {
    let dir = ssh_dir().ok_or_else(|| "USERPROFILE non disponibile".to_string())?;
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut public_paths: Vec<PathBuf> = Vec::new();
    let entries = std::fs::read_dir(&dir)
        .map_err(|error| format!("lettura {} fallita: {error}", dir.display()))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("pub") {
            public_paths.push(path);
        }
    }
    public_paths.sort();
    let mut keys = Vec::new();
    for public_path in public_paths {
        let text = std::fs::read_to_string(&public_path).unwrap_or_default();
        let mut tokens = text.split_whitespace();
        let key_type = tokens.next().unwrap_or("-").to_string();
        let _blob = tokens.next().unwrap_or_default();
        let comment = tokens.collect::<Vec<_>>().join(" ");
        let stem = public_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .trim_end_matches(".pub")
            .to_string();
        let private_candidate = dir.join(&stem);
        let private_path = private_candidate.is_file().then_some(private_candidate);
        let fingerprint = fingerprint_of(&public_path).await;
        keys.push(KeyInfo {
            name: stem,
            private_path,
            public_path,
            key_type,
            comment,
            fingerprint,
        });
    }
    Ok(keys)
}

pub async fn generate_key(name: &str) -> Result<KeyInfo, String> {
    let name = validate_key_name(name)?;
    let dir = ssh_dir().ok_or_else(|| "USERPROFILE non disponibile".to_string())?;
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("creazione {} fallita: {error}", dir.display()))?;
    let target = dir.join(&name);
    let public_target = dir.join(format!("{name}.pub"));
    if target.exists() || public_target.exists() {
        return Err(format!("chiave {name} esiste gia in {}", dir.display()));
    }
    let comment = format!("ssh-dash-{name}");
    let mut command = Command::from(client_command("ssh-keygen"));
    command
        .arg("-t")
        .arg("ed25519")
        .arg("-f")
        .arg(&target)
        .arg("-N")
        .arg("")
        .arg("-C")
        .arg(&comment)
        .kill_on_drop(true)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let output = tokio::time::timeout(std::time::Duration::from_secs(15), command.output())
        .await
        .map_err(|_| "ssh-keygen: tempo scaduto".to_string())?
        .map_err(|error| format!("impossibile avviare ssh-keygen: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let message = stderr
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("ssh-keygen fallito");
        return Err(message.trim().to_string());
    }
    let keys = load_local_keys().await?;
    keys.into_iter()
        .find(|key| key.name == name)
        .ok_or_else(|| "chiave generata ma non trovata in elenco".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_public_keys() {
        let good = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMtestblobblobblob user@pc";
        assert!(validate_public_key(good).is_ok());
        assert!(validate_public_key("").is_err());
        assert!(validate_public_key("ciao mondo questo e finto").is_err());
        assert!(validate_public_key("ssh-ed25519 short").is_err());
    }

    #[test]
    fn rejects_quotes_and_bad_names() {
        assert!(validate_public_key("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMtestblob' x").is_err());
        assert!(validate_key_name("ok_name-1").is_ok());
        assert!(validate_key_name("../evil").is_err());
        assert!(validate_key_name("con spazi").is_err());
        assert!(validate_key_name("").is_err());
    }

    #[test]
    fn builds_install_commands() {
        let key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMtestblobblobblob c";
        let unix = unix_install_command(key);
        assert!(unix.contains("__INSTALLED__"));
        assert!(unix.contains("chmod 600"));
        let windows = windows_install_script(key);
        assert!(windows.contains("USERPROFILE"));
        assert!(windows.contains("administrators_authorized_keys"));
        assert!(windows.contains("__INSTALLED__"));
    }
}
