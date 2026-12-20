"""Shared helpers for gorca-settings tests inside tools/private-session.sh (display mode).

Only the PIDs/process groups started here are ever signalled, and only through the private
session (the caller asserts GORCA_PRIVATE_SESSION=1). AT-SPI is queried on the private a11y
bus; keyboard and pointer events go through the private headless Mutter RemoteDesktop.
"""

from __future__ import annotations

import json
import os
import signal
import subprocess
import sys
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable

import gi

gi.require_version("Atspi", "2.0")
gi.require_version("Gio", "2.0")
from gi.repository import Atspi, Gio, GLib  # noqa: E402

APP_ROOT = Path(__file__).resolve().parent.parent
LAUNCHER = APP_ROOT / "gorca-settings"
FAKE = APP_ROOT / "tests" / "fake_control.py"


def require_private() -> None:
    if os.environ.get("GORCA_PRIVATE_SESSION") != "1":
        raise SystemExit("this test must run inside tools/private-session.sh")
    if not os.environ.get("WAYLAND_DISPLAY") or not os.environ.get("GORCA_HARNESS_DIR"):
        raise SystemExit("this test needs the display mode of tools/private-session.sh")


def log_dir(name: str) -> Path:
    d = Path(os.environ["GORCA_HARNESS_DIR"]) / "log" / name
    d.mkdir(parents=True, exist_ok=True)
    return d


def stop_process(proc: subprocess.Popen, timeout: float = 3.0) -> None:
    if proc.poll() is None:
        try:
            os.killpg(proc.pid, signal.SIGTERM)
        except OSError:
            pass
    try:
        proc.wait(timeout=timeout)
    except subprocess.TimeoutExpired:
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except OSError:
            pass
        try:
            proc.wait(timeout=2)
        except Exception:
            pass


@dataclass
class FakeServer:
    proc: subprocess.Popen
    log: Path
    err_path: Path
    _err: Any = field(repr=False, default=None)

    def events(self, method: str | None = None) -> list[dict]:
        if not self.log.is_file():
            return []
        out = []
        for raw in self.log.read_text(encoding="utf-8", errors="replace").splitlines():
            try:
                rec = json.loads(raw)
            except ValueError:
                continue
            if method is None or rec.get("method") == method:
                out.append(rec)
        return out

    def stop(self) -> None:
        stop_process(self.proc)
        try:
            if self._err is not None:
                self._err.close()
        except Exception:
            pass


def start_fake(directory: Path, *args: str) -> FakeServer:
    directory.mkdir(parents=True, exist_ok=True)
    log = directory / "fake.log"
    err_path = directory / "fake.err"
    err = open(err_path, "wb")
    proc = subprocess.Popen(
        [sys.executable, str(FAKE), "--log", str(log), *args],
        stdout=subprocess.PIPE,
        stderr=err,
        stdin=subprocess.DEVNULL,
        start_new_session=True,
        env=dict(os.environ),
    )
    line = proc.stdout.readline().decode("utf-8", "replace").strip()
    if line != "READY":
        stop_process(proc)
        err.close()
        raise RuntimeError(f"fake Control1 did not become ready: {line!r}")
    return FakeServer(proc=proc, log=log, err_path=err_path, _err=err)


def start_app(directory: Path, *args: str, tag: str = "app") -> tuple[subprocess.Popen, Any, Any]:
    directory.mkdir(parents=True, exist_ok=True)
    out = open(directory / f"{tag}.out", "wb")
    err = open(directory / f"{tag}.err", "wb")
    proc = subprocess.Popen(
        [str(LAUNCHER), *args],
        stdout=out,
        stderr=err,
        stdin=subprocess.DEVNULL,
        start_new_session=True,
        env=dict(os.environ),
    )
    return proc, out, err


# ---- RemoteDesktop virtual keyboard / pointer --------------------------------------------------
KEY_TAB = 15
KEY_ENTER = 28
KEY_SPACE = 57
KEY_ESC = 1
KEY_BACKSPACE = 14
KEY_DOWN = 108
KEY_UP = 103
KEY_LEFT = 105
KEY_RIGHT = 106
KEY_HOME = 102
KEY_END = 107
KEY_PAGE_DOWN = 109
KEY_PAGE_UP = 104
KEY_SHIFT = 42
KEY_CTRL = 29
KEY_ALT = 56
KEY_F4 = 62
KEY_A = 30
KEY_V = 47
KEY_E = 18


