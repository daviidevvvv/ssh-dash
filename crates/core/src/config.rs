use std::path::PathBuf;

/// Un host definito in ~/.ssh/config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshHost {
    pub alias: String,
    pub host_name: String,
    pub user: Option<String>,
    pub port: u16,
    pub identity_file: Option<PathBuf>,
}

impl SshHost {
    pub fn ssh_target(&self) -> String {
        match &self.user {
            Some(user) => format!("{user}@{}", self.host_name),
            None => self.host_name.clone(),
        }
    }

    pub fn endpoint(&self) -> String {
        format!("{}:{}", self.host_name, self.port)
    }
}

pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

pub fn ssh_config_path() -> Option<PathBuf> {
    home_dir().map(|home| home.join(".ssh").join("config"))
}

pub fn load_ssh_config() -> std::io::Result<Vec<SshHost>> {
    match ssh_config_path() {
        Some(path) if path.is_file() => Ok(parse_ssh_config(&std::fs::read_to_string(path)?)),
        _ => Ok(Vec::new()),
    }
}

#[derive(Default)]
struct Block {
    aliases: Vec<String>,
    host_name: Option<String>,
    user: Option<String>,
    port: Option<u16>,
    identity_file: Option<PathBuf>,
}

/// Parsa un file OpenSSH config. Gestisce Host con più alias, HostName, User,
/// Port e IdentityFile; ignora i blocchi con wildcard e le direttive non note.
pub fn parse_ssh_config(text: &str) -> Vec<SshHost> {
    let mut blocks: Vec<Block> = Vec::new();
    let mut current: Option<Block> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = split_key_value(line) else {
            continue;
        };
        match key.as_str() {
            "host" => {
                if let Some(block) = current.take() {
                    blocks.push(block);
                }
                let aliases = value
                    .split_whitespace()
                    .filter(|alias| !alias.contains('*') && !alias.contains('?'))
                    .map(str::to_string)
                    .collect::<Vec<_>>();
                current = if aliases.is_empty() {
                    None
                } else {
                    Some(Block {
                        aliases,
                        ..Block::default()
                    })
                };
            }
            "hostname" => {
                if let Some(block) = current.as_mut() {
                    block.host_name = Some(clean_value(value));
                }
            }
            "user" => {
                if let Some(block) = current.as_mut() {
                    block.user = Some(clean_value(value));
                }
            }
            "port" => {
                if let Some(block) = current.as_mut() {
                    block.port = clean_value(value).parse().ok();
                }
            }
            "identityfile" => {
                if let Some(block) = current.as_mut() {
                    block.identity_file = Some(expand_tilde(&clean_value(value)));
                }
            }
            _ => {}
        }
    }
    if let Some(block) = current.take() {
        blocks.push(block);
    }

    let mut hosts: Vec<SshHost> = Vec::new();
    for block in blocks {
        for alias in block.aliases {
            // In OpenSSH vince la prima occorrenza di un alias.
            if hosts.iter().any(|host| host.alias == alias) {
                continue;
            }
            hosts.push(SshHost {
                host_name: block.host_name.clone().unwrap_or_else(|| alias.clone()),
                user: block.user.clone(),
                port: block.port.unwrap_or(22),
                identity_file: block.identity_file.clone(),
                alias,
            });
        }
    }
    hosts
}

fn split_key_value(line: &str) -> Option<(String, &str)> {
    let index = line.find(|c: char| c.is_whitespace() || c == '=')?;
    let key = line[..index].trim().to_ascii_lowercase();
    let value = line[index..]
        .trim_start_matches(|c: char| c.is_whitespace() || c == '=')
        .trim();
    if key.is_empty() || value.is_empty() {
        return None;
    }
    Some((key, value))
}

fn clean_value(value: &str) -> String {
    value
        .trim()
        .trim_matches('"')
        .trim_end_matches(',')
        .to_string()
}

fn expand_tilde(value: &str) -> PathBuf {
    if let Some(rest) = value.strip_prefix('~') {
        if let Some(rest) = rest.strip_prefix('/').or_else(|| rest.strip_prefix('\\')) {
            if let Some(home) = home_dir() {
                return home.join(rest);
            }
        }
    }
    PathBuf::from(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hosts_and_options() {
        let text = r#"
Host manager360-server
    HostName 192.168.1.166
    User noleggi360
    IdentityFile ~/.ssh/id_ed25519_manager360
    Port 2222

Host packardbell desktop-r2cqfa2
    HostName 192.168.1.170
    User PackardBell
"#;
        let hosts = parse_ssh_config(text);
        assert_eq!(hosts.len(), 3);
        assert_eq!(hosts[0].alias, "manager360-server");
        assert_eq!(hosts[0].host_name, "192.168.1.166");
        assert_eq!(hosts[0].port, 2222);
        assert_eq!(hosts[0].user.as_deref(), Some("noleggi360"));
        assert!(hosts[0]
            .identity_file
            .as_ref()
            .unwrap()
            .ends_with("id_ed25519_manager360"));
        assert_eq!(hosts[1].alias, "packardbell");
        assert_eq!(hosts[2].alias, "desktop-r2cqfa2");
        assert_eq!(hosts[2].host_name, "192.168.1.170");
        assert_eq!(hosts[2].port, 22);
    }

    #[test]
    fn skips_wildcard_blocks_and_duplicate_aliases() {
        let text = r#"
Host *
    User default

Host server
    HostName 10.0.0.1

Host server
    HostName 10.0.0.2
"#;
        let hosts = parse_ssh_config(text);
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].host_name, "10.0.0.1");
    }

    #[test]
    fn supports_equals_syntax() {
        let hosts = parse_ssh_config(
            "Host pi
  HostName=192.168.1.50
  User=pi
",
        );
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].host_name, "192.168.1.50");
        assert_eq!(hosts[0].user.as_deref(), Some("pi"));
    }
}
