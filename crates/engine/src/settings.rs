use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use ipc::{SettingsPatch, SettingsView};
use serde::{Deserialize, Serialize};
use tracing::warn;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Stable id of this desktop towards Home Assistant. Generated on first run.
    pub client_id: Uuid,
    pub ha_url: Option<String>,
    pub desktop_name: String,
    pub start_with_os: bool,
    pub keep_ui_ready: bool,
    pub theme: ipc::Theme,
    /// Module id -> enabled. Missing entries use the module's default.
    pub modules: BTreeMap<String, bool>,
    pub notifications: module_notifications::NotificationSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            client_id: Uuid::new_v4(),
            ha_url: None,
            desktop_name: crate::platform::hostname(),
            start_with_os: false,
            keep_ui_ready: false,
            theme: ipc::Theme::System,
            modules: BTreeMap::new(),
            notifications: Default::default(),
        }
    }
}

pub struct SettingsStore {
    path: PathBuf,
    pub current: Settings,
}

impl SettingsStore {
    /// Loads settings, creating the file (and the client id) on first run.
    /// A corrupt file is kept aside as `settings.json.bad` and defaults are used.
    pub fn load(path: &Path) -> Result<Self> {
        let current = match std::fs::read_to_string(path) {
            Ok(text) => match serde_json::from_str(&text) {
                Ok(s) => s,
                Err(e) => {
                    warn!("settings file is invalid ({e}), starting from defaults");
                    let _ = std::fs::rename(path, path.with_extension("json.bad"));
                    Settings::default()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            Err(e) => return Err(e.into()),
        };
        let store = Self { path: path.to_path_buf(), current };
        store.save()?;
        Ok(store)
    }

    pub fn save(&self) -> Result<()> {
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&self.current)?)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    pub fn view(&self) -> SettingsView {
        let s = &self.current;
        SettingsView {
            client_id: s.client_id,
            ha_url: s.ha_url.clone(),
            desktop_name: s.desktop_name.clone(),
            start_with_os: s.start_with_os,
            keep_ui_ready: s.keep_ui_ready,
            theme: s.theme,
        }
    }
}

/// Checks a settings patch and applies it to a copy. Nothing changes if any field is invalid.
pub fn apply_patch(current: &Settings, patch: &SettingsPatch) -> Result<Settings, String> {
    let mut next = current.clone();
    if let Some(url) = &patch.ha_url {
        next.ha_url = normalize_ha_url(url)?;
    }
    if let Some(name) = &patch.desktop_name {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 64 {
            return Err("Desktop name must be 1 to 64 characters.".into());
        }
        next.desktop_name = name.to_string();
    }
    if let Some(v) = patch.start_with_os {
        next.start_with_os = v;
    }
    if let Some(v) = patch.keep_ui_ready {
        next.keep_ui_ready = v;
    }
    if let Some(v) = patch.theme {
        next.theme = v;
    }
    Ok(next)
}

/// Empty clears the URL. Only plain `http://` is accepted in the POC.
pub fn normalize_ha_url(input: &str) -> Result<Option<String>, String> {
    let url = input.trim().trim_end_matches('/');
    if url.is_empty() {
        return Ok(None);
    }
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("https://") {
        return Err("HTTPS is not supported in the POC. Use an http:// address on your LAN or VPN.".into());
    }
    let Some(rest) = lower.strip_prefix("http://") else {
        return Err("The address must start with http://, for example http://homeassistant.local:8123".into());
    };
    let host = rest.split('/').next().unwrap_or("");
    if host.is_empty() || host.contains(char::is_whitespace) || host.contains('@') {
        return Err("That doesn't look like a valid Home Assistant address.".into());
    }
    Ok(Some(url.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_rules() {
        assert_eq!(normalize_ha_url("").unwrap(), None);
        assert_eq!(
            normalize_ha_url(" http://192.168.2.181/ ").unwrap().as_deref(),
            Some("http://192.168.2.181")
        );
        assert!(normalize_ha_url("https://ha.example.com").unwrap_err().contains("HTTPS"));
        assert!(normalize_ha_url("ha.local:8123").is_err());
        assert!(normalize_ha_url("http://user@evil").is_err());
        assert!(normalize_ha_url("http://").is_err());
    }

    #[test]
    fn invalid_patch_changes_nothing() {
        let s = Settings::default();
        let patch = SettingsPatch {
            keep_ui_ready: Some(true),
            ha_url: Some("https://x".into()),
            ..Default::default()
        };
        assert!(apply_patch(&s, &patch).is_err());
        assert!(!s.keep_ui_ready);
    }

    #[test]
    fn client_id_is_stable_and_corrupt_file_is_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let id = SettingsStore::load(&path).unwrap().current.client_id;
        assert_eq!(SettingsStore::load(&path).unwrap().current.client_id, id);

        std::fs::write(&path, "{not json").unwrap();
        let fresh = SettingsStore::load(&path).unwrap();
        assert_ne!(fresh.current.client_id, id);
        assert!(path.with_extension("json.bad").exists());
    }
}
