use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// Un profilo SSH effettivo e gli alias equivalenti nell'ordine del config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshHost {
    pub alias: String,
    pub host_name: String,
    pub user: Option<String>,
    pub port: u16,
    pub identity_file: Option<PathBuf>,
    alternate_aliases: Vec<String>,
    options: Option<String>,
    proxied: bool,
    pub(crate) identities_only: bool,
    pub config_error: Option<String>,
}

impl SshHost {
    pub fn ssh_target(&self) -> String {
        match &self.user {
            Some(user) => format!("{user}@{}", self.host_name),
            None => self.host_name.clone(),
        }
    }

    pub fn endpoint(&self) -> String {
        endpoint_label(&self.host_name, self.port)
    }

    pub fn alternate_aliases(&self) -> &[String] {
        &self.alternate_aliases
    }

    pub fn has_alias(&self, alias: &str) -> bool {
        self.alias.eq_ignore_ascii_case(alias)
            || self
                .alternate_aliases
                .iter()
                .any(|name| name.eq_ignore_ascii_case(alias))
    }

    pub fn is_direct(&self) -> bool {
        self.config_error.is_none() && !self.proxied
    }

    pub fn same_profile(&self, other: &Self) -> bool {
        match (&self.options, &other.options) {
            (Some(left), Some(right)) if left == right => {
                self.alias == other.alias || !(left.contains("%n") || left.contains("%k"))
            }
            _ => false,
        }
    }

    fn unresolved(alias: String, error: String) -> Self {
        Self {
            host_name: alias.clone(),
            alias,
            user: None,
            port: 22,
            identity_file: None,
            alternate_aliases: Vec::new(),
            options: None,
            proxied: false,
            identities_only: false,
            config_error: Some(error),
        }
    }
}

pub(crate) fn endpoint_label(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

pub(crate) fn client_command(program: &str) -> Command {
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command.env("LC_ALL", "C").stdin(Stdio::null());
    command
}

/// Opzioni operative dell'app. L'alias lascia a OpenSSH la risoluzione di
/// utente, porta, identità, proxy e criteri di verifica delle chiavi host.
pub fn ssh_client(program: &str, clear_forwardings: bool) -> Command {
    let mut command = client_command(program);
    command.args([
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=5",
        "-o",
        "RemoteCommand=none",
        "-o",
        "PermitLocalCommand=no",
        "-o",
        "ForkAfterAuthentication=no",
    ]);
    if clear_forwardings {
        command.args(["-o", "ClearAllForwardings=yes"]);
    }
    command
}

pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

pub fn ssh_config_path() -> Option<PathBuf> {
    home_dir().map(|home| home.join(".ssh").join("config"))
}

pub async fn load_ssh_config() -> io::Result<Vec<SshHost>> {
    let Some(path) = ssh_config_path() else {
        return Ok(Vec::new());
    };
    load_profiles(&path, false).await
}

pub(crate) async fn load_profiles(path: &Path, explicit_path: bool) -> io::Result<Vec<SshHost>> {
    let text = match tokio::fs::read_to_string(path).await {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let aliases = parse_ssh_aliases(&text);
    let mut groups = Vec::new();
    for batch in aliases.chunks(8) {
        let mut tasks = tokio::task::JoinSet::new();
        for alias in batch {
            let alias = alias.clone();
            let config = explicit_path.then(|| path.to_path_buf());
            tasks.spawn(async move {
                match resolve_profile(&alias, config.as_deref()).await {
                    Ok(host) => host,
                    Err(error) => SshHost::unresolved(alias, error),
                }
            });
        }
        // L'ordine di dichiarazione determina l'alias principale.
        while let Some(host) = tasks.join_next().await {
            groups.push(host.map_err(io::Error::other)?);
        }
    }
    let order: std::collections::HashMap<_, _> = aliases
        .iter()
        .enumerate()
        .map(|(index, alias)| (alias, index))
        .collect();
    groups.sort_by_key(|host| order[&host.alias]);
    Ok(group_profiles(groups))
}

/// Elenca gli alias letterali nel file principale. OpenSSH valuta tutte le
/// direttive che si applicano a quegli alias, incluse quelle nei file inclusi.
pub fn parse_ssh_aliases(text: &str) -> Vec<String> {
    let mut aliases = Vec::new();
    let mut seen = HashSet::new();
    for line in text
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim_start)
    {
        let Some((key, values)) = line.split_once(|c: char| c.is_whitespace() || c == '=') else {
            continue;
        };
        if !key.eq_ignore_ascii_case("host") {
            continue;
        }
        let values = values.trim_start_matches(|c: char| c.is_whitespace() || c == '=');
        for value in values.split('#').next().unwrap_or("").split_whitespace() {
            let alias = value.trim_matches('"');
            if !alias.is_empty()
                && !alias.starts_with(['!', '-'])
                && !alias.contains(['*', '?', '@', '/', '\\', '"', '\''])
                && seen.insert(alias.to_ascii_lowercase())
            {
                aliases.push(alias.to_string());
            }
        }
    }
    aliases
}

pub(crate) async fn resolve_profile(alias: &str, config: Option<&Path>) -> Result<SshHost, String> {
    let mut command = tokio::process::Command::from(client_command("ssh"));
    command.arg("-G").kill_on_drop(true);
    if let Some(path) = config {
        command.arg("-F").arg(path);
    }
    let output = tokio::time::timeout(Duration::from_secs(5), command.args(["--", alias]).output())
        .await
        .map_err(|_| "ssh -G: tempo scaduto".to_string())?
        .map_err(|error| format!("impossibile avviare ssh: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(stderr
            .lines()
            .find(|line| !line.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("ssh -G: {}", output.status)));
    }
    parse_profile(alias, &String::from_utf8_lossy(&output.stdout))
}

fn parse_profile(alias: &str, output: &str) -> Result<SshHost, String> {
    let mut host_name = None;
    let mut user = None;
    let mut port = None;
    let mut proxied = false;
    let mut identities_only = false;
    let mut identity_file = None;
    let mut options = String::new();
    for line in output.lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        match key {
            "host" => continue, // l'alias richiesto, non un'opzione di connessione
            "hostname" => host_name = Some(value.to_string()),
            "user" => user = Some(value.to_string()),
            "identitiesonly" => identities_only = value == "yes",
            "identityfile" if identity_file.is_none() => identity_file = Some(PathBuf::from(value)),
            "port" => port = value.parse::<u16>().ok().filter(|&port| port != 0),
            "proxycommand" | "proxyjump" if !value.eq_ignore_ascii_case("none") => proxied = true,
            _ => {}
        }
        options.push_str(line);
        options.push('\n');
    }
    let (Some(host_name), Some(user), Some(port)) = (host_name, user, port) else {
        return Err("ssh -G: profilo incompleto".to_string());
    };
    Ok(SshHost {
        alias: alias.to_string(),
        host_name,
        user: Some(user),
        port,
        identity_file,
        alternate_aliases: Vec::new(),
        options: Some(options),
        proxied,
        identities_only,
        config_error: None,
    })
}

