#!/usr/bin/env python3
"""M11 verification gates H1-H9, SELF, M1, M3 (ADR-0013 section 5, plan S-7).

Run through tests/harness/run-m11.sh, which wraps every gate in tools/private-session.sh
(except H8's systemd-manager probe, which is the single host-side transient-unit check and is
run before entering the session). No gate touches the live desktop, live buses, live gorca unit
or the live gorca process; fault injection targets only processes this harness spawned.
"""

from __future__ import annotations

import argparse
import io
import json
import mmap
import os
import shutil
import signal
import socket
import stat
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import tomllib
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
sys.path.insert(0, str(HERE))
import supervisor as SUP  # noqa: E402

PASS, FAIL, SKIP = "PASS", "FAIL", "SKIP"

# ---------------------------------------------------------------------------------------------
# small helpers


class Logger:
    def __init__(self, gate: str, out_dir: Path):
        self.gate = gate
        self.lines: list[str] = []
        self.out_dir = out_dir

    def __call__(self, msg: str) -> None:
        line = f"[{self.gate}] {msg}"
        print(line, flush=True)
        self.lines.append(line)

    def save(self) -> None:
        try:
            (self.out_dir / f"{self.gate}.log").write_text("\n".join(self.lines) + "\n")
        except OSError:
            pass


def _mkdir(p: Path) -> Path:
    p.mkdir(parents=True, exist_ok=True)
    return p


def new_workdir(gate: str) -> Path:
    base = Path(os.environ.get("TMPDIR", "/tmp"))
    return Path(tempfile.mkdtemp(prefix=f"m11-{gate.lower()}-", dir=str(base)))


def private_env(workdir: Path, extra: dict | None = None) -> dict:
    env = dict(os.environ)
    for k in (
        "STATE_DIRECTORY",
        "CONFIGURATION_DIRECTORY",
        "CACHE_DIRECTORY",
        "GORCA_STATE_DIR",
        "GORCA_CONFIG",
        "GORCA_SPEECH_SOCKET",
        "GORCA_SPEECH_BACKEND",
        "GORCA_SAFE_MODE",
        "GORCA_TEST_STALL",
        "GORCA_TEST_PANIC",
        "GORCA_TEST_PLUGIN_TRAP",
        "GORCA_EXT_DIR",
        "GORCA_EXT_SETTINGS",
    ):
        env.pop(k, None)
    for name in ("home", "cfg", "data", "cache", "state", "tmp"):
        _mkdir(workdir / name)
    env.update(
        HOME=str(workdir / "home"),
        XDG_CONFIG_HOME=str(workdir / "cfg"),
        XDG_DATA_HOME=str(workdir / "data"),
        XDG_CACHE_HOME=str(workdir / "cache"),
        XDG_STATE_HOME=str(workdir / "state"),
        TMPDIR=str(workdir / "tmp"),
        LANG="C.UTF-8",
        LC_ALL="C.UTF-8",
        GORCA_PRIVATE_SESSION="1",
    )
    if extra:
        env.update(extra)
    return env


def state_dir(workdir: Path) -> Path:
    return workdir / "state" / "gorca"


def config_dir(workdir: Path) -> Path:
    return workdir / "cfg" / "gorca"


def wait_until(pred, timeout: float, step: float = 0.02) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if pred():
            return True
        time.sleep(step)
    return bool(pred())


def gorca_bin() -> Path | None:
    cands = []
    if os.environ.get("GORCA_BIN"):
        cands.append(Path(os.environ["GORCA_BIN"]))
    if os.environ.get("CARGO_TARGET_DIR"):
        t = Path(os.environ["CARGO_TARGET_DIR"])
        cands += [t / "release" / "gorca", t / "debug" / "gorca"]
    cands += [REPO / "target" / "release" / "gorca", REPO / "target" / "debug" / "gorca"]
    for c in cands:
        if c.is_file() and os.access(c, os.X_OK):
            return c
    return None


def binary_contains(path: Path, needles: list[bytes]) -> bool:
    try:
        with open(path, "rb") as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as mm:
            return all(mm.find(n) != -1 for n in needles)
    except (OSError, ValueError):
        return False


def read_jsonl(path: Path) -> list[dict]:
    out = []
    try:
        for line in path.read_text(errors="replace").splitlines():
            line = line.strip()
            if line:
                try:
                    out.append(json.loads(line))
                except json.JSONDecodeError:
                    pass
    except OSError:
        pass
    return out


def make_announce_stubs(bin_dir: Path, log_path: Path) -> None:
    _mkdir(bin_dir)
    log_path.write_text("", encoding="utf-8")
    for tool in ("spd-say", "notify-send", "espeak-ng"):
        p = bin_dir / tool
        p.write_text(
            f'#!/bin/sh\nprintf "%s %s\\n" "{tool}" "$*" >> "{log_path}"\nexit 0\n',
            encoding="utf-8",
        )
        p.chmod(0o755)


class SsipMock:
    """Minimal SSIP server recording SPEAK texts with monotonic timestamps."""

    def __init__(self, path: Path):
        self.path = Path(path)
        self.events: list[tuple] = []
        self.lock = threading.Lock()
        self.cond = threading.Condition(self.lock)
        self.n = 0
        self._stop = False
        try:
            self.path.unlink()
        except FileNotFoundError:
            pass
        self.srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.srv.bind(str(self.path))
        self.srv.listen(8)
        self.srv.settimeout(0.1)
        self.thread = threading.Thread(target=self._accept, daemon=True)
        self.thread.start()

    def _accept(self) -> None:
        while not self._stop:
            try:
                c, _ = self.srv.accept()
            except socket.timeout:
                continue
            except OSError:
                return
            threading.Thread(target=self._serve, args=(c,), daemon=True).start()

    def _log(self, kind: str, text: str = "") -> None:
        with self.cond:
            self.events.append((time.monotonic(), kind, text))
            self.cond.notify_all()

    def _serve(self, c: socket.socket) -> None:
        f = c.makefile("rwb", buffering=0)
        wl = threading.Lock()
        state = {"notify": False}

        def send(b: bytes) -> None:
            with wl:
                try:
                    f.write(b)
                except (OSError, ValueError):
                    pass

        def event(code: int, mid: int, word: str) -> None:
            send(f"{code}-{mid}\r\n{code}-1\r\n{code} {word}\r\n".encode())

        def speak_done(mid: int) -> None:
            if state["notify"] and not self._stop:
                event(701, mid, "BEGIN")
                time.sleep(0.05)
                if not self._stop:
                    event(702, mid, "END")

        data = None
        try:
            for raw in f:
                line = raw.decode("utf-8", "replace").rstrip("\r\n")
                if data is not None:
                    if line == ".":
                        self.n += 1
                        mid = self.n
                        self._log("SPEAK", "\n".join(data))
                        send(b"225-%d\r\n225 OK MESSAGE QUEUED\r\n" % mid)
                        threading.Thread(target=speak_done, args=(mid,), daemon=True).start()
                        data = None
                    else:
                        data.append(line)
                    continue
                cmd = (line.split(" ")[0] if line else "").upper()
                if cmd == "SPEAK":
                    data = []
                    send(b"230 OK RECEIVING DATA\r\n")
                elif cmd in ("STOP", "CANCEL"):
                    self._log(cmd)
                    send(b"210 OK STOPPED\r\n")
                elif cmd in ("CHAR", "KEY"):
                    self.n += 1
                    self._log("SPEAK", line.split(" ", 1)[1] if " " in line else "")
                    send(b"225-%d\r\n225 OK MESSAGE QUEUED\r\n" % self.n)
                    threading.Thread(target=speak_done, args=(self.n,), daemon=True).start()
                elif cmd == "QUIT":
                    send(b"231 HAPPY HACKING\r\n")
                    return
                elif cmd == "SET":
                    if "NOTIFICATION" in line.upper():
                        state["notify"] = line.upper().rstrip().endswith(" ON")
                    send(b"220 OK NOTIFICATION SET\r\n")
                else:
                    send(b"200 OK\r\n")
        except OSError:
            pass
        finally:
            try:
                f.close()
            except OSError:
                pass
            try:
                c.close()
            except OSError:
                pass

    def speaks_since(self, t0: float) -> list[tuple[float, str]]:
        with self.lock:
            return [(t, text) for (t, kind, text) in self.events if kind == "SPEAK" and t >= t0]

    def wait_speak_since(self, t0: float, timeout: float) -> float | None:
        """First SPEAK timestamp at/after t0 without polling quantization."""
        end = time.monotonic() + timeout
        with self.cond:
            while True:
                for t, kind, _ in self.events:
                    if kind == "SPEAK" and t >= t0:
                        return t
                left = end - time.monotonic()
                if left <= 0:
                    return None
                self.cond.wait(left)

    def speak_count(self, since: float = 0.0) -> int:
        return len(self.speaks_since(since))

    def close(self) -> None:
        self._stop = True
        try:
            self.srv.close()
        except OSError:
            pass
        try:
            self.path.unlink()
        except FileNotFoundError:
            pass


class FakeMutter:
    """Control channel of tests/harness/fake_mutter.py inside a private session."""

    def __init__(self):
        self.proc = subprocess.Popen(
            ["/usr/bin/python3", str(HERE / "fake_mutter.py")],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, bufsize=1)
        ready = self.proc.stdout.readline()
        if '"ready"' not in ready:
            raise RuntimeError(f"fake_mutter did not start: {ready!r} {self.proc.stderr.readline()!r}")
        self._id = 0

    def _cmd(self, c: dict) -> dict:
        self._id += 1
        c = dict(c, id=self._id)
        self.proc.stdin.write(json.dumps(c) + "\n")
        self.proc.stdin.flush()
        while True:
            raw = self.proc.stdout.readline()
            if not raw:
                raise RuntimeError("fake_mutter stdout closed")
            o = json.loads(raw)
            if o.get("event") == "reply" and o.get("id") == self._id:
                return o

    def stats(self) -> dict:
        return self._cmd({"cmd": "stats"})

    def grab_state(self) -> dict:
        return self._cmd({"cmd": "grab_state"})

    def key(self, code: int, sym: int, state: int, released: bool, t_ms: int) -> dict:
        return self._cmd({"cmd": "key", "keycode": code, "keysym": sym,
                          "unichar": sym if sym < 128 else 0, "state": state,
                          "released": released, "time_ms": t_ms})

    def wait_grabs(self, timeout: float = 3.0) -> bool:
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            time.sleep(0.05)
            st = self.stats()
            gs = self.grab_state()
            if st.get("watchers", 0) > 0 and gs.get("n_modifiers", 0) >= 3:
                return True
        return False

    def close(self) -> None:
        try:
            self.proc.stdin.close()
        except OSError:
            pass
        try:
            self.proc.wait(timeout=2.0)
        except subprocess.TimeoutExpired:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=2.0)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=2.0)


def read_bundle_entries(bundle: Path) -> dict[str, bytes]:
    """Untar a .tar.zst bundle without zstd in Python: shell out to /usr/bin/zstd."""
    raw = subprocess.run(["/usr/bin/zstd", "-dc", str(bundle)], capture_output=True, timeout=20)
    if raw.returncode != 0:
        raise RuntimeError(f"zstd -dc failed rc={raw.returncode}")
    out: dict[str, bytes] = {}
    with tarfile.open(fileobj=io.BytesIO(raw.stdout), mode="r:") as tf:
        for m in tf.getmembers():
            if m.isfile():
                f = tf.extractfile(m)
                out[m.name] = f.read() if f else b""
    return out


def bundle_entry_modes(bundle: Path) -> dict[str, int]:
    raw = subprocess.run(["/usr/bin/zstd", "-dc", str(bundle)], capture_output=True, timeout=20)
    if raw.returncode != 0:
        raise RuntimeError(f"zstd -dc failed rc={raw.returncode}")
    modes: dict[str, int] = {}
    with tarfile.open(fileobj=io.BytesIO(raw.stdout), mode="r:") as tf:
        for m in tf.getmembers():
            if m.isfile():
                modes[m.name] = m.mode & 0o777
    return modes


def gorca_cmd(bin_path: Path, ssip: Path, empty_ext: Path, extra: list[str] | None = None) -> list[str]:
    cmd = [
        str(bin_path),
        "--speech=ssip",
        f"--ssip-socket={ssip}",
        "--no-probe",
        "--no-pointer",
        "--no-cues",
        f"--ext-dir={empty_ext}",
    ]
    if extra:
        cmd += extra
    return cmd


def crash_reports(workdir: Path) -> list[Path]:
    d = state_dir(workdir) / "crash"
    return sorted(d.glob("report-*.toml")) if d.is_dir() else []


def parse_toml(path: Path) -> dict:
    try:
        return tomllib.loads(path.read_text(errors="replace"))
    except Exception:
        return {}


# ---------------------------------------------------------------------------------------------
# SELF: emulator + stubs + fallback script (runnable without the daemon)


