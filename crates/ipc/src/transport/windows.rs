//! Windows: a named pipe whose DACL grants access only to the current user's SID,
//! with remote clients rejected.

use std::ffi::c_void;
use std::io;
use std::ptr::null_mut;
use std::time::{Duration, Instant};

use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_PIPE_BUSY, HANDLE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use super::{AlreadyRunning, BindError, BoxStream};

pub fn endpoint_name() -> String {
    let user: String = std::env::var("USERNAME")
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    match crate::profile() {
        Some(p) => format!(r"\\.\pipe\ha-desktop-poc-{user}-{p}"),
        None => format!(r"\\.\pipe\ha-desktop-poc-{user}"),
    }
}

pub struct Listener {
    name: String,
    next: NamedPipeServer,
}

impl Listener {
    /// Creates the first pipe instance. Fails with `AlreadyRunning` if another process owns it.
    pub fn bind() -> Result<Listener, BindError> {
        let name = endpoint_name();
        match create(&name, true) {
            Ok(next) => Ok(Listener { name, next }),
            Err(e)
                if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32)
                    || e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) =>
            {
                Err(BindError::AlreadyRunning(AlreadyRunning))
            }
            Err(e) => Err(e.into()),
        }
    }

    pub async fn accept(&mut self) -> io::Result<BoxStream> {
        self.next.connect().await?;
        let fresh = create(&self.name, false)?;
        Ok(Box::new(std::mem::replace(&mut self.next, fresh)))
    }
}

pub async fn connect() -> io::Result<BoxStream> {
    let name = endpoint_name();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match ClientOptions::new().open(&name) {
            Ok(c) => return Ok(Box::new(c)),
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) && Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(e) => return Err(e),
        }
    }
}

fn create(name: &str, first: bool) -> io::Result<NamedPipeServer> {
    let sd = UserOnlyDescriptor::new()?;
    let mut sa = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: 0,
    };
    // SAFETY: `sa` points to a valid SECURITY_ATTRIBUTES whose descriptor outlives the call.
    unsafe {
        ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(name, &mut sa as *mut _ as *mut c_void)
    }
}

/// Security descriptor allowing only the current user (protected DACL, no inheritance).
struct UserOnlyDescriptor(*mut c_void);

impl UserOnlyDescriptor {
    fn new() -> io::Result<Self> {
        let sddl: Vec<u16> = format!("D:P(A;;GA;;;{})", current_user_sid()?)
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let mut sd: *mut c_void = null_mut();
        // SAFETY: valid NUL-terminated wide string and out pointer.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(sd))
    }
}

impl Drop for UserOnlyDescriptor {
    fn drop(&mut self) {
        // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
        unsafe { LocalFree(self.0) };
    }
}

fn current_user_sid() -> io::Result<String> {
    // SAFETY: standard token query sequence; all buffers are sized from the first call.
    unsafe {
        let mut token: HANDLE = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut len = 0u32;
        GetTokenInformation(token, TokenUser, null_mut(), 0, &mut len);
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        let ok = GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), len, &mut len);
        CloseHandle(token);
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut wide: *mut u16 = null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut wide) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut n = 0;
        while *wide.add(n) != 0 {
            n += 1;
        }
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(wide, n));
        LocalFree(wide.cast());
        Ok(sid)
    }
}
