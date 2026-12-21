"""Private brltty launcher for the braille harness (ADR-0009 section 14.4).

Starts one `brltty` process against a private Unix socket using the virtual
`vr` driver, with all state (writable/updatable dirs, preferences, pidfile,
log, HOME, XDG_RUNTIME_DIR, TMPDIR) inside a unique temp directory.  Must run
inside `bin/braille-ns.sh` (private user+mount+network namespace with a tmpfs
over /var/lib/BrlAPI), which `run_all.py` enforces.

Only PIDs recorded by this launcher are ever signalled.
"""

from __future__ import annotations

import os
import shutil
import signal
import subprocess
import time
from dataclasses import dataclass
from typing import Iterable


@dataclass(frozen=True)
class BrlttyInfo:
    path: str
    version: str
    has_vr: bool


def find_brltty() -> BrlttyInfo | None:
    """Locate brltty and report its version and virtual driver availability."""
    path = shutil.which("brltty")
    if not path:
        return None
    version = "unknown"
    try:
        # brltty -V prints its version banner on stderr.
        proc = subprocess.run(
            [path, "-V"],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            timeout=5,
            check=False,
            text=True,
        )
        lines = [line.strip() for line in (proc.stdout or "").splitlines() if line.strip()]
        banner = next((line for line in lines if line.upper().startswith("BRLTTY")), None)
        if banner:
            version = banner
    except (OSError, subprocess.SubprocessError):
        pass
    has_vr = any(
        os.path.exists(candidate)
        for candidate in (
            "/usr/lib/brltty/libbrlttybvr.so",
            "/lib/brltty/libbrlttybvr.so",
            "/usr/local/lib/brltty/libbrlttybvr.so",
        )
    )
    return BrlttyInfo(path=path, version=version, has_vr=has_vr)


def in_private_namespace() -> bool:
    return os.environ.get("GORCA_BRAILLE_NS") == "1"


def verify_private_namespace() -> None:
    """Fail loudly if the launcher is not inside the harness namespace."""
    if not in_private_namespace():
        raise RuntimeError(
            "brltty must run inside bin/braille-ns.sh (GORCA_BRAILLE_NS=1); "
            "run the harness through run.sh or run_all.py"
        )
    try:
        with open("/proc/self/mountinfo", "r", encoding="utf-8") as handle:
            mountinfo = handle.read()
    except OSError as exc:
        raise RuntimeError(f"cannot read /proc/self/mountinfo: {exc}") from exc
    found = False
    for line in mountinfo.splitlines():
        fields = line.split()
        if len(fields) > 4 and fields[4] == "/var/lib/BrlAPI":
            found = True
            break
    if not found:
        raise RuntimeError(
            "/var/lib/BrlAPI is not a private mount in this namespace; refusing to start brltty"
        )


def _clean_env(run_dir: str) -> dict[str, str]:
    runtime = os.path.join(run_dir, "run")
    home = os.path.join(run_dir, "home")
    tmp = os.path.join(run_dir, "tmp")
    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "LANG": os.environ.get("LANG", "C.UTF-8"),
        "LC_ALL": os.environ.get("LC_ALL", "C.UTF-8"),
        "HOME": home,
        "XDG_RUNTIME_DIR": runtime,
        "XDG_CONFIG_HOME": os.path.join(run_dir, "config"),
        "XDG_DATA_HOME": os.path.join(run_dir, "data"),
        "XDG_CACHE_HOME": os.path.join(run_dir, "cache"),
        "XDG_STATE_HOME": os.path.join(run_dir, "state"),
        "TMPDIR": tmp,
    }
    for name in ("TZ", "TERM", "LD_LIBRARY_PATH"):
        value = os.environ.get(name)
        if value is not None:
            env[name] = value
    return env