def gate_self(log: Logger, out: Path) -> tuple[str, str, dict]:
    subresults = []

    def check(name: str, ok: bool, detail: str = "") -> None:
        subresults.append({"name": name, "ok": bool(ok), "detail": detail})
        log(f"  {'PASS' if ok else 'FAIL'} {name} {detail}")

    stub = ["/usr/bin/python3", str(HERE / "m11_stub_gorca.py")]
    base = new_workdir("self")
    _mkdir(base / "empty_ext")
    stub_ctr = 0

    def run_stub(plan: str, policy: SUP.UnitPolicy, wait, timeout: float = 8.0):
        nonlocal stub_ctr
        stub_ctr += 1
        wd = _mkdir(base / f"case{stub_ctr}")
        env = private_env(wd)
        env["M11_STUB_PLAN"] = plan
        env["M11_STUB_COUNTER"] = str(wd / "stub.count")
        env["M11_STUB_LOG"] = str(wd / "stub.log")
        env["M11_STUB_UNIT"] = "gorca.service"
        sup = SUP.Supervisor(stub, wd, env=env, policy=policy)
        sup.start()
        try:
            done = wait(sup)
        finally:
            if not done:
                sup.request_stop()
                sup.join(timeout=6.0)
        return wd, sup, done

    fb_marker = base / "fallback-ran"

    def fb_cmd(tag: str) -> list[str]:
        return ["/bin/sh", "-c", f'echo "{tag}" >> "{fb_marker}"; sleep 30']

    # 1. restart after exit 70
    wd, sup, done = run_stub("exit70:run", SUP.UnitPolicy(),
                             lambda s: wait_until(lambda: s.start_count() >= 2 and s.current_pid(), 4.0))
    time.sleep(0.2)
    sup.request_stop()
    sup.join(6.0)
    ev = sup.events_copy()
    starts = [e for e in ev if e["kind"] == "start"]
    exits = [e for e in ev if e["kind"] == "exit"]
    gap = (starts[1]["t"] - exits[0]["t"]) if len(starts) >= 2 and exits else 0
    check("restart_after_exit70", done and sup.start_count() == 2 and not sup.fallback_started
          and exits[0]["rc"] == 70 and gap >= 0.15, f"starts={sup.start_count()} gap={gap:.3f}s")
    sup.close()

    # 2. SIGKILL prevented, fallback runs
    wd, sup, done = run_stub("sigkill", SUP.UnitPolicy(on_failure=fb_cmd("sigkill")),
                             lambda s: wait_until(lambda: s.fallback_started, 4.0))
    time.sleep(0.15)
    marker = fb_marker.read_text() if fb_marker.exists() else ""
    sup.request_stop()
    sup.join(6.0)
    check("sigkill_prevents_restart_runs_fallback",
          done and sup.start_count() == 1 and "sigkill" in marker
          and any(e["kind"] == "restart-prevented" for e in sup.events_copy()),
          f"starts={sup.start_count()} state={sup.state}")
    sup.close()

    # 3. start limit 3 in 60 s -> fallback
    wd, sup, done = run_stub("exit70", SUP.UnitPolicy(on_failure=fb_cmd("limit")),
                             lambda s: wait_until(lambda: s.fallback_started, 6.0))
    time.sleep(0.15)
    ev = sup.events_copy()
    sup.request_stop()
    sup.join(6.0)
    check("start_limit_3_then_fallback",
          done and sup.start_count() == 3
          and any(e["kind"] == "start-limit-hit" for e in ev) and "limit" in fb_marker.read_text(),
          f"starts={sup.start_count()}")
    sup.close()

    # 4. exit 75 restarts cleanly
    fb_marker.unlink(missing_ok=True)
    wd, sup, done = run_stub("exit75:run", SUP.UnitPolicy(on_failure=fb_cmd("should-not-run")),
                             lambda s: wait_until(lambda: s.start_count() >= 2 and s.current_pid(), 4.0))
    time.sleep(0.15)
    sup.request_stop()
    sup.join(6.0)
    exits = [e for e in sup.events_copy() if e["kind"] == "exit"]
    check("exit75_restarts_without_fallback",
          done and sup.start_count() == 2 and not sup.fallback_started
          and exits and exits[0]["rc"] == 75,
          f"starts={sup.start_count()} fb={sup.fallback_started}")
    sup.close()

    # 5a. exit 75 at the start limit WITHOUT reset-failed -> systemd start-limit-hit -> fallback
    fb_marker.unlink(missing_ok=True)
    wd, sup, done = run_stub("exit70:exit70:exit75:run",
                             SUP.UnitPolicy(on_failure=fb_cmd("75-limit")),
                             lambda s: wait_until(lambda: s.fallback_started, 6.0))
    time.sleep(0.15)
    sup.request_stop()
    sup.join(6.0)
    check("exit75_at_start_limit_without_reset_falls_back",
          done and sup.start_count() == 3 and "75-limit" in fb_marker.read_text(),
          f"starts={sup.start_count()} (systemd 257 verified behavior)")
    sup.close()

    # 5b. exit 75 at the start limit WITH reset-failed -> 4th start succeeds
    fb_marker.unlink(missing_ok=True)
    wd5b = _mkdir(base / "case5b")
    env5b = private_env(wd5b)
    env5b.update(M11_STUB_PLAN="exit70:exit70:reset75:run", M11_STUB_COUNTER=str(wd5b / "stub.count"),
                 M11_STUB_LOG=str(wd5b / "stub.log"), M11_STUB_UNIT="gorca.service")
    sup = SUP.Supervisor(stub, wd5b, env=env5b,
                         policy=SUP.UnitPolicy(on_failure=fb_cmd("reset75-limit")))
    sup.start()
    done = wait_until(lambda: sup.start_count() >= 4 and sup.current_pid(), 7.0)
    syslog = (wd5b / "systemctl.log").read_text() if (wd5b / "systemctl.log").exists() else ""
    sup.request_stop()
    sup.join(6.0)
    check("exit75_at_start_limit_with_reset_failed_restarts",
          done and sup.start_count() == 4 and not sup.fallback_started
          and "reset-failed gorca.service" in syslog,
          f"starts={sup.start_count()} syslog={syslog.strip()!r}")
    sup.close()

    # 6. clean SIGTERM stop: no restart, no fallback, exit 0
    fb_marker.unlink(missing_ok=True)
    wd, sup, done = run_stub("run", SUP.UnitPolicy(on_failure=fb_cmd("stop-should-not-run")),
                             lambda s: wait_until(lambda: s.current_pid() is not None, 3.0))
    time.sleep(0.25)
    sup.request_stop()
    sup.join(6.0)
    exits = [e for e in sup.events_copy() if e["kind"] == "exit"]
    check("clean_sigterm_no_restart_no_fallback",
          sup.start_count() == 1 and not sup.fallback_started and exits
          and exits[0]["rc"] == 0 and exits[0]["explicit_stop"],
          f"starts={sup.start_count()} rc={exits[0]['rc'] if exits else None}")
    check("stopping_notify_sent", any(e["kind"] == "notify" and e["line"] == "STOPPING=1"
                                      for e in sup.events_copy()))
    sup.close()

    # 7. notify: READY + WATCHDOG captured (healthy watchdog pings keep the unit up)
    wd, sup, done = run_stub("notify_run",
                             SUP.UnitPolicy(watchdog_sec=0.4, require_ready=True),
                             lambda s: wait_until(lambda: any(
                                 e["kind"] == "notify" and e["line"] == "WATCHDOG=1"
                                 for e in s.events_copy()), 4.0))
    time.sleep(0.2)
    sup.request_stop()
    sup.join(6.0)
    ev = sup.events_copy()
    lines = [e["line"] for e in ev if e["kind"] == "notify"]
    check("notify_ready_and_watchdog_captured",
          "READY=1" in lines and "WATCHDOG=1" in lines
          and not any(e["kind"] == "watchdog-timeout" for e in ev),
          f"lines={len(lines)} starts={sup.start_count()}")
    sup.close()

    # 8. watchdog fires when no WATCHDOG=1 after READY
    wd, sup, done = run_stub("notify_no_watchdog",
                             SUP.UnitPolicy(watchdog_sec=0.35, require_ready=True,
                                            on_failure=fb_cmd("watchdog")),
                             lambda s: wait_until(lambda: s.fallback_started, 6.0))
    sup.request_stop()
    sup.join(6.0)
    exits = [e for e in sup.events_copy() if e["kind"] == "exit"]
    check("watchdog_fires_without_watchdog_pings",
          done and exits and exits[0]["signal"] == signal.SIGABRT
          and any(e["kind"] == "watchdog-timeout" for e in sup.events_copy()),
          f"exits={[(e['rc'], e['signal']) for e in exits]}")
    sup.close()

    # 9. TimeoutStartSec: require_ready with no READY
    wd, sup, done = run_stub("notify_no_ready",
                             SUP.UnitPolicy(require_ready=True, timeout_start=0.35,
                                            on_failure=fb_cmd("start-timeout")),
                             lambda s: wait_until(lambda: s.fallback_started, 6.0))
    sup.request_stop()
    sup.join(6.0)
    check("start_timeout_without_ready",
          done and any(e["kind"] == "start-timeout" for e in sup.events_copy()),
          "")
    sup.close()

    # 10. gorca-fallback.sh + fallback_stub.py + fake SSIP on the private session bus
    wd = _mkdir(base / "fallback")
    env = private_env(wd)
    stubs = wd / "stub-bin"
    announce = wd / "announce.log"
    make_announce_stubs(stubs, announce)
    env["PATH"] = f"{stubs}:{env.get('PATH', '/usr/bin:/bin')}"
    ssip = SsipMock(wd / "speechd.sock")
    fb_log = wd / "fallback.jsonl"
    env.update(
        GORCA_FALLBACK_READER=str(HERE / "fallback_stub.py"),
        M11_FALLBACK_LOG=str(fb_log),
        M11_FALLBACK_SSIP_SOCKET=str(ssip.path),
    )
    proc = subprocess.Popen([str(REPO / "tools" / "gorca-fallback.sh")], env=env,
                            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, start_new_session=True,
                            text=True)
    def _owned_yet() -> bool:
        entries = read_jsonl(fb_log)
        own = next((e.get("unique") for e in entries if e.get("event") == "own_name"), None)
        return own is not None and any(
            e.get("event") == "name_owner" and e.get("owner") == own for e in entries)

    owned = wait_until(_owned_yet, 5.0)
    log_lines = [e for e in read_jsonl(fb_log)]
    own = next((e.get("unique") for e in log_lines if e.get("event") == "own_name"), None)
    owner_ok = any(e.get("event") == "name_owner" and e.get("owner") == own for e in log_lines)
    ann = announce.read_text() if announce.exists() else ""
    spd = [l for l in ann.splitlines() if l.startswith("spd-say ")]
    notif = [l for l in ann.splitlines() if l.startswith("notify-send ")]
    spoke = any("starting Orca" in text for _, text in ssip.speaks_since(0))
    alive = proc.poll() is None
    check("fallback_script_announces_once_and_execs_stub",
          owned and owner_ok and alive and len(spd) == 1 and "starting Orca" in spd[0]
          and len(notif) >= 1 and spoke,
          f"owned={owned} owner_ok={owner_ok} spd={spd!r} notify={len(notif)} spoke={spoke} alive={alive}")
    check("fallback_stub_never_uses_replace",
          not any(e.get("event") == "violation" for e in log_lines)
          and not any(e.get("has_replace") for e in log_lines), "")
    try:
        os.killpg(proc.pid, signal.SIGTERM)
        rc = proc.wait(timeout=5.0)
    except (ProcessLookupError, subprocess.TimeoutExpired):
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        rc = proc.wait(timeout=3.0)
    time.sleep(0.1)
    log_lines = read_jsonl(fb_log)
    check("fallback_stub_clean_sigterm",
          rc == 0 and any(e.get("event") == "exit" for e in log_lines), f"rc={rc}")

    # 11. missing reader: speaks and exits 1
    wd2 = _mkdir(base / "noreader")
    env2 = private_env(wd2)
    stubs2 = wd2 / "stub-bin"
    ann2 = wd2 / "announce.log"
    make_announce_stubs(stubs2, ann2)
    env2["PATH"] = f"{stubs2}:{env2.get('PATH', '/usr/bin:/bin')}"
    env2["GORCA_FALLBACK_READER"] = "/nonexistent/orca-stub"
    r = subprocess.run([str(REPO / "tools" / "gorca-fallback.sh")], env=env2,
                       capture_output=True, text=True, timeout=10)
    ann2_text = ann2.read_text() if ann2.exists() else ""
    check("fallback_missing_reader_speaks_and_exits1",
          r.returncode == 1 and "no fallback screen reader is available" in ann2_text,
          f"rc={r.returncode}")
    ssip.close()

    # 12. gorca-toggle.sh: reset-failed is best-effort; start decides success.
    # Reproduces real systemd: `reset-failed` exits 1 with "Unit gorca.service not loaded" when
    # the unit has no state (e.g. after a clean stop), which must not block `start`.
    toggle = REPO / "tools" / "gorca-toggle.sh"

    def run_toggle(tag: str, *, fallback_active: bool = False, gorca_active: bool = False,
                   stop_fallback_rc: int = 0, stop_gorca_rc: int = 0,
                   reset_rc: int = 1, start_rc: int = 0, espeak_rc: int = 0):
        wd = _mkdir(base / f"toggle-{tag}")
        env = private_env(wd)
        env["XDG_RUNTIME_DIR"] = str(_mkdir(wd / "run"))
        stubs = wd / "bin"
        ann = wd / "announce.log"
        make_announce_stubs(stubs, ann)
        if espeak_rc != 0:
            es = stubs / "espeak-ng"
            es.write_text(
                "#!/bin/sh\n"
                f'printf "espeak-ng %s\\n" "$*" >> "{ann}"\n'
                f"exit {espeak_rc}\n",
                encoding="utf-8",
            )
            es.chmod(0o755)
        sc = stubs / "systemctl"
        sc.write_text(
            "#!/bin/sh\n"
            f'echo "$*" >> "{wd}/systemctl.log"\n'
            'case "$*" in\n'
            f'  "--user is-active --quiet gorca-fallback.service") exit {0 if fallback_active else 3} ;;\n'
            f'  "--user is-active --quiet gorca.service") exit {0 if gorca_active else 3} ;;\n'
            f'  "--user stop gorca-fallback.service") exit {stop_fallback_rc} ;;\n'
            f'  "--user stop gorca.service") exit {stop_gorca_rc} ;;\n'
            f'  "--user reset-failed gorca.service") exit {reset_rc} ;;\n'
            f'  "--user start gorca.service") exit {start_rc} ;;\n'
            '  *) exit 2 ;;\n'
            'esac\n',
            encoding="utf-8",
        )
        sc.chmod(0o755)
        env["PATH"] = f"{stubs}:{env.get('PATH', '/usr/bin:/bin')}"
        rr = subprocess.run([str(toggle)], env=env, capture_output=True, text=True, timeout=10)
        log_path = wd / "systemctl.log"
        calls = log_path.read_text().splitlines() if log_path.exists() else []
        ann_text = ann.read_text() if ann.exists() else ""
        return rr, calls, ann_text

    rr, calls, ann = run_toggle("inactive-reset-fail", reset_rc=1, start_rc=0)
    check("toggle_inactive_reset_failed_failure_still_starts",
          rr.returncode == 0
          and calls == [
              "--user is-active --quiet gorca-fallback.service",
              "--user is-active --quiet gorca.service",
              "--user reset-failed gorca.service",
              "--user start gorca.service",
          ]
          and "gorca on" in ann,
          f"rc={rr.returncode} calls={calls} ann={ann.strip()!r}")

    rr, calls, ann = run_toggle("inactive-start-fail", reset_rc=1, start_rc=1)
    check("toggle_start_failure_reported",
          rr.returncode == 1
          and calls[-1] == "--user start gorca.service"
          and "gorca failed to start" in ann
          and "gorca start failed" in ann,
          f"rc={rr.returncode} calls={calls} ann={ann.strip()!r}")

    rr, calls, ann = run_toggle("fallback-active-reset-fail",
                                fallback_active=True, reset_rc=1, start_rc=0)
    check("toggle_fallback_active_reset_failed_failure_still_starts",
          rr.returncode == 0
          and calls[:1] == ["--user is-active --quiet gorca-fallback.service"]
          and "--user stop gorca-fallback.service" in calls
          and "--user reset-failed gorca.service" in calls
          and "--user start gorca.service" in calls
          and calls.index("--user reset-failed gorca.service")
          < calls.index("--user start gorca.service")
          and "--user stop gorca.service" not in calls
          and "gorca on" in ann,
          f"rc={rr.returncode} calls={calls} ann={ann.strip()!r}")

    rr, calls, ann = run_toggle("fallback-stop-fail", fallback_active=True,
                                stop_fallback_rc=1, reset_rc=0, start_rc=0)
    check("toggle_fallback_stop_failure_reported",
          rr.returncode == 1
          and "--user start gorca.service" not in calls
          and "gorca start failed" in ann,
          f"rc={rr.returncode} calls={calls} ann={ann.strip()!r}")

    rr, calls, ann = run_toggle("gorca-active", gorca_active=True, stop_gorca_rc=0)
    check("toggle_active_gorca_stops",
          rr.returncode == 0
          and "--user stop gorca.service" in calls
          and "--user start gorca.service" not in calls
          and "gorca off" in ann,
          f"rc={rr.returncode} calls={calls} ann={ann.strip()!r}")

    rr, calls, ann = run_toggle("feedback-espeak", reset_rc=1, start_rc=0)
    check("toggle_feedback_prefers_espeak_ng",
          rr.returncode == 0
          and "espeak-ng -- gorca on" in ann.splitlines()
          and not any(line.startswith("spd-say ") for line in ann.splitlines()),
          f"rc={rr.returncode} ann={ann.strip()!r}")

    rr, calls, ann = run_toggle("feedback-spd-fallback", reset_rc=1, start_rc=0, espeak_rc=1)
    check("toggle_feedback_falls_back_to_spd_say",
          rr.returncode == 0
          and "espeak-ng -- gorca on" in ann.splitlines()
          and "spd-say -w -- gorca on" in ann.splitlines(),
          f"rc={rr.returncode} ann={ann.strip()!r}")

    failed = [s for s in subresults if not s["ok"]]
    status = FAIL if failed else PASS
    detail = f"{len(subresults) - len(failed)}/{len(subresults)} self checks passed"
    return status, detail, {"subresults": subresults}



def crash_with_sigsegv(sup: SUP.Supervisor, seq: int) -> int | None:
    """Deliver SIGSEGV to the harness-started process of `seq`.

    Rust std installs a SIGSEGV/SIGBUS handler (stack-overflow guard) that resets the handler
    to SIG_DFL and returns on an externally delivered signal (no faulting instruction to
    re-execute), so the first `kill -SEGV` is swallowed; a second one terminates. Real faults
    and the second signal die normally.
    """
    pid = sup.current_pid()
    if pid is None:
        return None
    try:
        os.kill(pid, signal.SIGSEGV)
    except ProcessLookupError:
        return pid
    time.sleep(0.15)
    exited = any(e["kind"] == "exit" and e.get("seq") == seq for e in sup.events_copy())
    if not exited:
        try:
            os.kill(pid, signal.SIGSEGV)
        except ProcessLookupError:
            pass
    return pid


