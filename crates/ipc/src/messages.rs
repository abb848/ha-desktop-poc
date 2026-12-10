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
    /// The main window is visible and its page has rendered.
    WindowShown { cold: bool },
    SetModuleEnabled { id: String, enabled: bool },
    UpdateSettings { patch: SettingsPatch },
    /// Start browser sign-in at the configured HA address.
    SignInBrowser,
    /// Use a pasted long-lived access token.
    SignInToken { token: String },
    CancelSignIn,
    SignOut,
    UpdateNotifications { patch: NotificationsPatch },
    PauseNotifications { pause: PauseChoice },
    ResumeNotifications,
    /// Show a local test notification in the current style (no HA involved).
    TestNotification,
    /// The custom popup shows these notifications (rendered and visible).
    PopupShown { ids: Vec<String>, cold: bool },
    /// The HA UI module's page finished loading the HA frontend, `ms` after the main window
    /// was asked to open (or after the page was first shown, if the window was already open).
    HaUiLoaded { ms: f64, window_cold: bool },
    /// A button was pressed or a toggle changed on a plugin page.
    PluginUiAction { plugin: String, page: String, widget: String, toggled: Option<bool> },
    PluginSetEnabled { plugin: String, enabled: bool },
    /// Approve all the permissions the plugin asks for.
    PluginApprove { plugin: String },
    PluginRevoke { plugin: String, permission: String },
    PluginSaveSettings { plugin: String, values: BTreeMap<String, String> },
    PluginRemove { plugin: String },
    /// Fetch the plugin manifest of a GitHub repo.
    PluginFetchRepo { url: String },
    /// Install a plugin from the fetched repo. Sent after the user approved its permissions.
    PluginInstall { plugin: String },
    DismissPopupItem { id: String },
    ClearPopup,
    /// Quit the whole app (engine and ui).
    Quit,
}

/// Messages from the engine to the ui process (and replies to launchers).
// `State` is much larger than the other variants; messages are sent one at a time, so that's fine.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EngineToUi {
    /// Reply to `Hello`.
    Welcome { protocol_version: u32, engine_pid: u32 },
    /// Refused, with a reason. The engine closes the connection after this.
    Rejected { reason: String },
    /// Show (creating if needed) and focus the main window.
    ShowMainWindow,
    /// Create windows hidden, so showing them later is fast ("keep UI ready").
    PreloadWindows,
    /// Full app state for the main window. Sent on connect and after every change.
    State(AppState),
    /// The custom popup's content. An empty list closes (or hides) the popup.
    Popup(PopupView),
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
    pub ha: HaView,
    pub notifications: NotificationsView,
    pub plugins: Vec<PluginView>,
    /// Entity ids known from HA (only while plugins are installed), for settings pickers.
    pub entity_ids: Vec<String>,
    pub plugin_repo: Option<RepoView>,
    pub plugin_install: Option<InstallView>,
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
    pub theme: Theme,
}

/// Colour scheme of the app's windows. `System` follows the OS setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

/// Partial settings update from the ui. `None` fields are left unchanged.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SettingsPatch {
    pub ha_url: Option<String>,
    pub desktop_name: Option<String>,
    pub start_with_os: Option<bool>,
    pub keep_ui_ready: Option<bool>,
    pub theme: Option<Theme>,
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

/// Connection and sign-in state, for the settings page. Never contains credentials.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HaView {
    pub status: HaStatus,
    /// Plain-text detail for the status (error message, retry time...).
    pub detail: Option<String>,
    /// "browser" or "token" when signed in.
    pub method: Option<String>,
    pub ha_version: Option<String>,
    /// Device name in HA, and the entity id to send notifications to.
    pub device_name: Option<String>,
    pub notify_entity: Option<String>,
    /// While browser sign-in runs: the sign-in page, in case the browser didn't open.
    pub sign_in_url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HaStatus {
    /// No HA address set.
    NotConfigured,
    SignedOut,
    /// HA rejected the saved login: "This desktop was signed out from Home Assistant".
    SignedOutByHa,
    SigningIn,
    Connecting,
    Connected,
    Disconnected,
    /// Stopped because of a problem retrying won't fix.
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum NotificationStyle {
    #[default]
    Native,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PauseChoice {
    OneHour,
    UntilTomorrow,
    UntilResumed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationsView {
    pub style: NotificationStyle,
    pub popup_take_focus: bool,
    pub popup_always_on_top: bool,
    /// Seconds each popup notification stays; 0 = until closed.
    pub popup_seconds: u32,
    /// None: not paused. Otherwise a plain-text description ("until 17:45", "until resumed").
    pub paused: Option<String>,
    /// Most recent first, received while the engine runs.
    pub recent: Vec<RecentNotification>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NotificationsPatch {
    pub style: Option<NotificationStyle>,
    pub popup_take_focus: Option<bool>,
    pub popup_always_on_top: Option<bool>,
    pub popup_seconds: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecentNotification {
    pub id: String,
    /// Local time, for display.
    pub received: String,
    pub title: Option<String>,
    pub message: String,
    /// What happened: "native", "custom", "paused", "error: ...".
    pub outcome: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PopupView {
    pub items: Vec<PopupItem>,
    pub take_focus: bool,
    pub always_on_top: bool,
    pub theme: Theme,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PopupItem {
    pub id: String,
    pub title: Option<String>,
    pub message: String,
    /// Local time, for display.
    pub received: String,
}

// ---- plugins ----

/// A plugin (or its approval request) as the plugin manager shows it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginView {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    /// Where it was installed from (repo URL), if known.
    pub source: Option<String>,
    pub status: PluginStatus,
    /// Why it failed, in plain text.
    pub error: Option<String>,
    pub permissions: Vec<PermissionView>,
    pub settings: Vec<SettingView>,
    pub pages: Vec<PluginPage>,
    /// Most recent last.
    pub log: Vec<String>,
    /// Time from start to ready, last start.
    pub load_ms: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginStatus {
    Starting,
    Running,
    Disabled,
    Failed,
    /// A permission was revoked or not yet approved; the plugin stays off until approved.
    NeedsApproval,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionView {
    pub raw: String,
    /// Plain words.
    pub text: String,
    pub granted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettingView {
    pub key: String,
    pub label: String,
    /// "text" or "entity".
    pub kind: String,
    /// For "entity": allowed domains (empty: any).
    pub domains: Vec<String>,
    pub value: String,
}

/// A page described by a plugin, drawn by the ui with its own components.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginPage {
    pub id: String,
    pub title: String,
    pub widgets: Vec<PluginWidget>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PluginWidget {
    Heading { text: String },
    Text { text: String },
    Note { text: String },
    Value { label: String, value: String },
    Toggle { id: String, label: String, on: bool, enabled: bool },
    Button { id: String, label: String, enabled: bool },
    List { items: Vec<String> },
}

/// A GitHub repo fetched in the plugin manager, with the plugins its manifest lists.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoView {
    pub url: String,
    /// Fetching the manifest.
    pub busy: bool,
    pub error: Option<String>,
    pub plugins: Vec<RepoPluginView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoPluginView {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub permissions: Vec<PermissionView>,
    /// Version already installed, if any.
    pub installed_version: Option<String>,
    /// Why it can't be installed (invalid manifest entry), if so.
    pub problem: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallPhase {
    Downloading,
    Verifying,
    Installing,
    Done,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallView {
    pub id: String,
    pub name: String,
    pub phase: InstallPhase,
    pub received: u64,
    pub total: Option<u64>,
    pub error: Option<String>,
}
