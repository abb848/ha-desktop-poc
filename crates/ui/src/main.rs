// Release builds have no console window on Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

//! The ui process. Started by the engine with `--from-engine`, draws whatever the engine
//! asks for, and exits when nothing is shown (unless "keep UI ready" is on).

use std::sync::Mutex;
use std::time::Duration;

use ipc::{AppState, EngineToUi, PROTOCOL_VERSION, PopupView, Role, UiToEngine};
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, RunEvent, UserAttentionType, WebviewUrl,
    WebviewWindow, WebviewWindowBuilder, WindowEvent,
};
use tokio::sync::mpsc;

const MAIN: &str = "main";
const POPUP: &str = "popup";
/// The HA UI module's webview, a child of the main window showing the HA frontend.
const HA_VIEW: &str = "ha-ui";
/// If a page hasn't reported ready by then, show its window anyway.
const SHOW_FALLBACK: Duration = Duration::from_secs(3);
const POPUP_WIDTH: f64 = 380.0;
const POPUP_MAX_HEIGHT: f64 = 560.0;
const POPUP_MARGIN: f64 = 12.0;

#[cfg(windows)]
const ENGINE_EXE: &str = "ha-desktop-poc.exe";
#[cfg(not(windows))]
const ENGINE_EXE: &str = "ha-desktop-poc";

struct Shared {
    to_engine: mpsc::UnboundedSender<UiToEngine>,
    state: Mutex<Option<AppState>>,
    main: Mutex<PageWindow>,
    popup: Mutex<PopupState>,
    ha_view: Mutex<HaViewState>,
}

#[derive(Default)]
struct HaViewState {
    /// When the main window was last asked to open; the HA load time is measured from here.
    open_requested: Option<std::time::Instant>,
    /// The main window had to be created for that request.
    window_cold: bool,
    /// The HA address the view was created for.
    url: Option<String>,
}

#[derive(Default)]
struct PageWindow {
    /// The page in the window has loaded and rendered.
    ready: bool,
    /// Show the window as soon as the page is ready.
    show_pending: bool,
    /// The pending show had to create the window.
    created_for_show: bool,
}

#[derive(Default)]
struct PopupState {
    view: Option<PopupView>,
    page_ready: bool,
    /// The window was created for the current content (cold).
    created: bool,
}

impl Shared {
    fn send(&self, msg: UiToEngine) -> Result<(), String> {
        self.to_engine.send(msg).map_err(|_| "The engine is not connected.".to_string())
    }

    fn keep_ui_ready(&self) -> bool {
        self.state.lock().unwrap().as_ref().is_some_and(|s| s.settings.keep_ui_ready)
    }
}

