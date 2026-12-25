#!/usr/bin/env python3
"""End-to-end Web Bridge test in Chromium (Playwright, private headless sandbox).

Run ONLY through tools/webbridge-sandbox.sh:
  tools/webbridge-sandbox.sh -- python3 contrib/webbridge/tests/test_e2e_chromium.py
"""

from __future__ import annotations

import json
import os
import shutil
import sys
import tempfile
import time
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

from e2e_common import (  # noqa: E402
    EMULATOR_DIR,
    HOST_DIR,
    Reporter,
    LocalServer,
    build_ext_test,
    run_edge_matrix,
    run_emulator_matrix,
    sandbox_assert,
    start_daemon,
    static_hygiene_checks,
    write_chromium_manifest,
)

try:
    from playwright.sync_api import sync_playwright
except Exception as exc:  # pragma: no cover
    print(f"playwright unavailable: {exc}", file=sys.stderr)
    raise


class PlaywrightAdapter:
    def __init__(self, page):
        self.page = page

    def goto(self, url: str):
        self.page.goto(url, wait_until="load")

    def wait_ms(self, ms: int):
        self.page.wait_for_timeout(ms)

    def eval_json(self, expr: str):
        raw = self.page.evaluate("(expr) => JSON.stringify(eval(expr))", expr)
        return json.loads(raw) if raw is not None else None


class ChromiumE2E(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        sandbox_assert()
        cls.tmp = tempfile.mkdtemp(prefix="gorca-wb-chr-")
        ext_root = os.path.join(cls.tmp, "ext")
        build_ext_test(ext_root)
        cls.ext = os.path.join(ext_root, "chromium")
        cls.profile = os.path.join(cls.tmp, "profile")
        os.makedirs(cls.profile)
        cls.manifest = write_chromium_manifest(cls.profile, os.path.join(HOST_DIR, "gorca-webbridge"))
        cls.daemon = start_daemon(cls.tmp, enabled=True)
        cls.server = LocalServer()
        cls.port = cls.server.start()
        cls.pw = sync_playwright().start()
        launch_env = dict(os.environ)
        launch_env["GORCA_WEBBRIDGE_SOCKET"] = cls.daemon.socket_path
        cls.ctx = cls.pw.chromium.launch_persistent_context(
            cls.profile,
            executable_path="/usr/bin/chromium",
            headless=True,
            env=launch_env,
            args=[
                f"--disable-extensions-except={cls.ext}",
                f"--load-extension={cls.ext}",
                "--no-sandbox",
            ],
            viewport={"width": 1280, "height": 800},
        )
        cls.page = cls.ctx.new_page()
        cls.page.goto(f"http://127.0.0.1:{cls.port}/emulator.html", wait_until="load")
        deadline = time.time() + 15
        while time.time() < deadline and not cls.ctx.service_workers:
            time.sleep(0.1)
        if not cls.ctx.service_workers:
            raise AssertionError("extension service worker did not start")
        cls.sw = cls.ctx.service_workers[0]
        if not cls.daemon.wait_ready(10.0):
            raise AssertionError(f"bridge not ready: {cls.daemon.snapshot()}")
        cls.page.wait_for_timeout(300)

    @classmethod
    def tearDownClass(cls):
        try:
            if getattr(cls, "ctx", None):
                cls.ctx.close()
        finally:
            if getattr(cls, "pw", None):
                cls.pw.stop()
            if getattr(cls, "server", None):
                cls.server.stop()
            if getattr(cls, "daemon", None):
                cls.daemon.close()
            shutil.rmtree(getattr(cls, "tmp", ""), ignore_errors=True)

    def test_01_extension_handshake_and_hygiene(self):
        report = Reporter("chromium", os.path.join(EMULATOR_DIR, "results", "chromium.json"))
        snap = self.daemon.snapshot()
        self.assertEqual(snap["state"], "READY")
        self.assertEqual(snap["extension_id"], "kegjemngccbbnpafcjalhainckbniakg")
        self.assertEqual(snap["browser"], "chromium")
        self.assertTrue(any(o == "http://127.0.0.1/*" for o in snap["origins"]), snap)
        self.assertEqual(self.sw.evaluate("() => chrome.runtime.id"), "kegjemngccbbnpafcjalhainckbniakg")
        report.pass_("handshake", f"proto={snap['proto']} origins={snap['origins']}")
        hy = static_hygiene_checks()
        self.assertTrue(hy["ok"], hy)
        report.pass_("static_hygiene", f"content={hy['content_bytes']}B background={hy['background_bytes']}B")
        # no page text is stored in extension storage (not requested) and no page listener installed by content.js
        report.save({"snapshot": snap, "hygiene": hy})

    def test_02_emulator_matrix(self):
        report = Reporter("chromium", os.path.join(EMULATOR_DIR, "results", "chromium_emulator.json"))
        run_emulator_matrix(PlaywrightAdapter(self.page), self.port, self.daemon, report)
        # restore active tab to emulator for any later test
        self.page.goto(f"http://127.0.0.1:{self.port}/emulator.html", wait_until="load")
        self.page.wait_for_timeout(150)
        report.save({"snapshot": self.daemon.snapshot()})

    def test_03_edge_matrix(self):
        report = Reporter("chromium", os.path.join(EMULATOR_DIR, "results", "chromium_edge.json"))
        run_edge_matrix(PlaywrightAdapter(self.page), self.port, self.daemon, report)
        report.save({"snapshot": self.daemon.snapshot(), "captured_frames": len(self.daemon.captured_frames())})


if __name__ == "__main__":
    unittest.main(verbosity=2)