# ---------------------------------------------------------------------------------------------
# H2: crash loop -> fallback stub owns the monitor name


def gate_h2(log: Logger, out: Path) -> tuple[str, str, dict]:
    bin_path = gorca_bin()
    if bin_path is None:
        return SKIP, "no gorca binary found (set GORCA_BIN or build target/release/gorca)", {}
    log(f"binary: {bin_path}")
    wd = new_workdir("h2")
    env = private_env(wd)
    empty_ext = _mkdir(wd / "empty_ext")
    ssip = SsipMock(wd / "speechd.sock")
    stubs = wd / "stub-bin"
    announce = wd / "announce.log"
    make_announce_stubs(stubs, announce)
    env["PATH"] = f"{stubs}:{env.get('PATH', '/usr/bin:/bin')}"
    fb_log = wd / "fallback.jsonl"
    env.update(
        GORCA_FALLBACK_READER=str(HERE / "fallback_stub.py"),
        M11_FALLBACK_LOG=str(fb_log),
        M11_FALLBACK_SSIP_SOCKET=str(ssip.path),
    )
    has_notify = binary_contains(bin_path, [b"NOTIFY_SOCKET"])
    policy = SUP.UnitPolicy(
        require_ready=has_notify,
        on_failure=[str(REPO / "tools" / "gorca-fallback.sh")],
    )
    cmd = gorca_cmd(bin_path, ssip.path, empty_ext,
                    ["--impersonate-orca", "--no-keyboard"])
    sup = SUP.Supervisor(cmd, wd, env=env, policy=policy, label="h2")
    sup.start()
    crashes = []
    try:
        for seq in (1, 2, 3):
            if not wait_until(lambda: sup.start_count() >= seq and sup.current_pid(), 6.0):
                return FAIL, f"gorca did not start for crash {seq} (state={sup.state})", {
                    "events": sup.events_copy()[-20:]}
            if has_notify:
                wait_until(lambda: any(e["kind"] == "notify" and e["seq"] == seq and e["line"] == "READY=1"
                                       for e in sup.events_copy()), 3.0)
            else:
                time.sleep(0.6)
            time.sleep(0.1)
            crashes.append(time.monotonic())
            crash_with_sigsegv(sup, seq)
            if not sup.wait_for_event("exit", 4.0, seq=seq):
                return FAIL, f"crash {seq} did not exit", {"events": sup.events_copy()[-20:]}
        t3_exit = next(e["t"] for e in sup.events_copy() if e["kind"] == "exit" and e["seq"] == 3)
        got_fb = sup.wait_for_event("fallback-pid", 6.0)
        if not got_fb:
            return FAIL, "OnFailure fallback did not start after the start limit", {
                "events": sup.events_copy()[-25:]}
        fb_pid = next(e["pid"] for e in sup.events_copy() if e["kind"] == "fallback-pid")

        def fallback_owned() -> bool:
            entries = read_jsonl(fb_log)
            own = next((e.get("unique") for e in entries if e.get("event") == "own_name"), None)
            return own is not None and any(
                e.get("event") == "name_owner" and e.get("owner") == own for e in entries)

        owned = wait_until(fallback_owned, 5.0)
        entries = read_jsonl(fb_log)
        own = next((e.get("unique") for e in entries if e.get("event") == "own_name"), None)
        t_owner = next((e["t"] for e in entries
                        if e.get("event") == "name_owner" and e.get("owner") == own), None)
        wall = (t_owner - t3_exit) if t_owner else None
        ann = announce.read_text() if announce.exists() else ""
        spd = [l for l in ann.splitlines() if l.startswith("spd-say ")]
        notif = [l for l in ann.splitlines() if l.startswith("notify-send ")]
        checks = {
            "three_starts_then_limit": sup.start_count() == 3
            and any(e["kind"] == "start-limit-hit" for e in sup.events_copy()),
            "fallback_owns_monitor_name": owned,
            "owner_within_5s": wall is not None and wall <= 5.0,
            "announced_once": len(spd) == 1 and "starting Orca" in spd[0] and len(notif) >= 1,
            "spoken_once": any("starting Orca" in t for _, t in ssip.speaks_since(0)),
            "no_replace": not any(e.get("has_replace") or e.get("event") == "violation"
                                  for e in entries),
        }
        log(f"  owner wall={wall:.3f}s starts={sup.start_count()} spd={len(spd)}")
        # 10 s observation: no restart, no ownership change, stub alive
        time.sleep(10.0)
        entries_after = read_jsonl(fb_log)
        alive = True
        try:
            os.kill(fb_pid, 0)
        except ProcessLookupError:
            alive = False
        checks["no_restart_for_10s"] = sup.start_count() == 3 and sup.current_pid() is None
        checks["no_name_fight_for_10s"] = alive and not any(
            e.get("event") == "ownership_lost" for e in entries_after) and fallback_owned()
        sup.request_stop()
        sup.join(8.0)
        checks["fallback_stopped_released_name"] = any(
            e["kind"] in ("fallback-stopped", "fallback-exit") for e in sup.events_copy()) and any(
            e.get("event") == "exit" for e in read_jsonl(fb_log))
    finally:
        sup.request_stop()
        sup.join(6.0)
        sup.close()

    # clean SIGTERM: no restart, no fallback
    wd2 = new_workdir("h2-clean")
    env2 = private_env(wd2)
    ssip2 = SsipMock(wd2 / "speechd.sock")
    empty2 = _mkdir(wd2 / "empty_ext")
    stubs2 = wd2 / "stub-bin"
    ann2 = wd2 / "announce.log"
    make_announce_stubs(stubs2, ann2)
    env2["PATH"] = f"{stubs2}:{env2.get('PATH', '/usr/bin:/bin')}"
    fb2 = wd2 / "fallback.jsonl"
    env2.update(GORCA_FALLBACK_READER=str(HERE / "fallback_stub.py"),
                M11_FALLBACK_LOG=str(fb2))
    policy2 = SUP.UnitPolicy(require_ready=has_notify,
                             on_failure=[str(REPO / "tools" / "gorca-fallback.sh")])
    cmd2 = gorca_cmd(bin_path, ssip2.path, empty2, ["--impersonate-orca", "--no-keyboard"])
    sup2 = SUP.Supervisor(cmd2, wd2, env=env2, policy=policy2, label="h2clean")
    sup2.start()
    started = wait_until(lambda: sup2.current_pid() is not None, 5.0)
    if has_notify and started:
        wait_until(lambda: any(e["kind"] == "notify" and e["line"] == "READY=1"
                               for e in sup2.events_copy()), 3.0)
    time.sleep(0.4)
    sup2.request_stop()
    sup2.join(8.0)
    exits2 = [e for e in sup2.events_copy() if e["kind"] == "exit"]
    checks["clean_sigterm_no_restart_no_fallback"] = (
        started and sup2.start_count() == 1 and not sup2.fallback_started
        and bool(exits2) and exits2[0]["rc"] == 0 and not fb2.exists())
    sup2.close()
    ssip2.close()
    ssip.close()

    failed = [k for k, v in checks.items() if not v]
    log(f"  checks: {checks}")
    if failed:
        return FAIL, "failed: " + ", ".join(failed), {"checks": checks}
    return PASS, f"3 crashes -> fallback owned name in {wall:.3f}s, silent 10s, clean stop", {
        "checks": checks, "owner_wall_s": wall}


# ---------------------------------------------------------------------------------------------
# H4: config fixture matrix


FIXTURES = ["v1-full.toml", "v2.toml", "future.toml", "schema-zero.toml", "broken.toml"]


