#!/usr/bin/env python3
"""M11 supervisor emulator: the unit policy of contrib/systemd/gorca.service for private tests.

Models the subset of systemd that M11 depends on, verified against systemd 257 on the dev host
(see docs/platform/supervision.md and docs/reports/2026-12-19-lpe-m11-s7-install.md):

  * Restart=on-failure, RestartMode=direct (restarts skip the failed state, so OnFailure= runs
    only when the unit finally fails: start limit hit or RestartPreventExitStatus);
  * RestartSec, SuccessExitStatus, RestartForceExitStatus, RestartPreventExitStatus=SIGKILL;
  * StartLimitIntervalSec / StartLimitBurst (every start counts, including a restart forced by
    exit 75; `systemctl --user reset-failed <unit>` clears the counter);
  * Type=notify: NOTIFY_SOCKET datagram capture (READY=1, WATCHDOG=1, STOPPING=1, STATUS=...),
    TimeoutStartSec, WatchdogSec (on timeout the emulator sends SIGABRT like systemd);
  * OnFailure=: a fallback command started once when the unit fails, left running until stop;
  * an explicit stop (request_stop) sends SIGTERM to the unit's process group, waits
    TimeoutStopSec, SIGKILLs, and never restarts or triggers OnFailure;
  * a PATH shim for `systemctl --user ...`: `reset-failed` clears the start-limit counter, all
    calls are logged and visible in the event stream.

All processes are spawned in their own session/process group; only those recorded pids/pgids
are ever signalled. Runs inside tools/private-session.sh only (the module itself stays importable
for unit tests, `Supervisor.run` refuses a non-private environment).
"""

from __future__ import annotations

import dataclasses
import json
import os
import shutil
import signal
import socket
import subprocess
import threading
import time
from pathlib import Path
from typing import Callable, Optional

PRIVATE_MARKER = "GORCA_PRIVATE_SESSION"


def require_private_session() -> None:
    if os.environ.get(PRIVATE_MARKER) != "1":
        raise RuntimeError(
            "supervisor: refusing to run outside tools/private-session.sh (GORCA_PRIVATE_SESSION != 1)"
        )


@dataclasses.dataclass
class UnitPolicy:
    """The unit properties the emulator understands (ADR-0013 section 2.1)."""

    restart_on_failure: bool = True
    restart_sec: float = 0.2
    start_limit_interval: float = 60.0
    start_limit_burst: int = 3
    success_exit_statuses: frozenset = frozenset({0, 75})
    restart_force_exit_statuses: frozenset = frozenset({75})
    restart_prevent_sigkill: bool = True
    timeout_start: float = 10.0
    timeout_stop: float = 5.0
    watchdog_sec: Optional[float] = None
    require_ready: bool = False
    on_failure: Optional[list] = None


class NotifyReceiver:
    """Bound Unix datagram socket for NOTIFY_SOCKET; records every line with a timestamp."""

    def __init__(self, path: Path):
        self.path = Path(path)
        self.lines: list[dict] = []
        self.lock = threading.Lock()
        self._stop = False
        try:
            self.path.unlink()
        except FileNotFoundError:
            pass
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
        self.sock.bind(str(self.path))
        self.sock.settimeout(0.05)
        self.thread = threading.Thread(target=self._loop, daemon=True, name="notify-recv")
        self.thread.start()

    def _loop(self) -> None:
        while not self._stop:
            try:
                data = self.sock.recv(65536)
            except socket.timeout:
                continue
            except OSError:
                return
            now = time.monotonic()
            for line in data.decode("utf-8", "replace").splitlines():
                line = line.strip()
                if not line:
                    continue
                with self.lock:
                    self.lines.append({"t": now, "line": line})

    def snapshot(self, since: float = 0.0) -> list[dict]:
        with self.lock:
            return [dict(e) for e in self.lines if e["t"] >= since]

    def len_lines(self) -> int:
        with self.lock:
            return len(self.lines)

    def lines_from(self, index: int) -> list[dict]:
        with self.lock:
            return [dict(e) for e in self.lines[index:]]

    def close(self) -> None:
        self._stop = True
        try:
            self.sock.close()
        except OSError:
            pass
        self.thread.join(timeout=1.0)
        try:
            self.path.unlink()
        except FileNotFoundError:
            pass


def _make_systemctl_shim(bin_dir: Path, log_path: Path, reset_path: Path) -> Path:
    bin_dir.mkdir(parents=True, exist_ok=True)
    shim = bin_dir / "systemctl"
    shim.write_text(
        "#!/bin/sh\n"
        'printf "%s %s\\n" "$(date +%s.%N)" "$*" >> "' + str(log_path) + '"\n'
        'case " $* " in\n'
        '  *" reset-failed "*) : > "' + str(reset_path) + '" ;;\n'
        'esac\n'
        'case " $* " in\n'
        '  *" is-active "*) case " $* " in *" --quiet "*) exit 0;; esac; echo active; exit 0;;\n'
        'esac\n'
        "exit 0\n",
        encoding="utf-8",
    )
    shim.chmod(0o755)
    return shim


