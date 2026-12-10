// Release builds have no console window on Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

//! The ui process. Started by the engine with `--from-engine`, draws whatever the engine
//! asks for, and exits when nothing is shown (unless "keep UI ready" is on).

use std::sync::Mutex;
use std::time::Duration;

use ipc::{AppState, EngineToUi, PROTOCOL_VERSION, Role, SettingsPatch, UiToEngine};
use tauri::{AppHandle, Emitter, Manager, RunEvent, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent};
use tokio::sync::mpsc;

const MAIN: &str = "main";
/// If the page hasn't reported ready by then, show the window anyway.
const SHOW_FALLBACK: Duration = Duration::from_secs(3);

#[cfg(windows)]
const ENGINE_EXE: &str = "ha-desktop-poc.exe";
#[cfg(not(windows))]
const ENGINE_EXE: &str = "ha-desktop-poc";

struct Shared {
    to_engine: mpsc::UnboundedSender<UiToEngine>,
    state: Mutex<Option<AppState>>,
    main: Mutex<MainWindow>,
}

#[derive(Default)]
struct MainWindow {
    /// The page in the main window has loaded and painted.
    ready: bool,
    /// Show the window as soon as the page is ready.
    show_pending: bool,
    /// The pending show had to create the window.
    created_for_show: bool,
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
        .manage(Shared { to_engine, state: Mutex::new(None), main: Mutex::new(MainWindow::default()) })
        .invoke_handler(tauri::generate_handler![
            frontend_ready,
            get_state,
            set_module_enabled,
            update_settings,
            quit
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
                *window.state::<Shared>().main.lock().unwrap() = MainWindow::default();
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
            let _ = app.emit("engine://state", &state);
            *shared.state.lock().unwrap() = Some(state);
            let visible = app.get_webview_window(MAIN).is_some_and(|w| w.is_visible().unwrap_or(false));
            if was_keep_ready && !keep_ready && !visible {
                // "Keep UI ready" switched off while nothing is shown.
                return false;
            }
        }
        EngineToUi::ShowMainWindow => show_main(app),
        EngineToUi::PreloadMainWindow => {
            if let Err(e) = main_window(app) {
                eprintln!("preloading the main window failed: {e}");
            }
        }
        EngineToUi::Error { context, message } => {
            let _ = app.emit("engine://error", serde_json::json!({ "context": context, "message": message }));
        }
        EngineToUi::Shutdown => return false,
    }
    true
}

/// Returns the main window, creating it hidden if needed.
fn main_window(app: &AppHandle) -> tauri::Result<(WebviewWindow, bool)> {
    if let Some(w) = app.get_webview_window(MAIN) {
        return Ok((w, false));
    }
    let w = WebviewWindowBuilder::new(app, MAIN, WebviewUrl::App("index.html".into()))
        .title("HA Desktop")
        .inner_size(1000.0, 700.0)
        .min_inner_size(640.0, 480.0)
        .visible(false)
        .build()?;
    Ok((w, true))
}

fn show_main(app: &AppHandle) {
    let (window, created) = match main_window(app) {
        Ok(w) => w,
        Err(e) => return eprintln!("creating the main window failed: {e}"),
    };
    let shared = app.state::<Shared>();
    let mut main = shared.main.lock().unwrap();
    if main.ready {
        drop(main);
        reveal(&window);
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
        if pending && let Some(w) = app.get_webview_window(MAIN) {
            eprintln!("main window page did not report ready, showing it anyway");
            reveal(&w);
            let _ = shared.send(UiToEngine::WindowShown { cold });
        }
    });
}

fn reveal(window: &WebviewWindow) {
    let _ = window.unminimize();
    let _ = window.show();
    let _ = window.set_focus();
}

// ---- commands called by the page ----

/// The page has loaded and painted its first frame.
#[tauri::command]
fn frontend_ready(window: WebviewWindow, shared: tauri::State<'_, Shared>) {
    if window.label() != MAIN {
        return;
    }
    let mut main = shared.main.lock().unwrap();
    main.ready = true;
    if std::mem::take(&mut main.show_pending) {
        let cold = std::mem::take(&mut main.created_for_show);
        drop(main);
        reveal(&window);
        let _ = shared.send(UiToEngine::WindowShown { cold });
    }
}

#[tauri::command]
fn get_state(shared: tauri::State<'_, Shared>) -> Option<AppState> {
    shared.state.lock().unwrap().clone()
}

#[tauri::command]
fn set_module_enabled(id: String, enabled: bool, shared: tauri::State<'_, Shared>) -> Result<(), String> {
    shared.send(UiToEngine::SetModuleEnabled { id, enabled })
}

#[tauri::command]
fn update_settings(patch: SettingsPatch, shared: tauri::State<'_, Shared>) -> Result<(), String> {
    shared.send(UiToEngine::UpdateSettings { patch })
}

#[tauri::command]
fn quit(shared: tauri::State<'_, Shared>) -> Result<(), String> {
    shared.send(UiToEngine::Quit)
}
