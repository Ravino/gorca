"""Client for `gorca-braille-helper` using protocol v1 (ADR-0009 section 8.7).

Spawns the helper binary with stdin/stdout pipes, sends Hello/Configure/Show/
Control/Ping frames, records decoded helper messages with monotonic timestamps
and offers bounded waits.  Only the recorded child PID is ever signalled.
"""

from __future__ import annotations

import os
import shutil
import signal
import subprocess
import threading
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable

import braille_proto as proto

REPO_ROOT = Path(__file__).resolve().parents[3]


def find_helper(explicit: str | None = None) -> Path | None:
    """Resolve the helper binary without building it.

    Order: explicit argument, GORCA_BRAILLE_HELPER, CARGO_BIN_EXE_gorca-braille-helper,
    CARGO_TARGET_DIR/{debug,release}, <repo>/target/{debug,release}.
    """
    candidates: list[Path] = []
    if explicit:
        candidates.append(Path(explicit))
    for env_name in ("GORCA_BRAILLE_HELPER", "CARGO_BIN_EXE_gorca-braille-helper"):
        value = os.environ.get(env_name)
        if value:
            candidates.append(Path(value))
    target_env = os.environ.get("CARGO_TARGET_DIR")
    if target_env:
        target = Path(target_env)
    else:
        target = REPO_ROOT / "target"
    for profile in ("debug", "release"):
        candidates.append(target / profile / "gorca-braille-helper")
        candidates.append(REPO_ROOT / "target" / profile / "gorca-braille-helper")
    for candidate in candidates:
        try:
            if candidate.is_file() and os.access(candidate, os.X_OK):
                return candidate.resolve()
        except OSError:
            continue
    return None


def helper_source_present() -> bool:
    return (REPO_ROOT / "crates/gorca-braille-brlapi/src/bin/gorca-braille-helper.rs").is_file()


@dataclass(frozen=True)
class HelperEvent:
    ts: float
    msg: proto.HelperMsg
    tag: int


def _clean_env(run_dir: str, extra: dict[str, str] | None = None) -> dict[str, str]:
    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "LANG": os.environ.get("LANG", "C.UTF-8"),
        "LC_ALL": os.environ.get("LC_ALL", "C.UTF-8"),
        "HOME": os.path.join(run_dir, "home"),
        "XDG_RUNTIME_DIR": os.path.join(run_dir, "run"),
        "XDG_CONFIG_HOME": os.path.join(run_dir, "config"),
        "XDG_DATA_HOME": os.path.join(run_dir, "data"),
        "XDG_CACHE_HOME": os.path.join(run_dir, "cache"),
        "XDG_STATE_HOME": os.path.join(run_dir, "state"),
        "TMPDIR": os.path.join(run_dir, "tmp"),
        # Private brltty listens on loopback 127.0.0.1:4101 inside the netns.
        "BRLAPI_HOST": "127.0.0.1",
        "BRLAPI_AUTH": "none",
        # libbrlapi's default tty lookup fails without a controlling tty.
        "CONTROLVT": "0",
        "RUST_BACKTRACE": "1",
    }
    for name in ("TZ", "TERM", "LD_LIBRARY_PATH", "RUST_LOG"):
        value = os.environ.get(name)
        if value is not None:
            env[name] = value
    if extra:
        env.update(extra)
    return env


