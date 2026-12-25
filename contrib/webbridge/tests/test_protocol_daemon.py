#!/usr/bin/env python3
"""Unit tests for the gorca Web Bridge protocol, daemon actor and native host relay."""

from __future__ import annotations

import hashlib
import json
import os
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
HOST_DIR = os.path.abspath(os.path.join(HERE, "..", "host"))
sys.path.insert(0, HOST_DIR)

from gorca_webbridge_protocol import (  # noqa: E402
    CHROMIUM_EXT_ID,
    FIREFOX_EXT_ID,
    BridgeError,
    ProtocolError,
    TokenBucket,
    build_descriptor,
    encode_frame,
    name_hash,
    origin_matches_origin,
    origin_pattern,
    read_frame,
    validate_descriptor,
    validate_dispatch_reply,
    validate_hello,
    validate_origin,
    validate_resolve_reply,
    write_frame,
)
from gorca_webbridge_daemon import BridgeConfig, BridgeDaemon  # noqa: E402

HANDLE = "h_" + "ab" * 16
RECT = {"x": 10.0, "y": 20.0, "width": 100.0, "height": 30.0}
FLAGS = {"visible": True, "onScreen": True, "hitTest": True, "disabled": False, "inert": False,
         "ariaHidden": False, "password": False, "secret": False, "focusable": True, "covered": False}
STATE = {"checked": None, "ariaChecked": None, "ariaExpanded": None, "ariaSelected": None,
         "ariaPressed": None, "activeElement": "none"}


class FakeExtension:
    """Minimal protocol peer for daemon tests (runs in its own thread)."""

    def __init__(self, socket_path: str, *, origins=None, private=False, proto=1,
                 extension_id=CHROMIUM_EXT_ID, browser="chromium", version="0.2.0", name="fake"):
        self.name = name
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(5.0)
        self.sock.connect(socket_path)
        self.rfile = self.sock.makefile("rb")
        self.wfile = self.sock.makefile("wb")
        self.received = []
        self.lock = threading.Lock()
        self.hello_ack = None
        self.closed = threading.Event()
        self.running = True
        self.handler = self._default_handler
        self.delays = {}
        self.origins = list(origins or [])
        self.private = private
        self.proto = proto
        self.extension_id = extension_id
        self.browser = browser
        self.version = version
        self._conn_thread = None

    def connect_hello(self):
        self.send({"v": 1, "type": "hello", "proto": self.proto, "extension_id": self.extension_id,
                   "browser": self.browser, "version": self.version, "private": self.private,
                   "origins": self.origins})
        self.hello_ack = self.recv_raw()
        self._conn_thread = threading.Thread(target=self._loop, daemon=True)
        self._conn_thread.start()
        return self.hello_ack

    def send(self, msg):
        write_frame(self.wfile, msg)

    def recv_raw(self):
        return read_frame(self.rfile)

    def _default_handler(self, msg):
        t = msg.get("type")
        if t == "resolve":
            return {"v": 1, "type": "resolved", "id": msg["id"], "ok": True, "handle": HANDLE,
                    "rect": RECT, "flags": FLAGS, "state": STATE}
        if t == "dispatch":
            return {"v": 1, "type": "dispatched", "id": msg["id"], "ok": True, "delivered": True,
                    "cancelled": False, "focused": False, "state": STATE, "rect": RECT}
        if t == "release":
            return {"v": 1, "type": "released", "id": msg["id"], "ok": True}
        if t == "invalidate":
            return {"v": 1, "type": "invalidated", "id": msg["id"], "ok": True}
        if t == "ping":
            return {"v": 1, "type": "pong", "id": msg["id"], "ok": True}
        if t == "status":
            return {"v": 1, "type": "status_reply", "id": msg["id"], "ok": True, "ready": True}
        return {"v": 1, "type": "error", "id": msg.get("id", 0), "error": "Unsupported"}

    def _loop(self):
        try:
            while self.running:
                msg = read_frame(self.rfile)
                if msg is None:
                    break
                with self.lock:
                    self.received.append(msg)
                delay = self.delays.get(msg.get("type"), 0)
                reply = self.handler(msg)

                def send_reply(r=reply, d=delay):
                    if d:
                        time.sleep(d)
                    if r is not None and self.running:
                        try:
                            with self.lock:
                                write_frame(self.wfile, r)
                        except OSError:
                            pass

                if delay:
                    threading.Thread(target=send_reply, daemon=True).start()
                elif reply is not None and self.running:
                    try:
                        with self.lock:
                            write_frame(self.wfile, reply)
                    except OSError:
                        break
        except (OSError, ProtocolError):
            pass
        finally:
            self.closed.set()

    def count_type(self, t):
        with self.lock:
            return sum(1 for m in self.received if m.get("type") == t)

    def snapshot_received(self):
        with self.lock:
            return json.loads(json.dumps(self.received))

    def send_raw(self, data: bytes):
        self.sock.sendall(data)

    def close(self):
        self.running = False
        try:
            self.sock.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        for f in (self.rfile, self.wfile):
            try:
                f.close()
            except OSError:
                pass
        try:
            self.sock.close()
        except OSError:
            pass
        self.closed.wait(1.0)