class BrlttyLauncher:
    """One private brltty instance using the virtual `vr` driver as server."""

    def __init__(
        self,
        run_dir: str,
        socket_path: str | None = None,
        log_level: str = "notice",
        extra_args: Iterable[str] = (),
    ) -> None:
        self.run_dir = os.path.abspath(run_dir)
        self.socket_path = socket_path or os.path.join(self.run_dir, "vr.sock")
        self.pidfile = os.path.join(self.run_dir, "brltty.pid")
        self.log_path = os.path.join(self.run_dir, "brltty.log")
        self.prefs_path = os.path.join(self.run_dir, "brltty.prefs")
        self.display_dir = os.path.join(self.run_dir, "display")
        self.log_level = log_level
        self.extra_args = list(extra_args)
        self.proc: subprocess.Popen[bytes] | None = None
        self.pid: int | None = None
        self.started_at: float | None = None
        self.starts = 0

    def _prepare_dirs(self) -> None:
        for sub in (
            "run",
            "home",
            "tmp",
            "config",
            "data",
            "cache",
            "state",
            self.display_dir,
        ):
            os.makedirs(os.path.join(self.run_dir, sub), mode=0o700, exist_ok=True)
        os.chmod(os.path.join(self.run_dir, "run"), 0o700)
        self._remove_stale_socket()
        self._clear_private_brlapi_dir()

    def _remove_stale_socket(self) -> None:
        # Only paths inside this launcher's private run_dir are touched.
        if os.path.lexists(self.socket_path):
            try:
                os.unlink(self.socket_path)
            except OSError:
                pass
        if os.path.lexists(self.pidfile):
            try:
                os.unlink(self.pidfile)
            except OSError:
                pass

    def _clear_private_brlapi_dir(self) -> None:
        # /var/lib/BrlAPI is a private tmpfs here (verified by start()); clear
        # stale socket/lock files left by an abruptly killed private brltty.
        if not in_private_namespace():
            return
        try:
            entries = os.listdir("/var/lib/BrlAPI")
        except OSError:
            return
        for name in entries:
            path = os.path.join("/var/lib/BrlAPI", name)
            try:
                if os.path.isdir(path) and not os.path.islink(path):
                    continue
                os.unlink(path)
            except OSError:
                pass

    def command(self) -> list[str]:
        info = find_brltty()
        if info is None:
            raise RuntimeError("brltty not installed")
        return [
            info.path,
            "-b",
            "vr",
            "-d",
            f"server:{self.socket_path}",
            "-x",
            "no",
            "-s",
            "no",
            "-A",
            "auth=none",
            "-n",
            "-P",
            self.pidfile,
            "-L",
            self.log_path,
            "-W",
            self.display_dir,
            "-U",
            self.display_dir,
            "-F",
            self.prefs_path,
            "-l",
            self.log_level,
            "-q",
            *self.extra_args,
        ]

    def start(self, timeout: float = 4.0) -> None:
        """Start brltty and wait until its vr socket file exists."""
        verify_private_namespace()
        if self.proc is not None and self.proc.poll() is None:
            raise RuntimeError("private brltty is already running")
        self._prepare_dirs()
        env = _clean_env(self.run_dir)
        out_path = os.path.join(self.run_dir, "brltty.out")
        with open(out_path, "wb") as out_file:
            self.proc = subprocess.Popen(
                self.command(),
                cwd=self.run_dir,
                env=env,
                stdin=subprocess.DEVNULL,
                stdout=out_file,
                stderr=subprocess.STDOUT,
                start_new_session=True,
            )
        self.pid = self.proc.pid
        self.started_at = time.monotonic()
        self.starts += 1
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError(
                    f"brltty exited early with status {self.proc.returncode}; "
                    f"log tail: {self.log_tail()}"
                )
            if os.path.exists(self.socket_path):
                return
            time.sleep(0.01)
        raise TimeoutError(
            f"brltty did not create vr socket {self.socket_path}; log tail: {self.log_tail()}"
        )

    def is_alive(self) -> bool:
        return self.proc is not None and self.proc.poll() is None

    def stop(self, timeout: float = 1.0, force: bool = False) -> None:
        """Stop only this launcher's recorded brltty PID."""
        proc = self.proc
        pid = self.pid
        if proc is None or pid is None:
            return
        if proc.poll() is None:
            try:
                os.kill(pid, signal.SIGKILL if force else signal.SIGTERM)
            except ProcessLookupError:
                pass
            deadline = time.monotonic() + timeout
            while proc.poll() is None and time.monotonic() < deadline:
                time.sleep(0.01)
            if proc.poll() is None:
                try:
                    os.kill(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                try:
                    proc.wait(timeout=1.0)
                except subprocess.TimeoutExpired:
                    pass
        try:
            proc.wait(timeout=0.5)
        except subprocess.TimeoutExpired:
            pass
        self.proc = None
        self.pid = None

    def kill(self) -> float:
        """Abruptly kill the private brltty (simulates a crash); returns kill time."""
        if self.proc is None or self.pid is None:
            raise RuntimeError("brltty is not running")
        pid = self.pid
        now = time.monotonic()
        try:
            os.kill(pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        try:
            self.proc.wait(timeout=1.0)
        except subprocess.TimeoutExpired:
            pass
        self.proc = None
        self.pid = None
        return now

    def log_tail(self, lines: int = 20) -> str:
        try:
            with open(self.log_path, "r", encoding="utf-8", errors="replace") as handle:
                content = handle.read().splitlines()
            return "\n".join(content[-lines:])
        except OSError:
            return "<no brltty log>"

    def read_log(self) -> str:
        try:
            with open(self.log_path, "r", encoding="utf-8", errors="replace") as handle:
                return handle.read()
        except OSError:
            return ""
