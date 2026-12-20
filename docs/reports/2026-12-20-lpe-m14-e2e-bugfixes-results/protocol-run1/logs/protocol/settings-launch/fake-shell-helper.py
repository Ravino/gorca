import json
import sys
import gi
gi.require_version("Gio", "2.0")
gi.require_version("GLib", "2.0")
from gi.repository import Gio, GLib

XML = """<node><interface name="org.gorca.ShellHelper"><method name="ActivateApp">
<arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="a{sv}" direction="out"/>
</method></interface></node>"""
marker = sys.argv[1]
conn = Gio.bus_get_sync(Gio.BusType.SESSION, None)


def on_call(c, sender, path, iface, method, params, inv):
    args = params.unpack()
    with open(marker, "a", encoding="utf-8") as f:
        f.write(json.dumps(list(args)) + "\n")
    reply = {
        "action": GLib.Variant("s", "launched"),
        "window": GLib.Variant("t", 0),
        "page": GLib.Variant("s", "sent"),
    }
    inv.return_value(GLib.Variant("(a{sv})", (reply,)))


conn.register_object(
    "/org/gorca/ShellHelper",
    Gio.DBusNodeInfo.new_for_xml(XML).interfaces[0],
    on_call, None, None)
for name in ("org.gorca.ShellHelper", "org.gnome.Shell"):
    conn.call_sync(
        "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
        "RequestName", GLib.Variant("(su)", (name, 0)), None,
        Gio.DBusCallFlags.NONE, 1000, None)
print("READY", flush=True)
GLib.MainLoop().run()
