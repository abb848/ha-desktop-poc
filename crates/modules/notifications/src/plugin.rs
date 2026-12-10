//! The notifications module on the plugin interface (design 8.1, phase 4).
//!
//! The engine drives it like a plugin: `init` with its settings, `on-event` with each desktop
//! notification. The module applies its policy (de-duplication, pause) and asks the host to show
//! what should be shown with `show-notification`, the same call plugins use. Showing (toast or
//! popup, per the style setting) is a host service. Notifications that plugins ask to show are
//! routed through this module too, so pause applies to them.

use chrono::Utc;
use plugin_host::native::{HostApi, NativePlugin};
use plugin_host::{LogLevel, PluginEvent, PluginInfo, UiAction};

use crate::{Decision, NotificationSettings, NotificationsModule, clean_text};

const TITLE_MAX: usize = 200;
const MESSAGE_MAX: usize = 4000;
const DEFAULT_TITLE: &str = "Home Assistant";
/// The single setting key: the module's settings as JSON.
pub const SETTINGS_KEY: &str = "settings";

/// The built-in notifications module as a native plugin.
#[derive(Default)]
pub struct NotificationsPlugin {
    policy: NotificationsModule,
    settings: NotificationSettings,
}

impl NativePlugin for NotificationsPlugin {
    fn describe(&mut self) -> PluginInfo {
        // Its settings page is built into the main window.
        PluginInfo { settings: Vec::new() }
    }

    fn init(&mut self, _host: &mut dyn HostApi, settings: Vec<(String, String)>) -> Result<(), String> {
        for (k, v) in settings {
            if k == SETTINGS_KEY {
                self.settings = serde_json::from_str(&v).map_err(|e| format!("bad settings: {e}"))?;
            }
        }
        Ok(())
    }

    fn on_event(&mut self, host: &mut dyn HostApi, event: PluginEvent) {
        let PluginEvent::Notification(n) = event else { return };
        match self.policy.decide(&n.id, &mut self.settings, Utc::now()) {
            Decision::Duplicate => {}
            Decision::Paused => host.log(LogLevel::Info, format!("paused: {}", n.id)),
            Decision::Show(_) => {
                let title = clean_text(n.title.as_deref().filter(|t| !t.trim().is_empty()).unwrap_or(DEFAULT_TITLE), TITLE_MAX);
                let message = clean_text(&n.message, MESSAGE_MAX);
                if let Err(e) = host.show_notification(title, message) {
                    host.log(LogLevel::Warn, format!("showing {} failed: {e:?}", n.id));
                }
            }
        }
    }

    fn on_ui_action(&mut self, _host: &mut dyn HostApi, _action: UiAction) {}

    fn shutdown(&mut self, _host: &mut dyn HostApi) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use plugin_host::{DesktopNotification, EntityState, HostError, Page};

    #[derive(Default)]
    struct Recorder {
        shown: Vec<(String, String)>,
        logs: Vec<String>,
    }

    impl HostApi for Recorder {
        fn log(&mut self, _l: LogLevel, m: String) {
            self.logs.push(m);
        }
        fn get_state(&mut self, _e: String) -> Result<EntityState, HostError> {
            Err(HostError::PermissionDenied("none".into()))
        }
        fn call_service(&mut self, _d: String, _s: String, _t: Option<String>, _j: String) -> Result<(), HostError> {
            Err(HostError::PermissionDenied("none".into()))
        }
        fn show_notification(&mut self, t: String, m: String) -> Result<(), HostError> {
            self.shown.push((t, m));
            Ok(())
        }
        fn set_page(&mut self, _p: Page) -> Result<(), HostError> {
            Ok(())
        }
        fn storage_get(&mut self, _k: String) -> Option<String> {
            None
        }
        fn storage_set(&mut self, _k: String, _v: String) {}
    }

    fn note(id: &str) -> PluginEvent {
        PluginEvent::Notification(DesktopNotification { id: id.into(), title: None, message: "Ding\u{7}".into() })
    }

    #[test]
    fn shows_once_and_respects_pause() {
        let mut m = NotificationsPlugin::default();
        let mut h = Recorder::default();
        m.init(&mut h, vec![]).unwrap();
        m.on_event(&mut h, note("a"));
        m.on_event(&mut h, note("a"));
        assert_eq!(h.shown, vec![("Home Assistant".to_string(), "Ding".to_string())]);

        let paused = NotificationSettings { paused: Some(crate::Pause::UntilResumed), ..Default::default() };
        m.init(&mut h, vec![(SETTINGS_KEY.into(), serde_json::to_string(&paused).unwrap())]).unwrap();
        m.on_event(&mut h, note("b"));
        assert_eq!(h.shown.len(), 1);
        assert_eq!(h.logs, vec!["paused: b".to_string()]);
    }
}
