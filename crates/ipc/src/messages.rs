use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Who is on the other end of a connection to the engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// The ui process (Tauri). Stays connected while it runs.
    Ui,
    /// A second launch of the app. Sends one request and disconnects.
    Launcher,
}

/// Messages to the engine, from the ui process or a launcher.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UiToEngine {
    /// First message on every connection.
    Hello { role: Role, protocol_version: u32, pid: u32 },
    /// Ask for a `State` message.
    GetState,
    /// Launcher: open (or focus) the main window.
    OpenMainWindow,
    /// The main window is visible and its page has painted.
    WindowShown { cold: bool },
    SetModuleEnabled { id: String, enabled: bool },
    UpdateSettings { patch: SettingsPatch },
    /// Quit the whole app (engine and ui).
    Quit,
}

/// Messages from the engine to the ui process (and replies to launchers).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EngineToUi {
    /// Reply to `Hello`.
    Welcome { protocol_version: u32, engine_pid: u32 },
    /// Refused, with a reason. The engine closes the connection after this.
    Rejected { reason: String },
    /// Show (creating if needed) and focus the main window.
    ShowMainWindow,
    /// Create the main window hidden, so a later `ShowMainWindow` is fast ("keep UI ready").
    PreloadMainWindow,
    /// Full app state for the main window. Sent on connect and after every change.
    State(AppState),
    /// An error to show to the user.
    Error { context: String, message: String },
    /// Exit the ui process now.
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppState {
    pub engine: EngineInfo,
    pub settings: SettingsView,
    pub modules: Vec<ModuleInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineInfo {
    pub version: String,
    pub pid: u32,
    pub platform: String,
}

/// Settings as the ui may see them. Never contains credentials.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettingsView {
    pub client_id: Uuid,
    pub ha_url: Option<String>,
    pub desktop_name: String,
    pub start_with_os: bool,
    pub keep_ui_ready: bool,
}

/// Partial settings update from the ui. `None` fields are left unchanged.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SettingsPatch {
    pub ha_url: Option<String>,
    pub desktop_name: Option<String>,
    pub start_with_os: Option<bool>,
    pub keep_ui_ready: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModuleInfo {
    pub id: String,
    pub name: String,
    pub description: String,
    pub enabled: bool,
    /// Extra module-specific values for the ui (kept loose so modules can grow).
    #[serde(default)]
    pub details: BTreeMap<String, String>,
}
