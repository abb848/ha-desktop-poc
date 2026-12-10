//! Linux and macOS: no tray yet (phase 6 adds Linux, where it depends on the desktop environment).

use super::{TrayAction, TrayStatus};

pub struct Tray;

impl Tray {
    pub fn update(&self, _status: TrayStatus) {}
    pub fn shutdown(self) {}
}

pub fn spawn(_on_action: impl Fn(TrayAction) + Send + Sync + 'static, _initial: TrayStatus) -> Option<Tray> {
    None
}
