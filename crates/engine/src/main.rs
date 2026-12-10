// Release builds have no console window on Windows; logs go to the log file.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod credentials;
mod launcher;
mod metrics;
mod modules;
mod paths;
mod platform;
mod settings;
mod tray;

use anyhow::Result;
use tracing::{error, info};

#[derive(Debug, Default, Clone, Copy)]
pub struct Args {
    /// Start without opening the main window (used for "start with the OS").
    pub background: bool,
    /// Ask a running engine to quit, then exit.
    pub quit: bool,
}

fn parse_args() -> Args {
    let mut args = Args::default();
    for a in std::env::args().skip(1) {
        match a.as_str() {
            "--background" => args.background = true,
            "--quit" => args.quit = true,
            other => eprintln!("ignoring unknown argument {other}"),
        }
    }
    args
}

fn main() -> Result<()> {
    let args = parse_args();
    let paths = paths::Paths::new()?;
    paths::init_logging(&paths)?;

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(async move {
        match ipc::Listener::bind() {
            Ok(listener) => {
                if args.quit {
                    info!("--quit given but no engine was running");
                    return Ok(());
                }
                info!(version = env!("CARGO_PKG_VERSION"), pid = std::process::id(), "engine starting");
                let result = app::run(listener, paths, args).await;
                if let Err(e) = &result {
                    error!("engine stopped with error: {e:#}");
                }
                result
            }
            Err(ipc::BindError::AlreadyRunning(_)) => launcher::run(args).await,
            Err(ipc::BindError::Io(e)) => Err(e.into()),
        }
    })
}
