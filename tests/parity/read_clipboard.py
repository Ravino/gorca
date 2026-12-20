#!/usr/bin/python3
"""Read the CLIPBOARD selection through the real helper v4 (run as allow-listed $W/py-d)."""
import gi

gi.require_version("Gio", "2.0")
from gi.repository import Gio  # noqa: E402

conn = Gio.bus_get_sync(Gio.BusType.SESSION, None)
r = conn.call_sync(
    "org.gorca.ShellHelper",
    "/org/gorca/ShellHelper",
    "org.gorca.ShellHelper",
    "GetClipboardText",
    None,
    None,
    Gio.DBusCallFlags.NONE,
    3000,
    None,
)
print(r.unpack()[0] if r is not None else "")