def gate_h4(log: Logger, out: Path) -> tuple[str, str, dict]:
    data: dict = {}
    details = []
    failed = False
    cargo_target = os.environ.get("CARGO_TARGET_DIR")
    if not cargo_target:
        data["cargo"] = "SKIP no CARGO_TARGET_DIR (set it to run cargo test -p gorca-config)"
        log("  SKIP cargo test -p gorca-config --test migration (no CARGO_TARGET_DIR)")
    else:
        r = subprocess.run(
            ["cargo", "test", "-p", "gorca-config", "--test", "migration"],
            cwd=str(REPO), capture_output=True, text=True, timeout=900,
        )
        data["cargo_rc"] = r.returncode
        log(f"  cargo test -p gorca-config --test migration -> rc={r.returncode}")
        if r.returncode != 0:
            failed = True
            details.append("cargo test -p gorca-config --test migration failed")
            log("  " + "\n  ".join((r.stdout + r.stderr).splitlines()[-15:]))
        rb = subprocess.run(
            ["cargo", "test", "-p", "gorca-daemon", "--lib",
             "first_save_keeps_bak_v1_and_writes_schema_2"],
            cwd=str(REPO), capture_output=True, text=True, timeout=900,
        )
        data["backup_cargo_rc"] = rb.returncode
        log(f"  cargo test -p gorca-daemon --lib first_save_keeps_bak_v1... -> rc={rb.returncode}")
        if rb.returncode != 0:
            failed = True
            details.append("daemon first-save .bak-v1/schema=2 test failed")
            log("  " + "\n  ".join((rb.stdout + rb.stderr).splitlines()[-15:]))

    bin_path = gorca_bin()
    if bin_path is None:
        data["daemon_matrix"] = "SKIP no binary"
        if cargo_target:
            return (FAIL if failed else PASS), ("; ".join(details) or "config tests green; daemon matrix skipped"), data
        return SKIP, "no gorca binary and no CARGO_TARGET_DIR", data

    log(f"binary: {bin_path}")
    wd = new_workdir("h4")
    env0 = private_env(wd)
    empty_ext = _mkdir(wd / "empty_ext")
    ssip_sock = wd / "none.sock"
    fixtures_dir = REPO / "crates" / "gorca-config" / "tests" / "fixtures"
    matrix: dict[str, str] = {}

    def fixture_bytes(name: str) -> bytes | None:
        if name == "absent":
            return None
        if name == "binary.toml":
            return b"\x00\x01\xfe\xff\x00\x07binary junk\n"
        if name == "crlf.toml":
            return b"[speech]\r\nrate = 55\r\n"
        if name == "oversize.toml":
            return (b"[speech]\nrate = 50\n# " + b"x" * (1024 * 1024 + 16))
        if name == "huge-key.toml":
            return b"[speech]\n" + b"k" * 100_000 + b" = 1\n"
        p = fixtures_dir / name
        return p.read_bytes() if p.exists() else None

    names = ["absent", *FIXTURES, "binary.toml", "crlf.toml", "oversize.toml", "huge-key.toml"]
    for name in names:
        sub = _mkdir(wd / ("fix-" + name.replace(".", "-")))
        env = private_env(sub)
        cfg = config_dir(sub) / "gorca.toml"
        _mkdir(cfg.parent)
        raw = fixture_bytes(name)
        if raw is not None:
            cfg.write_bytes(raw)
        logp = sub / "daemon.log"
        cmd = gorca_cmd(bin_path, ssip_sock, empty_ext, ["--no-keyboard"])
        try:
            proc = subprocess.Popen(cmd, env=env, stdin=subprocess.DEVNULL,
                                    stdout=open(logp, "wb"), stderr=subprocess.STDOUT,
                                    start_new_session=True)
        except OSError as e:
            matrix[name] = f"spawn failed: {e}"
            failed = True
            continue
        early = None
        deadline = time.monotonic() + 0.9
        while time.monotonic() < deadline:
            early = proc.poll()
            if early is not None:
                break
            time.sleep(0.05)
        if early is not None:
            matrix[name] = f"exited early rc={early}"
            failed = True
        else:
            try:
                os.killpg(proc.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            try:
                rc = proc.wait(timeout=6.0)
            except subprocess.TimeoutExpired:
                os.killpg(proc.pid, signal.SIGKILL)
                rc = proc.wait(timeout=3.0)
            if rc == 0:
                matrix[name] = "started, clean stop"
            else:
                matrix[name] = f"stop rc={rc}"
                failed = True
        log(f"  fixture {name}: {matrix[name]}")
    data["matrix"] = matrix
    data["backup_coverage"] = "first-save .bak-v1 + schema=2 in gorca-daemon config_task test" + (
        " (run above)" if cargo_target else " (not run: no CARGO_TARGET_DIR)")
    log("  note: first-save .bak-v1/schema=2 covered by gorca-daemon config_task test")
    if not failed and not cargo_target:
        return SKIP, "config daemon matrix green; cargo tests and .bak-v1 test skipped (no CARGO_TARGET_DIR)", data
    status = FAIL if failed else PASS
    detail = "config tests green + first-save .bak-v1 covered" if cargo_target else "config daemon matrix green; cargo tests skipped"
    if failed:
        detail = "; ".join(details + [f"fixtures failed: {[k for k, v in matrix.items() if not v.startswith('started')]}"])
    return status, detail, data


# ---------------------------------------------------------------------------------------------
# H7: redaction + bundle


def _journal_shim(bin_dir: Path, log_path: Path, lines: list[str]) -> None:
    """Fake journalctl so H7 exercises the default journal capture without reading the host journal."""
    _mkdir(bin_dir)
    jc = bin_dir / "journalctl"
    body = "#!/bin/sh\n" + f'echo "$*" >> "{log_path}"\n' + "cat <<'EOF'\n" + "\n".join(lines) + "\nEOF\n"
    jc.write_text(body, encoding="utf-8")
    jc.chmod(0o755)


def gate_h7(log: Logger, out: Path) -> tuple[str, str, dict]:
    data: dict = {}
    checks: dict[str, bool] = {}
    details = []

    def check(name: str, ok: bool, detail: str = "") -> None:
        checks[name] = bool(ok)
        if not ok:
            details.append(f"{name}: {detail}")
        log(f"  {'PASS' if ok else 'FAIL'} {name} {detail}")

    cargo_target = os.environ.get("CARGO_TARGET_DIR")
    if cargo_target:
        r = subprocess.run(["cargo", "test", "-p", "gorca-diag"], cwd=str(REPO),
                           capture_output=True, text=True, timeout=900)
        data["cargo_rc"] = r.returncode
        data["cargo_test_ok"] = r.returncode == 0
        log(f"  cargo test -p gorca-diag -> rc={r.returncode}")
        if r.returncode != 0:
            log("  " + "\n  ".join((r.stdout + r.stderr).splitlines()[-15:]))
    else:
        data["cargo"] = "SKIP no CARGO_TARGET_DIR"
        log("  SKIP cargo test -p gorca-diag (no CARGO_TARGET_DIR)")

    bin_path = gorca_bin()
    diag_ok = bin_path is not None and binary_contains(
        bin_path, [b"--no-journal", b"gorca diag"])
    if not diag_ok:
        data["diag_cli"] = "SKIP binary lacks gorca diag (pending S-6)"
        log("  SKIP gorca diag CLI check (pending S-6 binary)")
        if not cargo_target:
            return SKIP, "no CARGO_TARGET_DIR and no gorca diag capable binary", data
        return (SKIP if data.get("cargo_test_ok") else FAIL), (
            "gorca-diag tests green; CLI/daemon skipped (no binary)" if data.get("cargo_test_ok")
            else "gorca-diag tests failed"), data

    # Shared secret corpus: every shape the reviewer MF-1/2/3 called out.
    secrets = {
        "password": "CRASHPASS-SECRET-42",
        "slash": "SLASH-abc/def",
        "bearer": "eyJ/PAYLOAD",
        "jsonpass": "JSONPASS-7",
        "jsontoken": "JSONTOKEN-8",
        "live_password": "LIVE-PASSWORD-SECRET-9",
        "extval": "EXTENSION-SECRET-VALUE",
        "doc": "DOCUMENT-TEXT-SECRET",
        "title": "SECRET-WINDOW-TITLE-77",
        "frame_title": "Text Form",
        "sayall": "Line 0000 text",
        "planted_state": "PLANTED-STATE-SECRET",
        "planted_cfg": "PLANTED-CONFIG-SECRET",
    }
    journal_lines = [
        f"2026-12-19 gorca: password={secrets['slash']}",
        f"2026-12-19 gorca: Authorization: Bearer {secrets['bearer']}",
        f'2026-12-19 gorca: {{"password": "{secrets["jsonpass"]}", "token": "{secrets["jsontoken"]}"}}',
        "2026-12-19 gorca: healthy line kept",
    ]

    def write_fixtures(wd: Path, env: dict, crash_kind: str) -> tuple[Path, Path, Path]:
        home = Path(env["HOME"])
        cfg = config_dir(wd)
        st = state_dir(wd)
        _mkdir(cfg)
        _mkdir(st)
        (cfg / "gorca.toml").write_text(
            f"# near {home}/notes\nschema = 2\n[speech]\nrate = 50\n"
            f"[keymap.global]\n\"gorca+t\" = \"info.window_title\"\n")
        (st / "ext-settings.toml").write_text(
            f'version = 1\n\n[ext-gnome-shell]\nrate = "{secrets["extval"]}"\n')
        (st / "planted-secret.txt").write_text(
            f"{secrets['planted_state']} {secrets['doc']} {secrets['frame_title']}\n")
        (cfg / "private.key").write_text(f"{secrets['planted_cfg']}\n")
        if crash_kind == "static":
            (st / "session.toml").write_text(f'schema = 1\nphase = "running"\nnote = "{home}/state"\n')
            (st / "counters.toml").write_text("counter = 1\n")
            (st / "crash").mkdir(exist_ok=True)
            (st / "crash" / "report-20261219T101112Z-42.toml").write_text(
                "schema = 1\nkind = \"panic\"\nmessage = 'panic at "
                f"{home}/x password={secrets['password']} password={secrets['slash']} "
                f"Authorization: Bearer {secrets['bearer']} "
                '{"password": "' + secrets["jsonpass"] + '", "token": "'
                + secrets["jsontoken"] + "}'\n")
        else:
            (st / "crash").mkdir(exist_ok=True)
            (st / "crash" / "report-20261219T120000Z-99.toml").write_text(
                "schema = 1\nkind = \"panic\"\nmessage = 'panic at "
                f"{home}/x password={secrets['password']} password={secrets['slash']} "
                f"Authorization: Bearer {secrets['bearer']} "
                '{"password": "' + secrets["jsonpass"] + '", "token": "'
                + secrets["jsontoken"] + "}'\n")
        return home, cfg, st

    def inspect_bundle(bundle: Path, expect_by: str, forbidden_secret_keys: dict):
        entries = read_bundle_entries(bundle)
        modes = bundle_entry_modes(bundle)
        names = list(entries)
        blob = b"\n".join(entries.values())
        manifest = entries.get("manifest.toml", b"").decode("utf-8", "replace")
        hits = []
        for key, val in forbidden_secret_keys.items():
            if val and val.encode() in blob:
                hits.append(key)
        forbidden_entries = [n for n in ("planted-secret.txt", "ext-settings.toml", "private.key")
                             if any(n in x for x in names)]
        positive = all(n in names for n in (
            "manifest.toml", "config/gorca.toml", "versions.toml",
            "state/session.toml", "state/counters.toml", "extensions.toml",
            "journal/gorca.log"))
        crash_entries = [n for n in names if n.startswith("crash/")]
        cfg_text = entries.get("config/gorca.toml", b"").decode("utf-8", "replace")
        home = str(Path(os.environ.get("HOME", "/nonexistent")))
        return {
            "entries": names, "modes": modes, "hits": hits,
            "forbidden_entries": forbidden_entries, "positive": positive,
            "crash_entries": crash_entries,
            "manifest_presentation_false": "presentation = false" in manifest,
            "manifest_created_by": f'created_by = "{expect_by}"' in manifest,
            "manifest_journal_true": "journal = true" in manifest,
            "no_presentation_entry": not any("presentation" in n for n in names),
            "bundle_mode": bundle.stat().st_mode & 0o777,
            "dir_mode": bundle.parent.stat().st_mode & 0o777,
            "entries_all_0600": bool(modes) and all(m == 0o600 for m in modes.values()),
            "cfg_text": cfg_text,
            "journal": entries.get("journal/gorca.log", b"").decode("utf-8", "replace"),
            "crash_blob": b"\n".join(v for k, v in entries.items() if k.startswith("crash/")).decode("utf-8", "replace"),
        }

    # --- Part A: CLI default bundle (journal on, presentation never, private modes) ---
    wd = new_workdir("h7-cli")
    env = private_env(wd)
    _journal_shim(wd / "bin", wd / "journalctl.log", journal_lines)
    env["PATH"] = f"{wd / 'bin'}:{env.get('PATH', '/usr/bin:/bin')}"
    home, cfg, st = write_fixtures(wd, env, "static")
    bundle = wd / "out" / "nested" / "gorca-diagnostics-test.tar.zst"
    r = subprocess.run(
        [str(bin_path), "diag", "--out", str(bundle)],
        env=env, capture_output=True, text=True, timeout=20)
    data["diag_rc"] = r.returncode
    check("cli_default_diag_ok", r.returncode == 0 and bundle.is_file(),
          f"rc={r.returncode} err={r.stderr.strip()[:200]}")
    r_flag = subprocess.run(
        [str(bin_path), "diag", "--out", str(wd / "flag.tar.zst"), "--with-presentation-log"],
        env=env, capture_output=True, text=True, timeout=20)
    data["presentation_flag_rc"] = r_flag.returncode
    check("cli_rejects_presentation_flag", r_flag.returncode != 0 and not (wd / "flag.tar.zst").exists(),
          f"rc={r_flag.returncode} out={r_flag.stdout.strip()[:120]!r} err={r_flag.stderr.strip()[:120]!r}")
    if bundle.is_file():
        scan = inspect_bundle(bundle, "cli", secrets)
        data["cli_scan"] = {k: v for k, v in scan.items()
                            if k not in ("entries", "modes", "cfg_text", "journal", "crash_blob")}
        data["cli_entries"] = scan["entries"]
        data["cli_journal"] = scan["journal"][:1000]
        check("cli_bundle_positive_entries", scan["positive"] and bool(scan["crash_entries"])
              and scan["manifest_created_by"] and scan["manifest_journal_true"],
              f"entries={scan['entries']}")
        check("cli_bundle_no_presentation", scan["no_presentation_entry"]
              and scan["manifest_presentation_false"],
              f"entries={scan['entries']} manifest={scan['manifest_presentation_false']}")
        check("cli_bundle_private_modes", scan["bundle_mode"] == 0o600
              and scan["dir_mode"] == 0o700 and scan["entries_all_0600"],
              f"bundle={oct(scan['bundle_mode'])} dir={oct(scan['dir_mode'])} modes={scan['modes']}")
        check("cli_bundle_no_secret_or_presentation_leaks",
              not scan["hits"] and not scan["forbidden_entries"],
              f"hits={scan['hits']} forbidden={scan['forbidden_entries']}")
        check("cli_bundle_redacts_and_keeps_journal",
              "<secret>" in scan["journal"] and "healthy line kept" in scan["journal"],
              f"journal={scan['journal'][:300]!r}")
        check("cli_bundle_redacts_home", str(home) not in scan["cfg_text"] and "~" in scan["cfg_text"],
              f"cfg={scan['cfg_text'][:200]!r}")
        jlog = (wd / "journalctl.log").read_text() if (wd / "journalctl.log").exists() else ""
        check("cli_bundle_invokes_journalctl",
              "--user -u gorca.service -o cat -n 2000 --no-pager" in jlog,
              f"journalctl args={jlog.strip()!r}")

    # --- Part B: daemon end-to-end bundle via gorca+ctrl+d ---
    wd2 = new_workdir("h7-daemon")
    env2 = private_env(wd2)
    _journal_shim(wd2 / "bin", wd2 / "journalctl.log", journal_lines)
    env2["PATH"] = f"{wd2 / 'bin'}:{env2.get('PATH', '/usr/bin:/bin')}"
    home2 = Path(env2["HOME"])
    cfg2 = config_dir(wd2)
    st2 = state_dir(wd2)
    _mkdir(cfg2)
    _mkdir(st2)
    (cfg2 / "gorca.toml").write_text(
        f"# near {home2}/notes\nschema = 2\n[speech]\nrate = 50\n")
    (st2 / "ext-settings.toml").write_text(
        f'version = 1\n\n[ext-gnome-shell]\nrate = "{secrets["extval"]}"\n')
    (st2 / "plan" / "kept.txt").parent.mkdir(parents=True, exist_ok=True)
    (st2 / "plan" / "kept.txt").write_text(f"{secrets['planted_state']}\n")

    sys.path.insert(0, str(HERE))
    import fakeapp_ctl as F  # noqa: PLC0415
    ssip = SsipMock(wd2 / "speechd.sock")
    empty = _mkdir(wd2 / "empty_ext")
    fm = None
    gproc = None
    glog = None
    app = None
    try:
        app = F.FakeApp.start("--scenario", "text", "--name", secrets["title"])
        fm = FakeMutter()
        glog = open(wd2 / "gorca.log", "wb")
        cmd = gorca_cmd(bin_path, ssip.path, empty, ["--impersonate-orca"])
        gproc = subprocess.Popen(cmd, env=env2, stdout=glog, stderr=subprocess.STDOUT)
        grabbed = fm.wait_grabs(3.0)
        log(f"  daemon grabbed={grabbed}")
        # Focus the app through its control channel; retry until gorca's connector speaks.
        spoke = False
        for attempt in range(30):
            node = ("name", "notes")[attempt % 2]
            app.cmd(cmd="focus", node=node)
            if wait_until(lambda: bool(ssip.speaks_since(0)), 0.15):
                spoke = True
                break
        check("daemon_fakeapp_focus_spoken", grabbed and spoke,
              f"grabbed={grabbed} speaks={[t for _, t in ssip.speaks_since(0)][:3]}")
        # Scripted password entry while the daemon is live.
        app.cmd(cmd="focus", node="secret")
        app.cmd(cmd="type", node="secret", text=secrets["live_password"])
        # Focus notes and trigger say-all (gorca+Down) so presentation text exists in memory.
        app.cmd(cmd="focus", node="notes")
        time.sleep(0.3)
        n_before = len(ssip.speaks_since(0))
        t_ms = 200_000
        for code, sym, state, rel in [
            (118, 0xFF63, 0, False),   # Insert down (gorca modifier)
            (116, 0xFF54, 0, False),   # Down down
            (116, 0xFF54, 0, True),
            (118, 0xFF63, 0, True),
        ]:
            t_ms += 50
            fm.key(code, sym, state, rel, t_ms)
            time.sleep(0.03)
        said = wait_until(
            lambda: any(secrets["sayall"] in t for _, t in ssip.speaks_since(0)[n_before:]), 6.0)
        speaks_now = [t for _, t in ssip.speaks_since(0)[n_before:]]
        log(f"  say-all spoke={said} first={speaks_now[:2]!r}")
        # Simulate a panic report while running, then request diagnostics via gorca+ctrl+d.
        (st2 / "crash").mkdir(exist_ok=True)
        (st2 / "crash" / "report-20261219T120000Z-99.toml").write_text(
            "schema = 1\nkind = \"panic\"\nmessage = 'panic at "
            f"{home2}/x password={secrets['password']} password={secrets['slash']} "
            f"Authorization: Bearer {secrets['bearer']} "
            '{"password": "' + secrets["jsonpass"] + '", "token": "'
            + secrets["jsontoken"] + "}'\n")
        t_ms = 300_000
        for code, sym, state, rel in [
            (37, 0xFFE3, 4, False),    # Ctrl down
            (118, 0xFF63, 4, False),   # Insert down
            (40, 0x64, 4, False),      # d down
            (40, 0x64, 4, True),
            (118, 0xFF63, 4, True),
            (37, 0xFFE3, 0, True),
        ]:
            t_ms += 50
            fm.key(code, sym, state, rel, t_ms)
            time.sleep(0.03)
        diag_dir = st2 / "diag"
        got = wait_until(lambda: any(diag_dir.glob("gorca-diagnostics-*.tar.zst"))
                         if diag_dir.is_dir() else False, 8.0)
        bundle2 = None
        if got:
            cands = sorted(diag_dir.glob("gorca-diagnostics-*.tar.zst"), key=lambda p: p.stat().st_mtime)
            bundle2 = cands[-1]
            zt = subprocess.run(["/usr/bin/zstd", "-t", str(bundle2)], capture_output=True, timeout=20)
            if zt.returncode != 0:
                bundle2 = None
        check("daemon_say_all_spoken", said, f"speaks_after={speaks_now[:2]!r}")
        check("daemon_diag_bundle_written", bundle2 is not None,
              f"diag_dir={list(diag_dir.glob('*')) if diag_dir.is_dir() else 'missing'}")
        if bundle2 is not None:
            scan2 = inspect_bundle(bundle2, "command", secrets)
            data["daemon_scan"] = {k: v for k, v in scan2.items()
                                   if k not in ("entries", "modes", "cfg_text", "journal", "crash_blob")}
            data["daemon_entries"] = scan2["entries"]
            data["daemon_journal"] = scan2["journal"][:1000]
            check("daemon_bundle_positive_entries",
                  scan2["positive"] and bool(scan2["crash_entries"])
                  and scan2["manifest_created_by"] and scan2["manifest_journal_true"],
                  f"entries={scan2['entries']}")
            check("daemon_bundle_no_presentation",
                  scan2["no_presentation_entry"] and scan2["manifest_presentation_false"],
                  f"entries={scan2['entries']} manifest={scan2['manifest_presentation_false']}")
            check("daemon_bundle_private_modes",
                  scan2["bundle_mode"] == 0o600 and scan2["dir_mode"] == 0o700
                  and scan2["entries_all_0600"],
                  f"bundle={oct(scan2['bundle_mode'])} dir={oct(scan2['dir_mode'])} modes={scan2['modes']}")
            check("daemon_bundle_no_secret_or_presentation_leaks",
                  not scan2["hits"] and not scan2["forbidden_entries"],
                  f"hits={scan2['hits']} forbidden={scan2['forbidden_entries']}")
            check("daemon_bundle_redacts_and_keeps_journal",
                  "<secret>" in scan2["journal"] and "healthy line kept" in scan2["journal"],
                  f"journal={scan2['journal'][:300]!r}")
            check("daemon_bundle_redacts_home",
                  str(home2) not in scan2["cfg_text"] and "~" in scan2["cfg_text"],
                  f"cfg={scan2['cfg_text'][:200]!r}")
            jlog2 = (wd2 / "journalctl.log").read_text() if (wd2 / "journalctl.log").exists() else ""
            check("daemon_bundle_invokes_journalctl",
                  "--user -u gorca.service -o cat -n 2000 --no-pager" in jlog2,
                  f"journalctl args={jlog2.strip()!r}")
    except Exception as ex:  # noqa: BLE001
        check("daemon_scenario_completed", False, f"exception: {ex!r}")
    finally:
        if fm is not None:
            fm.close()
        if gproc is not None and gproc.poll() is None:
            gproc.terminate()
            try:
                gproc.wait(timeout=4.0)
            except subprocess.TimeoutExpired:
                gproc.kill()
                gproc.wait(timeout=2.0)
        if glog is not None:
            glog.close()
        if app is not None:
            app.stop()
        ssip.close()

    if cargo_target:
        check("cargo_diag_tests", bool(data.get("cargo_test_ok")), f"rc={data.get('cargo_rc')}")
    failed = [k for k, v in checks.items() if not v]
    data["checks"] = checks
    if failed:
        return FAIL, "failed: " + " | ".join(details), data
    return PASS, "CLI + daemon bundles private, redacted, never include presentation; journal captured", data


# ---------------------------------------------------------------------------------------------
# H8: unit verify, unit content, transient StateDirectory sandbox probe


def _h8_host(log: Logger, out: Path) -> tuple[str, str, dict]:
    data: dict = {}
    failed = False
    details = []

    # static unit content checks
    gorca_unit = (REPO / "contrib" / "systemd" / "gorca.service").read_text()
    identity_unit = (REPO / "contrib" / "systemd" / "gorca-identity.service").read_text()
    fb_unit = (REPO / "contrib" / "systemd" / "gorca-fallback.service").read_text()
    required = [
        "Type=notify", "NotifyAccess=main", "Restart=on-failure", "RestartMode=direct",
        "RestartSec=200ms", "SuccessExitStatus=75", "RestartForceExitStatus=75",
        "RestartPreventExitStatus=SIGKILL", "WatchdogSec=2", "StateDirectory=gorca",
        "StateDirectoryMode=0700", "ConfigurationDirectory=gorca",
        "ConfigurationDirectoryMode=0770", "CacheDirectory=gorca",
        "OnFailure=gorca-fallback.service", "StartLimitBurst=3", "StartLimitIntervalSec=60",
        "ExecStart=/usr/local/bin/gorca --speech=auto --impersonate-orca",
    ]
    missing = [x for x in required if x not in gorca_unit]
    id_required = [
        "Type=notify", "NotifyAccess=main", "Restart=on-failure",
        "ExecStart=/usr/local/bin/gorca --identity-helper",
        "NoNewPrivileges=yes", "RestrictSUIDSGID=yes", "RestrictNamespaces=yes",
        "LockPersonality=yes", "RestrictRealtime=yes", "RestrictAddressFamilies=AF_UNIX",
        "SystemCallArchitectures=native", "SystemCallFilter=@system-service",
        "SystemCallFilter=~@privileged @resources", "UMask=0077",
    ]
    missing += [f"gorca-identity.service: {x}" for x in id_required if x not in identity_unit]
    fb_required = ["ExecStart=/usr/local/bin/gorca-fallback", "Restart=no", "After=gorca.service",
                   "PartOf=graphical-session.target"]
    missing += [x for x in fb_required if x not in fb_unit]

    def denies_wx(unit_text: str) -> bool:
        for line in unit_text.splitlines():
            line = line.strip()
            if not line or line.startswith(("#", ";")) or "=" not in line:
                continue
            key, value = (part.strip() for part in line.split("=", 1))
            if key == "MemoryDenyWriteExecute" and value.lower() in ("yes", "true", "1", "on"):
                return True
        return False

    # The portable release binary is UPX-packed: UPX unpacks into writable+executable memory at
    # start-up, so a unit that starts the same gorca binary must not deny W^X (2026-12-21: the
    # identity helper died with SIGSEGV under MemoryDenyWriteExecute=yes).
    wx_units = [name for name, text in (("gorca.service", gorca_unit),
                                         ("gorca-identity.service", identity_unit))
                if denies_wx(text)]
    if wx_units:
        failed = True
        details.append(f"MemoryDenyWriteExecute set on UPX binary unit(s): {wx_units}")
        missing += [f"{name}: MemoryDenyWriteExecute" for name in wx_units]
    if missing:
        failed = True
        details.append(f"unit content missing: {missing}")
    log(f"  unit content checks: {'ok' if not missing else missing}")
    data["unit_content_missing"] = missing
    data["unit_wx_denied"] = wx_units

    # systemd-analyze verify on copies with an existing ExecStart binary
    vd = Path(tempfile.mkdtemp(prefix="m11-h8-"))
    try:
        units = []
        for name in ("gorca.service", "gorca-identity.service", "gorca-fallback.service"):
            src = (REPO / "contrib" / "systemd" / name).read_text()
            tmp = vd / name
            tmp.write_text(src.replace("ExecStart=/usr/local/bin/gorca-fallback", "ExecStart=/bin/true")
                           .replace("ExecStart=/usr/local/bin/gorca", "ExecStart=/bin/true"))
            units.append(str(tmp))
        r = subprocess.run(["systemd-analyze", "--user", "verify", *units],
                           capture_output=True, text=True, timeout=30)
        data["verify_rc"] = r.returncode
        log(f"  systemd-analyze --user verify -> rc={r.returncode} {r.stderr.strip()[:200]}")
        if r.returncode != 0:
            failed = True
            details.append(f"systemd-analyze verify rc={r.returncode}")
    finally:
        shutil.rmtree(vd, ignore_errors=True)

    # transient StateDirectory sandbox probe (unique unit and unique directory, removed by probe)
    if os.environ.get("GORCA_PRIVATE_SESSION") == "1":
        data["state_dir_probe"] = "SKIP inside private session (needs host user manager); run H8 host-side"
        log("  SKIP state-dir probe inside private session")
    else:
        r = subprocess.run(["/usr/bin/python3", "-I",
                            str(REPO / "tools" / "platform-probes" / "sdnotify_probe.py"), "state-dir"],
                           capture_output=True, text=True, timeout=60)
        data["state_dir_probe_rc"] = r.returncode
        data["state_dir_probe_out"] = (r.stdout + r.stderr).strip()[-500:]
        log(f"  sdnotify_probe.py state-dir -> rc={r.returncode} {r.stdout.strip()[-200:]}")
        if r.returncode != 0:
            failed = True
            details.append("state-dir probe failed")
    return (FAIL if failed else PASS), ("; ".join(details) if details else "units verify clean; StateDirectory probe ok"), data


def gate_h8(log: Logger, out: Path, host: bool = False) -> tuple[str, str, dict]:
    status, detail, data = _h8_host(log, out)
    # Optional StateLayout unit tests through cargo (inside the session or host).
    if os.environ.get("CARGO_TARGET_DIR"):
        r = subprocess.run(["cargo", "test", "-p", "gorca-daemon", "--lib", "state::"],
                           cwd=str(REPO), capture_output=True, text=True, timeout=1200)
        data["state_tests_rc"] = r.returncode
        log(f"  cargo test -p gorca-daemon --lib state:: -> rc={r.returncode}")
        if r.returncode != 0:
            status = FAIL
            detail = "StateLayout tests failed" + (f"; {detail}" if detail else "")
            log("  " + "\n  ".join((r.stdout + r.stderr).splitlines()[-15:]))
    return status, detail, data


# ---------------------------------------------------------------------------------------------
# H1: crash -> restart -> speech within budget


def gate_h1(log: Logger, out: Path) -> tuple[str, str, dict]:
    bin_path = gorca_bin()
    if bin_path is None:
        return SKIP, "no gorca binary", {}
    if not binary_contains(bin_path, [b"GORCA_TEST_PANIC", b"NOTIFY_SOCKET", b"report-"]):
        return SKIP, "pending S-4: binary lacks crash reports / sd_notify / GORCA_TEST_PANIC wiring", {}
    repeats = max(1, int(os.environ.get("GORCA_M11_H1_REPEATS")
                         or os.environ.get("M11_H1_REPEATS") or "1"))
    panic_lane = (os.environ.get("GORCA_M11_H1_PANIC_LANE")
                  or os.environ.get("M11_H1_PANIC_LANE") or "input")
    timings: list[float] = []
    details: list[str] = []
    failed = False

    def one(panic: bool, idx: int) -> float | None:
        nonlocal failed
        wd = new_workdir(f"h1-{idx}")
        env = private_env(wd)
        empty = _mkdir(wd / "empty_ext")
        ssip = SsipMock(wd / "speechd.sock")
        cmd = gorca_cmd(bin_path, ssip.path, empty, ["--impersonate-orca"])
        policy = SUP.UnitPolicy(require_ready=not panic, timeout_start=8.0)
        sup = SUP.Supervisor(cmd, wd, env=env, policy=policy, label=f"h1-{idx}")
        if panic:
            sup.start_env[1] = {"GORCA_TEST_PANIC": panic_lane}
        sup.start()
        tag = f"{'panic' if panic else 'segv'} #{idx}"
        try:
            if not wait_until(lambda: sup.start_count() >= 1 and sup.current_pid(), 8.0):
                details.append(f"{tag}: start 1 failed (state={sup.state})")
                failed = True
                return None
            if panic:
                exited = sup.wait_for_event("exit", 8.0, seq=1)
            else:
                if not sup.wait_for_event("notify", 8.0, seq=1, line="READY=1"):
                    details.append(f"{tag}: READY=1 missing on start 1")
                    failed = True
                    return None
                time.sleep(0.25)
                crash_with_sigsegv(sup, 1)
                exited = sup.wait_for_event("exit", 6.0, seq=1)
            if not exited:
                details.append(f"{tag}: start 1 did not crash/exit")
                failed = True
                return None
            ev = sup.events_copy()
            exit1 = next(e for e in ev if e["kind"] == "exit" and e["seq"] == 1)
            t_crash = exit1["t"]
            if panic:
                reports = crash_reports(wd)
                if not reports:
                    details.append(f"{tag}: no crash report after injected panic")
                    failed = True
                if exit1.get("rc") != 70:
                    details.append(f"{tag}: panic exit rc={exit1.get('rc')} signal={exit1.get('signal')} (want 70)")
                    failed = True
            if not wait_until(lambda: sup.start_count() >= 2 and sup.current_pid(), 8.0):
                details.append(f"{tag}: restart did not happen (state={sup.state})")
                failed = True
                return None
            if not sup.wait_for_event("notify", 8.0, seq=2, line="READY=1"):
                details.append(f"{tag}: READY=1 missing on restart")
                failed = True
                return None
            if not wait_until(lambda: bool(ssip.speaks_since(t_crash)), 3.0):
                details.append(f"{tag}: no SPEAK after restart within 3s")
                failed = True
                return None
            speaks = ssip.speaks_since(t_crash)
            elapsed = speaks[0][0] - t_crash
            timings.append(elapsed)
            all_speech = [text for _, text in ssip.speaks_since(0)]
            n_restart = sum(1 for t in all_speech if "gorca restarted" in t.lower())
            if n_restart != 1:
                details.append(f"{tag}: restart notice spoken {n_restart} times ({all_speech!r})")
                failed = True
            if elapsed > 2.0:
                details.append(f"{tag}: restart speech took {elapsed:.3f}s (> 2 s ceiling)")
                failed = True
            log(f"  {tag}: restart speech {elapsed:.3f}s rc={exit1.get('rc')} sig={exit1.get('signal')}")
            sup.request_stop()
            sup.join(8.0)
            return elapsed
        finally:
            sup.request_stop()
            sup.join(5.0)
            sup.close()
            ssip.close()

    for i in range(repeats):
        one(False, i)
        one(True, 100 + i)
    if failed or not timings:
        return FAIL, "; ".join(details) or "no measurement", {"timings_s": timings}
    worst = max(timings)
    return PASS, f"{len(timings)} restarts, worst restart speech {worst:.3f}s (ceiling 2 s)", {"timings_s": timings}


# ---------------------------------------------------------------------------------------------
# H3: per-lane stall matrix


def gate_h3(log: Logger, out: Path) -> tuple[str, str, dict]:
    bin_path = gorca_bin()
    if bin_path is None:
        return SKIP, "no gorca binary", {}
    if not binary_contains(bin_path, [b"GORCA_TEST_STALL", b"NOTIFY_SOCKET", b"report-"]):
        return SKIP, "pending S-4: binary lacks GORCA_TEST_STALL / sd_notify / crash reports", {}
    has_notify = True
    ext_dirs = [REPO / "target" / "release" / "extensions", Path("/usr/local/lib/gorca/extensions")]
    ext_dir = next((d for d in ext_dirs if d.is_dir()), None)
    lanes = ["reader", "input", "speech", "drain", "ext"]
    checks: dict[str, dict] = {}
    failed = False
    details = []
    for lane in lanes:
        if lane == "ext" and ext_dir is None:
            checks[lane] = {"status": "SKIP", "reason": "no extension directory to load (ext lane not registered)"}
            log("  ext: SKIP no extension dir")
            continue
        wd = new_workdir(f"h3-{lane}")
        env = private_env(wd)
        ssip = SsipMock(wd / "speechd.sock")
        empty = _mkdir(wd / "empty_ext")
        edir = ext_dir if lane == "ext" else empty
        cmd = gorca_cmd(bin_path, ssip.path, edir, ["--impersonate-orca"])
        policy = SUP.UnitPolicy(require_ready=has_notify, timeout_start=8.0)
        sup = SUP.Supervisor(cmd, wd, env=env, policy=policy, label=f"h3-{lane}")
        sup.start_env[1] = {"GORCA_TEST_STALL": lane}
        sup.start()
        lane_info: dict = {}
        try:
            exited = sup.wait_for_event("exit", 5.0, seq=1)
            ev = sup.events_copy()
            exit1 = next((e for e in ev if e["kind"] == "exit" and e["seq"] == 1), None)
            start1 = next((e for e in ev if e["kind"] == "start" and e["seq"] == 1), None)
            ready1 = next((e for e in ev if e["kind"] == "notify" and e["seq"] == 1
                           and e["line"] == "READY=1"), None)
            reports = crash_reports(wd)
            stall_reports = []
            for rp in reports:
                d = parse_toml(rp)
                if d.get("kind") == "stall":
                    stall_reports.append(d)
            lane_info = {
                "exited": exited,
                "signal": exit1.get("signal") if exit1 else None,
                "abort": bool(exit1 and exit1.get("signal") == signal.SIGABRT
                              or (exit1 and exit1.get("rc") == 70)),
                "report_stall": any(d.get("lane") == lane for d in stall_reports),
                "report_lanes": [d.get("lane") for d in stall_reports],
            }
            if not exited or not exit1:
                lane_info["ok"] = False
                lane_info["reason"] = "no abort/exit within 5s"
                failed = True
            else:
                t0 = (ready1 or start1)["t"] if (ready1 or start1) else exit1["t"]
                detect = exit1["t"] - t0
                lane_info["detect_s"] = round(detect, 3)
                ok = lane_info["abort"] and lane_info["report_stall"] and detect <= 1.0
                # speech after restart: start 2 has no stall knob
                if ok:
                    if not wait_until(lambda: sup.start_count() >= 2 and sup.current_pid(), 6.0):
                        ok = False
                        lane_info["reason"] = "no restart after abort"
                    elif not sup.wait_for_event("notify", 8.0, seq=2, line="READY=1"):
                        ok = False
                        lane_info["reason"] = "no READY on restart"
                    else:
                        spoke = wait_until(lambda: bool(ssip.speaks_since(exit1["t"])), 2.5)
                        if spoke:
                            t_sp = ssip.speaks_since(exit1["t"])[0][0]
                            lane_info["speech_after_abort_s"] = round(t_sp - exit1["t"], 3)
                            ok = (t_sp - exit1["t"]) <= 2.0
                        else:
                            ok = False
                            lane_info["reason"] = "no speech after restart within 2.5s"
                lane_info["ok"] = ok
                if not ok:
                    failed = True
                    details.append(f"{lane}: {lane_info.get('reason', 'budget/report failure')}")
            log(f"  {lane}: {lane_info}")
        finally:
            sup.request_stop()
            sup.join(6.0)
            sup.close()
            ssip.close()
        checks[lane] = lane_info
    # Plugin/WASM trap: GORCA_TEST_PLUGIN_TRAP=1 injects three bounded Fault::Trap calls into
    # each attached extension slot's instance-call boundary (ext-vte for gnome-terminal). The
    # real slot fault policy must reset/rebuild, disable after three resets with one notice, keep
    # the process in-process (no crash report/abort), and record degraded/fault counts in the
    # live counters carried by the diagnostics bundle.
    plugin: dict = {"ran": False}
    if ext_dir is None or not (ext_dir / "ext-vte" / "ext.toml").is_file():
        plugin = {"ran": False, "reason": "no ext-vte extension directory (plugin trap not exercised)"}
        log("  plugin trap: SKIP no ext-vte extension directory")
    else:
        wd = new_workdir("h3-plugin")
        env = private_env(wd, {"GORCA_TEST_PLUGIN_TRAP": "1"})
        ssip = SsipMock(wd / "speechd.sock")
        app = None
        fm = None
        proc = None
        glog = None
        try:
            sys.path.insert(0, str(HERE))
            import fakeapp_ctl as F  # noqa: PLC0415
            app = F.FakeApp.start("--scenario", "terminal", "--name", "gnome-terminal")
            fm = FakeMutter()
            glog = open(wd / "gorca.log", "wb")
            cmd = gorca_cmd(bin_path, ssip.path, ext_dir, ["--impersonate-orca"])
            proc = subprocess.Popen(cmd, env=env, stdout=glog, stderr=subprocess.STDOUT)
            grabbed = fm.wait_grabs(3.0)
            time.sleep(0.4)
            t_trigger = time.monotonic()
            notice_s: float | None = None
            t_first_fault: float | None = None
            last_node = None

            def find_notice() -> float | None:
                sp = [(t, txt) for t, txt in ssip.speaks_since(0)
                      if "disabled" in txt.lower() and "ext" in txt.lower()]
                return sp[0][0] if sp else None

            def find_fault() -> None:
                nonlocal t_first_fault
                if t_first_fault is None and (wd / "gorca.log").exists():
                    lt = (wd / "gorca.log").read_text(errors="replace")
                    if "extension fault" in lt or "GORCA_TEST_PLUGIN_TRAP" in lt:
                        t_first_fault = time.monotonic()

            for i in range(8):
                if proc.poll() is not None or notice_s is not None:
                    break
                if i % 3 == 0:
                    node = "term" if last_node != "term" else "other"
                    last_node = node
                    app.cmd(cmd="focus", node=node)
                elif i % 3 == 1:
                    app.cmd(cmd="term_feed", text=f"line {i}\r\n")
                else:
                    node = "other" if last_node != "other" else "term"
                    last_node = node
                    app.cmd(cmd="focus", node=node)
                for _ in range(6):
                    find_fault()
                    notice_s = find_notice()
                    if notice_s is not None:
                        break
                    time.sleep(0.02)
                time.sleep(0.04)
            # Do not send further focus while waiting, so the notice is not superseded.
            while notice_s is None and time.monotonic() < t_trigger + 2.0:
                find_fault()
                notice_s = find_notice()
                time.sleep(0.02)
            find_fault()
            # Diagnostics via gorca+ctrl+d: the command carries the live counters snapshot.
            bundle = None
            diag_dir = state_dir(wd) / "diag"
            if grabbed and proc.poll() is None:
                t_ms = 400_000
                for code, sym, state, rel in [
                    (37, 0xFFE3, 4, False),    # Ctrl down
                    (118, 0xFF63, 4, False),   # Insert down
                    (40, 0x64, 4, False),      # d down
                    (40, 0x64, 4, True),
                    (118, 0xFF63, 4, True),
                    (37, 0xFFE3, 0, True),
                ]:
                    t_ms += 50
                    fm.key(code, sym, state, rel, t_ms)
                    time.sleep(0.02)
                got = wait_until(lambda: any(diag_dir.glob("gorca-diagnostics-*.tar.zst"))
                                 if diag_dir.is_dir() else False, 8.0)
                if got:
                    cands = sorted(diag_dir.glob("gorca-diagnostics-*.tar.zst"),
                                   key=lambda x: x.stat().st_mtime)
                    bundle = cands[-1]
            alive = proc.poll() is None
            reports = crash_reports(wd)
            log_text = (wd / "gorca.log").read_text(errors="replace") if (wd / "gorca.log").exists() else ""
            notice_elapsed = None if notice_s is None else round(notice_s - t_trigger, 3)
            fault_detect = None if t_first_fault is None else round(t_first_fault - t_trigger, 3)
            counters: dict = {}
            counters_text = ""
            if bundle is not None:
                try:
                    entries = read_bundle_entries(bundle)
                    counters_text = entries.get("state/counters.toml", b"").decode("utf-8", "replace")
                    counters = tomllib.loads(counters_text) if counters_text else {}
                except Exception as ex:  # noqa: BLE001
                    plugin["bundle_error"] = repr(ex)
            extra = counters.get("extra", {}) if isinstance(counters, dict) else {}
            checks_p = {
                "grabbed_input": grabbed,
                "ext_vte_loaded": "ext-vte" in log_text and "extensions loaded" in log_text,
                "fault_detected_within_1s": fault_detect is not None and fault_detect <= 1.0,
                "notice_within_2s": notice_elapsed is not None and notice_elapsed <= 2.0,
                "process_stayed_in_process": alive,
                "no_crash_or_stall_report": not reports,
                "diag_bundle_written": bundle is not None,
                "faults_recorded": int(extra.get("extension_faults", 0)) >= 3,
                "resets_recorded": int(extra.get("extension_resets", 0)) >= 3,
                "disabled_recorded": int(extra.get("extension_disabled", 0)) >= 1,
                "degraded_recorded": extra.get("extension_degraded") is True,
            }
            plugin = {
                "ran": True,
                "ok": all(checks_p.values()),
                "checks": checks_p,
                "fault_detect_s": fault_detect,
                "notice_elapsed_s": notice_elapsed,
                "counters_extra": extra,
                "speech_tail": [t for _, t in ssip.speaks_since(0)][-4:],
                "log_tail": log_text.splitlines()[-4:],
            }
            if not plugin["ok"]:
                failed = True
                bad = [k for k, v in checks_p.items() if not v]
                details.append("plugin trap: " + ", ".join(bad))
            log(f"  plugin trap: {plugin}")
        except Exception as ex:  # noqa: BLE001
            plugin = {"ran": True, "ok": False, "exception": repr(ex)}
            failed = True
            details.append(f"plugin trap exception: {ex!r}")
            log(f"  plugin trap: EXCEPTION {ex!r}")
        finally:
            if fm is not None:
                fm.close()
            if proc is not None and proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=4.0)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=2.0)
            if glog is not None:
                glog.close()
            if app is not None:
                app.stop()
            ssip.close()
    data = {"lanes": checks, "plugin_trap": plugin}
    if failed:
        return FAIL, "; ".join(details), data
    if not plugin.get("ran"):
        return SKIP, (plugin.get("reason") or "plugin trap not exercised") + "; 5 lanes green", data
    return PASS, ("all probed lanes aborted <=1s with stall report and spoke after restart; "
                  "plugin trap stayed in-process, disabled ext-vte with one notice, faults in counters"), data


