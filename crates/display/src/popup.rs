//! The native custom popup (option B). Runs Slint's event loop on its own thread, so the
//! engine needs no browser engine and the popup appears in tens of milliseconds, including the
//! first one. The engine calls `show` from any thread.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use ipc::PopupItem;
use slint::winit_030::{WinitWindowAccessor, winit};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use tracing::{info, warn};

slint::include_modules!();

/// How many notifications the popup lists; older ones are summarised as "and N older".
const MAX_SHOWN: usize = 5;
/// Window height limit in logical pixels.
const MAX_HEIGHT: f32 = 560.0;
const MARGIN: f32 = 12.0;
/// Messages longer than this (or with more lines) start collapsed to 3 lines.
const LONG_CHARS: usize = 140;

#[derive(Debug, Clone)]
pub enum PopupAction {
    Dismiss(String),
    Clear,
}

pub type ActionFn = Arc<dyn Fn(PopupAction) + Send + Sync>;

/// What to show. An empty list hides the popup.
pub struct PopupContent {
    pub items: Vec<PopupItem>,
    pub take_focus: bool,
    pub always_on_top: bool,
    pub dark: bool,
}

/// Called once the popup is on screen: the ids shown, and whether the window had to be created.
pub type ShownFn = Box<dyn FnOnce(Vec<String>, bool) + Send>;

/// Starts the popup thread. Returns once its event loop runs (or failed).
pub fn start(on_action: ActionFn) -> Result<(), String> {
    let (ready_tx, ready_rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("popup".into())
        .spawn(move || run(on_action, ready_tx))
        .map_err(|e| e.to_string())?;
    ready_rx.recv_timeout(Duration::from_secs(10)).map_err(|_| "popup thread did not start".to_string())?
}

/// Stops the popup thread's event loop.
pub fn stop() {
    let _ = slint::quit_event_loop();
}

pub fn show(content: PopupContent, on_shown: ShownFn) {
    let r = slint::invoke_from_event_loop(move || STATE.with(|s| s.borrow_mut().show(content, on_shown)));
    if let Err(e) = r {
        warn!("popup: {e}");
    }
}

struct State {
    on_action: Option<ActionFn>,
    window: Option<PopupWindow>,
    expanded: Rc<RefCell<Vec<String>>>,
    last: Option<PopupContent>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State {
        on_action: None,
        window: None,
        expanded: Rc::new(RefCell::new(Vec::new())),
        last: None,
    });
}

fn run(on_action: ActionFn, ready: mpsc::Sender<Result<(), String>>) {
    #[allow(unused_mut)]
    let mut builder = winit::event_loop::EventLoop::with_user_event();
    #[cfg(windows)]
    {
        use winit::platform::windows::EventLoopBuilderExtWindows;
        builder.with_any_thread(true);
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        use winit::platform::wayland::EventLoopBuilderExtWayland;
        use winit::platform::x11::EventLoopBuilderExtX11;
        EventLoopBuilderExtX11::with_any_thread(&mut builder, true);
        EventLoopBuilderExtWayland::with_any_thread(&mut builder, true);
    }
    let selected = slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .with_winit_event_loop_builder(builder)
        // Appear without taking focus (the "take focus" setting focuses it after showing).
        .with_winit_window_attributes_hook(|attrs| attrs.with_active(false))
        .select();
    if let Err(e) = selected {
        let _ = ready.send(Err(format!("popup backend: {e}")));
        return;
    }
    STATE.with(|s| s.borrow_mut().on_action = Some(on_action));
    // Create the window up front (hidden): the first popup is then as fast as the rest.
    if let Err(e) = STATE.with(|s| s.borrow_mut().ensure_window().map(|_| ())) {
        let _ = ready.send(Err(e));
        return;
    }
    let _ = ready.send(Ok(()));
    info!("native popup ready");
    if let Err(e) = slint::run_event_loop_until_quit() {
        warn!("popup event loop ended: {e}");
    }
}

impl State {
    fn ensure_window(&mut self) -> Result<(&PopupWindow, bool), String> {
        let created = self.window.is_none();
        if created {
            let w = PopupWindow::new().map_err(|e| e.to_string())?;
            let on_action = self.on_action.clone().expect("on_action set");
            let a = on_action.clone();
            w.on_dismiss(move |id| a(PopupAction::Dismiss(id.to_string())));
            w.on_clear_all(move || on_action(PopupAction::Clear));
            w.set_max_popup_height(MAX_HEIGHT);
            let weak = w.as_weak();
            w.on_reposition(move || {
                if let Some(w) = weak.upgrade() {
                    place(&w);
                }
            });
            w.on_expand(|id| {
                STATE.with(|s| {
                    let mut s = s.borrow_mut();
                    s.expanded.borrow_mut().push(id.to_string());
                    if let Some(last) = s.last.take() {
                        s.render(&last);
                        s.last = Some(last);
                    }
                })
            });
            self.window = Some(w);
        }
        Ok((self.window.as_ref().expect("window"), created))
    }

