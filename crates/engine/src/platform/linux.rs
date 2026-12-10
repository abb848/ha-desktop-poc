use std::io;
use std::path::PathBuf;

pub fn hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: buffer and length are valid; result is NUL-terminated on success.
    let ok = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0;
    let end = buf.iter().position(|&b| b == 0).unwrap_or(0);
    if ok && end > 0 {
        String::from_utf8_lossy(&buf[..end]).into_owned()
    } else {
        "Linux desktop".into()
    }
}

fn autostart_file() -> io::Result<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .ok_or_else(|| io::Error::other("no HOME folder"))?;
    let file = super::autostart_name().to_lowercase().replace([' ', '(', ')'], "-");
    Ok(base.join("autostart").join(format!("{file}.desktop")))
}

/// Adds or removes an XDG autostart entry that starts the engine in the background.
pub fn set_autostart(enabled: bool) -> io::Result<()> {
    let file = autostart_file()?;
    if enabled {
        let exe = std::env::current_exe()?;
        std::fs::create_dir_all(file.parent().expect("autostart folder"))?;
        let entry = format!(
            "[Desktop Entry]\nType=Application\nName={}\nExec=\"{}\" --background\nX-GNOME-Autostart-enabled=true\n",
            super::autostart_name(),
            exe.display()
        );
        std::fs::write(file, entry)
    } else {
        match std::fs::remove_file(file) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }
}
