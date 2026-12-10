//! Plugin manager: installed plugins, their lifecycle, and the engine side of the host API.
//!
//! Layout on disk, per plugin, in `<data>/plugins/<id>/`:
//! - `plugin.json`: what was installed and what the user approved (`Installed`)
//! - `plugin.wasm`: the component; `plugin.cwasm`: compiled-code cache; `storage.json`: its storage
//!
//! Plugins shipped with the app are in `plugins/<id>/` next to the executable (`plugin.json` and
//! `plugin.wasm`; the app never writes there). For those, the user's folder only holds their
//! changes (on/off, approvals, settings, storage) and no `plugin.wasm`. A plugin installed from
//! GitHub with the same id (a `plugin.wasm` in the user's folder) replaces the shipped one.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::Sender;

use ipc::{EngineToUi, PermissionView, PluginPage, PluginStatus, PluginView, SettingView};
use plugin_host::{
    EntityState, Grants, HostError, HostReply, HostRequest, LogLevel, Permission, PluginEvent, PluginInfo, PluginMsg,
    PluginRuntime, RunningPlugin, SettingKind, StartSpec, TrayItem, UiAction,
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
    pub tray_items: Vec<TrayItem>,
    timers: HashMap<String, tokio::task::JoinHandle<()>>,
}

impl Entry {
    fn stop(&mut self) {
        self.running = None;
        self.pages.clear();
        self.tray_items.clear();
        for (_, t) in self.timers.drain() {
            t.abort();
        }
    }
}

pub struct PluginsState {
    dir: PathBuf,
    /// Plugins shipped with the app, next to the executable.
    shipped_dir: Option<PathBuf>,
    runtime: Option<PluginRuntime>,
    pub entries: BTreeMap<String, Entry>,
    /// HA entity states, kept while any plugin is enabled.
    states: HashMap<String, Value>,
}