fn group_profiles(profiles: Vec<SshHost>) -> Vec<SshHost> {
    let mut groups: Vec<SshHost> = Vec::new();
    for profile in profiles {
        if let Some(group) = groups.iter_mut().find(|group| group.same_profile(&profile)) {
            group.alternate_aliases.push(profile.alias);
        } else {
            groups.push(profile);
        }
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(alias: &str, host: &str, extra: &str) -> SshHost {
        parse_profile(alias, &format!(
            "host {alias}\nhostname {host}\nuser admin\nport 22\nidentityfile ~/.ssh/id_ed25519\n{extra}"
        )).unwrap()
    }

    #[test]
    fn lists_literal_aliases_in_file_order() {
        let aliases = parse_ssh_aliases(
            "\u{feff}Host * !excluded\nHost=Server \"reception\" *.example.test # commento\nMatch all\nHost server backup ?x\n",
        );
        assert_eq!(aliases, ["Server", "reception", "backup"]);
    }

    #[test]
    fn six_aliases_become_two_profiles() {
        let groups = group_profiles(vec![
            profile("office", "192.0.2.10", ""),
            profile("reception", "192.0.2.10", ""),
            profile("family", "192.0.2.20", ""),
            profile("family-desktop", "192.0.2.20", ""),
            profile("office-desktop", "192.0.2.10", ""),
            profile("office-lan", "192.0.2.10", ""),
        ]);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].alias, "office");
        assert_eq!(
            groups[0].alternate_aliases(),
            ["reception", "office-desktop", "office-lan"]
        );
        assert_eq!(groups[1].alias, "family");
        assert!(groups[1].has_alias("FAMILY-DESKTOP"));
    }

    #[test]
    fn differences_and_unresolved_aliases_keep_separate_rows() {
        let host = "192.0.2.10";
        let groups = group_profiles(vec![
            profile("base", host, ""),
            profile("user", host, "user operator\n"),
            profile("port", host, "port 2222\n"),
            profile("key", host, "identityfile ~/.ssh/alternate\n"),
            profile("proxy", host, "proxyjump gateway\n"),
            profile("dynamic-a", host, "hostkeyalias %n\n"),
            profile("dynamic-b", host, "hostkeyalias %n\n"),
            SshHost::unresolved("error-a".to_string(), "error".to_string()),
            SshHost::unresolved("error-b".to_string(), "error".to_string()),
        ]);
        assert_eq!(groups.len(), 9);
        assert!(groups[0].is_direct());
        assert!(!groups[4].is_direct());
        assert!(groups[8].config_error.is_some());
        assert_eq!(endpoint_label("2001:db8::1", 2222), "[2001:db8::1]:2222");
    }
}
