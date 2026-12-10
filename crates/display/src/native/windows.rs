//! Windows toast notifications.
//!
//! Toasts need an AppUserModelID. Unpackaged apps can register one under
//! `HKCU\Software\Classes\AppUserModelId\<id>` with a display name (and icon), which is what
//! `prepare` does, so toasts show "HA Desktop" instead of another app's name.

use std::path::Path;

use tauri_winrt_notification::{Duration, Sound, Toast};
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW};

const AUMID: &str = "io.github.abb848.ha-desktop-poc";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn set_value(key: &str, name: &str, value: &str) -> std::io::Result<()> {
    let (key, name, value) = (wide(key), wide(name), wide(value));
    // SAFETY: NUL-terminated wide strings that outlive the call.
    let status = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            REG_SZ,
            value.as_ptr().cast(),
            (value.len() * 2) as u32,
        )
    };
    if status == ERROR_SUCCESS { Ok(()) } else { Err(std::io::Error::from_raw_os_error(status as i32)) }
}

/// Registers the app's notification identity (name and optional icon). Safe to call often.
pub fn prepare(icon: Option<&Path>) -> std::io::Result<()> {
    let key = format!(r"Software\Classes\AppUserModelId\{AUMID}");
    set_value(&key, "DisplayName", super::APP_NAME)?;
    if let Some(icon) = icon {
        set_value(&key, "IconUri", &icon.display().to_string())?;
    }
    Ok(())
}

pub fn show(title: &str, message: &str) -> Result<(), String> {
    Toast::new(AUMID)
        .title(title)
        .text1(message)
        .sound(Some(Sound::Default))
        .duration(Duration::Short)
        .show()
        .map_err(|e| e.to_string())
}

/// Whether Windows apps are set to dark mode (Settings > Personalisation > Colours).
pub fn system_prefers_dark() -> bool {
    use windows_sys::Win32::System::Registry::{RRF_RT_REG_DWORD, RegGetValueW};
    let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let name = wide("AppsUseLightTheme");
    let mut value: u32 = 1;
    let mut size = 4u32;
    // SAFETY: NUL-terminated strings; the output buffer is a u32 of the given size.
    let status = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_DWORD, std::ptr::null_mut(), (&mut value as *mut u32).cast(), &mut size)
    };
    status == ERROR_SUCCESS && value == 0
}
