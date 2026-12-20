#!/usr/bin/python3
"""P13 helper phase probe: runs as $W/py-a inside a nested test-rig private shell.

Exercises the real gorca-helper@gorca ActivateApp D-Bus method (no Shell.Eval) and writes
its observations as JSON to argv[1].
"""
import json
import os
import sys
import time
import traceback

import gi
gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib

HELPER = "org.gorca.ShellHelper"
HPATH = "/org/gorca/ShellHelper"
HIFACE = "org.gorca.ShellHelper"
SETTINGS = "org.gorca.Settings.desktop"
HOLDER = "org.gorca.P13Holder.desktop"
BADEXEC = "org.gorca.BadExec.desktop"
NOSUCH = "org.gorca.NoSuch.desktop"
WORK = os.environ.get("P13_WORK", os.path.dirname(os.path.abspath(__file__)))
STUBLOG = os.path.join(WORK, "stub.log")
CFG = os.path.join(os.environ.get("XDG_CONFIG_HOME", ""), "gorca", "shell-helper.json")


def unpack_dict(v):
    out = {}
    for i in range(v.n_children()):
        e = v.get_child_value(i)
        out[e.get_child_value(0).get_string()] = e.get_child_value(1).unpack()
    return out


def unpack_list_dicts(v):
    out = []
    for i in range(v.n_children()):
        out.append(unpack_dict(v.get_child_value(i)))
    return out