class HelperClient:
    """A spawned gorca-braille-helper process plus its framed I/O."""

    def __init__(
        self,
        binary: str | Path,
        run_dir: str,
        *,
        env: dict[str, str] | None = None,
    ) -> None:
        self.binary = str(binary)
        self.run_dir = os.path.abspath(run_dir)
        self.extra_env = env or {}
        self.proc: subprocess.Popen[bytes] | None = None
        self.pid: int | None = None
        self.spawn_time: float | None = None
        self.events: list[HelperEvent] = []
        self.errors: list[str] = []
        self.eof = False
        self.exit_code: int | None = None
        self._cv = threading.Condition()
        self._stdout_thread: threading.Thread | None = None
        self._stderr_thread: threading.Thread | None = None
        self._stderr = bytearray()
        self._stderr_cap = 64 * 1024

    def start(self) -> None:
        for sub in (
            "run",
            "home",
            "tmp",
            "config",
            "data",
            "cache",
            "state",
        ):
            os.makedirs(os.path.join(self.run_dir, sub), mode=0o700, exist_ok=True)
        os.chmod(os.path.join(self.run_dir, "run"), 0o700)
        env = _clean_env(self.run_dir, self.extra_env)
        self.spawn_time = time.monotonic()
        self.proc = subprocess.Popen(
            [self.binary],
            cwd=self.run_dir,
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            start_new_session=True,
        )
        self.pid = self.proc.pid
        self._stdout_thread = threading.Thread(
            target=self._reader_loop, name=f"helper-stdout-{self.pid}", daemon=True
        )
        self._stderr_thread = threading.Thread(
            target=self._stderr_loop, name=f"helper-stderr-{self.pid}", daemon=True
        )
        self._stdout_thread.start()
        self._stderr_thread.start()

    def _stderr_loop(self) -> None:
        assert self.proc is not None and self.proc.stderr is not None
        stream = self.proc.stderr
        while True:
            try:
                chunk = stream.read(4096)
            except (OSError, ValueError):
                break
            if not chunk:
                break
            with self._cv:
                self._stderr += chunk
                if len(self._stderr) > self._stderr_cap:
                    del self._stderr[: len(self._stderr) - self._stderr_cap]

    def _reader_loop(self) -> None:
        assert self.proc is not None and self.proc.stdout is not None
        stream = self.proc.stdout
        while True:
            try:
                frame = proto.read_frame(stream)
            except proto.CodecError as exc:
                with self._cv:
                    self.errors.append(f"protocol decode error: {exc}")
                    self.eof = True
                    self._cv.notify_all()
                break
            except (OSError, ValueError) as exc:
                with self._cv:
                    self.errors.append(f"stdout read error: {exc}")
                    self.eof = True
                    self._cv.notify_all()
                break
            if frame is None:
                with self._cv:
                    self.eof = True
                    self._cv.notify_all()
                break
            tag, payload = frame
            try:
                msg = proto.decode_helper_payload(tag, payload)
            except proto.CodecError as exc:
                with self._cv:
                    self.errors.append(f"helper payload decode error: {exc}")
                    self._cv.notify_all()
                continue
            with self._cv:
                self.events.append(HelperEvent(ts=time.monotonic(), msg=msg, tag=tag))
                self._cv.notify_all()

    # -- sending --------------------------------------------------------------

    def send_raw(self, data: bytes) -> float:
        if self.proc is None or self.proc.stdin is None:
            raise RuntimeError("helper is not running")
        if self.proc.poll() is not None:
            raise RuntimeError(f"helper exited with status {self.proc.returncode}")
        now = time.monotonic()
        try:
            self.proc.stdin.write(data)
            self.proc.stdin.flush()
        except (BrokenPipeError, OSError) as exc:
            raise RuntimeError(f"helper stdin write failed: {exc}") from exc
        return now

    def send_hello(self, version: int = proto.PROTO_VERSION) -> float:
        return self.send_raw(proto.encode_hello(version))

    def send_configure(self, config: dict[str, Any] | None = None, **overrides: Any) -> float:
        return self.send_raw(proto.encode_configure(config, **overrides))

    def send_show(self, presentation: dict[str, Any]) -> float:
        return self.send_raw(proto.encode_show(presentation))

    def send_ping(self) -> float:
        return self.send_raw(proto.encode_ping())

    def send_control_pan(self, direction: str, step: str) -> float:
        return self.send_raw(proto.encode_control_pan(direction, step))

    def send_control_refresh(self) -> float:
        return self.send_raw(proto.encode_control_refresh())

    # -- receiving / waiting --------------------------------------------------

    def event_count(self) -> int:
        with self._cv:
            return len(self.events)

    def mark(self) -> int:
        return self.event_count()

    def is_alive(self) -> bool:
        return self.proc is not None and self.proc.poll() is None

    def wait_for(
        self,
        predicate: Callable[[proto.HelperMsg], bool],
        *,
        timeout: float = 1.0,
        since: int = 0,
    ) -> HelperEvent | None:
        deadline = time.monotonic() + timeout
        with self._cv:
            while True:
                for event in self.events[since:]:
                    if predicate(event.msg):
                        return event
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    return None
                self._cv.wait(remaining)

    def wait_hello(self, *, timeout: float = 1.0, since: int = 0) -> HelperEvent | None:
        return self.wait_for(lambda m: isinstance(m, proto.HelperHello), timeout=timeout, since=since)

    def wait_ready(
        self, *, timeout: float = 2.0, since: int = 0
    ) -> tuple[HelperEvent, proto.LinkWire] | None:
        def is_ready(msg: proto.HelperMsg) -> bool:
            return isinstance(msg, proto.StateMsg) and msg.link.kind == "ready"

        event = self.wait_for(is_ready, timeout=timeout, since=since)
        if event is None:
            return None
        assert isinstance(event.msg, proto.StateMsg)
        return event, event.msg.link

    def wait_state(
        self,
        kinds: str | tuple[str, ...] | list[str],
        *,
        timeout: float = 1.5,
        since: int = 0,
    ) -> tuple[HelperEvent, proto.LinkWire] | None:
        wanted = {kinds} if isinstance(kinds, str) else set(kinds)

        def matches(msg: proto.HelperMsg) -> bool:
            return isinstance(msg, proto.StateMsg) and msg.link.kind in wanted

        event = self.wait_for(matches, timeout=timeout, since=since)
        if event is None:
            return None
        assert isinstance(event.msg, proto.StateMsg)
        return event, event.msg.link

    def wait_shown(
        self, *, id: int | None = None, timeout: float = 1.0, since: int = 0
    ) -> HelperEvent | None:
        def matches(msg: proto.HelperMsg) -> bool:
            if not isinstance(msg, proto.ShownMsg):
                return False
            return id is None or msg.id == id

        return self.wait_for(matches, timeout=timeout, since=since)

    def wait_key(
        self, name: str, *, timeout: float = 1.0, since: int = 0
    ) -> HelperEvent | None:
        return self.wait_for(
            lambda m: isinstance(m, proto.KeyMsg) and m.key == name,
            timeout=timeout,
            since=since,
        )

    def wait_route(
        self,
        *,
        present: int | None = None,
        timeout: float = 1.0,
        since: int = 0,
    ) -> HelperEvent | None:
        def matches(msg: proto.HelperMsg) -> bool:
            if not isinstance(msg, proto.RouteMsg):
                return False
            return present is None or msg.present == present

        return self.wait_for(matches, timeout=timeout, since=since)

    def wait_pong(self, *, timeout: float = 1.0, since: int = 0) -> HelperEvent | None:
        return self.wait_for(lambda m: isinstance(m, proto.PongMsg), timeout=timeout, since=since)

    def wait_error(self, *, timeout: float = 1.0, since: int = 0) -> HelperEvent | None:
        return self.wait_for(lambda m: isinstance(m, proto.ErrorMsg), timeout=timeout, since=since)

    def wait_exit(self, timeout: float = 1.0) -> int | None:
        if self.proc is None:
            return self.exit_code
        try:
            self.exit_code = self.proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            return None
        return self.exit_code

    # -- lifecycle ------------------------------------------------------------

    def handshake(self, *, timeout: float = 1.0) -> HelperEvent:
        """Send client Hello and wait for the helper's Hello reply."""
        mark = self.event_count()
        self.send_hello()
        event = self.wait_hello(timeout=timeout, since=mark)
        if event is None:
            event = self.wait_hello(timeout=0.05, since=0)
        if event is None:
            raise TimeoutError(
                f"helper did not send Hello within {timeout}s "
                f"(alive={self.is_alive()}, stderr={self.stderr_text()!r})"
            )
        return event

    def setup(
        self,
        *,
        config: dict[str, Any] | None = None,
        presentation: dict[str, Any] | None = None,
        ready_timeout: float = 2.0,
        shown_timeout: float = 1.0,
    ) -> tuple[proto.LinkWire, HelperEvent | None]:
        """Hello handshake, Configure, wait Ready, optionally Show and wait Shown."""
        self.handshake()
        self.send_configure(config)
        ready = self.wait_ready(timeout=ready_timeout)
        if ready is None:
            raise TimeoutError(
                f"helper not Ready within {ready_timeout}s; errors={self.errors} "
                f"stderr={self.stderr_text()!r}"
            )
        link = ready[1]
        shown = None
        if presentation is not None:
            mark = self.event_count()
            self.send_show(presentation)
            shown = self.wait_shown(timeout=shown_timeout, since=mark)
            if shown is None:
                raise TimeoutError(
                    f"helper did not emit Shown within {shown_timeout}s; stderr={self.stderr_text()!r}"
                )
        return link, shown

    def signal(self, sig: int) -> None:
        if self.pid is None:
            raise RuntimeError("helper not started")
        try:
            os.kill(self.pid, sig)
        except ProcessLookupError:
            pass

    def stderr_text(self) -> str:
        with self._cv:
            return bytes(self._stderr).decode("utf-8", "replace")

    def close(self, timeout: float = 0.5) -> None:
        proc = self.proc
        if proc is None:
            return
        try:
            if proc.stdin is not None:
                proc.stdin.close()
        except OSError:
            pass
        if proc.poll() is None:
            try:
                proc.wait(timeout=timeout)
            except subprocess.TimeoutExpired:
                try:
                    os.kill(proc.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                try:
                    proc.wait(timeout=1.0)
                except subprocess.TimeoutExpired:
                    pass
        self.exit_code = proc.returncode
        for thread in (self._stdout_thread, self._stderr_thread):
            if thread is not None and thread is not threading.current_thread():
                thread.join(timeout=0.5)
        for stream in (proc.stdout, proc.stderr):
            try:
                if stream is not None:
                    stream.close()
            except OSError:
                pass
        self.proc = None
        self.pid = None


def wait_for_helper_binary(path: Path, timeout: float = 0.0) -> bool:
    if timeout <= 0:
        return path.is_file()
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if path.is_file():
            return True
        time.sleep(0.05)
    return False


def which_python_with_brlapi() -> str | None:
    """Find a Python interpreter that can import the system `brlapi` module."""
    candidates = ["/usr/bin/python3", shutil.which("python3")]
    seen = set()
    for candidate in candidates:
        if not candidate or candidate in seen:
            continue
        seen.add(candidate)
        try:
            proc = subprocess.run(
                [candidate, "-c", "import brlapi"],
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=3,
                check=False,
            )
        except (OSError, subprocess.SubprocessError):
            continue
        if proc.returncode == 0:
            return candidate
    return None
