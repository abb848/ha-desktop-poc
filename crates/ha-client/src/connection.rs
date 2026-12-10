//! The connection task. One task per signed-in engine; it owns the WebSocket and reconnects.

use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info, warn};

use crate::auth::{self, Credentials, HttpError};
use crate::backoff::Backoff;
use crate::protocol::{Notification, PROTOCOL_VERSION, Registration, is_signed_out_code};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REPLY_TIMEOUT: Duration = Duration::from_secs(15);
const PING_EVERY: Duration = Duration::from_secs(30);
const PONG_TIMEOUT: Duration = Duration::from_secs(10);
/// After a network change, a connection must answer a ping this fast or it is replaced.
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// How often the wake-from-sleep check runs, and how late a tick must be to count as a wake.
const WAKE_TICK: Duration = Duration::from_secs(2);
const WAKE_GAP: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub struct Config {
    /// `http://host:port`
    pub base_url: String,
    pub credentials: Credentials,
    /// The desktop's stable id towards the integration.
    pub client_id: String,
    pub name: String,
    pub platform: String,
    pub app_version: String,
    pub subscribe_notifications: bool,
    /// Load all entity states after connecting and follow state changes (for plugins).
    pub subscribe_states: bool,
}

#[derive(Debug, Clone)]
pub enum SignedOutReason {
    /// HA rejected the login (revoked, deleted, or the token is wrong).
    Rejected(String),
}

#[derive(Debug)]
pub enum Event {
    Connecting { attempt: u32 },
    Connected { ha_version: String, registration: Registration },
    Disconnected { error: String, retry_in: Duration },
    /// Credentials no longer work. The task has stopped.
    SignedOut(SignedOutReason),
    /// A problem retrying won't fix (for example the integration's protocol version).
    /// The task has stopped.
    Fatal(String),
    Notification { notification: Notification, received_at: SystemTime },
    /// All entity states (HA's state objects), sent after each (re)connect when `subscribe_states`.
    States(Vec<Value>),
    /// A `state_changed` event's `data` (`entity_id`, `new_state`, `old_state`).
    StateChanged(Value),
}

enum Command {
    Ack(String),
    Call(Value, oneshot::Sender<Result<Value, String>>),
    Reconnect,
    NetworkChanged,
}

/// Controls the connection task. Dropping the handle stops it.
#[derive(Clone)]
pub struct Handle {
    tx: mpsc::UnboundedSender<Command>,
}

impl Handle {
    pub fn ack(&self, notification_id: &str) {
        let _ = self.tx.send(Command::Ack(notification_id.to_string()));
    }

    /// Reconnect now (for example when the OS reports a network change).
    pub fn reconnect(&self) {
        let _ = self.tx.send(Command::Reconnect);
    }

    /// The OS reported a network change: check the connection at once (a ping that must be
    /// answered within 3 s), or retry now if currently disconnected. A working connection is kept.
    pub fn network_changed(&self) {
        let _ = self.tx.send(Command::NetworkChanged);
    }

    /// Sends a WebSocket command (without `id`) and waits for its result.
    pub async fn call(&self, msg: Value) -> Result<Value, String> {
        let (tx, rx) = oneshot::channel();
        self.tx.send(Command::Call(msg, tx)).map_err(|_| "not connected".to_string())?;
        rx.await.map_err(|_| "connection closed".to_string())?
    }
}

pub fn spawn(config: Config, events: mpsc::UnboundedSender<Event>) -> Handle {
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(run(config, rx, events));
    Handle { tx }
}

enum Outcome {
    /// The handle was dropped.
    Stop,
    SignedOut(SignedOutReason),
    Fatal(String),
    Retry { error: String, was_up: bool },
}

async fn run(config: Config, mut cmds: mpsc::UnboundedReceiver<Command>, events: mpsc::UnboundedSender<Event>) {
    let mut backoff = Backoff::new();
    loop {
        let _ = events.send(Event::Connecting { attempt: backoff.attempt() });
        match session(&config, &mut cmds, &events).await {
            Outcome::Stop => break,
            Outcome::SignedOut(r) => {
                warn!("signed out: {r:?}");
                let _ = events.send(Event::SignedOut(r));
                break;
            }
            Outcome::Fatal(m) => {
                warn!("connection stopped: {m}");
                let _ = events.send(Event::Fatal(m));
                break;
            }
            Outcome::Retry { error, was_up } => {
                if was_up {
                    backoff.reset();
                }
                let delay = backoff.next_delay();
                info!(%error, retry_in = ?delay, "disconnected from Home Assistant");
                let _ = events.send(Event::Disconnected { error, retry_in: delay });
                if !wait(delay, &mut cmds).await {
                    break;
                }
            }
        }
    }
    debug!("connection task ended");
}

