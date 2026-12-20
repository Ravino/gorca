#!/usr/bin/python3
"""Extended RemoteDesktop keyboard helper for the M16 terminal probes.

Same as `tests/web/m7/rd.py` (the headless seat's virtual keyboard/pointer on the private
compositor bus), plus `keysym <x11 keysym>` so the probe can type non-ASCII text
(`NotifyKeyboardKeysym`: a Unicode keysym is `0x01000000 | scalar`) and `keydown`/`keyup`.
It talks only to GORCA_VTE_CBUS (or GORCA_M7_CBUS), never to the live session.

Commands on stdin, one per line:
  click                      move the pointer into the window and left-click
  key <evdev code>...        press the codes in order and release them in reverse
  keysym <keysym>            press and release one X11 keysym
  keydown <evdev code>       press and hold one key (for chords across commands)
  keyup <evdev code>         release it
"""
import os
import sys
import time

import gi

gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib

addr = os.environ.get("GORCA_VTE_CBUS") or os.environ.get("GORCA_M7_CBUS")
if not addr or "/gorca-h." not in addr:
    sys.exit("refusing to run outside a private session bus")
bus = Gio.DBusConnection.new_for_address_sync(
    addr,
    Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,
    None,
    None,
)
NAME = "org.gnome.Mutter.RemoteDesktop"


def call(path, iface, method, params=None, sig=None):
    v = GLib.Variant(sig, params) if sig else None
    return bus.call_sync(NAME, path, iface, method, v, None, Gio.DBusCallFlags.NONE, 5000, None)


r = call("/org/gnome/Mutter/RemoteDesktop", NAME, "CreateSession").unpack()
sess = r[0]
call(sess, NAME + ".Session", "Start")
print("rd session", sess, flush=True)


def click():
    call(sess, NAME + ".Session", "NotifyPointerMotionRelative", (300.0, 300.0), "(dd)")
    call(sess, NAME + ".Session", "NotifyPointerButton", (272, True), "(ib)")
    call(sess, NAME + ".Session", "NotifyPointerButton", (272, False), "(ib)")
    return True


def keycodes(codes):
    for c in codes:
        call(sess, NAME + ".Session", "NotifyKeyboardKeycode", (c, True), "(ub)")
    time.sleep(0.012)
    for c in reversed(codes):
        call(sess, NAME + ".Session", "NotifyKeyboardKeycode", (c, False), "(ub)")


def keysym(ks):
    call(sess, NAME + ".Session", "NotifyKeyboardKeysym", (ks, True), "(ub)")
    time.sleep(0.012)
    call(sess, NAME + ".Session", "NotifyKeyboardKeysym", (ks, False), "(ub)")


def on_stdin(fd, cond):
    data = os.read(fd, 4096)
    if not data:
        loop.quit()
        return False
    for line in data.decode().splitlines():
        words = line.split()
        try:
            if words[:1] == ["key"] and len(words) >= 2:
                keycodes([int(w) for w in words[1:]])
            elif words[:1] == ["keysym"] and len(words) == 2:
                keysym(int(words[1], 0))
            elif words[:1] == ["keydown"] and len(words) == 2:
                call(sess, NAME + ".Session", "NotifyKeyboardKeycode", (int(words[1]), True), "(ub)")
            elif words[:1] == ["keyup"] and len(words) == 2:
                call(sess, NAME + ".Session", "NotifyKeyboardKeycode", (int(words[1]), False), "(ub)")
            elif line.strip() == "click":
                click()
        except (ValueError, GLib.Error) as e:
            print("input failed", line, e, flush=True)
    return True


loop = GLib.MainLoop()
GLib.unix_fd_add_full(0, sys.stdin.fileno(), GLib.IOCondition.IN | GLib.IOCondition.HUP, on_stdin)
loop.run()
