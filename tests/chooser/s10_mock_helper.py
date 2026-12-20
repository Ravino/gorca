#!/usr/bin/python3
"""M15 S-10 e2e mock Shell helper: owns org.gnome.Shell + org.gorca.ShellHelper on the private
AT-SPI-world session bus (same unique connection, so MI-7 holds) and serves the helper v4
clipboard methods in memory. Used only by the browser clipboard e2e (M8-RD); the real ShellHelper
is exercised by s10_private_shell.sh. Never touches the live session: the bus is run-isolated's.

  /usr/bin/python3 s10_mock_helper.py READY_FILE
"""
import os
import sys

import gi

gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib  # noqa: E402

XML = """
<node>
  <interface name="org.gorca.ShellHelper">
    <method name="SetClipboardText">
      <arg type="s" direction="in" name="text"/>
    </method>
    <method name="GetClipboardText">
      <arg type="s" direction="out" name="text"/>
    </method>
    <signal name="ClipboardOwnerChanged"/>
  </interface>
</node>
"""


class Mock:
    def __init__(self, conn):
        self.conn = conn
        self.text = ""
        self.iface = Gio.DBusNodeInfo.new_for_xml(XML).interfaces[0]
        conn.register_object("/org/gorca/ShellHelper", self.iface, self.on_call, None, None)

    def on_call(self, conn, sender, path, iface, method, params, invocation):
        if method == "SetClipboardText":
            self.text = params.unpack()[0]
            invocation.return_value(None)
        elif method == "GetClipboardText":
            invocation.return_value(GLib.Variant("(s)", (self.text,)))
        else:
            invocation.return_dbus_error("org.freedesktop.DBus.Error.UnknownMethod", method)


def main():
    ready_path = sys.argv[1]
    conn = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    Mock(conn)
    state = {"owned": set()}

    def acquired(_conn, name):
        state["owned"].add(name)
        if state["owned"] >= {"org.gnome.Shell", "org.gorca.ShellHelper"}:
            if ready_path and ready_path != "-":
                with open(ready_path, "w") as f:
                    f.write("ready\n")

    def lost(_conn, name):
        print("mock helper lost %s" % name, file=sys.stderr, flush=True)

    Gio.bus_own_name_on_connection(conn, "org.gnome.Shell", Gio.BusNameOwnerFlags.NONE, acquired, lost)
    Gio.bus_own_name_on_connection(conn, "org.gorca.ShellHelper", Gio.BusNameOwnerFlags.NONE, acquired, lost)
    print("s10 mock helper: starting", flush=True)
    GLib.MainLoop().run()


if __name__ == "__main__":
    main()
