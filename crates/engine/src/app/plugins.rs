//! Plugin manager: installed plugins, their lifecycle, and the engine side of the host API.
//!
//! Layout on disk, per plugin, in `<data>/plugins/<id>/`:
//! - `plugin.json`: what was installed and what the user approved (`Installed`)
//! - `plugin.wasm`: the component; `plugin.cwasm`: compiled-code cache; `storage.json`: its storage

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::Sender;

use ipc::{PermissionView, PluginPage, PluginStatus, PluginView, SettingView};
use plugin_host::{
    EntityState, Grants, HostError, HostReply, HostRequest, LogLevel, Permission, PluginEvent, PluginInfo, PluginMsg,
    PluginRuntime, RunningPlugin, SettingKind, StartSpec, UiAction,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::{error, info, warn};

use super::{Engine, Event};
use crate::metrics;

const LOG_LINES: usize = 100;

/// What is saved about an installed plugin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Installed {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub sha256: String,
    /// What the manifest asks for.
    pub requested: Vec<String>,
    /// What the user approved. The plugin runs only when everything requested is granted.
    pub granted: Vec<String>,
    pub enabled: bool,
    #[serde(default)]
    pub settings: BTreeMap<String, String>,
}

impl Installed {
    fn fully_granted(&self) -> bool {
        self.requested.iter().all(|r| self.granted.contains(r))
    }
}

pub struct Entry {
    pub inst: Installed,
    running: Option<RunningPlugin>,
    status: PluginStatus,
    error: Option<String>,
    info: Option<PluginInfo>,
    pages: Vec<PluginPage>,
    log: VecDeque<String>,
    load_ms: Option<f64>,
    grants: Grants,
}

pub struct PluginsState {
    dir: PathBuf,
    runtime: Option<PluginRuntime>,
    pub entries: BTreeMap<String, Entry>,
    /// HA entity states, kept while any plugin is enabled.
    states: HashMap<String, Value>,
}

impl PluginsState {
    pub fn new(data_dir: &std::path::Path) -> Self {
        Self { dir: data_dir.join("plugins"), runtime: None, entries: BTreeMap::new(), states: HashMap::new() }
    }

    pub fn plugin_dir(&self, id: &str) -> PathBuf {
        self.dir.join(id)
    }

    /// Whether the HA connection should follow entity states.
    pub fn wants_states(&self) -> bool {
        self.entries.values().any(|e| e.inst.enabled)
    }
}

