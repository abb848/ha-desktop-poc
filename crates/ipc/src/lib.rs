//! Shared types and local transport for engine <-> ui (and launcher) messages.
//!
//! Wire format: one JSON object per line (newline-delimited JSON), see `framing`.
//! Transport: a per-user named pipe on Windows, a per-user Unix domain socket elsewhere.
//! Only the local user can connect (see `transport`).

mod framing;
mod messages;
pub mod transport;

pub use framing::{FrameReader, FrameWriter, MAX_FRAME_BYTES};
pub use messages::*;
pub use transport::{AlreadyRunning, BindError, BoxStream, Listener, connect, endpoint_name, split};

/// Version of the engine <-> ui protocol. Both binaries are built together, so a
/// mismatch means a stale binary and the connection is refused.
pub const PROTOCOL_VERSION: u32 = 1;

/// Environment variable that selects a separate profile: its own settings folder and IPC
/// endpoint. Used for measurements and tests so they don't touch the normal profile.
pub const PROFILE_ENV: &str = "HA_DESKTOP_POC_PROFILE";

/// Returns the active profile name, if one is set and valid.
pub fn profile() -> Option<String> {
    let p = std::env::var(PROFILE_ENV).ok()?;
    let ok = !p.is_empty()
        && p.len() <= 32
        && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    ok.then_some(p)
}
