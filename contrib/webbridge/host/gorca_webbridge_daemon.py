"""gorca Web Bridge daemon prototype (ADR-0040 W-2a/b).

Owns the private Unix socket, one browser-side connection state machine,
protocol handshake, origin consent checks, deadlines, bounded pending queue,
single in-flight dispatch, token bucket and content-free counters.  It is a
small synchronous library + CLI used by the tests and by gorca until the Rust
actor replaces it; the public methods (``resolve``, ``dispatch``, ``activate``,
``release``, ``invalidate``, ``ping``, ``status``) are the interface the Rust
implementation must expose to the doc source.
"""

from __future__ import annotations

import argparse
import concurrent.futures
import json
import os
import secrets
import socket
import struct
import threading
import time
from dataclasses import dataclass, field
from typing import Any, Callable, Optional

from gorca_webbridge_protocol import (  # noqa: E402 - sibling module
    CHROMIUM_EXT_ID,
    ERRORS,
    FIREFOX_EXT_ID,
    HANDLE_RE,
    INTENT_TO_RECIPE,
    INTENTS,
    MAX_FRAME,
    PROTO,
    RECIPES,
    V,
    BridgeError,
    ProtocolError,
    TokenBucket,
    origin_matches_origin,
    origin_pattern,
    read_frame,
    validate_descriptor,
    validate_dispatch_reply,
    validate_generic_reply,
    validate_hello,
    validate_origin,
    validate_resolve_reply,
    write_frame,
)

SO_PEERCRED = 17  # Linux x86_64/arm64


@dataclass
class BridgeConfig:
    enabled: bool = False
    socket_path: Optional[str] = None
    allowed_extensions: tuple[str, ...] = (FIREFOX_EXT_ID, CHROMIUM_EXT_ID)
    allowed_browsers: tuple[str, ...] = ("firefox", "chromium")
    name_salt: Optional[str] = None
    request_timeout: float = 0.150
    max_pending: int = 8
    rate: float = 20.0
    burst: int = 40
    allow_private: bool = False
    allow_host_script: bool = True  # Python prototype host; Rust host matches exe name
    capture_frames: bool = False  # test-only tap; never enabled in production
    peer_allow_same_uid: bool = False  # test-only: allow in-process fake extension clients
    host_exec_allowlist: tuple[str, ...] = ("gorca-webbridge",)


