#!/usr/bin/env python3
"""End-to-end Web Bridge test in Firefox ESR (WebDriver BiDi, private headless sandbox).

Run ONLY through tools/webbridge-sandbox.sh:
  tools/webbridge-sandbox.sh -- python3 contrib/webbridge/tests/test_e2e_firefox.py

Uses the system Firefox ESR binary and its BiDi webExtension.install temporary-addon
command (no real profile, no Telegram network, no live display).
"""

from __future__ import annotations

import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import unittest
import zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

from e2e_common import (  # noqa: E402
    EMULATOR_DIR,
    HOST_DIR,
    LocalServer,
    Reporter,
    build_ext_test,
    run_edge_matrix,
    run_emulator_matrix,
    sandbox_assert,
    start_daemon,
    static_hygiene_checks,
    write_firefox_manifest,
)

from websockets.sync.client import connect  # noqa: E402


class BiDiError(Exception):
    pass


class BiDi:
    def __init__(self, url: str):
        self.ws = connect(url, open_timeout=5, max_size=64 * 1024 * 1024)
        self.next_id = 1
        self.events = []

    def call(self, method: str, params: dict | None = None, timeout: float = 15.0):
        rid = self.next_id
        self.next_id += 1
        self.ws.send(json.dumps({"id": rid, "method": method, "params": params or {}}))
        deadline = time.time() + timeout
        while time.time() < deadline:
            raw = self.ws.recv(timeout=max(0.1, deadline - time.time()))
            msg = json.loads(raw)
            if msg.get("id") == rid:
                if msg.get("type") == "error":
                    raise BiDiError(f"{method}: {msg.get('error')} {msg.get('message')}")
                return msg.get("result", {})
            self.events.append(msg)
            if len(self.events) > 200:
                self.events = self.events[-100:]
        raise BiDiError(f"{method}: timeout")

    def close(self):
        try:
            self.ws.close()
        except Exception:  # noqa: BLE001
            pass


class BiDiAdapter:
    def __init__(self, bidi: BiDi, context: str):
        self.bidi = bidi
        self.context = context

    def goto(self, url: str):
        self.bidi.call("browsingContext.navigate", {"context": self.context, "url": url, "wait": "complete"}, timeout=20.0)
        try:
            self.bidi.call("browsingContext.activate", {"context": self.context}, timeout=5.0)
        except BiDiError:
            pass

    def wait_ms(self, ms: int):
        time.sleep(ms / 1000.0)

    def eval_json(self, expr: str):
        wrapped = "(() => { const v = (" + expr + "); return JSON.stringify(v === undefined ? null : v); })()"
        res = self.bidi.call("script.evaluate", {
            "expression": wrapped,
            "target": {"context": self.context},
            "awaitPromise": True,
        })
        remote = res.get("result", {})
        if remote.get("type") == "string":
            return json.loads(remote["value"])
        raise AssertionError(f"unexpected BiDi evaluate result: {res}")


def free_port() -> int:
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.bind(("127.0.0.1", 0))
    p = s.getsockname()[1]
    s.close()
    return p


def make_xpi(ext_dir: str, path: str) -> None:
    with zipfile.ZipFile(path, "w", compression=zipfile.ZIP_DEFLATED) as z:
        for name in ("manifest.json", "background.js", "content.js"):
            z.write(os.path.join(ext_dir, name), name)


