#!/usr/bin/python3
"""GTK4 parity fixture (M21 S-17 R4): a real window with labels, a text entry, a multiline text
view, a button with an observable side effect, a check box and a status label."""
import sys

import gi

gi.require_version("Gtk", "4.0")
from gi.repository import Gtk  # noqa: E402

title = sys.argv[1] if len(sys.argv) > 1 else "Parity GTK4"


def activate(app):
    win = Gtk.ApplicationWindow(application=app, title=title)
    win.set_default_size(520, 420)
    box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
    box.set_margin_top(12)
    box.set_margin_start(12)
    head = Gtk.Label(label="Parity heading")
    first = Gtk.Label(label="first visible line")
    entry = Gtk.Entry()
    entry.update_property([Gtk.AccessibleProperty.LABEL], ["Name entry"])
    entry.set_text("alpha bravo")
    notes = Gtk.TextView()
    notes.get_buffer().set_text("alpha bravo\ncharlie delta\necho foxtrot\n")
    notes.update_property([Gtk.AccessibleProperty.LABEL], ["Notes text"])
    button = Gtk.Button(label="Activate me")
    status = Gtk.Label(label="status idle")

    def on_click(_b):
        import time
        print("CLICK %.6f" % time.monotonic(), flush=True)
        status.set_label("status clicked")
        win.set_title(title + " Activated")

    button.connect("clicked", on_click)
    check = Gtk.CheckButton(label="Option check")
    last = Gtk.Label(label="last visible line")
    for w in (head, first, entry, notes, button, status, check, last):
        box.append(w)
    win.set_child(box)
    win.present()
    entry.grab_focus()


app = Gtk.Application(application_id="pw.parity.gtk4")
app.connect("activate", activate)
app.run(None)
