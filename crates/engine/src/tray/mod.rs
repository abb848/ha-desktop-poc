//! Tray icon, drawn by the engine itself (no browser engine). Placeholder look: a coloured
//! circle showing the connection status. The menu has the app's items (status, Open, Quit)
//! and a titled section per plugin that added tray items (`ui.tray`).
//! Platform code is in the submodules.

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use self::windows::{Tray, spawn};

#[cfg(not(windows))]
mod other;
#[cfg(not(windows))]
pub use self::other::{Tray, spawn};

/// What the user picked in the tray.
#[derive(Debug, Clone)]
pub enum TrayAction {
    Open,
    Quit,
    /// A plugin's tray item.
    Plugin { plugin: String, item: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayColor {
    Connected,
    Connecting,
    Problem,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraySection {
    pub plugin: String,
    pub title: String,
    /// (id, label, enabled)
    pub items: Vec<(String, String, bool)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayStatus {
    pub color: TrayColor,
    /// First menu line and tooltip, for example "Connected to Home Assistant".
    pub text: String,
    pub sections: Vec<TraySection>,
}

/// A 32x32 RGBA placeholder icon: a filled circle in the status colour with a white ring.
#[allow(dead_code)]
pub fn icon_rgba(color: TrayColor) -> Vec<u8> {
    let (r, g, b) = match color {
        TrayColor::Connected => (3, 169, 244),
        TrayColor::Connecting => (150, 150, 150),
        TrayColor::Problem => (230, 120, 20),
    };
    let size = 32;
    let mut out = Vec::with_capacity(size * size * 4);
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 + 0.5 - 16.0;
            let dy = y as f32 + 0.5 - 16.0;
            let d = (dx * dx + dy * dy).sqrt();
            let px = if d <= 11.0 {
                [r, g, b, 255]
            } else if d <= 14.0 {
                [255, 255, 255, 255]
            } else if d <= 15.0 {
                [r, g, b, 255]
            } else {
                [0, 0, 0, 0]
            };
            out.extend_from_slice(&px);
        }
    }
    out
}
