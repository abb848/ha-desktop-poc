//! Engine event loop: IPC connections, settings, module states and the ui process.

mod ha;
mod install;
mod notify;
mod plugins;

use std::collections::HashMap;
use std::process::ExitStatus;
use std::time::{Duration, Instant, SystemTime};

use anyhow::Result;
use ipc::{AppState, BoxStream, EngineInfo, EngineToUi, Listener, PROTOCOL_VERSION, Role, UiToEngine};
use serde_json::json;
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tracing::{debug, error, info, warn};

use crate::credentials::CredentialStore;
use crate::paths::Paths;
use crate::settings::{SettingsStore, apply_patch};
use crate::{Args, metrics, modules, platform};

#[cfg(windows)]
const UI_EXE: &str = "ha-desktop-poc-ui.exe";
#[cfg(not(windows))]
const UI_EXE: &str = "ha-desktop-poc-ui";

/// How long a new connection has to say Hello.
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a spawned ui process has to connect before it is killed.
const UI_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// How long to wait for the ui process to exit on quit.
const UI_EXIT_TIMEOUT: Duration = Duration::from_secs(3);

type ConnId = u64;

enum Event {
    Accepted(BoxStream),
    Hello { id: ConnId, role: Role, protocol_version: u32, pid: u32 },
    Msg(ConnId, UiToEngine),
    Closed(ConnId),
    UiExited { generation: u64, status: Option<ExitStatus> },
    UiConnectTimeout { generation: u64 },
    Ha { generation: u64, ev: ha_client::Event },
    RetryHa { generation: u64 },
    SignInDone(Result<ha_client::Credentials, String>),
    SignInUrl(String),
    NativeShown { id: String, received_at: SystemTime, shown_at: SystemTime, result: Result<(), String>, from_ha: bool },
    /// Something time-based changed (for example a pause ended): resend the state.
    Refresh,
    Tray(crate::tray::TrayAction),
    /// A popup notification's display time ran out.
    PopupExpired(String),
    /// The native popup is on screen with these ids.
    NativePopupShown { ids: Vec<String>, created: bool },
    NativePopupAction(module_notifications::popup::PopupAction),
    /// The OS reported a network change (debounced).
    NetworkChanged,
    Plugin(plugin_host::PluginMsg),
    Install(install::InstallEvent),
}

struct Conn {
    role: Option<Role>,
    tx: mpsc::UnboundedSender<EngineToUi>,
    reader: JoinHandle<()>,
}

struct UiProcess {
    generation: u64,
    pid: Option<u32>,
    spawned_at: Instant,
    conn: Option<ConnId>,
    kill: Option<oneshot::Sender<()>>,
    /// Started by hand, not by this engine: no exit notification will come.
    adopted: bool,
}

struct PendingShow {
    requested_at: Instant,
    /// The request had to start the ui process.
    process_cold: bool,
}

struct Engine {
    paths: Paths,
    settings: SettingsStore,
    events: mpsc::UnboundedSender<Event>,
    conns: HashMap<ConnId, Conn>,
    next_conn: ConnId,
    ui: Option<UiProcess>,
    ui_generation: u64,
    pending_show: Option<PendingShow>,
    creds_store: CredentialStore,
    ha: ha::HaState,
    notify: notify::NotifyState,
    tray: Option<crate::tray::Tray>,
    tray_shown: std::cell::RefCell<Option<crate::tray::TrayStatus>>,
    /// The custom popup is drawn natively by the engine (option B); otherwise by the ui process.
    native_popup: bool,
    /// When the main window was last asked to open (for the HA UI load time).
    last_open_request: Option<Instant>,
    plugins: plugins::PluginsState,
    /// The running HA connection follows entity states (for plugins).
    ha_states_subscribed: bool,
    install: install::InstallState,
}