class FirefoxE2E(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        sandbox_assert()
        cls.tmp = tempfile.mkdtemp(prefix="gorca-wb-ff-")
        ext_root = os.path.join(cls.tmp, "ext")
        build_ext_test(ext_root)
        cls.ext = os.path.join(ext_root, "firefox")
        cls.xpi = os.path.join(cls.tmp, "gorca-web@gorca.local.xpi")
        make_xpi(cls.ext, cls.xpi)
        cls.profile = os.path.join(cls.tmp, "profile")
        os.makedirs(cls.profile, mode=0o700)
        with open(os.path.join(cls.profile, "user.js"), "w", encoding="utf-8") as f:
            for pref in [
                'user_pref("browser.shell.checkDefaultBrowser", false);',
                'user_pref("app.update.disabledForTesting", true);',
                'user_pref("datareporting.policy.dataSubmissionEnabled", false);',
                'user_pref("datareporting.healthreport.uploadEnabled", false);',
                'user_pref("toolkit.telemetry.enabled", false);',
                'user_pref("extensions.update.enabled", false);',
                'user_pref("browser.safebrowsing.malware.enabled", false);',
                'user_pref("browser.safebrowsing.phishing.enabled", false);',
                'user_pref("network.captive-portal-service.enabled", false);',
                'user_pref("network.connectivity-service.enabled", false);',
                'user_pref("browser.startup.homepage_override.mstone", "ignore");',
                'user_pref("startup.homepage_welcome_url", "");',
                'user_pref("devtools.console.stdout.content", true);',
            ]:
                f.write(pref + "\n")
        write_firefox_manifest(os.environ["HOME"], os.path.join(HOST_DIR, "gorca-webbridge"))
        cls.daemon = start_daemon(cls.tmp, enabled=True)
        cls.server = LocalServer()
        cls.port = cls.server.start()
        cls.bidi_port = free_port()
        cls.log_path = os.path.join(cls.tmp, "firefox.log")
        cls.log_file = open(cls.log_path, "wb")
        env = dict(os.environ)
        env["GORCA_WEBBRIDGE_SOCKET"] = cls.daemon.socket_path
        env["MOZ_HEADLESS"] = "1"
        cls.proc = subprocess.Popen(
            ["firefox", "--headless", "--new-instance", "--no-remote", "-profile", cls.profile,
             "--remote-debugging-port", str(cls.bidi_port), "about:blank"],
            stdin=subprocess.DEVNULL, stdout=cls.log_file, stderr=subprocess.STDOUT,
            env=env, start_new_session=True,
        )
        deadline = time.time() + 20
        cls.bidi = None
        while time.time() < deadline:
            if cls.proc.poll() is not None:
                break
            try:
                cls.bidi = BiDi(f"ws://127.0.0.1:{cls.bidi_port}/session")
                break
            except Exception:  # noqa: BLE001
                time.sleep(0.2)
        if cls.bidi is None:
            raise AssertionError("Firefox BiDi did not start; log=" + open(cls.log_path, encoding="utf-8", errors="replace").read()[-2000:])
        cls.bidi.call("session.new", {"capabilities": {}})
        inst = cls.bidi.call("webExtension.install", {"extensionData": {"type": "archivePath", "path": cls.xpi}})
        if inst.get("extension") != "gorca-web@gorca.local":
            raise AssertionError(f"unexpected extension install result: {inst}")
        if not cls.daemon.wait_ready(15.0):
            # dump Firefox log tail and extension state for debugging
            tail = open(cls.log_path, encoding="utf-8", errors="replace").read()[-3000:]
            raise AssertionError(f"bridge not ready: {cls.daemon.snapshot()} log={tail}")
        created = cls.bidi.call("browsingContext.create", {"type": "tab"})
        cls.context = created["context"]
        cls.adapter = BiDiAdapter(cls.bidi, cls.context)
        cls.adapter.goto(f"http://127.0.0.1:{cls.port}/emulator.html")
        cls.adapter.wait_ms(300)

    @classmethod
    def tearDownClass(cls):
        try:
            if getattr(cls, "bidi", None):
                cls.bidi.close()
        finally:
            if getattr(cls, "proc", None) and cls.proc.poll() is None:
                try:
                    os.killpg(cls.proc.pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
                try:
                    cls.proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    try:
                        os.killpg(cls.proc.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    cls.proc.wait(timeout=3)
            if getattr(cls, "log_file", None):
                cls.log_file.close()
            if getattr(cls, "server", None):
                cls.server.stop()
            if getattr(cls, "daemon", None):
                cls.daemon.close()
            shutil.rmtree(getattr(cls, "tmp", ""), ignore_errors=True)

    def test_01_handshake_and_hygiene(self):
        report = Reporter("firefox", os.path.join(EMULATOR_DIR, "results", "firefox.json"))
        snap = self.daemon.snapshot()
        self.assertEqual(snap["state"], "READY")
        self.assertEqual(snap["extension_id"], "gorca-web@gorca.local")
        self.assertEqual(snap["browser"], "firefox")
        self.assertTrue(any(o == "http://127.0.0.1/*" for o in snap["origins"]), snap)
        report.pass_("handshake", f"proto={snap['proto']} origins={snap['origins']}")
        hy = static_hygiene_checks()
        self.assertTrue(hy["ok"], hy)
        report.pass_("static_hygiene", f"content={hy['content_bytes']}B background={hy['background_bytes']}B")
        report.save({"snapshot": snap, "hygiene": hy})

    def test_02_emulator_matrix(self):
        report = Reporter("firefox", os.path.join(EMULATOR_DIR, "results", "firefox_emulator.json"))
        run_emulator_matrix(self.adapter, self.port, self.daemon, report)
        self.adapter.goto(f"http://127.0.0.1:{self.port}/emulator.html")
        self.adapter.wait_ms(150)
        report.save({"snapshot": self.daemon.snapshot()})

    def test_03_edge_matrix(self):
        report = Reporter("firefox", os.path.join(EMULATOR_DIR, "results", "firefox_edge.json"))
        run_edge_matrix(self.adapter, self.port, self.daemon, report)
        report.save({"snapshot": self.daemon.snapshot(), "captured_frames": len(self.daemon.captured_frames())})


if __name__ == "__main__":
    unittest.main(verbosity=2)
