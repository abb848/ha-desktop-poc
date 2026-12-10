use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc::UnboundedSender;
use tracing::{info, warn};
use wasmtime::component::{Component, HasSelf, Linker, ResourceTable};
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

use crate::bindings::Plugin;
use crate::bindings::ha_desktop::plugin::{host, types};
use crate::{
    DisplayRequest, EntityState, Grants, HostError, HostReply, HostRequest, LogLevel, Page, Permission, PluginEvent,
    PluginMsg, StartSpec, TrayItem, UiAction,
};

/// The engine's epoch ticks every 100 ms; a call into a plugin may take this many ticks.
const TICK: Duration = Duration::from_millis(100);
const CALL_DEADLINE_TICKS: u64 = 100;
/// Longest wait for the engine to answer a host call.
const HOST_CALL_TIMEOUT: Duration = Duration::from_secs(8);
const MEMORY_LIMIT: usize = 256 * 1024 * 1024;
const STORAGE_LIMIT: usize = 64 * 1024;
const STRING_LIMIT: usize = 64 * 1024;

/// Shared wasmtime engine (one per process) with an epoch ticker for call deadlines.
#[derive(Clone)]
pub struct PluginRuntime {
    engine: Engine,
}

impl PluginRuntime {
    pub fn new() -> wasmtime::Result<Self> {
        let mut config = Config::new();
        config.wasm_component_model(true);
        config.epoch_interruption(true);
        let engine = Engine::new(&config)?;
        let weak = engine.weak();
        std::thread::Builder::new().name("plugin-epoch".into()).spawn(move || {
            while let Some(e) = weak.upgrade() {
                e.increment_epoch();
                drop(e);
                std::thread::sleep(TICK);
            }
        })?;
        Ok(Self { engine })
    }

    /// Starts a plugin on its own thread: compile (or load from cache), describe, init.
    pub fn start(&self, spec: StartSpec, to_engine: UnboundedSender<PluginMsg>) -> RunningPlugin {
        let (tx, rx) = mpsc::channel();
        let engine = self.engine.clone();
        let id = spec.id.clone();
        let thread_to_engine = to_engine.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("plugin {id}"))
            .spawn(move || run(engine, spec, rx, thread_to_engine));
        if let Err(e) = spawned {
            let _ = to_engine.send(PluginMsg::Failed { id: id.clone(), error: format!("could not start a thread: {e}") });
        }
        RunningPlugin { id, tx }
    }
}

enum ToPlugin {
    Event(PluginEvent),
    UiAction(UiAction),
    Stop,
}

/// Handle to a running plugin. Dropping it stops the plugin.
pub struct RunningPlugin {
    pub id: String,
    tx: mpsc::Sender<ToPlugin>,
}

impl RunningPlugin {
    pub fn event(&self, e: PluginEvent) {
        let _ = self.tx.send(ToPlugin::Event(e));
    }

    pub fn ui_action(&self, a: UiAction) {
        let _ = self.tx.send(ToPlugin::UiAction(a));
    }
}

impl Drop for RunningPlugin {
    fn drop(&mut self) {
        let _ = self.tx.send(ToPlugin::Stop);
    }
}

struct State {
    id: String,
    grants: Grants,
    settings: BTreeMap<String, String>,
    to_engine: UnboundedSender<PluginMsg>,
    storage: BTreeMap<String, String>,
    storage_path: PathBuf,
    wasi: WasiCtx,
    table: ResourceTable,
    limits: StoreLimits,
}

impl WasiView for State {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView { ctx: &mut self.wasi, table: &mut self.table }
    }
}

impl State {
    fn ask(&self, req: HostRequest) -> Result<HostReply, HostError> {
        let (reply, rx) = mpsc::channel();
        self.to_engine
            .send(PluginMsg::Request { id: self.id.clone(), req, reply })
            .map_err(|_| HostError::Failed("engine stopped".into()))?;
        match rx.recv_timeout(HOST_CALL_TIMEOUT) {
            Ok(r) => r,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(HostError::Failed("timed out".into())),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(HostError::Failed("engine dropped the request".into())),
        }
    }

    fn denied(&self, what: String) -> HostError {
        let _ = self.to_engine.send(PluginMsg::Log {
            id: self.id.clone(),
            level: LogLevel::Warn,
            message: format!("refused: {what}"),
        });
        HostError::PermissionDenied(what)
    }
}

fn cap(s: String) -> String {
    if s.len() <= STRING_LIMIT { s } else { s.chars().take(STRING_LIMIT / 4).collect() }
}

impl types::Host for State {}

impl host::Host for State {
    fn log(&mut self, level: LogLevel, message: String) {
        let _ = self.to_engine.send(PluginMsg::Log { id: self.id.clone(), level, message: cap(message) });
    }

