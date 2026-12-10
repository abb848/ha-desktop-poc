//! Windows tray icon on its own thread with a Win32 message loop. The engine sends updates
//! through a channel and wakes the loop with a thread message; the menu is rebuilt on each update.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use tracing::{info, warn};
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, PostThreadMessageW, TranslateMessage, WM_APP,
};

use super::{TrayAction, TrayStatus, icon_rgba};

const WM_TRAY_UPDATE: u32 = WM_APP + 1;

enum Cmd {
    Update(TrayStatus),
    Quit,
}

pub struct Tray {
    tx: mpsc::Sender<Cmd>,
    thread_id: u32,
    thread: JoinHandle<()>,
}

impl Tray {
    fn post(&self, cmd: Cmd) {
        if self.tx.send(cmd).is_ok() {
            // SAFETY: posting a message to a thread id we created; no pointers involved.
            unsafe { PostThreadMessageW(self.thread_id, WM_TRAY_UPDATE, 0, 0) };
        }
    }

    pub fn update(&self, status: TrayStatus) {
        self.post(Cmd::Update(status));
    }

    /// Removes the icon (otherwise a stale icon stays in the tray until hovered).
    pub fn shutdown(self) {
        self.post(Cmd::Quit);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !self.thread.is_finished() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn icon(status: &TrayStatus) -> Option<Icon> {
    Icon::from_rgba(icon_rgba(status.color), 32, 32).ok()
}

type Actions = Arc<Mutex<HashMap<MenuId, TrayAction>>>;

/// Builds the menu for a status and records which item does what.
fn build_menu(s: &TrayStatus, actions: &Actions) -> Menu {
    let menu = Menu::new();
    let mut map = HashMap::new();
    let _ = menu.append(&MenuItem::new(&s.text, false, None));
    for section in &s.sections {
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&MenuItem::new(&section.title, false, None));
        for (id, label, enabled) in &section.items {
            let item = MenuItem::new(format!("    {label}"), *enabled, None);
            map.insert(item.id().clone(), TrayAction::Plugin { plugin: section.plugin.clone(), item: id.clone() });
            let _ = menu.append(&item);
        }
    }
    let _ = menu.append(&PredefinedMenuItem::separator());
    let open = MenuItem::new("Open HA Desktop", true, None);
    map.insert(open.id().clone(), TrayAction::Open);
    let _ = menu.append(&open);
    let quit = MenuItem::new("Quit HA Desktop", true, None);
    map.insert(quit.id().clone(), TrayAction::Quit);
    let _ = menu.append(&quit);
    *actions.lock().unwrap() = map;
    menu
}

pub fn spawn(on_action: impl Fn(TrayAction) + Send + Sync + 'static, initial: TrayStatus) -> Option<Tray> {
    let (tx, rx) = mpsc::channel::<Cmd>();
    let (ready_tx, ready_rx) = mpsc::channel::<Option<u32>>();
    let thread = std::thread::Builder::new()
        .name("tray".into())
        .spawn(move || run(rx, ready_tx, on_action, initial))
        .ok()?;
    match ready_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Some(thread_id)) => Some(Tray { tx, thread_id, thread }),
        _ => None,
    }
}

fn run(
    rx: mpsc::Receiver<Cmd>,
    ready: mpsc::Sender<Option<u32>>,
    on_action: impl Fn(TrayAction) + Send + Sync + 'static,
    initial: TrayStatus,
) {
    let actions: Actions = Arc::default();
    let tray: TrayIcon = match TrayIconBuilder::new()
        .with_menu(Box::new(build_menu(&initial, &actions)))
        .with_menu_on_left_click(false)
        .with_tooltip(format!("HA Desktop: {}", initial.text))
        .with_icon(icon(&initial).expect("icon"))
        .build()
    {
        Ok(t) => t,
        Err(e) => {
            warn!("tray icon could not be created: {e}");
            let _ = ready.send(None);
            return;
        }
    };

    let on_action = Arc::new(on_action);
    let on_menu = on_action.clone();
    let menu_actions = actions.clone();
    MenuEvent::set_event_handler(Some(Arc::new(move |e: MenuEvent| {
        let action = menu_actions.lock().unwrap().get(&e.id).cloned();
        if let Some(a) = action {
            on_menu(a);
        }
    })));
    TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
        if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
            on_action(TrayAction::Open);
        }
    }));

    // SAFETY: no preconditions.
    let _ = ready.send(Some(unsafe { GetCurrentThreadId() }));
    info!("tray icon shown");

    // SAFETY: standard message loop on this thread; MSG is plain data.
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    'outer: loop {
        let r = unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) };
        if r <= 0 {
            break;
        }
        if msg.hwnd.is_null() && msg.message == WM_TRAY_UPDATE {
            while let Ok(cmd) = rx.try_recv() {
                match cmd {
                    Cmd::Update(s) => {
                        tray.set_menu(Some(Box::new(build_menu(&s, &actions))));
                        let _ = tray.set_icon(icon(&s));
                        let _ = tray.set_tooltip(Some(format!("HA Desktop: {}", s.text)));
                    }
                    Cmd::Quit => break 'outer,
                }
            }
            continue;
        }
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    MenuEvent::set_event_handler(None);
    TrayIconEvent::set_event_handler(None::<fn(TrayIconEvent)>);
    drop(tray);
}
