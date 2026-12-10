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

## Checkpoint 2 (owner feedback) and follow-up changes

### C2-1. Tray icon (open decision 1, partly)

- **What:** the engine shows one tray icon (placeholder: a circle, blue connected, grey connecting, orange
  problem). Left click opens the main window. The menu has the status line, the pause state, Open HA Desktop,
  Pause notifications (1 hour, until tomorrow, until I resume), Resume, and Quit. Drawn natively with
  `tray-icon` on its own thread (Win32 message loop); about 1 MB. Linux comes in phase 6.
- **Why:** owner: an app running in the background with no visible sign is not acceptable.
- **Still open:** final icon artwork and how modules add their own titled sections (`ui.tray` capability, phase 4).

### C2-2. Native custom popup (option B, open decision 2 closed)

- **What:** the notifications module draws the custom popup in the engine with Slint (software renderer, winit
  backend) on its own thread. The window is created hidden at engine start. No browser engine is involved. The
  ui-process popup (option A) stays only as a fallback if the native popup can't start.
- **Why:** owner: the first popup is the one that matters (a single doorbell ring) and 738 to 842 ms was too
  slow. Native: 20 ms for the first popup after start, about 11 ms after that.
- **Cost:** engine idle memory 1.6 MB to 2.4 MB; the engine binary grows by the Slint runtime.
- **Licence note:** Slint is GPLv3, or royalty-free for desktop apps with attribution, or commercial. Fine for the
  POC. If the project goes further, decide between Slint's royalty-free licence (attribution in the app) and
  iced (MIT), which can do the same popup.
- **Details:** shows the newest 5 notifications (older ones as "and N older"), sizes itself from its content
  (capped at 560 px) and keeps its bottom-right corner above the taskbar as it grows. Raised in front of the
  active window without focus by making it topmost for a moment; flashes the taskbar button.

### C2-3. Popup display time

- **What:** "Close each notification after N seconds" on the Notifications page, typed in, 0 to 3600;
  0 (default) keeps it until closed, as the design says. Each notification has its own timer, kept by the engine.
- **Why:** owner request; useful for testing and for people who want popups to go away by themselves.

### C2-4. Light and dark theme, Home Assistant colours

- **What:** a Theme setting (Same as the system, default; Light; Dark) for the main window and the popup, with
  Home Assistant's frontend colours (dark: #111111 background, #1c1c1c cards, #e1e1e1 text; light: #fafafa,
  #ffffff, #212121). "Same as the system" follows the Windows app mode setting.
- **Why:** owner: a white box can be painful on some screens; use HA's colours.

### C2-5. Network changes: probe instead of reconnect, keep the 30 s ping (refines P2-3)

- **What:** the engine listens to Windows network notifications (IP interface and address changes,
  debounced 500 ms). On a change, a connected client sends a ping that must be answered within 3 s or the
  connection is replaced at once; a disconnected client retries at once. The 30 s ping (10 s to answer) stays
  for drops the OS doesn't report (router restart, HA host crash). Wake from sleep is still detected by the
  clock check.
- **Why:** owner: 40 s to notice a drop is too long. Not reconnecting on every event, because this PC (like many)
  has virtual adapters (Hyper-V, WSL, VMware, Tailscale) that change often; a probe keeps a good connection.
- **Delivery during a drop:** HA keeps notifications for the desktop for 60 s and delivers them on reconnect, so a
  drop that is noticed within a few seconds delays the notification instead of losing it. A network that stays
  down longer than 60 s still loses it: the owner flagged that this may or may not be acceptable later.
- **Linux:** netlink events are not wired yet; the 30 s ping applies (phase 6).

### C2-6. Architecture reminder (owner)

- HA is the server and the apps are clients: the app opens one connection and HA pushes everything over it. The
  app never polls for notifications and never listens for inbound connections.

### C2-7. Fixes found while testing with the owner

- Windows notifications are switched off on the owner's PC, so the native style silently showed nothing. The
  custom popup is the owner's choice. **To do:** warn on the Notifications page when native is selected and
  Windows notifications are off for the app.
- The popup was shown behind the active window (fixed by the topmost-for-a-moment raise).
- Test profiles overwrote the per-user notification registration with an icon in a deleted test folder (test
  profiles no longer touch it).
- The engine needs a Windows manifest (Common Controls v6, per-monitor DPI awareness): the tray menu uses
  `TaskDialogIndirect`, and the exe failed to start without it once the menu library was built with Tauri's features.
- The "Test doorbell" automation waits 2 s before turning the switch off, so HA's toggle visibly returns to off.

### C2-8. Sign-in name in HA (open)

- HA shows the app as `http://127.0.0.1:<port>/` on the sign-in page and in the profile's login list. The owner
  finds the sign-in page acceptable but the list hard to follow. Using the hostname as the client id would need the
  desktop to accept inbound connections, which the architecture rules out. Desktops are identified by their device
  in HA (named after the hostname), and revoked from there. To check: exactly where HA shows the client id, and
  whether a fixed public `https://` client id page (with app name) is worth it.

