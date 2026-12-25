#!/usr/bin/env python3
"""Two-key consent test: production extension (optional host permissions) must NOT connect
or be injected on a site the user has not granted.  Run inside tools/webbridge-sandbox.sh."""
from __future__ import annotations

import os
import shutil
import sys
import tempfile
import time
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from e2e_common import (  # noqa: E402
    HOST_DIR, LocalServer, build_ext_prod, sandbox_assert, start_daemon, write_chromium_manifest,
)
from playwright.sync_api import sync_playwright  # noqa: E402


class ConsentChromium(unittest.TestCase):
    def test_unpermitted_extension_does_not_connect(self):
        sandbox_assert()
        tmp = tempfile.mkdtemp(prefix="gorca-wb-consent-")
        daemon = None
        server = None
        pw = None
        ctx = None
        try:
            ext_root = os.path.join(tmp, "ext")
            build_ext_prod(ext_root)
            ext = os.path.join(ext_root, "chromium")
            profile = os.path.join(tmp, "profile")
            os.makedirs(profile)
            write_chromium_manifest(profile, os.path.join(HOST_DIR, "gorca-webbridge"))
            daemon = start_daemon(tmp, enabled=True)
            server = LocalServer()
            port = server.start()
            pw = sync_playwright().start()
            env = dict(os.environ)
            env["GORCA_WEBBRIDGE_SOCKET"] = daemon.socket_path
            ctx = pw.chromium.launch_persistent_context(
                profile, executable_path="/usr/bin/chromium", headless=True, env=env,
                args=[f"--disable-extensions-except={ext}", f"--load-extension={ext}", "--no-sandbox"],
                viewport={"width": 1280, "height": 800},
            )
            page = ctx.new_page()
            page.goto(f"http://127.0.0.1:{port}/emulator.html", wait_until="load")
            page.wait_for_timeout(1800)
            self.assertTrue(ctx.service_workers, "extension background should load")
            sw = ctx.service_workers[0]
            origins = sw.evaluate("() => chrome.permissions.getAll()")
            self.assertEqual(origins.get("origins"), [])
            snap = daemon.snapshot()
            self.assertEqual(snap["counters"]["connections"], 0, snap)
            self.assertEqual(snap["counters"]["frames_in"], 0, snap)
            self.assertEqual(snap["counters"]["frames_out"], 0, snap)
            self.assertNotEqual(snap["state"], "READY", snap)
            # Even a direct daemon call cannot reach the page without a granted origin.
            self.assertEqual(daemon.captured_frames(), [])
            # page remains untouched by any dispatcher (no content script injected on its own)
            self.assertEqual(page.evaluate("() => document.title"), "Telegram Web A emulator (sanitized, local only)")
            print("PASS [chromium] consent_default_off no host permission -> zero bridge connections/frames", flush=True)
        finally:
            if ctx:
                ctx.close()
            if pw:
                pw.stop()
            if server:
                server.stop()
            if daemon:
                daemon.close()
            shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    unittest.main(verbosity=2)