fn main() {
    if !std::env::args().any(|a| a == "--from-engine") {
        // Started directly by the user: start the engine (or reach the running one),
        // which then starts the ui process itself.
        let exe = std::env::current_exe().expect("own path").with_file_name(ENGINE_EXE);
        if let Err(e) = std::process::Command::new(&exe).spawn() {
            eprintln!("could not start {}: {e}", exe.display());
            std::process::exit(1);
        }
        return;
    }

    let (to_engine, from_ui) = mpsc::unbounded_channel();
    let app = tauri::Builder::default()
        .manage(Shared {
            to_engine,
            state: Mutex::new(None),
            main: Mutex::new(PageWindow::default()),
            popup: Mutex::new(PopupState::default()),
            ha_view: Mutex::new(HaViewState::default()),
        })
        .invoke_handler(tauri::generate_handler![
            frontend_ready,
            get_state,
            engine_send,
            get_popup,
            popup_rendered,
            ha_view_bounds
        ])
        .setup(move |app| {
            tauri::async_runtime::spawn(engine_link(app.handle().clone(), from_ui));
            Ok(())
        })
        .on_window_event(|window, event| match event {
            WindowEvent::CloseRequested { api, .. } if window.label() == MAIN => {
                if window.state::<Shared>().keep_ui_ready() {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
            WindowEvent::Destroyed if window.label() == MAIN => {
                let shared = window.state::<Shared>();
                *shared.main.lock().unwrap() = PageWindow::default();
                shared.ha_view.lock().unwrap().url = None;
            }
            WindowEvent::Destroyed if window.label() == POPUP => {
                let shared = window.state::<Shared>();
                shared.popup.lock().unwrap().page_ready = false;
            }
            _ => {}
        })
        .build(tauri::generate_context!())
        .expect("building the ui failed");

    app.run(|app, event| {
        // The last window closed: exit, unless the ui should stay ready in the background.
        if let RunEvent::ExitRequested { code: None, api, .. } = event
            && app.state::<Shared>().keep_ui_ready()
        {
            api.prevent_exit();
        }
    });
}

async fn engine_link(app: AppHandle, mut from_ui: mpsc::UnboundedReceiver<UiToEngine>) {
    let stream = match ipc::connect().await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("cannot reach the engine: {e}");
            return app.exit(1);
        }
    };
    let (mut reader, mut writer) = ipc::split(stream);
    let hello = UiToEngine::Hello { role: Role::Ui, protocol_version: PROTOCOL_VERSION, pid: std::process::id() };
    if writer.send(&hello).await.is_err() {
        return app.exit(1);
    }
    tauri::async_runtime::spawn(async move {
        while let Some(msg) = from_ui.recv().await {
            if writer.send(&msg).await.is_err() {
                break;
            }
        }
    });
    loop {
        match reader.recv::<EngineToUi>().await {
            Ok(Some(msg)) => {
                if !on_engine_message(&app, msg) {
                    break;
                }
            }
            Ok(None) => break,
            Err(e) => {
                eprintln!("bad message from engine: {e}");
                break;
            }
        }
    }
    // Without the engine there is nothing to show.
    app.exit(0);
}

/// Returns false when the ui should exit.
fn on_engine_message(app: &AppHandle, msg: EngineToUi) -> bool {
    let shared = app.state::<Shared>();
    match msg {
        EngineToUi::Welcome { .. } => {}
        EngineToUi::Rejected { reason } => {
            eprintln!("engine refused this ui process: {reason}");
            return false;
        }
        EngineToUi::State(state) => {
            let was_keep_ready = shared.keep_ui_ready();
            let keep_ready = state.settings.keep_ui_ready;
            if let Some(w) = app.get_window(MAIN) {
                let _ = w.set_theme(window_theme(state.settings.theme));
            }
            // The HA UI module was switched off or the address cleared: remove its view.
            let ha_enabled = state.modules.iter().any(|m| m.id == "ha-ui" && m.enabled);
            if (!ha_enabled || state.settings.ha_url.is_none())
                && let Some(v) = app.get_webview(HA_VIEW)
            {
                let _ = v.close();
                shared.ha_view.lock().unwrap().url = None;
            }
            let _ = app.emit_to(MAIN, "engine://state", &state);
            *shared.state.lock().unwrap() = Some(state);
            let visible = app.webview_windows().values().any(|w| w.is_visible().unwrap_or(false));
            if was_keep_ready && !keep_ready && !visible {
                // "Keep UI ready" switched off while nothing is shown.
                return false;
            }
        }
        EngineToUi::ShowMainWindow => show_main(app),
        EngineToUi::PreloadWindows => {
            if let Err(e) = main_window(app) {
                eprintln!("preloading the main window failed: {e}");
            }
            if let Err(e) = popup_window(app, false) {
                eprintln!("preloading the popup failed: {e}");
            }
        }
        EngineToUi::Popup(view) => update_popup(app, view),
        EngineToUi::Error { context, message } => {
            let _ = app.emit_to(MAIN, "engine://error", serde_json::json!({ "context": context, "message": message }));
        }
        EngineToUi::Shutdown => return false,
    }
    true
}

fn window_theme(theme: ipc::Theme) -> Option<tauri::Theme> {
    match theme {
        ipc::Theme::System => None,
        ipc::Theme::Light => Some(tauri::Theme::Light),
        ipc::Theme::Dark => Some(tauri::Theme::Dark),
    }
}