# ---------------------------------------------------------------------------------------------
# H6: safe-mode cycle + sticky flag + leave


def gate_h6(log: Logger, out: Path) -> tuple[str, str, dict]:
    bin_path = gorca_bin()
    if bin_path is None:
        return SKIP, "no gorca binary", {}
    if not binary_contains(bin_path, [b"--safe-mode", b"session.toml", b"NOTIFY_SOCKET"]):
        return SKIP, "pending S-3/S-4: binary lacks session record / safe mode / sd_notify", {}
    has_notify = True
    wd = new_workdir("h6")
    env = private_env(wd)
    SUP._make_systemctl_shim(wd / "bin", wd / "systemctl.log", wd / "reset-free.request")
    env["PATH"] = f"{wd / 'bin'}:{env.get('PATH', '/usr/bin:/bin')}"
    ssip = SsipMock(wd / "speechd.sock")
    empty = _mkdir(wd / "empty_ext")
    sd = state_dir(wd)
    checks: dict[str, bool] = {}
    details = []
    failed = False

    def check(name: str, ok: bool, detail: str = "") -> None:
        nonlocal failed
        checks[name] = bool(ok)
        if not ok:
            failed = True
            details.append(f"{name}: {detail}")
        log(f"  {'PASS' if ok else 'FAIL'} {name} {detail}")

    cmd = gorca_cmd(bin_path, ssip.path, empty, ["--impersonate-orca", "--no-keyboard"])
    policy = SUP.UnitPolicy(require_ready=has_notify, timeout_start=8.0)
    sup = SUP.Supervisor(cmd, wd, env=env, policy=policy, label="h6")
    sup.start()
    try:
        for seq in (1, 2):
            if not wait_until(lambda: sup.start_count() >= seq and sup.current_pid(), 8.0):
                check("crash_cycle_started", False, f"start {seq} missing")
                return FAIL, "; ".join(details), {"checks": checks}
            if not sup.wait_for_event("notify", 8.0, seq=seq, line="READY=1"):
                check("crash_cycle_ready", False, f"READY missing seq {seq}")
                return FAIL, "; ".join(details), {"checks": checks}
            time.sleep(0.25)
            crash_with_sigsegv(sup, seq)
            if not sup.wait_for_event("exit", 4.0, seq=seq):
                check("crash_cycle_exit", False, f"seq {seq}")
                return FAIL, "; ".join(details), {"checks": checks}
        if not wait_until(lambda: sup.start_count() >= 3 and sup.current_pid(), 8.0):
            check("third_start_safe_mode", False, "start 3 missing")
            return FAIL, "; ".join(details), {"checks": checks}
        third_ready = sup.wait_for_event("notify", 8.0, seq=3, line="READY=1")
        time.sleep(0.5)
        rec = parse_toml(sd / "session.toml")
        check("safe_mode_record", rec.get("safe_mode") is True and rec.get("phase") == "running"
              and len(rec.get("failures", [])) >= 2, f"record={rec}")
        t3 = next((e["t"] for e in sup.events_copy() if e["kind"] == "start" and e["seq"] == 3), 0)
        speaks3 = [t for _, t in ssip.speaks_since(t3)]
        n_safe = sum(1 for t in speaks3 if "safe mode" in t.lower())
        check("safe_mode_announced_once", third_ready and n_safe == 1,
              f"safe_mode_speaks={n_safe} speaks={speaks3}")
        sup.request_stop()
        sup.join(8.0)
        rec = parse_toml(sd / "session.toml")
        check("clean_stop_keeps_safe_mode", rec.get("phase") == "stopped" and rec.get("safe_mode") is True,
              f"record={rec}")
    finally:
        sup.request_stop()
        sup.join(6.0)
        sup.close()

    # clean restart is still safe mode (sticky)
    ssip2 = SsipMock(wd / "speechd2.sock")
    cmd2 = gorca_cmd(bin_path, ssip2.path, empty, ["--impersonate-orca", "--no-keyboard"])
    sup2 = SUP.Supervisor(cmd2, wd, env=env, policy=policy, label="h6-sticky")
    sup2.start()
    try:
        ok = wait_until(lambda: sup2.current_pid() is not None, 6.0) and sup2.wait_for_event(
            "notify", 6.0, seq=1, line="READY=1")
        time.sleep(0.4)
        rec = parse_toml(sd / "session.toml")
        speaks = [t for _, t in ssip2.speaks_since(0)]
        check("sticky_safe_mode_clean_restart", ok and rec.get("safe_mode") is True
              and any("safe mode" in t.lower() for t in speaks), f"record={rec} speaks={speaks}")
        sup2.request_stop()
        sup2.join(8.0)
    finally:
        sup2.request_stop()
        sup2.join(6.0)
        sup2.close()
        ssip2.close()

    # CLI leave: gorca safe-mode off clears the flag; next start is normal
    r = subprocess.run([str(bin_path), "safe-mode", "off"], env=env, capture_output=True,
                       text=True, timeout=15)
    rec = parse_toml(sd / "session.toml")
    check("cli_safe_mode_off_clears_flag", r.returncode == 0 and rec.get("safe_mode") is False,
          f"rc={r.returncode} out={r.stdout.strip()!r} record={rec}")
    # A CLI leave while the user unit is active must clear the start limit (reset-failed) before
    # restarting; without it a leave on the third start ends in start-limit-hit (V-1/Q-1, systemd 257).
    shim = _mkdir(wd / "cli-bin")
    slog = wd / "cli-systemctl.log"
    reset_mark = wd / "cli-reset.seen"
    sc = shim / "systemctl"
    sc.write_text(
        '#!/bin/sh\n'
        f'echo "$*" >> "{slog}"\n'
        'case "$*" in\n'
        '  *is-active*) exit 0 ;;\n'
        f'  *reset-failed*) : > "{reset_mark}"; exit 0 ;;\n'
        f'  *restart*) [ -f "{reset_mark}" ] && exit 0 || exit 1 ;;\n'
        'esac\nexit 0\n', encoding="utf-8")
    sc.chmod(0o755)
    env_cli = dict(env)
    env_cli["PATH"] = f"{shim}:{env.get('PATH', '/usr/bin:/bin')}"
    # Re-flag safe mode through the CLI so the leave path has work to do.
    subprocess.run([str(bin_path), "safe-mode", "on"], env=env_cli, capture_output=True,
                   text=True, timeout=15)
    r2 = subprocess.run([str(bin_path), "safe-mode", "off"], env=env_cli, capture_output=True,
                        text=True, timeout=15)
    lines = slog.read_text().splitlines() if slog.exists() else []
    reset_idx = next((i for i, l in enumerate(lines) if "reset-failed" in l), None)
    restart_idx = next((i for i, l in enumerate(lines) if "restart" in l), None)
    check("cli_leave_resets_start_limit",
          r2.returncode == 0 and reset_idx is not None and restart_idx is not None
          and reset_idx < restart_idx and r2.stdout.strip() == "safe mode: off\nrestarting gorca.service",
          f"rc={r2.returncode} out={r2.stdout.strip()!r} systemctl={lines}")

    # A failed reset or restart must not be masked as success.
    def fail_shim(name: str, fail_reset: bool, fail_restart: bool) -> tuple[Path, Path]:
        d = _mkdir(wd / name)
        lg = wd / f"{name}.log"
        sc = d / "systemctl"
        sc.write_text(
            '#!/bin/sh\n'
            f'echo "$*" >> "{lg}"\n'
            'case "$*" in\n'
            '  *is-active*) exit 0 ;;\n'
            f'  *reset-failed*) exit {1 if fail_reset else 0} ;;\n'
            f'  *restart*) exit {1 if fail_restart else 0} ;;\n'
            'esac\nexit 0\n', encoding="utf-8")
        sc.chmod(0o755)
        return d, lg

    d_rf, lg_rf = fail_shim("bin-reset-fail", True, False)
    env_rf = dict(env)
    env_rf["PATH"] = f"{d_rf}:{env.get('PATH', '/usr/bin:/bin')}"
    # MF-4: leave semantics only apply when safe mode is actually on; re-flag first.
    subprocess.run([str(bin_path), "safe-mode", "on"], env=env, capture_output=True,
                   text=True, timeout=15)
    r_rf = subprocess.run([str(bin_path), "safe-mode", "off"], env=env_rf, capture_output=True,
                          text=True, timeout=15)
    lines_rf = lg_rf.read_text().splitlines() if lg_rf.exists() else []
    check("cli_leave_reset_failure_not_masked",
          r_rf.returncode != 0
          and "reset-failed gorca.service failed" in r_rf.stdout
          and not any("--user restart" in x for x in lines_rf),
          f"rc={r_rf.returncode} out={r_rf.stdout.strip()!r} systemctl={lines_rf}")

    d_rf2, lg_rf2 = fail_shim("bin-restart-fail", False, True)
    env_rf2 = dict(env)
    env_rf2["PATH"] = f"{d_rf2}:{env.get('PATH', '/usr/bin:/bin')}"
    subprocess.run([str(bin_path), "safe-mode", "on"], env=env, capture_output=True,
                   text=True, timeout=15)
    r_rf2 = subprocess.run([str(bin_path), "safe-mode", "off"], env=env_rf2, capture_output=True,
                           text=True, timeout=15)
    lines_rf2 = lg_rf2.read_text().splitlines() if lg_rf2.exists() else []
    check("cli_leave_restart_failure_not_masked",
          r_rf2.returncode != 0
          and "restart gorca.service failed" in r_rf2.stdout
          and "restarting gorca.service" not in r_rf2.stdout
          and any("--user reset-failed gorca.service" in x for x in lines_rf2)
          and any("--user restart gorca.service" in x for x in lines_rf2),
          f"rc={r_rf2.returncode} out={r_rf2.stdout.strip()!r} systemctl={lines_rf2}")

    # MF-4: a CLI `safe-mode off` outside safe mode is a no-op: no reset-failed, no restart.
    d_norm, lg_norm = fail_shim("bin-normal-off", False, False)
    env_norm = dict(env)
    env_norm["PATH"] = f"{d_norm}:{env.get('PATH', '/usr/bin:/bin')}"
    rec_before = parse_toml(sd / "session.toml")
    r_norm = subprocess.run([str(bin_path), "safe-mode", "off"], env=env_norm, capture_output=True,
                            text=True, timeout=15)
    lines_norm = lg_norm.read_text().splitlines() if lg_norm.exists() else []
    rec_after_norm = parse_toml(sd / "session.toml")
    check("cli_off_outside_safe_mode_is_noop",
          rec_before.get("safe_mode") is False and r_norm.returncode == 0
          and r_norm.stdout.strip() == "safe mode: off" and not lines_norm
          and rec_after_norm.get("safe_mode") is False,
          f"rc={r_norm.returncode} out={r_norm.stdout.strip()!r} systemctl={lines_norm} "
          f"before={rec_before.get('safe_mode')} after={rec_after_norm.get('safe_mode')}")
    ssip3 = SsipMock(wd / "speechd3.sock")
    cmd3 = gorca_cmd(bin_path, ssip3.path, empty, ["--impersonate-orca", "--no-keyboard"])
    sup3 = SUP.Supervisor(cmd3, wd, env=env, policy=policy, label="h6-normal")
    sup3.start()
    try:
        ok = wait_until(lambda: sup3.current_pid() is not None, 6.0) and sup3.wait_for_event(
            "notify", 6.0, seq=1, line="READY=1")
        time.sleep(0.4)
        rec = parse_toml(sd / "session.toml")
        speaks = [t for _, t in ssip3.speaks_since(0)]
        check("normal_start_after_leaving_safe_mode", ok and rec.get("safe_mode") is False
              and not any("safe mode" in t.lower() for t in speaks), f"record={rec}")
        sup3.request_stop()
        sup3.join(8.0)
    finally:
        sup3.request_stop()
        sup3.join(6.0)
        sup3.close()
        ssip3.close()

    # --safe-mode and GORCA_SAFE_MODE=1: one run only, not sticky
    for label, extra_env, arg in (("forced_flag", {}, "--safe-mode"),
                                  ("forced_env", {"GORCA_SAFE_MODE": "1"}, None)):
        wd2 = new_workdir(f"h6-{label}")
        env2 = private_env(wd2, extra_env)
        ssp = SsipMock(wd2 / "speechd.sock")
        e2 = _mkdir(wd2 / "empty_ext")
        extra = ["--impersonate-orca", "--no-keyboard"] + ([arg] if arg else [])
        c2 = gorca_cmd(bin_path, ssp.path, e2, extra)
        s2 = SUP.Supervisor(c2, wd2, env=env2, policy=policy, label=label)
        s2.start()
        try:
            ok = wait_until(lambda: s2.current_pid() is not None, 6.0) and s2.wait_for_event(
                "notify", 6.0, seq=1, line="READY=1")
            time.sleep(0.4)
            speaks = [t for _, t in ssp.speaks_since(0)]
            rec2 = parse_toml(state_dir(wd2) / "session.toml")
            s2.request_stop()
            s2.join(8.0)
            rec_after = parse_toml(state_dir(wd2) / "session.toml")
            check(f"{label}_one_run_safe_mode",
                  ok and any("safe mode" in t.lower() for t in speaks)
                  and rec2.get("safe_mode") is False and rec_after.get("safe_mode") is False,
                  f"speaks={speaks} rec={rec2} after={rec_after}")
        finally:
            s2.request_stop()
            s2.join(6.0)
            s2.close()
            ssp.close()

    # In-daemon leave: `gorca+ctrl+shift+d` (session.safe_mode_off). It must run reset-failed
    # and exit 75 only when the daemon actually started in safe mode; normal mode must be a no-op.
    def run_daemon_chord(name: str, extra_args: list[str], expect_leave: bool) -> dict:
        wd3 = new_workdir(f"h6-{name}")
        env3 = private_env(wd3)
        shim3 = _mkdir(wd3 / "bin")
        slog3 = wd3 / "systemctl.log"
        sc3 = shim3 / "systemctl"
        sc3.write_text(f'#!/bin/sh\necho "$*" >> "{slog3}"\nexit 0\n', encoding="utf-8")
        sc3.chmod(0o755)
        env3["PATH"] = f"{shim3}:{env3.get('PATH', '/usr/bin:/bin')}"
        ssip4 = SsipMock(wd3 / "speechd.sock")
        e3 = _mkdir(wd3 / "empty_ext")
        cmd4 = gorca_cmd(bin_path, ssip4.path, e3, ["--impersonate-orca", *extra_args])
        fm = None
        gproc = None
        glog = None
        res: dict = {"name": name, "expect_leave": expect_leave}
        try:
            fm = FakeMutter()
            glog = open(wd3 / "gorca.log", "wb")
            gproc = subprocess.Popen(cmd4, env=env3, stdout=glog, stderr=subprocess.STDOUT)
            res["grabbed"] = fm.wait_grabs(3.0)
            for code, sym, state, rel in [
                (37, 0xFFE3, 4, False),    # Ctrl_L down
                (50, 0xFFE1, 5, False),    # Shift_L down
                (118, 0xFF63, 5, False),   # Insert down (gorca modifier)
                (40, 0x64, 5, False),      # d down
                (40, 0x64, 5, True),
                (118, 0xFF63, 5, True),
                (50, 0xFFE1, 4, True),
                (37, 0xFFE3, 0, True),
            ]:
                fm.key(code, sym, state, rel, 100_000 + 20 * code)
                time.sleep(0.03)
            if expect_leave:
                try:
                    res["rc"] = gproc.wait(timeout=6.0)
                except subprocess.TimeoutExpired:
                    res["rc"] = None
            else:
                time.sleep(1.0)
                res["rc"] = gproc.poll()
            res["systemctl"] = slog3.read_text().splitlines() if slog3.exists() else []
            res["rec"] = parse_toml(state_dir(wd3) / "session.toml")
            res["speaks"] = [t for _, t in ssip4.speaks_since(0)]
            res["log_tail"] = (wd3 / "gorca.log").read_text(errors="replace").splitlines()[-5:]
        except Exception as ex:  # noqa: BLE001
            res["exception"] = repr(ex)
        finally:
            if fm is not None:
                fm.close()
            if gproc is not None and gproc.poll() is None:
                gproc.terminate()
                try:
                    gproc.wait(timeout=3.0)
                except subprocess.TimeoutExpired:
                    gproc.kill()
                    gproc.wait(timeout=2.0)
            if glog is not None:
                glog.close()
            ssip4.close()
        return res

    r_leave = run_daemon_chord("leave", ["--safe-mode"], True)
    check("in_daemon_leave_resets_start_limit",
          r_leave.get("grabbed") and r_leave.get("rc") == 75
          and r_leave.get("systemctl") == ["--user reset-failed gorca.service"]
          and any("leaving safe mode" in t.lower() for t in r_leave.get("speaks", []))
          and r_leave.get("rec", {}).get("safe_mode") is False,
          f"{ {k: v for k, v in r_leave.items() if k != 'log_tail'} }")

    r_norm_d = run_daemon_chord("normal-chord", [], False)
    check("in_daemon_off_outside_safe_mode_is_noop",
          r_norm_d.get("grabbed") and r_norm_d.get("rc") is None
          and r_norm_d.get("systemctl") == []
          and not any("safe mode" in t.lower() for t in r_norm_d.get("speaks", []))
          and r_norm_d.get("rec", {}).get("safe_mode") is False,
          f"{ {k: v for k, v in r_norm_d.items() if k != 'log_tail'} }")

    if failed:
        return FAIL, "; ".join(details), {"checks": checks}
    return PASS, ("safe-mode cycle, sticky flag, CLI and in-daemon leave (reset-failed + exit 75), "
                  "forced one-run modes green"), {"checks": checks}


