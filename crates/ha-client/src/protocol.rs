use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Version of the HA Desktop POC protocol (see the integration's PROTOCOL.md).
pub const PROTOCOL_VERSION: u32 = 1;

/// A notification from the integration. Title and message are untrusted plain text.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Notification {
    pub notification_id: String,
    pub timestamp: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub data: Value,
}

/// Result of `ha_desktop_poc/register`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Registration {
    pub device_id: String,
    pub name: String,
    #[serde(default)]
    pub entity_ids: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub protocol_version: Value,
}

/// Error codes from the integration that mean the desktop is signed out.
pub fn is_signed_out_code(code: &str) -> bool {
    matches!(code, "revoked" | "device_removed" | "unauthorized")
}
