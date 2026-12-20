#!/usr/bin/python3
"""GTK3 parity fixture (M21 S-17 R4): same widget set as parity_gtk4.py."""
import sys

import gi

gi.require_version("Gtk", "3.0")
from gi.repository import Gtk  # noqa: E402

title = sys.argv[1] if len(sys.argv) > 1 else "Parity GTK3"
w = Gtk.Window(title=title)
w.set_default_size(520, 420)
box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
box.set_margin_top(12)
box.set_margin_start(12)
head = Gtk.Label(label="Parity heading")
first = Gtk.Label(label="first visible line")
entry = Gtk.Entry()
entry.get_accessible().set_name("Name entry")
entry.set_text("alpha bravo")
notes = Gtk.TextView()
notes.get_buffer().set_text("alpha bravo\ncharlie delta\necho foxtrot\n")
notes.get_accessible().set_name("Notes text")
button = Gtk.Button(label="Activate me")
status = Gtk.Label(label="status idle")
check = Gtk.CheckButton(label="Option check")
last = Gtk.Label(label="last visible line")


def on_click(_b):
    import time
    print("CLICK %.6f" % time.monotonic(), flush=True)
    status.set_text("status clicked")
    w.set_title(title + " Activated")


button.connect("clicked", on_click)
for x in (head, first, entry, notes, button, status, check, last):
    box.pack_start(x, False, False, 0)
w.add(box)
w.connect("destroy", Gtk.main_quit)
w.show_all()
entry.grab_focus()
Gtk.main()
