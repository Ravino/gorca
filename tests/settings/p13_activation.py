#!/usr/bin/python3
"""P-13 (M14 S-0): activation and focus spike for gorca-settings in a private headless Shell.

Run only inside tools/private-session.sh (display mode, --unsafe for Shell.Eval), never against
the live session:

    tools/private-session.sh --unsafe -- /usr/bin/python3 tests/settings/p13_activation.py --out DIR

What it measures on GNOME Shell 48.7 / Wayland (private headless shell, private buses):
  * `.desktop` + Gio.AppInfo.launch (gjs probe) with DBusActivatable=true and =false;
  * Shell.AppSystem activate (the JS a ShellHelper method would run; Eval is used because the
    private shell has no gorca-helper installed and --unsafe exposes org.gnome.Shell.Eval);
  * plain spawn with and without XDG_ACTIVATION_TOKEN;
  * which path supplies XDG_ACTIVATION_TOKEN / DESKTOP_STARTUP_ID and which takes keyboard focus
    when another window ("P13 Holder") is focused;
  * single instance and re-activation of an already running window (Shell.App.activate,
    activate_window, Main.activateWindow, org.freedesktop.Application.Activate, second launch);
  * AT-SPI state (window active, entry focused) and key delivery through Mutter RemoteDesktop
    NotifyKeyboardKeycode, as tests/shell/p1_wired.py:156-170;
  * the real gorca-helper@gorca extension in a nested private test-rig shell (no Shell.Eval):
    ActivateApp launch/raise, page forwarding, allowlist/cap policy and argument validation;
  * launching a GTK4 child from inside a gorca.service-like systemd user unit (a nested private
    `systemd --user` started with the private environment; never the host user manager):
    environment visibility, Python/PyGObject deps under ProtectSystem=strict, writable paths,
    session bus/Wayland access, cgroup lifetime and the PrivateTmp effect.

The test writes its stub/holder scripts under $GORCA_HARNESS_DIR and kills only PIDs it recorded
(no process-name scans). Output: DIR/p13_activation.json (and DIR/p13_activation.log).
"""
from __future__ import annotations

import argparse
import json
import os
import shutil
import signal
import subprocess
import sys
import time
import traceback

import gi

gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib  # noqa: E402

SESSION = os.environ.get("DBUS_SESSION_BUS_ADDRESS", "")
A11Y = os.environ.get("AT_SPI_BUS_ADDRESS", "")
ROOT = os.environ.get("GORCA_HARNESS_DIR", "")
if not ROOT or "/gorca-h." not in SESSION or "/gorca-h." not in A11Y or "/gorca-h." not in ROOT:
    sys.exit("p13_activation: refusing to run outside tools/private-session.sh (private /gorca-h.* world only)")

ACC = "org.a11y.atspi.Accessible"
STATE_NAMES = (
    "invalid active armed busy checked collapsed defunct editable enabled expandable expanded "
    "focusable focused has-tooltip horizontal iconified modal multi-line multiselectable opaque "
    "pressed resizable selectable selected sensitive showing single-line stale transient vertical "
    "visible manages-descendants indeterminate required truncated animated invalid-entry "
    "supports-autocompletion selectable-text is-default visited checkable has-popup read-only"
).split()

WORK = os.path.join(ROOT, "work", "p13")
STATE = os.path.join(ROOT, "state", "gorca")
STUB = os.path.join(WORK, "stub_app.py")
HOLDER = os.path.join(WORK, "holder.py")
PROBE = os.path.join(WORK, "probe_unit.py")
LAUNCHER = os.path.join(WORK, "launch_unit.sh")
LOG = os.path.join(WORK, "stub.log")
STATUS = os.path.join(WORK, "status.json")
SLOG = os.path.join(STATE, "p13-stub.log")
SSTATUS = os.path.join(STATE, "p13-status.json")
HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", ".."))
HELPER_PROBE = os.path.join(HERE, "p13_helper_probe.py")
RIG_SH = os.path.join(REPO, "contrib", "gnome-shell-extension", "test-rig.sh")
TEARDOWN_SH = os.path.join(REPO, "tools", "platform-probes", "mouse-emulation", "teardown.sh")

STUB_SRC = r'''#!/usr/bin/python3
"""Minimal P13 activation stub: a GTK4 Gtk.Application with id org.gorca.Settings."""
import json
import os
import sys
import time

import gi
gi.require_version("Gtk", "4.0")
from gi.repository import Gio, GLib, Gtk

APP_ID = "org.gorca.Settings"
HERE = os.path.dirname(os.path.abspath(__file__))
LOG = os.environ.get("P13_LOG") or os.path.join(HERE, "stub.log")
STATUS = os.environ.get("P13_STATUS") or os.path.join(HERE, "status.json")


def emit(kind, **kw):
    rec = {"t": round(time.time(), 3), "pid": os.getpid(), "kind": kind}
    rec.update(kw)
    try:
        with open(LOG, "a") as f:
            f.write(json.dumps(rec) + "\n")
    except OSError:
        pass
    if kind in ("activate", "changed", "key"):
        try:
            d = {}
            if os.path.exists(STATUS):
                with open(STATUS) as f:
                    d = json.load(f)
            d[kind] = rec
            if kind == "changed":
                d["text"] = kw.get("text", "")
            with open(STATUS, "w") as f:
                json.dump(d, f)
        except OSError:
            pass


class App(Gtk.Application):
    def __init__(self):
        super().__init__(application_id=APP_ID, flags=Gio.ApplicationFlags.HANDLES_COMMAND_LINE)
        self.win = None
        self.entry = None
        self.count = 0
        self.add_main_option("page", ord("p"), GLib.OptionFlags.NONE, GLib.OptionArg.STRING,
                             "Open a page", "PAGE")

    def do_command_line(self, cl):
        args = list(cl.get_arguments() or [])
        page = None
        opts = cl.get_options_dict()
        try:
            v = opts.lookup_value("page", GLib.VariantType.new("s")) if hasattr(opts, "lookup_value") else None
            if v is not None:
                page = v.get_string()
        except Exception:
            page = None
        emit("command_line", argv=args, page=page)
        self.activate()
        return 0

    def do_activate(self):
        self.count += 1
        emit("activate", count=self.count,
             xdg_activation_token=os.environ.get("XDG_ACTIVATION_TOKEN"),
             desktop_startup_id=os.environ.get("DESKTOP_STARTUP_ID"),
             gio_launched_desktop_file=os.environ.get("GIO_LAUNCHED_DESKTOP_FILE"),
             gio_launched_desktop_file_pid=os.environ.get("GIO_LAUNCHED_DESKTOP_FILE_PID"),
             wayland=os.environ.get("WAYLAND_DISPLAY"),
             dbus=os.environ.get("DBUS_SESSION_BUS_ADDRESS"),
             home=os.environ.get("HOME"),
             xdg_config=os.environ.get("XDG_CONFIG_HOME"),
             xdg_cache=os.environ.get("XDG_CACHE_HOME"),
             xdg_runtime=os.environ.get("XDG_RUNTIME_DIR"),
             state_directory=os.environ.get("STATE_DIRECTORY"))
        if self.win is None:
            self.win = Gtk.ApplicationWindow(application=self, title="gorca Settings")
            self.win.set_default_size(640, 420)
            box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
            lbl = Gtk.Label(label="P13 activation stub")
            lbl.update_property([Gtk.AccessibleProperty.LABEL], ["P13 activation stub"])
            self.entry = Gtk.Entry()
            self.entry.update_property([Gtk.AccessibleProperty.LABEL], ["P13 probe entry"])
            self.entry.connect("changed", lambda e: emit("changed", text=e.get_text()))
            ks = Gtk.EventControllerKey()
            ks.set_propagation_phase(Gtk.PropagationPhase.CAPTURE)
            ks.connect("key-pressed", self.on_key)
            self.win.add_controller(ks)
            box.append(lbl)
            box.append(self.entry)
            self.win.set_child(box)
        self.win.present()
        GLib.idle_add(self.focus_entry)

    def focus_entry(self):
        if self.entry is not None:
            self.entry.grab_focus()
        return False

    def on_key(self, ctrl, keyval, keycode, state):
        emit("key", keyval=keyval, keycode=keycode)
        return False


if __name__ == "__main__":
    emit("start", argv=list(sys.argv), ppid=os.getppid())
    app = App()
    rc = app.run(list(sys.argv))
    emit("exit", rc=rc)
    sys.exit(rc)
'''

HOLDER_SRC = r'''#!/usr/bin/python3
"""Focus-holder window for the P13 activation spike."""
import gi
gi.require_version("Gtk", "4.0")
from gi.repository import Gtk


def activate(app):
    win = Gtk.ApplicationWindow(application=app, title="P13 Holder")
    win.set_default_size(500, 300)
    b = Gtk.Box()
    b.append(Gtk.Label(label="holder"))
    win.set_child(b)
    win.present()


app = Gtk.Application(application_id="org.gorca.P13Holder")
app.connect("activate", activate)
app.run(None)
'''