class Probe:
    def __init__(self):
        self.conn = Gio.DBusConnection.new_for_address_sync(
            os.environ["DBUS_SESSION_BUS_ADDRESS"],
            Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT
            | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,
            None, None)
        self.res = {"steps": {}, "errors": []}

    def call(self, dest, path, iface, method, variant=None, rtype=None, timeout=4000):
        try:
            r = self.conn.call_sync(dest, path, iface, method, variant, rtype,
                                    Gio.DBusCallFlags.NONE, timeout, None)
            return r
        except GLib.Error as e:
            return ("ERR", e.message)

    def hcall(self, method, variant=None, rtype=None):
        return self.call(HELPER, HPATH, HIFACE, method, variant, rtype)

    def err_of(self, r):
        if isinstance(r, tuple) and len(r) >= 2 and r[0] == "ERR":
            return r[1]
        return None

    def log_lines(self):
        try:
            with open(STUBLOG) as f:
                return [json.loads(x) for x in f if x.strip()]
        except Exception:
            return []

    def windows(self):
        r = self.hcall("GetWindows", None, GLib.VariantType("(aa{sv})"))
        if isinstance(r, tuple) and r[0] == "ERR":
            return []
        return unpack_list_dicts(r.get_child_value(0))

    def focused(self):
        w = [x for x in self.windows() if x.get("focused")]
        return w[0].get("title") if w else ""

    def wait(self, pred, timeout=10.0, every=0.15):
        end = time.time() + timeout
        while time.time() < end:
            try:
                v = pred()
                if v:
                    return v
            except Exception:
                pass
            time.sleep(every)
        return None

    def wait_focus(self, title, timeout=10.0):
        def ok():
            cur = self.focused()
            return cur if cur == title else None
        return self.wait(ok, timeout)

    def rule_update(self, caps, apps):
        with open(CFG) as f:
            cfg = json.load(f)
        rules = cfg.get("allowed", [])
        exe = os.path.realpath("/proc/self/exe")
        target = None
        for r in rules:
            if r.get("exe") == exe:
                target = r
                break
        if target is None:
            if not rules:
                rules.append({"exe": exe, "cgroup": ""})
            target = rules[0]
        target["caps"] = caps
        target["apps"] = apps
        tmp = CFG + ".p13tmp"
        with open(tmp, "w") as f:
            json.dump({"allowed": rules}, f)
        os.chmod(tmp, 0o600)
        os.replace(tmp, CFG)
        time.sleep(0.02)

    def activate(self, desktop, page=""):
        r = self.hcall("ActivateApp", GLib.Variant("(ss)", (desktop, page)),
                       GLib.VariantType("(a{sv})"))
        e = self.err_of(r)
        if e is not None:
            return {"err": e}
        return unpack_dict(r.get_child_value(0))

    def await_helper(self):
        def ok():
            r = self.hcall("Ping", None, GLib.VariantType("(u)"))
            return not (isinstance(r, tuple) and r[0] == "ERR")
        return bool(self.wait(ok, 12.0, 0.2))

    def await_desktop(self, desktop, page=""):
        """Call ActivateApp until the Shell AppSystem has discovered the desktop entry."""
        last = None
        end = time.time() + 15.0
        while time.time() < end:
            last = self.activate(desktop, page)
            if "err" not in last or "no-app:" not in last.get("err", ""):
                return last
            time.sleep(0.4)
        return last

    def run(self):
        self.res["ping"] = (lambda r: r.unpack()[0] if not (isinstance(r, tuple) and r[0] == "ERR") else r)(
            self.hcall("Ping", None, GLib.VariantType("(u)")))
        caps = self.hcall("Capabilities", None, GLib.VariantType("(as)"))
        self.res["caps"] = list(caps.unpack()[0]) if not (isinstance(caps, tuple) and caps[0] == "ERR") else caps
        self.res["helper_ready"] = self.await_helper()
        self.res["exe"] = os.path.realpath("/proc/self/exe")

        # 1. Launch the holder first, then raise it to establish a focused window (the headless
        # Shell started with no active window; Main.activateWindow focuses deterministically).
        self.rule_update(["capture", "pointer", "activate"], [SETTINGS, HOLDER, BADEXEC, NOSUCH])
        self.res["caps_active"] = list(
            self.hcall("Capabilities", None, GLib.VariantType("(as)")).unpack()[0])
        self.res["steps"]["launch_holder"] = self.await_desktop(HOLDER, "")
        self.res["steps"]["holder_window"] = self.wait(
            lambda: next((w for w in self.windows() if w.get("title") == "P13 Holder"), None), 10)
        self.res["steps"]["raise_holder_to_focus"] = self.activate(HOLDER, "")
        self.res["steps"]["holder_focus_after_raise"] = self.wait_focus("P13 Holder", 5)

        # 2. Fresh launch with a page: Shell AppSystem.activate + bounded page forwarding.
        launch = self.await_desktop(SETTINGS, "speech")
        self.res["steps"]["launch_page"] = {"reply": launch}
        if "err" not in launch:
            self.res["steps"]["launch_page"]["focused"] = self.wait_focus("gorca Settings", 10)
            self.res["steps"]["launch_page"]["command_line"] = self.wait(
                lambda: next((x for x in self.log_lines()
                              if x.get("kind") == "command_line" and x.get("page") == "speech"), None), 10)
            self.res["steps"]["launch_page"]["activate"] = next(
                (x for x in self.log_lines() if x.get("kind") == "activate"), None)
            self.res["steps"]["launch_page"]["windows"] = self.windows()

        # 3. Existing windows: raise, no page; then alternate with a page.
        self.res["steps"]["raise_nopage"] = self.activate(SETTINGS, "")
        self.res["steps"]["raise_nopage_focus"] = self.wait_focus("gorca Settings", 5)

        self.res["steps"]["raise_holder"] = self.activate(HOLDER, "")
        self.res["steps"]["raise_holder_focus"] = self.wait_focus("P13 Holder", 5)

        self.res["steps"]["raise_settings_page"] = self.activate(SETTINGS, "general")
        self.res["steps"]["raise_settings_page_focus"] = self.wait_focus("gorca Settings", 5)
        self.res["steps"]["raise_settings_page_cmd"] = self.wait(
            lambda: next((x for x in self.log_lines()
                          if x.get("kind") == "command_line" and x.get("page") == "general"), None), 6)

        self.res["steps"]["raise_holder_again"] = self.activate(HOLDER, "")
        self.res["steps"]["raise_holder_again_focus"] = self.wait_focus("P13 Holder", 5)

        self.res["steps"]["raise_settings_again"] = self.activate(SETTINGS, "")
        self.res["steps"]["raise_settings_again_focus"] = self.wait_focus("gorca Settings", 5)

        # 4. Policy and argument errors.
        self.rule_update(["capture", "pointer"], [SETTINGS, HOLDER])
        self.res["steps"]["deny_no_cap"] = self.activate(SETTINGS, "")
        self.rule_update(["capture", "pointer", "activate"], [HOLDER])
        self.res["steps"]["deny_app"] = self.activate(SETTINGS, "")
        self.rule_update(["capture", "pointer", "activate"], [SETTINGS, HOLDER, BADEXEC, NOSUCH])
        self.res["steps"]["bad_page"] = self.activate(SETTINGS, "bad page")
        self.res["steps"]["bad_desktop_id"] = self.activate("not a desktop id", "")
        self.res["steps"]["no_such_app"] = self.activate(NOSUCH, "")
        # Exec with field code: allowed app, page forwarding must be refused before launch.
        bad = {}
        end = time.time() + 12
        while time.time() < end:
            bad = self.activate(BADEXEC, "speech")
            if "no-app:" not in bad.get("err", ""):
                break
            time.sleep(0.4)
        self.res["steps"]["bad_exec"] = bad
        self.res["steps"]["windows_end"] = self.windows()
        self.res["stub_log"] = self.log_lines()
        return self.res


def main():
    out = sys.argv[1]
    res = {}
    try:
        res = Probe().run()
    except Exception:
        res["fatal"] = traceback.format_exc()
    with open(out, "w") as f:
        json.dump(res, f, indent=1, default=str)
    print(json.dumps({k: res[k] for k in res if k not in ("stub_log", "steps")})[:1000])
    print(json.dumps(res.get("steps", {}))[:2000])


if __name__ == "__main__":
    main()
