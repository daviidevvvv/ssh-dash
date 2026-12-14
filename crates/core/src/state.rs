use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{home_dir, SshHost};
use crate::device::DeviceKind;
use crate::wol::{format_mac, parse_mac};

/// Definizione salvata di un tunnel SSH (il processo non viene persistito:
/// al riavvio il tunnel risulta salvato ma non avviato).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelDef {
    pub host_alias: String,
    pub side: String,
    pub local_port: u16,
    pub remote_host: String,
    pub remote_port: u16,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeDestination {
    #[default]
    Overview,
    Files,
    Terminal,
    Metrics,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Favorite {
    Folder { path: String },
    Command { name: String, command: String },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostPreferences {
    #[serde(default)]
    pub wake_destination: WakeDestination,
    #[serde(default)]
    pub favorites: Vec<Favorite>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NetworkGroups {
    #[serde(default)]
    pub profiles: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    assignments: BTreeMap<String, String>,
}

impl NetworkGroups {
    pub fn current(&self, network_id: &str) -> Option<&str> {
        self.profiles.iter().find_map(|(name, ids)| {
            ids.iter()
                .any(|id| id == network_id)
                .then_some(name.as_str())
        })
    }

    pub fn current_on(&self, profile: &str, gateway: Option<&str>) -> Option<&str> {
        self.current(profile)
            .or_else(|| gateway.and_then(|id| self.current(id)))
    }

    pub fn link_identity(&mut self, group: &str, id: &str) -> bool {
        if self.current(id) == Some(group) {
            return false;
        }
        for ids in self.profiles.values_mut() {
            ids.retain(|saved| saved != id);
        }
        self.profiles
            .entry(group.to_owned())
            .or_default()
            .push(id.to_owned());
        true
    }

    pub fn group(&self, alias: &str, alternates: &[String]) -> Option<&str> {
        self.assignments
            .get(alias)
            .or_else(|| {
                alternates
                    .iter()
                    .find_map(|alias| self.assignments.get(alias))
            })
            .map(String::as_str)
            .filter(|name| self.profiles.contains_key(*name))
    }

    pub fn assign(&mut self, alias: &str, alternates: &[String], group: Option<&str>) {
        for alias in alternates {
            self.assignments.remove(alias);
        }
        if let Some(group) = group {
            self.assignments.insert(alias.to_owned(), group.to_owned());
        } else {
            self.assignments.remove(alias);
        }
    }

    pub fn reachable(&self, alias: &str, alternates: &[String], active: Option<&str>) -> bool {
        self.group(alias, alternates)
            .is_none_or(|group| Some(group) == active)
    }
}

#[cfg(test)]
#[test]
fn groups_survive_reload_and_only_allow_the_bound_network() {
    let mut state: PersistedState = serde_json::from_str("{}").unwrap();
    assert!(state.networks.reachable("legacy", &[], None));
    state
        .networks
        .profiles
        .insert("Casa".into(), vec!["home-profile".into()]);
    state
        .networks
        .profiles
        .insert("Azienda".into(), vec!["office-profile".into()]);
    state.networks.assign("old-alias", &[], Some("Azienda"));
    let mut reloaded: PersistedState =
        serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
    let alternate = ["old-alias".into()];
    let groups = &mut reloaded.networks;
    assert_eq!(groups.current("home-profile"), Some("Casa"));
    assert_eq!(groups.group("canonical", &alternate), Some("Azienda"));
    assert!(!groups.reachable("canonical", &alternate, groups.current("home-profile")));
    assert!(!groups.reachable("canonical", &alternate, None));
    assert!(groups.reachable("canonical", &alternate, groups.current("office-profile")));
    groups.assign("canonical", &alternate, Some("Casa"));
    assert!(groups.reachable("canonical", &alternate, Some("Casa")));
    groups.assign("canonical", &alternate, None);
    assert!(groups.reachable("canonical", &alternate, None));
}

#[cfg(test)]
#[test]
fn gateway_recovers_recreated_profile_without_merging_adjacent_networks() {
    let mut groups = NetworkGroups::default();
    assert!(groups.link_identity("Azienda", "old-profile"));
    assert!(groups.link_identity("Azienda", "gateway:192.0.2.1:02:00:00:00:00:01"));
    assert!(groups.link_identity("Casa", "home-profile"));
    assert_eq!(
        groups.current_on("new-profile", Some("gateway:192.0.2.1:02:00:00:00:00:01")),
        Some("Azienda")
    );
    assert_eq!(
        groups.current_on("home-profile", Some("gateway:192.0.2.1:02:00:00:00:00:01")),
        Some("Casa")
    );
    assert_eq!(
        groups.current_on("other-profile", Some("gateway:192.0.2.1:02:00:00:00:00:02")),
        None
    );
    assert!(!groups.link_identity("Azienda", "old-profile"));
    assert!(groups.link_identity("Casa", "old-profile"));
    assert_eq!(groups.current("old-profile"), Some("Casa"));
}

fn default_adb_port() -> u16 {
    5555
}

/// Un device Android salvato in SSH Dash: SSH Dash lo raggiunge via ADB TCP,
/// non via OpenSSH. L'alias sintetico e' la chiave per rename/gruppi/MAC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdbHostDef {
    pub alias: String,
    pub host: String,
    #[serde(default = "default_adb_port")]
    pub port: u16,
}

impl AdbHostDef {
    pub fn profile(&self) -> SshHost {
        SshHost::adb(self.alias.clone(), self.host.clone(), self.port)
    }
}

/// Stato locale persistente dell'app: alias personalizzati, MAC noti,
/// dimensione finestra. Salvato in ~/.ssh-dash/state.json, mai nel config SSH.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PersistedState {
    #[serde(default)]
    pub aliases: BTreeMap<String, String>,
    #[serde(default)]
    pub macs: BTreeMap<String, String>,
    #[serde(default)]
    pub device_kinds: BTreeMap<String, DeviceKind>,
    #[serde(default)]
    pub tunnels: Vec<TunnelDef>,
    #[serde(default)]
    pub host_preferences: BTreeMap<String, HostPreferences>,
    #[serde(default)]
    pub networks: NetworkGroups,
    #[serde(default)]
    pub adb_hosts: Vec<AdbHostDef>,
    #[serde(default)]
    pub refresh_secs: Option<u64>,
    #[serde(default)]
    pub notifications_enabled: Option<bool>,
    #[serde(default)]
    pub threshold_disk_pct: Option<f64>,
    #[serde(default)]
    pub threshold_memory_pct: Option<f64>,
    #[serde(default)]
    pub window_size: Option<(u32, u32)>,
}

impl PersistedState {
    pub fn host_preferences(&self, alias: &str, alternates: &[String]) -> Option<&HostPreferences> {
        self.host_preferences.get(alias).or_else(|| {
            alternates
                .iter()
                .find_map(|name| self.host_preferences.get(name))
        })
    }

    pub fn edit_host_preferences(
        &mut self,
        alias: &str,
        alternates: &[String],
    ) -> &mut HostPreferences {
        let fallback = alternates
            .iter()
            .find_map(|name| self.host_preferences.get(name))
            .cloned();
        self.host_preferences
            .entry(alias.to_string())
            .or_insert_with(|| fallback.unwrap_or_default())
    }

    pub fn custom_alias(&self, original: &str) -> Option<&str> {
        self.aliases
            .get(original)
            .map(String::as_str)
            .filter(|a| !a.is_empty())
    }

    pub fn display_alias(&self, original: &str) -> String {
        self.custom_alias(original).unwrap_or(original).to_string()
    }

    pub fn profile_alias(&self, original: &str, alternates: &[String]) -> Option<&str> {
        match self.aliases.get(original) {
            Some(name) => Some(name.as_str()).filter(|name| !name.is_empty()),
            None => alternates.iter().find_map(|alias| self.custom_alias(alias)),
        }
    }

    pub fn set_profile_alias(&mut self, original: &str, alternates: &[String], name: &str) {
        if name.trim().is_empty()
            && alternates
                .iter()
                .any(|alias| self.custom_alias(alias).is_some())
        {
            // Una stringa vuota ricorda che il nome di gruppo è stato azzerato.
            self.aliases.insert(original.to_string(), String::new());
        } else {
            self.set_alias(original, Some(name));
        }
    }

    pub fn profile_mac(&self, original: &str, alternates: &[String]) -> Option<[u8; 6]> {
        self.mac_for(original)
            .or_else(|| alternates.iter().find_map(|alias| self.mac_for(alias)))
    }

    pub fn profile_device_kind(&self, original: &str, alternates: &[String]) -> Option<DeviceKind> {
        self.device_kinds.get(original).copied().or_else(|| {
            alternates
                .iter()
                .find_map(|alias| self.device_kinds.get(alias).copied())
        })
    }

    pub fn set_device_kind(
        &mut self,
        original: &str,
        alternates: &[String],
        kind: Option<DeviceKind>,
    ) -> bool {
        let before = self.device_kinds.get(original).copied();
        let mut changed = false;
        for alias in alternates {
            if self.device_kinds.remove(alias).is_some() {
                changed = true;
            }
        }
        match kind {
            Some(kind) => {
                if before != Some(kind) {
                    self.device_kinds.insert(original.to_string(), kind);
                    changed = true;
                }
            }
            None => {
                if self.device_kinds.remove(original).is_some() {
                    changed = true;
                }
            }
        }
        changed
    }

    /// Imposta o rimuove (None/vuoto) l'alias personalizzato di un host.
    pub fn set_alias(&mut self, original: &str, custom: Option<&str>) {
        match custom.map(str::trim).filter(|a| !a.is_empty()) {
            Some(value) => {
                self.aliases.insert(original.to_string(), value.to_string());
            }
            None => {
                self.aliases.remove(original);
            }
        }
    }

    /// Profili ADB salvati, senza duplicare alias gia' presenti nel config SSH.
    pub fn adb_host_profiles(&self, existing: &[SshHost]) -> Vec<SshHost> {
        self.adb_hosts
            .iter()
            .filter(|def| {
                !def.alias.trim().is_empty()
                    && !def.host.trim().is_empty()
                    && !existing.iter().any(|host| host.has_alias(&def.alias))
            })
            .map(AdbHostDef::profile)
            .collect()
    }

    /// Inserisce o aggiorna un device ADB. Restituisce true se lo stato cambia.
    pub fn upsert_adb_host(&mut self, alias: &str, host: &str, port: u16) -> bool {
        let def = AdbHostDef {
            alias: alias.trim().to_string(),
            host: host.trim().to_string(),
            port: if port == 0 { 5555 } else { port },
        };
        if def.alias.is_empty() || def.host.is_empty() {
            return false;
        }
        match self
            .adb_hosts
            .iter_mut()
            .find(|saved| saved.alias == def.alias)
        {
            Some(saved) if *saved == def => false,
            Some(saved) => {
                *saved = def;
                true
            }
            None => {
                self.adb_hosts.push(def);
                true
            }
        }
    }

    pub fn refresh_interval(&self) -> std::time::Duration {
        match self.refresh_secs {
            Some(secs) if secs >= 5 => std::time::Duration::from_secs(secs),
            _ => std::time::Duration::from_secs(20),
        }
    }

    pub fn notifications_on(&self) -> bool {
        self.notifications_enabled.unwrap_or(true)
    }

    pub fn disk_threshold(&self) -> f64 {
        self.threshold_disk_pct.unwrap_or(90.0)
    }

    pub fn memory_threshold(&self) -> f64 {
        self.threshold_memory_pct.unwrap_or(95.0)
    }

    pub fn mac_for(&self, key: &str) -> Option<[u8; 6]> {
        self.macs.get(key).and_then(|text| parse_mac(text))
    }

    /// Restituisce true se il MAC salvato e' cambiato.
    pub fn set_mac(&mut self, key: &str, mac: [u8; 6]) -> bool {
        let text = format_mac(mac);
        match self.macs.get(key) {
            Some(existing) if *existing == text => false,
            _ => {
                self.macs.insert(key.to_string(), text);
                true
            }
        }
    }
}

pub fn state_path() -> Option<PathBuf> {
    home_dir().map(|home| home.join(".ssh-dash").join("state.json"))
}

/// Gestisce una copia di recupero e rileva modifiche di altre istanze prima di scrivere.
pub struct StateStore {
    path: Option<PathBuf>,
    snapshot: Option<Vec<u8>>,
    notice: Option<String>,
}

impl StateStore {
    pub fn open() -> (Self, PersistedState) {
        Self::open_path(state_path())
    }

    fn open_path(path: Option<PathBuf>) -> (Self, PersistedState) {
        let mut store = Self {
            path,
            snapshot: None,
            notice: None,
        };
        let Some(path) = store.path.as_ref() else {
            store.notice =
                Some("Cartella utente non disponibile per salvare le impostazioni".into());
            return (store, PersistedState::default());
        };
        match read_if_present(path) {
            Ok(raw) => store.snapshot = raw,
            Err(error) => {
                store.notice = Some(format!("Impostazioni non leggibili: {error}"));
                return (store, PersistedState::default());
            }
        }
        if let Some(state) = store.snapshot.as_deref().and_then(decode) {
            return (store, state);
        }
        let backup_path = path.with_extension("json.bak");
        if let Ok(Some(raw)) = read_if_present(&backup_path) {
            if let Some(state) = decode(&raw) {
                store.notice = Some("Impostazioni recuperate dalla copia di backup".into());
                return (store, state);
            }
        }
        if store.snapshot.is_some() {
            store.notice =
                Some("Impostazioni illeggibili. La copia originale verrà conservata".into());
        }
        (store, PersistedState::default())
    }

    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    pub fn save(&mut self, state: &PersistedState) -> io::Result<()> {
        let path = self
            .path
            .as_deref()
            .ok_or_else(|| io::Error::other("cartella utente non disponibile"))?;
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("cartella impostazioni non disponibile"))?;
        let data = serde_json::to_vec_pretty(state)?;
        fs::create_dir_all(parent)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path.with_extension("json.lock"))?;
        lock.try_lock()
            .map_err(|error| io::Error::other(format!("impostazioni in uso: {error}")))?;
        let current = read_if_present(path)?;
        if current.as_deref() == Some(data.as_slice()) {
            self.snapshot = current;
            return Ok(());
        }
        if current != self.snapshot {
            return Err(io::Error::other(
                "impostazioni modificate da un’altra istanza. Riavvia SSH Dash",
            ));
        }

        let backup = path.with_extension("json.bak");
        match current.as_deref() {
            Some(bytes) if decode(bytes).is_some() => write_atomically(&backup, bytes)?,
            Some(bytes) => write_atomically(&path.with_extension("json.corrupt"), bytes)?,
            None if !backup.exists() => write_atomically(&backup, &data)?,
            None => {}
        }
        write_atomically(path, &data)?;
        self.snapshot = Some(data);
        Ok(())
    }
}

