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
