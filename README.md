# HA Desktop POC

A proof of concept for a modular Home Assistant desktop app. It is an experiment to make
the idea concrete for discussion and design work, not a product.

- The app is a framework: everything it does comes from **modules** that can be switched on or off.
- An always-running **engine** (Rust, no browser engine) holds the Home Assistant connection,
  modules, plugins and settings.
- A separate **ui** process (Tauri 2) starts only when something needs to be shown and exits
  when nothing is shown, unless "Keep UI ready" is on.

Related repos:

- [ha-desktop-poc-integration](https://github.com/abb848/ha-desktop-poc-integration): the Home Assistant custom integration
- [ha-desktop-poc-demo-plugin](https://github.com/abb848/ha-desktop-poc-demo-plugin): the Python demo plugin

## Status

| Phase | What | State |
|---|---|---|
| 0 | Skeleton: engine and ui processes, IPC, single instance, main window, measurements | done |
| 1 | Home Assistant integration (separate repo) | done |
| 2 | HA connection, browser sign-in, notifications module (native and custom popup) | done |
| 3 | HA UI module (HA frontend in the main window) | done |
| 4 | Plugin API (WIT), Wasm plugin host, Rust test plugin | done |
| 5 | Plugin install from GitHub, Python demo plugin | next |
| 6 | Linux check and write-up | |

Measurements: [docs/measurements.md](docs/measurements.md). Decisions: [docs/decisions.md](docs/decisions.md).

## Layout

```
Cargo.toml                 workspace
wit/                       plugin API definition (WIT), phase 4
crates/
  engine/                  binary ha-desktop-poc: the engine process
  ui/                      binary ha-desktop-poc-ui: the Tauri ui process
  ipc/                     engine <-> ui messages and local transport
  plugin-host/             Wasm runtime, permissions, plugin lifecycle (phase 4)
  ha-client/               HA WebSocket client (phase 2)
  modules/notifications/   built-in notifications module (phase 2)
  modules/ha-ui/           built-in HA UI module (phase 3)
test-plugins/              Rust test plugin (phase 4)
docs/                      measurements and decisions
scripts/                   measurement scripts
```

## Build and run

Requirements on Windows: Rust (stable, MSVC), Visual Studio C++ build tools, WebView2 runtime.
On Linux, the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/) (WebKitGTK and friends).

```powershell
cargo build --release
.\target\release\ha-desktop-poc.exe              # start the engine and open the main window
.\target\release\ha-desktop-poc.exe              # again: opens/focuses the main window of the running engine
.\target\release\ha-desktop-poc.exe --background # start without a window (used by "start with the OS")
.\target\release\ha-desktop-poc.exe --quit       # quit a running engine
```

Starting `ha-desktop-poc-ui.exe` directly starts the engine, which then starts the ui.

Set `HA_DESKTOP_POC_PROFILE=<name>` to run a separate instance with its own settings and IPC
endpoint (used by the measurement script). `HA_DESKTOP_POC_LOG=debug` raises the log level.

Files (Windows paths; Linux uses the XDG equivalents):

- Settings: `%APPDATA%\abb848\HA Desktop POC\config\settings.json`
- Log: `%LOCALAPPDATA%\abb848\HA Desktop POC\data\logs\engine.log`
- Timing records: `%LOCALAPPDATA%\abb848\HA Desktop POC\data\metrics.jsonl`
- Saved login: `%APPDATA%\abb848\HA Desktop POC\config\login.dat` (encrypted with DPAPI on Windows, mode 0600 elsewhere)

## Tests and measurements

```powershell
cargo test --workspace
cargo clippy --workspace --all-targets
cargo build --release; .\scripts\measure-phase0.ps1 -Runs 5
# Phase 2, against a real HA with the integration set up (admin account for the script's own calls):
python scripts\live-phase2.py --url http://192.168.2.181 --username <user> --password <password>
```
