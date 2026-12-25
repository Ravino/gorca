#!/usr/bin/env python3
"""Build the gorca-web WebExtension variants (plain JS, no dependencies).

Usage:
  build_extension.py [--out DIR] [--test]

--test produces manifests that pre-grant localhost host permissions for the
private Playwright/BiDi fixture tests only (never shipped).  Normal builds use
optional_host_permissions and request per-origin consent from the toolbar
action (two-key with gorca's [webbridge] enabled flag).
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
EXT = os.path.abspath(os.path.join(HERE, "..", "extension"))
SRC_FILES = ("background.js", "content.js")


def render_manifest(browser: str, test: bool) -> dict:
    path = os.path.join(EXT, "manifests", f"manifest.{browser}.json")
    with open(path, encoding="utf-8") as f:
        m = json.load(f)
    if test:
        local = ["http://127.0.0.1/*", "http://localhost/*"]
        m["host_permissions"] = local
        m["optional_host_permissions"] = [p for p in m.get("optional_host_permissions", []) if p not in local]
    return m


def build(out_dir: str, test: bool) -> None:
    for browser in ("chromium", "firefox"):
        d = os.path.join(out_dir, browser)
        if os.path.isdir(d):
            shutil.rmtree(d)
        os.makedirs(d)
        for name in SRC_FILES:
            shutil.copyfile(os.path.join(EXT, "src", name), os.path.join(d, name))
        with open(os.path.join(d, "manifest.json"), "w", encoding="utf-8") as f:
            json.dump(render_manifest(browser, test), f, indent=2)
            f.write("\n")


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", default=os.path.abspath(os.path.join(HERE, "..", "dist")))
    ap.add_argument("--test", action="store_true")
    args = ap.parse_args()
    build(args.out, args.test)
    print(args.out)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