/// Waits before reconnecting. Returns false if the handle was dropped.
/// Ends early on `reconnect()` or when the machine seems to have woken from sleep.
async fn wait(delay: Duration, cmds: &mut mpsc::UnboundedReceiver<Command>) -> bool {
    let deadline = tokio::time::Instant::now() + delay;
    let mut wake = WakeDetector::new();
    loop {
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => return true,
            _ = tokio::time::sleep(WAKE_TICK) => if wake.woke() {
                info!("wake from sleep detected, reconnecting now");
                return true;
            },
            cmd = cmds.recv() => match cmd {
                None => return false,
                Some(Command::Reconnect) => return true,
                Some(Command::NetworkChanged) => {
                    info!("network changed, retrying now");
                    return true;
                }
                Some(Command::Call(_, reply)) => { let _ = reply.send(Err("not connected".into())); }
                Some(Command::Ack(_)) => {} // HA resends unacked notifications.
            },
        }
    }
}

/// Notices a sleep/wake by the wall clock running far ahead of a short periodic tick.
struct WakeDetector {
    last: SystemTime,
}

impl WakeDetector {
    fn new() -> Self {
        Self { last: SystemTime::now() }
    }

    fn woke(&mut self) -> bool {
        let now = SystemTime::now();
        let gap = now.duration_since(self.last).unwrap_or_default();
        self.last = now;
        gap > WAKE_GAP
    }
}

fn far_future() -> tokio::time::Instant {
    tokio::time::Instant::now() + Duration::from_secs(86_400)
}

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn recv_json(ws: &mut Ws) -> Result<Value, String> {
    loop {
        let msg = tokio::time::timeout(REPLY_TIMEOUT, ws.next())
            .await
            .map_err(|_| "Home Assistant did not answer in time".to_string())?;
        match msg {
            Some(Ok(Message::Text(t))) => return serde_json::from_str(&t).map_err(|e| format!("bad message: {e}")),
            Some(Ok(Message::Close(_))) | None => return Err("connection closed".into()),
            Some(Ok(_)) => continue,
            Some(Err(e)) => return Err(e.to_string()),
        }
    }
}

async fn send_json(ws: &mut Ws, v: &Value) -> Result<(), String> {
    ws.send(Message::text(v.to_string())).await.map_err(|e| e.to_string())
}

/// Waits for the result of `id`, ignoring other messages.
async fn result_of(ws: &mut Ws, id: u64) -> Result<Result<Value, (String, String)>, String> {
    loop {
        let v = recv_json(ws).await?;
        if v["id"].as_u64() == Some(id) && v["type"] == "result" {
            return Ok(if v["success"].as_bool() == Some(true) {
                Ok(v["result"].clone())
            } else {
                Err((
                    v["error"]["code"].as_str().unwrap_or("unknown").to_string(),
                    v["error"]["message"].as_str().unwrap_or("").to_string(),
                ))
            });
        }
    }
}

fn classify(code: &str, message: &str, was_up: bool) -> Outcome {
    if is_signed_out_code(code) {
        Outcome::SignedOut(SignedOutReason::Rejected(code.to_string()))
    } else if code == "unsupported_protocol" {
        Outcome::Fatal(format!("The HA Desktop POC integration in Home Assistant doesn't support this app version: {message}"))
    } else if code == "unknown_command" {
        // Also seen while HA is starting, before custom integrations have loaded: keep trying.
        Outcome::Retry {
            error: "The HA Desktop POC integration is not installed or not set up in Home Assistant (yet)".into(),
            was_up,
        }
    } else {
        Outcome::Retry { error: format!("{code}: {message}"), was_up }
    }
}