pub async fn run(mut listener: Listener, paths: Paths, args: Args) -> Result<()> {
    let settings = SettingsStore::load(&paths.settings_file())?;
    info!(client_id = %settings.current.client_id, "settings loaded");
    let creds_store = CredentialStore::new(&paths.config_dir);
    let paths_data_dir = paths.data_dir.clone();
    let creds = creds_store.load().unwrap_or_else(|e| {
        warn!("saved login could not be read, signing in is needed: {e}");
        None
    });
    prepare_native_notifications(&paths);
    let (events, mut rx) = mpsc::unbounded_channel();

    let accept_tx = events.clone();
    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok(stream) => {
                    if accept_tx.send(Event::Accepted(stream)).is_err() {
                        break;
                    }
                }
                Err(e) => {
                    warn!("ipc accept failed: {e}");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        }
    });

    let mut engine = Engine {
        paths,
        settings,
        events,
        conns: HashMap::new(),
        next_conn: 1,
        ui: None,
        ui_generation: 0,
        pending_show: None,
        creds_store,
        ha: ha::HaState::new(creds),
        notify: notify::NotifyState::new(),
        tray: None,
        tray_shown: Default::default(),
        native_popup: false,
        last_open_request: None,
        plugins: plugins::PluginsState::new(&paths_data_dir),
        ha_states_subscribed: false,
        install: Default::default(),
    };
    let popup_events = engine.events.clone();
    match module_notifications::popup::start(std::sync::Arc::new(move |a| drop(popup_events.send(Event::NativePopupAction(a))))) {
        Ok(()) => engine.native_popup = true,
        Err(e) => warn!("native popup unavailable, using the ui process for popups: {e}"),
    }
    engine.init_notifications_module();
    engine.load_plugins();
    engine.restart_ha();
    let net_events = engine.events.clone();
    let mut net = platform::netwatch::watch();
    tokio::spawn(async move {
        while net.recv().await.is_some() {
            if net_events.send(Event::NetworkChanged).is_err() {
                break;
            }
        }
    });
    let tray_events = engine.events.clone();
    engine.tray = crate::tray::spawn(move |a| drop(tray_events.send(Event::Tray(a))), engine.tray_status());
    *engine.tray_shown.borrow_mut() = Some(engine.tray_status());

    if !args.background {
        engine.request_show();
    } else if engine.settings.current.keep_ui_ready {
        engine.ensure_ui();
    }

    while let Some(ev) = rx.recv().await {
        if engine.handle(ev) == Flow::Quit {
            break;
        }
    }
    engine.shutdown_ui(&mut rx).await;
    if engine.native_popup {
        module_notifications::popup::stop();
    }
    if let Some(tray) = engine.tray.take() {
        tray.shutdown();
    }
    info!("engine stopped");
    Ok(())
}

#[derive(PartialEq)]
enum Flow {
    Continue,
    Quit,
}

impl Engine {
    fn handle(&mut self, ev: Event) -> Flow {
        match ev {
            Event::Accepted(stream) => self.add_conn(stream),
            Event::Hello { id, role, protocol_version, pid } => self.on_hello(id, role, protocol_version, pid),
            Event::Msg(id, msg) => return self.on_msg(id, msg),
            Event::Closed(id) => self.drop_conn(id),
            Event::UiExited { generation, status } => self.on_ui_exited(generation, status),
            Event::Ha { generation, ev } => self.on_ha_event(generation, ev),
            Event::RetryHa { generation } => self.retry_ha(generation),
            Event::SignInDone(result) => self.on_sign_in_done(result),
            Event::SignInUrl(url) => {
                if self.ha.sign_in.is_some() {
                    self.ha.view.sign_in_url = Some(url);
                    self.broadcast_state();
                }
            }
            Event::NativeShown { id, received_at, shown_at, result, from_ha } => {
                self.on_native_shown(id, received_at, shown_at, result, from_ha)
            }
            Event::Refresh => self.broadcast_state(),
            Event::PopupExpired(id) => self.dismiss_popup_item(&id),
            Event::Plugin(msg) => self.on_plugin_msg(msg),
            Event::Install(ev) => self.on_install_event(ev),
            Event::NetworkChanged => {
                if let Some((_, h)) = &self.ha.handle {
                    info!("network changed, checking the Home Assistant connection");
                    h.network_changed();
                }
            }
            Event::NativePopupShown { ids, created } => self.on_popup_shown(ids, created),
            Event::NativePopupAction(action) => match action {
                module_notifications::popup::PopupAction::Dismiss(id) => self.dismiss_popup_item(&id),
                module_notifications::popup::PopupAction::Clear => self.clear_popup(),
            },
            Event::Tray(action) => {
                use crate::tray::TrayAction;
                match action {
                    TrayAction::Open => self.request_show(),
                    TrayAction::Pause(choice) => self.pause_notifications(Some(choice)),
                    TrayAction::Resume => self.pause_notifications(None),
                    TrayAction::Quit => {
                        info!("quit from the tray");
                        return Flow::Quit;
                    }
                }
            }
            Event::UiConnectTimeout { generation } => {
                if let Some(ui) = &mut self.ui
                    && ui.generation == generation
                    && ui.conn.is_none()
                {
                    error!("ui process did not connect within {UI_CONNECT_TIMEOUT:?}, stopping it");
                    if let Some(kill) = ui.kill.take() {
                        let _ = kill.send(());
                    }
                }
            }
        }
        Flow::Continue
    }

