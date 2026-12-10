//! Linux (D-Bus notification service) and macOS (not supported, kept buildable).

use std::path::Path;

pub fn prepare(_icon: Option<&Path>) -> std::io::Result<()> {
    Ok(())
}

pub fn show(title: &str, message: &str) -> Result<(), String> {
    notify_rust::Notification::new()
        .appname(super::APP_NAME)
        .summary(title)
        .body(message)
        .show()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Linux: GNOME's colour-scheme preference when available; light otherwise.
pub fn system_prefers_dark() -> bool {
    std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "color-scheme"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("dark"))
        .unwrap_or(false)
}