fn current_theme(app: &AppHandle) -> ipc::Theme {
    app.state::<Shared>().state.lock().unwrap().as_ref().map(|s| s.settings.theme).unwrap_or_default()
}

// ---- main window ----

/// Returns the main window, creating it hidden if needed.
/// It is a `Window`, not a `WebviewWindow`: once the HA UI view is added it holds two webviews,
/// and Tauri no longer treats it as a single-webview window.
fn main_window(app: &AppHandle) -> tauri::Result<(tauri::Window, bool)> {
    if let Some(w) = app.get_window(MAIN) {
        return Ok((w, false));
    }
    let w = WebviewWindowBuilder::new(app, MAIN, WebviewUrl::App("index.html".into()))
        .title("HA Desktop")
        .inner_size(1000.0, 700.0)
        .min_inner_size(640.0, 480.0)
        .theme(window_theme(current_theme(app)))
        .visible(false)
        .build()?;
    Ok((w.as_ref().window(), true))
}

fn show_main(app: &AppHandle) {
    let (window, created) = match main_window(app) {
        Ok(w) => w,
        Err(e) => return eprintln!("creating the main window failed: {e}"),
    };
    let shared = app.state::<Shared>();
    {
        let mut ha = shared.ha_view.lock().unwrap();
        ha.open_requested = Some(std::time::Instant::now());
        ha.window_cold = created;
    }
    let mut main = shared.main.lock().unwrap();
    if main.ready {
        drop(main);
        reveal(&window, true);
        let _ = shared.send(UiToEngine::WindowShown { cold: false });
        return;
    }
    main.show_pending = true;
    main.created_for_show |= created;
    drop(main);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(SHOW_FALLBACK).await;
        let shared = app.state::<Shared>();
        let (pending, cold) = {
            let mut main = shared.main.lock().unwrap();
            (std::mem::take(&mut main.show_pending), std::mem::take(&mut main.created_for_show))
        };
        if pending && let Some(w) = app.get_window(MAIN) {
            eprintln!("main window page did not report ready, showing it anyway");
            reveal(&w, true);
            let _ = shared.send(UiToEngine::WindowShown { cold });
        }
    });
}

fn reveal(window: &tauri::Window, focus: bool) {
    let _ = window.unminimize();
    let _ = window.show();
    if focus {
        let _ = window.set_focus();
    }
}

// ---- custom notification popup (option A) ----

/// Returns the popup window, creating it hidden if needed.
fn popup_window(app: &AppHandle, take_focus: bool) -> tauri::Result<(WebviewWindow, bool)> {
    if let Some(w) = app.get_webview_window(POPUP) {
        return Ok((w, false));
    }
    let w = WebviewWindowBuilder::new(app, POPUP, WebviewUrl::App("popup.html".into()))
        .title("HA Desktop notifications")
        .inner_size(POPUP_WIDTH, 160.0)
        .theme(window_theme(current_theme(app)))
        .decorations(false)
        .resizable(false)
        .maximizable(false)
        .minimizable(false)
        .skip_taskbar(false)
        .focused(take_focus)
        .visible(false)
        .build()?;
    Ok((w, true))
}

fn update_popup(app: &AppHandle, view: PopupView) {
    let shared = app.state::<Shared>();
    if view.items.is_empty() {
        shared.popup.lock().unwrap().view = None;
        if let Some(w) = app.get_webview_window(POPUP) {
            if shared.keep_ui_ready() {
                let _ = w.hide();
                let _ = app.emit_to(POPUP, "engine://popup", &view);
            } else {
                let _ = w.close();
            }
        }
        return;
    }
    let (window, created) = match popup_window(app, view.take_focus) {
        Ok(w) => w,
        Err(e) => return eprintln!("creating the popup failed: {e}"),
    };
    let _ = window.set_theme(window_theme(view.theme));
    let _ = window.set_always_on_top(view.always_on_top);
    let mut p = shared.popup.lock().unwrap();
    p.created |= created;
    p.view = Some(view.clone());
    let ready = p.page_ready;
    drop(p);
    if ready {
        let _ = app.emit_to(POPUP, "engine://popup", &view);
    }
    // Otherwise the page pulls it with `get_popup` when it loads.
}