class Desktop:
    def __init__(self) -> None:
        self.conn = Gio.bus_get_sync(Gio.BusType.SESSION, None)
        self.rd_dest = "org.gnome.Mutter.RemoteDesktop"
        self.rd_path = "/org/gnome/Mutter/RemoteDesktop"
        self.rd_iface = "org.gnome.Mutter.RemoteDesktop"
        self.session_iface = "org.gnome.Mutter.RemoteDesktop.Session"
        self.session = self.call(self.rd_dest, self.rd_path, self.rd_iface,
                                 "CreateSession", None, "(o)").unpack()[0]
        self.call(self.rd_dest, self.session, self.session_iface, "Start")
        self._shell_eval_ok: bool | None = None

    def call(self, dest: str, path: str, iface: str, method: str,
             params: GLib.Variant | None = None, reply: str | None = None,
             timeout: int = 4000) -> GLib.Variant | None:
        return self.conn.call_sync(
            dest, path, iface, method, params,
            GLib.VariantType.new(reply) if reply else None,
            Gio.DBusCallFlags.NONE, timeout, None,
        )

    def key(self, code: int, down: bool) -> None:
        self.call(self.rd_dest, self.session, self.session_iface,
                  "NotifyKeyboardKeycode", GLib.Variant("(ub)", (code, down)))

    def tap(self, *codes: int, gap: float = 0.04) -> None:
        for c in codes:
            self.key(c, True)
            time.sleep(gap)
        for c in reversed(codes):
            self.key(c, False)
            time.sleep(gap)

    def release_modifiers(self) -> None:
        """Release modifier keys explicitly so a lost key-up never latches a modifier."""
        for c in (KEY_CTRL, KEY_ALT, KEY_SHIFT):
            try:
                self.key(c, False)
            except Exception:
                pass

    def click(self, x: float, y: float) -> None:
        self.call(self.rd_dest, self.session, self.session_iface,
                  "NotifyPointerMotionRelative", GLib.Variant("(dd)", (-5000.0, -5000.0)))
        self.call(self.rd_dest, self.session, self.session_iface,
                  "NotifyPointerMotionRelative", GLib.Variant("(dd)", (float(x), float(y))))
        self.call(self.rd_dest, self.session, self.session_iface,
                  "NotifyPointerButton", GLib.Variant("(ib)", (272, True)))
        self.call(self.rd_dest, self.session, self.session_iface,
                  "NotifyPointerButton", GLib.Variant("(ib)", (272, False)))

    def shell_eval(self, js: str) -> Any:
        if self._shell_eval_ok is False:
            raise RuntimeError("Shell Eval unavailable")
        try:
            res = self.call("org.gnome.Shell", "/org/gnome/Shell", "org.gnome.Shell",
                            "Eval", GLib.Variant("(s)", (js,)), None, 3000)
            self._shell_eval_ok = True
            val = res.unpack()[1]
            if isinstance(val, str):
                val = json.loads(val)
            return val
        except Exception:
            self._shell_eval_ok = False
            raise

    def shell_windows(self) -> list[dict] | None:
        js = ("JSON.stringify(global.get_window_actors().map(a=>{let r=a.meta_window.get_frame_rect();"
              "return {t:a.meta_window.get_title(),x:r.x,y:r.y,w:r.width,h:r.height}}))")
        try:
            val = self.shell_eval(js)
            if isinstance(val, str):
                val = json.loads(val)
            return val if isinstance(val, list) else None
        except Exception:
            return None

    def focus_app_window(self, title_hint: str = "gorca Settings") -> bool:
        wins = self.shell_windows()
        if wins:
            for wdata in wins:
                if title_hint.lower() in (wdata.get("t") or "").lower():
                    self.click(wdata["x"] + wdata["w"] // 2, wdata["y"] + 24)
                    time.sleep(0.25)
                    return True
        # Fallback without Shell Eval: click the titlebar using the AT-SPI frame extents and
        # the headless Shell's 32 px top panel.
        frame = wait_for_frame()
        if frame is not None:
            ext = frame.get_extents(Atspi.CoordType.SCREEN)
            self.click(ext.x + ext.width // 2, ext.y + 32 + 24)
            time.sleep(0.25)
            return True
        return False


# ---- AT-SPI helpers -----------------------------------------------------------------------------
INTERACTIVE_ROLES = {
    "button", "toggle button", "entry", "search", "combo box", "check box", "radio button",
    "slider", "spin button", "switch", "list item", "menu item", "link", "text",
}


def frame_title(frame) -> str:
    try:
        return frame.get_name() or ""
    except Exception:
        return ""


def wait_for_frame(title_hint: str = "gorca Settings", timeout: float = 12.0,
                   connected: bool = False):
    deadline = time.monotonic() + timeout
    desk = Atspi.get_desktop(0)
    while time.monotonic() < deadline:
        for i in range(desk.get_child_count()):
            app = desk.get_child_at_index(i)
            if app is None:
                continue
            try:
                aname = (app.get_name() or "").lower()
                count = app.get_child_count()
            except Exception:
                continue
            if "gorca" not in aname:
                continue
            for j in range(count):
                try:
                    w = app.get_child_at_index(j)
                except Exception:
                    w = None
                if w is None:
                    continue
                try:
                    role = w.get_role_name()
                except Exception:
                    continue
                if role == "frame" and title_hint.lower() in frame_title(w).lower():
                    if connected and " — " not in frame_title(w):
                        continue
                    return w
        time.sleep(0.15)
    return None


def state_set(node) -> set[str]:
    try:
        st = node.get_state_set()
    except Exception:
        return set()
    out = set()
    for name in ("showing", "visible", "sensitive", "focusable", "focused", "checked",
                 "expanded", "selected", "active", "enabled"):
        try:
            if st.contains(getattr(Atspi.StateType, name.upper())):
                out.add(name)
        except Exception:
            pass
    return out


def children(node) -> list:
    out = []
    try:
        n = node.get_child_count()
    except Exception:
        return out
    for i in range(n):
        try:
            c = node.get_child_at_index(i)
        except Exception:
            c = None
        if c is not None:
            out.append(c)
    return out


@dataclass
class A11yNode:
    acc: Any
    role: str
    name: str
    desc: str
    states: set[str]
    actions: list[str]
    depth: int
    parent: "A11yNode | None" = None


def walk(node, out: list[A11yNode] | None = None, depth: int = 0,
         parent: A11yNode | None = None, max_depth: int = 45) -> list[A11yNode]:
    if out is None:
        out = []
    if node is None or depth > max_depth:
        return out
    try:
        role = node.get_role_name() or ""
    except Exception:
        return out
    try:
        name = node.get_name() or ""
    except Exception:
        name = ""
    try:
        desc = node.get_description() or ""
    except Exception:
        desc = ""
    actions = []
    try:
        for k in range(node.get_n_actions()):
            actions.append(node.get_action_name(k) or "")
    except Exception:
        pass
    item = A11yNode(acc=node, role=role, name=name, desc=desc, states=state_set(node),
                    actions=actions, depth=depth, parent=parent)
    out.append(item)
    for c in children(node):
        walk(c, out, depth + 1, item, max_depth)
    return out


def children_of(node: A11yNode) -> list[A11yNode]:
    return [n for n in walk(node.acc, [], node.depth + 1) if n.depth == node.depth + 1]


def descendant_text(nodes: list[A11yNode]) -> list[str]:
    return [n.name for n in nodes if n.name]


def focused_nodes(frame) -> list[A11yNode]:
    return [n for n in walk(frame) if "focused" in n.states]


def wait_until(pred: Callable[[], bool], timeout: float = 5.0, interval: float = 0.05,
               what: str = "condition") -> None:
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if pred():
            return
        time.sleep(interval)
    raise AssertionError(f"timed out waiting for {what}")


def wait_title_change(frame, old: str, timeout: float = 3.0) -> str:
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        cur = frame_title(frame)
        if cur != old:
            return cur
        time.sleep(0.05)
    raise AssertionError(f"window title did not change from {old!r}")


def type_text(desk: Desktop, text: str) -> None:
    """Type lower-case ASCII letters and a few punctuation keys via Linux evdev keycodes."""
    keymap = {
        "a": 30, "b": 48, "c": 46, "d": 32, "e": 18, "f": 33, "g": 34, "h": 35,
        "i": 23, "j": 36, "k": 37, "l": 38, "m": 50, "n": 49, "o": 24, "p": 25,
        "q": 16, "r": 19, "s": 31, "t": 20, "u": 22, "v": 47, "w": 17, "x": 45,
        "y": 21, "z": 44, " ": 57, "1": 2, "2": 3, "3": 4, "4": 5, "5": 6,
        "6": 7, "7": 8, "8": 9, "9": 10, "0": 11, ".": 52, ",": 51, "-": 12,
        "/": 53, ";": 39, "!": (42, 2),
    }
    for ch in text:
        entry = keymap.get(ch.lower())
        if entry is None:
            raise ValueError(f"no keycode for {ch!r}")
        if isinstance(entry, tuple):
            shift, code = entry
            desk.tap(shift, code, gap=0.03)
        else:
            desk.tap(entry, gap=0.03)
