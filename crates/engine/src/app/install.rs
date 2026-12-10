//! Installing plugins from a GitHub repo (design 8.5, 8.7): fetch `ha-desktop-plugins.json`
//! from the repo, show its plugins and their permissions, and on approval download the release
//! asset, check its SHA-256, install and start it. Everything runs as background tasks; a failure
//! changes nothing.

use std::time::{Duration, Instant};

use ipc::{InstallPhase, InstallView, PermissionView, RepoPluginView, RepoView};
use plugin_host::Permission;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tracing::{info, warn};

use super::plugins::Installed;
use super::{Engine, Event};
use crate::metrics;

const MANIFEST_FILE: &str = "ha-desktop-plugins.json";
const MANIFEST_MAX: usize = 256 * 1024;
const ASSET_MAX: u64 = 100 * 1024 * 1024;
const PROGRESS_EVERY: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, Deserialize)]
struct Manifest {
    manifest_version: u32,
    plugins: Vec<ManifestPlugin>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ManifestPlugin {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    pub api_version: u32,
    pub release_tag: String,
    pub asset: String,
    pub sha256: String,
    pub permissions: Vec<String>,
}

/// A fetched repo: its URL parts and plugins.
#[derive(Debug, Clone)]
pub struct Repo {
    pub url: String,
    owner: String,
    name: String,
    plugins: Vec<(ManifestPlugin, Option<String>)>,
}

#[derive(Debug)]
pub enum InstallEvent {
    Fetched(Result<Repo, String>),
    Progress { id: String, received: u64, total: Option<u64> },
    Phase { id: String, phase: InstallPhase },
    Done { id: String, result: Result<Installed, String>, ms: f64, bytes: u64 },
}

/// Accepts `https://github.com/owner/repo`, with or without `.git`, a trailing slash or `www.`,
/// or just `owner/repo`.
pub fn parse_repo_url(input: &str) -> Result<(String, String), String> {
    let s = input.trim().trim_end_matches('/');
    let s = s.strip_suffix(".git").unwrap_or(s);
    let path = s
        .strip_prefix("https://github.com/")
        .or_else(|| s.strip_prefix("https://www.github.com/"))
        .or_else(|| s.strip_prefix("github.com/"))
        .unwrap_or(s);
    let ok = |p: &str| !p.is_empty() && p.len() <= 100 && p.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) && p != "." && p != "..";
    match path.split('/').collect::<Vec<_>>().as_slice() {
        [owner, repo] if ok(owner) && ok(repo) => Ok((owner.to_string(), repo.to_string())),
        _ => Err("Enter a GitHub repository address, for example https://github.com/owner/repo".into()),
    }
}

fn check_entry(p: &ManifestPlugin) -> Result<(), String> {
    let id_ok = !p.id.is_empty() && p.id.len() <= 64 && p.id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "-_".contains(c));
    if !id_ok {
        return Err("invalid plugin id".into());
    }
    if p.api_version != plugin_host::API_VERSION {
        return Err(format!("built for plugin API {}, this app needs {}", p.api_version, plugin_host::API_VERSION));
    }
    let asset_ok = p.asset.ends_with(".wasm") && p.asset.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    if !asset_ok {
        return Err("invalid asset name".into());
    }
    let tag_ok = !p.release_tag.is_empty() && p.release_tag.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    if !tag_ok {
        return Err("invalid release tag".into());
    }
    if p.sha256.len() != 64 || !p.sha256.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("missing or invalid sha256".into());
    }
    for perm in &p.permissions {
        Permission::parse(perm)?;
    }
    Ok(())
}

