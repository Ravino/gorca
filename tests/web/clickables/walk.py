#!/usr/bin/python3
# Print, for every element with an id on the delegation page, the AT-SPI role, action names and
# the object attributes that could say "pointer" (read-only; run against a PRIVATE a11y bus).
# usage: walk.py <app name fragment: Chromium|Firefox> [--all-attrs]
import sys
import gi
gi.require_version('Atspi', '2.0')
from gi.repository import Atspi

want = sys.argv[1]
all_attrs = '--all-attrs' in sys.argv
d = Atspi.get_desktop(0)
app = None
for i in range(d.get_child_count()):
    a = d.get_child_at_index(i)
    if a and want.lower() in (a.get_name() or '').lower():
        app = a
if app is None:
    print('no app', want)
    sys.exit(2)

def acts(n):
    iface = Atspi.Accessible.get_action_iface(n)
    if not iface:
        return []
    return [Atspi.Action.get_action_name(iface, i) for i in range(Atspi.Action.get_n_actions(iface))]

seen = 0
quiet = True
def walk(n, depth):
    global seen
    if depth > 14 or seen > 4000:
        return
    seen += 1
    try:
        at = n.get_attributes() or {}
        ident = at.get('id', '')
        acts(n)  # warms the action cache in the silent pass
        if not quiet and ident.startswith('c') and ident[1:3].isdigit():
            keep = at if all_attrs else {k: v for k, v in at.items() if k in ('tag', 'cursor', 'xml-roles', 'display')}
            print(ident, n.get_role_name(), acts(n), keep)
        for i in range(n.get_child_count()):
            c = n.get_child_at_index(i)
            if c:
                walk(c, depth + 1)
    except Exception as e:
        pass
# Gecko fills its remote action cache lazily (the first query switches the Actions domain on): one
# silent pass, a pause, then the pass that is printed.
walk(app, 0)
import time
time.sleep(3)
seen = 0
quiet = False
walk(app, 0)