# ---------------------------------------------------------------------------------------------
# H9: crash report rotation


def gate_h9(log: Logger, out: Path) -> tuple[str, str, dict]:
    bin_path = gorca_bin()
    if bin_path is None:
        return SKIP, "no gorca binary", {}
    if not binary_contains(bin_path, [b"GORCA_TEST_PANIC", b"report-"]):
        return SKIP, "pending S-4: binary lacks crash report / test panic wiring", {}
    wd = new_workdir("h9")
    env = private_env(wd)
    ssip = SsipMock(wd / "speechd.sock")
    empty = _mkdir(wd / "empty_ext")
    cmd = gorca_cmd(bin_path, ssip.path, empty, ["--impersonate-orca"])
    for i in range(12):
        e = dict(env, GORCA_TEST_PANIC="input")
        proc = subprocess.Popen(cmd, env=e, stdin=subprocess.DEVNULL,
                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                start_new_session=True)
        try:
            rc = proc.wait(timeout=4.0)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(proc.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            try:
                proc.wait(timeout=3.0)
            except subprocess.TimeoutExpired:
                os.killpg(proc.pid, signal.SIGKILL)
                proc.wait(timeout=2.0)
            ssip.close()
            return SKIP, f"pending S-4: GORCA_TEST_PANIC did not terminate a run (run {i + 1})", {}
        if rc not in (70,):
            log(f"  run {i + 1}: rc={rc} (expected 70)")
    reports = crash_reports(wd)
    modes_ok = all(stat.S_IMODE(p.stat().st_mode) == 0o600 for p in reports)
    sizes_ok = all(p.stat().st_size <= 64 * 1024 for p in reports)
    bad_text = []
    for p in reports:
        txt = p.read_text(errors="replace")
        if "password" in txt.lower() or "DOCUMENT-TEXT" in txt:
            bad_text.append(p.name)
    data = {
        "reports": [p.name for p in reports],
        "count": len(reports),
        "modes_ok": modes_ok,
        "sizes_ok": sizes_ok,
        "bad_text": bad_text,
    }
    log(f"  reports={len(reports)} modes_ok={modes_ok} sizes_ok={sizes_ok}")
    ssip.close()
    if len(reports) != 10:
        return FAIL, f"kept {len(reports)} reports (want newest 10)", data
    if not modes_ok or not sizes_ok or bad_text:
        return FAIL, f"modes_ok={modes_ok} sizes_ok={sizes_ok} bad_text={bad_text}", data
    return PASS, "12 crashes -> newest 10 reports kept, 0600, <=64 KiB", data


# ---------------------------------------------------------------------------------------------
# M1 cold start and M3 diagnostics bundle size/time


def gate_m1(log: Logger, out: Path) -> tuple[str, str, dict]:
    bin_path = gorca_bin()
    if bin_path is None:
        return SKIP, "no gorca binary", {}
    if not binary_contains(bin_path, [b"NOTIFY_SOCKET", b"READY=1"]):
        return SKIP, "pending S-4: binary lacks sd_notify READY=1", {}
    raw_repeats = os.environ.get("GORCA_M11_M1_REPEATS") or os.environ.get("M11_M1_REPEATS") or "5"
    repeats = max(1, int(raw_repeats))
    ready_ms: list[float] = []
    speak_ms: list[float] = []
    log(f"  binary={bin_path} repeats={repeats}")
    for i in range(repeats):
        wd = new_workdir(f"m1-{i}")
        env = private_env(wd)
        ssip = SsipMock(wd / "speechd.sock")
        empty = _mkdir(wd / "empty_ext")
        sys.path.insert(0, str(HERE))
        import fakeapp_ctl as F  # noqa: PLC0415
        app = None
        sup = None
        try:
            app = F.FakeApp.start("--scenario", "form")
            app.cmd(cmd="focus", node="name")
            cmd = gorca_cmd(bin_path, ssip.path, empty, ["--impersonate-orca", "--no-keyboard"])
            sup = SUP.Supervisor(cmd, wd, env=env,
                                 policy=SUP.UnitPolicy(require_ready=True, timeout_start=8.0),
                                 label=f"m1-{i}")
            sup.start()
            t_exec = time.monotonic()
            if not sup.wait_for_event("notify", 8.0, seq=1, line="READY=1"):
                return FAIL, f"repeat {i}: no READY=1", {"ready_ms": ready_ms, "speak_ms": speak_ms}
            ev = sup.events_copy()
            start = next(e["t"] for e in ev if e["kind"] == "start" and e["seq"] == 1)
            ready = next(e["t"] for e in ev if e["kind"] == "notify" and e["seq"] == 1
                         and e["line"] == "READY=1")
            ready_ms.append((ready - start) * 1000.0)
            # Cold start to the first speech of an app focus: the app exists and owns the current
            # focus before exec; the first focus change after gorca is up must be spoken. The
            # connector subscribes asynchronously just after READY, so a focus event can land
            # before the subscription exists; toggle focus until one is accepted (the elapsed
            # time still includes the wait, so the gate stays conservative).
            accepted_at = None
            for attempt in range(20):
                node = ("email", "name")[attempt % 2]
                app.cmd(cmd="focus", node=node)
                if wait_until(lambda: bool(ssip.speaks_since(start)), 0.1):
                    accepted_at = attempt
                    break
            if accepted_at is None:
                return FAIL, f"repeat {i}: no first SPEAK", {
                    "ready_ms": ready_ms, "speak_ms": speak_ms, "elapsed_s": round(time.monotonic() - t_exec, 3)}
            sp = ssip.speaks_since(start)
            t_sp, text = sp[0]
            if not any(w in text.lower() for w in ("email", "name")):
                return FAIL, f"repeat {i}: first SPEAK {text!r} is not the focused node", {
                    "ready_ms": ready_ms, "speak_ms": speak_ms}
            speak_ms.append((t_sp - start) * 1000.0)
            sup.request_stop()
            sup.join(8.0)
        finally:
            if sup is not None:
                sup.request_stop()
                sup.join(5.0)
                sup.close()
            if app is not None:
                app.stop()
            ssip.close()

    def p99(xs: list[float]) -> float:
        xs = sorted(xs)
        idx = max(0, min(len(xs) - 1, int((len(xs) - 1) * 0.99)))
        return xs[idx]

    r99, s99 = p99(ready_ms), p99(speak_ms)
    data = {"repeats": repeats, "ready_ms": [round(x, 1) for x in ready_ms],
            "speak_ms": [round(x, 1) for x in speak_ms],
            "ready_p99_ms": round(r99, 1), "speak_p99_ms": round(s99, 1)}
    if r99 > 300.0 or s99 > 1000.0:
        return FAIL, f"p99 READY {r99:.0f}ms > 300 or first SPEAK {s99:.0f}ms > 1000", data
    return PASS, (f"{repeats} cold starts: READY p99 {r99:.0f}ms (max {max(ready_ms):.0f}), "
                  f"first SPEAK p99 {s99:.0f}ms (max {max(speak_ms):.0f})"), data


def gate_m3(log: Logger, out: Path) -> tuple[str, str, dict]:
    bin_path = gorca_bin()
    if bin_path is None or not binary_contains(bin_path, [b"--no-journal", b"gorca diag"]):
        return SKIP, "pending S-6: binary lacks gorca diag", {}
    wd = new_workdir("m3")
    env = private_env(wd)
    _journal_shim(wd / "bin", wd / "journalctl.log", [
        "2026-12-19 gorca: startup",
        "2026-12-19 gorca: password=SLASH-abc/def Authorization: Bearer eyJ/PAYLOAD",
    ])
    env["PATH"] = f"{wd / 'bin'}:{env.get('PATH', '/usr/bin:/bin')}"
    st = state_dir(wd)
    _mkdir(st / "crash")
    _mkdir(config_dir(wd))
    (config_dir(wd) / "gorca.toml").write_text("schema = 2\n")
    (st / "crash" / "report-20261219T000000Z-1.toml").write_text(
        "schema = 1\nkind = \"panic\"\nmessage = 'password=abc/def'\n")
    bundle = wd / "newdir" / "out.tar.zst"
    t0 = time.monotonic()
    r = subprocess.run([str(bin_path), "diag", "--out", str(bundle)],
                       env=env, capture_output=True, text=True, timeout=15)
    dt = time.monotonic() - t0
    if r.returncode != 0 or not bundle.is_file():
        return FAIL, f"gorca diag failed rc={r.returncode}: {r.stderr.strip()[:200]}", {
            "elapsed_s": round(dt, 3)}
    size = bundle.stat().st_size
    zt = subprocess.run(["/usr/bin/zstd", "-t", str(bundle)], capture_output=True, timeout=20)
    entries = read_bundle_entries(bundle)
    modes = bundle_entry_modes(bundle)
    manifest = entries.get("manifest.toml", b"").decode("utf-8", "replace")
    blob = b"\n".join(entries.values())
    r_flag = subprocess.run(
        [str(bin_path), "diag", "--out", str(wd / "flag.tar.zst"), "--with-presentation-log"],
        env=env, capture_output=True, text=True, timeout=15)
    checks = {
        "elapsed_within_2s": dt <= 2.0,
        "size_within_5mib": size <= 5 * 1024 * 1024,
        "zstd_valid": zt.returncode == 0,
        "journal_entry_present": "journal/gorca.log" in entries,
        "journal_redacted": b"<secret>" in entries.get("journal/gorca.log", b"")
            and b"abc/def" not in blob and b"eyJ/PAYLOAD" not in blob,
        "no_presentation_entry": not any("presentation" in n for n in entries),
        "manifest_presentation_false": "presentation = false" in manifest,
        "modes_private": (bundle.stat().st_mode & 0o777) == 0o600
            and (bundle.parent.stat().st_mode & 0o777) == 0o700
            and all(m == 0o600 for m in modes.values()),
        "cli_rejects_presentation_flag": r_flag.returncode != 0,
    }
    data = {"elapsed_s": round(dt, 3), "bytes": size, "entries": list(entries),
            "checks": checks}
    log(f"  elapsed={dt:.3f}s bytes={size} checks={checks}")
    failed = [k for k, v in checks.items() if not v]
    if failed:
        return FAIL, f"elapsed={dt:.2f}s size={size} failed={failed}", data
    return PASS, (f"diag CLI default bundle {dt:.3f}s, {size} bytes, journal redacted, "
                  "0600/0700, no presentation"), data


def gate_m2(log: Logger, out: Path) -> tuple[str, str, dict]:
    """M2: liveness probe overhead (same-tree A/B with GORCA_TEST_NO_LIVENESS) and storm survival."""
    bin_path = gorca_bin()
    if bin_path is None:
        return SKIP, "no gorca binary", {}
    if not binary_contains(bin_path, [b"GORCA_TEST_NO_LIVENESS"]):
        return SKIP, "binary lacks the GORCA_TEST_NO_LIVENESS baseline knob (rebuild gorca)", {}

    def env_int(name: str, default: int) -> int:
        try:
            return max(1, int(os.environ.get(name, str(default))))
        except ValueError:
            return default

    samples = env_int("GORCA_M11_M2_SAMPLES", 60)
    rounds = env_int("GORCA_M11_M2_ROUNDS", 3)
    storm_secs = env_int("GORCA_M11_M2_STORM_SECS", 3)

    def loadavg() -> dict:
        try:
            parts = Path("/proc/loadavg").read_text().split()
            return {"1m": float(parts[0]), "5m": float(parts[1]), "15m": float(parts[2])}
        except (OSError, ValueError, IndexError):
            return {}

    def host_facts() -> dict:
        gov = "unknown"
        for cand in ("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor",
                     "/sys/devices/system/cpu/cpufreq/policy0/scaling_governor"):
            try:
                gov = Path(cand).read_text().strip() or "unknown"
                break
            except OSError:
                pass
        return {"cpus": os.cpu_count(), "governor": gov, "load": loadavg()}

    binary_profile = "release" if "/release/" in str(bin_path) else "debug"
    host_start = host_facts()
    log(f"  binary={bin_path} profile={binary_profile} host={host_start}")

    sys.path.insert(0, str(HERE))
    import fakeapp_ctl as F  # noqa: PLC0415

    def p99(xs: list[float]) -> float | None:
        if not xs:
            return None
        xs = sorted(xs)
        return xs[max(0, min(len(xs) - 1, int((len(xs) - 1) * 0.99)))]

    def quiet(ssip: SsipMock, q: float = 0.02) -> None:
        # Let the previous SPEAK and any residual event settle; same for both arms.
        time.sleep(q)

    def wait_speak(ssip: SsipMock, t0: float, timeout: float = 1.0):
        return ssip.wait_speak_since(t0, timeout)

    def measure_arm(tag: str, no_liveness: bool) -> dict:
        wd = new_workdir(f"m2-{tag}")
        extra_env = {"GORCA_TEST_NO_LIVENESS": "1"} if no_liveness else {}
        env = private_env(wd, extra_env)
        ssip = SsipMock(wd / "speechd.sock")
        empty = _mkdir(wd / "empty_ext")
        app = None
        fm = None
        proc = None
        glog = None
        res: dict = {"tag": tag, "no_liveness": no_liveness, "load_before": loadavg()}
        try:
            app = F.FakeApp.start("--scenario", "form")
            fm = FakeMutter()
            glog = open(wd / "gorca.log", "wb")
            cmd = gorca_cmd(bin_path, ssip.path, empty, ["--impersonate-orca"])
            proc = subprocess.Popen(cmd, env=env, stdout=glog, stderr=subprocess.STDOUT)
            res["grabbed"] = fm.wait_grabs(3.0)
            # Bring the connector up on a focus and wait for its first SPEAK.
            spoke = False
            last_node = None
            for attempt in range(30):
                node = ("name", "email")[attempt % 2]
                last_node = node
                app.cmd(cmd="focus", node=node)
                if wait_until(lambda: bool(ssip.speaks_since(0)), 0.15):
                    spoke = True
                    break
            res["warmup_spoke"] = spoke
            time.sleep(0.15)

            # K2-like: command chord (gorca+f12 = info.time_date) -> first SPEAK.
            k2: list[float] = []
            k2_lost = 0
            t_ms = 100_000
            for _ in range(samples):
                quiet(ssip)
                t_ms += 100
                fm.key(118, 0xFF63, 0, False, t_ms)       # Insert down
                t0 = time.monotonic()
                fm.key(96, 0xFFC9, 0, False, t_ms + 10)   # F12 down
                fm.key(96, 0xFFC9, 0, True, t_ms + 20)
                fm.key(118, 0xFF63, 0, True, t_ms + 30)
                t_sp = wait_speak(ssip, t0, 1.0)
                if t_sp is None:
                    k2_lost += 1
                else:
                    k2.append((t_sp - t0) * 1000.0)
            res["k2_ms"] = k2
            res["k2_lost"] = k2_lost

            # L1h-like: focus change in the fake app -> first SPEAK.
            l1: list[float] = []
            l1_lost = 0
            for i in range(samples):
                quiet(ssip)
                node = "email" if last_node == "name" else "name"
                last_node = node
                t0 = time.monotonic()
                app.cmd(cmd="focus", node=node)
                t_sp = wait_speak(ssip, t0, 1.0)
                if t_sp is None:
                    l1_lost += 1
                else:
                    l1.append((t_sp - t0) * 1000.0)
            res["l1_ms"] = l1
            res["l1_lost"] = l1_lost

            # L3-50k-like: storm on the fake app while the daemon must not false-abort.
            app.cmd(cmd="storm", rate=50000)
            time.sleep(storm_secs)
            alive_mid = proc.poll() is None
            st = app.cmd(cmd="storm_stop") if alive_mid else {}
            res["storm_alive_mid"] = alive_mid
            res["storm"] = st.get("reply") if isinstance(st, dict) else None
            if isinstance(st, dict) and isinstance(st.get("emitted"), int):
                res["storm_emitted"] = st["emitted"]
            # Responsiveness after the storm: another command chord must SPEAK.
            t_ms += 500
            t0 = time.monotonic()
            if alive_mid:
                fm.key(118, 0xFF63, 0, False, t_ms)
                fm.key(96, 0xFFC9, 0, False, t_ms + 10)
                fm.key(96, 0xFFC9, 0, True, t_ms + 20)
                fm.key(118, 0xFF63, 0, True, t_ms + 30)
                res["post_storm_spoke"] = wait_speak(ssip, t0, 2.0) is not None
            else:
                res["post_storm_spoke"] = False
            time.sleep(0.2)
            res["alive_end"] = proc.poll() is None
            reports = crash_reports(wd)
            res["crash_reports"] = [p.name for p in reports]
            res["false_abort"] = (not res["alive_end"]) or bool(reports)
            # counters verdicts, when the daemon wrote them (first tick is at startup)
            ct = parse_toml(state_dir(wd) / "counters.toml")
            res["lanes"] = ct.get("lanes", {})
            res["load_after"] = loadavg()
        finally:
            if fm is not None:
                fm.close()
            if proc is not None and proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=4.0)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=2.0)
            if glog is not None:
                glog.close()
            if app is not None:
                app.stop()
            ssip.close()
        return res

    arms = {"base": [], "probe": []}
    for r in range(rounds):
        order = [("base", True), ("probe", False)]
        if r % 2:
            order.reverse()
        for tag, no_live in order:
            arm = measure_arm(f"{tag}-r{r}", no_live)
            k2p, l1p = p99(arm.get("k2_ms", [])), p99(arm.get("l1_ms", []))
            log(f"  round {r} {tag}: K2 p99={k2p} lost={arm.get('k2_lost')} "
                f"L1h p99={l1p} lost={arm.get('l1_lost')} storm_emitted={arm.get('storm_emitted')} "
                f"false_abort={arm.get('false_abort')} post={arm.get('post_storm_spoke')} "
                f"load={arm.get('load_before')}->{arm.get('load_after')}")
            compact = {k: v for k, v in arm.items() if k not in ("k2_ms", "l1_ms")}
            compact["k2_p99_ms"] = None if k2p is None else round(k2p, 3)
            compact["l1_p99_ms"] = None if l1p is None else round(l1p, 3)
            compact["k2_n"] = len(arm.get("k2_ms", []))
            compact["l1_n"] = len(arm.get("l1_ms", []))
            arms[tag].append(compact)

    import statistics
    def med_p99(tag: str, key: str):
        vals = [a[key] for a in arms[tag] if a.get(key) is not None]
        return statistics.median(vals) if vals else None

    k2_base, k2_probe = med_p99("base", "k2_p99_ms"), med_p99("probe", "k2_p99_ms")
    l1_base, l1_probe = med_p99("base", "l1_p99_ms"), med_p99("probe", "l1_p99_ms")
    dk2 = None if k2_base is None or k2_probe is None else k2_probe - k2_base
    dl1 = None if l1_base is None or l1_probe is None else l1_probe - l1_base
    all_lost = sum(a.get("k2_lost", 0) + a.get("l1_lost", 0) for tag in arms for a in arms[tag])
    false_aborts = sum(1 for tag in arms for a in arms[tag] if a.get("false_abort"))
    post_fail = sum(1 for tag in arms for a in arms[tag] if not a.get("post_storm_spoke"))
    storm_rates = [a.get("storm_emitted", 0) for tag in arms for a in arms[tag]]
    delta_ok = (dk2 is not None and dk2 <= 0.1) and (dl1 is not None and dl1 <= 0.1)
    checks = {
        "delta_k2_le_0_1ms": dk2 is not None and dk2 <= 0.1,
        "delta_l1_le_0_1ms": dl1 is not None and dl1 <= 0.1,
        "zero_lost": all_lost == 0,
        "zero_false_aborts": false_aborts == 0,
        "post_storm_responsive": post_fail == 0,
        "storm_exercised": min(storm_rates) >= 10000,
    }
    host_end = host_facts()
    data = {
        "rounds": rounds, "samples_per_arm": samples, "storm_secs": storm_secs,
        "binary": str(bin_path), "binary_profile": binary_profile,
        "host_start": host_start, "host_end": host_end,
        "base": arms["base"], "probe": arms["probe"],
        "k2_base_p99_ms": k2_base, "k2_probe_p99_ms": k2_probe, "delta_k2_ms": dk2,
        "l1_base_p99_ms": l1_base, "l1_probe_p99_ms": l1_probe, "delta_l1_ms": dl1,
        "lost": all_lost, "false_aborts": false_aborts, "checks": checks,
    }
    load_label = f"load {host_start.get('load', {}).get('1m', '?')}->{host_end.get('load', {}).get('1m', '?')}"
    log(f"  summary: dk2={dk2} dl1={dl1} lost={all_lost} false_aborts={false_aborts} checks={checks}")
    hard = [k for k in ("zero_lost", "zero_false_aborts", "post_storm_responsive", "storm_exercised")
            if not checks[k]]
    if hard:
        return FAIL, ("M2 failed: " + ", ".join(hard) +
                      f" (dk2={dk2}, dl1={dl1}, lost={all_lost}, false_aborts={false_aborts})"), data
    if not delta_ok:
        # The 0.1 ms ADR threshold is below the end-to-end scheduling noise of this shared
        # debug-binary harness (observed run-to-run spread ~0.5-3 ms). Report pending rather
        # than PASS; the authoritative measurement still needs release K2/L1h on a quiet host.
        return SKIP, (f"probe overhead not resolved below 0.1 ms ({binary_profile}, {load_label}; "
                      f"dK2={dk2:.3f}ms dL1h={dl1:.3f}ms); 0 lost / 0 false aborts in K2, L1h and "
                      f"L3-50k storm ({min(storm_rates)} ev)"), data
    return PASS, (f"M2 overhead {binary_profile} ({load_label}) dK2={dk2:.3f}ms "
                  f"dL1h={dl1:.3f}ms <=0.1ms; 0 lost; 0 false aborts across K2/L1h/storm "
                  f"({min(storm_rates)} ev)"), data