## Phase 3

### P3-1. HA frontend in a child webview, not an iframe

- **What:** the HA UI module's page is a second webview (Tauri multi-webview, `unstable` feature) placed over the
  content area of the main window, loading the HA address directly. The app's page reports where the HA area is
  (and when it's hidden); the ui process moves, shows or hides the view. Switching the module off or clearing the
  address closes the view.
- **Why:** HA sends `X-Frame-Options: SAMEORIGIN`, so an iframe would need users to change their HA config. A
  separate webview also keeps HA's page and the app's page apart.
- **Security:** the HA view is remote, untrusted content. No capability lists it, so it can't call app commands.
  Navigation is limited to the HA address (links elsewhere do nothing for now; opening them in the system browser
  is a later improvement).
- **Gotcha:** once the main window holds two webviews it is no longer a Tauri `WebviewWindow`. Code must look it
  up as a `Window` and commands must take the calling `Webview` (found in testing with the owner).

### P3-2. Login in the HA view

- **What:** the HA frontend signs in by itself inside the view (design 9.1). Its login is kept by WebView2's
  storage in the app's data folder, so it survives restarts. Sharing the engine's login with the frontend is still
  open decision 5.

### P3-3. The window opens on Home Assistant

- **What:** when the HA UI module is on and an address is set, the main window opens on the HA page. Otherwise on
  Settings (not connected) or Modules.
- **Why:** design 1/reasoning 1: "install it, and HA opens inside the app".

## Phase 4

### P4-1. Plugin API (`wit/plugin.wit`)

- **What:** WIT package `ha-desktop:plugin@0.1.0`, world `plugin`. Host functions: `log`, `get-state`,
  `call-service`, `show-notification`, `set-page`, `storage-get/set`. Guest functions: `describe` (settings fields),
  `init(settings)`, `on-event`, `on-ui-action`, `shutdown`. Events: `state-changed`, `connection`, `notification`.
  Declarative UI widgets: heading, text, note, value, toggle, button, list. Settings fields: text, entity (with domains).
- **Why:** the design's lifecycle (8.3) plus `describe`, so the app can show a settings form before the plugin
  runs. The demo plugin's "entity chosen in settings" needs settings in the API.

### P4-2. Permission grammar

- `ha.read:<patterns>`, `ha.call:<domain.service>[@<patterns>]`, `ha.events:state_changed`, `notify.show`,
  `ui.pages`, `ui.tray`. Patterns: entity id, one `*` glob, or `$<setting>` for the entity chosen in that setting
  (the design's "ha.read:<entity chosen in settings>"). A call without `@targets` may only be made without a target.
  Every permission has a plain-words description for the approval prompt.
- Checked on every host call in the plugin's thread before anything reaches the engine; refusals are logged in the
  plugin's log.

### P4-3. Runtime

- **What:** wasmtime 51 with the component model; one thread per plugin; WASI p2 linked with an empty context (no
  folders, environment, arguments, network or console), because components built from Python import WASI. Limits:
  256 MB memory; each call into a plugin must finish within 10 s (epoch interruption), otherwise the plugin is stopped
  and marked failed. Compiled code is cached next to the plugin (`plugin.cwasm`).
- **Why:** design 8.6 asks for basic failure isolation; a deadline is what makes "a plugin that hangs" recoverable
  without a separate process. Proper resource limits with user override stay post-POC.
- **Engine side:** entity states are kept in memory from `get_states` plus a `state_changed` subscription, only while
  a plugin is enabled; `get-state` answers from there. `state_changed` for all entities can be chatty on large
  systems; a filtered subscription (`subscribe_entities` with ids) is a later improvement.

### P4-4. Installed plugin layout and approval

- `<data>/plugins/<id>/plugin.json` (requested vs granted permissions, enabled, settings, source, sha256),
  `plugin.wasm`, `plugin.cwasm`, `storage.json` (64 KB). A plugin runs only when everything it requests is granted.
  Revoking one permission stops it and shows "Needs your approval". Changing settings restarts it.

### P4-5. Notifications module on the plugin interface

- **What:** `module_notifications::plugin::NotificationsPlugin` implements the native form of the same interface
  (`plugin_host::native::{NativePlugin, HostApi}`, with types generated from the WIT). The engine sends each
  notification as an `on-event(notification)`; the module applies de-duplication and pause and calls
  `show-notification`. Showing (toast or popup) is a host service. Plugins' `show-notification` calls go through the
  module too, so pause and style apply to them.
- **Not ported:** the module's settings page stays built into the main window (richer than the declarative widgets).

### P4-6. Plugin pages and manager in the main window

- Plugin pages appear in the sidebar under the modules and are drawn by the app from the widget data (plain text
  only). The Plugins page shows status, errors in plain words, permissions with Revoke and Approve, settings (entity
  fields suggest entity ids from HA), enable/disable, remove and the plugin's log.
