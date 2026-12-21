#!/usr/bin/python3
"""dual_app.py - one synthetic application exposed through AT-SPI and the AccessKit socket.

The N2 acceptance fixture (ADR-0014 section 13.4): a single process speaks the AT-SPI2 D-Bus
protocol (reusing tests/harness/fakeapp.py) and connects to the gorca AccessKit producer socket
(contract v1 JSON frames). SO_PEERCRED on the socket and the a11y bus credentials both resolve
to this process's pid/start, so the core's verified-identity dedupe sees the same application
from both connectors.

Run ONLY inside tools/private-session.sh (GORCA_PRIVATE_SESSION=1, private /tmp/gorca-h.* bus and
socket paths). Control channel: JSON lines on stdin, replies/events on stdout.
"""
import argparse
import copy
import importlib.util
import json
import os
import socket
import struct
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", "..", ".."))


def load_fakeapp():
    path = os.path.join(REPO, "tests", "harness", "fakeapp.py")
    spec = importlib.util.spec_from_file_location("gorca_fakeapp", path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


fa = load_fakeapp()
import dbus  # noqa: E402
from dbus.mainloop.glib import DBusGMainLoop  # noqa: E402
from gi.repository import GLib  # noqa: E402

MAGIC = b"GAK1"
WIRE_VERSION = 1
KIND_HELLO = 1
KIND_UPDATE = 2
KIND_ACTION = 10
KIND_CLOSE = 11

ROLE_MAP = {
    fa.R_APP: "application",
    fa.R_FRAME: "window",
    fa.R_PANEL: "panel",
    fa.R_LABEL: "label",
    fa.R_ENTRY: "text_input",
    fa.R_CHECK: "check_box",
    fa.R_BUTTON: "button",
    fa.R_TEXT: "multiline_text_input",
    40: "password_input",
}


def out(obj):
    sys.stdout.write(json.dumps(obj, separators=(",", ":")) + "\n")
    sys.stdout.flush()


def die(msg):
    sys.stderr.write("dual_app: %s\n" % msg)
    sys.exit(70)


class AkTree:
    """The contract-v1 tree side of the same application."""

    def __init__(self, app_name, toolkit, records, root=1, focus=None):
        self.app_name = app_name
        self.toolkit = toolkit
        self.records = {r["id"]: r for r in records}
        self.root = root
        self.focus = focus
        self.tree_id = 1
        self.sent_full = False
        self.sock = None
        self.buf = b""
        self.watch = None
        self.closed = True

    def encode(self, kind, payload):
        body = json.dumps(payload, separators=(",", ":")).encode()
        return MAGIC + struct.pack("<HBBI", WIRE_VERSION, kind, 0, len(body)) + body

    def send(self, kind, payload):
        if self.sock is None:
            return False
        frame = self.encode(kind, payload)
        view = memoryview(frame)
        while view:
            try:
                n = self.sock.send(view)
                view = view[n:]
            except BlockingIOError:
                time.sleep(0.001)
            except OSError:
                self._drop()
                return False
        return True

    def connect(self, path, timeout=5.0):
        if self.sock is not None:
            return True
        end = time.monotonic() + timeout
        while True:
            s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            try:
                s.connect(path)
                s.setblocking(False)
                self.sock = s
                break
            except OSError:
                s.close()
                if time.monotonic() >= end:
                    return False
                time.sleep(0.02)
        self.closed = False
        self.watch = GLib.io_add_watch(
            self.sock.fileno(), GLib.IO_IN | GLib.IO_HUP | GLib.IO_ERR, self._readable
        )
        return True

    def _drop(self):
        if self.watch is not None:
            GLib.source_remove(self.watch)
            self.watch = None
        if self.sock is not None:
            try:
                self.sock.close()
            except OSError:
                pass
            self.sock = None
        self.closed = True
        self.buf = b""

    def close(self):
        if self.sock is not None:
            self.send(KIND_CLOSE, {})
        self._drop()

    def _readable(self, fd, _cond):
        try:
            data = self.sock.recv(65536)
        except BlockingIOError:
            return True
        except OSError:
            self._drop()
            return False
        if not data:
            self._drop()
            return False
        self.buf += data
        while len(self.buf) >= 12:
            if self.buf[:4] != MAGIC:
                self._drop()
                return False
            ver, kind, _flags, length = struct.unpack("<HBBI", self.buf[4:12])
            if ver != WIRE_VERSION or len(self.buf) < 12 + length:
                if len(self.buf) < 12 + length:
                    return True
                self._drop()
                return False
            body = self.buf[12:12 + length]
            self.buf = self.buf[12 + length:]
            if kind == KIND_ACTION:
                try:
                    action = json.loads(body)
                except ValueError:
                    action = {"raw": True}
                out({"event": "action", "action": action})
        return True

    def hello(self):
        payload = {"protocol": 1, "app_name": self.app_name, "toolkit": self.toolkit}
        return self.send(KIND_HELLO, payload)

    def full_update(self):
        update = {
            "tree": {
                "id": self.tree_id,
                "root": self.root,
                "app_name": self.app_name,
                "toolkit": self.toolkit,
                "scale": 1.0,
                "full": True,
            },
            "nodes": [self.with_focus(self.records[i], self.focus) for i in sorted(self.records)],
            "removed": [],
        }
        if self.focus is not None:
            update["focus"] = self.focus
        ok = self.send(KIND_UPDATE, update)
        self.sent_full = True
        return ok

    def with_focus(self, record, focus):
        rec = copy.deepcopy(record)
        states = [s for s in rec.get("states", []) if s != "FOCUSED"]
        if focus == rec["id"]:
            states.append("FOCUSED")
        if states:
            rec["states"] = states
        else:
            rec.pop("states", None)
        return rec

    def focus_update(self, old, new):
        nodes = []
        if old is not None and old != new and old in self.records:
            nodes.append(self.with_focus(self.records[old], new))
        if new in self.records:
            nodes.append(self.with_focus(self.records[new], new))
        update = {"nodes": nodes, "focus": new, "removed": []}
        self.focus = new
        return self.send(KIND_UPDATE, update)


def records_from_app(app, app_name, toolkit):
    """Map the fakeapp AT-SPI tree to the AccessKit contract (same ids and labels)."""
    records = []
    for n in app.nodes:
        if n is None or n.id == 0:
            continue
        rec = {
            "id": n.id,
            "role": ROLE_MAP.get(n.role, "generic"),
            "label": n.name,
            "children": list(n.children),
        }
        states = []
        if fa.S_FOCUSABLE in n.states:
            states.append("FOCUSABLE")
        if fa.S_FOCUSED in n.states:
            states.append("FOCUSED")
        if fa.S_CHECKED in n.states:
            states.append("TOGGLED")
        if 16 in n.states:
            states.append("MODAL")
        if states:
            rec["states"] = states
        if rec["role"] == "check_box":
            rec["props"] = {"toggled": "on" if fa.S_CHECKED in n.states else "off"}
        if n.role in (fa.R_BUTTON,) or n.role == fa.R_CHECK:
            acts = [a for a in n.actions if a in ("click", "focus", "blur", "select")]
            if not acts:
                acts = ["click"]
            rec["actions"] = acts
        if n.text is not None:
            rec["text"] = {
                "value": n.text,
                "caret": max(0, min(n.caret, len(n.text))),
                "selections": [],
            }
            if rec["role"] in ("text_input", "multiline_text_input", "password_input"):
                rec["value"] = {"text": n.text}
        records.append(rec)
    return records


def static_records(scenario, label, value):
    if scenario == "password":
        chars = len(value)
        return [
            {
                "id": 1, "role": "dialog", "label": "Sign in",
                "states": ["MODAL"], "children": [2, 3],
            },
            {
                "id": 2, "role": "password_input", "label": label,
                "states": ["FOCUSABLE", "REQUIRED"], "value": {"text": value},
                "text": {"value": value, "caret": chars, "selections": []},
                "children": [],
            },
            {
                "id": 3, "role": "button", "label": "Unlock",
                "states": ["FOCUSABLE"], "actions": ["click"], "children": [],
            },
        ]
    if scenario == "sensitive":
        return [
            {"id": 1, "role": "window", "label": "Seahorse", "children": [2]},
            {
                "id": 2, "role": "button", "label": label,
                "states": ["FOCUSABLE"], "actions": ["click"], "children": [],
            },
        ]
    if scenario == "web":
        return [
            {"id": 1, "role": "window", "label": "Browser", "children": [2]},
            {
                "id": 2, "role": "text_input", "label": "Address",
                "states": ["FOCUSABLE"], "children": [],
            },
        ]
    raise ValueError("unknown static scenario %r" % scenario)


class DualApp:
    def __init__(self, args):
        self.args = args
        self.loop = GLib.MainLoop()
        self.atspi_conn = None
        self.atspi_app = None
        self.atspi_registered = False
        self.ak = None
        self.buf = b""
        self.next_emit_ns = 0

    def setup_atspi(self):
        DBusGMainLoop(set_as_default=True)
        conn = dbus.bus.BusConnection(fa.a11y_address())
        ns = argparse.Namespace(
            scenario=self.args.scenario, name=self.args.name, seed=1, nodes=1000,
            fanout=10, tree_text=False, storm_rate=0, storm_mix="children=1", storm_duration=0,
            hang="", hang_methods="", hang_after=0, malformed="", term_rows=24, term_cols=80,
            term_fps=60, term_gen=0, term_trim=False, term_charcount_quirk=True,
            no_register=False, own_shell_name=False,
        )
        app = fa.App(ns, conn)
        app.loop = self.loop
        if self.args.scenario == "form":
            fa.build_form(app)
        elif self.args.scenario == "text":
            fa.build_text(app)
        else:
            fa.build_form(app)
        cls = fa.build_service_class(app)
        cls(conn, fa.BASE)
        cls(conn, fa.CACHE_PATH)
        self.atspi_conn = conn
        self.atspi_app = app

    def register_atspi(self, on_done):
        if self.atspi_registered:
            on_done(True)
            return

        def ok(ret):
            self.atspi_app.desktop_ref = (str(ret[0]), str(ret[1]))
            self.atspi_registered = True
            on_done(True)

        def err(e):
            out({"event": "error", "where": "Socket.Embed", "error": str(e)})
            on_done(False)

        self.atspi_conn.call_async(
            "org.a11y.atspi.Registry", fa.ROOT, fa.I + "Socket", "Embed", "(so)",
            (dbus.Struct((self.atspi_app.unique, fa.ROOT), signature="so"),),
            ok, err, timeout=10,
        )

    def build_ak(self):
        scenario = self.args.scenario
        if scenario in ("password", "sensitive", "web"):
            records = static_records(scenario, self.args.canary_label, self.args.canary_value)
            focus = None
        elif self.atspi_app is not None:
            records = records_from_app(
                self.atspi_app, self.args.name, self.args.toolkit or "gtk4"
            )
            focus = self.atspi_app.focus_id
        else:
            raise RuntimeError("no AT-SPI tree for scenario %r" % scenario)
        toolkit = self.args.toolkit or ("gecko" if scenario == "web" else "gtk4")
        self.ak = AkTree(self.args.name, toolkit, records, root=1, focus=focus)
        return self.ak

    def connect_ak(self):
        if self.ak is not None and self.ak.sock is not None:
            return True
        if self.ak is None:
            self.build_ak()
        if not self.ak.connect(self.args.socket):
            out({"event": "error", "where": "ak_connect", "error": "socket not ready"})
            return False
        ok = self.ak.hello() and self.ak.full_update()
        if not ok:
            out({"event": "error", "where": "ak_send", "error": "send failed"})
        return ok

    def focus_node(self, ref):
        scenario = self.args.scenario
        if self.args.mode == "accesskit-only":
            rid = ref if isinstance(ref, int) else None
            if rid is None and self.atspi_app is not None:
                n = self.atspi_app.node(ref)
                rid = n.id if n is not None else None
            if rid is None:
                for rec in self.ak.records.values():
                    if rec.get("label") == ref:
                        rid = rec["id"]
                        break
            if rid is None or rid not in self.ak.records:
                raise ValueError("unknown node %r" % (ref,))
            old = self.ak.focus
            if self.ak.sock is not None:
                self.ak.focus_update(old, rid)
            else:
                self.ak.focus = rid
            self.next_emit_ns = time.monotonic_ns()
            return {"t_emit_ns": self.next_emit_ns, "ak": self.ak.sock is not None}
        if scenario in ("password", "sensitive", "web"):
            raise ValueError("scenario %r needs --mode accesskit-only" % scenario)
        n = self.atspi_app.node(ref)
        if n is None:
            raise ValueError("unknown node %r" % (ref,))
        self.atspi_app.set_focus(n)
        old = self.ak.focus if self.ak is not None else None
        if self.ak is not None:
            # Rebuild the two records from the live AT-SPI nodes so state changes (focused,
            # checked) stay mirrored.
            recs = records_from_app(
                self.atspi_app, self.args.name, self.args.toolkit or "gtk4"
            )
            self.ak.records = {r["id"]: r for r in recs}
            if self.ak.sock is not None:
                self.ak.focus_update(old, n.id)
            else:
                self.ak.focus = n.id
        return {
            "t_emit_ns": self.atspi_app.t_focus_ns,
            "ak": self.ak is not None and self.ak.sock is not None,
        }

    def handle(self, cmd):
        c = cmd.get("cmd")
        if c == "focus":
            return self.focus_node(cmd["node"])
        if c == "connect_ak":
            ok = self.connect_ak()
            out({"event": "ak_connected", "ok": ok, "pid": os.getpid()})
            return {"ak_connected": ok, "pid": os.getpid()}
        if c == "close_ak":
            if self.ak is not None:
                self.ak.close()
            out({"event": "ak_closed", "pid": os.getpid()})
            return {"ak_connected": False}
        if c == "register_atspi":
            if self.atspi_app is None:
                raise ValueError("no AT-SPI side in this mode")
            self.register_atspi(lambda ok: out({"event": "atspi_registered", "ok": ok}))
            return {"pending": True}
        if c == "stats":
            return {
                "pid": os.getpid(),
                "ak_connected": self.ak is not None and self.ak.sock is not None,
                "atspi_registered": self.atspi_registered,
                "focus": self.ak.focus if self.ak is not None else None,
            }
        if c == "quit":
            if self.ak is not None:
                self.ak.close()
            GLib.idle_add(lambda: self.loop.quit())
            return {}
        if self.atspi_app is not None:
            return fa.handle(self.atspi_app, cmd) or {}
        raise ValueError("unknown cmd %r" % (c,))

    def on_stdin(self, fd, _cond):
        try:
            data = os.read(0, 65536)
        except BlockingIOError:
            return True
        if not data:
            if self.ak is not None:
                self.ak.close()
            self.loop.quit()
            return False
        self.buf += data
        while b"\n" in self.buf:
            line, self.buf = self.buf.split(b"\n", 1)
            if not line.strip():
                continue
            rid = None
            try:
                cmd = json.loads(line)
                rid = cmd.get("id")
                res = self.handle(cmd)
                out(dict(res or {}, event="reply", id=rid, ok=True))
            except Exception as ex:  # noqa: BLE001
                out({"event": "reply", "id": rid, "ok": False, "error": repr(ex)})
        return True

    def run(self):
        args = self.args
        if args.mode in ("dual", "atspi-only"):
            self.setup_atspi()
        elif args.scenario == "form":
            # An in-memory fakeapp tree for the AccessKit-only form (no bus connection).
            class DummyConn:
                def get_unique_name(self):
                    return ":0.0"
            ns = argparse.Namespace(
                scenario="form", name=args.name, seed=1, nodes=1000, fanout=10,
                tree_text=False, storm_rate=0, storm_mix="", storm_duration=0, hang="",
                hang_methods="", hang_after=0, malformed="", term_rows=24, term_cols=80,
                term_fps=60, term_gen=0, term_trim=False, term_charcount_quirk=True,
                no_register=True, own_shell_name=False,
            )
            self.atspi_app = fa.App(ns, DummyConn())
            fa.build_form(self.atspi_app)
        if args.mode == "atspi-only":
            def start():
                self.register_atspi(
                    lambda ok: out({
                        "event": "ready", "mode": args.mode, "order": args.order,
                        "pid": os.getpid(), "atspi_registered": ok,
                        "ak_connected": False, "bus_name": self.atspi_app.unique,
                    })
                )
                return False
            GLib.idle_add(start)
        elif args.mode == "dual" and args.order == "atspi":
            def start():
                self.register_atspi(
                    lambda ok: out({
                        "event": "ready", "mode": args.mode, "order": args.order,
                        "pid": os.getpid(), "atspi_registered": ok,
                        "ak_connected": False, "bus_name": self.atspi_app.unique,
                    })
                )
                return False
            GLib.idle_add(start)
        else:  # accesskit-only, or dual with AccessKit first
            ok = self.connect_ak()
            out({
                "event": "ready", "mode": args.mode, "order": args.order,
                "pid": os.getpid(), "ak_connected": ok,
                "atspi_registered": False,
                "bus_name": self.atspi_app.unique if self.atspi_app is not None else None,
            })
        os.set_blocking(0, False)
        GLib.io_add_watch(0, GLib.IO_IN | GLib.IO_HUP | GLib.IO_ERR, self.on_stdin)
        try:
            self.loop.run()
        except KeyboardInterrupt:
            pass
        finally:
            if self.ak is not None:
                self.ak.close()


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--socket", required=True)
    ap.add_argument("--mode", choices=["dual", "atspi-only", "accesskit-only"], default="dual")
    ap.add_argument("--order", choices=["atspi", "accesskit"], default="atspi")
    ap.add_argument("--scenario", choices=["form", "password", "sensitive", "web"], default="form")
    ap.add_argument("--name", default="DualDemo")
    ap.add_argument("--toolkit", default="")
    ap.add_argument("--canary-label", default="AK-CANARY-PASSWORD-LABEL")
    ap.add_argument("--canary-value", default="AK-CANARY-PASSWORD")
    args = ap.parse_args()
    if os.environ.get("GORCA_PRIVATE_SESSION") != "1":
        die("refusing to run outside tools/private-session.sh")
    if "/gorca-h." not in args.socket:
        die("refusing a socket path outside the private session: %s" % args.socket)
    if args.mode != "accesskit-only" and "/gorca-h." not in os.environ.get("AT_SPI_BUS_ADDRESS", ""):
        die("refusing an a11y bus outside the private session")
    DualApp(args).run()


if __name__ == "__main__":
    main()