impl PluginsState {
    pub fn new(data_dir: &std::path::Path) -> Self {
        let shipped_dir = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("plugins")));
        Self { dir: data_dir.join("plugins"), shipped_dir, runtime: None, entries: BTreeMap::new(), states: HashMap::new() }
    }

    fn shipped_plugin_dir(&self, id: &str) -> Option<PathBuf> {
        self.shipped_dir.as_ref().map(|d| d.join(id)).filter(|d| d.join("plugin.wasm").is_file())
    }

    /// The component to run: the user's installed copy, or else the one shipped with the app.
    fn wasm_path(&self, id: &str) -> (PathBuf, bool) {
        let own = self.plugin_dir(id).join("plugin.wasm");
        match self.shipped_plugin_dir(id) {
            Some(d) if !own.is_file() => (d.join("plugin.wasm"), true),
            _ => (own, false),
        }
    }

    pub fn plugin_dir(&self, id: &str) -> PathBuf {
        self.dir.join(id)
    }

    /// Whether the HA connection should follow entity states.
    pub fn wants_states(&self) -> bool {
        self.entries.values().any(|e| e.inst.enabled && e.inst.fully_granted())
    }

    /// Whether the HA connection should subscribe to this desktop's notifications.
    pub fn wants_notifications(&self) -> bool {
        self.entries.values().any(|e| e.inst.enabled && e.inst.fully_granted() && e.grants.has(&Permission::NotifyReceive))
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
    /// Loads installed and shipped plugins from disk and starts the enabled, approved ones.
    pub(super) fn load_plugins(&mut self) {
        let mut ids: Vec<String> = Vec::new();
        for dir in [Some(self.plugins.dir.clone()), self.plugins.shipped_dir.clone()].into_iter().flatten() {
            for d in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let id = d.file_name().to_string_lossy().into_owned();
                if d.path().is_dir() && valid_id(&id) && !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
        for id in &ids {
            if let Some(inst) = self.read_installed(id) {
                self.add_plugin_entry(inst);
            }
        }
        let ids: Vec<String> = self.plugins.entries.keys().cloned().collect();
        for id in ids {
            self.start_plugin_if_allowed(&id);
        }
    }

    /// What is known about a plugin: the user's `plugin.json`, or for a shipped plugin the
    /// shipped `plugin.json` with the user's choices on top.
    fn read_installed(&self, id: &str) -> Option<Installed> {
        let read = |dir: PathBuf| -> Option<Installed> {
            let file = dir.join("plugin.json");
            let bytes = std::fs::read(&file).ok()?;
            match serde_json::from_slice::<Installed>(&bytes) {
                Ok(i) if i.id == id => Some(i),
                Ok(_) => {
                    warn!(path = %file.display(), "skipping plugin: the id does not match its folder");
                    None
                }
                Err(e) => {
                    warn!(path = %file.display(), "skipping plugin: {e}");
                    None
                }
            }
        };
        let own = read(self.plugins.plugin_dir(id));
        let (_, shipped) = self.plugins.wasm_path(id);
        if !shipped {
            return own;
        }
        let mut inst = read(self.plugins.shipped_plugin_dir(id)?)?;
        if let Some(own) = own {
            inst.enabled = own.enabled;
            // Approvals carry over; anything a newer shipped version adds needs approving again.
            inst.granted = own.granted.into_iter().filter(|g| inst.requested.contains(g)).collect();
            inst.settings = own.settings;
        }
        inst.source = Some("comes with the app".into());
        Some(inst)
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
        let entry = Entry {
            inst,
            running: None,
            status,
            error: None,
            info: None,
            pages: Vec::new(),
            log: VecDeque::new(),
            load_ms: None,
            grants,
            tray_items: Vec::new(),
            timers: HashMap::new(),
        };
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

    /// Restarts the HA connection if plugins now need different subscriptions.
    pub(super) fn refresh_ha_subscriptions(&mut self) {
        let wanted = (self.plugins.wants_states(), self.plugins.wants_notifications());
        if self.ha.handle.is_some() && wanted != (self.ha_states_subscribed, self.ha_notifications_subscribed) {
            self.restart_ha();
        }
    }

    /// Plugins that are running and were granted this permission.
    pub(super) fn plugins_with(&self, p: &Permission) -> Vec<String> {
        self.plugins.entries.values().filter(|e| e.running.is_some() && e.grants.has(p)).map(|e| e.inst.id.clone()).collect()
    }

    pub(super) fn running_plugin(&self, id: &str) -> Option<&RunningPlugin> {
        self.plugins.entries.get(id).and_then(|e| e.running.as_ref())
    }

    pub(super) fn start_plugin_if_allowed(&mut self, id: &str) {
        self.start_plugin_inner(id);
        self.refresh_ha_subscriptions();
        self.update_tray();
    }

    fn start_plugin_inner(&mut self, id: &str) {
        let (wasm, _) = self.plugins.wasm_path(id);
        let Some(e) = self.plugins.entries.get_mut(id) else { return };
        e.stop();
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
        if let Err(err) = std::fs::create_dir_all(&dir) {
            warn!(id, "creating the plugin's folder failed: {err}");
        }
        let spec = StartSpec {
            id: id.to_string(),
            wasm,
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
                    let size = std::fs::metadata(self.plugins.wasm_path(&id).0).map(|m| m.len()).unwrap_or(0);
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
                    e.stop();
                    e.status = PluginStatus::Failed;
                    e.error = Some(short.clone());
                }
                self.plugin_log(&id, format!("failed: {error}"));
                self.update_tray();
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
                let r = if self.on_notification(n, std::time::SystemTime::now(), false) {
                    Ok(HostReply::Done)
                } else {
                    Err(HostError::Failed("no notifications plugin is installed".into()))
                };
                let _ = reply.send(r);
            }
            HostRequest::Display(req) => {
                self.display(req);
                let _ = reply.send(Ok(HostReply::Done));
            }
            HostRequest::DisplayRemove(nid) => {
                self.dismiss_popup_item(&nid);
                let _ = reply.send(Ok(HostReply::Done));
            }
            HostRequest::DisplayClear => {
                self.clear_popup();
                let _ = reply.send(Ok(HostReply::Done));
            }
            HostRequest::SetTray(items) => {
                if let Some(e) = self.plugins.entries.get_mut(id) {
                    e.tray_items = items;
                }
                self.update_tray();
                let _ = reply.send(Ok(HostReply::Done));
            }
            HostRequest::SetTimer { id: timer, after_ms } => {
                let events = self.events.clone();
                let plugin = id.to_string();
                let t = timer.clone();
                let handle = tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(after_ms.into())).await;
                    let _ = events.send(Event::PluginTimer { plugin, timer: t });
                });
                if let Some(e) = self.plugins.entries.get_mut(id)
                    && let Some(old) = e.timers.insert(timer, handle)
                {
                    old.abort();
                }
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

    pub(super) fn plugin_ui_action(&mut self, plugin: &str, page: String, widget: String, toggled: Option<bool>, value: Option<String>) {
        let Some(r) = self.plugins.entries.get(plugin).and_then(|e| e.running.as_ref()) else { return };
        r.ui_action(match (toggled, value) {
            (Some(on), _) => UiAction::Toggled((page, widget, on)),
            (None, Some(v)) => UiAction::Changed((page, widget, v.chars().take(1000).collect())),
            (None, None) => UiAction::Pressed((page, widget)),
        });
    }

    pub(super) fn on_plugin_timer(&mut self, plugin: &str, timer: String) {
        if let Some(e) = self.plugins.entries.get_mut(plugin) {
            e.timers.remove(&timer);
            if let Some(r) = &e.running {
                r.event(PluginEvent::Timer(timer));
            }
        }
    }

    /// The tray menu sections added by plugins: (plugin id, plugin name, items).
    pub(super) fn plugin_tray_sections(&self) -> Vec<(String, String, Vec<TrayItem>)> {
        self.plugins
            .entries
            .values()
            .filter(|e| e.running.is_some() && !e.tray_items.is_empty())
            .map(|e| (e.inst.id.clone(), e.inst.name.clone(), e.tray_items.clone()))
            .collect()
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
        if self.plugins.wasm_path(id).1 {
            self.send_ui(EngineToUi::Error {
                context: "plugins".into(),
                message: "Plugins that come with the app can be switched off but not removed.".into(),
            });
            return;
        }
        let Some(mut e) = self.plugins.entries.remove(id) else { return };
        e.stop();
        let dir = self.plugins.plugin_dir(id);
        if let Err(e) = std::fs::remove_dir_all(&dir) {
            warn!(id, "removing the plugin folder failed: {e}");
        }
        info!(id, "plugin removed");
        // Removing an installed update brings back the version shipped with the app.
        if let Some(inst) = self.read_installed(id) {
            self.add_plugin_entry(inst);
            self.start_plugin_if_allowed(id);
        } else {
            self.refresh_ha_subscriptions();
            self.update_tray();
        }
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
                    shipped: self.plugins.wasm_path(&e.inst.id).1,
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
