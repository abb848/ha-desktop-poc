"""Phase 2 live test and measurements against a real Home Assistant (Windows).

Runs the release engine in a separate profile, signs in through the browser sign-in flow
(the script plays the browser), then measures notification latency for native and custom
styles, checks reconnect after an HA restart, credential storage, and revoke.

Needs the integration installed and set up in HA, and an admin account for the script's
own calls (sending notifications, restarting HA, pressing the revoke button).

    python scripts/live-phase2.py --url http://192.168.2.181 --username <user> --password <password>

Results: target/live-phase2.json. Stdlib only.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import statistics
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BIN = ROOT / "target" / "release"
ENGINE = BIN / "ha-desktop-poc.exe"
PROFILE = "live"
APP_DIR = f"HA Desktop POC ({PROFILE})"
CONFIG = Path(os.environ["APPDATA"]) / "abb848" / APP_DIR / "config"
DATA = Path(os.environ["LOCALAPPDATA"]) / "abb848" / APP_DIR / "data"
METRICS = DATA / "metrics.jsonl"
SCRIPT_CLIENT = "http://127.0.0.1/"
DESKTOP_NAME = "HA Desktop POC test"

results: dict = {"steps": []}


def step(name: str, ok: bool, detail: str = "") -> None:
    print(f"{'PASS' if ok else 'FAIL'}  {name}" + (f"  ({detail})" if detail else ""), flush=True)
    results["steps"].append({"name": name, "ok": ok, "detail": detail})


# ---- HTTP to HA ----

class HA:
    def __init__(self, base: str, username: str, password: str):
        self.base = base.rstrip("/")
        self.username, self.password = username, password
        self.token = None
        self.refresh = None

    def post(self, path, data, form=False, token=None, timeout=20):
        body = urllib.parse.urlencode(data).encode() if form else json.dumps(data).encode()
        headers = {"Content-Type": "application/x-www-form-urlencoded" if form else "application/json"}
        if token:
            headers["Authorization"] = f"Bearer {token}"
        req = urllib.request.Request(self.base + path, body, headers, method="POST")
        with urllib.request.urlopen(req, timeout=timeout) as r:
            raw = r.read()
            return json.loads(raw) if raw else None

    def get(self, path):
        req = urllib.request.Request(self.base + path, headers={"Authorization": f"Bearer {self.token}"})
        with urllib.request.urlopen(req, timeout=20) as r:
            return json.loads(r.read())

    def login_code(self, client_id, redirect_uri, extra=None):
        flow = self.post("/auth/login_flow", {"client_id": client_id, "handler": ["homeassistant", None], "redirect_uri": redirect_uri, **(extra or {})})
        res = self.post(f"/auth/login_flow/{flow['flow_id']}", {"client_id": client_id, "username": self.username, "password": self.password})
        if res.get("type") != "create_entry":
            raise RuntimeError(f"login failed: {res}")
        return res["result"]

    def admin_login(self):
        code = self.login_code(SCRIPT_CLIENT, SCRIPT_CLIENT)
        t = self.post("/auth/token", {"grant_type": "authorization_code", "code": code, "client_id": SCRIPT_CLIENT}, form=True)
        self.token, self.refresh = t["access_token"], t["refresh_token"]

    def ensure_token(self):
        t = self.post("/auth/token", {"grant_type": "refresh_token", "refresh_token": self.refresh, "client_id": SCRIPT_CLIENT}, form=True)
        self.token = t["access_token"]

    def call(self, domain, service, data, timeout=20):
        return self.post(f"/api/services/{domain}/{service}", data, token=self.token, timeout=timeout)

    def logout(self):
        if self.refresh:
            try:
                self.post("/auth/token", {"token": self.refresh, "action": "revoke"}, form=True)
            except Exception:
                pass


# ---- engine over IPC ----

def pipe_name():
    user = "".join(c for c in os.environ.get("USERNAME", "") if c.isascii() and c.isalnum())
    return rf"\\.\pipe\ha-desktop-poc-{user}-{PROFILE}"


class Engine:
    def __init__(self):
        self.proc = None
        self.pipe = None

    def start(self):
        env = dict(os.environ, HA_DESKTOP_POC_PROFILE=PROFILE, HA_DESKTOP_POC_NO_BROWSER="1")
        self.proc = subprocess.Popen([str(ENGINE), "--background"], env=env, stderr=subprocess.DEVNULL)
        for _ in range(100):
            try:
                self.pipe = open(pipe_name(), "r+b", buffering=0)
                break
            except OSError:
                time.sleep(0.05)
        else:
            raise RuntimeError("engine pipe not available")
        self.send({"type": "hello", "role": "launcher", "protocol_version": 1, "pid": os.getpid()})
        assert self.recv()["type"] == "welcome"

    def send(self, msg):
        self.pipe.write((json.dumps(msg) + "\n").encode())

    def recv(self):
        line = self.pipe.readline()
        if not line:
            raise RuntimeError("engine closed the connection")
        return json.loads(line)

    def state(self):
        self.send({"type": "get_state"})
        while True:
            m = self.recv()
            if m["type"] == "state":
                return m

    def wait(self, pred, timeout, what):
        end = time.time() + timeout
        s = None
        while time.time() < end:
            s = self.state()
            if pred(s):
                return s
            time.sleep(0.2)
        raise TimeoutError(f"timed out waiting for {what}; last ha state: {s and s['ha']}")

    def quit(self):
        try:
            self.send({"type": "quit"})
        except OSError:
            pass
        if self.proc:
            try:
                self.proc.wait(10)
            except subprocess.TimeoutExpired:
                self.proc.kill()


# ---- helpers ----

def ps_json(cmd):
    out = subprocess.run(["powershell", "-NoProfile", "-Command", cmd + " | ConvertTo-Json -Compress -Depth 4"], capture_output=True, text=True, timeout=60).stdout.strip()
    return json.loads(out) if out else None


def tree_memory(pid: int, self_only=False):
    cmd = rf"""
