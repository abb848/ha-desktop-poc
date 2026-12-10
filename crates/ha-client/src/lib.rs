//! Home Assistant client for the engine.
//!
//! - `auth`: sign-in (browser with PKCE on a loopback callback) and token refresh over HTTP.
//! - `connection`: one long-running task that connects, authenticates, registers the desktop,
//!   subscribes to notifications and reconnects with backoff.
//!
//! Only plain `http://` is supported in the POC.

pub mod auth;
mod backoff;
mod connection;
mod protocol;

pub use auth::{BrowserSignIn, Credentials, HttpError};
pub use connection::{Config, Event, Handle, SignedOutReason, spawn};
pub use protocol::{Notification, PROTOCOL_VERSION, Registration};

/// Turns `http://host:port[/]` into the WebSocket API URL.
pub fn websocket_url(base: &str) -> Result<String, String> {
    let base = base.trim_end_matches('/');
    match base.strip_prefix("http://") {
        Some(rest) => Ok(format!("ws://{rest}/api/websocket")),
        None => Err("only http:// addresses are supported".into()),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn websocket_url() {
        assert_eq!(super::websocket_url("http://ha.local:8123/").unwrap(), "ws://ha.local:8123/api/websocket");
        assert!(super::websocket_url("https://x").is_err());
    }
}
