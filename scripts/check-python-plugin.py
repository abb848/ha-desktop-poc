"""Run the Python demo plugin (sideloaded) in a separate profile against a real HA and check it works.

    python scripts/check-python-plugin.py --url http://192.168.2.181 --username <user> --password <password> \
        --wasm ../ha-desktop-poc-demo-plugin/dist/demo_quick_toggle.wasm

Prints load time (first start, compile, and with the compiled-code cache), engine memory, and whether
the page shows the entity and the toggle works.
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import time
import urllib.parse
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
spec = importlib.util.spec_from_file_location("p2", ROOT / "scripts" / "live-phase2.py")
p2 = importlib.util.module_from_spec(spec)
spec.loader.exec_module(p2)

PROFILE = "py"
APP_DIR = f"HA Desktop POC ({PROFILE})"
CONFIG = Path(os.environ["APPDATA"]) / "abb848" / APP_DIR / "config"
DATA = Path(os.environ["LOCALAPPDATA"]) / "abb848" / APP_DIR / "data"
ENTITY = "input_boolean.plugin_test_switch"
PID = "demo-quick-toggle"


def plugin(s):
    return next((p for p in s["plugins"] if p["id"] == PID), None)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--url", required=True)
    ap.add_argument("--username", required=True)
    ap.add_argument("--password", required=True)
    ap.add_argument("--wasm", required=True)
    ap.add_argument("--manifest", default=None)
    args = ap.parse_args()
    wasm = Path(args.wasm)
    manifest_path = Path(args.manifest) if args.manifest else wasm.parent.parent / "ha-desktop-plugins.json"
    entry = next(p for p in json.loads(manifest_path.read_text())["plugins"] if p["id"] == PID)

    p2.PROFILE, p2.CONFIG, p2.DATA = PROFILE, CONFIG, DATA
    ha = p2.HA(args.url, args.username, args.password)
    ha.admin_login()
    subprocess.run([str(p2.ENGINE), "--quit"], env=dict(os.environ, HA_DESKTOP_POC_PROFILE=PROFILE), stderr=subprocess.DEVNULL)
    for d in (CONFIG.parent, DATA.parent):
        shutil.rmtree(d, ignore_errors=True)
    CONFIG.mkdir(parents=True)
    (CONFIG / "settings.json").write_text(json.dumps({"ha_url": args.url, "desktop_name": "HA Desktop POC python test", "modules": {"ha-ui": False}}))
    pdir = DATA / "plugins" / PID
    pdir.mkdir(parents=True)
    shutil.copy(wasm, pdir / "plugin.wasm")
    (pdir / "plugin.json").write_text(json.dumps({
        "id": PID, "name": entry["name"], "version": entry["version"], "description": entry["description"],
        "source": "local build", "requested": entry["permissions"], "granted": entry["permissions"], "enabled": True,
        "settings": {"entity": ENTITY},
    }))
    ok = True
    eng = p2.Engine()
    try:
        eng.start()
        before = p2.tree_memory(eng.proc.pid, self_only=True)
        eng.send({"type": "sign_in_browser"})
        s = eng.wait(lambda s: s["ha"].get("sign_in_url"), 10, "sign-in url")
        q = dict(urllib.parse.parse_qsl(urllib.parse.urlparse(s["ha"]["sign_in_url"]).query))
        code = ha.login_code(q["client_id"], q["redirect_uri"], {"code_challenge": q["code_challenge"], "code_challenge_method": "S256"})
        urllib.request.urlopen(f"{q['redirect_uri']}?{urllib.parse.urlencode({'code': code, 'state': q['state']})}", timeout=10).read()
        s = eng.wait(lambda s: plugin(s)["status"] in ("running", "failed") and (plugin(s)["pages"] or plugin(s)["status"] == "failed"), 120, "plugin running")
        p = plugin(s)
        print(f"status: {p['status']} {p['error'] or ''}; first start {p['load_ms']} ms")
        if p["status"] != "running":
            print("\n".join(p["log"][-10:]))
            return 1
        # The page is redrawn once HA is connected and entity states are known.
        s = eng.wait(lambda s: any(w["type"] == "toggle" for w in plugin(s)["pages"][0]["widgets"]), 30, "toggle on the page")
        p = plugin(s)
        time.sleep(3)
        with_plugin = p2.tree_memory(eng.proc.pid, self_only=True)
        page = p["pages"][0]
        print("page:", json.dumps(page["widgets"]))
        before_state = ha.get(f"/api/states/{ENTITY}")["state"]
        toggle = next(w for w in page["widgets"] if w["type"] == "toggle")
        t0 = time.time()
        eng.send({"type": "plugin_ui_action", "plugin": PID, "page": "main", "widget": toggle["id"], "toggled": not toggle["on"]})
        s = eng.wait(lambda s: any(w.get("value") and w["value"] != before_state for w in plugin(s)["pages"][0]["widgets"] if w["type"] == "value"), 15, "page update")
        after = ha.get(f"/api/states/{ENTITY}")["state"]
        print(f"toggle: {before_state} -> {after} in HA, page updated after {1000 * (time.time() - t0):.0f} ms")
        ok = after != before_state
        eng.send({"type": "plugin_set_enabled", "plugin": PID, "enabled": False})
        eng.send({"type": "plugin_set_enabled", "plugin": PID, "enabled": True})
        s = eng.wait(lambda s: plugin(s)["status"] == "running" and plugin(s)["pages"], 60, "restart")
        cached = plugin(s)["load_ms"]
        print(f"start with compiled-code cache: {cached:.0f} ms")
        print(f"engine memory before: {before}, with plugin: {with_plugin}")
        out = {"wasm_bytes": wasm.stat().st_size, "load_ms_first": p["load_ms"], "load_ms_cached": cached,
               "engine_before": before, "engine_with_plugin": with_plugin, "toggle_ok": ok}
        (ROOT / "target" / "check-python-plugin.json").write_text(json.dumps(out, indent=1))
    finally:
        eng.quit()
        ha.logout()
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
