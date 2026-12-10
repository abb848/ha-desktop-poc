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
| HA notification to custom popup visible, ui cold | 500 ms or less | phase 2 | 2 |
| Same, with "keep UI ready" on | record | phase 2 | 2 |
| HA notification to native notification visible | record | phase 2 | 2 |
| Click to open main window, until usable (ui cold) | 2 s upper limit | **444 ms** median (432 to 622 ms; first run after build 996 ms) | 0 |
| Same, with "keep UI ready" on | record | **30 ms** launch to shown (engine side under 1 ms) | 0 |
| Engine idle memory | record, no browser engine | **1.1 MB** private working set (1.5 MB private bytes), no WebView loaded | 0 |
| ui process memory, main window open | record | **102 MB** (152 MB private bytes), 7 processes | 0 |
| ui process memory, hidden with "keep UI ready" | record | **87 MB** (140 MB private bytes), same after use | 0 |
| Main window open with the HA UI page | 2 s upper limit | phase 3 | 3 |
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