async fn session(
    config: &Config,
    cmds: &mut mpsc::UnboundedReceiver<Command>,
    events: &mpsc::UnboundedSender<Event>,
) -> Outcome {
    macro_rules! retry {
        ($e:expr) => {
            match $e {
                Ok(v) => v,
                Err(error) => return Outcome::Retry { error: error.to_string(), was_up: false },
            }
        };
    }

    let token = match auth::access_token(&config.base_url, &config.credentials).await {
        Ok(t) => t,
        Err(HttpError::Rejected(m)) => return Outcome::SignedOut(SignedOutReason::Rejected(m)),
        Err(HttpError::Other(m)) => return Outcome::Retry { error: m, was_up: false },
    };
    let url = retry!(crate::websocket_url(&config.base_url));
    let (mut ws, _) = retry!(
        tokio::time::timeout(CONNECT_TIMEOUT, tokio_tungstenite::connect_async(url.as_str()))
            .await
            .map_err(|_| "connection timed out".to_string())
            .and_then(|r| r.map_err(|e| e.to_string()))
    );

    let hello = retry!(recv_json(&mut ws).await);
    if hello["type"] != "auth_required" {
        return Outcome::Retry { error: format!("unexpected first message {hello}"), was_up: false };
    }
    retry!(send_json(&mut ws, &json!({ "type": "auth", "access_token": token })).await);
    let auth = retry!(recv_json(&mut ws).await);
    match auth["type"].as_str() {
        Some("auth_ok") => {}
        Some("auth_invalid") => {
            return Outcome::SignedOut(SignedOutReason::Rejected(
                auth["message"].as_str().unwrap_or("auth_invalid").to_string(),
            ));
        }
        _ => return Outcome::Retry { error: format!("unexpected auth reply {auth}"), was_up: false },
    }
    let ha_version = auth["ha_version"].as_str().unwrap_or("").to_string();

    let register = json!({
        "id": 1,
        "type": "ha_desktop_poc/register",
        "client_id": config.client_id,
        "name": config.name,
        "platform": config.platform,
        "app_version": config.app_version,
        "protocol_version": PROTOCOL_VERSION,
    });
    retry!(send_json(&mut ws, &register).await);
    let registration: Registration = match retry!(result_of(&mut ws, 1).await) {
        Ok(v) => retry!(serde_json::from_value(v).map_err(|e| format!("bad register result: {e}"))),
        Err((code, msg)) => return classify(&code, &msg, false),
    };

    let mut next_id: u64 = 2;
    let sub_id = if config.subscribe_notifications {
        let id = next_id;
        next_id += 1;
        retry!(send_json(&mut ws, &json!({ "id": id, "type": "ha_desktop_poc/subscribe_notifications", "client_id": config.client_id })).await);
        if let Err((code, msg)) = retry!(result_of(&mut ws, id).await) {
            return classify(&code, &msg, false);
        }
        Some(id)
    } else {
        None
    };

    let states_sub = if config.subscribe_states {
        let id = next_id;
        next_id += 1;
        retry!(send_json(&mut ws, &json!({ "id": id, "type": "subscribe_events", "event_type": "state_changed" })).await);
        if let Err((code, msg)) = retry!(result_of(&mut ws, id).await) {
            return Outcome::Retry { error: format!("state subscription: {code}: {msg}"), was_up: false };
        }
        let get = next_id;
        next_id += 1;
        retry!(send_json(&mut ws, &json!({ "id": get, "type": "get_states" })).await);
        match retry!(result_of(&mut ws, get).await) {
            Ok(Value::Array(states)) => {
                let _ = events.send(Event::States(states));
            }
            Ok(_) => {}
            Err((code, msg)) => return Outcome::Retry { error: format!("get_states: {code}: {msg}"), was_up: false },
        }
        Some(id)
    } else {
        None
    };

    info!(%ha_version, device = %registration.name, "connected to Home Assistant");
    let _ = events.send(Event::Connected { ha_version, registration });

    let mut pending: HashMap<u64, oneshot::Sender<Result<Value, String>>> = HashMap::new();
    let mut ping = tokio::time::interval_at(tokio::time::Instant::now() + PING_EVERY, PING_EVERY);
    // Outstanding ping: id and the time by which the pong must arrive.
    let mut ping_sent: Option<(u64, Instant)> = None;
    let mut wake = WakeDetector::new();
    let mut wake_tick = tokio::time::interval(WAKE_TICK);

    let outcome = loop {
        tokio::select! {
            msg = ws.next() => {
                let v: Value = match msg {
                    Some(Ok(Message::Text(t))) => match serde_json::from_str(&t) {
                        Ok(v) => v,
                        Err(e) => { warn!("ignoring bad message: {e}"); continue; }
                    },
                    Some(Ok(Message::Close(_))) | None => break Outcome::Retry { error: "connection closed by Home Assistant".into(), was_up: true },
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => break Outcome::Retry { error: e.to_string(), was_up: true },
                };
                let id = v["id"].as_u64();
                match v["type"].as_str() {
                    Some("event") if id.is_some() && id == sub_id => {
                        match serde_json::from_value::<Notification>(v["event"].clone()) {
                            Ok(notification) => { let _ = events.send(Event::Notification { notification, received_at: SystemTime::now() }); }
                            Err(e) => warn!("ignoring malformed notification: {e}"),
                        }
                    }
                    Some("event") if id.is_some() && id == states_sub => {
                        let _ = events.send(Event::StateChanged(v["event"]["data"].clone()));
                    }
                    Some("result") if id.is_some() && id == sub_id => {
                        let code = v["error"]["code"].as_str().unwrap_or("unknown");
                        break classify(code, v["error"]["message"].as_str().unwrap_or(""), true);
                    }
                    Some("result") => {
                        if let Some(reply) = id.and_then(|i| pending.remove(&i)) {
                            let r = if v["success"].as_bool() == Some(true) { Ok(v["result"].clone()) } else { Err(v["error"].to_string()) };
                            let _ = reply.send(r);
                        } else if v["success"].as_bool() == Some(false) {
                            debug!("command failed: {v}");
                        }
                    }
                    Some("pong") if ping_sent.map(|p| Some(p.0)) == Some(id) => ping_sent = None,
                    _ => {}
                }
            }
            cmd = cmds.recv() => match cmd {
                None => break Outcome::Stop,
                Some(Command::Reconnect) => break Outcome::Retry { error: "reconnect requested".into(), was_up: true },
                Some(Command::NetworkChanged) => {
                    let deadline = Instant::now() + PROBE_TIMEOUT;
                    match &mut ping_sent {
                        Some((_, d)) => *d = (*d).min(deadline),
                        None => {
                            let id = next_id; next_id += 1;
                            if let Err(e) = send_json(&mut ws, &json!({ "id": id, "type": "ping" })).await { break Outcome::Retry { error: e, was_up: true }; }
                            ping_sent = Some((id, deadline));
                        }
                    }
                    debug!("network changed, checking the connection");
                }
                Some(Command::Ack(nid)) => {
                    let id = next_id; next_id += 1;
                    let msg = json!({ "id": id, "type": "ha_desktop_poc/ack", "client_id": config.client_id, "notification_id": nid });
                    if let Err(e) = send_json(&mut ws, &msg).await { break Outcome::Retry { error: e, was_up: true }; }
                }
                Some(Command::Call(mut msg, reply)) => {
                    let id = next_id; next_id += 1;
                    msg["id"] = json!(id);
                    match send_json(&mut ws, &msg).await {
                        Ok(()) => { pending.insert(id, reply); }
                        Err(e) => { let _ = reply.send(Err(e.clone())); break Outcome::Retry { error: e, was_up: true }; }
                    }
                }
            },
            _ = ping.tick() => {
                if ping_sent.is_none() {
                    let id = next_id; next_id += 1;
                    if let Err(e) = send_json(&mut ws, &json!({ "id": id, "type": "ping" })).await { break Outcome::Retry { error: e, was_up: true }; }
                    ping_sent = Some((id, Instant::now() + PONG_TIMEOUT));
                }
            }
            _ = tokio::time::sleep_until(ping_sent.map(|p| p.1.into()).unwrap_or_else(far_future)), if ping_sent.is_some() => {
                info!("no answer to ping, reconnecting");
                break Outcome::Retry { error: "no answer to ping".into(), was_up: true };
            }
            _ = wake_tick.tick() => {
                if wake.woke() {
                    info!("wake from sleep detected, checking the connection");
                    break Outcome::Retry { error: "woke from sleep".into(), was_up: true };
                }
            }
        }
    };
    for (_, reply) in pending.drain() {
        let _ = reply.send(Err("connection closed".into()));
    }
    let _ = ws.close(None).await;
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    type ServerWs = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

    async fn recv(ws: &mut ServerWs) -> Value {
        loop {
            match ws.next().await.unwrap().unwrap() {
                Message::Text(t) => return serde_json::from_str(&t).unwrap(),
                _ => continue,
            }
        }
    }

    async fn send(ws: &mut ServerWs, v: Value) {
        ws.send(Message::text(v.to_string())).await.unwrap();
    }

    /// Fake HA: accepts one connection, authenticates, registers and subscribes.
    async fn handshake(listener: &TcpListener, auth_ok: bool) -> ServerWs {
        let (sock, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(sock).await.unwrap();
        send(&mut ws, json!({"type": "auth_required"})).await;
        assert_eq!(recv(&mut ws).await["access_token"], "TOKEN");
        if !auth_ok {
            send(&mut ws, json!({"type": "auth_invalid", "message": "Invalid access token or password"})).await;
            return ws;
        }
        send(&mut ws, json!({"type": "auth_ok", "ha_version": "2026.12.1"})).await;
        let reg = recv(&mut ws).await;
        assert_eq!(reg["type"], "ha_desktop_poc/register");
        assert_eq!(reg["protocol_version"], 1);
        send(&mut ws, json!({"id": reg["id"], "type": "result", "success": true, "result": {"device_id": "d1", "name": "PC", "entity_ids": {}, "protocol_version": 1}})).await;
        let sub = recv(&mut ws).await;
        assert_eq!(sub["type"], "ha_desktop_poc/subscribe_notifications");
        send(&mut ws, json!({"id": sub["id"], "type": "result", "success": true, "result": null})).await;
        ws
    }

    fn config(port: u16) -> Config {
        Config {
            base_url: format!("http://127.0.0.1:{port}"),
            credentials: Credentials::LongLived { token: "TOKEN".into() },
            client_id: "c1".into(),
            name: "PC".into(),
            platform: "windows".into(),
            app_version: "0.1.0".into(),
            subscribe_notifications: true,
            subscribe_states: false,
        }
    }

    async fn next_event(rx: &mut mpsc::UnboundedReceiver<Event>) -> Event {
        tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.unwrap().unwrap()
    }

    #[tokio::test]
    async fn notification_ack_reconnect_and_revoke() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let handle = spawn(config(port), tx);

        let mut ws = handshake(&listener, true).await;
        assert!(matches!(next_event(&mut rx).await, Event::Connecting { .. }));
        assert!(matches!(next_event(&mut rx).await, Event::Connected { .. }));

        send(&mut ws, json!({"id": 2, "type": "event", "event": {"notification_id": "N1", "timestamp": "t", "title": null, "message": "Ding", "data": {}, "future": 1}})).await;
        let Event::Notification { notification, .. } = next_event(&mut rx).await else { panic!("expected notification") };
        assert_eq!(notification.message, "Ding");
        handle.ack(&notification.notification_id);
        let ack = recv(&mut ws).await;
        assert_eq!((ack["type"].as_str(), ack["notification_id"].as_str()), (Some("ha_desktop_poc/ack"), Some("N1")));

        // HA goes away: the client reconnects after about a second.
        drop(ws);
        assert!(matches!(next_event(&mut rx).await, Event::Disconnected { .. }));
        let ws = handshake(&listener, true).await;
        assert!(matches!(next_event(&mut rx).await, Event::Connecting { .. }));
        assert!(matches!(next_event(&mut rx).await, Event::Connected { .. }));

        // The token is revoked: HA closes the socket and the next auth fails.
        drop(ws);
        assert!(matches!(next_event(&mut rx).await, Event::Disconnected { .. }));
        let _ws = handshake(&listener, false).await;
        assert!(matches!(next_event(&mut rx).await, Event::Connecting { .. }));
        assert!(matches!(next_event(&mut rx).await, Event::SignedOut(_)));
    }

    #[tokio::test]
    async fn network_change_replaces_a_dead_connection_quickly() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let handle = spawn(config(port), tx);
        // The fake HA accepts the session, then stops answering (like a dropped Wi-Fi link).
        let _silent = handshake(&listener, true).await;
        next_event(&mut rx).await;
        assert!(matches!(next_event(&mut rx).await, Event::Connected { .. }));
        let start = Instant::now();
        handle.network_changed();
        let ev = next_event(&mut rx).await;
        assert!(matches!(ev, Event::Disconnected { .. }), "{ev:?}");
        let took = start.elapsed();
        assert!(took >= PROBE_TIMEOUT && took < PROBE_TIMEOUT + Duration::from_secs(1), "{took:?}");
    }

    #[tokio::test]
    async fn revoked_error_on_subscription_signs_out() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let _handle = spawn(config(port), tx);
        let mut ws = handshake(&listener, true).await;
        next_event(&mut rx).await;
        next_event(&mut rx).await;
        send(&mut ws, json!({"id": 2, "type": "result", "success": false, "error": {"code": "revoked", "message": "x"}})).await;
        assert!(matches!(next_event(&mut rx).await, Event::SignedOut(_)));
    }
}
