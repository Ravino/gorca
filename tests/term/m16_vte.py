#!/usr/bin/python3
"""Shared driver for the M16 terminal corpus: a real gnome-terminal-server (VTE) in a private
headless session, driven through AT-SPI and a Mutter RemoteDesktop virtual keyboard.

Run only inside `tests/term/run_real_vte.sh` (or `tests/term/run_m16.sh`, which wraps it). The
script writes JSON lines (events, keys, markers, snapshots) in the same shape as `vte_probe.py`
so a session can be replayed through the `ext-vte` policy; see `README.md`.
"""
import json
import os
import signal
import subprocess
import sys
import time

import dbus
import dbus.mainloop.glib
from gi.repository import GLib

# evdev keycodes (US layout, Wayland/XKB).
KEYS = {c: 16 + i for i, c in enumerate("qwertyuiop")}
KEYS.update({c: 30 + i for i, c in enumerate("asdfghjkl")})
KEYS.update({c: 44 + i for i, c in enumerate("zxcvbnm")})
KEYS.update({c: 2 + i for i, c in enumerate("1234567890")})
KEYS.update({
    " ": 57, "-": 12, "=": 13, ".": 52, "/": 53, ",": 51, ";": 39, "'": 40,
    "[": 26, "]": 27, "\\": 43, "`": 41,
})
SPECIAL = {
    "esc": [1], "escape": [1], "backspace": [14], "tab": [15], "enter": [28],
    "left": [105], "right": [106], "up": [103], "down": [108],
    "home": [102], "end": [107], "delete": [111], "insert": [110],
    "pageup": [104], "pagedown": [109],
    "ctrl-c": [29, 46], "ctrl-a": [29, 30], "ctrl-b": [29, 48], "ctrl-e": [29, 18],
    "ctrl-f": [29, 33], "ctrl-k": [29, 37], "ctrl-l": [29, 38], "ctrl-n": [29, 49],
    "ctrl-p": [29, 25], "ctrl-r": [29, 19], "ctrl-u": [29, 22], "ctrl-w": [29, 17],
    "ctrl-d": [29, 32], "ctrl-z": [29, 44],
    "ctrl-left": [29, 105], "ctrl-right": [29, 106],
    "alt-b": [56, 48], "alt-f": [56, 33], "alt-d": [56, 32],
    "alt-left": [56, 105], "alt-right": [56, 106],
    "shift-left": [42, 105], "shift-right": [42, 106],
    "shift-tab": [42, 15], "ctrl-shift-t": [29, 42, 20],
    "ctrl-pageup": [29, 104], "ctrl-pagedown": [29, 109],
}

# X11 keysyms for named keys (for the reader side when the probe records raw keys; the terminal
# side gets evdev codes through the compositor's RemoteDesktop keyboard).
KEYSYMS = {
    "esc": 0xFF1B, "escape": 0xFF1B, "backspace": 0xFF08, "tab": 0xFF09, "enter": 0xFF0D,
    "left": 0xFF51, "right": 0xFF53, "up": 0xFF52, "down": 0xFF54, "home": 0xFF50,
    "end": 0xFF57, "delete": 0xFFFF, "insert": 0xFF63, "pageup": 0xFF55, "pagedown": 0xFF56,
}


def unicode_keysym(cp):
    """The X11 keysym for a Unicode scalar (Latin-1 maps to itself; the rest is 0x01000000|cp)."""
    if 0x20 <= cp <= 0x7E or 0xA0 <= cp <= 0xFF:
        return cp
    return 0x01000000 | cp


def now_ms(t0):
    return round((time.monotonic() - t0) * 1000, 2)