PROBE_SRC = r'''#!/usr/bin/python3
"""Inside-unit probe for the gorca.service sandbox: env, Python deps, writes, bus, Wayland."""
import json
import os
import socket
import traceback

out = {"uid": os.getuid(), "env": {k: os.environ.get(k) for k in (
    "DBUS_SESSION_BUS_ADDRESS", "DBUS_SYSTEM_BUS_ADDRESS", "WAYLAND_DISPLAY", "XDG_RUNTIME_DIR",
    "XDG_SESSION_TYPE", "HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME",
    "XDG_STATE_HOME", "TMPDIR", "STATE_DIRECTORY", "CONFIGURATION_DIRECTORY", "CACHE_DIRECTORY",
    "AT_SPI_BUS_ADDRESS", "XDG_ACTIVATION_TOKEN", "GORCA_HARNESS_DIR")}}
try:
    import gi
    gi.require_version("Gtk", "4.0")
    gi.require_version("Adw", "1")
    from gi.repository import Gtk, Adw, Gio, GLib
    out["gtk"] = "%d.%d.%d" % (Gtk.get_major_version(), Gtk.get_minor_version(), Gtk.get_micro_version())
    out["adw"] = "%d.%d.%d" % (Adw.get_major_version(), Adw.get_minor_version(), Adw.get_micro_version())
except Exception:
    out["gtk_error"] = traceback.format_exc()


def try_write(path, data="x"):
    try:
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as f:
            f.write(data)
        return {"ok": True, "exists": os.path.exists(path)}
    except Exception as e:
        return {"ok": False, "err": "%s: %s" % (type(e).__name__, e)}


home = os.environ.get("HOME", "")
cfg = os.environ.get("XDG_CONFIG_HOME", os.path.join(home, ".config"))
cache = os.environ.get("XDG_CACHE_HOME", os.path.join(home, ".cache"))
state = os.environ.get("XDG_STATE_HOME", os.path.join(home, ".local/state"))
rt = os.environ.get("XDG_RUNTIME_DIR", "")
out["writes"] = {
    "home": try_write(os.path.join(home, "p13-write-test")),
    "xdg_config": try_write(os.path.join(cfg, "p13-write-test")),
    "xdg_config_gorca": try_write(os.path.join(cfg, "gorca", "p13-write-test")),
    "configuration_directory": try_write(os.path.join(os.environ.get("CONFIGURATION_DIRECTORY", "/nonexistent"), "p13-write-test")),
    "xdg_state": try_write(os.path.join(state, "p13-write-test")),
    "state_directory": try_write(os.path.join(os.environ.get("STATE_DIRECTORY", "/nonexistent"), "p13-write-test")),
    "xdg_cache": try_write(os.path.join(cache, "p13-write-test")),
    "cache_directory": try_write(os.path.join(os.environ.get("CACHE_DIRECTORY", "/nonexistent"), "p13-write-test")),
    "xdg_runtime": try_write(os.path.join(rt, "p13-write-test")),
    "tmpdir": try_write(os.path.join(os.environ.get("TMPDIR", "/tmp"), "p13-write-test")),
    "dev_shm": try_write("/dev/shm/p13-write-test-%d" % os.getpid()),
}
try:
    os.unlink("/dev/shm/p13-write-test-%d" % os.getpid())
except OSError:
    pass

try:
    conn = Gio.DBusConnection.new_for_address_sync(
        os.environ["DBUS_SESSION_BUS_ADDRESS"],
        Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,
        None, None)
    r = conn.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "ListNames",
                       None, None, Gio.DBusCallFlags.NONE, 2000, None)
    names = r.unpack()[0]
    out["session_bus"] = {"ok": True, "has_shell": "org.gnome.Shell" in names, "n_names": len(names)}
    conn.close_sync(None)
except Exception as e:
    out["session_bus"] = {"ok": False, "err": "%s: %s" % (type(e).__name__, e)}

try:
    wl = os.environ.get("WAYLAND_DISPLAY", "")
    p = wl if wl.startswith("/") else os.path.join(rt, wl)
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.settimeout(2)
    s.connect(p)
    s.close()
    out["wayland_socket"] = {"ok": True, "path": p}
except Exception as e:
    out["wayland_socket"] = {"ok": False, "err": "%s: %s" % (type(e).__name__, e)}

out["proc_read"] = {}
for pid in ("1", str(os.getppid())):
    try:
        out["proc_read"][pid] = {"exe": os.readlink("/proc/%s/exe" % pid),
                                 "stat": bool(open("/proc/%s/stat" % pid).read())}
    except Exception as e:
        out["proc_read"][pid] = "%s: %s" % (type(e).__name__, e)

print(json.dumps(out, indent=1))
'''

LAUNCHER_SRC = r'''#!/bin/sh
# Runs inside the gorca-like unit: models the daemon spawning gorca-settings.
set -u
STUB="$1"
export P13_LOG="$STATE_DIRECTORY/p13-stub.log"
export P13_STATUS="$STATE_DIRECTORY/p13-status.json"
/usr/bin/python3 "$STUB" >"$STATE_DIRECTORY/child.out" 2>&1 &
child=$!
echo "$child" > "$STATE_DIRECTORY/child.pid"
wait "$child"
'''

# The exact gorca.service properties (contrib/systemd/gorca.service). PrivateTmp is toggled by
# the caller because the private session's whole world lives under /tmp in this rig.
UNIT_PROPS = [
    "--property=ProtectSystem=strict",
    "--property=ProtectKernelTunables=yes",
    "--property=ProtectKernelModules=yes",
    "--property=ProtectControlGroups=yes",
    "--property=NoNewPrivileges=yes",
    "--property=RestrictSUIDSGID=yes",
    "--property=RestrictNamespaces=yes",
    "--property=LockPersonality=yes",
    "--property=RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK",
    "--property=SystemCallArchitectures=native",
    "--property=StateDirectory=gorca",
    "--property=StateDirectoryMode=0700",
    "--property=ConfigurationDirectory=gorca",
    "--property=CacheDirectory=gorca",
]


