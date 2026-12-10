//! The notifications module's side of the engine: deciding, native toasts, the custom popup.

use std::collections::{HashMap, VecDeque};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{Local, Utc};
use ha_client::Notification;
use ipc::{EngineToUi, NotificationStyle, NotificationsPatch, NotificationsView, PauseChoice, PopupItem, PopupView, RecentNotification};
use module_notifications::{Decision, NotificationsModule, Pause, clean_text, native};
use serde_json::json;
use tracing::{info, warn};

use super::{Engine, Event};
use crate::metrics;

const RECENT_MAX: usize = 20;
/// The popup keeps at most this many notifications (oldest dropped).
const POPUP_MAX: usize = 20;
const TITLE_MAX: usize = 200;
const MESSAGE_MAX: usize = 4000;
const DEFAULT_TITLE: &str = "Home Assistant";

pub struct NotifyState {
    pub module: NotificationsModule,
    pub recent: VecDeque<RecentNotification>,
    pub popup: Vec<PopupItem>,
    /// Popup items not yet reported visible: id -> (received, ui process had to start).
    pub popup_pending: HashMap<String, (SystemTime, bool)>,
}

impl NotifyState {
    pub fn new() -> Self {
        Self {
            module: NotificationsModule::new(),
            recent: VecDeque::new(),
            popup: Vec::new(),
            popup_pending: HashMap::new(),
        }
    }
}

