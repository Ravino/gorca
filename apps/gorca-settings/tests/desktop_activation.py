#!/usr/bin/python3
"""Private-session check that the shipped desktop entry launches gorca-settings (MF-10).

Run inside the private test session (display mode):

    tools/private-session.sh --unsafe -- /usr/bin/python3 \
        apps/gorca-settings/tests/desktop_activation.py

The shipped org.gorca.Settings.desktop must not claim D-Bus activation without a .service
file. Gio.AppInfo.launch() on it must execute `gorca-settings` and bring up a window on the
private AT-SPI bus. A private wrapper named `gorca-settings` records the started PID so the
test stops only the process it launched.
"""

from __future__ import annotations

import os
import shutil
import signal
import sys
import time
from pathlib import Path

import gi

gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib  # noqa: E402

sys.path.insert(0, str(Path(__file__).resolve().parent))
import session_helpers as H  # noqa: E402

DESKTOP = Path(__file__).resolve().parent.parent / "org.gorca.Settings.desktop"


def _check_desktop_entry() -> None:
    keyfile = GLib.KeyFile()
    try:
        keyfile.load_from_file(str(DESKTOP), GLib.KeyFileFlags.NONE)
    except GLib.Error as exc:
        raise AssertionError(f"desktop file does not parse: {exc}") from exc
    group = "Desktop Entry"
    check = lambda ok, msg: None if ok else (_ for _ in ()).throw(AssertionError(msg))
    check(keyfile.get_string(group, "Type") == "Application", "desktop Type is not Application")
    check(keyfile.get_string(group, "Exec").split()[0] == "gorca-settings",
          f"desktop Exec is not gorca-settings: {keyfile.get_string(group, 'Exec')!r}")
    # Missing keys read as false only when explicitly absent; require the value false.
    try:
        activatable = keyfile.get_boolean(group, "DBusActivatable")
    except GLib.Error:
        activatable = False
    check(activatable is False, "DBusActivatable must be false without a .service file")
    check(keyfile.get_string(group, "Name").strip() != "", "desktop Name is empty")
    check(keyfile.get_locale_string(group, "Name", "ru").strip() != "",
          "desktop Name[ru] is empty")


def _wait_pid(pidfile: Path, timeout: float = 8.0) -> int:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if pidfile.is_file():
            raw = pidfile.read_text(encoding="utf-8").strip()
            if raw.isdigit():
                return int(raw)
        time.sleep(0.05)
    raise AssertionError("wrapper did not record the launched gorca-settings PID")


def _pid_env_matches(pid: int, marker: str) -> bool:
    try:
        env = Path(f"/proc/{pid}/environ").read_bytes()
    except OSError:
        return False
    return marker.encode("utf-8") in env


def _stop_own_pid(pid: int, timeout: float = 4.0) -> None:
    marker = os.environ.get("GORCA_HARNESS_DIR", "")
    if not marker or not _pid_env_matches(pid, marker):
        raise AssertionError(f"PID {pid} is not a process started in this private session")
    try:
        os.kill(pid, signal.SIGTERM)
    except ProcessLookupError:
        return
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            stat = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8")
        except OSError:
            return
        state = stat.rsplit(")", 1)[-1].split()[0]
        if state == "Z":
            return
        time.sleep(0.05)
    try:
        os.kill(pid, signal.SIGKILL)
    except ProcessLookupError:
        pass


def main() -> int:
    H.require_private()
    d = H.log_dir("desktop-activation")
    fake = None
    started: list[int] = []
    old_path = os.environ.get("PATH", "/usr/local/bin:/usr/bin:/bin")
    try:
        _check_desktop_entry()
        fake = H.start_fake(d)
        binder = d / "bin"
        binder.mkdir(parents=True, exist_ok=True)
        pidfile = d / "launched.pid"
        wrapper = binder / "gorca-settings"
        wrapper.write_text(
            "#!/bin/sh\n"
            f"printf '%s\\n' \"$$\" > {pidfile}\n"
            f"exec {H.LAUNCHER} \"$@\"\n",
            encoding="utf-8",
        )
        wrapper.chmod(0o755)
        os.environ["PATH"] = f"{binder}:{old_path}"
        try:
            appinfo = Gio.DesktopAppInfo.new_from_filename(str(DESKTOP))
        except TypeError as exc:
            raise AssertionError("Gio.DesktopAppInfo rejected the desktop file") from exc
        if appinfo is None:
            raise AssertionError("Gio.DesktopAppInfo rejected the desktop file")
        try:
            ok = appinfo.launch([], None)
        except GLib.Error as exc:
            raise AssertionError(f"Gio.AppInfo.launch failed: {exc}") from exc
        if not ok:
            raise AssertionError("Gio.AppInfo.launch returned False")
        pid = _wait_pid(pidfile)
        started.append(pid)
        frame = H.wait_for_frame("gorca Settings", timeout=12.0, connected=True)
        if frame is None:
            raise AssertionError("no gorca Settings frame appeared after desktop launch")
        # The connected window title is "<page> — gorca Settings"; the unavailable error page
        # has just the app name. Wait for the main UI, which proves the daemon was reached.
        H.wait_until(lambda: " — " in H.frame_title(frame), timeout=10.0,
                     what="connected gorca Settings window after desktop launch")
        # The window belongs to the process Gio spawned via Exec, not D-Bus activation.
        if not Path(f"/proc/{pid}").exists():
            raise AssertionError(f"launched PID {pid} vanished while the frame was visible")
        print("PASS desktop-activation")
        return 0
    finally:
        for pid in started:
            try:
                _stop_own_pid(pid)
            except Exception as exc:
                print(f"desktop-activation cleanup warning: {exc}", file=sys.stderr)
        os.environ["PATH"] = old_path
        if fake is not None:
            fake.stop()
        shutil.rmtree(d, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