/// Bottom-right corner of the primary monitor's work area.
fn place_popup(app: &AppHandle, window: &WebviewWindow, css_height: f64) {
    let Ok(Some(monitor)) = app.primary_monitor() else { return };
    let scale = monitor.scale_factor();
    let height = css_height.clamp(80.0, POPUP_MAX_HEIGHT);
    let size = PhysicalSize::new((POPUP_WIDTH * scale) as u32, (height * scale) as u32);
    let area = monitor.work_area();
    let margin = (POPUP_MARGIN * scale) as i32;
    let x = area.position.x + area.size.width as i32 - size.width as i32 - margin;
    let y = area.position.y + area.size.height as i32 - size.height as i32 - margin;
    let _ = window.set_size(size);
    let _ = window.set_position(PhysicalPosition::new(x, y));
}

// ---- commands called by the pages ----

/// The main window's page has loaded and rendered.
#[tauri::command]
fn frontend_ready(webview: tauri::Webview, shared: tauri::State<'_, Shared>) {
    if webview.label() != MAIN {
        return;
    }
    let window = webview.window();
    let mut main = shared.main.lock().unwrap();
    main.ready = true;
    if std::mem::take(&mut main.show_pending) {
        let cold = std::mem::take(&mut main.created_for_show);
        drop(main);
        reveal(&window, true);
        let _ = shared.send(UiToEngine::WindowShown { cold });
    }
}

#[tauri::command]
fn get_state(shared: tauri::State<'_, Shared>) -> Option<AppState> {
    shared.state.lock().unwrap().clone()
}

/// Forwards a request from a page to the engine. Each window may only send its own kinds.
#[tauri::command]
fn engine_send(webview: tauri::Webview, msg: UiToEngine, shared: tauri::State<'_, Shared>) -> Result<(), String> {
    let allowed = match webview.label() {
        MAIN => matches!(
            msg,
            UiToEngine::GetState
                | UiToEngine::SetModuleEnabled { .. }
                | UiToEngine::UpdateSettings { .. }
                | UiToEngine::SignInBrowser
                | UiToEngine::SignInToken { .. }
                | UiToEngine::CancelSignIn
                | UiToEngine::SignOut
                | UiToEngine::UpdateNotifications { .. }
                | UiToEngine::PauseNotifications { .. }
                | UiToEngine::ResumeNotifications
                | UiToEngine::TestNotification
                | UiToEngine::PluginUiAction { .. }
                | UiToEngine::PluginSetEnabled { .. }
                | UiToEngine::PluginApprove { .. }
                | UiToEngine::PluginRevoke { .. }
                | UiToEngine::PluginSaveSettings { .. }
                | UiToEngine::PluginRemove { .. }
                | UiToEngine::PluginFetchRepo { .. }
                | UiToEngine::PluginInstall { .. }
                | UiToEngine::Quit
        ),
        POPUP => matches!(msg, UiToEngine::DismissPopupItem { .. } | UiToEngine::ClearPopup),
        _ => false,
    };
    if !allowed {
        return Err("not allowed from this window".into());
    }
    shared.send(msg)
}

/// The popup page loaded: give it the current content.
#[tauri::command]
fn get_popup(webview: tauri::Webview, shared: tauri::State<'_, Shared>) -> Option<PopupView> {
    if webview.label() != POPUP {
        return None;
    }
    let mut p = shared.popup.lock().unwrap();
    p.page_ready = true;
    p.view.clone()
}

