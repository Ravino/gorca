#!/usr/bin/env python3
"""Stand-in reader for the M11 crash-loop handover tests (GORCA_FALLBACK_READER).

Runs only on a private session bus. It records its invocation, requests
`org.gnome.Orca.KeyboardMonitor` with flags 0 (plain, queued, like gorca — never replaces),
speaks one line to the fake SSIP server when M11_FALLBACK_SSIP_SOCKET is set, keeps the name for
as long as it runs (logging any ownership change), and exits cleanly on SIGTERM/SIGINT after
releasing the name.

The JSON-lines log path is M11_FALLBACK_LOG. Events: start (argv, pid), name_request (rc),
name_owner (owner), ownership_lost, speak, exit.
"""
import json
import os
import signal
import socket
import sys
import time

import dbus
import dbus.lowlevel

NAME = "org.gnome.Orca.KeyboardMonitor"
LOG = os.environ.get("M11_FALLBACK_LOG")
_stop = False


def _on_signal(_signum, _frame):
    global _stop
    _stop = True


def log(event, **kw):
    if not LOG:
        return
    try:
        with open(LOG, "a") as f:
            f.write(json.dumps({"event": event, "t": time.monotonic(), "pid": os.getpid(), **kw}) + "\n")
    except OSError:
        pass


def dbus_call(bus, method, _signature, *args):
    msg = dbus.lowlevel.MethodCallMessage("org.freedesktop.DBus", "/org/freedesktop/DBus",
                                          "org.freedesktop.DBus", method)
    for a in args:
        msg.append(a)
    reply = bus.send_message_with_reply_and_block(msg, 3000)
    if reply.get_type() == dbus.lowlevel.MESSAGE_TYPE_ERROR:
        raise dbus.DBusException(name=reply.get_error_name())
    return reply.get_args_list()


def speak_one(text):
    sock_path = os.environ.get("M11_FALLBACK_SSIP_SOCKET")
    if not sock_path:
        return
    deadline = time.monotonic() + 2.0
    s = None
    while time.monotonic() < deadline:
        try:
            s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            s.settimeout(2.0)
            s.connect(sock_path)
            break
        except OSError:
            if s:
                s.close()
            s = None
            time.sleep(0.05)
    if s is None:
        log("speak_failed", reason="connect")
        return
    try:
        f = s.makefile("rwb", buffering=0)
        f.write(b"SPEAK\r\n")
        f.readline()  # 230 OK RECEIVING DATA
        f.write((text + "\r\n.\r\n").encode())
        line = f.readline()
        log("speak", text=text, reply=line.decode("utf-8", "replace").strip())
        f.write(b"QUIT\r\n")
    except OSError as e:
        log("speak_failed", reason=str(e))
    finally:
        try:
            s.close()
        except OSError:
            pass


def main():
    signal.signal(signal.SIGTERM, _on_signal)
    signal.signal(signal.SIGINT, _on_signal)
    if os.environ.get("GORCA_PRIVATE_SESSION") != "1":
        sys.exit("fallback_stub: refusing to run outside tools/private-session.sh")
    addr = os.environ.get("DBUS_SESSION_BUS_ADDRESS", "")
    if "/run/user/" in addr or not addr:
        sys.exit("fallback_stub: refusing a non-private session bus: %r" % addr)
    log("start", argv=sys.argv, has_replace="--replace" in sys.argv)
    if "--replace" in sys.argv:
        log("violation", reason="--replace must never be passed")
        return 64
    bus = dbus.SessionBus()
    me = str(bus.get_unique_name())
    try:
        args = dbus_call(bus, "RequestName", "su", NAME, dbus.UInt32(0))
        rc = int(args[0]) if args else -1
    except dbus.DBusException as e:
        log("name_request", rc=-1, error=str(e))
        rc = -1
    log("name_request", rc=rc)
    log("own_name", unique=me)
    speak_one("gorca stopped after repeated crashes; starting Orca")
    owner = "__unset__"
    while not _stop:
        try:
            got = dbus_call(bus, "GetNameOwner", "s", NAME)
            now = str(got[0]) if got else None
        except dbus.DBusException:
            now = None
        if now != owner:
            if owner == me and now != me:
                log("ownership_lost", owner=now)
            owner = now
            log("name_owner", owner=owner)
        time.sleep(0.2)
    if rc == 1:
        try:
            dbus_call(bus, "ReleaseName", "s", NAME)
        except dbus.DBusException:
            pass
    log("exit")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