fn decode(data: &[u8]) -> Option<PersistedState> {
    serde_json::from_slice(data).ok()
}

fn read_if_present(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(data) => Ok(Some(data)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn write_atomically(path: &Path, data: &[u8]) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("cartella impostazioni non disponibile"))?;
    let mut temporary = tempfile::NamedTempFile::new_in(dir)?;
    temporary.write_all(data)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovers_backup_and_preserves_a_corrupt_primary() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("state.json");
        let (mut store, mut state) = StateStore::open_path(Some(path.clone()));
        state.set_alias("example", Some("Nome salvato"));
        store.save(&state).unwrap();
        state.set_alias("example", Some("Nuovo nome"));
        store.save(&state).unwrap();

        fs::write(&path, b"incomplete JSON").unwrap();
        let (mut recovered, state) = StateStore::open_path(Some(path.clone()));
        assert!(recovered.notice().unwrap().contains("backup"));
        assert_eq!(state.custom_alias("example"), Some("Nome salvato"));
        recovered.save(&state).unwrap();
        assert_eq!(
            fs::read(path.with_extension("json.corrupt")).unwrap(),
            b"incomplete JSON"
        );
        assert_eq!(
            StateStore::open_path(Some(path)).1.custom_alias("example"),
            Some("Nome salvato")
        );
    }

    #[test]
    fn detects_concurrent_snapshots_and_reads_legacy_json() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("state.json");
        fs::write(&path, br#"{"aliases":{"example":"Originale"}}"#).unwrap();
        let (mut first, mut a) = StateStore::open_path(Some(path.clone()));
        let (mut stale, mut b) = StateStore::open_path(Some(path.clone()));
        assert_eq!(a.custom_alias("example"), Some("Originale"));
        a.set_alias("example", Some("Prima modifica"));
        first.save(&a).unwrap();
        b.set_alias("example", Some("Modifica obsoleta"));
        assert!(stale.save(&b).is_err());
        assert_eq!(
            StateStore::open_path(Some(path)).1.custom_alias("example"),
            Some("Prima modifica")
        );
    }

    #[test]
    fn host_preferences_are_scoped_and_follow_alternate_aliases() {
        let mut state = PersistedState::default();
        let office = state.edit_host_preferences("office-old", &[]);
        office.wake_destination = WakeDestination::Files;
        office.favorites.push(Favorite::Folder {
            path: "/docs".into(),
        });
        let name_history = ["office-old".into()];
        let office = state.edit_host_preferences("office-new", &name_history);
        assert_eq!(office.wake_destination, WakeDestination::Files);
        office.favorites.push(Favorite::Command {
            name: "Uptime".into(),
            command: "uptime".into(),
        });
        assert!(state.host_preferences("other", &[]).is_none());
        let serialized = serde_json::to_vec(&state).unwrap();
        let state = decode(&serialized).unwrap();
        assert_eq!(
            state
                .host_preferences("office-new", &name_history)
                .unwrap()
                .favorites
                .len(),
            2
        );
    }

    #[test]
    fn reuses_names_and_macs_saved_under_old_aliases() {
        let mut state = PersistedState::default();
        let alternatives = ["secondary".to_string()];
        state.set_alias("secondary", Some("PC di prova"));
        state.set_mac("secondary", [1, 2, 3, 4, 5, 6]);
        assert_eq!(
            state.profile_alias("primary", &alternatives),
            Some("PC di prova")
        );
        assert_eq!(
            state.profile_mac("primary", &alternatives),
            Some([1, 2, 3, 4, 5, 6])
        );
        state.set_profile_alias("primary", &alternatives, "");
        assert_eq!(state.profile_alias("primary", &alternatives), None);
        assert_eq!(state.custom_alias("secondary"), Some("PC di prova"));
    }

    #[test]
    fn alias_roundtrip_and_removal() {
        let mut state = PersistedState::default();
        assert_eq!(state.display_alias("packardbell"), "packardbell");
        state.set_alias("packardbell", Some("  PC Salotto  "));
        assert_eq!(state.display_alias("packardbell"), "PC Salotto");
        assert_eq!(state.custom_alias("packardbell"), Some("PC Salotto"));
        state.set_alias("packardbell", Some("   "));
        assert_eq!(state.custom_alias("packardbell"), None);
        assert_eq!(state.display_alias("packardbell"), "packardbell");
    }

    #[test]
    fn serializes_and_parses() {
        let mut state = PersistedState::default();
        state.set_alias("a", Some("B"));
        assert!(state.set_mac("a", [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]));
        assert!(!state.set_mac("a", [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]));
        state.window_size = Some((1280, 800));
        let text = serde_json::to_string(&state).unwrap();
        let back: PersistedState = serde_json::from_str(&text).unwrap();
        assert_eq!(back.display_alias("a"), "B");
        assert_eq!(
            back.mac_for("a"),
            Some([0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF])
        );
        assert_eq!(back.window_size, Some((1280, 800)));
    }

    #[test]
    fn adb_hosts_roundtrip_and_skip_ssh_alias_collisions() {
        let mut state: PersistedState = serde_json::from_str("{}").unwrap();
        assert!(state.adb_hosts.is_empty());
        assert!(state.upsert_adb_host("adb-192-168-1-188-5555", "192.168.1.188", 5555));
        assert!(!state.upsert_adb_host("adb-192-168-1-188-5555", "192.168.1.188", 5555));
        assert!(state.upsert_adb_host("adb-192-168-1-188-5555", "192.168.1.189", 0));
        state.set_alias("adb-192-168-1-188-5555", Some("X88 Pro"));
        let text = serde_json::to_string(&state).unwrap();
        let back: PersistedState = serde_json::from_str(&text).unwrap();
        let profiles = back.adb_host_profiles(&[]);
        assert_eq!(profiles.len(), 1);
        assert!(profiles[0].is_adb());
        assert_eq!(profiles[0].adb_serial(), "192.168.1.189:5555");
        assert_eq!(profiles[0].ssh_target(), "192.168.1.189:5555");
        assert_eq!(back.profile_alias(&profiles[0].alias, &[]), Some("X88 Pro"));
        // Un alias gia' presente nel config SSH non viene duplicato.
        let clash = SshHost::adb(
            "adb-192-168-1-188-5555".into(),
            "192.168.1.188".into(),
            5555,
        );
        assert!(back.adb_host_profiles(&[clash]).is_empty());
    }

    #[test]
    fn tunnel_defs_roundtrip() {
        let mut state = PersistedState::default();
        state.tunnels.push(TunnelDef {
            host_alias: "packardbell".to_string(),
            side: "-L".to_string(),
            local_port: 8080,
            remote_host: "192.168.1.170".to_string(),
            remote_port: 22,
        });
        let text = serde_json::to_string(&state).unwrap();
        let back: PersistedState = serde_json::from_str(&text).unwrap();
        assert_eq!(back.tunnels.len(), 1);
        assert_eq!(back.tunnels[0].local_port, 8080);
        assert_eq!(back.tunnels[0].side, "-L");
    }

    #[test]
    fn settings_defaults() {
        let state = PersistedState::default();
        assert_eq!(state.refresh_interval(), std::time::Duration::from_secs(20));
        assert!(state.notifications_on());
        assert_eq!(state.disk_threshold(), 90.0);
        assert_eq!(state.memory_threshold(), 95.0);
        let custom = PersistedState {
            refresh_secs: Some(60),
            notifications_enabled: Some(false),
            threshold_disk_pct: Some(80.0),
            ..Default::default()
        };
        assert_eq!(
            custom.refresh_interval(),
            std::time::Duration::from_secs(60)
        );
        assert!(!custom.notifications_on());
        assert_eq!(custom.disk_threshold(), 80.0);
    }

    #[test]
    fn tolerates_missing_and_unknown_fields() {
        let state: PersistedState = serde_json::from_str("{}").unwrap();
        assert_eq!(state.display_alias("x"), "x");
        assert_eq!(state.profile_device_kind("x", &[]), None);
        let mut state: PersistedState =
            serde_json::from_str("{\"aliases\":{\"x\":\"Y\"}}").unwrap();
        assert_eq!(state.display_alias("x"), "Y");
        assert!(state.set_device_kind("x", &[], Some(DeviceKind::Tv)));
        let text = serde_json::to_string(&state).unwrap();
        let mut back: PersistedState = serde_json::from_str(&text).unwrap();
        assert_eq!(back.profile_device_kind("x", &[]), Some(DeviceKind::Tv));
        assert!(!back.set_device_kind("x", &[], Some(DeviceKind::Tv)));
    }
}