class _Connection:
    def __init__(self, daemon: "BridgeDaemon", sock: socket.socket):
        self.daemon = daemon
        self.sock = sock
        self.rfile = sock.makefile("rb")
        self.wfile = sock.makefile("wb")
        self.write_lock = threading.Lock()
        self.pending: dict[int, concurrent.futures.Future] = {}
        self.alive = True
        self.hello_done = threading.Event()
        self.extension_id: Optional[str] = None
        self.browser: Optional[str] = None
        self.version: Optional[str] = None
        self.private = False
        self.origins: list[str] = []
        self.thread = threading.Thread(target=self._reader, name="webbridge-conn", daemon=True)
        self.peer_pid: Optional[int] = None

    def send(self, msg: dict[str, Any]) -> None:
        with self.write_lock:
            self.daemon._capture("out", msg)
            write_frame(self.wfile, msg)

    def close(self) -> None:
        self.alive = False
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

    def _fail_pending(self, code: str) -> None:
        for fut in list(self.pending.values()):
            if not fut.done():
                fut.set_exception(BridgeError(code))
        self.pending.clear()

    def _reader(self) -> None:
        d = self.daemon
        try:
            while self.alive:
                try:
                    msg = read_frame(self.rfile, MAX_FRAME)
                except ProtocolError as exc:
                    d._inc("malformed")
                    try:
                        if exc.code == "FrameTooLarge":
                            self.send({"v": V, "type": "error", "id": 0, "error": "FrameTooLarge"})
                        else:
                            self.send({"v": V, "type": "error", "id": 0, "error": "Malformed"})
                    except Exception:  # noqa: BLE001
                        pass
                    break
                if msg is None:
                    break
                d._inc("frames_in")
                d._capture("in", msg)
                self._on_message(msg)
        except OSError:
            pass
        finally:
            self.alive = False
            self.hello_done.set()
            d._on_disconnect(self)
            self.close()

    def _on_message(self, msg: dict[str, Any]) -> None:
        d = self.daemon
        mtype = msg.get("type")
        if mtype == "hello":
            try:
                hello = validate_hello(msg)
            except ProtocolError as exc:
                d._inc("malformed")
                self._send_safe({"v": V, "type": "hello_ack", "proto": PROTO, "ok": False, "error": exc.code})
                self.alive = False
                return
            if hello["proto"] != PROTO:
                d._inc("refused", "VersionMismatch")
                self._send_safe({"v": V, "type": "hello_ack", "proto": PROTO, "ok": False, "error": "VersionMismatch"})
                self.alive = False
                return
            if hello["extension_id"] not in d.config.allowed_extensions:
                d._inc("refused", "Forbidden")
                self._send_safe({"v": V, "type": "hello_ack", "proto": PROTO, "ok": False, "error": "Forbidden"})
                self.alive = False
                return
            if hello["browser"] not in d.config.allowed_browsers:
                d._inc("refused", "Forbidden")
                self._send_safe({"v": V, "type": "hello_ack", "proto": PROTO, "ok": False, "error": "Forbidden"})
                self.alive = False
                return
            if hello["private"] and not d.config.allow_private:
                d._inc("refused", "Private")
                self._send_safe({"v": V, "type": "hello_ack", "proto": PROTO, "ok": False, "error": "Private"})
                self.alive = False
                return
            with d._lock:
                if self.extension_id is not None:
                    return  # duplicate hello: ignore
                self.extension_id = hello["extension_id"]
                self.browser = hello["browser"]
                self.version = hello["version"]
                self.private = hello["private"]
                self.origins = list(hello["origins"])
                old = d._conn
                d._conn = self
            if old is not None and old is not self:
                old.alive = False
                old._fail_pending("Disconnected")
                old.close()
            d._inc("hello_ok")
            self._send_safe(
                {
                    "v": V,
                    "type": "hello_ack",
                    "proto": PROTO,
                    "ok": True,
                    "name_salt": d.name_salt,
                    "enabled": bool(d.config.enabled),
                }
            )
            d._set_state("READY")
            self.hello_done.set()
            return
        if self.extension_id is None:
            d._inc("malformed")
            self._send_safe({"v": V, "type": "error", "id": 0, "error": "Malformed"})
            return
        if mtype == "permissions":
            origins = msg.get("origins", [])
            if isinstance(origins, list) and len(origins) <= 64 and all(isinstance(o, str) and len(o) <= 256 for o in origins):
                with d._lock:
                    self.origins = list(origins)
            else:
                d._inc("malformed")
            return
        if mtype in ("resolved", "dispatched", "released", "invalidated", "pong", "status_reply"):
            rid = msg.get("id")
            if not isinstance(rid, int) or isinstance(rid, bool):
                d._inc("malformed")
                return
            with d._lock:
                fut = self.pending.pop(rid, None)
            if fut is None:
                d._inc("late_replies")
                return
            try:
                if mtype == "resolved":
                    validate_resolve_reply(msg)
                elif mtype == "dispatched":
                    validate_dispatch_reply(msg)
                elif mtype == "released":
                    validate_generic_reply(msg, "released")
                elif mtype == "invalidated":
                    validate_generic_reply(msg, "invalidated")
                elif mtype == "pong":
                    validate_generic_reply(msg, "pong")
                elif mtype == "status_reply":
                    validate_generic_reply(msg, "status_reply")
            except ProtocolError as exc:
                d._inc("malformed")
                if not fut.done():
                    fut.set_exception(BridgeError(exc.code, exc.detail))
                return
            if not fut.done():
                fut.set_result(msg)
            return
        if mtype == "error":
            rid = msg.get("id")
            with d._lock:
                fut = self.pending.pop(rid, None) if isinstance(rid, int) else None
            code = msg.get("error")
            if fut is not None and code in ERRORS and not fut.done():
                fut.set_exception(BridgeError(code))
            else:
                d._inc("malformed")
            return
        d._inc("malformed")

    def _send_safe(self, msg: dict[str, Any]) -> None:
        try:
            self.send(msg)
            self.daemon._inc("frames_out")
        except Exception:  # noqa: BLE001
            self.alive = False


