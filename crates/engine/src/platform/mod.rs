//! Platform-specific code. Keep it small and here, so other platforms (including macOS,
//! which is not supported but must not be blocked) only need changes in this module.

pub mod netwatch;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use self::windows::{hostname, set_autostart};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use self::linux::{hostname, set_autostart};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use self::macos::{hostname, set_autostart};

/// Name of the autostart entry, separate per profile.
#[allow(dead_code)]
fn autostart_name() -> String {
    match ipc::profile() {
        Some(p) => format!("HA Desktop POC ({p})"),
        None => "HA Desktop POC".to_string(),
    }
}
