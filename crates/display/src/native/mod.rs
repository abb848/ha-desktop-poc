//! Native OS notifications. Platform code is in the submodules.
//! These calls block (COM / D-Bus): run them on a blocking thread.

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use self::windows::{prepare, show, system_prefers_dark};

#[cfg(not(windows))]
mod other;
#[cfg(not(windows))]
pub use self::other::{prepare, show, system_prefers_dark};

/// App name shown with notifications.
pub const APP_NAME: &str = "HA Desktop";
