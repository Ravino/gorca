#!/usr/bin/python3
"""GTK4 CH4 secret-canary fixture for M21 S-17: visible text, a password field and multiline
text with a plaintext prompt canary, so review lines/say-all/copy marks/clipboard can be scanned."""
import sys

import gi

gi.require_version("Gtk", "4.0")
from gi.repository import Gtk  # noqa: E402

title = sys.argv[1] if len(sys.argv) > 1 else "Parity Secret"


def activate(app):
    win = Gtk.ApplicationWindow(application=app, title=title)
    win.set_default_size(520, 420)
    box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
    box.set_margin_top(12)
    box.set_margin_start(12)
    head = Gtk.Label(label="Visible alpha")
    pw = Gtk.PasswordEntry()
    pw.set_property("placeholder-text", "Password")
    pw.update_property([Gtk.AccessibleProperty.LABEL], ["Password field"])
    pw.set_text("CH4_SECRET_CANARY_7f3a")
    notes = Gtk.TextView()
    notes.get_buffer().set_text(
        "visible line\nPassword: CH4_SECRET_CANARY_7f3a\nafter prompt CH4_SECRET_CANARY_7f3a\n")
    notes.update_property([Gtk.AccessibleProperty.LABEL], ["Secret notes"])
    btn = Gtk.Button(label="Finish")
    for w in (head, pw, notes, btn, Gtk.Label(label="Visible omega")):
        box.append(w)
    win.set_child(box)
    win.present()


app = Gtk.Application(application_id="pw.parity.secret")
app.connect("activate", activate)
app.run(None)
