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

## Phase 1 (integration)

### P1-1. Who may use a `client_id`

- **What:** a desktop belongs to the HA user who registered it and to the login (refresh token) of that
  connection. Subscribe and ack must come from that login. Another login of the same user may register
  again, which moves the desktop to the new login. Another user gets `unauthorized`.
- **Why:** stops other users taking over a desktop, while allowing a fresh sign-in.
- **Alternatives:** check only the user.

### P1-2. Revoke, and how a revoked desktop comes back

- **What:** the revoke button deletes the desktop's refresh token (HA then closes its connection) and marks
  it revoked; the device stays. Logins that existed at revoke time get `revoked`. A login created after the
  revoke clears it.
- **Why:** the client picks its own `client_id`, so banning one adds no security. A fresh login needs the
  password, which is what revoking is meant to force. "Revoke after 30 days" automations keep working
  without manual unblocking.
- **Alternatives:** a permanent ban with an unblock option.

### P1-3. Deleting the device in HA

- **What:** also deletes the desktop's token and marks the `client_id` removed. Older logins get
  `device_removed`; a fresh login registers it as a new device.
- **Why:** a deleted desktop must not quietly come back, and no orphaned login should remain.

### P1-4. One time limit per notification, resend every 5 s

- **What:** a notification lives at most the queue time (default 60 s, integration option) from creation,
  whether queued or waiting for ack. Unacked notifications are resent 5 s after their last send and go back to
  the queue on disconnect. The 50-item cap counts queued and unacked together.
- **Why:** a late doorbell alert is worse than none (reasoning 2.13).

### P1-5. Protocol details

- `protocol_version` may be an integer or `"1.x"`; only the major part is checked. Unknown fields are accepted.
- Register creates the entities' registry entries first, so its result has the real entity ids.
- Ack returns `{"acknowledged": bool}` and can be repeated. Timestamps are ISO UTC with `Z`; title may be null.
- A new subscribe replaces the old one. The server ends a subscription with an error (`revoked`,
  `device_removed`, `not_loaded`).
- The connected sensor has `registered_at` and `login_at` attributes for revoke automations; last active is
  stored on disk.
- Options apply without reloading, so connected desktops stay connected. Single instance via
  `single_config_entry`.

### P1-6. Distribution through the built-in Marketplace

- **What:** HA 2026.11 replaced HACS with the built-in Marketplace (same `hacs.json` and validation). The
  integration repo ships `hacs.json`, `version` and `issue_tracker` in the manifest, `translations/en.json`
  (no `strings.json`, as for custom integrations), `brand/icon.png`, and CI running hassfest, the HACS action
  and pytest. The HACS action needs GitHub topics on the repo.
- **Why:** the Marketplace is how users install custom integrations now. Custom repositories need a GitHub
  connection in the Marketplace.

### P1-7. Tests on Windows

- **What:** `pytest-homeassistant-custom-component` doesn't import on Windows, so the test `conftest.py`
  stubs the Linux-only modules and allows sockets on 127.0.0.1. CI runs the tests on Linux as normal.

### P1-8. Live acceptance on the demo instance

- **Result:** installed through the Marketplace (custom repository, installed from the default branch since
  there is no release yet), set up, and `scripts/test_client.py ... acceptance` passed 17 of 17 against HA
  2026.12.1 at `http://192.168.2.181`: register, push (about 3 ms from the service call to the event at the
  client), ack, resend after 5 s, queue across a disconnect, last active, and revoke (connection closed,
  token removed, re-register rejected).

## Checkpoint 1 (owner answers)

- **Keep UI ready:** stays an option, off by default; phase 2 measures what it gains for custom popups.
- **Revoked desktops** come back by signing in again (no permanent ban). Something else may be considered later.
- **Deleting the device** also deletes its login; a fresh sign-in registers a new device, named after the
  desktop name setting (default: the computer name).
- **Integration release:** parked until everything is tested. Installed from the default branch until then.

## Phase 2

### P2-1. Login method: browser sign-in works (open decision 4)

- **What:** method 1 from design 6.2. The engine listens on `127.0.0.1:<random port>`, opens the default browser at
  HA's `/auth/authorize` with `client_id=http://127.0.0.1:<port>/`, `redirect_uri=http://127.0.0.1:<port>/callback`
  and PKCE (S256), and exchanges the code for tokens. The token paste stays as the fallback. Sign-in through the HA
  UI module (method 2) is not needed.
