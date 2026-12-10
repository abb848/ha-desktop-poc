//! Built-in modules implement the plugin interface natively (design 8.1): the same calls and the
//! same types, generated from `wit/plugin.wit`, without Wasm. The engine drives native modules
//! and Wasm plugins the same way.

use crate::{EntityState, HostError, LogLevel, Page, PluginEvent, PluginInfo, UiAction};

/// The `host` interface of `wit/plugin.wit`, for native modules.
pub trait HostApi {
    fn log(&mut self, level: LogLevel, message: String);
    fn get_state(&mut self, entity_id: String) -> Result<EntityState, HostError>;
    fn call_service(&mut self, domain: String, service: String, target: Option<String>, data_json: String) -> Result<(), HostError>;
    fn show_notification(&mut self, title: String, message: String) -> Result<(), HostError>;
    fn set_page(&mut self, page: Page) -> Result<(), HostError>;
    fn storage_get(&mut self, key: String) -> Option<String>;
    fn storage_set(&mut self, key: String, value: String);
}

/// The `guest` interface of `wit/plugin.wit`, for native modules.
pub trait NativePlugin {
    fn describe(&mut self) -> PluginInfo;
    fn init(&mut self, host: &mut dyn HostApi, settings: Vec<(String, String)>) -> Result<(), String>;
    fn on_event(&mut self, host: &mut dyn HostApi, event: PluginEvent);
    fn on_ui_action(&mut self, host: &mut dyn HostApi, action: UiAction);
    fn shutdown(&mut self, host: &mut dyn HostApi);
}
