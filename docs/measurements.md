# Measurements

All targets in the design are "as fast as possible"; the numbers in the target column are limits
to report against, not goals.

## Hardware and method

| | |
|---|---|
| Machine | AMD Ryzen 7 7840HS, 15 GB RAM, Windows 11 Pro 10.0.26300 |
| WebView2 runtime | 158.0.4370.61 |
| Build | `cargo build --release` (thin LTO, stripped) |
| Script | [`scripts/measure-phase0.ps1`](../scripts/measure-phase0.ps1), 5 runs each, separate `measure` profile |

Definitions:

- **Memory** is the private working set (Task Manager's "Memory" column), summed over the process
  and all its child processes. For the ui process that includes the WebView2 processes
  (`msedgewebview2.exe`), which do most of the work. Private bytes (committed) are shown as well.
  Engine memory is the engine process alone.
- **Open main window** is timed by the engine from the open request to the ui reporting that the
  window is visible with its page rendered (`main_window_open` in `metrics.jsonl`). "Launch to shown"
  is measured by the script from starting a second `ha-desktop-poc.exe` (which forwards the request to the
  running engine) to the same point, so it includes starting that launcher process.
- **No browser engine** is checked by listing the engine's loaded modules (no WebView2 DLLs) and its
  child processes (no `msedgewebview2.exe`).

## Results against section 12

| Measure | Target | Result | Phase |
|---|---|---|---|
| HA notification to custom popup visible (native popup, option B) | 500 ms or less | **20 ms** first popup after engine start, **about 11 ms** after | 2 |
| Same, option A (ui process), ui cold, for comparison | 500 ms or less | 460 ms median (426 to 477 ms; first after build or restart 738 to 842 ms) | 2 |
| Same, with "keep UI ready" on | record | **61 ms** median (32 to 64 ms) | 2 |
| HA notification to native notification visible | record | **41 ms** median (22 to 60 ms) to the toast call returning | 2 |
| Click to open main window, until usable (ui cold) | 2 s upper limit | **444 ms** median (432 to 622 ms; first run after build 996 ms) | 0 |
| Same, with "keep UI ready" on | record | **30 ms** launch to shown (engine side under 1 ms) | 0 |
| Engine idle memory | record, no browser engine | **1.1 MB** private working set (1.5 MB private bytes), no WebView loaded | 0 |
| Engine idle memory, signed in, notifications module only | record, no browser engine | **2.4 MB** (3.2 MB private bytes) with tray and native popup; 1.5 MB before them. No WebView loaded | 2 |
| ui process memory, main window open | record | **102 MB** (152 MB private bytes), 7 processes | 0 |
| ui process memory, hidden with "keep UI ready" | record | **87 MB** (140 MB private bytes) with the main window preloaded; **94 MB** (168 MB) with main window and popup preloaded (phase 2) | 0, 2 |
| ui process memory, custom popup open | record | **94 MB** (152 MB private bytes), 7 processes | 2 |
| Main window open with the HA UI page (click to HA frontend loaded) | 2 s upper limit | **941 ms** first open after engine start; **555 ms** reopen with the ui process closed; window itself usable at 815 / 436 ms | 3 |
| Rust test plugin load time and memory | record | **54 to 68 ms** first start (compile), **2 to 3 ms** with the compiled-code cache; engine 2.3 MB to **9.1 MB** with the Wasm runtime and the plugin running (65 KB component) | 4 |
| Demo plugin load time and memory | record | phase 5 | 5 |

Phase 0 acceptance checks (all passed in the script run):

- Closing the main window ends the ui process when "keep UI ready" is off (5 of 5).
- With "keep UI ready" on, closing hides the window and the ui process keeps running (5 of 5).
- The engine keeps running after the ui exits, with no WebView loaded (1.2 MB after 5 open/close cycles).

## Notes

- The main window is an empty shell in phase 0 (module manager and settings). Later pages add to the
  cold open time; phase 3 measures it again with the HA frontend.
- The first cold open after a build is about twice as slow, because WebView2 and the new binary are
  not in the OS file cache yet. Later cold opens are steady at about 430 to 450 ms.
- Almost all of the ui memory is WebView2 (7 processes). The Rust part of the ui process is small.
- "Keep UI ready" here means the main window is created and kept hidden. It costs about 87 MB
  while idle and makes opening the window about 15 times faster. The reasoning document says it is
  only worth it if the cost is tens of MB, not hundreds: 87 MB is at the high end of that. Phase 2
  measures what it gains for custom notification popups, which is the main reason it exists.

## Phase 2: notifications

Script: [`scripts/live-phase2.py`](../scripts/live-phase2.py) against the demo HA (2026.12.1 on the LAN,
`http://192.168.2.181`), release build, 5 runs each, results in `target/live-phase2.json`.

Timing points (all on the same PC, so no clock skew):

- **Start:** just before the script's `notify.send_message` REST call to HA.
- **Engine received:** the notification event arrived on the engine's WebSocket. This was 3 to 29 ms after
  the start in every run, so HA and the network add little.
- **Shown, native:** the Windows toast API call returned. Windows draws the toast itself right after;
  there is no callback for "visible", so this is a lower bound.
- **Shown, custom:** the popup page rendered its items and the window was shown.

| Style | Median | Range | Engine to shown |
|---|---|---|---|
| Native toast | 41 ms | 22 to 60 ms | about 18 ms (first call 55 ms) |
| Custom popup, ui process cold (option A) | 460 ms | 426 to 477 ms (first run 842 ms) | about 440 ms: starting the ui process and WebView2 |
| Custom popup, "keep UI ready" on | 61 ms | 32 to 64 ms | about 32 ms |

Notes:

- Option A meets the 500 ms limit on this PC for warm runs. The first popup after a build or reboot takes about
  840 ms, because the ui binary and WebView2 are not in the OS file cache yet. Option B (native popup in the
  engine) is not needed on this hardware; slower PCs may differ.
- "Keep UI ready" makes the popup about 7 times faster for about 94 MB of memory while idle (main window and
  popup both preloaded hidden).
- Reconnect after an HA restart: the engine noticed the drop after 5 s and was connected again 21 s after the
  restart call (HA itself took most of that). Notifications worked again straight after.
### Native popup (option B), after checkpoint 2

Five notifications sent with `notify.send_message` right after the engine started, 3 s apart, measured the same
way (same PC, service call to popup shown):

| Run | End to end | Engine received to shown |
|---|---|---|
| 1 (first after start) | 20 ms | 17 ms |
| 2 to 5 | 10 to 11 ms | 7 to 8 ms |

The window is created hidden at engine start, so the first popup costs the same as the others.
## Phase 3: HA UI module

Owner's run on the same PC against the demo HA (2026.12.1), HA frontend already logged in ("Keep me logged in").
Times from the open request (tray click) to the window shown with its page rendered (`main_window_open`), and to
the HA view's page load finishing (`ha_ui_loaded`):

| Case | Window usable | HA frontend loaded |
|---|---|---|
| First open after the engine started (ui process cold) | 815 ms | 941 ms |
| Reopen, ui process closed in between | 436 ms | 555 ms |
| Test copy, separate profile, cold | 752 ms | 970 ms |

"Loaded" is the webview's page-load event for HA's page; HA's frontend then fills in its dashboard over the open
WebSocket, which was instant to the eye on the LAN.
## Phase 4: plugin host

[`scripts/live-phase4.py`](../scripts/live-phase4.py), separate profile, demo HA, release build. The Rust test plugin
(`test-plugins/rust-test`, 65 KB component) passed all 15 checks: waits for approval, permissions in plain words, loads
and shows a page, reads its allowed entity, is refused a disallowed one, toggles its entity in HA and the page
follows the change, a disallowed action is refused, a crash and a hang (stopped after 10.1 s) each disable only the
plugin while the engine stays connected and notifications keep working, and revoking a permission stops it until
it is approved again.

| Measure | Result |
|---|---|
| Plugin start, first time (compile with Cranelift) | 54 to 68 ms |
| Plugin start with the compiled-code cache | 2 to 3 ms |
| Engine private working set, no plugins | 2.3 MB |
| Same, Wasm runtime loaded and one plugin running | 9.1 MB (14.7 MB private bytes) |

The runtime is only loaded once a plugin is installed and enabled.