    // ---- connections ----

    fn add_conn(&mut self, stream: BoxStream) {
        let id = self.next_conn;
        self.next_conn += 1;
        let (mut reader, mut writer) = ipc::split(stream);
        let (tx, mut out) = mpsc::unbounded_channel::<EngineToUi>();
        tokio::spawn(async move {
            while let Some(msg) = out.recv().await {
                if writer.send(&msg).await.is_err() {
                    break;
                }
            }
        });
        let events = self.events.clone();
        let reader = tokio::spawn(async move {
            let first = tokio::time::timeout(HELLO_TIMEOUT, reader.recv::<UiToEngine>()).await;
            match first {
                Ok(Ok(Some(UiToEngine::Hello { role, protocol_version, pid }))) => {
                    let _ = events.send(Event::Hello { id, role, protocol_version, pid });
                }
                other => {
                    debug!(id, "connection closed before hello: {other:?}");
                    let _ = events.send(Event::Closed(id));
                    return;
                }
            }
            loop {
                match reader.recv::<UiToEngine>().await {
                    Ok(Some(msg)) => {
                        if events.send(Event::Msg(id, msg)).is_err() {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        warn!(id, "bad ipc message, closing connection: {e}");
                        break;
                    }
                }
            }
            let _ = events.send(Event::Closed(id));
        });
        self.conns.insert(id, Conn { role: None, tx, reader });
    }

    fn send(&self, id: ConnId, msg: EngineToUi) {
        if let Some(c) = self.conns.get(&id) {
            let _ = c.tx.send(msg);
        }
    }

    fn send_ui(&self, msg: EngineToUi) -> bool {
        match self.ui.as_ref().and_then(|u| u.conn) {
            Some(id) => {
                self.send(id, msg);
                true
            }
            None => false,
        }
    }

    fn reject(&mut self, id: ConnId, reason: &str) {
        warn!(id, reason, "rejecting ipc connection");
        self.send(id, EngineToUi::Rejected { reason: reason.into() });
        // Dropping the sender lets the writer flush the rejection and finish.
        if let Some(c) = self.conns.remove(&id) {
            c.reader.abort();
        }
    }

    fn drop_conn(&mut self, id: ConnId) {
        if let Some(c) = self.conns.remove(&id) {
            c.reader.abort();
            debug!(id, role = ?c.role, "connection closed");
        }
        if let Some(ui) = &mut self.ui
            && ui.conn == Some(id)
        {
            info!("ui process disconnected");
            ui.conn = None;
            if ui.adopted {
                self.ui = None;
            }
        }
    }

    fn on_hello(&mut self, id: ConnId, role: Role, protocol_version: u32, pid: u32) {
        if protocol_version != PROTOCOL_VERSION {
            return self.reject(id, &format!("protocol {protocol_version} not supported, expected {PROTOCOL_VERSION}"));
        }
        if role == Role::Ui {
            match &mut self.ui {
                Some(ui) if ui.conn.is_some() => return self.reject(id, "another ui process is already connected"),
                Some(ui) => {
                    ui.conn = Some(id);
                    ui.pid.get_or_insert(pid);
                    let ms = ui.spawned_at.elapsed().as_secs_f64() * 1000.0;
                    metrics::record(&self.paths.metrics_file(), "ui_process_connected", ms, json!({}));
                }
                None => {
                    // Started by hand (development). Adopt it.
                    self.ui_generation += 1;
                    self.ui = Some(UiProcess {
                        generation: self.ui_generation,
                        pid: Some(pid),
                        spawned_at: Instant::now(),
                        conn: Some(id),
                        kill: None,
                        adopted: true,
                    });
                }
            }
            info!(pid, "ui process connected");
        }
        if let Some(c) = self.conns.get_mut(&id) {
            c.role = Some(role);
        }
        self.send(id, EngineToUi::Welcome { protocol_version: PROTOCOL_VERSION, engine_pid: std::process::id() });
        if role == Role::Ui {
            self.send(id, EngineToUi::State(self.state()));
            if self.settings.current.keep_ui_ready {
                self.send(id, EngineToUi::PreloadWindows);
            }
            if !self.notify.popup.is_empty() {
                self.send(id, EngineToUi::Popup(self.popup_view()));
            }
            if self.pending_show.is_some() {
                self.send(id, EngineToUi::ShowMainWindow);
            }
        }
    }

    fn role(&self, id: ConnId) -> Option<Role> {
        self.conns.get(&id).and_then(|c| c.role)
    }

    fn on_msg(&mut self, id: ConnId, msg: UiToEngine) -> Flow {
        let role = self.role(id);
        match msg {
            UiToEngine::Hello { .. } => self.reject(id, "hello sent twice"),
            UiToEngine::GetState => self.send(id, EngineToUi::State(self.state())),
            UiToEngine::OpenMainWindow => self.request_show(),
            UiToEngine::Quit => {
                info!(?role, "quit requested");
                return Flow::Quit;
            }
            UiToEngine::WindowShown { cold } if role == Some(Role::Ui) => {
                if let Some(p) = self.pending_show.take() {
                    let ms = p.requested_at.elapsed().as_secs_f64() * 1000.0;
                    metrics::record(
                        &self.paths.metrics_file(),
                        "main_window_open",
                        ms,
                        json!({ "process_cold": p.process_cold, "window_cold": cold }),
                    );
                }
            }
            UiToEngine::SetModuleEnabled { id: module, enabled } => {
                if !modules::is_known(&module) {
                    self.send(id, EngineToUi::Error { context: "modules".into(), message: format!("Unknown module {module}") });
                } else {
                    info!(module, enabled, "module switched");
                    let restart = module == "notifications" && self.module_enabled(&module) != enabled;
                    self.settings.current.modules.insert(module, enabled);
                    self.save_and_broadcast(id);
                    if restart {
                        self.restart_ha();
                        self.broadcast_state();
                    }
                }
            }
            UiToEngine::UpdateSettings { patch } => self.update_settings(id, patch),
            UiToEngine::SignInBrowser => self.sign_in_browser(id),
            UiToEngine::SignInToken { token } => self.sign_in_token(id, token),
            UiToEngine::CancelSignIn => self.cancel_sign_in(),
            UiToEngine::SignOut => self.sign_out(None),
            UiToEngine::UpdateNotifications { patch } => self.update_notifications(patch),
            UiToEngine::PauseNotifications { pause } => self.pause_notifications(Some(pause)),
            UiToEngine::ResumeNotifications => self.pause_notifications(None),
            UiToEngine::TestNotification => self.test_notification(),
            UiToEngine::PopupShown { ids, cold } if role == Some(Role::Ui) => self.on_popup_shown(ids, cold),
            UiToEngine::PluginUiAction { plugin, page, widget, toggled } => self.plugin_ui_action(&plugin, page, widget, toggled),
            UiToEngine::PluginSetEnabled { plugin, enabled } => self.plugin_set_enabled(&plugin, enabled),
            UiToEngine::PluginApprove { plugin } => self.plugin_approve(&plugin),
            UiToEngine::PluginRevoke { plugin, permission } => self.plugin_revoke(&plugin, &permission),
            UiToEngine::PluginSaveSettings { plugin, values } => self.plugin_save_settings(&plugin, values),
            UiToEngine::PluginRemove { plugin } => self.plugin_remove(&plugin),
            UiToEngine::PluginFetchRepo { url } => self.repo_fetch(url),
            UiToEngine::PluginInstall { plugin } => self.plugin_install(plugin),
            UiToEngine::HaUiLoaded { ms, window_cold } if role == Some(Role::Ui) => {
                // Measure from the open request (the click), like main_window_open. Only right after
                // an open: a view recreated later (module switched back on) is not an open time.
                let since_open = self.last_open_request.take().map(|t| t.elapsed());
                match since_open {
                    Some(d) if d < Duration::from_secs(10) => {
                        let ms = d.as_secs_f64() * 1000.0;
                        metrics::record(&self.paths.metrics_file(), "ha_ui_loaded", ms, json!({ "window_cold": window_cold }));
                    }
                    _ => debug!(ms, "HA UI view loaded outside a window open"),
                }
            }
            UiToEngine::DismissPopupItem { id: item } => self.dismiss_popup_item(&item),
            UiToEngine::ClearPopup => self.clear_popup(),
            other => warn!(id, ?role, "ignoring message not allowed for this connection: {other:?}"),
        }
        Flow::Continue
    }

    fn update_settings(&mut self, id: ConnId, patch: ipc::SettingsPatch) {
        let mut next = match apply_patch(&self.settings.current, &patch) {
            Ok(n) => n,
            Err(message) => {
                self.send(id, EngineToUi::Error { context: "settings".into(), message });
                self.send(id, EngineToUi::State(self.state()));
                return;
            }
        };
        if next.start_with_os != self.settings.current.start_with_os
            && let Err(e) = platform::set_autostart(next.start_with_os)
        {
            next.start_with_os = self.settings.current.start_with_os;
            self.send(id, EngineToUi::Error { context: "settings".into(), message: format!("Could not change start with the OS: {e}") });
        }
        let keep_ready_turned_on = next.keep_ui_ready && !self.settings.current.keep_ui_ready;
        let url_changed = next.ha_url != self.settings.current.ha_url;
        let name_changed = next.desktop_name != self.settings.current.desktop_name;
        let theme_changed = next.theme != self.settings.current.theme;
        if url_changed && (self.ha.creds.is_some() || self.ha.sign_in.is_some()) {
            // The login belongs to the old address. Sign out there first.
            self.sign_out(Some("The Home Assistant address changed. Sign in again.".into()));
        }
        self.settings.current = next;
        self.save_and_broadcast(id);
        if url_changed || name_changed {
            self.restart_ha();
            if url_changed && self.settings.current.ha_url.is_some() && self.ha.creds.is_none() {
                self.ha.view.detail = Some("The Home Assistant address changed. Sign in again.".into());
            }
            self.broadcast_state();
        }
        if keep_ready_turned_on {
            self.ensure_ui();
        }
        if theme_changed && !self.notify.popup.is_empty() {
            self.push_popup();
        }
    }

    fn module_enabled(&self, id: &str) -> bool {
        modules::infos(&self.settings.current.modules).iter().any(|m| m.id == id && m.enabled)
    }

    fn save_settings(&mut self) {
        if let Err(e) = self.settings.save() {
            error!("saving settings failed: {e:#}");
        }
    }

    fn broadcast_state(&self) {
        self.send_ui(EngineToUi::State(self.state()));
        self.update_tray();
    }

    fn tray_status(&self) -> crate::tray::TrayStatus {
        use crate::tray::{TrayColor, TrayStatus};
        use ipc::HaStatus;
        let (color, text) = match self.ha.view.status {
            HaStatus::Connected => (TrayColor::Connected, "Connected to Home Assistant"),
            HaStatus::Connecting => (TrayColor::Connecting, "Connecting to Home Assistant…"),
            HaStatus::Disconnected => (TrayColor::Connecting, "Not connected, retrying…"),
            HaStatus::SigningIn => (TrayColor::Connecting, "Signing in…"),
            HaStatus::NotConfigured => (TrayColor::Problem, "Not set up: open HA Desktop"),
            HaStatus::SignedOut => (TrayColor::Problem, "Not signed in"),
            HaStatus::SignedOutByHa => (TrayColor::Problem, "Signed out by Home Assistant"),
            HaStatus::Error => (TrayColor::Problem, "Stopped: open HA Desktop for details"),
        };
        let paused = self.notifications_view().paused.map(|p| format!("Notifications paused {p}"));
        TrayStatus { color, text: text.to_string(), paused }
    }

    fn update_tray(&self) {
        let Some(tray) = &self.tray else { return };
        let status = self.tray_status();
        let mut shown = self.tray_shown.borrow_mut();
        if shown.as_ref() != Some(&status) {
            tray.update(status.clone());
            *shown = Some(status);
        }
    }

    fn save_and_broadcast(&mut self, id: ConnId) {
        if let Err(e) = self.settings.save() {
            error!("saving settings failed: {e:#}");
            self.send(id, EngineToUi::Error { context: "settings".into(), message: format!("Saving settings failed: {e}") });
        }
        self.send_ui(EngineToUi::State(self.state()));
    }

    fn state(&self) -> AppState {
        AppState {
            engine: EngineInfo {
                version: env!("CARGO_PKG_VERSION").into(),
                pid: std::process::id(),
                platform: std::env::consts::OS.into(),
            },
            settings: self.settings.view(),
            modules: modules::infos(&self.settings.current.modules),
            ha: self.ha.view.clone(),
            notifications: self.notifications_view(),
            plugins: self.plugin_views(),
            entity_ids: if self.plugins.entries.is_empty() { Vec::new() } else { self.entity_ids() },
            plugin_repo: self.install.repo.clone(),
            plugin_install: self.install.current.clone(),
        }
    }

    // ---- ui process ----

    fn request_show(&mut self) {
        let process_cold = self.ui.is_none();
        self.last_open_request = Some(Instant::now());
        self.pending_show = Some(PendingShow { requested_at: Instant::now(), process_cold });
        if !self.send_ui(EngineToUi::ShowMainWindow) {
            // Not connected yet: sent on hello.
            self.ensure_ui();
        }
    }

    /// Starts the ui process if it isn't running.
    fn ensure_ui(&mut self) {
        if self.ui.is_some() {
            return;
        }
        let exe = match std::env::current_exe() {
            Ok(p) => p.with_file_name(UI_EXE),
            Err(e) => return error!("cannot locate engine executable: {e}"),
        };
        let mut child = match Command::new(&exe).arg("--from-engine").stderr(std::process::Stdio::piped()).spawn() {
            Ok(c) => c,
            Err(e) => {
                error!(exe = %exe.display(), "starting ui process failed: {e}");
                self.pending_show = None;
                return;
            }
        };
        // The ui process has no console: copy what it reports into the engine log.
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(async move {
                use tokio::io::AsyncBufReadExt;
                let mut lines = tokio::io::BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    warn!(target: "ui", "{line}");
                }
            });
        }
        self.ui_generation += 1;
        let generation = self.ui_generation;
        let pid = child.id();
        info!(?pid, "ui process started");
        let (kill_tx, kill_rx) = oneshot::channel::<()>();
        let events = self.events.clone();
        tokio::spawn(async move {
            let status = tokio::select! {
                s = child.wait() => s.ok(),
                _ = kill_rx => {
                    let _ = child.start_kill();
                    child.wait().await.ok()
                }
            };
            let _ = events.send(Event::UiExited { generation, status });
        });
        let events = self.events.clone();
        tokio::spawn(async move {
            tokio::time::sleep(UI_CONNECT_TIMEOUT).await;
            let _ = events.send(Event::UiConnectTimeout { generation });
        });
        self.ui = Some(UiProcess { generation, pid, spawned_at: Instant::now(), conn: None, kill: Some(kill_tx), adopted: false });
    }

    fn on_ui_exited(&mut self, generation: u64, status: Option<ExitStatus>) {
        if self.ui.as_ref().is_some_and(|u| u.generation == generation) {
            info!(?status, "ui process exited");
            self.ui = None;
            if self.pending_show.take().is_some() {
                warn!("ui process exited before showing the main window");
            }
        }
    }

    async fn shutdown_ui(&mut self, rx: &mut mpsc::UnboundedReceiver<Event>) {
        if self.ui.is_none() {
            return;
        }
        self.send_ui(EngineToUi::Shutdown);
        let deadline = tokio::time::Instant::now() + UI_EXIT_TIMEOUT;
        while self.ui.is_some() {
            match tokio::time::timeout_at(deadline, rx.recv()).await {
                Ok(Some(Event::UiExited { generation, status })) => self.on_ui_exited(generation, status),
                Ok(Some(Event::Closed(id))) => self.drop_conn(id),
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => break,
            }
        }
        if let Some(mut ui) = self.ui.take() {
            warn!("ui process did not exit in time, stopping it");
            if let Some(kill) = ui.kill.take() {
                let _ = kill.send(());
                // Give the kill a moment to happen before the engine exits.
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

/// Registers the app's identity for native notifications, with the app icon.
/// The registration is per user and shared by all profiles, so test profiles leave it alone
/// (otherwise it would point at an icon in a test folder that gets deleted).
fn prepare_native_notifications(paths: &Paths) {
    if ipc::profile().is_some() {
        return;
    }
    const ICON: &[u8] = include_bytes!("../../../ui/icons/128x128.png");
    let icon = paths.data_dir.join("icon.png");
    if let Err(e) = std::fs::write(&icon, ICON) {
        warn!("writing the notification icon failed: {e}");
    }
    if let Err(e) = module_notifications::native::prepare(Some(&icon)) {
        warn!("registering for native notifications failed: {e}");
    }
}
