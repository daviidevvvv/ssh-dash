use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::config::home_dir;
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

/// Stato locale persistente dell'app: alias personalizzati, MAC noti,
/// dimensione finestra. Salvato in ~/.ssh-dash/state.json, mai nel config SSH.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PersistedState {
    #[serde(default)]
    pub aliases: BTreeMap<String, String>,
    #[serde(default)]
    pub macs: BTreeMap<String, String>,
    #[serde(default)]
    pub tunnels: Vec<TunnelDef>,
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

pub fn load_state() -> PersistedState {
    let Some(path) = state_path() else {
        return PersistedState::default();
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
        Err(_) => PersistedState::default(),
    }
}

pub fn save_state(state: &PersistedState) -> std::io::Result<()> {
    let Some(path) = state_path() else {
        return Ok(());
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(state).unwrap_or_default();
    std::fs::write(path, text)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let state: PersistedState = serde_json::from_str("{\"aliases\":{\"x\":\"Y\"}}").unwrap();
        assert_eq!(state.display_alias("x"), "Y");
    }
}
