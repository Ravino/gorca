#!/usr/bin/python3
"""S-17 focused probe v3: click, modes, text source, GetStringAtOffset, action, tree."""
import os, sys, time
HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
sys.path.insert(0, HERE); sys.path.insert(0, os.path.join(ROOT, "tests", "shell"))
import r4_run as R

def main():
    out = sys.argv[1]; gorca = sys.argv[2]
    os.makedirs(out, exist_ok=True)
    rig = R.Rig(out, gorca)
    rig.start_daemon(); time.sleep(2.0); rig.rd_start()
    title = "Parity gtk4"
    script = os.path.join(HERE, "fixtures", "parity_gtk4.py")
    p = rig.spawn(["/usr/bin/python3", script, title], "gtk4", {"GDK_BACKEND": "wayland"})
    end = time.time() + 20
    while time.time() < end:
        w = rig.windows()
        if isinstance(w, str) and title.lower() in w.lower():
            break
        time.sleep(0.5)
    time.sleep(3.0)
    print("FOCUS_BEFORE", repr(rig.focus_title()), flush=True)
    r = rig.click_window(title)
    time.sleep(1.0)
    print("CLICK_FIXED", r, "focus=", repr(rig.focus_title()), "windows=", rig.windows(), flush=True)
    def probe(name, fn, settle=5.0):
        m = rig.ssip.mark(); t0 = time.monotonic(); fn(); rig.settle(quiet=0.8, longest=settle)
        said = rig.ssip.speech_since(m); timed = rig.ssip.timed_since(m)
        print("KEY", name, "spoken=", said, "first_ms=", round((timed[0][0]-t0)*1000) if timed else None, flush=True)
    probe("object.current (gkey KP5)", lambda: rig.gkey(76))
    probe("mode_next (gkey KP7)", lambda: rig.gkey(71))
    probe("object.current after mode_next", lambda: rig.gkey(76))
    probe("text cur_line (plain KP8)", lambda: rig.plain(72), settle=6.0)
    probe("text next_line (plain KP9)", lambda: rig.plain(73), settle=6.0)
    probe("object.next_in_flow (gkey KP3)", lambda: rig.gkey(81))
    probe("notes cur_line (plain KP8)", lambda: rig.plain(72), settle=6.0)
    probe("mode_next Object->Screen", lambda: rig.gkey(71))
    probe("screen cur_line", lambda: rig.plain(72), settle=6.0)
    probe("say_all plain KP_ADD", lambda: rig.plain(R.KP_ADD), settle=6.0)
    probe("read_window gkey B", lambda: rig.gkey(48), settle=6.0)
    probe("object.next_in_flow x1 to Activate me", lambda: rig.gkey(81))
    probe("object.next_in_flow x2 to Activate me", lambda: rig.gkey(81))
    probe("review.activate gkey KP_ENTER", lambda: rig.gkey(R.KP_ENTER), settle=4.0)
    # pyatspi
    try:
        import pyatspi
        desk = pyatspi.Registry.getDesktop(0)
        print("ATSPI_APPS", [(a.name if a else None) for a in desk], flush=True)
        nodes = []
        def walk(acc, depth=0):
            try:
                nodes.append((depth, acc))
                for i in range(min(acc.childCount, 80)):
                    walk(acc.getChildAtIndex(i), depth+1)
            except Exception:
                pass
        for a in desk:
            if a and a.name == "python3":
                walk(a)
        print("ATSPI_COUNT", len(nodes), flush=True)
        for depth, acc in nodes:
            try:
                name = acc.name or ""; role = acc.getRoleName()
                if name in ("Name entry", "Notes text", "Activate me", "Close") or "Close" in name or role == "button":
                    print("NODE", depth, role, repr(name), "path=", acc.path, "ifaces=", [str(x) for x in acc.get_interfaces()], flush=True)
            except Exception as e:
                print("NODE_ERR", e, flush=True)
        for depth, acc in nodes:
            try:
                if acc.name in ("Name entry", "Notes text"):
                    ti = acc.queryText()
                    info = {"name": acc.name, "text": ti.getText(0, -1)}
                    try:
                        info["gso0"] = ti.getStringAtOffset(0, pyatspi.TEXT_BOUNDARY_LINE)
                    except Exception as e:
                        info["gso0_err"] = "%s: %s" % (type(e).__name__, e)
                    print("TEXT_NODE", info, flush=True)
            except Exception as e:
                print("TEXT_ERR", e, flush=True)
        # raw D-Bus GetStringAtOffset using acc.path and app bus name
        try:
            import gi
            gi.require_version('Gio', '2.0')
            from gi.repository import Gio, GLib
            bus = Gio.DBusConnection.new_for_address_sync(
                os.environ["AT_SPI_BUS_ADDRESS"],
                Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,
                None, None)
            names = [n for n in bus.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus",
                        "org.freedesktop.DBus", "ListNames", None, None,
                        Gio.DBusCallFlags.NONE, 3000, None).unpack()[0]
                     if n.startswith(":") and n != bus.get_unique_name()]
            print("A11Y_NAMES", names, flush=True)
            for depth, acc in nodes:
                if acc.name == "Notes text":
                    path = acc.path
                    for name in names:
                        try:
                            r = bus.call_sync(name, path, "org.a11y.atspi.Text", "GetStringAtOffset",
                                GLib.Variant("(iu)", (0, 3)), None, Gio.DBusCallFlags.NONE, 2000, None)
                            print("RAW_GSO_OK", name, path, r.unpack(), flush=True)
                        except Exception as e:
                            msg = str(e)
                            if "UnknownMethod" not in msg and "UnknownObject" not in msg and "UnknownInterface" not in msg:
                                print("RAW_GSO_ERR", name, path, msg[:200], flush=True)
            if nodes:
                paths = [acc.path for _, acc in nodes if acc.name in ("Name entry", "Notes text")]
                print("PATHS", paths, flush=True)
        except Exception as e:
            print("RAW_ERR", e, flush=True)
    except Exception as e:
        print("PYATSPI_ERR", e, flush=True)
    time.sleep(0.5)
    print("APPLOG", open(os.path.join(out, "app-gtk4.log")).read()[-1000:], flush=True)
    rig.stop(p)
    if rig.daemon: rig.stop(rig.daemon)
    try: os.unlink(rig.ssip.path)
    except OSError: pass

if __name__ == "__main__":
    main()