$ids = New-Object System.Collections.Generic.List[int]; $ids.Add({pid})
if (-not ${str(self_only).lower()}) {{
  $all = Get-CimInstance Win32_Process -Property ProcessId,ParentProcessId; $i=0
  while ($i -lt $ids.Count) {{ foreach ($p in $all) {{ if ($p.ParentProcessId -eq $ids[$i] -and -not $ids.Contains([int]$p.ProcessId)) {{ $ids.Add([int]$p.ProcessId) }} }}; $i++ }}
}}
$perf = @(Get-CimInstance Win32_PerfRawData_PerfProc_Process -Property IDProcess,WorkingSetPrivate,PrivateBytes | Where-Object {{ $ids -contains [int]$_.IDProcess }})
[pscustomobject]@{{ processes = $perf.Count; private_ws_mb = [math]::Round((($perf | Measure-Object WorkingSetPrivate -Sum).Sum)/1MB,1); private_bytes_mb = [math]::Round((($perf | Measure-Object PrivateBytes -Sum).Sum)/1MB,1) }}"""
    return ps_json(cmd)


def engine_has_webview(pid: int):
    return ps_json(rf"""$p = Get-Process -Id {pid}; @($p.Modules | Where-Object {{ $_.ModuleName -match 'WebView2|EmbeddedBrowser' }} | ForEach-Object ModuleName)""")


def ui_pid():
    out = subprocess.run(["powershell", "-NoProfile", "-Command", "(Get-Process ha-desktop-poc-ui -ErrorAction SilentlyContinue | Select-Object -First 1).Id"], capture_output=True, text=True).stdout.strip()
    return int(out) if out else None


def wait_ui(running: bool, timeout=10):
    end = time.time() + timeout
    while time.time() < end:
        if (ui_pid() is not None) == running:
            return True
        time.sleep(0.2)
    return False


def metric_lines():
    if not METRICS.exists():
        return []
    return [json.loads(l) for l in METRICS.read_text().splitlines() if l.strip()]


def wait_metric(name, after_count, timeout=15):
    end = time.time() + timeout
    while time.time() < end:
        lines = metric_lines()
        new = [m for m in lines[after_count:] if m["metric"] == name]
        if new:
            return new[0]
        time.sleep(0.05)
    return None


def send_and_measure(ha: HA, entity, metric, title):
    before = len(metric_lines())
    t_send = time.time()
    ha.call("notify", "send_message", {"entity_id": entity, "title": title, "message": f"Sent at {time.strftime('%H:%M:%S')}"})
    m = wait_metric(metric, before)
    if not m:
        return None
    return {
        "end_to_end_ms": round(m["extra"]["shown_ts_ms"] - t_send * 1000, 1),
        "ha_to_engine_ms": round(m["extra"]["received_ts_ms"] - t_send * 1000, 1),
        "engine_to_shown_ms": m["ms"],
        **{k: v for k, v in m["extra"].items() if k in ("ui_process_cold", "window_cold", "keep_ui_ready")},
    }


def summary(samples, key="end_to_end_ms"):
    xs = [s[key] for s in samples if s]
    if not xs:
        return None
    return {"n": len(xs), "median": round(statistics.median(xs), 1), "min": min(xs), "max": max(xs)}


def ensure_doorbell(ha: HA, entity):
    """Creates the 'Test doorbell' helper and automation from the integration README (idempotent)."""
    states = {s["entity_id"] for s in ha.get("/api/states")}
    if "input_boolean.test_doorbell" not in states:
        raise RuntimeError("input_boolean.test_doorbell missing: create the 'Test doorbell' helper first")
    automation = {
        "alias": "Test doorbell to desktop",
        "description": "HA Desktop POC stand-in for the doorbell",
        "triggers": [{"trigger": "state", "entity_id": "input_boolean.test_doorbell", "to": "on"}],
        "actions": [
            {"action": "notify.send_message", "target": {"entity_id": entity}, "data": {"title": "Doorbell", "message": "Someone is at the front door"}},
            {"action": "input_boolean.turn_off", "target": {"entity_id": "input_boolean.test_doorbell"}},
        ],
        "mode": "queued",
    }
    ha.post("/api/config/automation/config/ha_desktop_poc_test_doorbell", automation, token=ha.token)


# ---- the run ----

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--url", required=True)
    ap.add_argument("--username", required=True)
    ap.add_argument("--password", required=True)
    ap.add_argument("--runs", type=int, default=5)
    ap.add_argument("--skip-restart", action="store_true")
    args = ap.parse_args()

    ha = HA(args.url, args.username, args.password)
    ha.admin_login()
    eng = Engine()

    # Fresh profile: settings with the HA address, HA UI module off (notifications only).
    subprocess.run([str(ENGINE), "--quit"], env=dict(os.environ, HA_DESKTOP_POC_PROFILE=PROFILE), stderr=subprocess.DEVNULL)
    for d in (CONFIG.parent, DATA.parent):
        subprocess.run(["powershell", "-NoProfile", "-Command", f"Remove-Item -Recurse -Force '{d}' -ErrorAction SilentlyContinue"])
    CONFIG.mkdir(parents=True, exist_ok=True)
    (CONFIG / "settings.json").write_text(json.dumps({"ha_url": args.url, "desktop_name": DESKTOP_NAME, "modules": {"ha-ui": False}}))

    try:
        eng.start()
        s = eng.state()
        step("engine starts signed out", s["ha"]["status"] == "signed_out", s["ha"]["status"])

        # Browser sign-in: the script plays the browser.
        eng.send({"type": "sign_in_browser"})
        s = eng.wait(lambda s: s["ha"].get("sign_in_url"), 10, "sign-in url")
        q = dict(urllib.parse.parse_qsl(urllib.parse.urlparse(s["ha"]["sign_in_url"]).query))
        code = ha.login_code(q["client_id"], q["redirect_uri"], {"code_challenge": q["code_challenge"], "code_challenge_method": "S256"})
        cb = f"{q['redirect_uri']}?{urllib.parse.urlencode({'code': code, 'state': q['state']})}"
        page = urllib.request.urlopen(cb, timeout=10).read().decode()
        step("browser sign-in callback accepted", "Signed in" in page)
        s = eng.wait(lambda s: s["ha"]["status"] == "connected", 30, "connected")
        entity = s["ha"]["notify_entity"]
        step("connected and registered", bool(entity), f"{s['ha']['device_name']}, {entity}, method={s['ha']['method']}")

        # Engine memory, notifications only, connected and idle.
        time.sleep(10)
        results["engine_idle_connected"] = tree_memory(eng.proc.pid, self_only=True)
        wv = engine_has_webview(eng.proc.pid)
        step("engine has no browser engine", not wv and ui_pid() is None, json.dumps(results["engine_idle_connected"]))

        # Native.
        eng.send({"type": "update_notifications", "patch": {"style": "native"}})
        native = []
        for i in range(args.runs):
            native.append(send_and_measure(ha, entity, "notification_native", f"Latency test native {i + 1}"))
            time.sleep(3)
        results["native"] = native
        step("native notifications shown", all(native), json.dumps(summary(native)))

        # Custom, ui process cold.
        eng.send({"type": "update_notifications", "patch": {"style": "custom"}})
        cold = []
        for i in range(args.runs):
            wait_ui(False)
            cold.append(send_and_measure(ha, entity, "notification_custom", f"Latency test custom cold {i + 1}"))
            if i == 0:
                time.sleep(2)
                pid = ui_pid()
                results["ui_popup_open"] = tree_memory(pid) if pid else None
            time.sleep(1)
            eng.send({"type": "clear_popup"})
            exited = wait_ui(False)
            if i == 0:
                step("clearing the popup ends the ui process", exited)
        results["custom_cold"] = cold
        step("custom popup shown (ui cold)", all(cold) and all(c.get("ui_process_cold") for c in cold), json.dumps(summary(cold)))

        # Custom, keep UI ready.
        eng.send({"type": "update_settings", "patch": {"keep_ui_ready": True}})
        wait_ui(True)
        time.sleep(8)
        results["ui_hidden_ready"] = tree_memory(ui_pid())
        warm = []
        for i in range(args.runs):
            warm.append(send_and_measure(ha, entity, "notification_custom", f"Latency test custom ready {i + 1}"))
            time.sleep(1)
            eng.send({"type": "clear_popup"})
            time.sleep(1)
        results["custom_keep_ready"] = warm
        step("custom popup shown (keep UI ready)", all(warm) and ui_pid() is not None, json.dumps(summary(warm)))
        eng.send({"type": "update_settings", "patch": {"keep_ui_ready": False}})
        step("turning keep UI ready off ends the hidden ui", wait_ui(False))

        # Test doorbell automation, both styles.
        ensure_doorbell(ha, entity)
        for style in ("native", "custom"):
            eng.send({"type": "update_notifications", "patch": {"style": style}})
            time.sleep(0.5)
            before = len(metric_lines())
            ha.call("input_boolean", "turn_on", {"entity_id": "input_boolean.test_doorbell"})
            m = wait_metric(f"notification_{style}", before)
            step(f"test doorbell automation shows a {style} notification", m is not None)
            time.sleep(3)
            eng.send({"type": "clear_popup"})
        eng.send({"type": "update_notifications", "patch": {"style": "native"}})

        # Pause: received and acked, not shown.
        eng.send({"type": "pause_notifications", "pause": "one_hour"})
        before = len(metric_lines())
        ha.call("notify", "send_message", {"entity_id": entity, "title": "Paused", "message": "Should not show"})
        time.sleep(3)
        s = eng.state()
        shown = wait_metric("notification_native", before, timeout=1)
        step("paused notifications are received but not shown", shown is None and s["notifications"]["recent"][0]["outcome"] == "paused")
        eng.send({"type": "resume_notifications"})

        # Reconnect after an HA restart.
        if not args.skip_restart:
            t0 = time.time()
            try:
                ha.call("homeassistant", "restart", {}, timeout=5)
            except Exception:
                pass
            eng.wait(lambda s: s["ha"]["status"] != "connected", 60, "disconnect")
            t_down = time.time()
            eng.wait(lambda s: s["ha"]["status"] == "connected", 300, "reconnect")
            step("reconnects by itself after HA restarts", True, f"down after {t_down - t0:.0f} s, back {time.time() - t0:.0f} s after the restart call")
            for _ in range(30):
                try:
                    ha.ensure_token()
                    break
                except Exception:
                    time.sleep(2)
            m = send_and_measure(ha, entity, "notification_native", "After restart")
            step("notifications work after the restart", m is not None)

        # Credentials only in login.dat, encrypted.
        hits = []
        for d in (CONFIG.parent, DATA.parent):
            for p in d.rglob("*"):
                if p.is_file():
                    text = p.read_bytes().decode("latin-1")
                    if re.search(r"[0-9a-f]{128}", text) or "refresh_token" in text or re.search(r"eyJ[\w-]{20,}\.", text):
                        hits.append(str(p))
        step("no credentials in plain text in any file", not hits and (CONFIG / "login.dat").exists(), ", ".join(hits))

        # Revoke from HA.
        s = eng.state()
        button = s["ha"]["notify_entity"].replace("notify.", "button.") + "_revoke_login"
        ha.call("button", "press", {"entity_id": button})
        s = eng.wait(lambda s: s["ha"]["status"] == "signed_out_by_ha", 30, "signed out by HA")
        step("revoke in HA signs the desktop out", not (CONFIG / "login.dat").exists(), s["ha"]["detail"])
    finally:
        eng.quit()
        ha.logout()
        out = ROOT / "target" / "live-phase2.json"
        out.write_text(json.dumps(results, indent=1))
        print(f"results: {out}")
    failed = [s for s in results["steps"] if not s["ok"]]
    print(f"\n{len(results['steps']) - len(failed)} passed, {len(failed)} failed")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
