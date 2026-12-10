//! Windows tray icon on its own thread with a Win32 message loop. The engine sends updates
//! through a channel and wakes the loop with a thread message.

use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use ipc::PauseChoice;
use tracing::{info, warn};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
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

fn tooltip(status: &TrayStatus) -> String {
    let mut t = format!("HA Desktop: {}", status.text);
    if let Some(p) = &status.paused {
        t.push_str(&format!("\n{p}"));
    }
    t
}

struct Items {
    status: MenuItem,
    paused: MenuItem,
    pause: Submenu,
    resume: MenuItem,
}

impl Items {
    fn apply(&self, s: &TrayStatus) {
        self.status.set_text(&s.text);
        self.paused.set_text(s.paused.as_deref().unwrap_or("Notifications on"));
        self.pause.set_enabled(s.paused.is_none());
        self.resume.set_enabled(s.paused.is_some());
    }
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
    let status = MenuItem::new(&initial.text, false, None);
    let paused = MenuItem::new("Notifications on", false, None);
    let open = MenuItem::new("Open HA Desktop", true, None);
    let p_hour = MenuItem::new("1 hour", true, None);
    let p_tomorrow = MenuItem::new("Until tomorrow", true, None);
    let p_resumed = MenuItem::new("Until I resume", true, None);
    let pause = Submenu::with_items("Pause notifications", true, &[&p_hour, &p_tomorrow, &p_resumed]).expect("menu");
    let resume = MenuItem::new("Resume notifications", false, None);
    let quit = MenuItem::new("Quit HA Desktop", true, None);
    let menu = Menu::new();
    let built = menu.append_items(&[
        &status,
        &paused,
        &PredefinedMenuItem::separator(),
        &open,
        &pause,
        &resume,
        &PredefinedMenuItem::separator(),
        &quit,
    ]);
    let items = Items { status, paused, pause, resume };
    items.apply(&initial);

    let tray: TrayIcon = match built.map_err(|e| e.to_string()).and_then(|_| {
        TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_tooltip(tooltip(&initial))
            .with_icon(icon(&initial).expect("icon"))
            .build()
            .map_err(|e| e.to_string())
    }) {
        Ok(t) => t,
        Err(e) => {
            warn!("tray icon could not be created: {e}");
            let _ = ready.send(None);
            return;
        }
    };

    let ids = [
        (open.id().clone(), TrayAction::Open),
        (p_hour.id().clone(), TrayAction::Pause(PauseChoice::OneHour)),
        (p_tomorrow.id().clone(), TrayAction::Pause(PauseChoice::UntilTomorrow)),
        (p_resumed.id().clone(), TrayAction::Pause(PauseChoice::UntilResumed)),
        (items.resume.id().clone(), TrayAction::Resume),
        (quit.id().clone(), TrayAction::Quit),
    ];
    let on_action = std::sync::Arc::new(on_action);
    let on_menu = on_action.clone();
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e: MenuEvent| {
        if let Some((_, action)) = ids.iter().find(|(id, _)| *id == e.id) {
            on_menu(*action);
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
                        items.apply(&s);
                        let _ = tray.set_icon(icon(&s));
                        let _ = tray.set_tooltip(Some(tooltip(&s)));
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
