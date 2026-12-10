"""Phase 4 live test: the Rust test plugin in a separate profile against a real HA (Windows).

Checks the acceptance criteria: the plugin loads after approval, shows a page, reads an allowed
entity, is refused a disallowed one, an allowed action works and a disallowed one is refused, and a
plugin that traps (or hangs) is disabled without affecting anything else.

    cargo build --release
    cd test-plugins/rust-test; cargo build --release --target wasm32-wasip2; cd ../..
    python scripts/live-phase4.py --url http://192.168.2.181 --username <user> --password <password>

Needs the toggle helper "Plugin test switch" (`input_boolean.plugin_test_switch`) in HA.
Results: target/live-phase4.json.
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

PROFILE = "p4"
APP_DIR = f"HA Desktop POC ({PROFILE})"
CONFIG = Path(os.environ["APPDATA"]) / "abb848" / APP_DIR / "config"
DATA = Path(os.environ["LOCALAPPDATA"]) / "abb848" / APP_DIR / "data"
WASM = ROOT / "test-plugins" / "rust-test" / "target" / "wasm32-wasip2" / "release" / "rust_test.wasm"
MANIFEST = json.loads((ROOT / "test-plugins" / "rust-test" / "ha-desktop-plugins.json").read_text())["plugins"][0]
ENTITY = "input_boolean.plugin_test_switch"

results: dict = {"steps": []}


def step(name, ok, detail=""):
    print(f"{'PASS' if ok else 'FAIL'}  {name}" + (f"  ({detail})" if detail else ""), flush=True)
    results["steps"].append({"name": name, "ok": bool(ok), "detail": detail})


def plugin(state):
    return next((p for p in state["plugins"] if p["id"] == "rust-test"), None)


def page_values(p):
    page = p["pages"][0] if p and p["pages"] else None
    return {w["label"]: w["value"] for w in page["widgets"] if w["type"] == "value"} if page else {}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--url", required=True)
    ap.add_argument("--username", required=True)
    ap.add_argument("--password", required=True)
    args = ap.parse_args()

    p2.PROFILE, p2.CONFIG, p2.DATA = PROFILE, CONFIG, DATA
    ha = p2.HA(args.url, args.username, args.password)
    ha.admin_login()
    states = {s["entity_id"]: s for s in ha.get("/api/states")}
    if ENTITY not in states:
        print(f"{ENTITY} is missing in HA: create the helper 'Plugin test switch' first")
        return 2
    locks = sorted(e for e in states if e.startswith("lock."))
    forbidden = locks[0] if locks else "switch.decorative_lights"

    # Fresh profile with the plugin sideloaded (not approved yet).
    subprocess.run([str(p2.ENGINE), "--quit"], env=dict(os.environ, HA_DESKTOP_POC_PROFILE=PROFILE), stderr=subprocess.DEVNULL)
    for d in (CONFIG.parent, DATA.parent):
        shutil.rmtree(d, ignore_errors=True)
    CONFIG.mkdir(parents=True)
    (CONFIG / "settings.json").write_text(json.dumps({"ha_url": args.url, "desktop_name": "HA Desktop POC plugin test", "modules": {"ha-ui": False}}))
    pdir = DATA / "plugins" / "rust-test"
    pdir.mkdir(parents=True)
    shutil.copy(WASM, pdir / "plugin.wasm")
    (pdir / "plugin.json").write_text(json.dumps({
        "id": "rust-test", "name": MANIFEST["name"], "version": MANIFEST["version"], "description": MANIFEST["description"],
        "source": "local build", "requested": MANIFEST["permissions"], "granted": [], "enabled": True,
        "settings": {"entity": ENTITY, "forbidden": forbidden},
    }))
    p2.sideload_notifications(DATA, {"style": "native"})
    results["wasm_bytes"] = WASM.stat().st_size

    eng = p2.Engine()
    try:
        eng.start()
        mem_before = p2.tree_memory(eng.proc.pid, self_only=True)
        eng.send({"type": "sign_in_browser"})
        s = eng.wait(lambda s: s["ha"].get("sign_in_url"), 10, "sign-in url")
        q = dict(urllib.parse.parse_qsl(urllib.parse.urlparse(s["ha"]["sign_in_url"]).query))
        code = ha.login_code(q["client_id"], q["redirect_uri"], {"code_challenge": q["code_challenge"], "code_challenge_method": "S256"})
        urllib.request.urlopen(f"{q['redirect_uri']}?{urllib.parse.urlencode({'code': code, 'state': q['state']})}", timeout=10).read()
        eng.wait(lambda s: s["ha"]["status"] == "connected", 30, "connected")

        s = eng.state()
        p = plugin(s)
        step("plugin waits for approval", p and p["status"] == "needs_approval", p and p["status"])
        step("permissions shown in plain words", p and any("the entity you choose" in x["text"] for x in p["permissions"]),
             "; ".join(x["text"] for x in p["permissions"]) if p else "")

        eng.send({"type": "plugin_approve", "plugin": "rust-test"})
        s = eng.wait(lambda s: plugin(s)["status"] in ("running", "failed") and plugin(s)["pages"], 60, "plugin running")
        p = plugin(s)
        results["load_ms_first"] = p["load_ms"]
        time.sleep(2)
        results["engine_with_plugin"] = p2.tree_memory(eng.proc.pid, self_only=True)
        results["engine_before_plugin"] = mem_before
        step("plugin loads and shows a page", p["status"] == "running" and p["pages"], f"started in {p['load_ms']:.0f} ms, page '{p['pages'][0]['title']}'")

        vals = page_values(p)
        allowed = vals.get(f"Allowed: {ENTITY}", "")
        step("reads the allowed entity", allowed == states[ENTITY]["state"], f"{ENTITY} = {allowed}")
        refused = vals.get(f"Not allowed: {forbidden}", "")
        step("is refused a disallowed entity", refused.startswith("refused"), f"{forbidden}: {refused}")

        before = ha.get(f"/api/states/{ENTITY}")["state"]
        eng.send({"type": "plugin_ui_action", "plugin": "rust-test", "page": "main", "widget": "toggle", "toggled": before != "on"})
        time.sleep(2)
        after = ha.get(f"/api/states/{ENTITY}")["state"]
        step("allowed action changes the entity in HA", after != before, f"{before} -> {after}")
        s = eng.wait(lambda s: page_values(plugin(s)).get(f"Allowed: {ENTITY}") == after, 10, "page update")
        step("page follows the state change", True, f"page shows {after}")

        eng.send({"type": "plugin_ui_action", "plugin": "rust-test", "page": "main", "widget": "forbidden-call", "toggled": None})
        s = eng.wait(lambda s: any("refused" in l and "lock.unlock" in l for l in plugin(s)["log"]), 10, "refusal in log")
        step("disallowed action is refused", True, next(l for l in plugin(s)["log"] if "lock.unlock" in l))

        # A plugin's notification goes through the notifications plugin.
        eng.send({"type": "plugin_ui_action", "plugin": "rust-test", "page": "main", "widget": "notify", "toggled": None})
        s = eng.wait(lambda s: p2.notify_recent(s) and "Rust test plugin" in p2.notify_recent(s)[0], 10, "plugin notification")
        step("a plugin's notification is shown by the notifications plugin", True, p2.notify_recent(s)[0])

        # Crash: plugin failed, engine fine.
        eng.send({"type": "plugin_ui_action", "plugin": "rust-test", "page": "main", "widget": "crash", "toggled": None})
        s = eng.wait(lambda s: plugin(s)["status"] == "failed", 15, "failed after crash")
        p = plugin(s)
        step("a plugin that traps is disabled", not p["pages"], p["error"])
        eng.send({"type": "plugin_ui_action", "plugin": p2.NOTIFY_ID, "page": "main", "widget": "test", "toggled": None})
        s = eng.wait(lambda s: p2.notify_recent(s) and "test notification" in p2.notify_recent(s)[0], 10, "test notification")
        step("engine and other plugins keep working", s["ha"]["status"] == "connected", p2.notify_recent(s)[0])

        # Restart it, then hang.
        eng.send({"type": "plugin_set_enabled", "plugin": "rust-test", "enabled": False})
        eng.send({"type": "plugin_set_enabled", "plugin": "rust-test", "enabled": True})
        s = eng.wait(lambda s: plugin(s)["status"] == "running", 30, "running again")
        results["load_ms_cached"] = plugin(s)["load_ms"]
        step("restarts after being switched off and on", True, f"started in {plugin(s)['load_ms']:.0f} ms (compiled code cached)")
        t0 = time.time()
        eng.send({"type": "plugin_ui_action", "plugin": "rust-test", "page": "main", "widget": "hang", "toggled": None})
        s = eng.wait(lambda s: plugin(s)["status"] == "failed", 30, "failed after hang")
        step("a plugin that hangs is stopped", True, f"after {time.time() - t0:.1f} s: {plugin(s)['error']}")
        step("engine still connected", s["ha"]["status"] == "connected")

        # Revoke a permission: off until approved again.
        eng.send({"type": "plugin_set_enabled", "plugin": "rust-test", "enabled": True})
        eng.wait(lambda s: plugin(s)["status"] == "running", 30, "running")
        eng.send({"type": "plugin_revoke", "plugin": "rust-test", "permission": "ui.pages"})
        s = eng.wait(lambda s: plugin(s)["status"] == "needs_approval", 10, "needs approval")
        step("revoking a permission disables the plugin", not plugin(s)["pages"])
        eng.send({"type": "plugin_approve", "plugin": "rust-test"})
        s = eng.wait(lambda s: plugin(s)["status"] == "running" and plugin(s)["pages"], 30, "running after approval")
        step("approving again brings it back", True)
    finally:
        eng.quit()
        ha.logout()
        (ROOT / "target" / "live-phase4.json").write_text(json.dumps(results, indent=1))
    failed = [x for x in results["steps"] if not x["ok"]]
    print(f"\n{len(results['steps']) - len(failed)} passed, {len(failed)} failed")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