/// The popup page rendered `ids` and needs `height` CSS pixels: size, place and show it.
#[tauri::command]
fn popup_rendered(app: AppHandle, window: WebviewWindow, ids: Vec<String>, height: f64, shared: tauri::State<'_, Shared>) {
    if window.label() != POPUP {
        return;
    }
    let (take_focus, cold) = {
        let mut p = shared.popup.lock().unwrap();
        let Some(view) = p.view.as_ref() else { return };
        (view.take_focus, std::mem::take(&mut p.created))
    };
    place_popup(&app, &window, height);
    let was_visible = window.is_visible().unwrap_or(false);
    reveal(&window.as_ref().window(), take_focus);
    // Windows keeps a window shown without focus behind the active window. Raise it by making it
    // topmost for a moment, then go back to the setting: it ends up in front without staying pinned.
    let always_on_top = shared.popup.lock().unwrap().view.as_ref().is_some_and(|v| v.always_on_top);
    let _ = window.set_always_on_top(true);
    if !always_on_top {
        let _ = window.set_always_on_top(false);
    }
    if !was_visible {
        let _ = window.request_user_attention(Some(UserAttentionType::Informational));
    }
    let _ = shared.send(UiToEngine::PopupShown { ids, cold });
}

// ---- HA UI module ----

/// The main window's HA page is visible (or not) at this rectangle (CSS pixels). Creates, moves,
/// shows or hides the child webview with the HA frontend. HA is untrusted remote content: the
/// view gets no app commands (no capability lists it) and stays on the HA address.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn ha_view_bounds(
    app: AppHandle,
    webview: tauri::Webview,
    visible: bool,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    shared: tauri::State<'_, Shared>,
) -> Result<(), String> {
    let r = place_ha_view(&app, &webview, visible, x, y, width, height, &shared);
    if let Err(e) = &r {
        eprintln!("HA UI view: {e}");
    }
    r
}

#[allow(clippy::too_many_arguments)]
fn place_ha_view(
    app: &AppHandle,
    page: &tauri::Webview,
    visible: bool,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    shared: &Shared,
) -> Result<(), String> {
    if page.label() != MAIN {
        return Err("not allowed from this window".into());
    }
    if !visible {
        if let Some(v) = app.get_webview(HA_VIEW) {
            let _ = v.hide();
        }
        return Ok(());
    }
    let url = {
        let state = shared.state.lock().unwrap();
        let state = state.as_ref().ok_or("not connected to the engine")?;
        if !state.modules.iter().any(|m| m.id == "ha-ui" && m.enabled) {
            return Err("The Home Assistant UI module is off.".into());
        }
        state.settings.ha_url.clone().ok_or("Enter the Home Assistant address in Settings first.")?
    };
    let bounds = tauri::Rect {
        position: tauri::LogicalPosition::new(x, y).into(),
        size: tauri::LogicalSize::new(width.max(1.0), height.max(1.0)).into(),
    };
    let mut ha = shared.ha_view.lock().unwrap();
    if let Some(v) = app.get_webview(HA_VIEW) {
        if ha.url.as_deref() != Some(url.as_str()) {
            let parsed = tauri::Url::parse(&url).map_err(|e| e.to_string())?;
            v.navigate(parsed).map_err(|e| e.to_string())?;
            ha.url = Some(url);
        }
        v.set_bounds(bounds).map_err(|e| e.to_string())?;
        v.show().map_err(|e| e.to_string())?;
        return Ok(());
    }
    let parsed = tauri::Url::parse(&url).map_err(|e| e.to_string())?;
    let origin = parsed.origin();
    let started = ha.open_requested.take().unwrap_or_else(std::time::Instant::now);
    let window_cold = std::mem::take(&mut ha.window_cold);
    ha.url = Some(url);
    // Keep `ha` locked until the view exists, so a second call doesn't create it again.
    let reported = std::sync::atomic::AtomicBool::new(false);
    let to_engine = shared.to_engine.clone();
    let builder = tauri::webview::WebviewBuilder::new(HA_VIEW, WebviewUrl::External(parsed))
        // Stay on the HA address; anything else (links to docs, other sites) is not opened here.
        .on_navigation(move |u| u.origin() == origin)
        .on_page_load(move |_view, payload| {
            if payload.event() == tauri::webview::PageLoadEvent::Finished
                && !reported.swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                let ms = started.elapsed().as_secs_f64() * 1000.0;
                let _ = to_engine.send(UiToEngine::HaUiLoaded { ms, window_cold });
            }
        });
    let main = page.window();
    main.add_child(builder, bounds.position, bounds.size).map_err(|e| e.to_string())?;
    drop(ha);
    Ok(())
}
