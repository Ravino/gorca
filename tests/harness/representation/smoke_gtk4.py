#!/usr/bin/python3
"""GTK4 fixture for the representation smoke test (private Shell world only).

Twenty focused buttons cover two topics so the lazy focus prefetch has enough mirrored nodes
for a content map (>= 12 items, >= 2 filled cells) once Tab has grown the sibling window.
Content nodes share "garden watering" terms so related content has candidates, and focus starts
on the guide button so coverage, map and related have a live current block in Focus mode.
"""
import gi

gi.require_version("Gtk", "4.0")
from gi.repository import Gtk  # noqa: E402

LABELS = [
    "Garden watering guide for summer plants",
    "Garden watering schedule for plants",
    "Garden watering tips for soil moisture",
    "Garden watering guide for balcony herbs",
    "Garden watering calendar for spring bulbs",
    "Garden watering advice for tomatoes",
    "Garden watering notes for indoor ferns",
    "Garden watering plan for raised beds",
    "Garden watering reminders for roses",
    "Weather forecast with rain and wind",
    "Weather radar shows storm clouds",
    "Weather outlook for sunny weekend",
    "Weather alerts for heavy snow",
    "Weather report with coastal fog",
    "Printer paper jam and ink cartridge",
    "Printer toner replacement steps",
    "Printer queue shows pending jobs",
    "Printer setup for wireless printing",
    "Database backup schedule nightly",
    "Database index optimization notes",
]


def activate(app):
    win = Gtk.ApplicationWindow(application=app, title="Representation Smoke")
    win.set_default_size(640, 760)
    box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4)
    box.set_margin_top(8)
    box.set_margin_start(12)
    buttons = []
    for label in LABELS:
        button = Gtk.Button(label=label)
        box.append(button)
        buttons.append(button)
    win.set_child(box)
    win.present()
    buttons[0].grab_focus()


app = Gtk.Application(application_id="pw.nekrasov.repsmoke")
app.connect("activate", activate)
app.run(None)
