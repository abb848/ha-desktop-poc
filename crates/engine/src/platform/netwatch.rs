//! Network change notifications from the OS. On each change the engine asks the HA connection to
//! check itself (see `ha_client::Handle::network_changed`). Changes are debounced, because
//! virtual adapters (Docker, WSL, VPNs) can produce bursts of events.

use std::time::Duration;

use tokio::sync::mpsc;

const DEBOUNCE: Duration = Duration::from_millis(500);

/// Starts watching. Returns a receiver that yields once per (debounced) burst of changes.
pub fn watch() -> mpsc::UnboundedReceiver<()> {
    let (raw_tx, mut raw_rx) = mpsc::unbounded_channel::<()>();
    let (tx, rx) = mpsc::unbounded_channel();
    imp::start(raw_tx);
    tokio::spawn(async move {
        while raw_rx.recv().await.is_some() {
            tokio::time::sleep(DEBOUNCE).await;
            while raw_rx.try_recv().is_ok() {}
            if tx.send(()).is_err() {
                break;
            }
        }
    });
    rx
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;

    use tokio::sync::mpsc::UnboundedSender;
    use tracing::{info, warn};
    use windows_sys::Win32::Foundation::{HANDLE, NO_ERROR};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        MIB_IPINTERFACE_ROW, MIB_NOTIFICATION_TYPE, MIB_UNICASTIPADDRESS_ROW, NotifyIpInterfaceChange,
        NotifyUnicastIpAddressChange,
    };
    use windows_sys::Win32::Networking::WinSock::AF_UNSPEC;

    unsafe extern "system" fn on_interface(ctx: *const c_void, _row: *const MIB_IPINTERFACE_ROW, _t: MIB_NOTIFICATION_TYPE) {
        // SAFETY: ctx is the leaked sender from `start`, valid for the process lifetime.
        let tx = unsafe { &*(ctx as *const UnboundedSender<()>) };
        let _ = tx.send(());
    }

    unsafe extern "system" fn on_address(ctx: *const c_void, _row: *const MIB_UNICASTIPADDRESS_ROW, _t: MIB_NOTIFICATION_TYPE) {
        // SAFETY: as above.
        let tx = unsafe { &*(ctx as *const UnboundedSender<()>) };
        let _ = tx.send(());
    }

    pub fn start(tx: UnboundedSender<()>) {
        // Lives as long as the engine; the registrations are never cancelled.
        let ctx = Box::into_raw(Box::new(tx)) as *const c_void;
        let mut h1: HANDLE = std::ptr::null_mut();
        let mut h2: HANDLE = std::ptr::null_mut();
        // SAFETY: valid callbacks and context; handles are out parameters.
        let (r1, r2) = unsafe {
            (
                NotifyIpInterfaceChange(AF_UNSPEC, Some(on_interface), ctx, false, &mut h1),
                NotifyUnicastIpAddressChange(AF_UNSPEC, Some(on_address), ctx, false, &mut h2),
            )
        };
        if r1 != NO_ERROR || r2 != NO_ERROR {
            warn!(r1, r2, "network change notifications not (fully) available");
        } else {
            info!("watching for network changes");
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use tokio::sync::mpsc::UnboundedSender;

    /// Linux: not yet (netlink route events would go here). The 30 s ping still applies.
    pub fn start(tx: UnboundedSender<()>) {
        std::mem::forget(tx);
    }
}