class Rig:
    """One private-session probe: AT-SPI connection, events, RemoteDesktop helper, JSONL out."""

    def __init__(self, out_path, payload_max=4000, record_events=True):
        session = os.environ.get("DBUS_SESSION_BUS_ADDRESS", "")
        self.wl = os.environ.get("GORCA_VTE_WAYLAND")
        self.cbus = os.environ.get("GORCA_VTE_CBUS")
        self.tools = os.environ.get("GORCA_VTE_TOOLS", os.path.dirname(os.path.abspath(__file__)))
        if "/gorca-h." not in session or not self.wl or not self.cbus:
            sys.exit("refusing to run outside tests/term/run_real_vte.sh (private sessions)")
        self.out_path = out_path
        self.out_f = open(out_path, "w")
        self.t0 = time.monotonic()
        self.pids = []
        self.replay = bool(record_events)
        self.payload_max = payload_max
        self.counts = {"text-changed": 0, "caret": 0, "bytes": 0}
        self.listen = False
        self.rec_on = True
        self.rec_until = None
        self.current_bus = None
        self.current_path = None
        self.terminal_name = None
        self.snaps = {}

        dbus.mainloop.glib.DBusGMainLoop(set_as_default=True)
        self.sess = dbus.bus.BusConnection(session)
        addr = str(self.sess.call_blocking(
            "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Bus", "GetAddress", "", ()))
        self.a11y = dbus.bus.BusConnection(addr)
        self._register_events()
        self._start_rd()

    # ---- process plumbing ------------------------------------------------------------------
    def _logf(self, name):
        return open(os.path.join(os.path.dirname(self.out_path) or ".", name), "w")

    def _start_rd(self):
        self.rd = subprocess.Popen(
            ["/usr/bin/python3", os.path.join(self.tools, "m16_rd.py")],
            env=dict(os.environ, GORCA_VTE_CBUS=self.cbus),
            stdin=subprocess.PIPE, stdout=self._logf(os.path.basename(self.out_path) + ".rd.log"),
            stderr=subprocess.STDOUT, start_new_session=True, text=True)
        self.pids.append(self.rd.pid)
        time.sleep(1.0)
        # A headless seat has no keyboard until a virtual one is used; the first key before the
        # window exists makes the compositor focus the window at map, as on a real desktop.
        self.rd_line("key 42")
        time.sleep(0.5)

    def rd_line(self, line):
        self.rd.stdin.write(line + "\n")
        self.rd.stdin.flush()

    def _terminate(self, pid):
        try:
            os.kill(pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        time.sleep(0.15)
        try:
            os.kill(pid, signal.SIGKILL)
        except ProcessLookupError:
            pass

    def teardown(self):
        try:
            self.stop_terminal()
        finally:
            try:
                if self.rd.stdin:
                    self.rd.stdin.close()
            except Exception:
                pass
            self._terminate(self.rd.pid)
            try:
                self.rd.wait(timeout=2)
            except Exception:
                pass
            self.out_f.close()

    # ---- AT-SPI ----------------------------------------------------------------------------
    def call(self, bus_name, path, iface, member, sig="", args=()):
        return self.a11y.call_blocking(bus_name, path, iface, member, sig, args, timeout=5)

    def children(self, name, path):
        try:
            return [(str(a), str(b)) for a, b in self.call(
                name, path, "org.a11y.atspi.Accessible", "GetChildren")]
        except dbus.DBusException:
            return []

    def role(self, name, path):
        try:
            return int(self.call(name, path, "org.a11y.atspi.Accessible", "GetRole"))
        except dbus.DBusException:
            return -1

    def _register_events(self):
        reg = dbus.Interface(
            self.a11y.get_object("org.a11y.atspi.Registry", "/org/a11y/atspi/registry"),
            "org.a11y.atspi.Registry")
        for e in ("Object:TextChanged:", "Object:TextCaretMoved:", "Object:TextSelectionChanged:",
                  "Object:StateChanged:", "Window:Activate:"):
            reg.RegisterEvent(e, dbus.Array([], signature="s"), "")
        self.a11y.add_match_string("type='signal',interface='org.a11y.atspi.Event.Object'")
        self.a11y.add_match_string("type='signal',interface='org.a11y.atspi.Event.Window'")
        self.a11y.add_message_filter(self._on_msg)

    def _on_msg(self, bus, msg):
        if not self.replay or not self.listen:
            return
        if msg.get_path() != self.current_path:
            return
        iface, member = msg.get_interface() or "", msg.get_member() or ""
        if not iface.startswith("org.a11y.atspi.Event."):
            return
        a = msg.get_args_list()
        if member == "TextChanged" and len(a) >= 4:
            text = a[3]
            text = str(text) if not isinstance(text, (dbus.Int32, dbus.Struct)) else repr(text)
            self.counts["text-changed"] += 1
            self.counts["bytes"] += len(text)
            if self.rec_until is not None and self.counts["text-changed"] > self.rec_until:
                self.rec_on = False
                self.rec_until = None
            if self.rec_on:
                self.emit({"ev": "text-changed", "kind": str(a[0]), "off": int(a[1]),
                           "len": int(a[2]), "text": text[:self.payload_max],
                           "text_chars": len(text)})
        elif member == "TextCaretMoved" and len(a) >= 2:
            self.counts["caret"] += 1
            if self.rec_on:
                self.emit({"ev": "caret", "off": int(a[1])})
        elif not self.rec_on:
            return
        elif member in ("SelectionChanged", "TextSelectionChanged"):
            self.emit({"ev": "selection"})
        elif member == "StateChanged":
            self.emit({"ev": "state", "state": str(a[0]), "value": int(a[1])})

    def emit(self, obj):
        obj = dict(obj)
        obj["t"] = now_ms(self.t0)
        self.out_f.write(json.dumps(obj, ensure_ascii=False) + "\n")
        self.out_f.flush()

    def pump(self, secs):
        end = time.time() + secs
        ctx = GLib.MainContext.default()
        while time.time() < end:
            while ctx.pending():
                ctx.iteration(False)
            time.sleep(0.002)

    def find_terminal(self, secs=25):
        end = time.time() + secs
        while time.time() < end:
            for app, p in self.children(
                    "org.a11y.atspi.Registry", "/org/a11y/atspi/accessible/root"):
                stack = [(app, p, 0)]
                seen = 0
                while stack and seen < 500:
                    n, q, d = stack.pop()
                    seen += 1
                    if self.role(n, q) == 60:
                        return n, q
                    if d < 8:
                        stack += [(a, b, d + 1) for a, b in self.children(n, q)]
            time.sleep(0.2)
        return None

    # ---- terminal lifecycle ----------------------------------------------------------------
    def _wait_name(self, name, secs=20, present=True):
        end = time.time() + secs
        while time.time() < end:
            names = [str(x) for x in self.sess.list_names()]
            if (name in names) == present:
                return True
            time.sleep(0.1)
        return False

    def _write_rc(self, shell, spec, workdir):
        """Write a hermetic shell setup; returns (env, argv)."""
        env = dict(os.environ, HOME=os.path.join(workdir, "home"),
                   GDK_BACKEND="wayland", WAYLAND_DISPLAY=self.wl, GTK_A11Y="atspi",
                   LANG="C.UTF-8", LC_ALL="C.UTF-8", TERM="xterm-256color")
        env.pop("DISPLAY", None)
        os.makedirs(env["HOME"], exist_ok=True)
        if shell == "bash":
            env["PS1"] = spec.get("ps1", "$ ")
            argv = ["bash", "--norc", "--noprofile", "-i"]
        elif shell == "zsh":
            zdot = os.path.join(workdir, "zdot")
            os.makedirs(zdot, exist_ok=True)
            env["ZDOTDIR"] = zdot
            zshrc = spec.get("zshrc")
            if zshrc is None:
                zshrc = "PROMPT='%n@%m %1~ %# '\nRPROMPT=''\n"
            with open(os.path.join(zdot, ".zshrc"), "w") as f:
                f.write(zshrc)
            argv = ["zsh", "-i"]
        elif shell == "fish":
            cfg = os.path.join(workdir, "cfg")
            os.makedirs(cfg, exist_ok=True)
            env["XDG_CONFIG_HOME"] = cfg
            init = spec.get("fish_init", "function fish_greeting; end")
            argv = ["fish", "-i"]
            if init:
                argv.append("--init-command=" + init)
        else:
            raise ValueError("unknown shell " + shell)
        return env, argv

    def start_terminal(self, shell, spec=None, geometry="100x30", app_id="org.gnome.Terminal",
                       settle=1.5, workdir=None):
        spec = spec or {}
        os.makedirs(os.path.dirname(self.out_path) or ".", exist_ok=True)
        if workdir is None:
            base = os.path.join(os.environ.get("TMPDIR", "/tmp"), "m16w")
            os.makedirs(base, exist_ok=True)
            workdir = os.path.join(base, os.path.basename(self.out_path).split(".")[0][:12])
        os.makedirs(workdir, exist_ok=True)
        self.workdir = workdir
        # Shell history and config live in this scenario's private HOME/XDG, never the caller's.
        import shutil
        for sub in ("home", "zdot", "cfg"):
            shutil.rmtree(os.path.join(workdir, sub), ignore_errors=True)
        env, argv = self._write_rc(shell, spec, workdir)
        if spec.get("env"):
            env.update(spec["env"])
        # Wait for the app name to be free from a previous scenario.
        if app_id in [str(x) for x in self.sess.list_names()]:
            self._wait_name(app_id, secs=8, present=False)
        server = subprocess.Popen(
            ["/usr/libexec/gnome-terminal-server", "--app-id", app_id], env=env,
            stdout=self._logf(os.path.basename(self.out_path) + ".server.log"),
            stderr=subprocess.STDOUT, start_new_session=True)
        self.pids.append(server.pid)
        self.server = server
        if not self._wait_name(app_id, secs=20):
            raise RuntimeError("gnome-terminal-server never took its name")
        client = subprocess.Popen(
            ["gnome-terminal", "--app-id", app_id, "--window", "--geometry=" + geometry, "--"] + argv,
            env=env, cwd=workdir, stdout=self._logf(os.path.basename(self.out_path) + ".client.log"),
            stderr=subprocess.STDOUT, start_new_session=True)
        self.pids.append(client.pid)
        self.client = client
        found = self.find_terminal(secs=30)
        if not found:
            raise RuntimeError("no TERMINAL accessible found")
        self.terminal_name, self.terminal_path = found
        self.current_bus, self.current_path = found
        self.listen = False
        self.emit({"ev": "found", "shell": shell, "bus_name": self.terminal_name,
                   "path": self.terminal_path})
        # Let the prompt and the initial screen settle, take the baseline snapshot, flush queued
        # signals so the recorded stream starts after the baseline.
        self.pump(settle)
        self.snapshot("idle")
        self.pump(0.1)
        self.listen = True
        # Focus the window (headless compositor needs a click), then spend one key that the first
        # click can lose. Home on an empty prompt is harmless in bash, zsh and fish.
        self.rd_line("click")
        self.pump(0.9)
        self.press("home", gap=0.35)
        self.pump(0.4)
        self.snapshot("focused")
        return self

    def stop_terminal(self):
        for attr in ("client", "server"):
            p = getattr(self, attr, None)
            if p is not None:
                try:
                    os.killpg(p.pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
                try:
                    p.wait(timeout=1.5)
                except Exception:
                    try:
                        os.killpg(p.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                try:
                    p.wait(timeout=1)
                except Exception:
                    pass
                setattr(self, attr, None)
        self.listen = False
        self.current_bus = self.current_path = None

    # ---- snapshot and input ----------------------------------------------------------------
    def snapshot(self, name):
        t0 = time.monotonic()
        ctx = GLib.MainContext.default()
        while ctx.pending():
            ctx.iteration(False)
        try:
            text = str(self.call(self.terminal_name, self.terminal_path,
                                 "org.a11y.atspi.Text", "GetText", "ii", (0, -1)))
            caret = int(self.call(self.terminal_name, self.terminal_path,
                                  "org.freedesktop.DBus.Properties", "Get", "ss",
                                  ("org.a11y.atspi.Text", "CaretOffset")))
            count = int(self.call(self.terminal_name, self.terminal_path,
                                  "org.freedesktop.DBus.Properties", "Get", "ss",
                                  ("org.a11y.atspi.Text", "CharacterCount")))
        except dbus.DBusException as e:
            self.emit({"ev": "snapshot", "name": name, "error": str(e)})
            return None
        self.emit({"ev": "snapshot", "name": name, "text": text, "caret": caret,
                   "count": count, "chars": len(text),
                   "rtt_ms": round((time.monotonic() - t0) * 1000, 2)})
        self.snaps[name] = {"text": text, "caret": caret, "count": count, "chars": len(text)}
        return text

    def marker(self, name):
        self.emit({"ev": "marker", "name": name})

    def press(self, name, gap=0.08):
        evdev = SPECIAL.get(name)
        if evdev is None and len(name) == 1 and name in KEYS:
            evdev = [KEYS[name]]
        if evdev is None:
            raise ValueError("no evdev code for key %r" % name)
        self.emit({"ev": "key", "name": name, "evdev": evdev,
                   "keysym": KEYSYMS.get(name), "unichar": ord(name) if len(name) == 1 else 0})
        self.rd_line("key " + " ".join(str(c) for c in evdev))
        self.pump(gap)

    def keysym(self, cp, gap=0.06):
        ch = chr(cp)
        self.emit({"ev": "key", "kind": "text", "text": ch, "keysym": unicode_keysym(cp),
                   "unichar": cp})
        self.rd_line("keysym %d" % unicode_keysym(cp))
        self.pump(gap)

    def type_ascii(self, text, gap=0.06):
        for c in text:
            if c == "|":
                self.press_pipe(gap)
            elif c == " ":
                self.press(" ", gap)
            elif c in KEYS:
                self.press(c, gap)
            else:
                self.keysym(ord(c), gap)

    def press_pipe(self, gap=0.06):
        self.emit({"ev": "key", "name": "|", "evdev": [42, 43], "keysym": ord("|"),
                   "unichar": ord("|")})
        self.rd_line("key 42 43")
        self.pump(gap)

    def type_text(self, text, gap=0.07):
        """Type arbitrary text: ASCII through evdev keycodes where possible, the rest by keysym."""
        for c in text:
            if ord(c) < 128:
                if c == "|":
                    self.press_pipe(gap)
                else:
                    self.press(c, gap)
            else:
                self.keysym(ord(c), gap)

    def chord(self, name, gap=0.1):
        self.press(name, gap)

    def type_scalar(self, cp, gap=0.07):
        self.keysym(cp, gap)

    def wait(self, secs):
        self.pump(secs)

    def keysym_send(self, ks, gap=0.07):
        self.emit({"ev": "key", "kind": "keysym", "keysym": ks})
        self.rd_line("keysym %d" % ks)
        self.pump(gap)

    def ctrl_shift_u(self, cp, gap=0.12):
        """Type one Unicode scalar the GTK way: Ctrl+Shift+U, hex digits, Enter.

        The recording gets one `unicode-key` event for the scalar (what a keyboard layout or an
        input method delivers to the reader), not the probe's Ctrl+Shift+U hex keystrokes: those
        are only how this headless rig makes a real VTE echo a scalar the US layout lacks.
        """
        hx = format(cp, "x")
        self.emit({"ev": "key", "kind": "unicode-key", "text": chr(cp), "unichar": cp})
        self.rd_line("key 29 42 22")
        self.pump(0.08)
        for c in hx:
            self.rd_line("key %d" % KEYS[c])
            self.pump(0.05)
        self.rd_line("key 28")
        self.pump(gap)

    def type_unicode(self, text, gap=0.15):
        for c in text:
            self.ctrl_shift_u(ord(c), gap)