fn http() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(concat!("ha-desktop-poc/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|e| e.to_string())
}

async fn fetch_manifest(owner: &str, repo: &str) -> Result<Manifest, String> {
    let url = format!("https://raw.githubusercontent.com/{owner}/{repo}/HEAD/{MANIFEST_FILE}");
    let resp = http()?.get(&url).send().await.map_err(|e| format!("Could not reach GitHub: {e}"))?;
    match resp.status().as_u16() {
        200 => {}
        404 => return Err(format!("{owner}/{repo} has no {MANIFEST_FILE} (or the repo doesn't exist or is private).")),
        s => return Err(format!("GitHub returned {s} for {MANIFEST_FILE}.")),
    }
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
    if bytes.len() > MANIFEST_MAX {
        return Err(format!("{MANIFEST_FILE} is too large."));
    }
    let m: Manifest = serde_json::from_slice(&bytes).map_err(|e| format!("{MANIFEST_FILE} is not valid: {e}"))?;
    if m.manifest_version != 1 {
        return Err(format!("{MANIFEST_FILE} has version {}, this app reads version 1.", m.manifest_version));
    }
    Ok(m)
}

impl Engine {
    pub(super) fn repo_fetch(&mut self, url: String) {
        let (owner, name) = match parse_repo_url(&url) {
            Ok(x) => x,
            Err(e) => {
                self.install.repo = Some(RepoView { url, busy: false, error: Some(e), plugins: Vec::new() });
                return self.broadcast_state();
            }
        };
        let url = format!("https://github.com/{owner}/{name}");
        self.install.repo = Some(RepoView { url: url.clone(), busy: true, error: None, plugins: Vec::new() });
        self.broadcast_state();
        let events = self.events.clone();
        tokio::spawn(async move {
            let r = fetch_manifest(&owner, &name).await.map(|m| Repo {
                url,
                owner,
                name,
                plugins: m.plugins.into_iter().map(|p| {
                    let problem = check_entry(&p).err();
                    (p, problem)
                }).collect(),
            });
            let _ = events.send(Event::Install(InstallEvent::Fetched(r)));
        });
    }

    pub(super) fn plugin_install(&mut self, id: String) {
        if self.install.current.as_ref().is_some_and(|c| !matches!(c.phase, InstallPhase::Done | InstallPhase::Failed)) {
            return; // one at a time
        }
        let Some(repo) = self.install.fetched.clone() else { return };
        let Some((p, None)) = repo.plugins.iter().find(|(p, _)| p.id == id).cloned() else { return };
        self.install.current = Some(InstallView {
            id: p.id.clone(),
            name: p.name.clone(),
            phase: InstallPhase::Downloading,
            received: 0,
            total: None,
            error: None,
        });
        self.broadcast_state();
        let events = self.events.clone();
        let dir = self.plugins.plugin_dir(&p.id);
        let previous_settings = self.plugins.entries.get(&p.id).map(|e| e.inst.settings.clone()).unwrap_or_default();
        tokio::spawn(async move {
            let started = Instant::now();
            let id = p.id.clone();
            let mut bytes = 0;
            let result = async {
                let url = format!("https://github.com/{}/{}/releases/download/{}/{}", repo.owner, repo.name, p.release_tag, p.asset);
                let mut resp = http()?.get(&url).send().await.map_err(|e| format!("Download failed: {e}"))?;
                if !resp.status().is_success() {
                    return Err(format!("Download failed: GitHub returned {} for release {} asset {}.", resp.status(), p.release_tag, p.asset));
                }
                let total = resp.content_length();
                if total.is_some_and(|t| t > ASSET_MAX) {
                    return Err("The plugin file is too large (100 MB at most).".into());
                }
                let mut data = Vec::with_capacity(total.unwrap_or(0) as usize);
                let mut last = Instant::now();
                while let Some(chunk) = resp.chunk().await.map_err(|e| format!("Download failed: {e}"))? {
                    data.extend_from_slice(&chunk);
                    if data.len() as u64 > ASSET_MAX {
                        return Err("The plugin file is too large (100 MB at most).".into());
                    }
                    if last.elapsed() >= PROGRESS_EVERY {
                        last = Instant::now();
                        let _ = events.send(Event::Install(InstallEvent::Progress { id: id.clone(), received: data.len() as u64, total }));
                    }
                }
                bytes = data.len() as u64;
                let _ = events.send(Event::Install(InstallEvent::Phase { id: id.clone(), phase: InstallPhase::Verifying }));
                let digest = hex(&Sha256::digest(&data));
                if !digest.eq_ignore_ascii_case(&p.sha256) {
                    return Err(format!("The downloaded file doesn't match the manifest (sha256 {digest}, expected {}). Nothing was installed.", p.sha256));
                }
                let _ = events.send(Event::Install(InstallEvent::Phase { id: id.clone(), phase: InstallPhase::Installing }));
                let inst = Installed {
                    id: p.id.clone(),
                    name: p.name.clone(),
                    version: p.version.clone(),
                    description: p.description.clone(),
                    source: Some(repo.url.clone()),
                    sha256: p.sha256.to_lowercase(),
                    requested: p.permissions.clone(),
                    // The user approved these permissions before pressing install.
                    granted: p.permissions.clone(),
                    enabled: true,
                    settings: previous_settings,
                };
                // Write next to the target, then swap folders, so a failure leaves the old install as it was.
                let staging = dir.with_extension("installing");
                let _ = tokio::fs::remove_dir_all(&staging).await;
                tokio::fs::create_dir_all(&staging).await.map_err(|e| e.to_string())?;
                tokio::fs::write(staging.join("plugin.wasm"), &data).await.map_err(|e| e.to_string())?;
                let json = serde_json::to_vec_pretty(&inst).map_err(|e| e.to_string())?;
                tokio::fs::write(staging.join("plugin.json"), json).await.map_err(|e| e.to_string())?;
                if let Ok(storage) = tokio::fs::read(dir.join("storage.json")).await {
                    let _ = tokio::fs::write(staging.join("storage.json"), storage).await;
                }
                Ok(inst)
            }
            .await;
            let ms = started.elapsed().as_secs_f64() * 1000.0;
            let _ = events.send(Event::Install(InstallEvent::Done { id, result, ms, bytes }));
        });
    }

    pub(super) fn on_install_event(&mut self, ev: InstallEvent) {
        match ev {
            InstallEvent::Fetched(Ok(repo)) => {
                info!(url = repo.url, plugins = repo.plugins.len(), "plugin repo fetched");
                self.install.repo = Some(self.repo_view(&repo));
                self.install.fetched = Some(repo);
            }
            InstallEvent::Fetched(Err(e)) => {
                warn!("fetching plugin repo failed: {e}");
                if let Some(r) = &mut self.install.repo {
                    r.busy = false;
                    r.error = Some(e);
                }
                self.install.fetched = None;
            }
            InstallEvent::Progress { id, received, total } => {
                if let Some(c) = self.install.current.as_mut().filter(|c| c.id == id) {
                    c.received = received;
                    c.total = total;
                }
            }
            InstallEvent::Phase { id, phase } => {
                if let Some(c) = self.install.current.as_mut().filter(|c| c.id == id) {
                    c.phase = phase;
                }
            }
            InstallEvent::Done { id, result, ms, bytes } => match result {
                Ok(inst) => {
                    // Stop a running older version, then swap in the new folder.
                    self.plugins.entries.remove(&id);
                    let dir = self.plugins.plugin_dir(&id);
                    let staging = dir.with_extension("installing");
                    let old = dir.with_extension("old");
                    let _ = std::fs::remove_dir_all(&old);
                    let swapped = (!dir.exists() || std::fs::rename(&dir, &old).is_ok()) && std::fs::rename(&staging, &dir).is_ok();
                    if !swapped {
                        let _ = std::fs::rename(&old, &dir);
                        self.fail_install(&id, "Could not write the plugin files. Nothing was changed.".into());
                    } else {
                        let _ = std::fs::remove_dir_all(&old);
                        info!(id, ms, bytes, "plugin installed");
                        metrics::record(&self.paths.metrics_file(), "plugin_install", ms, serde_json::json!({ "id": id, "bytes": bytes }));
                        self.add_plugin_entry(inst);
                        self.start_plugin_if_allowed(&id);
                        if let Some(c) = &mut self.install.current {
                            c.phase = InstallPhase::Done;
                        }
                        if let Some(repo) = self.install.fetched.clone() {
                            self.install.repo = Some(self.repo_view(&repo));
                        }
                    }
                }
                Err(e) => {
                    let _ = std::fs::remove_dir_all(self.plugins.plugin_dir(&id).with_extension("installing"));
                    self.fail_install(&id, e);
                }
            },
        }
        self.broadcast_state();
    }

    fn fail_install(&mut self, id: &str, error: String) {
        warn!(id, "plugin install failed: {error}");
        if let Some(c) = &mut self.install.current {
            c.phase = InstallPhase::Failed;
            c.error = Some(error);
        }
    }

    fn repo_view(&self, repo: &Repo) -> RepoView {
        RepoView {
            url: repo.url.clone(),
            busy: false,
            error: if repo.plugins.is_empty() { Some("This repository lists no plugins.".into()) } else { None },
            plugins: repo
                .plugins
                .iter()
                .map(|(p, problem)| RepoPluginView {
                    id: p.id.clone(),
                    name: p.name.clone(),
                    version: p.version.clone(),
                    description: p.description.clone(),
                    permissions: p
                        .permissions
                        .iter()
                        .map(|raw| PermissionView {
                            raw: raw.clone(),
                            text: Permission::parse(raw).map(|x| x.describe()).unwrap_or_else(|e| e),
                            granted: false,
                        })
                        .collect(),
                    installed_version: self.plugins.entries.get(&p.id).map(|e| e.inst.version.clone()),
                    problem: problem.clone(),
                })
                .collect(),
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Default)]
pub struct InstallState {
    pub repo: Option<RepoView>,
    fetched: Option<Repo>,
    pub current: Option<InstallView>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repo_urls() {
        let want = Ok(("abb848".to_string(), "ha-desktop-poc-demo-plugin".to_string()));
        assert_eq!(parse_repo_url("https://github.com/abb848/ha-desktop-poc-demo-plugin"), want);
        assert_eq!(parse_repo_url(" https://github.com/abb848/ha-desktop-poc-demo-plugin.git/ "), want);
        assert_eq!(parse_repo_url("abb848/ha-desktop-poc-demo-plugin"), want);
        assert!(parse_repo_url("https://github.com/abb848").is_err());
        assert!(parse_repo_url("https://evil.example/abb848/x").is_err());
        assert!(parse_repo_url("https://github.com/../x").is_err());
    }

    #[test]
    fn manifest_entries_are_checked() {
        let mut p = ManifestPlugin {
            id: "demo-quick-toggle".into(),
            name: "x".into(),
            version: "0.1.0".into(),
            description: String::new(),
            api_version: plugin_host::API_VERSION,
            release_tag: "v0.1.0".into(),
            asset: "demo_quick_toggle.wasm".into(),
            sha256: "a".repeat(64),
            permissions: vec!["ha.read:$entity".into(), "ui.pages".into()],
        };
        assert!(check_entry(&p).is_ok());
        p.asset = "../evil.wasm".into();
        assert!(check_entry(&p).is_err());
        p.asset = "ok.wasm".into();
        p.permissions.push("fs.write:/".into());
        assert!(check_entry(&p).is_err());
        p.permissions.pop();
        p.sha256 = String::new();
        assert!(check_entry(&p).is_err());
    }
}
