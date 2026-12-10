//! Wasm plugin host: runs plugins (WebAssembly components implementing `wit/plugin.wit`) in
//! wasmtime, each on its own thread, with every host call checked against granted permissions.
//!
//! Sandbox: no files, no network, no environment, no console; WASI is provided only because
//! components built from Python need its basic interfaces. Limits: 256 MB of memory, and each
//! call into a plugin must finish within 10 s. A plugin that traps, errors or overruns is
//! reported as failed and stopped; the engine and other plugins keep running.

pub mod permissions;
mod wasm;

use std::collections::BTreeMap;
use std::path::PathBuf;

pub use permissions::{Grants, Permission};
pub use wasm::{PluginRuntime, RunningPlugin};

/// Generated from `wit/plugin.wit`, shared by the Wasm host and native modules.
pub mod bindings {
    wasmtime::component::bindgen!({
        world: "plugin",
        path: "../../wit",
    });
}

pub use bindings::ha_desktop::plugin::types::{
    Button, ChoiceField, DesktopNotification, DisplayRequest, DisplayStyle, EntityState, Error as HostError,
    Event as PluginEvent, LogLevel, NumberField, Page, PluginInfo, SettingField, SettingKind, Toggle, TrayItem,
    UiAction, Widget,
};

/// The plugin API version this host implements (`api_version` in plugin manifests).
pub const API_VERSION: u32 = 2;

/// What the engine needs to start a plugin.
pub struct StartSpec {
    pub id: String,
    pub wasm: PathBuf,
    /// Compiled-code cache (written after the first start).
    pub cache: PathBuf,
    pub grants: Grants,
    pub settings: BTreeMap<String, String>,
    pub storage: PathBuf,
}

/// Requests from a plugin that need the engine (HA access, notifications, pages).
/// Permission checks are already done when the engine receives these.
#[derive(Debug)]
pub enum HostRequest {
    GetState(String),
    CallService { domain: String, service: String, target: Option<String>, data_json: String },
    ShowNotification { title: String, message: String },
    SetPage(ipc::PluginPage),
    Display(DisplayRequest),
    DisplayRemove(String),
    DisplayClear,
    SetTray(Vec<TrayItem>),
    SetTimer { id: String, after_ms: u32 },
}

#[derive(Debug)]
pub enum HostReply {
    State(EntityState),
    Done,
}

/// The engine answers a request on this channel (the plugin thread waits with a timeout).
pub type Reply = std::sync::mpsc::Sender<Result<HostReply, HostError>>;

/// Messages from plugin threads to the engine.
#[derive(Debug)]
pub enum PluginMsg {
    /// Loaded; its settings fields.
    Described { id: String, info: PluginInfo },
    Started { id: String, load_ms: f64 },
    Log { id: String, level: LogLevel, message: String },
    Request { id: String, req: HostRequest, reply: Reply },
    /// Trapped, errored, overran or failed to load. The plugin thread has ended.
    Failed { id: String, error: String },
    Stopped { id: String },
}

/// Converts a plugin page to the form the ui draws. Text is passed through as plain text.
pub fn page_to_ipc(p: &Page) -> ipc::PluginPage {
    use ipc::PluginWidget as W;
    let widgets = p
        .widgets
        .iter()
        .map(|w| match w {
            Widget::Heading(t) => W::Heading { text: t.clone() },
            Widget::Text(t) => W::Text { text: t.clone() },
            Widget::Note(t) => W::Note { text: t.clone() },
            Widget::Value((l, v)) => W::Value { label: l.clone(), value: v.clone() },
            Widget::Toggle(t) => W::Toggle { id: t.id.clone(), label: t.label.clone(), on: t.on, enabled: t.enabled },
            Widget::Button(b) => W::Button { id: b.id.clone(), label: b.label.clone(), enabled: b.enabled },
            Widget::Number(n) => W::Number {
                id: n.id.clone(),
                label: n.label.clone(),
                value: n.value,
                min: n.min,
                max: n.max,
                unit: n.unit.clone(),
            },
            Widget::Choice(c) => W::Choice {
                id: c.id.clone(),
                label: c.label.clone(),
                options: c.options.clone(),
                selected: c.selected.clone(),
            },
            Widget::List(items) => W::List { items: items.clone() },
        })
        .collect();
    ipc::PluginPage { id: p.id.clone(), title: p.title.clone(), widgets }
}