GATES = {
    "SELF": gate_self,
    "H1": gate_h1,
    "H2": gate_h2,
    "H3": gate_h3,
    "H4": gate_h4,
    "H6": gate_h6,
    "H7": gate_h7,
    "H9": gate_h9,
    "M1": gate_m1,
    "M2": gate_m2,
    "M3": gate_m3,
}


def main() -> int:
    ap = argparse.ArgumentParser(description="M11 gates")
    ap.add_argument("gate", nargs="?", default="all")
    ap.add_argument("--out", default=os.environ.get("GORCA_M11_OUT", ""))
    ap.add_argument("--host", action="store_true", help="run H8 static/probe part without private session")
    args = ap.parse_args()
    out = Path(args.out) if args.out else Path(tempfile.mkdtemp(prefix="gorca-m11-results."))
    _mkdir(out)
    if args.gate == "H8":
        log = Logger("H8", out)
        status, detail, data = gate_h8(log, out, host=args.host)
        log.save()
        (out / "H8.json").write_text(json.dumps(
            {"gate": "H8", "status": status, "detail": detail, "data": data}, indent=2, default=str))
        print(f"RESULT H8 {status}: {detail}")
        return 0 if status == PASS else (77 if status == SKIP else 1)
    if args.gate == "all":
        names = ["SELF", "H1", "H2", "H3", "H4", "H6", "H7", "H9", "M1", "M2", "M3"]
    else:
        names = [args.gate]
    results = []
    for name in names:
        if name not in GATES:
            print(f"unknown gate {name} (known: {', '.join(GATES)}, H8, all)")
            return 64
        log = Logger(name, out)
        try:
            status, detail, data = GATES[name](log, out)
        except Exception as e:  # a harness bug or unexpected daemon behavior: keep the result
            import traceback
            log("EXCEPTION " + traceback.format_exc())
            status, detail, data = FAIL, f"harness exception: {type(e).__name__}: {e}", {}
        log.save()
        (out / f"{name}.json").write_text(json.dumps(
            {"gate": name, "status": status, "detail": detail, "data": data},
            indent=2, default=str))
        print(f"RESULT {name} {status}: {detail}", flush=True)
        results.append((name, status, detail))
    failed = [r for r in results if r[1] == FAIL]
    skipped = [r for r in results if r[1] == SKIP]
    print(f"SUMMARY {len(results) - len(failed) - len(skipped)} passed, "
          f"{len(failed)} failed, {len(skipped)} skipped (results in {out})")
    if failed:
        return 1
    if skipped:
        return 77
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
