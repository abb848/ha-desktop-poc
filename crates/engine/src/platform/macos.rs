//! macOS is not supported in the POC. This only keeps the build possible.

use std::io;

pub fn hostname() -> String {
    std::env::var("HOSTNAME").unwrap_or_else(|_| "Mac".into())
}

pub fn set_autostart(_enabled: bool) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "start with the OS is not available on macOS in the POC"))
}