def make_daemon(tmp: str, **kw) -> BridgeDaemon:
    cfg = BridgeConfig(
        enabled=kw.pop("enabled", True),
        socket_path=os.path.join(tmp, "webbridge.sock"),
        name_salt=kw.pop("name_salt", "0123456789abcdef0123456789abcdef"),
        peer_allow_same_uid=kw.pop("peer_allow_same_uid", True),
        capture_frames=kw.pop("capture_frames", False),
        **kw,
    )
    d = BridgeDaemon(cfg)
    d.start()
    return d


def connect_fake(tmp: str, daemon: BridgeDaemon, **kw) -> FakeExtension:
    fx = FakeExtension(daemon.socket_path, **kw)
    ack = fx.connect_hello()
    assert ack and ack.get("ok") is True, ack
    assert daemon.wait_ready(2.0)
    return fx


DESC = {"tag": "div", "id": "x", "classes": ["Box"], "role": "button", "ancestors": [],
        "sibling_index": 0, "name_hash": ""}


class ProtocolTests(unittest.TestCase):
    def test_framing_roundtrip_and_errors(self):
        import io
        buf = io.BytesIO()
        write_frame(buf, {"v": 1, "type": "ping", "id": 7})
        buf.seek(0)
        self.assertEqual(read_frame(buf), {"v": 1, "type": "ping", "id": 7})
        self.assertIsNone(read_frame(buf))
        with self.assertRaises(ProtocolError) as cm:
            read_frame(io.BytesIO(b"\x01\x02"))
        self.assertEqual(cm.exception.code, "Malformed")
        with self.assertRaises(ProtocolError) as cm:
            read_frame(io.BytesIO(b"\xff\xff\xff\xff" + b"{}"), max_frame=1024)
        self.assertEqual(cm.exception.code, "FrameTooLarge")
        with self.assertRaises(ProtocolError):
            encode_frame({"x": "a" * 70000})

    def test_descriptor_validation_and_hash(self):
        salt = "s"
        self.assertEqual(name_hash(salt, "  Play   voice "), hashlib.sha256(b"s\x00Play voice").hexdigest())
        d = build_descriptor("div", id="m1", classes=["b", "a", "a"], role="button",
                             ancestors=[{"tag": "div", "id": "msgs", "classes": ["c", "d", "c"]}],
                             sibling_index=3, name="Play voice", salt=salt)
        self.assertEqual(d["classes"], ["a", "b"])
        self.assertEqual(d["ancestors"][0]["classes"], ["c", "d"])
        self.assertEqual(validate_descriptor(d), d)
        for bad in (
            {"tag": "div", "selector": "#m1"},
            {"tag": "DIV"},
            {"tag": "div", "classes": ["a b"]},
            {"tag": "div", "ancestors": [{"tag": "div", "text": "x"}]},
            {"tag": "div", "name_hash": "zz"},
            {"tag": "div", "sibling_index": -1},
        ):
            with self.assertRaises(ProtocolError, msg=bad):
                validate_descriptor(bad)

    def test_origin_validation_and_pattern(self):
        self.assertEqual(origin_pattern("http://127.0.0.1:8080"), "http://127.0.0.1/*")
        self.assertEqual(origin_pattern("https://web.telegram.org"), "https://web.telegram.org/*")
        self.assertTrue(origin_matches_origin("http://127.0.0.1/*", "http://127.0.0.1:9999"))
        self.assertFalse(origin_matches_origin("http://127.0.0.1/*", "http://localhost:9999"))
        for bad in ("http://127.0.0.1/path", "file:///tmp/x", "http://user@a", "javascript:alert(1)", "http://a:99999"):
            with self.assertRaises(ProtocolError, msg=bad):
                validate_origin(bad)

    def test_hello_validation(self):
        h = validate_hello({"v": 1, "type": "hello", "proto": 1, "extension_id": FIREFOX_EXT_ID,
                            "browser": "firefox", "version": "0.2.0", "private": False,
                            "origins": ["http://127.0.0.1/*"]})
        self.assertEqual(h["browser"], "firefox")
        with self.assertRaises(ProtocolError):
            validate_hello({"v": 1, "type": "hello", "proto": 1, "extension_id": "x",
                            "browser": "firefox", "version": "0.2.0", "private": "no"})

    def test_reply_validators_reject_content(self):
        good = {"v": 1, "type": "resolved", "id": 1, "ok": True, "handle": HANDLE,
                "rect": RECT, "flags": FLAGS, "state": STATE}
        self.assertEqual(validate_resolve_reply(good), good)
        leaky = dict(good, text="page text")
        with self.assertRaises(ProtocolError):
            validate_resolve_reply(leaky)
        bad_state = dict(good, state={"ariaChecked": "maybe"})
        with self.assertRaises(ProtocolError):
            validate_resolve_reply(bad_state)
        d = {"v": 1, "type": "dispatched", "id": 1, "ok": True, "delivered": True,
             "cancelled": False, "focused": False, "state": STATE}
        self.assertEqual(validate_dispatch_reply(d)["delivered"], True)
        with self.assertRaises(ProtocolError):
            validate_dispatch_reply(dict(d, name="x"))

    def test_token_bucket(self):
        now = [0.0]
        b = TokenBucket(rate=10.0, burst=3, clock=lambda: now[0])
        self.assertTrue(b.allow())
        self.assertTrue(b.allow())
        self.assertTrue(b.allow())
        self.assertFalse(b.allow())
        now[0] = 0.1
        self.assertTrue(b.allow())
        self.assertFalse(b.allow())


class DaemonTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="gorca-wb-test-")
        self.daemons = []
        self.fakes = []

    def tearDown(self):
        for f in self.fakes:
            f.close()
        for d in self.daemons:
            d.close()
        import shutil
        shutil.rmtree(self.tmp, ignore_errors=True)

    def daemon(self, **kw):
        d = make_daemon(self.tmp, **kw)
        self.daemons.append(d)
        return d

    def fake(self, d, **kw):
        f = connect_fake(self.tmp, d, **kw)
        self.fakes.append(f)
        return f

    def test_disabled_default_sends_zero_frames(self):
        d = self.daemon(enabled=False)
        fx = self.fake(d, origins=["http://127.0.0.1/*"])
        self.assertFalse(fx.hello_ack["enabled"])
        with self.assertRaises(BridgeError) as cm:
            d.resolve("http://127.0.0.1:8080", DESC)
        self.assertEqual(cm.exception.code, "NotEnabled")
        with self.assertRaises(BridgeError) as cm:
            d.ping()
        self.assertEqual(cm.exception.code, "NotEnabled")
        self.assertEqual(fx.count_type("resolve"), 0)
        self.assertEqual(fx.count_type("ping"), 0)
        self.assertEqual(d.counters()["refused"].get("NotEnabled"), 2)

    def test_handshake_rejections(self):
        d = self.daemon(enabled=True)
        bad_proto = FakeExtension(d.socket_path, proto=2)
        ack = bad_proto.connect_hello()
        self.assertFalse(ack["ok"])
        self.assertEqual(ack["error"], "VersionMismatch")
        bad_proto.close()
        bad_id = FakeExtension(d.socket_path, extension_id="evil@x")
        ack = bad_id.connect_hello()
        self.assertEqual(ack["error"], "Forbidden")
        bad_id.close()
        priv = FakeExtension(d.socket_path, private=True)
        ack = priv.connect_hello()
        self.assertEqual(ack["error"], "Private")
        priv.close()
        self.assertNotEqual(d.state(), "READY")

    def test_activate_happy_path_and_release(self):
        d = self.daemon(enabled=True, capture_frames=True)
        fx = self.fake(d, origins=["http://127.0.0.1/*"])
        out = d.activate("http://127.0.0.1:4321", DESC, "context_menu")
        self.assertTrue(out["dispatched"]["delivered"])
        types = [m["type"] for m in fx.snapshot_received()]
        self.assertEqual(types, ["resolve", "dispatch", "release"])
        rec = fx.snapshot_received()
        self.assertEqual(rec[0]["intent"], "context_menu")
        self.assertEqual(rec[0]["origin"], "http://127.0.0.1:4321")
        self.assertEqual(rec[1]["recipe"], "context_menu")
        self.assertEqual(rec[1]["handle"], HANDLE)
        self.assertEqual(rec[2]["handle"], HANDLE)
        self.assertEqual(d.counters()["requests"], 3)

    def test_secret_refused_zero_frames(self):
        d = self.daemon(enabled=True)
        fx = self.fake(d, origins=["http://127.0.0.1/*"])
        with self.assertRaises(BridgeError) as cm:
            d.resolve("http://127.0.0.1:8080", DESC, secret=True)
        self.assertEqual(cm.exception.code, "Secret")
        with self.assertRaises(BridgeError) as cm:
            d.activate("http://127.0.0.1:8080", DESC, "toggle", secret=True)
        self.assertEqual(cm.exception.code, "Secret")
        self.assertEqual(fx.count_type("resolve"), 0)
        self.assertEqual(fx.count_type("dispatch"), 0)
        self.assertEqual(d.counters()["refused"].get("Secret"), 2)

    def test_origin_denied_zero_frames_then_permissions_update(self):
        d = self.daemon(enabled=True)
        fx = self.fake(d, origins=["http://127.0.0.1/*"])
        with self.assertRaises(BridgeError) as cm:
            d.resolve("http://localhost:8080", DESC)
        self.assertEqual(cm.exception.code, "Denied")
        self.assertEqual(fx.count_type("resolve"), 0)
        d.resolve("http://127.0.0.1:1234", DESC)
        fx.send({"v": 1, "type": "permissions", "origins": ["http://localhost/*"]})
        deadline = time.time() + 1.0
        while time.time() < deadline:
            if any(o == "http://localhost/*" for o in d.snapshot()["origins"]):
                break
            time.sleep(0.01)
        with self.assertRaises(BridgeError) as cm:
            d.resolve("http://127.0.0.1:1234", DESC)
        self.assertEqual(cm.exception.code, "Denied")
        d.resolve("http://localhost:55", DESC)

    def test_extension_error_and_bad_reply(self):
        d = self.daemon(enabled=True)
        fx = self.fake(d, origins=["http://127.0.0.1/*"])
        fx.handler = lambda m: {"v": 1, "type": "resolved", "id": m["id"], "ok": False, "error": "Ambiguous"}
        with self.assertRaises(BridgeError) as cm:
            d.resolve("http://127.0.0.1:1", DESC)
        self.assertEqual(cm.exception.code, "Ambiguous")
        fx.handler = lambda m: {"v": 1, "type": "resolved", "id": m["id"], "ok": True, "handle": HANDLE,
                                "rect": RECT, "flags": FLAGS, "state": STATE, "text": "leak"}
        with self.assertRaises(BridgeError) as cm:
            d.resolve("http://127.0.0.1:1", DESC)
        self.assertEqual(cm.exception.code, "Malformed")
        fx.handler = lambda m: None  # no reply -> deadline
        t0 = time.monotonic()
        with self.assertRaises(BridgeError) as cm:
            d.resolve("http://127.0.0.1:1", DESC, deadline_ms=80)
        dt = time.monotonic() - t0
        self.assertEqual(cm.exception.code, "Timeout")
        self.assertGreaterEqual(dt, 0.06)
        self.assertLess(dt, 0.5)
        self.assertEqual(d.counters()["timeouts"], 1)

    def test_late_reply_ignored(self):
        d = self.daemon(enabled=True)
        fx = self.fake(d, origins=["http://127.0.0.1/*"])
        fx.delays["resolve"] = 0.25
        with self.assertRaises(BridgeError) as cm:
            d.resolve("http://127.0.0.1:1", DESC, deadline_ms=80)
        self.assertEqual(cm.exception.code, "Timeout")
        time.sleep(0.3)
        self.assertGreaterEqual(d.counters()["late_replies"], 1)

    def test_pending_queue_bound(self):
        d = self.daemon(enabled=True, max_pending=2)
        fx = self.fake(d, origins=["http://127.0.0.1/*"])
        fx.delays["resolve"] = 0.25
        errs = []

        def run():
            try:
                d.resolve("http://127.0.0.1:1", DESC, deadline_ms=500)
            except BridgeError as e:
                errs.append(e.code)

        ts = [threading.Thread(target=run) for _ in range(2)]
        for t in ts:
            t.start()
        deadline = time.time() + 1.0
        while time.time() < deadline:
            if fx.count_type("resolve") >= 2:
                break
            time.sleep(0.01)
        with self.assertRaises(BridgeError) as cm:
            d.resolve("http://127.0.0.1:1", DESC, deadline_ms=500)
        self.assertEqual(cm.exception.code, "Busy")
        for t in ts:
            t.join(2.0)
        self.assertEqual(errs, [])

    def test_one_inflight_dispatch(self):
        d = self.daemon(enabled=True)
        fx = self.fake(d, origins=["http://127.0.0.1/*"])
        fx.delays["dispatch"] = 0.25
        errs = []

        def run():
            try:
                d.dispatch(HANDLE, "click", deadline_ms=500)
            except BridgeError as e:
                errs.append(e.code)

        t = threading.Thread(target=run)
        t.start()
        deadline = time.time() + 1.0
        while time.time() < deadline:
            if fx.count_type("dispatch") >= 1:
                break
            time.sleep(0.01)
        with self.assertRaises(BridgeError) as cm:
            d.dispatch(HANDLE, "click")
        self.assertEqual(cm.exception.code, "Busy")
        t.join(2.0)
        self.assertEqual(errs, [])

    def test_rate_limit(self):
        d = self.daemon(enabled=True, rate=0.01, burst=1)
        fx = self.fake(d, origins=["http://127.0.0.1/*"])
        self.assertTrue(d.ping()["ok"])
        with self.assertRaises(BridgeError) as cm:
            d.ping()
        self.assertEqual(cm.exception.code, "RateLimited")
        self.assertEqual(fx.count_type("ping"), 1)

    def test_malformed_frame_closes_and_reconnect(self):
        d = self.daemon(enabled=True)
        fx = self.fake(d, origins=["http://127.0.0.1/*"])
        fx.send_raw(b"\x05\x00\x00\x00{bad}")
        self.assertTrue(fx.closed.wait(2.0))
        self.assertGreaterEqual(d.counters()["malformed"], 1)
        self.assertTrue(d.wait_state("STALE", 2.0))
        fx2 = self.fake(d, origins=["http://127.0.0.1/*"])
        self.assertTrue(d.ping()["ok"])

    def test_disconnect_pending_and_stale(self):
        d = self.daemon(enabled=True)
        fx = self.fake(d, origins=["http://127.0.0.1/*"])
        fx.handler = lambda m: None
        errs = []

        def run():
            try:
                d.resolve("http://127.0.0.1:1", DESC, deadline_ms=500)
            except BridgeError as e:
                errs.append(e.code)

        t = threading.Thread(target=run)
        t.start()
        time.sleep(0.05)
        fx.close()
        t.join(2.0)
        self.assertEqual(errs, ["Disconnected"])
        self.assertTrue(d.wait_state("STALE", 2.0))

    def test_release_and_invalidate(self):
        d = self.daemon(enabled=True)
        fx = self.fake(d, origins=["http://127.0.0.1/*"])
        d.release(HANDLE)
        d.invalidate()
        self.assertEqual(fx.count_type("release"), 1)
        self.assertEqual(fx.count_type("invalidate"), 1)
        with self.assertRaises(BridgeError) as cm:
            d.release("not-a-handle")
        self.assertEqual(cm.exception.code, "BadHandle")
        with self.assertRaises(BridgeError) as cm:
            d.dispatch(HANDLE, "eval")
        self.assertEqual(cm.exception.code, "BadRecipe")


class HostRelayTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="gorca-wb-host-")
        self.daemon = make_daemon(self.tmp, enabled=True, peer_allow_same_uid=False)
        self.proc = None

    def tearDown(self):
        if self.proc is not None:
            try:
                self.proc.stdin.close()
            except OSError:
                pass
            try:
                self.proc.wait(timeout=2.0)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=2.0)
            for pipe in (self.proc.stdout, self.proc.stderr):
                try:
                    pipe.close()
                except OSError:
                    pass
        self.daemon.close()
        import shutil
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_host_relays_native_and_socket_frames(self):
        env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"),
               "GORCA_WEBBRIDGE_SOCKET": self.daemon.socket_path}
        host = os.path.join(HOST_DIR, "gorca-webbridge")
        self.proc = subprocess.Popen([host, f"chrome-extension://{CHROMIUM_EXT_ID}/"],
                                     stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env)
        write_frame(self.proc.stdin, {"v": 1, "type": "hello", "proto": 1, "extension_id": CHROMIUM_EXT_ID,
                                      "browser": "chromium", "version": "0.2.0", "private": False,
                                      "origins": ["http://127.0.0.1/*"]})
        ack = read_frame(self.proc.stdout)
        self.assertTrue(ack["ok"])
        self.assertTrue(self.daemon.wait_ready(2.0))
        # daemon.release() sends a frame that the host must relay to its stdout
        result = {}

        def do_release():
            try:
                result["ok"] = self.daemon.release(HANDLE, deadline_ms=1000)["ok"]
            except Exception as exc:  # noqa: BLE001
                result["err"] = str(exc)

        t = threading.Thread(target=do_release)
        t.start()
        cmd = read_frame(self.proc.stdout)
        self.assertEqual(cmd["type"], "release")
        write_frame(self.proc.stdin, {"v": 1, "type": "released", "id": cmd["id"], "ok": True})
        t.join(2.0)
        self.assertEqual(result, {"ok": True})
        # closing stdin makes the host exit
        self.proc.stdin.close()
        self.assertEqual(self.proc.wait(timeout=3.0), 0)