class BridgeDaemon:
    """Private-socket bridge actor (prototype implementation; non-blocking callers)."""

    def __init__(self, config: Optional[BridgeConfig] = None):
        self.config = config or BridgeConfig()
        self.name_salt = self.config.name_salt or secrets.token_hex(16)
        self._lock = threading.RLock()
        self._pending_lock = threading.Lock()
        self._dispatch_lock = threading.Lock()
        self._dispatch_inflight = False
        self._next_id = 1
        self._conn: Optional[_Connection] = None
        self._state = "ABSENT"
        self._state_cond = threading.Condition(self._lock)
        self._server: Optional[socket.socket] = None
        self._accept_thread: Optional[threading.Thread] = None
        self._stop = threading.Event()
        self._bucket = TokenBucket(self.config.rate, self.config.burst)
        self._captured: list[dict[str, Any]] = []
        self._capture_lock = threading.Lock()
        self._counters: dict[str, Any] = {
            "frames_in": 0,
            "frames_out": 0,
            "malformed": 0,
            "late_replies": 0,
            "timeouts": 0,
            "rate_limited": 0,
            "refused": {},
            "requests": 0,
            "hello_ok": 0,
            "disconnects": 0,
            "connections": 0,
        }
        self._counters_lock = threading.Lock()
        self.socket_path: Optional[str] = None

    # ------------------------------------------------------------------ counters

    def _inc(self, key: str, sub: Optional[str] = None) -> None:
        with self._counters_lock:
            if sub is None:
                self._counters[key] = self._counters.get(key, 0) + 1
            else:
                d = self._counters.setdefault(key, {})
                d[sub] = d.get(sub, 0) + 1

    def _capture(self, direction: str, msg: dict[str, Any]) -> None:
        if not self.config.capture_frames:
            return
        try:
            copy = json.loads(json.dumps(msg))
        except Exception:  # noqa: BLE001
            return
        with self._capture_lock:
            if len(self._captured) < 4096:
                self._captured.append({"dir": direction, "msg": copy})

    def captured_frames(self) -> list[dict[str, Any]]:
        with self._capture_lock:
            return json.loads(json.dumps(self._captured))

    def counters(self) -> dict[str, Any]:
        with self._counters_lock:
            out = json.loads(json.dumps(self._counters))
        return out

    # ------------------------------------------------------------------ lifecycle

    def start(self) -> str:
        path = self.config.socket_path
        if not path:
            xdg = os.environ.get("XDG_RUNTIME_DIR")
            if not xdg:
                raise BridgeError("Internal", "no socket path and no XDG_RUNTIME_DIR")
            path = os.path.join(xdg, "gorca", "webbridge.sock")
        os.makedirs(os.path.dirname(path), mode=0o700, exist_ok=True)
        try:
            os.chmod(os.path.dirname(path), 0o700)
        except OSError:
            pass
        if os.path.exists(path):
            try:
                os.unlink(path)
            except OSError as exc:
                raise BridgeError("Internal", f"cannot remove stale socket: {exc}") from None
        srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        old_umask = os.umask(0o077)
        try:
            srv.bind(path)
        finally:
            os.umask(old_umask)
        os.chmod(path, 0o600)
        srv.listen(8)
        srv.settimeout(0.2)
        self._server = srv
        self.socket_path = path
        self._stop.clear()
        self._set_state("CONNECTING")
        self._accept_thread = threading.Thread(target=self._accept_loop, name="webbridge-accept", daemon=True)
        self._accept_thread.start()
        return path

    def _set_state(self, state: str) -> None:
        with self._state_cond:
            self._state = state
            self._state_cond.notify_all()

    def state(self) -> str:
        with self._lock:
            return self._state

    def wait_ready(self, timeout: float = 5.0) -> bool:
        deadline = time.monotonic() + timeout
        with self._state_cond:
            while self._state != "READY":
                rem = deadline - time.monotonic()
                if rem <= 0:
                    return False
                self._state_cond.wait(rem)
            return True

    def wait_state(self, state: str, timeout: float = 5.0) -> bool:
        deadline = time.monotonic() + timeout
        with self._state_cond:
            while self._state != state:
                rem = deadline - time.monotonic()
                if rem <= 0:
                    return False
                self._state_cond.wait(rem)
            return True

    def _peer_allowed(self, sock: socket.socket) -> tuple[bool, Optional[int]]:
        try:
            creds = sock.getsockopt(socket.SOL_SOCKET, SO_PEERCRED, struct.calcsize("3i"))
            pid, uid, _gid = struct.unpack("3i", creds)
        except OSError:
            return False, None
        if uid != os.getuid():
            return False, pid
        if self.config.peer_allow_same_uid:
            return True, pid
        try:
            exe = os.readlink(f"/proc/{pid}/exe")
        except OSError:
            exe = ""
        base = os.path.basename(exe)
        if base in self.config.host_exec_allowlist:
            return True, pid
        if self.config.allow_host_script:
            try:
                with open(f"/proc/{pid}/cmdline", "rb") as f:
                    cmd = [c.decode("utf-8", "replace") for c in f.read().split(b"\x00") if c]
            except OSError:
                cmd = []
            if any(os.path.basename(c) == "gorca-webbridge" for c in cmd):
                return True, pid
            if exe and "python" in base and any("gorca-webbridge" in c for c in cmd):
                return True, pid
        return False, pid

    def _accept_loop(self) -> None:
        srv = self._server
        assert srv is not None
        while not self._stop.is_set():
            try:
                conn_sock, _ = srv.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            ok, pid = self._peer_allowed(conn_sock)
            if not ok:
                self._inc("refused", "Forbidden")
                try:
                    conn_sock.close()
                except OSError:
                    pass
                continue
            self._inc("connections")
            # Bound socket reads/writes so a stuck client cannot wedge teardown.
            conn_sock.settimeout(10.0)
            conn = _Connection(self, conn_sock)
            conn.peer_pid = pid
            conn.thread.start()

    def _on_disconnect(self, conn: _Connection) -> None:
        with self._lock:
            if self._conn is conn:
                self._conn = None
                self._inc("disconnects")
                self._set_state("STALE")
        conn._fail_pending("Disconnected")

    def close(self) -> None:
        self._stop.set()
        if self._server is not None:
            try:
                self._server.close()
            except OSError:
                pass
        with self._lock:
            conn = self._conn
            self._conn = None
        if conn is not None:
            conn.alive = False
            conn._fail_pending("Disconnected")
            conn.close()
        if self._accept_thread is not None:
            self._accept_thread.join(timeout=1.0)
        if self.socket_path:
            try:
                os.unlink(self.socket_path)
            except OSError:
                pass
            self.socket_path = None

    # ------------------------------------------------------------------ request plumbing

    def _origin_allowed(self, conn: _Connection, origin: str) -> bool:
        with self._lock:
            origins = list(conn.origins)
        return any(origin_matches_origin(pat, origin) for pat in origins)

    def _request(
        self,
        msg_builder: Callable[[int], dict[str, Any]],
        *,
        deadline_ms: int,
        expect: str,
        validator: Optional[Callable[[Any], dict[str, Any]]] = None,
        precheck: Optional[Callable[[_Connection], None]] = None,
    ) -> dict[str, Any]:
        if not isinstance(deadline_ms, int) or isinstance(deadline_ms, bool) or not (1 <= deadline_ms <= 1500):
            raise BridgeError("Malformed", "deadline_ms must be 1..1500")
        timeout = min(deadline_ms / 1000.0, 1.5)
        with self._lock:
            conn = self._conn
            if conn is None or not conn.alive:
                raise BridgeError("NotReady", "no browser connection")
            if conn.private and not self.config.allow_private:
                self._inc("refused", "Private")
                raise BridgeError("Private")
            if not self.config.enabled:
                self._inc("refused", "NotEnabled")
                raise BridgeError("NotEnabled")
            if precheck is not None:
                precheck(conn)
            with self._pending_lock:
                if len(conn.pending) >= self.config.max_pending:
                    self._inc("refused", "Busy")
                    raise BridgeError("Busy", "pending queue full")
            if not self._bucket.allow():
                self._inc("rate_limited")
                self._inc("refused", "RateLimited")
                raise BridgeError("RateLimited")
            with self._pending_lock:
                rid = self._next_id
                self._next_id += 1
                fut: concurrent.futures.Future = concurrent.futures.Future()
                conn.pending[rid] = fut
        msg = msg_builder(rid)
        try:
            conn.send(msg)
            self._inc("frames_out")
            self._inc("requests")
        except Exception as exc:  # noqa: BLE001
            with self._pending_lock:
                conn.pending.pop(rid, None)
            raise BridgeError("Disconnected", f"send failed: {exc}") from None
        try:
            reply = fut.result(timeout=timeout)
        except concurrent.futures.TimeoutError:
            with self._pending_lock:
                conn.pending.pop(rid, None)
            self._inc("timeouts")
            self._inc("refused", "Timeout")
            raise BridgeError("Timeout", f"no reply within {deadline_ms} ms") from None
        except BridgeError:
            raise
        if reply.get("type") != expect:
            raise BridgeError("Malformed", f"expected {expect}, got {reply.get('type')}")
        if validator is not None:
            validator(reply)
        return reply

    # ------------------------------------------------------------------ public API

    def resolve(
        self,
        origin: str,
        descriptor: dict[str, Any],
        intent: str = "primary",
        *,
        deadline_ms: int = 150,
        secret: bool = False,
    ) -> dict[str, Any]:
        try:
            origin = validate_origin(origin)
            desc = validate_descriptor(descriptor)
            if intent not in INTENTS:
                raise ProtocolError("BadIntent", intent)
        except ProtocolError as exc:
            self._inc("refused", exc.code)
            raise BridgeError(exc.code, exc.detail) from None
        if secret:
            self._inc("refused", "Secret")
            raise BridgeError("Secret", "secret target refused before bridge")
        with self._lock:
            conn = self._conn
            if conn is not None and not self._origin_allowed(conn, origin):
                self._inc("refused", "Denied")
                raise BridgeError("Denied", "origin not granted")

        def pre(conn: _Connection) -> None:
            if not self._origin_allowed(conn, origin):
                self._inc("refused", "Denied")
                raise BridgeError("Denied", "origin not granted")

        reply = self._request(
            lambda rid: {
                "v": V,
                "type": "resolve",
                "id": rid,
                "origin": origin,
                "descriptor": desc,
                "intent": intent,
                "deadline_ms": deadline_ms,
            },
            deadline_ms=deadline_ms,
            expect="resolved",
            validator=validate_resolve_reply,
            precheck=pre,
        )
        if reply.get("ok") is not True:
            code = reply.get("error", "Internal")
            self._inc("refused", code)
            raise BridgeError(code)
        return reply

    def dispatch(self, handle: str, recipe: str, *, deadline_ms: int = 150) -> dict[str, Any]:
        if not isinstance(handle, str) or HANDLE_RE.match(handle) is None:
            self._inc("refused", "BadHandle")
            raise BridgeError("BadHandle")
        if recipe not in RECIPES:
            self._inc("refused", "BadRecipe")
            raise BridgeError("BadRecipe")

        def pre(_conn: _Connection) -> None:
            nonlocal got_slot
            with self._dispatch_lock:
                if self._dispatch_inflight:
                    self._inc("refused", "Busy")
                    raise BridgeError("Busy", "dispatch already in flight")
                self._dispatch_inflight = True
                got_slot = True

        got_slot = False
        try:
            reply = self._request(
                lambda rid: {
                    "v": V,
                    "type": "dispatch",
                    "id": rid,
                    "handle": handle,
                    "recipe": recipe,
                    "deadline_ms": deadline_ms,
                },
                deadline_ms=deadline_ms,
                expect="dispatched",
                validator=validate_dispatch_reply,
                precheck=pre,
            )
        finally:
            if got_slot:
                with self._dispatch_lock:
                    self._dispatch_inflight = False
        if reply.get("ok") is not True:
            code = reply.get("error", "Internal")
            self._inc("refused", code)
            raise BridgeError(code)
        return reply

    def release(self, handle: str, *, deadline_ms: int = 150) -> dict[str, Any]:
        if not isinstance(handle, str) or HANDLE_RE.match(handle) is None:
            raise BridgeError("BadHandle")
        reply = self._request(
            lambda rid: {"v": V, "type": "release", "id": rid, "handle": handle, "deadline_ms": deadline_ms},
            deadline_ms=deadline_ms,
            expect="released",
            validator=lambda m: validate_generic_reply(m, "released"),
        )
        return reply

    def invalidate(self, *, deadline_ms: int = 150) -> dict[str, Any]:
        reply = self._request(
            lambda rid: {"v": V, "type": "invalidate", "id": rid, "deadline_ms": deadline_ms},
            deadline_ms=deadline_ms,
            expect="invalidated",
            validator=lambda m: validate_generic_reply(m, "invalidated"),
        )
        return reply

    def ping(self, *, deadline_ms: int = 150) -> dict[str, Any]:
        return self._request(
            lambda rid: {"v": V, "type": "ping", "id": rid, "deadline_ms": deadline_ms},
            deadline_ms=deadline_ms,
            expect="pong",
            validator=lambda m: validate_generic_reply(m, "pong"),
        )

    def status(self, *, deadline_ms: int = 150) -> dict[str, Any]:
        return self._request(
            lambda rid: {"v": V, "type": "status", "id": rid, "deadline_ms": deadline_ms},
            deadline_ms=deadline_ms,
            expect="status_reply",
            validator=lambda m: validate_generic_reply(m, "status_reply"),
        )

    def activate(
        self,
        origin: str,
        descriptor: dict[str, Any],
        intent: str = "primary",
        *,
        deadline_ms: int = 150,
        secret: bool = False,
    ) -> dict[str, Any]:
        """Resolve, dispatch the intent's fixed recipe and release the handle.

        No retry: a delivered activation is never repeated.  If dispatch fails
        after resolve, the handle is released best-effort and the error is raised.
        """
        if intent not in INTENTS:
            raise BridgeError("BadIntent")
        resolved = self.resolve(origin, descriptor, intent, deadline_ms=deadline_ms, secret=secret)
        handle = resolved["handle"]
        try:
            dispatched = self.dispatch(handle, INTENT_TO_RECIPE[intent], deadline_ms=deadline_ms)
        finally:
            try:
                self.release(handle, deadline_ms=deadline_ms)
            except Exception:  # noqa: BLE001
                pass
        return {"handle": handle, "resolved": resolved, "dispatched": dispatched}

    # ------------------------------------------------------------------ diagnostics

    def snapshot(self) -> dict[str, Any]:
        with self._lock:
            conn = self._conn
            info = {
                "state": self._state,
                "enabled": bool(self.config.enabled),
                "proto": PROTO,
                "socket": self.socket_path,
                "extension_id": conn.extension_id if conn else None,
                "browser": conn.browser if conn else None,
                "version": conn.version if conn else None,
                "private": conn.private if conn else None,
                "origins": list(conn.origins) if conn else [],
                "counters": self.counters(),
            }
        return info


# --------------------------------------------------------------------------- CLI (prototype)


def _main() -> int:  # pragma: no cover - small dev entry point
    ap = argparse.ArgumentParser(description="gorca Web Bridge daemon prototype (development)")
    ap.add_argument("--socket", default=None)
    ap.add_argument("--enabled", action="store_true", help="enable dispatch (default off)")
    ap.add_argument("--print-socket", action="store_true")
    args = ap.parse_args()
    d = BridgeDaemon(BridgeConfig(enabled=args.enabled, socket_path=args.socket))
    path = d.start()
    if args.print_socket:
        print(path, flush=True)
    try:
        while True:
            time.sleep(0.5)
    except KeyboardInterrupt:
        pass
    finally:
        d.close()
    return 0


if __name__ == "__main__":  # pragma: no cover
    raise SystemExit(_main())
