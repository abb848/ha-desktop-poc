# Decisions

Decisions made while building the POC that the design did not settle, or that change it.
Each entry: what, why, alternatives. Newest phase last.

## Setup

### S1. Test Home Assistant instance

- **What:** all live tests run against the owner's demo instance at `http://192.168.2.181` (port 80,
  HA 2026.12.1), with a demo account. Credentials stay outside the repos.
- **Why:** the owner asked to test only against this instance, which can be restarted and changed freely.
- **Alternatives:** a Docker HA on the development PC (offered, not wanted).

### S2. Saved login: the app's own file instead of the OS credential store (owner decision)

- **What:** the engine saves its Home Assistant login in its own file in the app's config folder.
  On Windows the file is encrypted with DPAPI (tied to the Windows user). On Linux and macOS it is
  a plain file readable only by the user (mode 0600). No `keyring` crate, nothing in Windows
  Credential Manager. This changes design sections 6.2 and 13 ("OS credential store"). Still never
  logged, never sent to the ui process or plugins.
- **Why:** owner decision. It is what Chrome, Edge, Slack and Teams do on Windows, works the same
  on every platform with no external dependency, and Linux setups without a Secret Service are
  common. Encryption strength doesn't matter much for the POC.
- **Alternatives:** OS credential stores via `keyring` (the original design), a plain file on every OS.

## Phase 0

### P0-1. Engine <-> ui IPC: newline-delimited JSON over a per-user pipe or socket

- **What:** one JSON object per line, at most 1 MB per message, types in the `ipc` crate.
  Windows: named pipe `\\.\pipe\ha-desktop-poc-<user>` whose DACL grants access only to the current
  user's SID, with remote clients rejected. Linux/macOS: Unix socket in `$XDG_RUNTIME_DIR` (or the temp
  folder with the uid in the name), mode 0600, and every peer's uid is checked.
  Every connection starts with `Hello { role, protocol_version, pid }`; wrong versions are rejected.
- **Why:** simple to debug, no extra dependencies, and the OS enforces "local user only".
- **Alternatives:** gRPC or a binary format (more tooling, no benefit at this message rate); TCP on
  localhost (any local user could connect).

### P0-2. Single instance through the IPC endpoint

- **What:** the engine owns the pipe (`first_pipe_instance`) or socket. If it can't, another engine is
  running, so the process acts as a launcher: it sends `OpenMainWindow` (or `Quit` with `--quit`) and exits.
- **Why:** one mechanism for both "only one engine" and "launching again opens the main window", in the
  engine (which owns the app), not in the ui.
- **Alternatives:** a named mutex plus a separate channel; Tauri's single-instance plugin (lives in the ui
  process, which isn't always running).

### P0-3. Binaries

- **What:** the engine binary is `ha-desktop-poc` (what the user starts). The ui binary is
  `ha-desktop-poc-ui`, started by the engine with `--from-engine`. If a user starts the ui binary directly,
  it starts the engine and exits, and the engine starts the ui.
- **Why:** there is only ever one entry point and one engine.

### P0-4. Frontend without Node or a bundler

- **What:** the main window is plain HTML, CSS and JavaScript in `crates/ui/dist`, embedded in the ui
  binary. Engine data is rendered with `textContent` only. A strict CSP allows only the app's own files.
- **Why:** smallest and fastest to start, no JS toolchain, easy to keep plain-text-only rendering.
- **Alternatives:** Svelte, React or Vue with Vite. Can be added later if the UI grows.

### P0-5. Main window is created hidden and shown when its page is ready

- **What:** the ui creates the main window invisible and shows it when the page calls `frontend_ready`
  after rendering (with a 3 s fallback). The engine times open requests to this point.
- **Why:** no white flash, and the measurement means "usable", not just "a window exists".

### P0-6. "Keep UI ready" keeps the main window created but hidden

- **What:** with the setting on, the engine starts the ui at startup, the ui preloads the main window
  hidden, and closing the window hides it instead of exiting. Turning the setting off while nothing is
  shown makes the ui exit.
- **Why:** fastest possible open (30 ms), which is the point of the setting.
- **Alternatives:** keep only the ui process alive without a window (probably less memory, slower open).
  Worth measuring in phase 2 together with popups if the 87 MB cost is a concern.

### P0-7. Engine runs on a single-threaded async runtime

- **What:** tokio `current_thread` runtime.
- **Why:** lowest memory and thread count for an always-running process; the engine is I/O bound.
- **Alternatives:** the multi-threaded runtime. Plugin execution (phase 4) can use blocking threads if needed.

### P0-8. Separate profiles for tests and measurements

- **What:** `HA_DESKTOP_POC_PROFILE=<name>` gives the engine its own settings folder, log, autostart entry
  and IPC endpoint.
- **Why:** measurements and integration tests run next to a normal install without touching it.

### P0-9. Start with the OS

- **What:** Windows: a value in `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`. Linux: an XDG autostart
  `.desktop` file. Both start the engine with `--background`. macOS returns "not available in the POC".
- **Why:** per-user, no installer needed, easy to remove.

### P0-10. Versions

- **What:** Rust edition 2024, Tauri 2 (Tauri 3 is in alpha; the design says Tauri 2).