fn to_entity_state(v: &Value) -> Option<EntityState> {
    Some(EntityState {
        entity_id: v["entity_id"].as_str()?.to_string(),
        state: v["state"].as_str().unwrap_or("").to_string(),
        attributes_json: v["attributes"].to_string(),
        last_changed: v["last_changed"].as_str().unwrap_or("").to_string(),
    })
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

impl Engine {
    /// Loads installed plugins from disk and starts the enabled, approved ones.
    pub(super) fn load_plugins(&mut self) {
        let Ok(dirs) = std::fs::read_dir(&self.plugins.dir) else { return };
        for d in dirs.flatten() {
            let file = d.path().join("plugin.json");
            let inst: Installed = match std::fs::read(&file).map_err(|e| e.to_string()).and_then(|b| serde_json::from_slice(&b).map_err(|e| e.to_string())) {
                Ok(i) => i,
                Err(e) => {
                    warn!(path = %file.display(), "skipping plugin: {e}");
                    continue;
                }
            };
            if !valid_id(&inst.id) || d.file_name().to_string_lossy() != inst.id {
                warn!(id = inst.id, "skipping plugin with an invalid id");
                continue;
            }
            self.add_plugin_entry(inst);
        }
        let ids: Vec<String> = self.plugins.entries.keys().cloned().collect();
        for id in ids {
            self.start_plugin_if_allowed(&id);
        }
    }

    /// Adds (or replaces) an installed plugin's entry, stopped.
    pub(super) fn add_plugin_entry(&mut self, inst: Installed) {
        let grants = Grants::new(&inst.granted).unwrap_or_else(|e| {
            warn!(id = inst.id, "invalid granted permission: {e}");
            Grants::default()
        });
        let status = if !inst.fully_granted() {
            PluginStatus::NeedsApproval
        } else if inst.enabled {
            PluginStatus::Starting
        } else {
            PluginStatus::Disabled
        };
        let id = inst.id.clone();
        let entry = Entry { inst, running: None, status, error: None, info: None, pages: Vec::new(), log: VecDeque::new(), load_ms: None, grants };
        self.plugins.entries.insert(id, entry);
    }

    pub(super) fn save_plugin(&self, id: &str) {
        let Some(e) = self.plugins.entries.get(id) else { return };
        let dir = self.plugins.plugin_dir(id);
        let res = std::fs::create_dir_all(&dir)
            .and_then(|_| serde_json::to_vec_pretty(&e.inst).map_err(std::io::Error::other))
            .and_then(|b| std::fs::write(dir.join("plugin.json"), b));
        if let Err(err) = res {
            error!(id, "saving plugin settings failed: {err}");
        }
    }

    pub(super) fn start_plugin_if_allowed(&mut self, id: &str) {
        let wants_before = self.ha_states_subscribed;
        let Some(e) = self.plugins.entries.get_mut(id) else { return };
        e.running = None;
        e.pages.clear();
        if !e.inst.fully_granted() {
            e.status = PluginStatus::NeedsApproval;
            return;
        }
        if !e.inst.enabled {
            e.status = PluginStatus::Disabled;
            return;
        }
        if self.plugins.runtime.is_none() {
            match PluginRuntime::new() {
                Ok(r) => self.plugins.runtime = Some(r),
                Err(err) => {
                    e.status = PluginStatus::Failed;
                    e.error = Some(format!("the plugin runtime could not start: {err}"));
                    return;
                }
            }
        }
        let dir = self.plugins.dir.join(id);
        let spec = StartSpec {
            id: id.to_string(),
            wasm: dir.join("plugin.wasm"),
            cache: dir.join("plugin.cwasm"),
            grants: e.grants.clone(),
            settings: e.inst.settings.clone(),
            storage: dir.join("storage.json"),
        };
        e.status = PluginStatus::Starting;
        e.error = None;
        let events = self.events.clone();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Some(m) = rx.recv().await {
                if events.send(Event::Plugin(m)).is_err() {
                    break;
                }
            }
        });
        let runtime = self.plugins.runtime.as_ref().expect("runtime");
        e.running = Some(runtime.start(spec, tx));
        info!(id, "starting plugin");
        // The first enabled plugin turns on state following in the HA connection.
        if !wants_before && self.ha.handle.is_some() && self.plugins.wants_states() {
            self.restart_ha();
        }
    }

    fn plugin_log(&mut self, id: &str, line: String) {
        if let Some(e) = self.plugins.entries.get_mut(id) {
            let time = chrono::Local::now().format("%H:%M:%S");
            e.log.push_back(format!("{time} {line}"));
            while e.log.len() > LOG_LINES {
                e.log.pop_front();
            }
        }
    }

    pub(super) fn on_plugin_msg(&mut self, msg: PluginMsg) {
        match msg {
            PluginMsg::Described { id, info } => {
                if let Some(e) = self.plugins.entries.get_mut(&id) {
                    // Fill in defaults for settings that have no value yet.
                    let mut changed = false;
                    for f in &info.settings {
                        if !e.inst.settings.contains_key(&f.key) {
                            e.inst.settings.insert(f.key.clone(), f.default_value.clone());
                            changed = true;
                        }
                    }
                    e.info = Some(info);
                    if changed {
                        self.save_plugin(&id);
                    }
                }
            }
            PluginMsg::Started { id, load_ms } => {
                if let Some(e) = self.plugins.entries.get_mut(&id) {
                    e.status = PluginStatus::Running;
                    e.load_ms = Some(load_ms);
                    let size = std::fs::metadata(self.plugins.dir.join(&id).join("plugin.wasm")).map(|m| m.len()).unwrap_or(0);
                    metrics::record(&self.paths.metrics_file(), "plugin_load", load_ms, json!({ "id": id, "wasm_bytes": size }));
                }
                self.plugin_log(&id, format!("started in {load_ms:.0} ms"));
            }
            PluginMsg::Log { id, level, message } => {
                let level = match level {
                    LogLevel::Debug => "debug",
                    LogLevel::Info => "info",
                    LogLevel::Warn => "warn",
                    LogLevel::Error => "error",
                };
                self.plugin_log(&id, format!("{level}: {message}"));
            }
            PluginMsg::Request { id, req, reply } => self.on_plugin_request(&id, req, reply),
            PluginMsg::Failed { id, error } => {
                warn!(id, "plugin failed and was stopped: {error}");
                // A trap message has a long backtrace: keep the first line for display.
                let short = error.lines().next().unwrap_or(&error).to_string();
                if let Some(e) = self.plugins.entries.get_mut(&id) {
                    e.running = None;
                    e.status = PluginStatus::Failed;
                    e.error = Some(short.clone());
                    e.pages.clear();
                }
                self.plugin_log(&id, format!("failed: {error}"));
            }
            PluginMsg::Stopped { id } => {
                self.plugin_log(&id, "stopped".into());
            }
        }
        self.broadcast_state();
    }

    fn on_plugin_request(&mut self, id: &str, req: HostRequest, reply: Sender<Result<HostReply, HostError>>) {
        let connected = self.ha.view.status == ipc::HaStatus::Connected;
        match req {
            HostRequest::GetState(entity) => {
                let r = if !connected && self.plugins.states.is_empty() {
                    Err(HostError::NotConnected)
                } else {
                    self.plugins.states.get(&entity).and_then(to_entity_state).map(HostReply::State).ok_or(HostError::NotFound)
                };
                let _ = reply.send(r);
            }
            HostRequest::CallService { domain, service, target, data_json } => {
                let Some((_, handle)) = self.ha.handle.clone() else {
                    let _ = reply.send(Err(HostError::NotConnected));
                    return;
                };
                let data: Value = serde_json::from_str(&data_json).unwrap_or_else(|_| json!({}));
                let mut msg = json!({ "type": "call_service", "domain": domain, "service": service, "service_data": data });
                if let Some(t) = &target {
                    msg["target"] = json!({ "entity_id": t });
                }
                self.plugin_log(id, format!("action {domain}.{service}{}", target.map(|t| format!(" on {t}")).unwrap_or_default()));
                tokio::spawn(async move {
                    let r = handle.call(msg).await.map(|_| HostReply::Done).map_err(HostError::Failed);
                    let _ = reply.send(r);
                });
            }
            HostRequest::ShowNotification { title, message } => {
                let name = self.plugins.entries.get(id).map(|e| e.inst.name.clone()).unwrap_or_default();
                let n = ha_client::Notification {
                    notification_id: format!("plugin-{}", uuid::Uuid::new_v4()),
                    timestamp: chrono::Utc::now().to_rfc3339(),
                    title: Some(if title.is_empty() { name } else { title }),
                    message,
                    data: json!({}),
                };
                self.on_notification(n, std::time::SystemTime::now(), false);
                let _ = reply.send(Ok(HostReply::Done));
            }
            HostRequest::SetPage(page) => {
                if let Some(e) = self.plugins.entries.get_mut(id) {
                    if let Some(i) = e.pages.iter().position(|p| p.id == page.id) {
                        e.pages[i] = page;
                    } else if e.pages.len() < 10 {
                        e.pages.push(page);
                    } else {
                        let _ = reply.send(Err(HostError::Failed("10 pages at most".into())));
                        return;
                    }
                }
                let _ = reply.send(Ok(HostReply::Done));
            }
        }
    }

    /// HA state updates from the connection, forwarded to plugins that may read them.
    pub(super) fn on_ha_states(&mut self, states: Vec<Value>) {
        self.plugins.states = states
            .into_iter()
            .filter_map(|s| Some((s["entity_id"].as_str()?.to_string(), s)))
            .collect();
        for e in self.plugins.entries.values() {
            if let Some(r) = &e.running {
                r.event(PluginEvent::Connection(true));
            }
        }
    }

    pub(super) fn on_ha_state_changed(&mut self, data: Value) {
        let Some(entity) = data["entity_id"].as_str().map(str::to_string) else { return };
        let new = data["new_state"].clone();
        if new.is_null() {
            self.plugins.states.remove(&entity);
            return;
        }
        let Some(st) = to_entity_state(&new) else { return };
        self.plugins.states.insert(entity.clone(), new);
        for e in self.plugins.entries.values() {
            if let Some(r) = &e.running
                && e.grants.has(&Permission::StateEvents)
                && e.grants.may_read(&entity, &e.inst.settings)
            {
                r.event(PluginEvent::StateChanged(st.clone()));
            }
        }
    }

    pub(super) fn plugin_ui_action(&mut self, plugin: &str, page: String, widget: String, toggled: Option<bool>) {
        let Some(r) = self.plugins.entries.get(plugin).and_then(|e| e.running.as_ref()) else { return };
        r.ui_action(match toggled {
            Some(on) => UiAction::Toggled((page, widget, on)),
            None => UiAction::Pressed((page, widget)),
        });
    }

    pub(super) fn plugin_set_enabled(&mut self, id: &str, enabled: bool) {
        let Some(e) = self.plugins.entries.get_mut(id) else { return };
        e.inst.enabled = enabled;
        self.save_plugin(id);
        self.start_plugin_if_allowed(id);
        info!(id, enabled, "plugin switched");
        self.broadcast_state();
    }

    pub(super) fn plugin_approve(&mut self, id: &str) {
        let Some(e) = self.plugins.entries.get_mut(id) else { return };
        e.inst.granted = e.inst.requested.clone();
        e.grants = Grants::new(&e.inst.granted).unwrap_or_default();
        self.save_plugin(id);
        self.start_plugin_if_allowed(id);
        info!(id, "plugin permissions approved");
        self.broadcast_state();
    }

    /// Revoking a permission disables the plugin until it is approved again (design 8.5).
    pub(super) fn plugin_revoke(&mut self, id: &str, permission: &str) {
        let Some(e) = self.plugins.entries.get_mut(id) else { return };
        e.inst.granted.retain(|p| p != permission);
        e.grants = Grants::new(&e.inst.granted).unwrap_or_default();
        self.save_plugin(id);
        self.start_plugin_if_allowed(id);
        info!(id, permission, "plugin permission revoked");
        self.broadcast_state();
    }

    pub(super) fn plugin_save_settings(&mut self, id: &str, values: BTreeMap<String, String>) {
        let Some(e) = self.plugins.entries.get_mut(id) else { return };
        let known: Vec<String> = e.info.as_ref().map(|i| i.settings.iter().map(|f| f.key.clone()).collect()).unwrap_or_default();
        for (k, v) in values {
            if known.contains(&k) && v.len() <= 1000 {
                e.inst.settings.insert(k, v.trim().to_string());
            }
        }
        self.save_plugin(id);
        // Settings are passed to `init`: restart so the plugin and its `$setting` permissions use them.
        self.start_plugin_if_allowed(id);
        self.broadcast_state();
    }

    pub(super) fn plugin_remove(&mut self, id: &str) {
        if self.plugins.entries.remove(id).is_none() {
            return;
        }
        let dir = self.plugins.plugin_dir(id);
        if let Err(e) = std::fs::remove_dir_all(&dir) {
            warn!(id, "removing the plugin folder failed: {e}");
        }
        info!(id, "plugin removed");
        self.broadcast_state();
    }

    pub(super) fn plugin_views(&self) -> Vec<PluginView> {
        self.plugins
            .entries
            .values()
            .map(|e| {
                let permissions = e
                    .inst
                    .requested
                    .iter()
                    .map(|raw| PermissionView {
                        raw: raw.clone(),
                        text: Permission::parse(raw).map(|p| p.describe()).unwrap_or_else(|err| err),
                        granted: e.inst.granted.contains(raw),
                    })
                    .collect();
                let settings = e
                    .info
                    .as_ref()
                    .map(|i| {
                        i.settings
                            .iter()
                            .map(|f| {
                                let (kind, domains) = match &f.kind {
                                    SettingKind::Text => ("text", Vec::new()),
                                    SettingKind::Entity(d) => ("entity", d.clone()),
                                };
                                SettingView {
                                    key: f.key.clone(),
                                    label: f.label.clone(),
                                    kind: kind.into(),
                                    domains,
                                    value: e.inst.settings.get(&f.key).cloned().unwrap_or_default(),
                                }
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                PluginView {
                    id: e.inst.id.clone(),
                    name: e.inst.name.clone(),
                    version: e.inst.version.clone(),
                    description: e.inst.description.clone(),
                    source: e.inst.source.clone(),
                    status: e.status,
                    error: e.error.clone(),
                    permissions,
                    settings,
                    pages: e.pages.clone(),
                    log: e.log.iter().cloned().collect(),
                    load_ms: e.load_ms,
                }
            })
            .collect()
    }

    pub(super) fn entity_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.plugins.states.keys().cloned().collect();
        ids.sort();
        ids
    }
}