    fn get_state(&mut self, entity_id: String) -> Result<EntityState, HostError> {
        if !self.grants.may_read(&entity_id, &self.settings) {
            return Err(self.denied(format!("reading {entity_id} needs permission ha.read:{entity_id}")));
        }
        match self.ask(HostRequest::GetState(entity_id))? {
            HostReply::State(s) => Ok(s),
            HostReply::Done => Err(HostError::Failed("unexpected reply".into())),
        }
    }

    fn call_service(
        &mut self,
        domain: String,
        service: String,
        target: Option<String>,
        data_json: String,
    ) -> Result<(), HostError> {
        let full = format!("{domain}.{service}");
        if !self.grants.may_call(&full, target.as_deref(), &self.settings) {
            let on = target.as_deref().map(|t| format!(" on {t}")).unwrap_or_default();
            return Err(self.denied(format!("running {full}{on} is not allowed")));
        }
        if serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&data_json).is_err() {
            return Err(HostError::Failed("data-json must be a JSON object".into()));
        }
        self.ask(HostRequest::CallService { domain, service, target, data_json }).map(|_| ())
    }

    fn show_notification(&mut self, title: String, message: String) -> Result<(), HostError> {
        if !self.grants.has(&Permission::NotifyShow) {
            return Err(self.denied("showing notifications needs permission notify.show".into()));
        }
        self.ask(HostRequest::ShowNotification { title: cap(title), message: cap(message) }).map(|_| ())
    }

    fn set_page(&mut self, page: Page) -> Result<(), HostError> {
        if !self.grants.has(&Permission::UiPages) {
            return Err(self.denied("adding pages needs permission ui.pages".into()));
        }
        if page.widgets.len() > 200 {
            return Err(HostError::Failed("too many widgets (200 at most)".into()));
        }
        self.ask(HostRequest::SetPage(crate::page_to_ipc(&page))).map(|_| ())
    }

    fn display(&mut self, request: DisplayRequest) -> Result<(), HostError> {
        if !self.grants.has(&Permission::NotifyDisplay) {
            return Err(self.denied("showing notifications on screen needs permission notify.display".into()));
        }
        let request = DisplayRequest { title: cap(request.title), message: cap(request.message), ..request };
        self.ask(HostRequest::Display(request)).map(|_| ())
    }

    fn display_remove(&mut self, id: String) -> Result<(), HostError> {
        if !self.grants.has(&Permission::NotifyDisplay) {
            return Err(self.denied("managing the popup needs permission notify.display".into()));
        }
        self.ask(HostRequest::DisplayRemove(id)).map(|_| ())
    }

    fn display_clear(&mut self) -> Result<(), HostError> {
        if !self.grants.has(&Permission::NotifyDisplay) {
            return Err(self.denied("managing the popup needs permission notify.display".into()));
        }
        self.ask(HostRequest::DisplayClear).map(|_| ())
    }

    fn set_tray_items(&mut self, items: Vec<TrayItem>) -> Result<(), HostError> {
        if !self.grants.has(&Permission::UiTray) {
            return Err(self.denied("adding tray items needs permission ui.tray".into()));
        }
        if items.len() > 20 {
            return Err(HostError::Failed("20 tray items at most".into()));
        }
        self.ask(HostRequest::SetTray(items)).map(|_| ())
    }

    fn set_timer(&mut self, id: String, after_ms: u32) {
        let _ = self.to_engine.send(PluginMsg::Request {
            id: self.id.clone(),
            req: HostRequest::SetTimer { id, after_ms },
            reply: mpsc::channel().0,
        });
    }

    fn local_utc_offset(&mut self) -> i32 {
        chrono::Local::now().offset().local_minus_utc()
    }

    fn storage_get(&mut self, key: String) -> Option<String> {
        self.storage.get(&key).cloned()
    }

    fn storage_set(&mut self, key: String, value: String) {
        let mut next = self.storage.clone();
        next.insert(key, value);
        let size: usize = next.iter().map(|(k, v)| k.len() + v.len()).sum();
        if size > STORAGE_LIMIT {
            let _ = self.to_engine.send(PluginMsg::Log {
                id: self.id.clone(),
                level: LogLevel::Warn,
                message: "storage is full (64 KB); value not saved".into(),
            });
            return;
        }
        self.storage = next;
        if let Ok(bytes) = serde_json::to_vec(&self.storage) {
            let _ = std::fs::write(&self.storage_path, bytes);
        }
    }
}

/// Plain words for why a call into a plugin failed. Details stay in the log.
fn explain(what: &str, e: &wasmtime::Error) -> String {
    match e.downcast_ref::<wasmtime::Trap>() {
        Some(wasmtime::Trap::Interrupt) => {
            format!("{what}: the plugin took longer than {} seconds and was stopped", CALL_DEADLINE_TICKS * TICK.as_millis() as u64 / 1000)
        }
        Some(wasmtime::Trap::UnreachableCodeReached) => format!("{what}: the plugin crashed"),
        Some(t) => format!("{what}: the plugin crashed ({t})"),
        None => format!("{what}: {}", e.root_cause()),
    }
}

