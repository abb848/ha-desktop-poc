"""Ship a plugin with the app: copies it into `plugins/<id>/` next to the app's executable.

    python scripts/ship-plugin.py ../ha-desktop-poc-notifications/target/wasm32-wasip2/release/notifications.wasm \
        --manifest ../ha-desktop-poc-notifications/ha-desktop-plugins.json [--app-dir target/release]

Shipped plugins come approved and switched on; users can switch them off but not remove them.
Their changes are kept in the user's data folder. Stdlib only.
"""

from __future__ import annotations

import argparse
import json
import shutil
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("wasm")
    ap.add_argument("--manifest", required=True, help="the plugin repo's ha-desktop-plugins.json")
    ap.add_argument("--id", help="plugin id, if the manifest lists more than one")
    ap.add_argument("--app-dir", default=str(ROOT / "target" / "release"))
    args = ap.parse_args()

    plugins = json.loads(Path(args.manifest).read_text(encoding="utf-8"))["plugins"]
    entry = next(p for p in plugins if args.id in (None, p["id"]))
    out = Path(args.app_dir) / "plugins" / entry["id"]
    out.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(args.wasm, out / "plugin.wasm")
    (out / "plugin.json").write_text(json.dumps({
        "id": entry["id"],
        "name": entry["name"],
        "version": entry["version"],
        "description": entry.get("description", ""),
        "requested": entry["permissions"],
        "granted": entry["permissions"],
        "enabled": True,
    }, indent=2), encoding="utf-8")
    print(f"shipped {entry['id']} {entry['version']} in {out}")


if __name__ == "__main__":
    main()