fn ts_ms(t: SystemTime) -> u128 {
    t.duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

fn local_time(t: SystemTime) -> String {
    chrono::DateTime::<Local>::from(t).format("%H:%M:%S").to_string()
}

impl Engine {
    pub(super) fn notifications_view(&self) -> NotificationsView {
        let s = &self.settings.current.notifications;
        NotificationsView {
            style: s.style,
            popup_take_focus: s.popup_take_focus,
            popup_always_on_top: s.popup_always_on_top,
            popup_seconds: s.popup_seconds,
            paused: s.paused.as_ref().filter(|p| p.is_active(Utc::now())).map(Pause::describe),
            recent: self.notify.recent.iter().cloned().collect(),
        }
    }

    /// A notification from HA (`from_ha`) or a local test.
    pub(super) fn on_notification(&mut self, n: Notification, received_at: SystemTime, from_ha: bool) {
        let mut settings = self.settings.current.notifications.clone();
        let decision = self.notify.module.decide(&n.notification_id, &mut settings, Utc::now());
        if settings != self.settings.current.notifications {
            self.settings.current.notifications = settings;
            self.save_settings();
        }
        let title = clean_text(n.title.as_deref().filter(|t| !t.trim().is_empty()).unwrap_or(DEFAULT_TITLE), TITLE_MAX);
        let message = clean_text(&n.message, MESSAGE_MAX);
        let outcome = match decision {
            Decision::Duplicate => return,
            Decision::Paused => "paused".to_string(),
            Decision::Show(NotificationStyle::Native) => {
                self.show_native(n.notification_id.clone(), title.clone(), message.clone(), received_at, from_ha);
                "native".to_string()
            }
            Decision::Show(NotificationStyle::Custom) => {
                self.add_to_popup(n.notification_id.clone(), title.clone(), message.clone(), received_at);
                "custom".to_string()
            }
        };
        info!(id = %n.notification_id, outcome, "notification");
        self.notify.recent.push_front(RecentNotification {
            id: n.notification_id,
            received: local_time(received_at),
            title: Some(title),
            message,
            outcome,
        });
        self.notify.recent.truncate(RECENT_MAX);
    }

    pub(super) fn test_notification(&mut self) {
        let n = Notification {
            notification_id: format!("test-{}", uuid::Uuid::new_v4()),
            timestamp: Utc::now().to_rfc3339(),
            title: Some("Test notification".into()),
            message: "This is how notifications from Home Assistant will look.".into(),
            data: json!({}),
        };
        self.on_notification(n, SystemTime::now(), false);
        self.broadcast_state();
    }

    fn show_native(&self, id: String, title: String, message: String, received_at: SystemTime, from_ha: bool) {
        let events = self.events.clone();
        tokio::task::spawn_blocking(move || {
            let result = native::show(&title, &message);
            let _ = events.send(Event::NativeShown { id, received_at, shown_at: SystemTime::now(), result, from_ha });
        });
    }

    /// App messages (for example "signed out") as a native notification, whatever the style.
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
            Ok(()) => {
                let ms = shown_at.duration_since(received_at).unwrap_or_default().as_secs_f64() * 1000.0;
                if from_ha {
                    metrics::record(
                        &self.paths.metrics_file(),
                        "notification_native",
                        ms,
                        json!({ "id": id, "received_ts_ms": ts_ms(received_at), "shown_ts_ms": ts_ms(shown_at) }),
                    );
                }
            }
            Err(e) => {
                warn!(id, "native notification failed: {e}");
                if let Some(r) = self.notify.recent.iter_mut().find(|r| r.id == id) {
                    r.outcome = format!("error: {e}");
                }
                self.broadcast_state();
            }
        }
    }

    fn add_to_popup(&mut self, id: String, title: String, message: String, received_at: SystemTime) {
        let process_cold = !self.native_popup && self.ui.is_none();
        self.notify.popup.push(PopupItem { id: id.clone(), title: Some(title), message, received: local_time(received_at) });
        if self.notify.popup.len() > POPUP_MAX {
            let removed = self.notify.popup.remove(0);
            self.notify.popup_pending.remove(&removed.id);
        }
        self.notify.popup_pending.insert(id.clone(), (received_at, process_cold));
        let seconds = self.settings.current.notifications.popup_seconds;
        if seconds > 0 {
            let events = self.events.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(seconds.into())).await;
                let _ = events.send(Event::PopupExpired(id));
            });
        }
        self.push_popup();
    }

    pub(super) fn popup_view(&self) -> PopupView {
        let s = &self.settings.current.notifications;
        PopupView {
            items: self.notify.popup.clone(),
            take_focus: s.popup_take_focus,
            always_on_top: s.popup_always_on_top,
            theme: self.settings.current.theme,
        }
    }

    /// Sends the popup to the native popup (option B), or to the ui process (option A fallback).
    pub(super) fn push_popup(&mut self) {
        if self.native_popup {
            let s = &self.settings.current.notifications;
            let dark = match self.settings.current.theme {
                ipc::Theme::Dark => true,
                ipc::Theme::Light => false,
                ipc::Theme::System => native::system_prefers_dark(),
            };
            let content = module_notifications::popup::PopupContent {
                items: self.notify.popup.clone(),
                take_focus: s.popup_take_focus,
                always_on_top: s.popup_always_on_top,
                dark,
            };
            let events = self.events.clone();
            module_notifications::popup::show(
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
            if let Some((received_at, process_cold)) = self.notify.popup_pending.remove(&id) {
                if id.starts_with("test-") {
                    continue;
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
                        "keep_ui_ready": self.settings.current.keep_ui_ready,
                        "received_ts_ms": ts_ms(received_at),
                        "shown_ts_ms": ts_ms(now),
                    }),
                );
            }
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

    pub(super) fn update_notifications(&mut self, patch: NotificationsPatch) {
        let s = &mut self.settings.current.notifications;
        if let Some(v) = patch.style {
            s.style = v;
        }
        if let Some(v) = patch.popup_take_focus {
            s.popup_take_focus = v;
        }
        if let Some(v) = patch.popup_always_on_top {
            s.popup_always_on_top = v;
        }
        if let Some(v) = patch.popup_seconds {
            s.popup_seconds = v.min(module_notifications::POPUP_SECONDS_MAX);
        }
        self.save_settings();
        self.broadcast_state();
    }

    pub(super) fn pause_notifications(&mut self, choice: Option<PauseChoice>) {
        let pause = choice.map(|c| Pause::from_choice(c, Local::now()));
        if let Some(Pause::Until { until }) = &pause {
            // Refresh the ui when the pause ends.
            let events = self.events.clone();
            let wait = (*until - Utc::now()).to_std().unwrap_or_default();
            tokio::spawn(async move {
                tokio::time::sleep(wait + std::time::Duration::from_secs(1)).await;
                let _ = events.send(Event::Refresh);
            });
        }
        info!(?pause, "notifications pause changed");
        self.settings.current.notifications.paused = pause;
        self.save_settings();
        self.broadcast_state();
    }
}