fn load_component(engine: &Engine, spec: &StartSpec) -> wasmtime::Result<Component> {
    // The cache holds code compiled by this wasmtime for this exact file; anything else
    // (other version, other file) fails to load and is recompiled.
    let fresh = |c: &PathBuf| {
        let (Ok(cm), Ok(wm)) = (std::fs::metadata(c), std::fs::metadata(&spec.wasm)) else { return false };
        matches!((cm.modified(), wm.modified()), (Ok(a), Ok(b)) if a >= b)
    };
    if fresh(&spec.cache) {
        // SAFETY: the cache file was written by `Component::serialize` in this app's private data folder.
        match unsafe { Component::deserialize_file(engine, &spec.cache) } {
            Ok(c) => return Ok(c),
            Err(e) => warn!(id = spec.id, "compiled cache not usable, recompiling: {e}"),
        }
    }
    let component = Component::from_file(engine, &spec.wasm)?;
    match component.serialize() {
        Ok(bytes) => {
            if let Err(e) = std::fs::write(&spec.cache, bytes) {
                warn!(id = spec.id, "writing the compiled cache failed: {e}");
            }
        }
        Err(e) => warn!(id = spec.id, "serialising the compiled plugin failed: {e}"),
    }
    Ok(component)
}

fn run(engine: Engine, spec: StartSpec, rx: mpsc::Receiver<ToPlugin>, to_engine: UnboundedSender<PluginMsg>) {
    let id = spec.id.clone();
    let fail = |error: String| {
        warn!(id, "plugin failed: {error}");
        let _ = to_engine.send(PluginMsg::Failed { id: id.clone(), error });
    };
    let started = Instant::now();

    let component = match load_component(&engine, &spec) {
        Ok(c) => c,
        Err(e) => return fail(format!("could not load: {e:#}")),
    };
    let mut linker: Linker<State> = Linker::new(&engine);
    if let Err(e) = wasmtime_wasi::p2::add_to_linker_sync(&mut linker) {
        return fail(format!("host setup: {e:#}"));
    }
    if let Err(e) = Plugin::add_to_linker::<State, HasSelf<State>>(&mut linker, |s| s) {
        return fail(format!("host setup: {e:#}"));
    }

    let storage = std::fs::read(&spec.storage)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let state = State {
        id: id.clone(),
        grants: spec.grants.clone(),
        settings: spec.settings.clone(),
        to_engine: to_engine.clone(),
        storage,
        storage_path: spec.storage.clone(),
        // No preopened folders, no environment, no arguments, no network, no console.
        wasi: WasiCtxBuilder::new().build(),
        table: ResourceTable::new(),
        limits: StoreLimitsBuilder::new().memory_size(MEMORY_LIMIT).instances(64).build(),
    };
    let mut store = Store::new(&engine, state);
    store.limiter(|s| &mut s.limits);
    store.epoch_deadline_trap();

    store.set_epoch_deadline(CALL_DEADLINE_TICKS);
    let plugin = match Plugin::instantiate(&mut store, &component, &linker) {
        Ok(p) => p,
        Err(e) => return fail(format!("could not start: {e:#}")),
    };
    let guest = plugin.ha_desktop_plugin_guest();

    store.set_epoch_deadline(CALL_DEADLINE_TICKS);
    match guest.call_describe(&mut store) {
        Ok(info) => {
            let _ = to_engine.send(PluginMsg::Described { id: id.clone(), info });
        }
        Err(e) => return fail(explain("while starting", &e)),
    }

    let settings: Vec<(String, String)> = spec.settings.clone().into_iter().collect();
    store.set_epoch_deadline(CALL_DEADLINE_TICKS);
    match guest.call_init(&mut store, &settings) {
        Ok(Ok(())) => {}
        Ok(Err(msg)) => return fail(format!("init: {msg}")),
        Err(e) => return fail(explain("while starting", &e)),
    }
    let load_ms = started.elapsed().as_secs_f64() * 1000.0;
    info!(id, load_ms, "plugin started");
    let _ = to_engine.send(PluginMsg::Started { id: id.clone(), load_ms });

    while let Ok(msg) = rx.recv() {
        store.set_epoch_deadline(CALL_DEADLINE_TICKS);
        let r = match msg {
            ToPlugin::Event(e) => guest.call_on_event(&mut store, &e).map_err(|e| (explain("while handling an event", &e), e)),
            ToPlugin::UiAction(a) => guest.call_on_ui_action(&mut store, &a).map_err(|e| (explain("after a button or toggle", &e), e)),
            ToPlugin::Stop => {
                let _ = guest.call_shutdown(&mut store);
                break;
            }
        };
        if let Err((short, full)) = r {
            warn!(id, "plugin call failed: {full:?}");
            return fail(short);
        }
    }
    let _ = to_engine.send(PluginMsg::Stopped { id });
}

