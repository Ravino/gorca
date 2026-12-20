#!/usr/bin/python3
# For each case element: its extents (screen and window coordinates) and what the engine's own hit
# test (Component.GetAccessibleAtPoint on the document) answers at the element's centre in both
# coordinate types. Read-only, private a11y bus only.
# usage: hit.py <app name fragment: Chrom|Firefox>
import sys
import gi
gi.require_version('Atspi', '2.0')
from gi.repository import Atspi

want = sys.argv[1]
d = Atspi.get_desktop(0)
app = None
for i in range(d.get_child_count()):
    a = d.get_child_at_index(i)
    if a and want.lower() in (a.get_name() or '').lower():
        app = a
doc = None
els = {}
def walk(n, depth):
    global doc
    if depth > 14:
        return
    try:
        at = n.get_attributes() or {}
        ident = at.get('id', '')
        if n.get_role_name() == 'document web':
            doc = n
        if ident.startswith('c') and ident[1:3].isdigit():
            els[ident] = n
        for i in range(n.get_child_count()):
            c = n.get_child_at_index(i)
            if c:
                walk(c, depth + 1)
    except Exception:
        pass
walk(app, 0)
import time
time.sleep(1)
for ident in ('c01', 'c06', 'c12', 'c20'):
    n = els.get(ident)
    if not n:
        continue
    out = [ident]
    for ct, name in ((Atspi.CoordType.SCREEN, 'screen'), (Atspi.CoordType.WINDOW, 'window')):
        e = Atspi.Component.get_extents(n, ct)
        cx, cy = e.x + e.width // 2, e.y + e.height // 2
        hit = Atspi.Component.get_accessible_at_point(doc, cx, cy, ct)
        hid = (hit.get_attributes() or {}).get('id', '?') if hit else None
        out.append(f'{name}: ({cx},{cy}) hit={hid}')
    print(' | '.join(out))