class Spike:
    def __init__(self, outdir: str | None):
        self.outdir = outdir
        self.conns: dict[str, Gio.DBusConnection] = {}
        self.pids: set[int] = set()        # recorded PIDs this test started (direct or from logs)
        self.pgids: set[int] = set()       # recorded process groups this test started
        self.results: dict = {}
        self.checks: list[dict] = []
        self.log: list[str] = []

    # ---- logging / checks ----------------------------------------------------------------
    def say(self, msg: str) -> None:
        line = "[%s] %s" % (time.strftime("%H:%M:%S"), msg)
        self.log.append(line)
        print(line, flush=True)

    def check(self, name: str, ok: bool, detail) -> bool:
        self.checks.append({"name": name, "ok": bool(ok), "detail": detail})
        self.say("CHECK %-46s %s %s" % (name, "PASS" if ok else "FAIL", json.dumps(detail)[:240] if not isinstance(detail, str) else detail[:240]))
        return bool(ok)

    # ---- D-Bus peers ---------------------------------------------------------------------
    def conn(self, addr: str) -> Gio.DBusConnection:
        if addr not in self.conns:
            self.conns[addr] = Gio.DBusConnection.new_for_address_sync(
                addr, Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,
                None, None)
        return self.conns[addr]

    def call(self, addr: str, dest: str, path: str, iface: str, method: str, variant=None, timeout=4000):
        try:
            r = self.conn(addr).call_sync(dest, path, iface, method, variant, None, Gio.DBusCallFlags.NONE, timeout, None)
            return r.unpack()
        except GLib.Error as e:
            return ("ERR", e.message)

    def scall(self, dest, path, iface, method, variant=None, timeout=4000):
        return self.call(SESSION, dest, path, iface, method, variant, timeout)

    def acall(self, dest, path, iface, method, variant=None, timeout=4000):
        return self.call(A11Y, dest, path, iface, method, variant, timeout)

    def shell_eval(self, js: str, timeout=5000):
        return self.scall("org.gnome.Shell", "/org/gnome/Shell", "org.gnome.Shell", "Eval",
                          GLib.Variant("(s)", (js,)), timeout)

    def jsval(self, js: str):
        r = self.shell_eval(js)
        if r and r[0] is True:
            v = r[1]
            for _ in range(3):
                if not isinstance(v, str):
                    break
                try:
                    v = json.loads(v)
                except Exception:
                    break
            return v
        return r

    # ---- Shell / windows -----------------------------------------------------------------
    def windows(self):
        v = self.jsval(
            "JSON.stringify(global.get_window_actors().map(a=>({t:a.meta_window.get_title(),"
            "app:a.meta_window.get_wm_class(),f:a.meta_window.has_focus(),id:a.meta_window.get_id(),"
            "x:a.meta_window.get_frame_rect().x,y:a.meta_window.get_frame_rect().y,"
            "w:a.meta_window.get_frame_rect().width,h:a.meta_window.get_frame_rect().height})))")
        return v if isinstance(v, list) else []

    def focus_title(self):
        return self.jsval("global.display.focus_window ? global.display.focus_window.get_title() : ''")

    def wait(self, pred, timeout=15.0, every=0.15):
        end = time.time() + timeout
        while time.time() < end:
            val = pred()
            if val:
                return val
            time.sleep(every)
        return None

    def window_present(self, title="gorca Settings"):
        return any(w.get("t") == title for w in self.windows())

    def holder_activate(self):
        """Focus the holder deterministically through Shell (pointer-click focus in a headless
        Shell proved timing-dependent; Main.activateWindow sets the focused window reliably)."""
        self.shell_eval(
            "(()=>{let wa=global.get_window_actors().find(a=>a.meta_window.get_title()==='P13 Holder');"
            "if(wa) Main.activateWindow(wa.meta_window, global.get_current_time()); return 0})()")
        time.sleep(0.25)
        return self.focus_title()

    # ---- Mutter RemoteDesktop keyboard ---------------------------------------------------
    def rd_start(self):
        r = self.scall("org.gnome.Mutter.RemoteDesktop", "/org/gnome/Mutter/RemoteDesktop",
                       "org.gnome.Mutter.RemoteDesktop", "CreateSession")
        if not (isinstance(r, tuple) and len(r) == 1 and isinstance(r[0], str)):
            raise RuntimeError("RemoteDesktop CreateSession failed: %r" % (r,))
        self.rd = r[0]
        time.sleep(0.5)  # the session object is exported asynchronously
        s = self.scall("org.gnome.Mutter.RemoteDesktop", self.rd,
                       "org.gnome.Mutter.RemoteDesktop.Session", "Start")
        if isinstance(s, tuple) and len(s) == 2 and s[0] == "ERR":
            raise RuntimeError("RemoteDesktop Start failed: %r" % (s,))

    def key(self, code: int, down: bool):
        S_ = "org.gnome.Mutter.RemoteDesktop.Session"
        self.scall("org.gnome.Mutter.RemoteDesktop", self.rd, S_, "NotifyKeyboardKeycode",
                   GLib.Variant("(ub)", (code, down)))

    def tap(self, code: int):
        self.key(code, True)
        time.sleep(0.03)
        self.key(code, False)
        time.sleep(0.05)

    # ---- AT-SPI ----------------------------------------------------------------------------
    def states_of(self, words):
        out = []
        for i, w in enumerate(words):
            for b in range(32):
                if w >> b & 1:
                    idx = i * 32 + b
                    out.append(STATE_NAMES[idx] if idx < len(STATE_NAMES) else "state%d" % idx)
        return out

    def a11y_inspect(self, pid: int):
        r = self.acall("org.a11y.atspi.Registry", "/org/a11y/atspi/accessible/root", ACC, "GetChildren")
        if not (isinstance(r, tuple) and len(r) == 1 and isinstance(r[0], list)):
            return {"error": "registry GetChildren: %r" % (r,)}
        app = None
        for bus, path in r[0]:
            p = self.acall("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                           "GetConnectionUnixProcessID", GLib.Variant("(s)", (bus,)))
            if p == (pid,):
                app = (bus, path)
                break
        if not app:
            return {"error": "no a11y app for pid %s" % pid}
        out = {"bus": app[0], "nodes": [], "window_active": False, "entry_focused": False, "entry_text": None}

        def walk(path, depth):
            st = self.acall(app[0], path, ACC, "GetState")
            role = self.acall(app[0], path, ACC, "GetRoleName")
            role = role[0] if isinstance(role, tuple) and len(role) == 1 else role
            nm = self.acall(app[0], path, "org.freedesktop.DBus.Properties", "Get",
                            GLib.Variant("(ss)", (ACC, "Name")))
            if isinstance(nm, tuple) and len(nm) == 1:
                v = nm[0]
                while isinstance(v, tuple) and len(v) == 1:
                    v = v[0]
                nm = v
            states = self.states_of(st[0]) if isinstance(st, tuple) and len(st) == 1 else []
            node = {"role": role, "name": nm,
                    "states": [s for s in states if s in ("focused", "active", "showing", "editable", "sensitive", "visible")]}
            if role in ("application", "window", "frame", "label", "text box", "entry"):
                out["nodes"].append(node)
            if role in ("window", "frame") and ("active" in states or "focused" in states):
                out["window_active"] = True
            if role in ("text box", "entry"):
                if "focused" in states:
                    out["entry_focused"] = True
                cnt = self.acall(app[0], path, "org.a11y.atspi.Text", "CharacterCount")
                if isinstance(cnt, tuple) and len(cnt) == 1 and isinstance(cnt[0], int):
                    n = min(cnt[0], 200)
                    txt = self.acall(app[0], path, "org.a11y.atspi.Text", "GetText",
                                     GLib.Variant("(ii)", (0, n)))
                    if isinstance(txt, tuple) and len(txt) == 1:
                        out["entry_text"] = txt[0]
            if depth > 0:
                ch = self.acall(app[0], path, ACC, "GetChildren")
                if isinstance(ch, tuple) and len(ch) == 1 and isinstance(ch[0], list):
                    for _cb, cp in ch[0][:30]:
                        walk(cp, depth - 1)

        walk(app[1], 4)
        return out

    # ---- files / processes ---------------------------------------------------------------
    def write_file(self, path: str, content: str, mode=0o644):
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as f:
            f.write(content)
        os.chmod(path, mode)

    def log_lines(self, path=LOG):
        try:
            with open(path) as f:
                return [json.loads(x) for x in f if x.strip()]
        except Exception:
            return []

    def clear_logs(self):
        for p in (LOG, SLOG):
            try:
                open(p, "w").close()
                self.log_lines(p)
            except OSError:
                pass
        for p in (STATUS, SSTATUS):
            try:
                os.unlink(p)
            except OSError:
                pass

    def record_pid(self, pid: int | None):
        if pid and pid > 1:
            self.pids.add(int(pid))

    def kill_pid(self, pid: int | None):
        if not pid:
            return
        try:
            os.kill(pid, signal.SIGTERM)
        except OSError:
            return
        for _ in range(25):
            time.sleep(0.05)
            try:
                os.kill(pid, 0)
            except OSError:
                return
        try:
            os.kill(pid, signal.SIGKILL)
        except OSError:
            pass
        time.sleep(0.1)

    def stub_pid(self, logpath=LOG):
        for rec in reversed(self.log_lines(logpath)):
            if rec.get("kind") == "activate":
                return rec.get("pid")
        return None

    def kill_stub(self, logpath=LOG):
        pid = self.stub_pid(logpath)
        if pid:
            self.kill_pid(pid)
        # also kill any Popen recorded separately (plain spawn)
        for p in list(self.pids):
            try:
                os.kill(p, signal.SIGTERM)
            except OSError:
                self.pids.discard(p)
                continue
            time.sleep(0.2)
            try:
                os.kill(p, 0)
            except OSError:
                self.pids.discard(p)
        self.wait(lambda: not self.window_present(), 5.0)

    def stop_pgid(self, pid: int):
        try:
            os.killpg(pid, signal.SIGTERM)
        except OSError:
            return
        for _ in range(30):
            time.sleep(0.05)
            try:
                os.killpg(pid, 0)
            except OSError:
                return
        try:
            os.killpg(pid, signal.SIGKILL)
        except OSError:
            pass

    # ---- desktop / probes ----------------------------------------------------------------
    def desktop_path(self, name="org.gorca.Settings.desktop"):
        return os.path.join(os.environ["XDG_DATA_HOME"], "applications", name)

    def write_desktop(self, dbus_activatable: bool, name="org.gorca.Settings.desktop"):
        path = self.desktop_path(name)
        self.write_file(path,
                        "[Desktop Entry]\nType=Application\nName=gorca Settings\nName[ru]=Настройки gorca\n"
                        "Exec=/usr/bin/python3 %s\nDBusActivatable=%s\nStartupNotify=true\n"
                        "Icon=preferences-desktop\nCategories=Settings;Accessibility;\n"
                        % (STUB, "true" if dbus_activatable else "false"))
        return path

    def gjs_launch(self, desktop_path: str, tag: str):
        """Gio.DesktopAppInfo.launch from a gjs probe; the child may inherit gjs's stdout, so the
        probe result goes to a file and gjs stdio goes to a file (not a capture pipe)."""
        result_file = os.path.join(WORK, "gjs-%s.json" % tag)
        log_file = os.path.join(WORK, "gjs-%s.log" % tag)
        js = ("const Gio = imports.gi.Gio; const GLib = imports.gi.GLib;"
              "let i = Gio.DesktopAppInfo.new_from_filename(ARGV[0]);"
              "let ok = true; let err = '';"
              "try { ok = i.launch([], null); } catch (e) { ok = false; err = String(e); }"
              "GLib.file_set_contents(ARGV[1], JSON.stringify({dbus: i.get_boolean('DBusActivatable'), ok: ok, err: err}));")
        with open(log_file, "w") as lg:
            r = subprocess.run(["gjs", "-c", js, desktop_path, result_file],
                               stdout=lg, stderr=subprocess.STDOUT, timeout=20)
        try:
            with open(result_file) as f:
                res = json.load(f)
        except Exception:
            res = {"raw_rc": r.returncode, "log": open(log_file).read()[:400]}
        return res

    # ---- launch-path helpers ---------------------------------------------------------------
    def run_launch_case(self, tag: str, launch, *, expect_token=None, key_check=True, settle=1.0,
                        read_log=LOG, timeout=10.0):
        """Focus holder, run launch(), inspect the launched window/AT-SPI/key delivery."""
        holder = self.holder_activate()
        self.clear_logs()
        t0 = time.time()
        launch_res = launch()
        appeared = self.wait(lambda: self.window_present(), timeout)
        if not appeared:
            return {"tag": tag, "holder_focus": holder, "appeared": False, "launch_res": launch_res,
                    "dt": round(time.time() - t0, 2)}
        time.sleep(settle)
        wins = self.windows()
        gw = [w for w in wins if w.get("t") == "gorca Settings"]
        pid = self.stub_pid(read_log)
        if pid:
            self.record_pid(pid)
        rec = {"tag": tag, "holder_focus": holder, "appeared": True, "launch_res": launch_res,
               "dt": round(time.time() - t0, 2), "wm_class": gw[0].get("app") if gw else None,
               "focused": bool(gw and gw[0].get("f")), "focus_title": self.focus_title(),
               "log": self.log_lines(read_log)[-4:]}
        act = [x for x in self.log_lines(read_log) if x.get("kind") == "activate"]
        rec["activate"] = act[-1] if act else None
        if expect_token is True:
            rec["token_ok"] = bool(act and act[-1].get("xdg_activation_token"))
        elif expect_token is False:
            rec["token_ok"] = bool(act and not act[-1].get("xdg_activation_token"))
        rec["shell_app"] = self.jsval(
            "JSON.stringify((()=>{let a=Shell.AppSystem.get_default().lookup_app('org.gorca.Settings.desktop');"
            "return a?{state:a.get_state(),n:a.get_n_windows(),pids:a.get_pids()}:null})())")
        if pid:
            rec["a11y"] = self.a11y_inspect(pid)
            if key_check and rec["a11y"].get("entry_focused"):
                self.tap(30)  # KEY_A via RemoteDesktop
                time.sleep(0.4)
                rec["key_status"] = None
                try:
                    with open(STATUS if read_log == LOG else SSTATUS) as f:
                        rec["key_status"] = json.load(f).get("text")
                except OSError:
                    pass
                rec["a11y_after_key"] = self.a11y_inspect(pid)
        return rec

    # ---- systemd sandbox phase --------------------------------------------------------------
    def start_systemd(self, runtime_dir: str, env: dict, wait_bus: bool = True):
        log = os.path.join(WORK, "systemd-%s.log" % os.path.basename(runtime_dir))
        p = subprocess.Popen(["/usr/lib/systemd/systemd", "--user"], env=env,
                             stdout=open(log, "ab"), stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL,
                             start_new_session=True)
        self.pgids.add(p.pid)
        end = time.time() + 10
        while time.time() < end:
            if os.path.exists(os.path.join(runtime_dir, "systemd", "private")):
                break
            if p.poll() is not None:
                break
            time.sleep(0.05)
        if wait_bus:
            # Register on the private session bus before any client (systemd-run) uses the name.
            end = time.time() + 10
            while time.time() < end:
                r = subprocess.run(["gdbus", "call", "--session", "--dest", "org.freedesktop.DBus",
                                    "--object-path", "/org/freedesktop/DBus", "--method",
                                    "org.freedesktop.DBus.GetNameOwner", "org.freedesktop.systemd1"],
                                   env=env, capture_output=True, text=True, timeout=10)
                if r.returncode == 0:
                    return p
                time.sleep(0.05)
            raise RuntimeError("systemd --user did not own org.freedesktop.systemd1: " + open(log).read()[-800:])
        # Minimal env: wait until systemctl talks to the manager over its XDG_RUNTIME_DIR.
        end = time.time() + 10
        while time.time() < end:
            r = subprocess.run(["systemctl", "--user", "show-environment"], env=env,
                               capture_output=True, text=True, timeout=10)
            if r.returncode == 0:
                return p
            time.sleep(0.05)
        raise RuntimeError("systemd --user (minimal env) not ready: " + open(log).read()[-800:])

    def stop_systemd(self, p):
        self.stop_pgid(p.pid)
        self.pgids.discard(p.pid)

    def sandbox_phase(self):
        res = {}
        # Full-env nested manager: inherits the private session env like the GNOME session's
        # manager (dbus.socket ExecStartPost imports DBUS_SESSION_BUS_ADDRESS; gnome-session
        # imports display env).
        sdp = self.start_systemd(os.environ["XDG_RUNTIME_DIR"], os.environ.copy())
        envout = subprocess.run(["systemctl", "--user", "show-environment"], env=os.environ.copy(),
                                capture_output=True, text=True, timeout=10).stdout
        res["manager_env"] = {"dbus": "DBUS_SESSION_BUS_ADDRESS=" in envout,
                              "wayland": "WAYLAND_DISPLAY=" in envout}
        # Probe unit with gorca.service properties. PrivateTmp=no: in this rig the whole private
        # world (sockets, HOME, scripts) lives under /tmp, which PrivateTmp hides; a separate
        # PrivateTmp=yes unit below verifies the private-/tmp effect.
        cmd = ["systemd-run", "--user", "--quiet", "--wait", "--pipe", "--collect",
               "--unit=p13-probe-%d" % os.getpid(), *UNIT_PROPS, "--property=PrivateTmp=no",
               "/usr/bin/python3", PROBE]
        r = subprocess.run(cmd, env=os.environ.copy(), capture_output=True, text=True, timeout=40)
        try:
            res["probe"] = json.loads(r.stdout)
        except Exception:
            res["probe"] = {"error": "rc=%s out=%r err=%r" % (r.returncode, r.stdout[:300], r.stderr[:300])}
        # PrivateTmp=yes: verify separate /tmp and that /usr deps still import.
        cmd = ["systemd-run", "--user", "--quiet", "--wait", "--pipe", "--collect",
               "--unit=p13-ptmp-%d" % os.getpid(), *UNIT_PROPS, "--property=PrivateTmp=yes",
               "/usr/bin/python3", "-c",
               "import os,gi;gi.require_version('Gtk','4.0');gi.require_version('Adw','1');"
               "from gi.repository import Gtk,Adw;"
               "print('gtk',Gtk.get_minor_version(),'adw',Adw.get_major_version(),"
               "'tmp_entries',sorted(os.listdir('/tmp'))[:5],"
               "'rt_visible',os.path.exists(os.environ.get('XDG_RUNTIME_DIR','/nonexistent')),"
               "'root_tmp_visible',os.path.exists(os.path.join(os.environ.get('TMPDIR','/nonexistent'))))"]
        r = subprocess.run(cmd, env=os.environ.copy(), capture_output=True, text=True, timeout=40)
        res["private_tmp"] = {"rc": r.returncode, "out": r.stdout.strip()[:500], "err": r.stderr[:300]}

        # GUI child launched from inside the sandboxed unit (models daemon spawning gorca-settings)
        self.write_file(LAUNCHER, LAUNCHER_SRC, 0o755)
        hp = subprocess.Popen(["/usr/bin/python3", HOLDER], stdout=subprocess.DEVNULL,
                              stderr=subprocess.DEVNULL, start_new_session=True)
        self.pgids.add(hp.pid)
        self.wait(lambda: any(x.get("t") == "P13 Holder" for x in self.windows()), 15)
        time.sleep(0.8)
        self.holder_activate()
        shutil.rmtree(STATE, ignore_errors=True)
        self.clear_logs()
        unit = "p13-gui-%d" % os.getpid()
        cmd = ["systemd-run", "--user", "--quiet", "--collect", "--unit=" + unit,
               *UNIT_PROPS, "--property=PrivateTmp=no", "/bin/sh", LAUNCHER, STUB]
        r = subprocess.run(cmd, env=os.environ.copy(), capture_output=True, text=True, timeout=20)
        appeared = None
        if r.returncode == 0:
            appeared = self.wait(lambda: self.window_present(), 15)
        time.sleep(1.0)
        gui = {"unit": unit, "start_rc": r.returncode, "start_err": r.stderr.strip()[:300], "appeared": bool(appeared),
               "windows": self.windows(), "focus_title": self.focus_title(),
               "log": self.log_lines(SLOG)[-3:]}
        child_pid = None
        try:
            with open(os.path.join(STATE, "child.pid")) as f:
                child_pid = int(f.read().strip())
            self.record_pid(child_pid)
        except Exception as e:
            gui["child_pid_error"] = str(e)
        if child_pid:
            try:
                st = open("/proc/%d/status" % child_pid).read()
                gui["child_status"] = {l.split(":")[0]: l.split(":", 1)[1].strip() for l in st.splitlines()
                                       if l.split(":")[0] in ("NoNewPrivs", "Seccomp", "NSpid")}
                gui["cgroup"] = open("/proc/%d/cgroup" % child_pid).read().strip()
                gui["ro_mounts"] = sum(1 for l in open("/proc/%d/mountinfo" % child_pid).read().splitlines() if " ro," in l)
            except Exception as e:
                gui["proc_error"] = str(e)
            gui["a11y"] = self.a11y_inspect(child_pid)
            if not gui["a11y"].get("entry_focused"):
                gui["activate_via_shell"] = self.shell_eval(
                    "(()=>{let a=Shell.AppSystem.get_default().lookup_app('org.gorca.Settings.desktop');"
                    "let ws=a ? a.get_windows() : [];"
                    "if(ws.length) { Main.activateWindow(ws[0], global.get_current_time()); return 'app-win'; }"
                    "let w=global.get_window_actors().find(a=>a.meta_window.get_title()==='gorca Settings');"
                    "if(w) { Main.activateWindow(w.meta_window, global.get_current_time()); return 'actor'; }"
                    "return 'none'})()")
                time.sleep(0.8)
                gui["focus_after_shell_activate"] = self.focus_title()
                gui["a11y_after_shell_activate"] = self.a11y_inspect(child_pid)
            self.tap(30)
            time.sleep(0.5)
            try:
                with open(SSTATUS) as f:
                    gui["key_status"] = json.load(f).get("text")
            except OSError:
                pass
            gui["a11y_after_key"] = self.a11y_inspect(child_pid)
        stop = subprocess.run(["systemctl", "--user", "stop", unit], env=os.environ.copy(),
                              capture_output=True, text=True, timeout=15)
        time.sleep(0.8)
        gui["stop_rc"] = stop.returncode
        gui["child_alive_after_unit_stop"] = bool(child_pid and os.path.exists("/proc/%d" % child_pid))
        if gui["child_alive_after_unit_stop"]:
            self.kill_pid(child_pid)
        res["gui_child"] = gui
        self.stop_pgid(hp.pid)
        self.pgids.discard(hp.pid)
        self.kill_pid(child_pid)

        self.stop_systemd(sdp)
        time.sleep(0.5)
        # Minimal-env manager: what systemd itself supplies without any session environment.
        run2 = os.path.join(ROOT, "run2")
        os.makedirs(run2, mode=0o700, exist_ok=True)
        env2 = {"PATH": "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin", "HOME": os.environ["HOME"],
                "XDG_RUNTIME_DIR": run2, "LANG": os.environ.get("LANG", "C.UTF-8")}
        sdp2 = self.start_systemd(run2, env2, wait_bus=False)
        r = subprocess.run(["systemd-run", "--user", "--quiet", "--wait", "--pipe", "--collect",
                            "--unit=p13-min-%d" % os.getpid(), "/usr/bin/python3", "-c",
                            "import os,json;print(json.dumps({k:os.environ.get(k) for k in "
                            "('DBUS_SESSION_BUS_ADDRESS','WAYLAND_DISPLAY','XDG_RUNTIME_DIR','HOME',"
                            "'XDG_CONFIG_HOME','XDG_SESSION_TYPE','XDG_ACTIVATION_TOKEN','GTK_MODULES',"
                            "'QT_ACCESSIBILITY')}))"],
                           env=env2, capture_output=True, text=True, timeout=20)
        try:
            minimal = json.loads(r.stdout)
        except Exception:
            minimal = {"rc": r.returncode, "out": r.stdout[:300], "err": r.stderr[:300]}
        res["minimal_env_unit"] = minimal
        self.stop_systemd(sdp2)
        return res

    # ---- real gorca-helper@gorca activation (nested private test-rig) ----------------------
    def helper_phase(self):
        """Run the real extension in a nested private headless Shell (test-rig.sh), call its
        ActivateApp D-Bus method from an allow-listed caller, and return the probe observations.
        No Shell.Eval is used in the nested world."""
        res = {}
        rig = os.path.join(WORK, "helper-rig")
        shutil.rmtree(rig, ignore_errors=True)
        rig_out = os.path.join(WORK, "helper-rig.out")
        out_f = open(rig_out, "wb")
        p = subprocess.Popen(["setsid", RIG_SH, rig], stdout=out_f, stderr=subprocess.STDOUT,
                             stdin=subprocess.DEVNULL, start_new_session=True)
        self.pgids.add(p.pid)
        try:
            def rig_ready():
                if not (os.path.exists(os.path.join(rig, "env")) and
                        os.path.exists(os.path.join(rig, "shell.log"))):
                    return False
                try:
                    return "owns org.gorca.ShellHelper" in open(os.path.join(rig, "shell.log")).read()
                except OSError:
                    return False

            if not self.wait(rig_ready, 60, 0.3):
                log = ""
                try:
                    log = open(os.path.join(rig, "shell.log")).read()[-1200:]
                except OSError:
                    pass
                raise RuntimeError("nested test-rig did not start; shell.log tail: %s" % log)
            envp = {}
            with open(os.path.join(rig, "env")) as f:
                for line in f:
                    line = line.strip()
                    if "=" in line:
                        k, v = line.split("=", 1)
                        envp[k] = v
            nwork = os.path.join(rig, "work")
            os.makedirs(nwork, exist_ok=True)
            nstub = os.path.join(nwork, "stub_app.py")
            nholder = os.path.join(nwork, "holder.py")
            self.write_file(nstub, STUB_SRC, 0o755)
            self.write_file(nholder, HOLDER_SRC, 0o755)
            apps = os.path.join(rig, "data", "applications")
            os.makedirs(apps, exist_ok=True)
            self.write_file(os.path.join(apps, "org.gorca.Settings.desktop"),
                            "[Desktop Entry]\nType=Application\nName=gorca Settings\n"
                            "Exec=/usr/bin/python3 %s\nDBusActivatable=false\nStartupNotify=true\n"
                            "Icon=preferences-desktop\n" % nstub)
            self.write_file(os.path.join(apps, "org.gorca.P13Holder.desktop"),
                            "[Desktop Entry]\nType=Application\nName=P13 Holder\n"
                            "Exec=/usr/bin/python3 %s\nDBusActivatable=false\n" % nholder)
            self.write_file(os.path.join(apps, "org.gorca.BadExec.desktop"),
                            "[Desktop Entry]\nType=Application\nName=Bad Exec\n"
                            "Exec=/usr/bin/python3 %s %%U\nDBusActivatable=false\n" % nstub)
            env = {
                "PATH": os.environ.get("PATH", "/usr/local/bin:/usr/bin:/bin"),
                "LANG": os.environ.get("LANG", "C.UTF-8"),
                "LC_ALL": os.environ.get("LC_ALL", "C.UTF-8"),
                "GSETTINGS_BACKEND": "keyfile",
                "XDG_SESSION_TYPE": "wayland",
                "TMPDIR": os.path.join(rig, "tmp"),
                "P13_WORK": nwork,
                "DBUS_SESSION_BUS_ADDRESS": envp.get("BUS", envp.get("DBUS_SESSION_BUS_ADDRESS", "")),
                "DBUS_SYSTEM_BUS_ADDRESS": envp.get("DBUS_SYSTEM_BUS_ADDRESS", ""),
                "AT_SPI_BUS_ADDRESS": envp.get("A11Y", envp.get("AT_SPI_BUS_ADDRESS", "")),
                "WAYLAND_DISPLAY": envp.get("WL", ""),
                "HOME": envp.get("HOME", ""),
                "XDG_RUNTIME_DIR": envp.get("XDG_RUNTIME_DIR", envp.get("RT", "")),
                "XDG_CONFIG_HOME": envp.get("XDG_CONFIG_HOME", ""),
                "XDG_DATA_HOME": envp.get("XDG_DATA_HOME", ""),
                "XDG_CACHE_HOME": envp.get("XDG_CACHE_HOME", ""),
                "XDG_STATE_HOME": envp.get("XDG_STATE_HOME", ""),
            }
            jsonout = os.path.join(nwork, "probe.json")
            t0 = time.time()
            r = subprocess.run([os.path.join(rig, "py-a"), HELPER_PROBE, jsonout], env=env,
                               capture_output=True, text=True, timeout=110)
            res["probe_rc"] = r.returncode
            res["probe_stdout"] = r.stdout[-2000:]
            res["probe_stderr"] = r.stderr[-2000:]
            res["dt"] = round(time.time() - t0, 2)
            try:
                with open(jsonout) as f:
                    res["probe"] = json.load(f)
            except Exception as e:
                res["probe"] = {"error": "%s: %s" % (type(e).__name__, e)}
        finally:
            try:
                subprocess.run([TEARDOWN_SH, rig], capture_output=True, timeout=15)
            except Exception:
                pass
            try:
                p.wait(timeout=15)
            except Exception:
                self.stop_pgid(p.pid)
            self.pgids.discard(p.pid)
            out_f.close()
        return res

    # ---- main -------------------------------------------------------------------------------
    def run(self):
        self.say("private root %s (WAYLAND_DISPLAY=%s)" % (ROOT, os.environ.get("WAYLAND_DISPLAY")))
        self.write_file(STUB, STUB_SRC, 0o755)
        self.write_file(HOLDER, HOLDER_SRC, 0o755)
        self.write_file(PROBE, PROBE_SRC, 0o755)
        h = self.shell_eval("Main.overview.hide(); 1")
        if not (isinstance(h, tuple) and len(h) == 2 and h[0] is True):
            raise RuntimeError("Shell.Eval failed (%r): run with tools/private-session.sh --unsafe" % (h,))
        self.rd_start()
        self.tap(42)  # user activity (Shift), harmless
        hp = subprocess.Popen(["/usr/bin/python3", HOLDER], stdout=subprocess.DEVNULL,
                              stderr=subprocess.DEVNULL, start_new_session=True)
        self.pgids.add(hp.pid)
        self.wait(lambda: any(x.get("t") == "P13 Holder" for x in self.windows()), 15)
        time.sleep(0.8)
        self.say("holder focus: %r" % self.holder_activate())

        info = {"env": {k: os.environ.get(k) for k in (
            "GORCA_HARNESS_DIR", "DBUS_SESSION_BUS_ADDRESS", "WAYLAND_DISPLAY", "XDG_RUNTIME_DIR",
            "HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME", "TMPDIR")}}

        # --- (a) .desktop + Gio.AppInfo.launch from gjs --------------------------------
        self.write_desktop(True, "org.gorca.SettingsDBus.desktop")
        self.clear_logs()
        self.holder_activate()
        a1 = self.gjs_launch(self.desktop_path("org.gorca.SettingsDBus.desktop"), "dbusact-true")
        time.sleep(1.5)
        info["a1_gio_dbusactivatable_true"] = {
            "gjs": a1, "pids_logged": [x.get("pid") for x in self.log_lines() if x.get("kind") == "activate"],
            "window": self.window_present(), "focus": self.focus_title(),
            "activate_name_nonrunning": self.scall("org.gorca.Settings", "/org/gorca/Settings",
                                                   "org.freedesktop.Application", "Activate",
                                                   GLib.Variant("(a{sv})", ({},))),
        }
        # Clean up if a session with a .service were ever able to start it.
        self.kill_stub()

        # main desktop entry with DBusActivatable=false (recommended), wait for Shell AppSystem.
        self.write_desktop(False)
        t_disc = time.time()
        found = self.wait(lambda: bool(self.jsval(
            "Shell.AppSystem.get_default().lookup_app('org.gorca.Settings.desktop') ? 1 : 0")), 20.0, 0.5)
        info["appsystem_discovery_s"] = round(time.time() - t_disc, 2)
        info["appsystem_lookup"] = self.jsval(
            "JSON.stringify((()=>{let a=Shell.AppSystem.get_default().lookup_app('org.gorca.Settings.desktop');"
            "return a?{id:a.get_id(),name:a.get_name()}:null})())")
        self.say("Shell AppSystem discovered desktop entry: %s (%.1fs)" % (bool(found), info["appsystem_discovery_s"]))

        a2_case = self.run_launch_case(
            "a2_gio_dbusactivatable_false",
            lambda: self.gjs_launch(self.desktop_path(), "dbusact-false"), expect_token=False)
        info["a2_gio_dbusactivatable_false"] = {"case": a2_case, "gjs": a2_case.get("launch_res")}
        # The Shell helper path on an app that was started outside the Shell: Shell must associate
        # the window by id (wm_class=org.gorca.Settings) and Main.activateWindow must raise it.
        self.holder_activate()
        act = self.shell_eval(
            "(()=>{let a=Shell.AppSystem.get_default().lookup_app('org.gorca.Settings.desktop');"
            "let ws=a ? a.get_windows() : []; if(!ws.length) return 'no-win';"
            "Main.activateWindow(ws[0], global.get_current_time()); return 'ok '+ws.length})()")
        time.sleep(0.8)
        info["a2_shell_helper_raise"] = {"result": act, "focus": self.focus_title()}
        self.kill_stub()

        # --- (b) Shell.AppSystem activate (JS context a ShellHelper method would use) -----
        # A second desktop id with DBusActivatable=true (same application id/Exec): with no
        # D-Bus .service file on the bus, GApplication DBus-activation cannot start it -- Shell's
        # AppSystem.activate() returns "ok" but no process/window appears (verified here).
        self.write_desktop(True, "org.gorca.SettingsDBus.desktop")
        t_disc2 = time.time()
        self.wait(lambda: bool(self.jsval(
            "Shell.AppSystem.get_default().lookup_app('org.gorca.SettingsDBus.desktop') ? 1 : 0")), 20.0, 0.5)
        info["appsystem_discovery_dbus_true_s"] = round(time.time() - t_disc2, 2)
        info["b_shell_activate_true_no_service"] = self.run_launch_case(
            "b_shell_activate_dbusactivatable_true_no_service",
            lambda: self.shell_eval(
                "(()=>{let a=Shell.AppSystem.get_default().lookup_app('org.gorca.SettingsDBus.desktop');"
                "if(!a) return 'no-app'; a.activate(); return 'ok'})()"),
            expect_token=None, timeout=6.0)
        self.kill_stub()
        info["b_shell_activate_false"] = self.run_launch_case(
            "b_shell_activate_false",
            lambda: self.shell_eval(
                "(()=>{let a=Shell.AppSystem.get_default().lookup_app('org.gorca.Settings.desktop');"
                "if(!a) return 'no-app'; a.activate(); return 'ok'})()"),
            expect_token=True)
        self.kill_stub()

        # --- (c) plain spawn without token ------------------------------------------------
        def plain_launch():
            env = {k: v for k, v in os.environ.items() if k != "XDG_ACTIVATION_TOKEN"}
            p = subprocess.Popen(["/usr/bin/python3", STUB], env=env, stdout=subprocess.DEVNULL,
                                 stderr=subprocess.DEVNULL, start_new_session=True)
            self.pgids.add(p.pid)
            return p.pid
        c_case = self.run_launch_case("c_plain_spawn_no_token", plain_launch, expect_token=False)
        info["c_plain_no_token"] = c_case
        self.kill_stub()

        # --- (e) plain spawn with the token captured from a Shell launch ----------------
        token = None
        for rec in self.log_lines():
            if rec.get("kind") == "activate" and rec.get("xdg_activation_token"):
                token = rec["xdg_activation_token"]
        for rec in self.log_lines(SLOG):
            if rec.get("kind") == "activate" and rec.get("xdg_activation_token"):
                token = rec["xdg_activation_token"]
        if not token:
            # launch via Shell once more to capture a fresh token
            self.kill_stub()
            self.holder_activate()
            self.clear_logs()
            self.shell_eval("(()=>{let a=Shell.AppSystem.get_default().lookup_app('org.gorca.Settings.desktop');"
                            "if(a) a.activate(); return 0})()")
            self.wait(lambda: self.window_present(), 10)
            time.sleep(0.8)
            for rec in self.log_lines():
                if rec.get("kind") == "activate" and rec.get("xdg_activation_token"):
                    token = rec["xdg_activation_token"]
            self.kill_stub()

        def token_launch():
            env = dict(os.environ)
            env["XDG_ACTIVATION_TOKEN"] = token or ""
            p = subprocess.Popen(["/usr/bin/python3", STUB], env=env, stdout=subprocess.DEVNULL,
                                 stderr=subprocess.DEVNULL, start_new_session=True)
            self.pgids.add(p.pid)
            return p.pid
        info["e_plain_with_token"] = {"token": token, "case": self.run_launch_case(
            "e_plain_with_token", token_launch, expect_token=True)}
        self.kill_stub()

        # --- single instance + re-activation ---------------------------------------------
        self.clear_logs()
        self.holder_activate()
        self.shell_eval("(()=>{let a=Shell.AppSystem.get_default().lookup_app('org.gorca.Settings.desktop');"
                        "if(a) a.activate(); return 0})()")
        self.wait(lambda: self.window_present(), 10)
        time.sleep(1.0)
        pids_first = [x.get("pid") for x in self.log_lines() if x.get("kind") == "activate"]
        pid_first = pids_first[0] if pids_first else None
        self.record_pid(pid_first)
        self.say("single instance launched pid=%s focus=%r" % (pid_first, self.focus_title()))
        self.clear_logs()
        self.holder_activate()
        p2 = subprocess.Popen(["/usr/bin/python3", STUB, "--page", "speech"], env=os.environ.copy(),
                              stdout=open(os.path.join(WORK, "second.log"), "ab"),
                              stderr=subprocess.STDOUT, start_new_session=True)
        self.pgids.add(p2.pid)
        try:
            p2.wait(timeout=8)
        except subprocess.TimeoutExpired:
            pass
        time.sleep(1.0)
        info["single_instance"] = {
            "first_pid": pid_first,
            "second_exit": p2.returncode,
            "log": self.log_lines(),
            "focus_after_second": self.focus_title(),
            "windows": self.windows(),
            "app": self.jsval(
                "JSON.stringify((()=>{let a=Shell.AppSystem.get_default().lookup_app('org.gorca.Settings.desktop');"
                "return a?{state:a.get_state(),n:a.get_n_windows(),pids:a.get_pids()}:null})())"),
        }
        self.pgids.discard(p2.pid)

        react = []
        app_lookup = "let a=Shell.AppSystem.get_default().lookup_app('org.gorca.Settings.desktop');"
        cases = [
            ("app_activate", app_lookup + "a.activate(); return 'ok'"),
            ("app_activate_window", app_lookup + "let ws=a.get_windows(); if(!ws.length) return 'no-win'; a.activate_window(ws[0], global.get_current_time()); return 'ok'"),
            ("main_activate_window", app_lookup + "let ws=a.get_windows(); if(!ws.length) return 'no-win'; Main.activateWindow(ws[0], global.get_current_time()); return 'ok'"),
            ("dbus_application_activate", None),
            ("second_gio_launch", None),
        ]
        for name, js in cases:
            self.holder_activate()
            before = self.focus_title()
            self.clear_logs()
            if name == "dbus_application_activate":
                r = self.scall("org.gorca.Settings", "/org/gorca/Settings", "org.freedesktop.Application",
                               "Activate", GLib.Variant("(a{sv})", ({},)))
            elif name == "second_gio_launch":
                r = self.gjs_launch(self.desktop_path(), "reactivate")
            else:
                r = self.shell_eval("(()=>{%s})()" % js)
            time.sleep(1.0)
            rec = {"case": name, "holder_before": before, "focus_after": self.focus_title(),
                   "result": r, "log": [x.get("kind") for x in self.log_lines()]}
            react.append(rec)
            self.say("reactivate %-28s holder=%r focus=%r res=%r" % (name, before, rec["focus_after"], r))
        info["reactivation"] = react
        # final focus via Main.activateWindow on the already running app
        self.holder_activate()
        self.shell_eval("(()=>{let a=Shell.AppSystem.get_default().lookup_app('org.gorca.Settings.desktop');"
                        "let ws=a ? a.get_windows() : []; if(ws.length) Main.activateWindow(ws[0], global.get_current_time()); return 0})()")
        time.sleep(0.8)
        info["reactivation_main_activate_focus"] = self.focus_title()
        self.kill_stub()

        # --- real gorca-helper@gorca in a nested private headless shell -------------------
        try:
            info["helper"] = self.helper_phase()
        except Exception:
            info["helper"] = {"error": traceback.format_exc()}

        # --- systemd user-unit sandbox ----------------------------------------------------
        try:
            info["sandbox"] = self.sandbox_phase()
        except Exception:
            info["sandbox"] = {"error": traceback.format_exc()}

        self.stop_pgid(hp.pid)
        self.pgids.discard(hp.pid)
        self.results = info
        self.evaluate(info)
        return info

    def evaluate(self, info):
        a1 = info.get("a1_gio_dbusactivatable_true", {})
        self.check("A1 DBusActivatable=true Gio launch does not start", not a1.get("window") and not a1.get("pids_logged"), {
            "window": a1.get("window"), "pids": a1.get("pids_logged"), "gjs": a1.get("gjs")})
        nrun = a1.get("activate_name_nonrunning")
        self.check("A1 Activate on unowned name -> ServiceUnknown",
                   isinstance(nrun, tuple) and len(nrun) == 2 and "ServiceUnknown" in str(nrun[1]), nrun)
        a2 = info.get("a2_gio_dbusactivatable_false", {}).get("case", {})
        self.check("A2 Gio launch (DBusActivatable=false) spawns window", a2.get("appeared") and a2.get("wm_class") == "org.gorca.Settings",
                   {"appeared": a2.get("appeared"), "wm_class": a2.get("wm_class")})
        self.check("A2 no XDG_ACTIVATION_TOKEN", a2.get("token_ok") is True, a2.get("activate"))
        self.check("A2 keyboard focus + key reaches entry (a11y)", a2.get("focused") and a2.get("a11y", {}).get("entry_focused")
                   and (a2.get("key_status") == "a" or a2.get("a11y_after_key", {}).get("entry_text") == "a"),
                   {"focused": a2.get("focused"), "a11y": a2.get("a11y"), "key_status": a2.get("key_status")})
        sa = a2.get("shell_app") or {}
        apr = info.get("a2_gio_dbusactivatable_false", {}).get("case", {}).get("activate", {}).get("pid")
        self.check("A2 Shell AppSystem associates the window (RUNNING, pid)",
                   sa.get("state") == 2 and sa.get("n") == 1 and apr in (sa.get("pids") or []),
                   {"shell_app": sa, "pid": apr})
        hr = info.get("a2_shell_helper_raise", {})
        self.check("A2 helper raises an app started outside Shell",
                   bool(hr.get("result")) and hr.get("focus") == "gorca Settings", hr)
        bt = info.get("b_shell_activate_true_no_service", {})
        self.check("B Shell launch DBusActivatable=true w/o .service does not start",
                   bt.get("appeared") is False and bool(bt.get("launch_res")),
                   {"appeared": bt.get("appeared"), "launch_res": bt.get("launch_res")})
        b = info.get("b_shell_activate_false", {})
        self.check("b_shell_activate_false supplies XDG_ACTIVATION_TOKEN", b.get("token_ok") is True, b.get("activate"))
        self.check("b_shell_activate_false focuses and key reaches entry",
                   b.get("focused") and b.get("a11y", {}).get("entry_focused")
                   and (b.get("key_status") == "a" or b.get("a11y_after_key", {}).get("entry_text") == "a"),
                   {"focused": b.get("focused"), "a11y": b.get("a11y"), "key_status": b.get("key_status")})
        c = info.get("c_plain_no_token", {})
        self.check("C plain spawn launches (headless focus)", c.get("appeared") and c.get("focused") and c.get("token_ok") is True,
                   {"appeared": c.get("appeared"), "focused": c.get("focused"), "token_ok": c.get("token_ok")})
        e = info.get("e_plain_with_token", {}).get("case", {})
        self.check("E plain spawn passes XDG_ACTIVATION_TOKEN", e.get("token_ok") is True and bool(info.get("e_plain_with_token", {}).get("token")),
                   {"token": info.get("e_plain_with_token", {}).get("token"), "activate": e.get("activate")})
        si = info.get("single_instance", {})
        act_kinds = [x.get("kind") for x in si.get("log", [])]
        self.check("single instance: second --page forwards, exits 0",
                   si.get("second_exit") == 0 and "command_line" in act_kinds and "exit" in act_kinds,
                   {"exit": si.get("second_exit"), "kinds": act_kinds})
        react = {r["case"]: r for r in info.get("reactivation", [])}
        self.check("reactivate: Shell App.activate does not raise", react.get("app_activate", {}).get("focus_after") == "P13 Holder",
                   react.get("app_activate", {}))
        self.check("reactivate: Main.activateWindow raises", react.get("main_activate_window", {}).get("focus_after") == "gorca Settings",
                   react.get("main_activate_window", {}))
        self.check("reactivate: D-Bus Application.Activate does not raise",
                   react.get("dbus_application_activate", {}).get("focus_after") == "P13 Holder",
                   react.get("dbus_application_activate", {}))
        self.check("reactivate: second Gio launch does not raise",
                   react.get("second_gio_launch", {}).get("focus_after") == "P13 Holder",
                   react.get("second_gio_launch", {}))
        hp = info.get("helper", {})
        hprobe = hp.get("probe", {})
        steps = hprobe.get("steps", {}) if isinstance(hprobe, dict) else {}
        if hp.get("error") or hprobe.get("fatal") or hprobe.get("error"):
            self.check("helper phase runs", False, {"error": hp.get("error"), "probe": hprobe,
                                                    "stderr": hp.get("probe_stderr")})
        else:
            self.check("helper Ping version 4", hprobe.get("ping") == 4, hprobe.get("ping"))
            self.check("helper Capabilities includes activate", "activate" in (hprobe.get("caps_active") or []),
                       hprobe.get("caps_active"))
            lh = steps.get("launch_holder", {})
            rh = steps.get("raise_holder_to_focus", {})
            self.check("helper launches a second allow-listed app",
                       lh.get("action") == "launched" and lh.get("page") == "none"
                       and rh.get("action") == "raised" and bool(rh.get("window"))
                       and steps.get("holder_focus_after_raise") == "P13 Holder",
                       {"launch": lh, "raise": rh, "focus": steps.get("holder_focus_after_raise")})
            lp = steps.get("launch_page", {})
            lpr = lp.get("reply", {})
            self.check("helper launch with page -> launched/scheduled",
                       lpr.get("action") == "launched" and lpr.get("window") == 0 and lpr.get("page") == "scheduled",
                       lpr)
            act = lp.get("activate") or {}
            self.check("helper Shell launch supplied an activation token", bool(act.get("xdg_activation_token")),
                       {"token": act.get("xdg_activation_token"), "pid": act.get("pid")})
            self.check("helper page forwarded to freshly launched Settings",
                       bool(lp.get("command_line")) and lp.get("focused") == "gorca Settings",
                       {"command_line": lp.get("command_line"), "focused": lp.get("focused"),
                        "windows": lp.get("windows")})
            r1 = steps.get("raise_nopage", {})
            self.check("helper raises existing Settings window",
                       r1.get("action") == "raised" and bool(r1.get("window")) and r1.get("page") == "none"
                       and steps.get("raise_nopage_focus") == "gorca Settings", r1)
            r3 = steps.get("raise_holder", {})
            self.check("helper raises existing Holder window",
                       r3.get("action") == "raised" and r3.get("page") == "none"
                       and steps.get("raise_holder_focus") == "P13 Holder", r3)
            r2 = steps.get("raise_settings_page", {})
            self.check("helper raises Settings from Holder with page -> sent",
                       r2.get("action") == "raised" and bool(r2.get("window")) and r2.get("page") == "sent"
                       and steps.get("raise_settings_page_focus") == "gorca Settings"
                       and bool(steps.get("raise_settings_page_cmd")),
                       {"reply": r2, "focus": steps.get("raise_settings_page_focus"),
                        "command_line": steps.get("raise_settings_page_cmd")})
            r3b = steps.get("raise_holder_again", {})
            self.check("helper raises Holder again",
                       r3b.get("action") == "raised" and r3b.get("page") == "none"
                       and steps.get("raise_holder_again_focus") == "P13 Holder", r3b)
            r4 = steps.get("raise_settings_again", {})
            self.check("helper raises Settings again",
                       r4.get("action") == "raised" and steps.get("raise_settings_again_focus") == "gorca Settings",
                       r4)
            self.check("helper denies caller without activate cap",
                       "AccessDenied" in steps.get("deny_no_cap", {}).get("err", ""), steps.get("deny_no_cap"))
            self.check("helper denies app not in the rule allowlist",
                       "AccessDenied" in steps.get("deny_app", {}).get("err", ""), steps.get("deny_app"))
            self.check("helper rejects invalid page and desktop id",
                       "bad-args:" in steps.get("bad_page", {}).get("err", "")
                       and "bad-args:" in steps.get("bad_desktop_id", {}).get("err", ""),
                       {"page": steps.get("bad_page"), "id": steps.get("bad_desktop_id")})
            self.check("helper maps unknown app -> no-app",
                       "no-app:" in steps.get("no_such_app", {}).get("err", ""), steps.get("no_such_app"))
            self.check("helper refuses page forwarding with Exec field codes",
                       "bad-args:" in steps.get("bad_exec", {}).get("err", ""), steps.get("bad_exec"))
            acts = [x for x in (hprobe.get("stub_log") or []) if x.get("kind") == "activate"]
            self.check("helper single-instance: Settings primary is the only process",
                       len(acts) >= 1 and len({x.get("pid") for x in acts}) == 1,
                       {"activates": len(acts), "pids": sorted({x.get("pid") for x in acts})})
        sb = info.get("sandbox", {})
        probe = sb.get("probe", {})
        if "error" in probe:
            self.check("sandbox probe runs", False, probe.get("error"))
        else:
            env = probe.get("env", {})
            w = probe.get("writes", {})
            self.check("sandbox: DBUS/WAYLAND visible in unit", bool(env.get("DBUS_SESSION_BUS_ADDRESS")) and bool(env.get("WAYLAND_DISPLAY")),
                       {"dbus": env.get("DBUS_SESSION_BUS_ADDRESS"), "wayland": env.get("WAYLAND_DISPLAY")})
            self.check("sandbox: GTK4 4.18 / Adw 1.7 import", probe.get("gtk", "").startswith("4.18") and probe.get("adw", "").startswith("1.7"),
                       {"gtk": probe.get("gtk"), "adw": probe.get("adw"), "gtk_error": probe.get("gtk_error")})
            self.check("sandbox: HOME/XDG/RT read-only; gorca dirs writable",
                       (not w.get("home", {}).get("ok")) and (not w.get("xdg_config", {}).get("ok"))
                       and w.get("configuration_directory", {}).get("ok") and w.get("state_directory", {}).get("ok")
                       and w.get("cache_directory", {}).get("ok") and (not w.get("xdg_runtime", {}).get("ok"))
                       and w.get("xdg_config_gorca", {}).get("ok"),
                       w)
            self.check("sandbox: session bus + Wayland socket reachable",
                       probe.get("session_bus", {}).get("ok") and probe.get("wayland_socket", {}).get("ok"),
                       {"bus": probe.get("session_bus"), "wayland": probe.get("wayland_socket")})
            self.check("sandbox: no XDG_ACTIVATION_TOKEN in unit env", not env.get("XDG_ACTIVATION_TOKEN"), env.get("XDG_ACTIVATION_TOKEN"))
        g = sb.get("gui_child", {})
        self.check("sandbox GUI child: window appears, no token", g.get("appeared") and bool(g.get("log"))
                   and not (g.get("log", [{}])[-1].get("xdg_activation_token") if g.get("log") else True),
                   {"appeared": g.get("appeared"), "log": g.get("log")})
        self.check("sandbox GUI child: helper can focus + key reaches",
                   (g.get("a11y", {}).get("entry_focused") and g.get("key_status") == "a")
                   or (g.get("a11y_after_shell_activate", {}).get("entry_focused") and g.get("key_status") == "a"),
                   {"initial_focused": g.get("a11y", {}).get("entry_focused"), "after_shell": g.get("focus_after_shell_activate"),
                    "key": g.get("key_status"), "a11y": g.get("a11y", {}).get("error")})
        self.check("sandbox GUI child: NoNewPrivs, cgroup=unit, killed on unit stop",
                   g.get("child_status", {}).get("NoNewPrivs") == "1" and bool(g.get("cgroup"))
                   and (str(g.get("unit")) + ".service") in g.get("cgroup", "")
                   and not g.get("child_alive_after_unit_stop"),
                   {"status": g.get("child_status"), "cgroup": g.get("cgroup"),
                    "alive_after_stop": g.get("child_alive_after_unit_stop"), "ro_mounts": g.get("ro_mounts")})
        self.check("sandbox GUI child ro mounts > 0", (g.get("ro_mounts") or 0) > 0, g.get("ro_mounts"))
        m = sb.get("minimal_env_unit", {})
        self.check("minimal env: systemd supplies DBUS_SESSION_BUS_ADDRESS, no WAYLAND/token",
                   isinstance(m, dict) and m.get("DBUS_SESSION_BUS_ADDRESS") == "unix:path=%s/bus" % os.path.join(ROOT, "run2")
                   and m.get("WAYLAND_DISPLAY") is None and m.get("XDG_ACTIVATION_TOKEN") is None,
                   m)

    def cleanup(self):
        for pid in list(self.pgids):
            self.stop_pgid(pid)
        for pid in list(self.pids):
            self.kill_pid(pid)
        # systemd --user creates run/systemd/inaccessible/* with mode 000 / 0555; make the
        # private session's temp root removable by tools/private-session.sh cleanup.
        for base in (os.environ.get("XDG_RUNTIME_DIR", ""), os.path.join(ROOT, "run2")):
            sub = os.path.join(base, "systemd", "inaccessible") if base else ""
            if sub and os.path.isdir(sub):
                subprocess.run(["chmod", "-R", "u+rwX", sub], capture_output=True)
                try:
                    os.chmod(sub, 0o700)
                except OSError:
                    pass
        for c in self.conns.values():
            try:
                c.close_sync(None)
            except Exception:
                pass

    def write_output(self):
        if not self.outdir:
            return
        os.makedirs(self.outdir, exist_ok=True)
        summary = {
            "date": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
            "checks": self.checks,
            "all_passed": all(c["ok"] for c in self.checks),
            "results": self.results,
            "log": self.log,
        }
        with open(os.path.join(self.outdir, "p13_activation.json"), "w") as f:
            json.dump(summary, f, indent=1, default=str)
        with open(os.path.join(self.outdir, "p13_activation.log"), "w") as f:
            f.write("\n".join(self.log) + "\n")


def main():
    ap = argparse.ArgumentParser(description="P-13 activation/focus spike (private session only)")
    ap.add_argument("--out", help="directory for p13_activation.json and .log")
    a = ap.parse_args()
    spike = Spike(a.out)
    rc = 1
    try:
        spike.run()
        rc = 0 if all(c["ok"] for c in spike.checks) else 1
    except Exception:
        spike.say("ERROR:\n" + traceback.format_exc())
        spike.results["error"] = traceback.format_exc()
    finally:
        try:
            spike.cleanup()
        finally:
            spike.write_output()
    passed = sum(1 for c in spike.checks if c["ok"])
    spike.say("P13: %d/%d checks passed%s" % (passed, len(spike.checks), "" if rc == 0 else " (FAILED)"))
    sys.exit(rc)


if __name__ == "__main__":
    main()
