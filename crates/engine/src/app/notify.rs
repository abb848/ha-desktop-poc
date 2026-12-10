//! Notifications in the engine:
//! - notifications from HA (and `show-notification` calls from plugins) go to the plugin that
//!   handles notifications (permission `notify.receive`), as `on-event(notification)`;
//! - the display service draws what a plugin asks for (permission `notify.display`): a native
//!   OS notification, or the custom popup (drawn natively; the ui process is only a fallback).
//!
//! Policy (de-duplication, pause, style, display time) lives in the notifications plugin.

use std::collections::{HashMap, VecDeque};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::Local;
use ha_client::Notification;
use ipc::{EngineToUi, PopupItem, PopupView};
use notify_display::{clean_text, native};
use plugin_host::{DesktopNotification, DisplayRequest, DisplayStyle, Permission, PluginEvent};
use serde_json::json;
use tracing::{debug, info, warn};

use super::{Engine, Event};
use crate::metrics;

/// The popup keeps at most this many notifications (oldest dropped).
const POPUP_MAX: usize = 20;
const TITLE_MAX: usize = 200;
const MESSAGE_MAX: usize = 4000;
/// How many receive times are kept for latency measurements.
const RECEIVED_MAX: usize = 200;

#[derive(Default)]
pub struct NotifyState {
    pub popup: Vec<PopupItem>,
    /// Popup options from the latest display request: (take focus, always on top).
    popup_opts: (bool, bool),
    /// Popup items not yet reported visible: id -> (received, ui process had to start).
    pub popup_pending: HashMap<String, (SystemTime, bool)>,
    /// When notifications from HA arrived, by id, to time them when a plugin displays them.
    received: HashMap<String, SystemTime>,
    received_order: VecDeque<String>,
}

