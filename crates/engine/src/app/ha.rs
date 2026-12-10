//! Sign-in and the Home Assistant connection.

use std::time::Duration;

use ha_client::{BrowserSignIn, Credentials, Event as HaEvent, SignedOutReason};
use ipc::{EngineToUi, HaStatus, HaView};
use tokio::sync::mpsc;
use tracing::{error, info, warn};

use super::{ConnId, Engine, Event};

/// How long browser sign-in waits for the user.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// After a problem retrying won't fix (for example the integration is missing), try again this late.
const FATAL_RETRY: Duration = Duration::from_secs(5 * 60);
/// Set to skip opening the browser at sign-in (automated tests open the URL themselves).
const NO_BROWSER_ENV: &str = "HA_DESKTOP_POC_NO_BROWSER";

pub struct HaState {
    pub creds: Option<Credentials>,
    /// The running connection task and its generation (stale events are ignored).
    pub handle: Option<(u64, ha_client::Handle)>,
    pub generation: u64,
    pub sign_in: Option<tokio::task::JoinHandle<()>>,
    /// Credentials were just entered and have not connected yet: a rejection means
    /// "wrong sign-in", not "signed out from HA".
    pub unproven: bool,
    pub view: HaView,
}

impl HaState {
    pub fn new(creds: Option<Credentials>) -> Self {
        Self {
            creds,
            handle: None,
            generation: 0,
            sign_in: None,
            unproven: false,
            view: HaView {
                status: HaStatus::NotConfigured,
                detail: None,
                method: None,
                ha_version: None,
                device_name: None,
                notify_entity: None,
                sign_in_url: None,
            },
        }
    }
}

impl Engine {
    /// Status to show when no connection is running.
    fn set_idle_status(&mut self, status: Option<HaStatus>, detail: Option<String>) {
        let v = &mut self.ha.view;
        v.status = status.unwrap_or(if self.settings.current.ha_url.is_none() {
            HaStatus::NotConfigured
        } else if self.ha.creds.is_none() {
            HaStatus::SignedOut
        } else {
            HaStatus::Disconnected
        });
        v.detail = detail;
        v.method = self.ha.creds.as_ref().map(|c| c.method().to_string());
        v.ha_version = None;
        v.notify_entity = None;
        if v.status != HaStatus::SigningIn {
            v.sign_in_url = None;
        }
    }

