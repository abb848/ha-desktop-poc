//! The saved Home Assistant login, in the app's own file (owner decision: no OS credential store).
//! Windows: encrypted with DPAPI for the current user. Linux/macOS: mode 0600.
//! The contents are never logged.

use std::io;
use std::path::{Path, PathBuf};

use ha_client::Credentials;

pub struct CredentialStore {
    path: PathBuf,
}

impl CredentialStore {
    pub fn new(config_dir: &Path) -> Self {
        Self { path: config_dir.join("login.dat") }
    }

    pub fn load(&self) -> io::Result<Option<Credentials>> {
        let bytes = match std::fs::read(&self.path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let plain = platform::unprotect(&bytes)?;
        serde_json::from_slice(&plain)
            .map(Some)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "saved login is unreadable"))
    }

    pub fn save(&self, creds: &Credentials) -> io::Result<()> {
        let plain = serde_json::to_vec(creds).map_err(io::Error::other)?;
        let data = platform::protect(&plain)?;
        let tmp = self.path.with_extension("tmp");
        platform::write_private(&tmp, &data)?;
        std::fs::rename(&tmp, &self.path)
    }

    pub fn delete(&self) -> io::Result<()> {
        match std::fs::remove_file(&self.path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::io;
    use std::path::Path;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };

    fn run(input: &[u8], protect: bool) -> io::Result<Vec<u8>> {
        let blob_in = CRYPT_INTEGER_BLOB { cbData: input.len() as u32, pbData: input.as_ptr() as *mut u8 };
        let mut blob_out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
        // SAFETY: blobs point to valid memory; the output is freed with LocalFree below.
        let ok = unsafe {
            if protect {
                CryptProtectData(&blob_in, null(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut blob_out)
            } else {
                CryptUnprotectData(&blob_in, null_mut(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut blob_out)
            }
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: DPAPI returned a buffer of cbData bytes.
        let out = unsafe { std::slice::from_raw_parts(blob_out.pbData, blob_out.cbData as usize).to_vec() };
        unsafe { LocalFree(blob_out.pbData.cast()) };
        Ok(out)
    }

    pub fn protect(plain: &[u8]) -> io::Result<Vec<u8>> {
        run(plain, true)
    }

    pub fn unprotect(data: &[u8]) -> io::Result<Vec<u8>> {
        run(data, false)
    }

    pub fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
        // The user's config folder is already private to the user; the content is encrypted.
        std::fs::write(path, data)
    }
}

#[cfg(unix)]
mod platform {
    use std::io::{self, Write};
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::Path;

    pub fn protect(plain: &[u8]) -> io::Result<Vec<u8>> {
        Ok(plain.to_vec())
    }

    pub fn unprotect(data: &[u8]) -> io::Result<Vec<u8>> {
        Ok(data.to_vec())
    }

    pub fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
        let _ = std::fs::remove_file(path);
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
        f.write_all(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_not_plain_on_windows() {
        let dir = tempfile::tempdir().unwrap();
        let store = CredentialStore::new(dir.path());
        assert!(store.load().unwrap().is_none());
        let creds = Credentials::Refresh { auth_client_id: "http://127.0.0.1:5/".into(), refresh_token: "SECRET-TOKEN".into() };
        store.save(&creds).unwrap();
        assert_eq!(store.load().unwrap(), Some(creds));
        let raw = std::fs::read(dir.path().join("login.dat")).unwrap();
        if cfg!(windows) {
            assert!(!String::from_utf8_lossy(&raw).contains("SECRET-TOKEN"));
        }
        store.delete().unwrap();
        assert!(store.load().unwrap().is_none());
    }
}
