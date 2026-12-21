#!/usr/bin/env python3
"""Exploratory AT-SPI probe: what do Firefox private / Chromium incognito windows expose?"""
import sys, json, time
from gi.repository import Gio, GLib

A = "org.a11y.atspi.Accessible"; PROP = "org.freedesktop.DBus.Properties"
DOC = "org.a11y.atspi.Document"

def connect(addr, bus=False):
    flags = Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT
    if bus: flags |= Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION
    return Gio.DBusConnection.new_for_address_sync(addr, flags, None, None)

def csync(c, dest, path, iface, m, params=None, timeout=15000):
    return c.call_sync(dest, path, iface, m, params, None, Gio.DBusCallFlags.NONE, timeout, None)

def get_str(c, d, p, iface, m, params=None):
    try:
        v = csync(c, d, p, iface, m, params).get_child_value(0)
        try:
            return v.get_variant().get_string()
        except Exception:
            return v.get_string()
    except Exception: return None

def get_prop(c, d, p, iface, name):
    try:
        v = csync(c, d, p, PROP, "Get", GLib.Variant("(ss)", (iface, name)))
        return v.get_child_value(0).get_variant().get_string()
    except Exception:
        return None

def all_props(c, d, p, iface):
    try:
        v = csync(c, d, p, PROP, "GetAll", GLib.Variant("(s)", (iface,)))
        out = {}
        r = v.get_child_value(0)
        import gi
        for i in range(r.n_children()):
            k = r.get_child_value(i).get_string() if hasattr(r, 'get_child_value') else None
        return str(v)
    except Exception as e:
        return None

def get_attrs(c, d, p, iface=A):
    try:
        v = csync(c, d, p, iface, "GetAttributes")
        r = v.get_child_value(0)
        out = {}
        for i in range(r.n_children()):
            e = r.get_child_value(i)
            out[e.get_child_value(0).get_string()] = e.get_child_value(1).get_string()
        return out
    except Exception:
        return None

def children(c, d, p):
    try:
        v = csync(c, d, p, A, "GetChildren")
        ch = v.get_child_value(0)
        return [(ch.get_child_value(i).get_child_value(0).get_string(), ch.get_child_value(i).get_child_value(1).get_string()) for i in range(ch.n_children())]
    except Exception:
        return []

def states(c, d, p):
    try:
        v = csync(c, d, p, A, "GetState")
        arr = v.get_child_value(0)
        return [i for i in range(len(arr)) if False]  # placeholder
    except Exception:
        return []

def main():
    addr = sys.argv[1]; filt = sys.argv[2].lower() if len(sys.argv) > 2 else ""
    bus = connect(addr, bus=True)
    root = csync(bus, "org.a11y.atspi.Registry", "/org/a11y/atspi/accessible/root", A, "GetChildren").get_child_value(0)
    apps = [(root.get_child_value(i).get_child_value(0).get_string(), root.get_child_value(i).get_child_value(1).get_string()) for i in range(root.n_children())]
    print("APPS:", len(apps), flush=True)
    for d, p in apps:
        name = get_str(bus, d, p, PROP, "Get", GLib.Variant("(ss)", (A, "Name"))) if False else None
        try:
            nm = csync(bus, d, p, PROP, "Get", GLib.Variant("(ss)", (A, "Name"))).get_child_value(0).get_variant().get_string()
        except Exception:
            nm = "?"
        if filt and filt not in (nm or "").lower() and filt not in (d or "").lower():
            continue
        print("\n=== APP", repr(nm), "dest", d, "path", p, flush=True)
        try:
            addr2 = csync(bus, d, p, "org.a11y.atspi.Application", "GetApplicationBusAddress").get_child_value(0).get_string()
        except Exception as e:
            print("  no app addr", e); addr2 = None
        c = connect(addr2) if addr2 else bus
        app_attrs = get_attrs(c, d, p)
        app_roles = get_str(c, d, p, A, "GetRoleName")
        print("  app role", app_roles, "attrs", app_attrs)
        # windows
        for wd, wp in children(c, d, p):
            rn = get_str(c, d, wp, A, "GetRoleName")
            wn = get_str(c, d, wp, PROP, "Get", GLib.Variant("(ss)", (A, "Name")))
            wdesc = get_str(c, d, wp, PROP, "Get", GLib.Variant("(ss)", (A, "Description")))
            wa = get_attrs(c, d, wp)
            print("  WINDOW role=%r name=%r desc=%r attrs=%r" % (rn, wn, wdesc, wa), flush=True)
            # walk shallow + search deep for private/incognito strings
            stack = [(wp, 0, "")]
            seen = 0; hits = 0; docs = 0
            while stack and seen < 6000:
                pth, depth, parent = stack.pop()
                seen += 1
                role = get_str(c, d, pth, A, "GetRoleName")
                nm = get_str(c, d, pth, PROP, "Get", GLib.Variant("(ss)", (A, "Name")))
                desc = get_str(c, d, pth, PROP, "Get", GLib.Variant("(ss)", (A, "Description")))
                attrs = get_attrs(c, d, pth) if (depth <= 2 or (role and ("document" in role.lower() or "frame" in role.lower()))) else None
                blob = " ".join(x for x in [role or "", nm or "", desc or "", json.dumps(attrs or {})] if x).lower()
                interesting = any(k in blob for k in ["private", "incognito", "browsing"])
                if depth <= 1 or interesting or "document" in (role or "").lower():
                    print("    %s[%d] role=%r name=%r desc=%r attrs=%r%s" % ("  "*depth, depth, role, nm, desc, attrs, "  <== HIT" if interesting else ""), flush=True)
                if interesting: hits += 1
                if "document" in (role or "").lower():
                    docs += 1
                    da = get_attrs(c, d, pth, DOC)
                    if da is None:
                        try:
                            v = csync(c, d, pth, DOC, "GetAttributes")
                            da = str(v)
                        except Exception as e:
                            da = "ERR:%s" % e
                    try:
                        uri = csync(c, d, pth, DOC, "GetURI") if False else None
                    except Exception: uri = None
                    print("    DOC[%d] role=%r name=%r acc_attrs=%r doc_attrs=%r" % (depth, role, nm, attrs, da), flush=True)
                    if nm and nm.startswith("about:") or (nm and "private" in blob):
                        pass
                    # dump top-level doc children names briefly
                    if depth <= 6:
                        ch = children(c, d, pth)
                        print("      doc children:", [(get_str(c, d, cp, A, "GetRoleName"), get_str(c, d, cp, PROP, "Get", GLib.Variant("(ss)", (A, "Name")))) for _, cp in ch[:10]], flush=True)
                for cd, cp in children(c, d, pth):
                    stack.append((cp, depth+1, pth))
            print("  walked", seen, "nodes; hits", hits, "docs", docs, flush=True)

main()