    /// (Re)starts the connection if there is an address and a login. Stops it otherwise.
    pub(super) fn restart_ha(&mut self) {
        self.ha.handle = None; // dropping the handle stops the old task
        self.ha.generation += 1;
        let (Some(url), Some(creds)) = (self.settings.current.ha_url.clone(), self.ha.creds.clone()) else {
            if self.ha.sign_in.is_none() {
                self.set_idle_status(None, None);
            }
            return;
        };
        let config = ha_client::Config {
            base_url: url,
            credentials: creds,
            client_id: self.settings.current.client_id.to_string(),
            name: self.settings.current.desktop_name.clone(),
            platform: std::env::consts::OS.to_string(),
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            subscribe_notifications: self.plugins.wants_notifications(),
            subscribe_states: self.plugins.wants_states(),
        };
        self.ha_states_subscribed = config.subscribe_states;
        self.ha_notifications_subscribed = config.subscribe_notifications;
        let (tx, mut rx) = mpsc::unbounded_channel();
        let handle = ha_client::spawn(config, tx);
        let generation = self.ha.generation;
        let events = self.events.clone();
        tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                if events.send(Event::Ha { generation, ev }).is_err() {
                    break;
                }
            }
        });
        self.ha.handle = Some((generation, handle));
        self.set_idle_status(Some(HaStatus::Connecting), None);
    }

    pub(super) fn on_ha_event(&mut self, generation: u64, ev: HaEvent) {
        if self.ha.handle.as_ref().map(|h| h.0) != Some(generation) {
            return;
        }
        match ev {
            HaEvent::Connecting { attempt } => {
                if self.ha.view.status != HaStatus::Disconnected || attempt == 0 {
                    self.set_idle_status(Some(HaStatus::Connecting), None);
                }
            }
            HaEvent::Connected { ha_version, registration } => {
                self.ha.unproven = false;
                let v = &mut self.ha.view;
                v.status = HaStatus::Connected;
                v.detail = None;
                v.ha_version = Some(ha_version);
                v.device_name = Some(registration.name);
                v.notify_entity = registration.entity_ids.get("notify").cloned();
            }
            HaEvent::States(states) => {
                self.on_ha_states(states);
                return;
            }
            HaEvent::StateChanged(data) => {
                // Frequent: no state broadcast here (plugins update their pages themselves).
                self.on_ha_state_changed(data);
                return;
            }
            HaEvent::Disconnected { error, retry_in } => {
                let detail = format!("{error}. Trying again in {} s.", retry_in.as_secs().max(1));
                self.set_idle_status(Some(HaStatus::Disconnected), Some(detail));
            }
            HaEvent::SignedOut(SignedOutReason::Rejected(reason)) => {
                self.ha.handle = None;
                if let Err(e) = self.creds_store.delete() {
                    error!("deleting the saved login failed: {e}");
                }
                self.ha.creds = None;
                if std::mem::take(&mut self.ha.unproven) {
                    let detail = format!("Home Assistant rejected the sign-in ({reason}).");
                    self.set_idle_status(Some(HaStatus::SignedOut), Some(detail));
                } else {
                    warn!(reason, "this desktop was signed out from Home Assistant");
                    self.set_idle_status(
                        Some(HaStatus::SignedOutByHa),
                        Some("This desktop was signed out from Home Assistant.".into()),
                    );
                    self.show_native_info("This desktop was signed out from Home Assistant. Open HA Desktop to sign in again.");
                }
            }
            HaEvent::Fatal(message) => {
                self.ha.handle = None;
                self.set_idle_status(Some(HaStatus::Error), Some(message));
                let events = self.events.clone();
                let generation = self.ha.generation;
                tokio::spawn(async move {
                    tokio::time::sleep(FATAL_RETRY).await;
                    let _ = events.send(Event::RetryHa { generation });
                });
            }
            HaEvent::Notification { notification, received_at } => {
                if let Some((_, h)) = &self.ha.handle {
                    // Ack everything, including duplicates and paused ones (PROTOCOL.md).
                    h.ack(&notification.notification_id);
                }
                self.on_notification(notification, received_at, true);
            }
        }
        self.broadcast_state();
    }

    pub(super) fn retry_ha(&mut self, generation: u64) {
        if self.ha.generation == generation && self.ha.handle.is_none() && self.ha.creds.is_some() {
            self.restart_ha();
            self.broadcast_state();
        }
    }

    pub(super) fn sign_in_browser(&mut self, conn: ConnId) {
        let Some(url) = self.settings.current.ha_url.clone() else {
            return self.send_error(conn, "sign-in", "Enter and save the Home Assistant address first.");
        };
        if let Some(t) = self.ha.sign_in.take() {
            t.abort();
        }
        let events = self.events.clone();
        self.ha.sign_in = Some(tokio::spawn(async move {
            let result = async {
                let flow = BrowserSignIn::start(&url).await.map_err(|e| format!("Could not start sign-in: {e}"))?;
                let target = flow.authorize_url.clone();
                let _ = events.send(Event::SignInUrl(target.clone()));
                // Tests complete the sign-in themselves instead of opening a browser.
                if std::env::var_os(NO_BROWSER_ENV).is_none() {
                    tokio::task::spawn_blocking(move || open::that_detached(target))
                        .await
                        .map_err(|e| e.to_string())?
                        .map_err(|e| format!("Could not open the browser: {e}"))?;
                }
                flow.finish(SIGN_IN_TIMEOUT).await
            }
            .await;
            let _ = events.send(Event::SignInDone(result));
        }));
        info!("browser sign-in started");
        self.set_idle_status(Some(HaStatus::SigningIn), Some("Finish signing in in your browser.".into()));
        self.broadcast_state();
    }

    pub(super) fn sign_in_token(&mut self, conn: ConnId, token: String) {
        let token = token.trim().to_string();
        if token.is_empty() || token.len() > 4096 || token.chars().any(char::is_whitespace) {
            return self.send_error(conn, "sign-in", "That doesn't look like a long-lived access token.");
        }
        if self.settings.current.ha_url.is_none() {
            return self.send_error(conn, "sign-in", "Enter and save the Home Assistant address first.");
        }
        self.cancel_sign_in();
        self.adopt_credentials(Credentials::LongLived { token });
    }

    pub(super) fn cancel_sign_in(&mut self) {
        if let Some(t) = self.ha.sign_in.take() {
            t.abort();
            self.set_idle_status(None, None);
            self.broadcast_state();
        }
    }

    pub(super) fn on_sign_in_done(&mut self, result: Result<Credentials, String>) {
        self.ha.sign_in = None;
        match result {
            Ok(creds) => {
                info!("browser sign-in finished");
                self.adopt_credentials(creds);
            }
            Err(message) => {
                warn!("browser sign-in failed: {message}");
                self.set_idle_status(Some(HaStatus::SignedOut), Some(message));
                self.broadcast_state();
            }
        }
    }

    fn adopt_credentials(&mut self, creds: Credentials) {
        if let Some(old) = self.ha.creds.take() {
            self.revoke_in_background(old);
        }
        if let Err(e) = self.creds_store.save(&creds) {
            error!("saving the login failed: {e}");
        }
        self.ha.creds = Some(creds);
        self.ha.unproven = true;
        self.restart_ha();
        self.broadcast_state();
    }

    pub(super) fn sign_out(&mut self, detail: Option<String>) {
        self.cancel_sign_in();
        if let Some(old) = self.ha.creds.take() {
            self.revoke_in_background(old);
        }
        if let Err(e) = self.creds_store.delete() {
            error!("deleting the saved login failed: {e}");
        }
        info!("signed out");
        self.restart_ha();
        self.set_idle_status(None, detail);
        self.broadcast_state();
    }

    /// Deletes a browser login's refresh token in HA (best effort).
    fn revoke_in_background(&self, creds: Credentials) {
        if let Some(url) = self.settings.current.ha_url.clone() {
            tokio::spawn(async move { ha_client::auth::revoke(&url, &creds).await });
        }
    }

    pub(super) fn send_error(&self, conn: ConnId, context: &str, message: &str) {
        self.send(conn, EngineToUi::Error { context: context.into(), message: message.into() });
    }
}
