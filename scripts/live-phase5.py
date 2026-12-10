"""Phase 5 live test: install the Python demo plugin from its GitHub repo in a separate profile.

    python scripts/live-phase5.py --url http://192.168.2.181 --username <user> --password <password>

Checks: a repo without a manifest gives a clear error; the demo repo lists the plugin with its
permissions in plain words; install downloads with progress, verifies the sha256 and starts the plugin;
the engine keeps answering during the download; after choosing the entity, the page shows it and the
toggle changes it in HA. Results: target/live-phase5.json.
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

PROFILE = "p5"
APP_DIR = f"HA Desktop POC ({PROFILE})"
CONFIG = Path(os.environ["APPDATA"]) / "abb848" / APP_DIR / "config"
DATA = Path(os.environ["LOCALAPPDATA"]) / "abb848" / APP_DIR / "data"
REPO = "https://github.com/abb848/ha-desktop-poc-demo-plugin"
NO_MANIFEST_REPO = "https://github.com/abb848/ha-desktop-poc-integration"
PID = "demo-quick-toggle"
ENTITY = "input_boolean.plugin_test_switch"

results: dict = {"steps": []}


def step(name, ok, detail=""):
    print(f"{'PASS' if ok else 'FAIL'}  {name}" + (f"  ({detail})" if detail else ""), flush=True)
    results["steps"].append({"name": name, "ok": bool(ok), "detail": detail})


def plugin(s):
    return next((p for p in s["plugins"] if p["id"] == PID), None)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--url", required=True)
    ap.add_argument("--username", required=True)
    ap.add_argument("--password", required=True)
    args = ap.parse_args()

    p2.PROFILE, p2.CONFIG, p2.DATA = PROFILE, CONFIG, DATA
    ha = p2.HA(args.url, args.username, args.password)
    ha.admin_login()
    subprocess.run([str(p2.ENGINE), "--quit"], env=dict(os.environ, HA_DESKTOP_POC_PROFILE=PROFILE), stderr=subprocess.DEVNULL)
    for d in (CONFIG.parent, DATA.parent):
        shutil.rmtree(d, ignore_errors=True)
    CONFIG.mkdir(parents=True)
    (CONFIG / "settings.json").write_text(json.dumps({"ha_url": args.url, "desktop_name": "HA Desktop POC install test", "modules": {"ha-ui": False}}))

    eng = p2.Engine()
    try:
        eng.start()
        eng.send({"type": "sign_in_browser"})
        s = eng.wait(lambda s: s["ha"].get("sign_in_url"), 10, "sign-in url")
        q = dict(urllib.parse.parse_qsl(urllib.parse.urlparse(s["ha"]["sign_in_url"]).query))
        code = ha.login_code(q["client_id"], q["redirect_uri"], {"code_challenge": q["code_challenge"], "code_challenge_method": "S256"})
        urllib.request.urlopen(f"{q['redirect_uri']}?{urllib.parse.urlencode({'code': code, 'state': q['state']})}", timeout=10).read()
        eng.wait(lambda s: s["ha"]["status"] == "connected", 30, "connected")

        eng.send({"type": "plugin_fetch_repo", "url": NO_MANIFEST_REPO})
        s = eng.wait(lambda s: s["plugin_repo"] and not s["plugin_repo"]["busy"], 30, "repo lookup")
        step("a repo without a manifest gives a clear error", s["plugin_repo"]["error"] and not [p for p in s["plugins"] if not p["shipped"]], s["plugin_repo"]["error"])

        t0 = time.time()
        eng.send({"type": "plugin_fetch_repo", "url": REPO + ".git/"})
        s = eng.wait(lambda s: s["plugin_repo"] and not s["plugin_repo"]["busy"], 30, "repo lookup")
        offer = next((p for p in s["plugin_repo"]["plugins"] if p["id"] == PID), None)
        step("the demo repo lists the plugin", offer and not offer["problem"], f"{offer['name']} {offer['version']} in {1000 * (time.time() - t0):.0f} ms" if offer else s["plugin_repo"])
        step("permissions are shown in plain words", offer and all(p["text"] for p in offer["permissions"]), "; ".join(p["text"] for p in offer["permissions"]) if offer else "")

        t0 = time.time()
        eng.send({"type": "plugin_install", "plugin": PID})
        phases, progress, latencies = set(), [], []
        while time.time() - t0 < 300:
            a = time.time()
            s = eng.state()
            latencies.append(1000 * (time.time() - a))
            i = s["plugin_install"]
            if i:
                phases.add(i["phase"])
                if i["phase"] == "downloading" and i["received"]:
                    progress.append(i["received"])
                if i["phase"] in ("done", "failed"):
                    break
            time.sleep(0.05)
        install_ms = 1000 * (time.time() - t0)
        step("install finishes", i and i["phase"] == "done", i and (i["error"] or f"{install_ms:.0f} ms, phases {sorted(phases)}"))
        step("the download phase is reported", "downloading" in phases, f"{len(set(progress))} progress updates (fast downloads finish between updates)")
        step("the engine stays responsive during install", max(latencies) < 250,
             f"state requests answered in {sorted(latencies)[len(latencies) // 2]:.0f} ms median, {max(latencies):.0f} ms max")
        installed = json.loads((DATA / "plugins" / PID / "plugin.json").read_text())
        import hashlib
        digest = hashlib.sha256((DATA / "plugins" / PID / "plugin.wasm").read_bytes()).hexdigest()
        step("the installed file matches the manifest sha256", digest == installed["sha256"], digest)

        s = eng.wait(lambda s: plugin(s) and plugin(s)["status"] in ("running", "failed"), 120, "plugin running")
        p = plugin(s)
        results["load_ms_first"] = p["load_ms"]
        step("the plugin starts after install", p["status"] == "running", f"first start {p['load_ms']:.0f} ms" if p["load_ms"] else p["error"])
        settings_field = next((f for f in p["settings"] if f["key"] == "entity"), None)
        step("its settings ask for an entity", settings_field and settings_field["kind"] == "entity", json.dumps(settings_field))

        eng.send({"type": "plugin_save_settings", "plugin": PID, "values": {"entity": ENTITY}})
        s = eng.wait(lambda s: plugin(s)["status"] == "running" and plugin(s)["pages"] and any(w["type"] == "toggle" for w in plugin(s)["pages"][0]["widgets"]), 60, "page with toggle")
        page = plugin(s)["pages"][0]
        value = next(w for w in page["widgets"] if w["type"] == "value")
        step("the page shows the chosen entity", value["value"] == ha.get(f"/api/states/{ENTITY}")["state"], f"{value['label']}: {value['value']}")
        toggle = next(w for w in page["widgets"] if w["type"] == "toggle")
        before = ha.get(f"/api/states/{ENTITY}")["state"]
        eng.send({"type": "plugin_ui_action", "plugin": PID, "page": "main", "widget": toggle["id"], "toggled": not toggle["on"]})
        time.sleep(2)
        after = ha.get(f"/api/states/{ENTITY}")["state"]
        step("the toggle changes the entity in HA", after != before, f"{before} -> {after}")
        time.sleep(2)
        results["engine_with_python_plugin"] = p2.tree_memory(eng.proc.pid, self_only=True)
        results["install_ms"] = install_ms
        results["wasm_bytes"] = (DATA / "plugins" / PID / "plugin.wasm").stat().st_size
    finally:
        eng.quit()
        ha.logout()
        (ROOT / "target" / "live-phase5.json").write_text(json.dumps(results, indent=1))
    failed = [x for x in results["steps"] if not x["ok"]]
    print(f"\n{len(results['steps']) - len(failed)} passed, {len(failed)} failed")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