class InstallerTests(unittest.TestCase):
    def test_install_status_uninstall(self):
        tmp = tempfile.mkdtemp(prefix="gorca-wb-inst-")
        home = os.path.join(tmp, "home")
        chrom = os.path.join(tmp, "chromium-profile")
        os.makedirs(home)
        host = os.path.join(HOST_DIR, "gorca-webbridge")
        cli = os.path.join(HOST_DIR, "gorca-webbridge-install")
        try:
            r = subprocess.run([sys.executable, cli, "install", "--browser", "firefox,chromium",
                                "--host", host, "--home", home, "--chromium-user-data-dir", chrom],
                               capture_output=True, text=True, check=True)
            ff = os.path.join(home, ".mozilla", "native-messaging-hosts", "com.gorca.webbridge.json")
            ch = os.path.join(chrom, "NativeMessagingHosts", "com.gorca.webbridge.json")
            self.assertTrue(os.path.isfile(ff))
            self.assertTrue(os.path.isfile(ch))
            self.assertEqual(os.stat(ff).st_mode & 0o777, 0o600)
            with open(ff) as f:
                jf = json.load(f)
            with open(ch) as f:
                jc = json.load(f)
            self.assertEqual(jf["allowed_extensions"], [FIREFOX_EXT_ID])
            self.assertEqual(jc["allowed_origins"], [f"chrome-extension://{CHROMIUM_EXT_ID}/"])
            self.assertEqual(jf["path"], host)
            r = subprocess.run([sys.executable, cli, "status", "--browser", "firefox,chromium",
                                "--home", home, "--chromium-user-data-dir", chrom],
                               capture_output=True, text=True, check=True)
            st = json.loads(r.stdout)
            self.assertEqual(len(st["manifests"]), 2)
            self.assertTrue(all(m["present"] for m in st["manifests"]))
            subprocess.run([sys.executable, cli, "uninstall", "--browser", "firefox,chromium",
                            "--home", home, "--chromium-user-data-dir", chrom],
                           capture_output=True, text=True, check=True)
            self.assertFalse(os.path.exists(ff))
            self.assertFalse(os.path.exists(ch))
        finally:
            import shutil
            shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    unittest.main(verbosity=2)