class Supervisor:
    """Runs one unit (command + restart policy + optional OnFailure fallback) on a thread."""

    def __init__(
        self,
        command: list[str],
        workdir: Path,
        env: Optional[dict] = None,
        policy: Optional[UnitPolicy] = None,
        label: str = "gorca",
        unit_name: str = "gorca.service",
    ):
        require_private_session()
        self.command = list(command)
        self.workdir = Path(workdir)
        self.workdir.mkdir(parents=True, exist_ok=True)
        self.policy = policy or UnitPolicy()
        self.label = label
        self.unit_name = unit_name
        self.env = dict(os.environ if env is None else env)
        self.bin_dir = self.workdir / "bin"
        self.systemctl_log = self.workdir / "systemctl.log"
        self.reset_path = self.workdir / "reset-failed.request"
        self.systemctl_log.write_text("", encoding="utf-8")
        _make_systemctl_shim(self.bin_dir, self.systemctl_log, self.reset_path)
        path = self.env.get("PATH", "/usr/local/bin:/usr/bin:/bin")
        self.env["PATH"] = f"{self.bin_dir}:{path}"

        self.notify = NotifyReceiver(self.workdir / "notify.sock")
        self.env["NOTIFY_SOCKET"] = str(self.notify.path)
        if self.policy.watchdog_sec is not None:
            self.env["WATCHDOG_USEC"] = str(int(self.policy.watchdog_sec * 1_000_000))
            self.env.pop("WATCHDOG_PID", None)

        self._lock = threading.Lock()
        self.events: list[dict] = []
        self._starts: list[float] = []
        self._seq = 0
        self._proc: Optional[subprocess.Popen] = None
        self._fallback_proc: Optional[subprocess.Popen] = None
        self._stop = threading.Event()
        self._thread: Optional[threading.Thread] = None
        self.state = "idle"  # idle|running|restarting|inactive|failed|fallback|stopped
        self.fallback_started = False
        self.fallback_pid: Optional[int] = None
        self.exit_records: list[dict] = []
        self.start_env: dict[int, dict] = {}
        self._notify_seen = 0
        self._systemctl_seen = 0

    # -- event helpers -----------------------------------------------------------------------
    def _event(self, kind: str, **kw) -> dict:
        rec = {"t": time.monotonic(), "kind": kind, **kw}
        with self._lock:
            self.events.append(rec)
        return rec

    def events_copy(self) -> list[dict]:
        with self._lock:
            return [dict(e) for e in self.events]

    def start_count(self) -> int:
        with self._lock:
            return self._seq

    def current_pid(self) -> Optional[int]:
        with self._lock:
            return self._proc.pid if self._proc is not None and self._proc.poll() is None else None

    def is_alive(self) -> bool:
        return self._thread is not None and self._thread.is_alive()

    # -- control -----------------------------------------------------------------------------
    def start(self) -> "Supervisor":
        self._thread = threading.Thread(target=self._run, name=f"supervisor-{self.label}", daemon=True)
        self._thread.start()
        return self

    def wait_until(self, predicate: Callable[[], bool], timeout: float) -> bool:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if predicate():
                return True
            time.sleep(0.02)
        return predicate()

    def wait_for_event(self, kind: str, timeout: float, **match) -> bool:
        def ok() -> bool:
            for e in self.events_copy():
                if e["kind"] == kind and all(e.get(k) == v for k, v in match.items()):
                    return True
            return False

        return self.wait_until(ok, timeout)

    def signal_current(self, sig: int) -> bool:
        with self._lock:
            pid = self._proc.pid if self._proc is not None and self._proc.poll() is None else None
        if pid is None:
            return False
        try:
            os.kill(pid, sig)
            return True
        except ProcessLookupError:
            return False

    def request_stop(self) -> None:
        self._stop.set()

    def join(self, timeout: float = 10.0) -> None:
        if self._thread is not None:
            self._thread.join(timeout)

    def close(self) -> None:
        self.request_stop()
        self.join(timeout=8.0)
        self.notify.close()

    # -- internals ---------------------------------------------------------------------------
    def _read_incremental(self) -> None:
        # systemctl shim calls
        try:
            text = self.systemctl_log.read_text(encoding="utf-8", errors="replace")
        except OSError:
            text = ""
        lines = text.splitlines()
        for line in lines[self._systemctl_seen:]:
            self._event("systemctl", line=line)
        self._systemctl_seen = len(lines)
        if self.reset_path.exists():
            try:
                self.reset_path.unlink()
            except OSError:
                pass
            with self._lock:
                dropped = len(self._starts)
                self._starts.clear()
            self._event("reset-failed", dropped=dropped)

    def _reset_starts(self) -> None:
        with self._lock:
            self._starts.clear()

    def reset_failed(self) -> None:
        """Equivalent of `systemctl --user reset-failed <unit>`: clears the start-limit counter."""
        self._reset_starts()
        self._event("reset-failed", dropped=0)

    def _spawn(self, argv: list[str], log_name: str, env: Optional[dict] = None) -> tuple[subprocess.Popen, Optional[object]]:
        logf = open(self.workdir / log_name, "ab")
        proc = subprocess.Popen(
            argv,
            env=self.env if env is None else env,
            stdin=subprocess.DEVNULL,
            stdout=logf,
            stderr=subprocess.STDOUT,
            start_new_session=True,
            cwd=str(self.workdir),
        )
        return proc, logf

    @staticmethod
    def _terminate_group(pid: int, proc: subprocess.Popen, timeout: float) -> Optional[int]:
        try:
            os.killpg(pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if proc.poll() is not None:
                return proc.returncode
            time.sleep(0.02)
        try:
            os.killpg(pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        try:
            return proc.wait(timeout=2.0)
        except subprocess.TimeoutExpired:
            return None

    def _run_fallback(self) -> None:
        cmd = self.policy.on_failure
        if not cmd:
            return
        self.fallback_started = True
        self._event("fallback-start", argv=list(cmd))
        proc, logf = self._spawn(list(cmd), f"fallback.log")
        with self._lock:
            self._fallback_proc = proc
        self.fallback_pid = proc.pid
        self.state = "fallback"
        self._event("fallback-pid", pid=proc.pid)
        try:
            while not self._stop.is_set() and proc.poll() is None:
                self._read_incremental()
                time.sleep(0.02)
            if self._stop.is_set() and proc.poll() is None:
                rc = self._terminate_group(proc.pid, proc, self.policy.timeout_stop)
                self._event("fallback-stopped", rc=rc)
            else:
                self._event("fallback-exit", rc=proc.returncode)
        finally:
            if logf is not None:
                try:
                    logf.close()
                except OSError:
                    pass

    def _run(self) -> None:
        policy = self.policy
        try:
            while not self._stop.is_set():
                now = time.monotonic()
                with self._lock:
                    self._starts = [t for t in self._starts if now - t < policy.start_limit_interval]
                    limit_hit = len(self._starts) >= policy.start_limit_burst
                if limit_hit:
                    self.state = "failed"
                    self._event("start-limit-hit", starts=len(self._starts))
                    self._run_fallback()
                    self.state = "stopped" if self._stop.is_set() else "failed"
                    return
                with self._lock:
                    self._seq += 1
                    seq = self._seq
                    self._starts.append(time.monotonic())
                notify_base = self.notify.len_lines()
                self.state = "running"
                self._event("start", seq=seq, argv=self.command)
                start_env = dict(self.env)
                start_env.update(self.start_env.get(seq, {}))
                proc, logf = self._spawn(self.command, f"{self.label}-{seq}.log", env=start_env)
                with self._lock:
                    self._proc = proc
                self._event("pid", seq=seq, pid=proc.pid)
                ready_at: Optional[float] = None
                last_watchdog: Optional[float] = None
                start_at = time.monotonic()
                stop_sent = False
                watchdog_fired = False
                forced_failure = False

                while True:
                    rc = proc.poll()
                    self._read_incremental()
                    now = time.monotonic()
                    # Process notifications from this start only.
                    for entry in self.notify.lines_from(notify_base):
                        if entry["line"] == "READY=1":
                            if ready_at is None:
                                ready_at = entry["t"]
                            last_watchdog = entry["t"]
                        elif entry["line"] == "WATCHDOG=1":
                            if ready_at is None:
                                ready_at = entry["t"]
                            last_watchdog = entry["t"]
                        self._event("notify", seq=seq, line=entry["line"])
                    notify_base = self.notify.len_lines()
                    if not stop_sent and self._stop.is_set():
                        stop_sent = True
                        self._event("stop-signal", seq=seq)
                        try:
                            os.killpg(proc.pid, signal.SIGTERM)
                        except ProcessLookupError:
                            pass
                        stop_deadline = time.monotonic() + policy.timeout_stop
                    if stop_sent and time.monotonic() > stop_deadline and rc is None:
                        self._event("stop-sigkill", seq=seq)
                        try:
                            os.killpg(proc.pid, signal.SIGKILL)
                        except ProcessLookupError:
                            pass
                    if rc is None and not stop_sent:
                        if policy.require_ready and ready_at is None and now - start_at > policy.timeout_start:
                            forced_failure = True
                            self._event("start-timeout", seq=seq)
                            try:
                                os.killpg(proc.pid, signal.SIGTERM)
                            except ProcessLookupError:
                                pass
                            try:
                                rc = proc.wait(timeout=1.0)
                            except subprocess.TimeoutExpired:
                                os.killpg(proc.pid, signal.SIGKILL)
                                rc = proc.wait()
                            break
                        if (
                            policy.watchdog_sec is not None
                            and ready_at is not None
                            and last_watchdog is not None
                            and now - last_watchdog > policy.watchdog_sec
                        ):
                            watchdog_fired = True
                            forced_failure = True
                            self._event("watchdog-timeout", seq=seq)
                            try:
                                os.kill(proc.pid, signal.SIGABRT)
                            except ProcessLookupError:
                                pass
                            try:
                                rc = proc.wait(timeout=1.0)
                            except subprocess.TimeoutExpired:
                                os.killpg(proc.pid, signal.SIGKILL)
                                rc = proc.wait()
                            break
                    if rc is not None:
                        break
                    time.sleep(0.02)

                wall = (time.monotonic() - start_at) * 1000.0
                with self._lock:
                    self._proc = None
                if logf is not None:
                    try:
                        logf.close()
                    except OSError:
                        pass
                sig = -rc if rc is not None and rc < 0 else None
                rec = {
                    "seq": seq,
                    "rc": rc,
                    "signal": sig,
                    "wall_ms": round(wall, 1),
                    "watchdog": watchdog_fired,
                    "forced_failure": forced_failure,
                    "explicit_stop": stop_sent,
                }
                self.exit_records.append(rec)
                self._event("exit", **rec)

                if stop_sent:
                    self.state = "stopped"
                    return
                if rc is None:
                    self.state = "failed"
                    self._run_fallback()
                    return
                if forced_failure:
                    self.state = "restarting"
                    self._event("restart-scheduled", seq=seq, delay_s=policy.restart_sec,
                                reason="watchdog" if watchdog_fired else "start-timeout")
                    if self._stop.wait(policy.restart_sec):
                        self.state = "stopped"
                        return
                    continue
                if sig == signal.SIGKILL and policy.restart_prevent_sigkill:
                    self.state = "failed"
                    self._event("restart-prevented", seq=seq, reason="SIGKILL")
                    self._run_fallback()
                    return
                if sig == signal.SIGKILL:
                    # not prevented: falls through to restart
                    pass
                succeeded = rc in policy.success_exit_statuses
                force = rc in policy.restart_force_exit_statuses
                if succeeded and not force:
                    self.state = "inactive"
                    return
                if not (force or policy.restart_on_failure):
                    self.state = "inactive"
                    return
                self.state = "restarting"
                self._event("restart-scheduled", seq=seq, delay_s=policy.restart_sec)
                if self._stop.wait(policy.restart_sec):
                    self.state = "stopped"
                    return
        except Exception as exc:  # keep the thread's failure visible in the events
            self._event("supervisor-error", error=f"{type(exc).__name__}: {exc}")
            self.state = "failed"
        finally:
            self._read_incremental()


def _cli() -> int:
    import argparse

    ap = argparse.ArgumentParser(description="M11 supervisor emulator (private sessions only)")
    ap.add_argument("--workdir", required=True)
    ap.add_argument("--fallback-cmd", nargs="*", default=None)
    ap.add_argument("--watchdog-sec", type=float, default=None)
    ap.add_argument("--require-ready", action="store_true")
    ap.add_argument("--burst", type=int, default=3)
    ap.add_argument("--max-starts", type=int, default=None)
    ap.add_argument("--run-seconds", type=float, default=5.0)
    ap.add_argument("cmd", nargs=argparse.REMAINDER)
    args = ap.parse_args()
    cmd = args.cmd[1:] if args.cmd and args.cmd[0] == "--" else args.cmd
    if not cmd:
        ap.error("no command")
    policy = UnitPolicy(
        on_failure=args.fallback_cmd or None,
        watchdog_sec=args.watchdog_sec,
        require_ready=args.require_ready,
        start_limit_burst=args.burst,
    )
    sup = Supervisor(cmd, Path(args.workdir), policy=policy)
    sup.start()
    if args.max_starts is not None:
        sup.wait_until(lambda: sup.start_count() >= args.max_starts, args.run_seconds)
    else:
        time.sleep(args.run_seconds)
    sup.request_stop()
    sup.join(timeout=8.0)
    print(json.dumps({"state": sup.state, "starts": sup.start_count(), "exits": sup.exit_records},
                     indent=None))
    sup.close()
    return 0


if __name__ == "__main__":
    raise SystemExit(_cli())
