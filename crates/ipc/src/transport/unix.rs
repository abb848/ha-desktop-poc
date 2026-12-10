//! Linux and macOS: a Unix domain socket with mode 0600 in the user's runtime folder.
//! Every accepted peer must have the same effective uid as the engine.

use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use tokio::net::{UnixListener, UnixStream};

use super::{AlreadyRunning, BindError, BoxStream};

fn uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

pub fn endpoint_name() -> String {
    let suffix = crate::profile().map(|p| format!("-{p}")).unwrap_or_default();
    let path = match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(dir) => PathBuf::from(dir).join(format!("ha-desktop-poc{suffix}.sock")),
        None => std::env::temp_dir().join(format!("ha-desktop-poc{suffix}-{}.sock", uid())),
    };
    path.to_string_lossy().into_owned()
}

pub struct Listener {
    inner: UnixListener,
    path: PathBuf,
}

impl Listener {
    pub fn bind() -> Result<Listener, BindError> {
        let path = PathBuf::from(endpoint_name());
        if std::os::unix::net::UnixStream::connect(&path).is_ok() {
            return Err(BindError::AlreadyRunning(AlreadyRunning));
        }
        let _ = std::fs::remove_file(&path);
        let inner = UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        Ok(Listener { inner, path })
    }

    pub async fn accept(&mut self) -> io::Result<BoxStream> {
        loop {
            let (stream, _) = self.inner.accept().await?;
            match stream.peer_cred() {
                Ok(cred) if cred.uid() == uid() => return Ok(Box::new(stream)),
                _ => continue,
            }
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

pub async fn connect() -> io::Result<BoxStream> {
    Ok(Box::new(UnixStream::connect(endpoint_name()).await?))
}
