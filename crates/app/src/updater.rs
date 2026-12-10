use std::io::{self, Read, Write};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use ureq::http::{Response, Uri};

const REPO: &str = "daviidevvvv/ssh-dash";
const ASSET: &str = "ssh-dash.exe";
const MAX_EXE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_METADATA_BYTES: u64 = 256 * 1024;
pub(crate) const CURRENT: &str = env!("CARGO_PKG_VERSION");
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Clone, Debug)]
pub(crate) struct Update {
    pub(crate) version: Version,
    url: String,
    digest: String,
    size: u64,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    digest: Option<String>,
    size: u64,
}

pub(crate) enum Status {
    Idle,
    Checking,
    Current,
    Available(Update),
    Installing,
    Failed(String),
}

fn select_release(release: Release, current: &Version) -> Result<Option<Update>> {
    let tag = release.tag_name;
    let Some(tag_version) = tag.strip_prefix('v') else {
        return Ok(None);
    };
    let version = Version::parse(tag_version)?;
    if release.draft || release.prerelease || !version.pre.is_empty() || version <= *current {
        return Ok(None);
    }
    let asset = release
        .assets
        .into_iter()
        .find(|asset| asset.name == ASSET)
        .ok_or("La release non contiene l’eseguibile Windows x64")?;
    let url = format!("https://github.com/{REPO}/releases/download/{tag}/{ASSET}");
    if asset.browser_download_url != url || !(1..=MAX_EXE_BYTES).contains(&asset.size) {
        return Err("Indirizzo o dimensione dell’aggiornamento non validi".into());
    }
    let digest = asset
        .digest
        .as_deref()
        .and_then(|value| value.strip_prefix("sha256:"))
        .filter(|value| value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or("GitHub non ha fornito un checksum SHA-256 valido")?
        .to_ascii_lowercase();
    Ok(Some(Update {
        version,
        url,
        digest,
        size: asset.size,
    }))
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .https_only(true)
        .max_redirects(0)
        .timeout_connect(Some(Duration::from_secs(8)))
        .timeout_global(Some(timeout))
        .user_agent(concat!("SSH-Dash/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

pub(crate) fn check() -> Result<Option<Update>> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let response = agent(Duration::from_secs(15))
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .call();
    let mut response = match response {
        Err(ureq::Error::StatusCode(404)) => return Ok(None),
        other => other?,
    };
    if !response.status().is_success() {
        return Err("GitHub ha restituito una risposta inattesa".into());
    }
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(MAX_METADATA_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_METADATA_BYTES {
        return Err("Dati release troppo grandi".into());
    }
    select_release(serde_json::from_slice(&bytes)?, &Version::parse(CURRENT)?)
}

fn asset_response(client: &ureq::Agent, url: &str) -> Result<Response<ureq::Body>> {
    let response = client.get(url).call()?;
    if !response.status().is_redirection() {
        return Ok(response);
    }
    let location = response
        .headers()
        .get("Location")
        .ok_or("Reindirizzamento senza destinazione")?
        .to_str()?;
    let uri: Uri = location.parse()?;
    if uri.scheme_str() != Some("https")
        || !matches!(
            uri.authority().map(|value| value.as_str()),
            Some(
                "release-assets.githubusercontent.com"
                    | "objects.githubusercontent.com"
                    | "github-releases.githubusercontent.com"
            )
        )
    {
        return Err("Reindirizzamento download esterno a GitHub".into());
    }
    Ok(client.get(uri).call()?)
}

fn verify_copy(input: impl Read, mut output: impl Write, update: &Update) -> Result<()> {
    let mut input = input.take(update.size + 1);
    let mut hash = Sha256::new();
    let mut total = 0;
    let mut chunk = [0; 32 * 1024];
    loop {
        let n = input.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        hash.update(&chunk[..n]);
        output.write_all(&chunk[..n])?;
        total += n as u64;
    }
    if total != update.size || format!("{:x}", hash.finalize()) != update.digest {
        return Err("Il download non corrisponde al checksum SHA-256 della release".into());
    }
    Ok(())
}

fn file_hash(path: &Path) -> io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

fn error_path() -> Option<std::path::PathBuf> {
    ssh_dash_core::state_path().map(|path| path.with_file_name("update-error.txt"))
}

pub(crate) fn initial_status() -> Status {
    if let Some(path) = error_path() {
        if let Ok(file) = std::fs::File::open(&path) {
            let mut message = String::new();
            if file.take(2048).read_to_string(&mut message).is_ok() {
                let _ = std::fs::remove_file(path);
                return Status::Failed(message);
            }
        }
    }
    Status::Idle
}

pub(crate) fn install_on_exit(update: &Update) -> Result<()> {
    let target = std::env::current_exe()?;
    let parent = target
        .parent()
        .ok_or("Cartella di installazione non disponibile")?;
    let error = error_path().ok_or("Cartella impostazioni non disponibile")?;
    std::fs::create_dir_all(
        error
            .parent()
            .ok_or("Cartella impostazioni non disponibile")?,
    )?;
    let stage = tempfile::Builder::new()
        .prefix(".ssh-dash-update-")
        .tempdir_in(parent)?;
    let payload = stage.path().join("download");
    let mut file = std::fs::File::create_new(&payload)?;
    let client = agent(Duration::from_secs(180));
    let mut response = asset_response(&client, &update.url)?;
    if !response.status().is_success() {
        return Err("GitHub non ha consegnato il file della release".into());
    }
    verify_copy(response.body_mut().as_reader(), &mut file, update)?;
    file.sync_all()?;
    drop(file);
    let previous_hash = file_hash(&target)?;
    let command = include_str!("apply-update.ps1")
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    // Use the OS copy of PowerShell and pass paths as data, outside the script text.
    let system = std::env::var_os("SystemRoot").ok_or("Cartella Windows non disponibile")?;
    let powershell = Path::new(&system).join("System32/WindowsPowerShell/v1.0");
    Command::new(powershell.join("powershell.exe"))
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-EncodedCommand",
            &STANDARD.encode(command),
        ])
        // PowerShell 7 can export a module path that hides Windows PowerShell's cmdlets.
        // The helper uses only Windows' bundled modules, so keep its search path explicit.
        .env("PSModulePath", powershell.join("Modules"))
        .env("SSH_DASH_UPDATE_TARGET", target)
        .env("SSH_DASH_UPDATE_STAGE", stage.path())
        .env("SSH_DASH_UPDATE_DIGEST", &update.digest)
        .env("SSH_DASH_UPDATE_OLD_DIGEST", previous_hash)
        .env("SSH_DASH_UPDATE_PID", std::process::id().to_string())
        .env("SSH_DASH_UPDATE_ERROR", error)
        .creation_flags(0x0800_0000)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let _ = stage.keep();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, bytes: &[u8]) -> Release {
        Release {
            tag_name: tag.into(),
            draft: false,
            prerelease: false,
            assets: vec![Asset {
                name: ASSET.into(),
                browser_download_url: format!(
                    "https://github.com/{REPO}/releases/download/{tag}/{ASSET}"
                ),
                digest: Some(format!("sha256:{:x}", Sha256::digest(bytes))),
                size: bytes.len() as u64,
            }],
        }
    }

    #[test]
    fn accepts_only_newer_stable_builds_from_the_configured_repo() {
        let current = Version::new(0, 9, 0);
        assert!(select_release(release("v0.10.0", b"exe"), &current)
            .unwrap()
            .is_some());
        for tag in ["v0.8.9", "v0.9.0", "v0.10.0-rc.1"] {
            assert!(select_release(release(tag, b"exe"), &current)
                .unwrap()
                .is_none());
        }
        let mut bad = release("v0.10.0", b"exe");
        bad.assets[0].browser_download_url =
            "https://github.com/elsewhere/elsewhere/file.exe".into();
        assert!(select_release(bad, &current).is_err());
        let mut unsigned = release("v0.10.0", b"exe");
        unsigned.assets[0].digest = None;
        assert!(select_release(unsigned, &current).is_err());
    }

    #[test]
    fn verifies_digest_and_exact_download_length() {
        let update = select_release(release("v0.10.0", b"exe"), &Version::new(0, 9, 0))
            .unwrap()
            .unwrap();
        assert!(verify_copy(&b"exe"[..], io::sink(), &update).is_ok());
        for bad in [b"ex".as_slice(), b"EXE", b"exee"] {
            assert!(verify_copy(bad, io::sink(), &update).is_err());
        }
    }
}