- **Why it works:** HA accepts a redirect URI on the same scheme, host and port as the client id (loopback
  addresses are allowed), and HA 2026.12 supports PKCE for native apps (RFC 8252). Checked on HA 2026.12.1 with
  the API and with a real browser on HA's sign-in page, which shows "You're about to give http://127.0.0.1:<port>/
  access". HA requires the same client id for refreshing, so it is saved with the refresh token.
- **Note:** the HA sign-in page shows the loopback address as the app name. A nicer name would need an
  `https://` client id with app metadata, which is post-POC.
- **Alternatives:** a fixed loopback port (fails when the port is taken); the HA UI module's webview.

### P2-2. Revoked or rejected login

- **What:** if HA rejects the credentials (`auth_invalid`, `invalid_grant` on refresh, or `revoked`,
  `device_removed`, `unauthorized` from the integration), the engine stops reconnecting, deletes the saved login,
  shows "This desktop was signed out from Home Assistant" with "Sign in again", and shows a native notification
  saying so. A login that is rejected before it ever connected (wrong token) shows "Home Assistant rejected the
  sign-in" instead.
- **Why:** design 6.2. The notification is there because notifications-only users may not open the window for days.

### P2-3. Reconnect, wake from sleep, network changes

- **What:** backoff 1, 2, 4 ... 60 s with +/-20 % jitter, reset after a connection succeeded. Ping every 30 s; no
  pong within 10 s means reconnect. Wake from sleep is detected by the wall clock jumping ahead of a 2 s tick, which
  triggers an immediate reconnect, also while waiting to retry.
- **Not done:** OS network-change events (Windows `NotifyAddrChange`, NetworkManager on Linux). The ping covers dead
  connections within 40 s and the wake check covers sleep. Can be added if needed.
- **Tested:** unit tests with a fake HA (drop, reconnect, revoke); live HA restart reconnected in 21 s.

### P2-4. Changing settings while signed in

- A new HA address signs out (the login belongs to the old server; its refresh token is deleted there).
- A new desktop name reconnects and registers again; a rename done in HA still wins.
- Switching the notifications module off reconnects without the notification subscription, so HA queues and then
  drops notifications for this desktop as for an offline one.

### P2-5. Notifications module

- **What:** every notification is acked, including duplicates (HA resends until acked) and paused ones. Ids are
  de-duplicated (last 1000). Title and message are cleaned of control characters, capped (200 and 4000 characters)
  and rendered as plain text. A missing title shows "Home Assistant". The last 20 notifications are listed on the
  module page with what happened to them (in memory only).
- **Pause:** 1 hour, until tomorrow (the next local midnight), until resumed. Saved in settings, so it survives
  restarts.
- **Native on Windows:** WinRT toasts via `tauri-winrt-notification`, with the app's own AppUserModelID registered
  under `HKCU\Software\Classes\AppUserModelId` (display name "HA Desktop" and icon), so toasts are not attributed to
  another app. Linux uses the D-Bus notification service (`notify-rust`).
- **Test button** on the module page shows a local notification in the current style without HA.

### P2-6. Custom popup (option A, open decision 2)

- **What:** the engine starts the ui process, which creates a frameless popup window (380 px wide, height from its
  content up to 560 px) at the bottom right of the primary monitor's work area. It doesn't take focus and isn't
  always on top unless those settings are on, and it flashes the taskbar entry when it appears. Notifications stack,
  newest first, each with a close button, plus "Clear all"; long messages are cut to 3 lines with "Show more". The
  engine owns the list, so it survives the ui process restarting. When the list is empty the popup closes, and the
  ui process exits if nothing else is shown.
- **Result:** 460 ms median with the ui cold, under the 500 ms limit, so option B is not built.
- **"Keep UI ready"** now preloads both the main window and the popup hidden (94 MB).

### P2-7. Control messages from any local client of the same user

- **What:** the engine accepts control messages (settings, sign-in, notification settings) from any connection
  that passed the IPC checks, not only from the ui process. Messages that report what the ui drew (`WindowShown`,
  `PopupShown`) still come only from the ui.
- **Why:** the pipe already admits only the local user, who could also connect as "ui", so the restriction added no
  security. This lets the live test script drive the engine.
- **Test hook:** `HA_DESKTOP_POC_NO_BROWSER=1` stops the engine opening the browser at sign-in; the sign-in address is
  in the state (and shown in the settings page) so a test, or a user whose browser didn't open, can use it.