fn ts_ms(t: SystemTime) -> u128 {
    t.duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

fn local_time(t: SystemTime) -> String {
    chrono::DateTime::<Local>::from(t).format("%H:%M:%S").to_string()
}

impl Engine {
    /// A notification for this desktop, from HA (`from_ha`) or a plugin's `show-notification`.
    /// Returns false when no plugin handles notifications.
    pub(super) fn on_notification(&mut self, n: Notification, received_at: SystemTime, from_ha: bool) -> bool {
        if from_ha {
            let st = &mut self.notify;
            if st.received.insert(n.notification_id.clone(), received_at).is_none() {
                st.received_order.push_back(n.notification_id.clone());
                while st.received_order.len() > RECEIVED_MAX {
                    if let Some(old) = st.received_order.pop_front() {
                        st.received.remove(&old);
                    }
                }
            }
        }
        let event = DesktopNotification { id: n.notification_id.clone(), title: n.title.clone(), message: n.message.clone() };
        let receivers = self.plugins_with(&Permission::NotifyReceive);
        for r in &receivers {
            if let Some(p) = self.running_plugin(r) {
                p.event(PluginEvent::Notification(event.clone()));
            }
        }
        if receivers.is_empty() {
            info!(id = %n.notification_id, "no plugin handles notifications; not shown");
        } else {
            debug!(id = %n.notification_id, "notification passed to {receivers:?}");
        }
        !receivers.is_empty()
    }

    /// The display service: shows a notification as a plugin asked.
    pub(super) fn display(&mut self, req: DisplayRequest) {
        let title = clean_text(req.title.trim(), TITLE_MAX);
        let title = if title.is_empty() { "Home Assistant".to_string() } else { title };
        let message = clean_text(&req.message, MESSAGE_MAX);
        let from_ha = self.notify.received.contains_key(&req.id);
        let received_at = self.notify.received.get(&req.id).copied().unwrap_or_else(SystemTime::now);
        info!(id = %req.id, style = ?req.style, "display");
        match req.style {
            DisplayStyle::Native => self.show_native(req.id, title, message, received_at, from_ha),
            DisplayStyle::Popup => {
                self.notify.popup_opts = (req.take_focus, req.always_on_top);
                self.add_to_popup(req.id, title, message, received_at, req.close_after_seconds);
            }
        }
    }

    fn show_native(&self, id: String, title: String, message: String, received_at: SystemTime, from_ha: bool) {
        let events = self.events.clone();
        tokio::task::spawn_blocking(move || {
            let result = native::show(&title, &message);
            let _ = events.send(Event::NativeShown { id, received_at, shown_at: SystemTime::now(), result, from_ha });
        });
    }

    /// App messages (for example "signed out") as a native notification.
    pub(super) fn show_native_info(&self, message: &str) {
        let message = message.to_string();
        tokio::task::spawn_blocking(move || {
            if let Err(e) = native::show("HA Desktop", &message) {
                warn!("native notification failed: {e}");
            }
        });
    }

    pub(super) fn on_native_shown(&mut self, id: String, received_at: SystemTime, shown_at: SystemTime, result: Result<(), String>, from_ha: bool) {
        match result {
            Ok(()) if from_ha => {
                let ms = shown_at.duration_since(received_at).unwrap_or_default().as_secs_f64() * 1000.0;
                metrics::record(
                    &self.paths.metrics_file(),
                    "notification_native",
                    ms,
                    json!({ "id": id, "received_ts_ms": ts_ms(received_at), "shown_ts_ms": ts_ms(shown_at) }),
                );
            }
            Ok(()) => {}
            Err(e) => warn!(id, "native notification failed: {e}"),
        }
    }

    fn add_to_popup(&mut self, id: String, title: String, message: String, received_at: SystemTime, close_after: u32) {
        let process_cold = !self.native_popup && self.ui.is_none();
        self.notify.popup.retain(|p| p.id != id);
        self.notify.popup.push(PopupItem { id: id.clone(), title: Some(title), message, received: local_time(received_at) });
        if self.notify.popup.len() > POPUP_MAX {
            let removed = self.notify.popup.remove(0);
            self.notify.popup_pending.remove(&removed.id);
        }
        self.notify.popup_pending.insert(id.clone(), (received_at, process_cold));
        if close_after > 0 {
            let events = self.events.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(close_after.min(3600).into())).await;
                let _ = events.send(Event::PopupExpired(id));
            });
        }
        self.push_popup();
    }

    pub(super) fn popup_view(&self) -> PopupView {
        PopupView {
            items: self.notify.popup.clone(),
            take_focus: self.notify.popup_opts.0,
            always_on_top: self.notify.popup_opts.1,
            theme: self.settings.current.theme,
        }
    }

    /// Sends the popup to the native popup, or to the ui process (fallback).
    pub(super) fn push_popup(&mut self) {
        if self.native_popup {
            let dark = match self.settings.current.theme {
                ipc::Theme::Dark => true,
                ipc::Theme::Light => false,
                ipc::Theme::System => native::system_prefers_dark(),
            };
            let content = notify_display::popup::PopupContent {
                items: self.notify.popup.clone(),
                take_focus: self.notify.popup_opts.0,
                always_on_top: self.notify.popup_opts.1,
                dark,
            };
            let events = self.events.clone();
            notify_display::popup::show(
                content,
                Box::new(move |ids, created| drop(events.send(Event::NativePopupShown { ids, created }))),
            );
            return;
        }
        if !self.send_ui(EngineToUi::Popup(self.popup_view())) && !self.notify.popup.is_empty() {
            self.ensure_ui(); // the popup is sent on hello
        }
    }

    pub(super) fn on_popup_shown(&mut self, ids: Vec<String>, window_cold: bool) {
        let now = SystemTime::now();
        for id in ids {
            let Some((received_at, process_cold)) = self.notify.popup_pending.remove(&id) else { continue };
            if !self.notify.received.contains_key(&id) {
                continue; // not from HA (a test or a plugin): nothing to time
            }
            let ms = now.duration_since(received_at).unwrap_or_default().as_secs_f64() * 1000.0;
            metrics::record(
                &self.paths.metrics_file(),
                "notification_custom",
                ms,
                json!({
                    "id": id,
                    "renderer": if self.native_popup { "native" } else { "webview" },
                    "ui_process_cold": process_cold,
                    "window_cold": window_cold,
                    "received_ts_ms": ts_ms(received_at),
                    "shown_ts_ms": ts_ms(now),
                }),
            );
        }
    }

    pub(super) fn dismiss_popup_item(&mut self, id: &str) {
        if !self.notify.popup.iter().any(|p| p.id == id) {
            return;
        }
        self.notify.popup.retain(|p| p.id != id);
        self.notify.popup_pending.remove(id);
        self.push_popup();
    }

    pub(super) fn clear_popup(&mut self) {
        self.notify.popup.clear();
        self.notify.popup_pending.clear();
        self.push_popup();
    }
}