    fn show(&mut self, content: PopupContent, on_shown: ShownFn) {
        if content.items.is_empty() {
            if let Some(w) = &self.window {
                let _ = w.hide();
            }
            self.expanded.borrow_mut().clear();
            self.last = None;
            return;
        }
        let started = Instant::now();
        let created = match self.ensure_window() {
            Ok((_, c)) => c,
            Err(e) => return warn!("popup window: {e}"),
        };
        let ids = self.render(&content);
        let w = self.window.as_ref().expect("window");
        let was_visible = w.window().is_visible();
        place(w);
        if let Err(e) = w.show() {
            return warn!("showing the popup failed: {e}");
        }
        // The height may only now reflect the new content; `reposition` also fires on changes.
        place(w);
        w.window().with_winit_window(|ww: &winit::window::Window| {
            // Windows leaves a window shown without focus behind the active one: raise it by
            // making it topmost for a moment, then go back to the setting.
            ww.set_window_level(winit::window::WindowLevel::AlwaysOnTop);
            if !content.always_on_top {
                ww.set_window_level(winit::window::WindowLevel::Normal);
            }
            if content.take_focus {
                ww.focus_window();
            } else if !was_visible {
                ww.request_user_attention(Some(winit::window::UserAttentionType::Informational));
            }
        });
        self.last = Some(content);
        tracing::debug!(ms = started.elapsed().as_secs_f64() * 1000.0, "popup shown");
        on_shown(ids, created);
    }

    /// Fills the window and sizes and places it. Returns the ids shown.
    fn render(&self, content: &PopupContent) -> Vec<String> {
        let w = self.window.as_ref().expect("window");
        let expanded = self.expanded.borrow();
        let newest: Vec<&PopupItem> = content.items.iter().rev().take(MAX_SHOWN).collect();
        let entries: Vec<PopupEntry> = newest
            .iter()
            .map(|i| PopupEntry {
                id: SharedString::from(i.id.as_str()),
                title: SharedString::from(i.title.as_deref().unwrap_or("Home Assistant")),
                message: SharedString::from(i.message.as_str()),
                received: SharedString::from(i.received.as_str()),
                long: i.message.chars().count() > LONG_CHARS || i.message.lines().count() > 3,
                expanded: expanded.contains(&i.id),
            })
            .collect();
        w.set_dark(content.dark);
        w.set_hidden_count(content.items.len().saturating_sub(MAX_SHOWN) as i32);
        w.set_entries(ModelRc::new(VecModel::from(entries)));
        newest.iter().map(|i| i.id.clone()).collect()
    }
}

/// Keeps the window's bottom-right corner at the bottom right of the primary monitor's
/// work area (above the taskbar), whatever its current height.
fn place(w: &PopupWindow) {
    let window = w.window();
    let size = window.size();
    let Some((left, top, right, bottom)) = work_area(window) else { return };
    let margin = (MARGIN * window.scale_factor()).round() as i32;
    let x = right - size.width as i32 - margin;
    let y = bottom - size.height as i32 - margin;
    window.set_position(slint::PhysicalPosition::new(x.max(left), y.max(top)));
}

#[cfg(windows)]
fn work_area(_window: &slint::Window) -> Option<(i32, i32, i32, i32)> {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{SPI_GETWORKAREA, SystemParametersInfoW};
    let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: SPI_GETWORKAREA writes one RECT. The engine is per-monitor DPI aware (manifest),
    // so this is in physical pixels like set_position.
    let ok = unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut r as *mut RECT).cast(), 0) };
    (ok != 0).then_some((r.left, r.top, r.right, r.bottom))
}

#[cfg(not(windows))]
fn work_area(window: &slint::Window) -> Option<(i32, i32, i32, i32)> {
    window.with_winit_window(|ww: &winit::window::Window| {
        let m = ww.primary_monitor().or_else(|| ww.current_monitor())?;
        let p = m.position();
        let s = m.size();
        Some((p.x, p.y, p.x + s.width as i32, p.y + s.height as i32))
    })?
}
