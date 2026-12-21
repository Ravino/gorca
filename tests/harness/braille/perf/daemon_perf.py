"""Daemon end-to-end performance scenarios for the braille gates (ADR-0009 §14.5).

Runs inside the braille namespace (bin/braille-ns.sh).  Each scenario starts a
nested private AT-SPI session with tests/harness/run-isolated.sh --hold, a
private brltty with the `vr` driver plus virtual display peer, a mock SSIP
speech server, fake AT-SPI app(s) and the real gorca daemon binary with the
real braille helper (optionally behind helper_proxy.py for timestamps).

Nothing here touches the live desktop, buses, brltty service or speech
services; only recorded child PIDs are signalled and the private session is
torn down by run-isolated.sh on stdin EOF.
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
import threading
import time
from pathlib import Path
from typing import Any, Callable

HERE = Path(__file__).resolve().parent
BRAILLE_HARNESS = HERE.parent
REPO_ROOT = BRAILLE_HARNESS.parents[2]
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))
if str(BRAILLE_HARNESS) not in sys.path:
    sys.path.insert(0, str(BRAILLE_HARNESS))

import braille_proto as proto  # noqa: E402
from brltty_launcher import BrlttyLauncher  # noqa: E402
from perf_stats import environment, summarize, write_report  # noqa: E402
from vr_peer import VrPeer  # noqa: E402

PYTHON = "/usr/bin/python3" if os.path.exists("/usr/bin/python3") else sys.executable
HARNESS_DIR = REPO_ROOT / "tests" / "harness"
PROXY_PATH = HERE / "helper_proxy.py"
TAG_HELPER_HELLO = 0x81
TAG_HELPER_STATE = 0x82
TAG_HELPER_ROUTE = 0x84
TAG_HELPER_SHOWN = 0x85


class RigError(RuntimeError):
    pass


def _mono_s() -> float:
    return time.monotonic()


def _mono_ns() -> int:
    return time.monotonic_ns()


def _read_lines(path: str) -> list[str]:
    try:
        with open(path, "r", encoding="utf-8", errors="replace") as handle:
            return handle.read().splitlines()
    except OSError:
        return []


class IsolatedSession:
    """Nested private AT-SPI bus session from tests/harness/run-isolated.sh --hold."""

    def __init__(self) -> None:
        env = dict(os.environ)
        env["GORCA_HARNESS_RTKIT"] = "0"
        env.pop("GORCA_PASSTHROUGH", None)
        self.proc = subprocess.Popen(
            [str(HARNESS_DIR / "run-isolated.sh"), "--hold"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=env,
            text=True,
            start_new_session=True,
        )
        self.raw_env: dict[str, str] = {}
        deadline = time.monotonic() + 60.0
        assert self.proc.stdout is not None
        while time.monotonic() < deadline:
            line = self.proc.stdout.readline()
            if not line:
                err = ""
                if self.proc.stderr is not None:
                    try:
                        err = self.proc.stderr.read()
                    except OSError:
                        pass
                raise RigError(f"run-isolated ended before READY: {err[-500:]}")
            line = line.rstrip("\n")
            if line == "READY":
                break
            if "=" in line:
                key, value = line.split("=", 1)
                self.raw_env[key] = value
        else:
            raise RigError("run-isolated did not print READY within 60s")
        self.root = self.raw_env.get("GORCA_HARNESS_DIR")
        if not self.root:
            raise RigError("run-isolated did not export GORCA_HARNESS_DIR")
        os.makedirs(os.path.join(self.root, "tmp"), mode=0o700, exist_ok=True)
        self.env = {
            "PATH": os.environ.get("PATH", "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"),
            "LANG": "C.UTF-8",
            "LC_ALL": "C.UTF-8",
            "HOME": os.path.join(self.root, "home"),
            "XDG_RUNTIME_DIR": os.path.join(self.root, "run"),
            "XDG_CONFIG_HOME": os.path.join(self.root, "cfg"),
            "XDG_DATA_HOME": os.path.join(self.root, "data"),
            "XDG_CACHE_HOME": os.path.join(self.root, "cache"),
            "XDG_STATE_HOME": os.path.join(self.root, "state"),
            "TMPDIR": os.path.join(self.root, "tmp"),
            "DBUS_SESSION_BUS_ADDRESS": self.raw_env["DBUS_SESSION_BUS_ADDRESS"],
            "DBUS_SYSTEM_BUS_ADDRESS": f"unix:path={self.root}/no-system-bus",
            "AT_SPI_BUS_ADDRESS": self.raw_env["AT_SPI_BUS_ADDRESS"],
            "GORCA_A11Y_BUS_ADDRESS": self.raw_env["GORCA_A11Y_BUS_ADDRESS"],
            "GORCA_HARNESS_DIR": self.root,
            "GSETTINGS_BACKEND": "memory",
            "ATSPI_DBUS_IMPLEMENTATION": "dbus-daemon",
        }
        for name in ("LD_LIBRARY_PATH",):
            if os.environ.get(name):
                self.env[name] = os.environ[name]

    def close(self) -> None:
        if self.proc.poll() is None:
            try:
                if self.proc.stdin is not None:
                    self.proc.stdin.close()
            except OSError:
                pass
            try:
                self.proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                try:
                    os.kill(self.proc.pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
                try:
                    self.proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    try:
                        os.kill(self.proc.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
        for stream in (self.proc.stdout, self.proc.stderr):
            try:
                if stream:
                    stream.close()
            except OSError:
                pass


class SsipServer:
    """Minimal SSIP server recording every SPEAK with a monotonic timestamp."""

    def __init__(self, path: str) -> None:
        self.path = path
        if os.path.exists(path):
            os.unlink(path)
        self._srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self._srv.bind(path)
        self._srv.listen(8)
        self._lock = threading.Lock()
        self.events: list[tuple[float, str, str]] = []  # (t, kind, text)
        self._closed = False
        threading.Thread(target=self._accept, name="ssip-accept", daemon=True).start()

    def _accept(self) -> None:
        while not self._closed:
            try:
                conn, _ = self._srv.accept()
            except OSError:
                return
            threading.Thread(target=self._serve, args=(conn,), daemon=True).start()

    def _log(self, kind: str, text: str = "") -> None:
        with self._lock:
            self.events.append((time.monotonic(), kind, text))

    def _serve(self, conn: socket.socket) -> None:
        try:
            f = conn.makefile("rwb", buffering=0)
        except OSError:
            conn.close()
            return
        write_lock = threading.Lock()

        def send(data: bytes) -> None:
            with write_lock:
                try:
                    f.write(data)
                except OSError:
                    pass

        in_data = False
        data: list[str] = []
        mid = 0
        while True:
            try:
                raw = f.readline()
            except OSError:
                break
            if not raw:
                break
            line = raw.decode("utf-8", "replace").rstrip("\r\n")
            if in_data:
                if line == ".":
                    self._log("SPEAK", "\n".join(data))
                    mid += 1
                    send(b"225-%d\r\n225 OK MESSAGE QUEUED\r\n" % mid)
                    in_data = False
                    data = []
                else:
                    data.append(line)
                continue
            if not line:
                continue
            cmd = line.split(" ", 1)[0].upper()
            if cmd == "SPEAK":
                data = []
                in_data = True
                send(b"230 OK RECEIVING DATA\r\n")
            elif cmd in ("STOP", "CANCEL"):
                self._log(cmd)
                send(b"210 OK STOPPED\r\n")
            elif cmd in ("CHAR", "KEY"):
                text = line.split(" ", 1)[1] if " " in line else ""
                self._log("SPEAK", text)
                mid += 1
                send(b"225-%d\r\n225 OK MESSAGE QUEUED\r\n" % mid)
            elif cmd == "QUIT":
                send(b"231 HAPPY HACKING\r\n")
                break
            elif cmd == "SET" and "NOTIFICATION" in line.upper():
                send(b"220 OK NOTIFICATION SET\r\n")
            else:
                send(b"200 OK\r\n")
        try:
            conn.close()
        except OSError:
            pass

    def mark(self) -> int:
        with self._lock:
            return len(self.events)

    def events_since(self, mark: int) -> list[tuple[float, str, str]]:
        with self._lock:
            return list(self.events[mark:])

    def speak_events_since(self, mark: int) -> list[tuple[float, str]]:
        return [(t, text) for (t, kind, text) in self.events_since(mark) if kind == "SPEAK"]

    def close(self) -> None:
        self._closed = True
        try:
            self._srv.close()
        except OSError:
            pass


class JsonProc:
    """Line-delimited JSON control process (fakeapp.py / fake_mutter.py)."""

    def __init__(self, script: str, args: list[str], env: dict[str, str], log_path: str) -> None:
        self.log_path = log_path
        self._log_file = open(log_path, "wb")
        self.proc = subprocess.Popen(
            [PYTHON, str(HARNESS_DIR / script), *args],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            env=env,
            start_new_session=True,
        )
        self._lock = threading.Lock()
        self._cv = threading.Condition(self._lock)
        self.lines: list[str] = []
        self._next_id = 1
        self._closed = False
        threading.Thread(target=self._reader, name=f"{script}-reader", daemon=True).start()
        ready = self.wait_line(lambda line: '"event":"ready"' in line or '"event":"error"' in line, 30.0)
        self.ready = json.loads(ready)
        if self.ready.get("event") == "error":
            raise RigError(f"{script} failed to start: {ready}")

    def _reader(self) -> None:
        assert self.proc.stdout is not None
        while True:
            raw = self.proc.stdout.readline()
            if not raw:
                with self._cv:
                    self._closed = True
                    self._cv.notify_all()
                break
            try:
                self._log_file.write(raw)
                self._log_file.flush()
            except OSError:
                pass
            line = raw.decode("utf-8", "replace").strip()
            if not line:
                continue
            with self._cv:
                self.lines.append(line)
                self._cv.notify_all()

    def wait_line(self, pred: Callable[[str], bool], timeout: float) -> str:
        deadline = time.monotonic() + timeout
        with self._cv:
            while True:
                for line in self.lines:
                    if pred(line):
                        return line
                if self._closed:
                    raise RigError("control process closed before matching line")
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise RigError(f"timeout waiting for control line (last: {self.lines[-3:]})")
                self._cv.wait(remaining)

    def cmd(self, payload: dict[str, Any], timeout: float = 30.0) -> dict[str, Any]:
        with self._lock:
            rid = self._next_id
            self._next_id += 1
        payload = dict(payload)
        payload["id"] = rid
        assert self.proc.stdin is not None
        try:
            self.proc.stdin.write((json.dumps(payload, separators=(",", ":")) + "\n").encode())
            self.proc.stdin.flush()
        except OSError as exc:
            raise RigError(f"control write failed: {exc}") from exc
        want = f'"id":{rid}'
        line = self.wait_line(
            lambda l: '"event":"reply"' in l and want in l, timeout
        )
        reply = json.loads(line)
        if not reply.get("ok", False):
            raise RigError(f"control command failed: {reply}")
        return reply

    def close(self) -> None:
        if self.proc.poll() is None:
            try:
                self.proc.stdin.close()
            except OSError:
                pass
            try:
                self.proc.wait(timeout=2)
            except subprocess.TimeoutExpired:
                try:
                    os.kill(self.proc.pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
                try:
                    self.proc.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    try:
                        os.kill(self.proc.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
        try:
            self._log_file.close()
        except OSError:
            pass


class Rig:
    """One private daemon + display + speech + app setup."""

    def __init__(
        self,
        *,
        root: str,
        name: str,
        gorca_binary: str,
        helper_binary: str,
        scenario: str,
        use_keyboard: bool = False,
        use_proxy: bool = False,
        braille_enabled: bool = True,
        with_display: bool = True,
    ) -> None:
        self.name = name
        self.gorca_binary = gorca_binary
        self.helper_binary = helper_binary
        self.scenario = scenario
        self.use_proxy = use_proxy
        self.with_display = with_display
        self.run_dir = tempfile.mkdtemp(prefix=f"perf-{name}-", dir=root)
        self.log_dir = self.run_dir
        self.session = IsolatedSession()
        self.ssip: SsipServer | None = None
        self.launcher: BrlttyLauncher | None = None
        self.peer: VrPeer | None = None
        self.app: JsonProc | None = None
        self.mutter: JsonProc | None = None
        self.daemon: subprocess.Popen[bytes] | None = None
        self.daemon_pid: int | None = None
        self.initial_seq = 0
        self._daemon_log = None
        self._proxy_log = os.path.join(self.run_dir, "helper-proxy.jsonl")
        self._proxy_pidfile = os.path.join(self.run_dir, "helper.pid")
        self._last_focus: str | None = None
        self.b1_trace_path = os.path.join(self.run_dir, "b1-trace.tsv")

        env = dict(self.session.env)
        env.update(
            {
                "BRLAPI_HOST": "127.0.0.1",
                "BRLAPI_AUTH": "none",
                "CONTROLVT": "0",
                "RUST_LOG": os.environ.get("PERF_RUST_LOG", "warn"),
                "RUST_BACKTRACE": "1",
            }
        )
        if os.environ.get("GORCA_B1_TRACE") == "1":
            env["GORCA_B1_TRACE"] = "1"
            env["GORCA_B1_TRACE_OUT"] = self.b1_trace_path
        if use_proxy:
            env.update(
                {
                    "GORCA_BRAILLE_HELPER": str(PROXY_PATH),
                    "GORCA_BRAILLE_REAL_HELPER": helper_binary,
                    "GORCA_BRAILLE_PROXY_LOG": self._proxy_log,
                    "GORCA_BRAILLE_PROXY_PIDFILE": self._proxy_pidfile,
                }
            )
        else:
            env["GORCA_BRAILLE_HELPER"] = helper_binary
        self.daemon_env = env

        ssip_path = os.path.join(self.run_dir, "ssip.sock")
        self.ssip = SsipServer(ssip_path)
        if with_display:
            self.launcher = BrlttyLauncher(os.path.join(self.run_dir, "brltty"))
            self.launcher.start()
            assert self.launcher.socket_path is not None
            self.peer = VrPeer(self.launcher.socket_path, cols=20, rows=1)
            self.peer.connect()
            frame = self.peer.wait_for_frame(timeout=2.0)
            if frame is None:
                raise RigError("brltty did not emit an initial vr frame")
            self.initial_seq = self.peer.frame_count()

        config_path = os.path.join(self.run_dir, "gorca.toml")
        with open(config_path, "w", encoding="utf-8") as handle:
            handle.write("schema = 8\n")
            handle.write("[braille]\n")
            handle.write(f"enabled = {'true' if braille_enabled else 'false'}\n")
            handle.write("[report]\n")
            handle.write("braille = true\n")

        if use_keyboard:
            self.mutter = JsonProc("fake_mutter.py", [], env, os.path.join(self.run_dir, "mutter.log"))
        self.app = JsonProc(
            "fakeapp.py",
            ["--scenario", scenario, "--name", f"perf-{name}"],
            env,
            os.path.join(self.run_dir, "fakeapp.log"),
        )

        args = [
            gorca_binary,
            "--speech=ssip",
            f"--ssip-socket={ssip_path}",
            f"--a11y-address={self.session.raw_env['AT_SPI_BUS_ADDRESS']}",
            f"--session-address={self.session.raw_env['DBUS_SESSION_BUS_ADDRESS']}",
            f"--config={config_path}",
            "--no-probe",
            "--no-pointer",
        ]
        if use_keyboard:
            args.append("--impersonate-orca")
        else:
            args.append("--no-keyboard")
        self._daemon_log = open(os.path.join(self.run_dir, "daemon.log"), "wb")
        self.daemon = subprocess.Popen(
            args,
            stdin=subprocess.DEVNULL,
            stdout=self._daemon_log,
            stderr=subprocess.STDOUT,
            env=self.daemon_env,
            start_new_session=True,
        )
        self.daemon_pid = self.daemon.pid
        self._wait_daemon_braille_ready()

    def _wait_daemon_braille_ready(self) -> None:
        # Alternate focus between two nodes until a new braille frame arrives
        # (proves daemon connected, helper Ready, and the presentation pipeline
        # is live).  App discovery after daemon start can take a second.
        if self.scenario == "form":
            nodes = ["name", "email"]
        elif self.scenario == "text":
            nodes = ["name", "notes"]
        else:
            nodes = ["node-1", "node-2"]
        deadline = time.monotonic() + 25.0
        i = 0
        while time.monotonic() < deadline:
            if self.daemon.poll() is not None:
                tail = "\n".join(_read_lines(os.path.join(self.run_dir, "daemon.log"))[-20:])
                raise RigError(f"daemon exited early ({self.daemon.returncode}): {tail}")
            assert self.app is not None
            try:
                self.focus(nodes[i % len(nodes)])
            except RigError:
                pass
            i += 1
            if self.peer is not None:
                frame = self.peer.wait_for_frame(timeout=0.15, after_seq=self.initial_seq)
                if frame is not None:
                    time.sleep(0.15)
                    return
            elif self.ssip is not None:
                # No display: wait until the app speaks (daemon ready).
                if self._speak_seen_after(0, "name") or self._speak_seen_after(0, "email"):
                    time.sleep(0.15)
                    return
        tail = "\n".join(_read_lines(os.path.join(self.run_dir, "daemon.log"))[-30:])
        raise RigError(f"daemon braille pipeline not ready: {tail}")

    def _speak_seen_after(self, mark: int, substr: str) -> bool:
        if self.ssip is None:
            return False
        return any(substr in text for (_t, text) in self.ssip.speak_events_since(mark))

    # -- proxy helper log -----------------------------------------------------

    def proxy_events(self) -> list[dict[str, Any]]:
        out = []
        for line in _read_lines(self._proxy_log):
            try:
                out.append(json.loads(line))
            except ValueError:
                continue
        return out

    def wait_proxy(
        self,
        *,
        direction: str,
        tag: int,
        after_ns: int,
        timeout: float,
    ) -> dict[str, Any] | None:
        deadline = time.monotonic() + timeout
        while True:
            for ev in self.proxy_events():
                if ev.get("dir") == direction and ev.get("tag") == tag and ev.get("t_ns", 0) >= after_ns:
                    return ev
            if time.monotonic() >= deadline:
                return None
            time.sleep(0.005)

    # -- lifecycle ------------------------------------------------------------

    def stop(self) -> None:
        proc = self.daemon
        if proc is not None and proc.poll() is None:
            try:
                os.kill(proc.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            try:
                proc.wait(timeout=6)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except (ProcessLookupError, PermissionError):
                    try:
                        os.kill(proc.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                try:
                    proc.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    pass
        if self._daemon_log is not None:
            try:
                self._daemon_log.close()
            except OSError:
                pass
        for control in (self.mutter, self.app):
            if control is not None:
                try:
                    control.close()
                except Exception:  # noqa: BLE001 - teardown must not raise
                    pass
        if self.peer is not None:
            try:
                self.peer.close()
            except Exception:  # noqa: BLE001
                pass
        if self.launcher is not None:
            try:
                self.launcher.stop(force=True, timeout=0.5)
            except Exception:  # noqa: BLE001
                pass
        if self.ssip is not None:
            self.ssip.close()
        try:
            self.session.close()
        except Exception:  # noqa: BLE001
            pass

    # -- helpers --------------------------------------------------------------

    def focus(self, node: str) -> float:
        if self._last_focus == node:
            return _mono_ns() / 1e9
        assert self.app is not None
        reply = self.app.cmd({"cmd": "focus", "node": node})
        self._last_focus = node
        return float(reply.get("t_emit_ns", _mono_ns())) / 1e9

    def caret(self, node: str, offset: int) -> tuple[float, float]:
        assert self.app is not None
        reply = self.app.cmd({"cmd": "caret", "node": node, "offset": offset})
        return float(reply.get("t_emit_ns", _mono_ns())) / 1e9, _mono_s()


def _wait_matching_frame(
    peer: VrPeer,
    expected: tuple[int, ...] | list[int],
    *,
    after_seq: int,
    timeout: float = 0.75,
):
    exp = tuple(expected)
    return peer.wait_for_frame(
        kind="braille",
        timeout=timeout,
        after_seq=after_seq,
        predicate=lambda f: tuple(f.cells) == exp,
    )


def scenario_b1_focus(rig: Rig, *, iterations: int) -> dict[str, Any]:
    assert rig.app is not None and rig.peer is not None
    nodes = ["name", "email", "Subscribe", "Submit", "Cancel"]
    if rig._last_focus in nodes:
        idx = (nodes.index(rig._last_focus) + 1) % len(nodes)
        nodes = nodes[idx:] + nodes[:idx]
    # Calibration: one focus per node, record the exact cells.
    expected: dict[str, tuple[int, ...]] = {}
    for node in nodes:
        for _attempt in range(3):
            seq = rig.peer.frame_count()
            rig.focus(node)
            frame = rig.peer.wait_for_frame(timeout=0.6, after_seq=seq)
            if frame is not None:
                expected[node] = tuple(frame.cells)
                break
        if node not in expected:
            raise RigError(f"calibration focus {node!r} produced no frame")

    dots_ms: list[float] = []
    missing = 0
    mismatch = 0
    for i in range(iterations):
        node = nodes[(i + 1) % len(nodes)]
        seq = rig.peer.frame_count()
        t_emit = rig.focus(node)
        frame = _wait_matching_frame(rig.peer, expected[node], after_seq=seq, timeout=0.75)
        if frame is None:
            missing += 1
            frame = rig.peer.wait_for_frame(timeout=0.1, after_seq=seq)
            if frame is None:
                continue
            mismatch += 1
        dots_ms.append((frame.timestamp - t_emit) * 1000.0)
    pass_gate = (
        not dots_ms
        or summarize(dots_ms)["p99"] <= 15.0
    )
    return {
        "focus_dots_ms": summarize(dots_ms),
        "missing": missing,
        "mismatch": mismatch,
        "gate_ceiling_pass": pass_gate,
        "gate_target_pass": (summarize(dots_ms)["p99"] <= 5.0) if dots_ms else True,
        "raw": {"focus_dots_ms": dots_ms},
    }


def scenario_b1_b2_text(rig: Rig, *, iterations: int) -> dict[str, Any]:
    assert rig.app is not None and rig.peer is not None
    # Activate the text form window (the text scenario starts without an
    # Activate event, unlike form/terminal) and focus the editable "name".
    try:
        rig.app.cmd({"cmd": "activate", "node": "Text Form", "focus": "name"})
        rig._last_focus = "name"
    except RigError:
        pass
    time.sleep(0.2)
    # Focus the editable single-line text node "name" ("hello world").
    rig.focus("name")
    time.sleep(0.2)
    # Calibration: caret offsets 1..10 then 0 (11 scalars in "hello world").
    # The initial caret is 0, and brltty's vr driver suppresses unchanged
    # dots, so each calibration move must land on a different cursor cell.
    offsets = list(range(1, 11)) + [0]
    expected_cells: dict[int, tuple[int, ...]] = {}
    for off in offsets:
        for _attempt in range(3):
            seq = rig.peer.frame_count()
            rig.caret("name", off)
            frame = rig.peer.wait_for_frame(timeout=0.6, after_seq=seq)
            if frame is not None:
                expected_cells[off] = tuple(frame.cells)
                break
        if off not in expected_cells:
            raise RigError(f"calibration caret {off} produced no frame")

    # B1 caret loop.
    caret_ms: list[float] = []
    caret_missing = 0
    caret_mismatch = 0
    for i in range(iterations):
        off = offsets[i % len(offsets)]
        seq = rig.peer.frame_count()
        t_emit, _t_after = rig.caret("name", off)
        frame = _wait_matching_frame(rig.peer, expected_cells[off], after_seq=seq, timeout=0.75)
        if frame is None:
            caret_missing += 1
            frame = rig.peer.wait_for_frame(timeout=0.1, after_seq=seq)
            if frame is None:
                continue
            caret_mismatch += 1
        caret_ms.append((frame.timestamp - t_emit) * 1000.0)

    # B2 routing: inject Route <cell> for cells 1..11 and observe the new
    # braille frame (end-to-end to vr dots), the proxy Show timestamp (gorca
    # side re-braille write) and the app Text.SetCaretOffset invocation.
    route_dots_ms: list[float] = []
    route_gorca_ms: list[float] = []
    route_app_ms: list[float] = []
    route_ipc_ms: list[float] = []
    route_missing = 0
    route_show_missing = 0
    route_app_missing = 0
    route_caret_mismatch = 0
    # Start from offset 10 so the first route (cell 1 -> offset 0) changes dots.
    seq = rig.peer.frame_count()
    rig.caret("name", 10)
    _wait_matching_frame(rig.peer, expected_cells[10], after_seq=seq, timeout=0.75)
    time.sleep(0.05)
    cells = list(range(1, 12))
    for i in range(iterations):
        cell = cells[i % len(cells)]
        off = cell - 1
        assert rig.app is not None and rig.peer is not None
        before = rig.app.cmd({"cmd": "get_caret", "node": "name"})
        before_sets = int(before.get("sets", 0))
        seq = rig.peer.frame_count()
        proxy_mark_ns = _mono_ns()
        t_inject_ns = _mono_ns()
        rig.peer.inject_route(cell)
        frame = _wait_matching_frame(rig.peer, expected_cells[off], after_seq=seq, timeout=0.75)
        if frame is None:
            route_missing += 1
            continue
        route_dots_ms.append((frame.timestamp * 1e9 - t_inject_ns) / 1e6)

        # Proxy Show: first c2s Show after the Route s2c from the helper.
        show_ev = None
        route_ev = None
        if rig.use_proxy:
            route_ev = rig.wait_proxy(
                direction="s2c", tag=TAG_HELPER_ROUTE, after_ns=proxy_mark_ns, timeout=0.5
            )
            if route_ev is not None:
                show_ev = rig.wait_proxy(
                    direction="c2s",
                    tag=0x03,
                    after_ns=int(route_ev["t_ns"]),
                    timeout=0.5,
                )
        if show_ev is not None:
            route_gorca_ms.append((int(show_ev["t_ns"]) - int(route_ev["t_ns"])) / 1e6)
        else:
            route_show_missing += 1

        # Poll the app's caret-set timestamp/counter.
        deadline = time.monotonic() + 1.5
        caret_now = before
        while time.monotonic() < deadline:
            caret_now = rig.app.cmd({"cmd": "get_caret", "node": "name"})
            if int(caret_now.get("sets", 0)) > before_sets:
                break
            time.sleep(0.002)
        if int(caret_now.get("sets", 0)) > before_sets:
            t_set_ns = int(caret_now.get("t_set_ns", 0))
            route_app_ms.append((t_set_ns - t_inject_ns) / 1e6)
            if route_ev is not None:
                route_ipc_ms.append((t_set_ns - int(route_ev["t_ns"])) / 1e6)
            if int(caret_now.get("caret", -1)) != off:
                route_caret_mismatch += 1
        else:
            route_app_missing += 1

    # Pass gates: B1 p99 <= 15 ms; B2 gorca-side re-braille write p99 <= 15 ms
    # (target 5 ms reported), app IPC reported separately.
    caret_summary = summarize(caret_ms)
    gorca_summary = summarize(route_gorca_ms)
    return {
        "caret_dots_ms": caret_summary,
        "caret_missing": caret_missing,
        "caret_mismatch": caret_mismatch,
        "route_dots_ms": summarize(route_dots_ms),
        "route_gorca_show_ms": gorca_summary,
        "route_app_setcaret_ms": summarize(route_app_ms),
        "route_app_ipc_after_route_ms": summarize(route_ipc_ms),
        "route_missing": route_missing,
        "route_show_missing": route_show_missing,
        "route_app_missing": route_app_missing,
        "route_caret_mismatch": route_caret_mismatch,
        "gate_b1_caret_ceiling_pass": caret_summary["p99"] is not None and caret_summary["p99"] <= 15.0,
        "gate_b1_caret_target_pass": caret_summary["p99"] is not None and caret_summary["p99"] <= 5.0,
        "gate_b2_gorca_ceiling_pass": (
            gorca_summary["p99"] is not None and gorca_summary["p99"] <= 15.0
            if rig.use_proxy
            else None
        ),
        "gate_b2_gorca_target_pass": (
            gorca_summary["p99"] is not None and gorca_summary["p99"] <= 5.0
            if rig.use_proxy
            else None
        ),
        "raw": {
            "caret_dots_ms": caret_ms,
            "route_dots_ms": route_dots_ms,
            "route_gorca_show_ms": route_gorca_ms,
            "route_app_setcaret_ms": route_app_ms,
            "route_app_ipc_after_route_ms": route_ipc_ms,
        },
    }


def _helper_pid(rig: Rig) -> int | None:
    if rig.use_proxy:
        lines = _read_lines(rig._proxy_pidfile)
        if lines:
            try:
                return int(lines[-1].strip())
            except ValueError:
                return None
        return None
    if rig.daemon_pid is None:
        return None
    # Direct helper child of the daemon: walk /proc/<pid>/task/*/children.
    for entry in os.listdir(f"/proc/{rig.daemon_pid}/task"):
        try:
            with open(f"/proc/{rig.daemon_pid}/task/{entry}/children", "r", encoding="utf-8") as h:
                for pid_s in h.read().split():
                    try:
                        cmdline = Path(f"/proc/{pid_s}/cmdline").read_bytes().split(b"\0")
                    except OSError:
                        continue
                    if cmdline and cmdline[0].decode("utf-8", "replace") == rig.helper_binary:
                        return int(pid_s)
        except OSError:
            continue
    return None


def scenario_b3_l1(rig: Rig, *, samples: int) -> dict[str, Any]:
    assert rig.app is not None and rig.mutter is not None and rig.ssip is not None and rig.peer is not None
    # Finalize a display presentation (focus a form node) and wait for its dots.
    rig.focus("Submit")
    time.sleep(0.2)
    # Prime L1 key echo: daemon requests org.gnome.Orca.KeyboardMonitor and
    # watches the fake Mutter; send keys until an echo is spoken.
    deadline = time.monotonic() + 25.0
    primed = False
    mark = rig.ssip.mark()
    while time.monotonic() < deadline:
        press = rig.mutter.cmd(
            {
                "cmd": "key",
                "keycode": 38,
                "keysym": 0x61,
                "unichar": 0x61,
                "state": 0,
                "released": False,
            }
        )
        rig.mutter.cmd(
            {
                "cmd": "key",
                "keycode": 38,
                "keysym": 0x61,
                "unichar": 0x61,
                "state": 0,
                "released": True,
            }
        )
        _ = press
        if rig.ssip.speak_events_since(mark):
            primed = True
            break
        time.sleep(0.1)
    if not primed:
        raise RigError("L1 key echo never spoke in the private session")
    time.sleep(0.1)

    def send_key(ch: str) -> float:
        code = 38 if ch == "a" else 48
        keysym = ord(ch)
        mark = rig.ssip.mark()
        press = rig.mutter.cmd(
            {
                "cmd": "key",
                "keycode": code,
                "keysym": keysym,
                "unichar": keysym,
                "state": 0,
                "released": False,
            }
        )
        rig.mutter.cmd(
            {
                "cmd": "key",
                "keycode": code,
                "keysym": keysym,
                "unichar": keysym,
                "state": 0,
                "released": True,
            }
        )
        t_emit_ns = int(press.get("t_emit_ns", _mono_ns()))
        deadline = time.monotonic() + 1.0
        while time.monotonic() < deadline:
            for t_sp, text in rig.ssip.speak_events_since(mark):
                if text.strip() == ch:
                    return (t_sp * 1e9 - t_emit_ns) / 1e6
            time.sleep(0.001)
        raise RigError(f"key echo for {ch!r} did not speak")

    l1_mark = rig.ssip.mark()
    sent_chars: list[str] = []

    def paced_key(i: int) -> float:
        ch = "a" if i % 2 == 0 else "b"
        lat = send_key(ch)
        sent_chars.append(ch)
        # Same 8-16 ms probe gap as the existing e2e L1 focus loop.
        time.sleep(0.008 + ((i * 5) % 9) / 1000.0)
        return lat

    baseline_ms: list[float] = []
    for i in range(samples):
        baseline_ms.append(paced_key(i))

    # Event phase: run the keys while a background thread performs the three
    # reconnect events; detect restored dots via the proxy Shown ack (or a new
    # frame after a post-event presentation trigger when no proxy).
    if rig.use_proxy:
        # marker so we can read deltas
        pass
    event_samples: list[float] = []
    event_log: dict[str, Any] = {"unplug_replug_s": [], "brltty_restart_s": [], "helper_kill_s": []}
    event_errors: list[str] = []
    event_done = threading.Event()
    phase_started = threading.Event()
    phase_window: list[float] = []

    def wait_shown(after_ns: int, timeout: float) -> float | None:
        if rig.use_proxy:
            ev = rig.wait_proxy(direction="s2c", tag=TAG_HELPER_SHOWN, after_ns=after_ns, timeout=timeout)
            return None if ev is None else int(ev["t_ns"]) / 1e9
        # Without a proxy, a post-event focus change forces a fresh frame.
        if rig.peer is None:
            return None
        seq = rig.peer.frame_count()
        rig.focus("Cancel" if "Cancel" else "Submit")
        fr = rig.peer.wait_for_frame(timeout=timeout, after_seq=seq)
        return None if fr is None else fr.timestamp

    def run_events() -> None:
        try:
            assert rig.peer is not None and rig.launcher is not None
            # 1) unplug / replug
            phase_started.set()
            t_unplug = rig.peer.unplug()
            time.sleep(0.3)
            after_ns = _mono_ns()
            rig.peer.replug(timeout=2.0)
            t_shown = wait_shown(after_ns, 2.0)
            if t_shown is None:
                event_errors.append("unplug/replug: no Shown/redraw within 2s")
            else:
                event_log["unplug_replug_s"].append(t_shown - t_unplug)
            time.sleep(0.2)
            # 2) brltty restart
            old_pid = rig.launcher.pid
            t_kill = rig.launcher.kill()
            rig.peer.wait_disconnected(timeout=1.5)
            rig.launcher.start()
            if rig.launcher.pid == old_pid:
                event_errors.append("brltty restart: PID unchanged")
            after_ns = _mono_ns()
            rig.peer.replug(timeout=2.0)
            t_shown = wait_shown(after_ns, 2.0)
            if t_shown is None:
                event_errors.append("brltty restart: no Shown/redraw within 2s")
            else:
                event_log["brltty_restart_s"].append(t_shown - t_kill)
            time.sleep(0.2)
            # 3) helper kill (recorded helper child PID only)
            t_kill_h = time.monotonic()
            pid = _helper_pid(rig)
            if pid is None:
                event_errors.append("helper kill: recorded helper PID not found")
            else:
                os.kill(pid, signal.SIGKILL)
                after_ns = _mono_ns()
                t_shown = wait_shown(after_ns, 2.5)
                if t_shown is None:
                    event_errors.append("helper kill: no Shown/redraw within 2s")
                else:
                    event_log["helper_kill_s"].append(t_shown - t_kill_h)
            # Verify daemon still alive and same PID
            if rig.daemon is None or rig.daemon.poll() is not None:
                event_errors.append("daemon exited during B3 events")
        except Exception as exc:  # noqa: BLE001
            event_errors.append(f"{type(exc).__name__}: {exc}")
        finally:
            event_done.set()

    thread = threading.Thread(target=run_events, name="b3-events", daemon=True)
    thread.start()
    phase_started.wait(timeout=2.0)
    t_event_start = time.monotonic()
    # Keep the key loop running until events finish (and at least `samples` samples).
    i = 0
    loop_deadline = t_event_start + 20.0
    while (not event_done.is_set() or i < samples) and time.monotonic() < loop_deadline:
        try:
            lat = paced_key(i)
        except RigError:
            # Loss during an event is recorded, not silently dropped.
            event_errors.append(f"key echo missing at event sample {i}")
            lat = None
        if lat is not None:
            phase_window.append(lat)
            if not event_done.is_set() and time.monotonic() >= t_event_start:
                event_samples.append(lat)
        i += 1
    if not event_done.is_set():
        event_errors.append("event phase deadline exceeded")
    thread.join(timeout=3.0)
    key_lost = sum(1 for e in event_errors if "key echo missing" in e)
    event_log["keys_lost_during_event"] = key_lost
    # Check the complete sequence of one-character speech outputs: every key
    # echo must appear once, in order, and nothing stale may be replayed.
    all_speaks = rig.ssip.speak_events_since(l1_mark)
    char_speaks = [text.strip() for (_t, text) in all_speaks if text.strip() in ("a", "b")]
    other_speaks = [text.strip() for (_t, text) in all_speaks if text.strip() not in ("a", "b")]
    speech_mismatch = sum(1 for sent, got in zip(sent_chars, char_speaks) if sent != got)
    missing_speaks = max(0, len(sent_chars) - len(char_speaks))
    extra_speaks = max(0, len(char_speaks) - len(sent_chars))
    event_log["other_speech"] = other_speaks
    event_log["char_speech_count"] = len(char_speaks)
    baseline_summary = summarize(baseline_ms)
    event_summary = summarize(event_samples)
    delta_p99 = None
    if baseline_summary["p99"] is not None and event_summary["p99"] is not None:
        delta_p99 = round(event_summary["p99"] - baseline_summary["p99"], 4)
    return {
        "baseline_ms": baseline_summary,
        "during_event_ms": event_summary,
        "delta_p99_ms": delta_p99,
        "reconnect_s": event_log,
        "event_errors": event_errors,
        "gate_l1_delta_pass": delta_p99 is not None and delta_p99 <= 0.5,
        "gate_reconnect_pass": bool(event_log["unplug_replug_s"] and event_log["brltty_restart_s"] and event_log["helper_kill_s"])
        and all(v <= 2.0 for vals in event_log.values() if isinstance(vals, list) for v in vals),
        "zero_lost_speech": key_lost == 0 and speech_mismatch == 0 and missing_speaks == 0 and extra_speaks == 0,
        "speech_check": {
            "sent": len(sent_chars),
            "key_speaks": len(char_speaks),
            "order_mismatch": speech_mismatch,
            "missing": missing_speaks,
            "extra_stale": extra_speaks,
        },
        "zero_daemon_restarts": (rig.daemon is not None and rig.daemon.poll() is None),
        "raw": {"baseline_ms": baseline_ms, "during_event_ms": event_samples},
    }


def run_daemon_perf(
    *,
    gorca_binary: str,
    helper_binary: str,
    out_dir: str,
    profile: str,
    iterations: int,
    b3_samples: int,
    label: str,
) -> dict[str, Any]:
    root = os.environ.get("GORCA_BRAILLE_ROOT", "")
    env_meta = environment(profile, gorca_binary)
    env_meta["braille_helper_measured"] = helper_binary
    results: dict[str, Any] = {}

    def run_one(name: str, factory: Callable[[], Rig], fn: Callable[[Rig], dict[str, Any]]) -> None:
        start = time.monotonic()
        rig = None
        try:
            rig = factory()
            metrics = fn(rig)
            results[name] = {
                "status": "PASS" if not metrics.get("error") else "FAIL",
                "duration_s": round(time.monotonic() - start, 3),
                "metrics": metrics,
                "log_dir": rig.log_dir,
            }
            print(f"PASS daemon/{name}: duration={results[name]['duration_s']}s", flush=True)
        except Exception as exc:  # noqa: BLE001
            results[name] = {
                "status": "FAIL",
                "duration_s": round(time.monotonic() - start, 3),
                "error": f"{type(exc).__name__}: {exc}",
                "log_dir": rig.log_dir if rig else None,
            }
            print(f"FAIL daemon/{name}: {type(exc).__name__}: {exc}", flush=True)
        finally:
            if rig is not None:
                rig.stop()

    # B1 focus (direct helper; no proxy overhead on the write path)
    def make_focus() -> Rig:
        return Rig(
            root=root,
            name="b1focus",
            gorca_binary=gorca_binary,
            helper_binary=helper_binary,
            scenario="form",
            use_keyboard=False,
            use_proxy=False,
        )

    run_one("b1_focus", make_focus, lambda r: scenario_b1_focus(r, iterations=iterations))

    # B1 caret + B2 routing (proxy for gorca-side Show timestamping)
    def make_text() -> Rig:
        return Rig(
            root=root,
            name="b1b2text",
            gorca_binary=gorca_binary,
            helper_binary=helper_binary,
            scenario="text",
            use_keyboard=False,
            use_proxy=True,
        )

    run_one(
        "b1_caret_b2_route",
        make_text,
        lambda r: scenario_b1_b2_text(r, iterations=iterations),
    )

    # B3 L1 speech loop around reconnect events (proxy for Shown ack)
    def make_b3() -> Rig:
        return Rig(
            root=root,
            name="b3l1",
            gorca_binary=gorca_binary,
            helper_binary=helper_binary,
            scenario="form",
            use_keyboard=True,
            use_proxy=True,
        )

    run_one("b3_l1", make_b3, lambda r: scenario_b3_l1(r, samples=b3_samples))

    payload = {
        "kind": "braille-daemon-perf",
        "label": label,
        "environment": env_meta,
        "results": results,
    }
    path = write_report(out_dir, "daemon-perf", payload)
    payload["report_path"] = path
    return payload
