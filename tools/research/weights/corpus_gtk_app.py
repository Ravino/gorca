#!/usr/bin/python3
"""Render synthetic corpus documents as a GTK 3 or GTK 4 application (private session only).

Used by atspi_extract.py + collect_corpus.py. `--data PATH` points to a JSON document produced
by collect_corpus.py: {"lang": "...", "docs": [{"cluster": "...", "fields": {...}}, ...]}.
`--canary` opens a small tree with a password entry and synthetic secret strings for the
fail-closed privacy test.

Every article box carries the accessible name `cluster=<topic>-<lang>`; the extractor uses it to
label the subtree and drops the marker node. No network, no files written.
"""
from __future__ import annotations

import argparse
import json
import sys


def build_gtk3(data: dict, canary: bool) -> int:
    import gi

    gi.require_version("Gtk", "3.0")
    gi.require_version("Atk", "1.0")
    from gi.repository import Atk, GLib, Gtk

    def set_role(widget, role, name=None):
        acc = widget.get_accessible()
        if role is not None:
            acc.set_role(role)
        if name is not None:
            acc.set_name(name)
        return widget

    def label(text, role=None, name=None):
        w = Gtk.Label(label=text)
        w.set_xalign(0.0)
        w.set_line_wrap(True)
        w.set_max_width_chars(120)
        set_role(w, role, name if name is not None else text)
        return w

    class App(Gtk.Application):
        def __init__(self):
            super().__init__(application_id="org.gorca.corpus.gtk3")
        def do_activate(self):
            win = Gtk.ApplicationWindow(application=self)
            win.set_title("Gorca Corpus GTK3")
            win.set_default_size(1200, 700)
            outer = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=2)
            if canary:
                box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
                box.get_accessible().set_name("cluster=canary-en")
                box.get_accessible().set_role(Atk.Role.PANEL)
                pw = Gtk.Entry()
                pw.set_visibility(False)
                pw.set_text("CANARY-PASSWORD-7f3a9c")
                set_role(pw, Atk.Role.PASSWORD_TEXT, "Password")
                sec = label("BEGIN PRIVATE KEY CANARY-SECRET-ALPHA", Atk.Role.PARAGRAPH)
                normal = label("Public paragraph about gardening and tomato watering", Atk.Role.PARAGRAPH)
                for w in (box, pw, sec, normal):
                    outer.pack_start(w, False, False, 0)
            else:
                if data.get("lang") == "ar":
                    outer.set_direction(Gtk.TextDirection.RTL)
                for doc in data.get("docs", []):
                    f = doc["fields"]
                    art = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=2)
                    art.get_accessible().set_name("cluster=" + doc["cluster"])
                    art.get_accessible().set_role(Atk.Role.PANEL)
                    art.pack_start(label(f["title"], Atk.Role.HEADING), False, False, 0)
                    art.pack_start(label(f["p1"], Atk.Role.PARAGRAPH), False, False, 0)
                    art.pack_start(label(f["p2"], Atk.Role.PARAGRAPH), False, False, 0)
                    lk = Gtk.LinkButton(uri="https://example.invalid/" + doc["cluster"],
                                        label=f["link"])
                    set_role(lk, Atk.Role.LINK, f["link"])
                    art.pack_start(lk, False, False, 0)
                    lb = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
                    set_role(lb, Atk.Role.LIST, "list")
                    for item in f["bullets"]:
                        li = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL)
                        set_role(li, Atk.Role.LIST_ITEM, None)
                        li.pack_start(label(item, Atk.Role.LABEL, item), False, False, 0)
                        lb.pack_start(li, False, False, 0)
                    art.pack_start(lb, False, False, 0)
                    tb = Gtk.Grid()
                    set_role(tb, Atk.Role.TABLE, "table")
                    heads = f["table_headers"]
                    rows = f["table_rows"]
                    for c, htxt in enumerate(heads):
                        hw = label(htxt, Atk.Role.COLUMN_HEADER, htxt)
                        tb.attach(hw, c, 0, 1, 1)
                    for r, row in enumerate(rows, start=1):
                        for c, cell in enumerate(row):
                            cw = label(cell, Atk.Role.TABLE_CELL, cell)
                            tb.attach(cw, c, r, 1, 1)
                    art.pack_start(tb, False, False, 0)
                    img = Gtk.Image()
                    img.set_size_request(120, 44)
                    set_role(img, Atk.Role.IMAGE, f["img_alt"])
                    art.pack_start(img, False, False, 0)
                    img2 = Gtk.Image()
                    img2.set_size_request(80, 36)
                    set_role(img2, Atk.Role.IMAGE, "")
                    art.pack_start(img2, False, False, 0)
                    code = label(f["code"], Atk.Role.MATH, None)
                    acc = code.get_accessible()
                    acc.set_role(Atk.Role.MATH)
                    acc.set_name("")
                    art.pack_start(code, False, False, 0)
                    math = label(f["math"], Atk.Role.MATH, f["math"])
                    art.pack_start(math, False, False, 0)
                    form = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=4)
                    set_role(form, Atk.Role.FORM, "form")
                    lab = label(f["form_label"], Atk.Role.LABEL, f["form_label"])
                    form.pack_start(lab, False, False, 0)
                    ent = Gtk.Entry()
                    ent.get_accessible().set_name(f["form_label"])
                    form.pack_start(ent, False, False, 0)
                    chk = Gtk.CheckButton(label=f["form_check"])
                    chk.get_accessible().set_name(f["form_check"])
                    form.pack_start(chk, False, False, 0)
                    btn = Gtk.Button(label=f["form_button"])
                    btn.get_accessible().set_name(f["form_button"])
                    form.pack_start(btn, False, False, 0)
                    art.pack_start(form, False, False, 0)
                    tv = Gtk.TextView()
                    tv.set_editable(False)
                    tv.set_cursor_visible(False)
                    tv.get_buffer().set_text(f["textview"])
                    tv.set_size_request(1000, 40)
                    art.pack_start(tv, False, False, 0)
                    art.pack_start(label(f["footer"], Atk.Role.PARAGRAPH), False, False, 0)
                    outer.pack_start(art, False, False, 0)
            sw = Gtk.ScrolledWindow()
            sw.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
            sw.add(outer)
            win.add(sw)
            win.show_all()
            GLib.timeout_add(120000, lambda: self.quit())

    App().run(None)
    return 0


def build_gtk4(data: dict, canary: bool) -> int:
    import gi

    gi.require_version("Gtk", "4.0")
    from gi.repository import GLib, Gtk

    def set_role(widget, role, name=None):
        if role is not None:
            widget.set_accessible_role(role)
        if name is not None:
            widget.update_property([Gtk.AccessibleProperty.LABEL], [name])
        return widget

    def label(text, role=None, name=None):
        w = Gtk.Label(label=text)
        w.set_xalign(0.0)
        w.set_wrap(True)
        w.set_max_width_chars(120)
        set_role(w, role, name if name is not None else text)
        return w

    class App(Gtk.Application):
        def __init__(self):
            super().__init__(application_id="org.gorca.corpus.gtk4")
        def do_activate(self):
            win = Gtk.ApplicationWindow(application=self)
            win.set_title("Gorca Corpus GTK4")
            win.set_default_size(1200, 700)
            outer = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=2)
            if canary:
                box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
                set_role(box, Gtk.AccessibleRole.GROUP, "cluster=canary-en")
                sec = label("BEGIN PRIVATE KEY CANARY-SECRET-BETA", Gtk.AccessibleRole.PARAGRAPH)
                normal = label("Public paragraph about gardening and tomato watering",
                               Gtk.AccessibleRole.PARAGRAPH)
                for w in (box, sec, normal):
                    outer.append(w)
            else:
                if data.get("lang") == "ar":
                    outer.set_direction(Gtk.TextDirection.RTL)
                for doc in data.get("docs", []):
                    f = doc["fields"]
                    art = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=2)
                    set_role(art, Gtk.AccessibleRole.GROUP, "cluster=" + doc["cluster"])
                    art.append(label(f["title"], Gtk.AccessibleRole.HEADING))
                    art.append(label(f["p1"], Gtk.AccessibleRole.PARAGRAPH))
                    art.append(label(f["p2"], Gtk.AccessibleRole.PARAGRAPH))
                    lk = Gtk.LinkButton(uri="https://example.invalid/" + doc["cluster"],
                                        label=f["link"])
                    set_role(lk, Gtk.AccessibleRole.LINK, f["link"])
                    art.append(lk)
                    lb = Gtk.ListBox()
                    set_role(lb, Gtk.AccessibleRole.LIST, "list")
                    for item in f["bullets"]:
                        lb.append(label(item, Gtk.AccessibleRole.LIST_ITEM))
                    art.append(lb)
                    for htxt in f["table_headers"]:
                        art.append(label(htxt, Gtk.AccessibleRole.COLUMN_HEADER))
                    for row in f["table_rows"]:
                        for cell in row:
                            art.append(label(cell, Gtk.AccessibleRole.CELL))
                    img = Gtk.Box()
                    img.set_size_request(120, 44)
                    set_role(img, Gtk.AccessibleRole.IMG, f["img_alt"])
                    art.append(img)
                    img2 = Gtk.Box()
                    img2.set_size_request(80, 36)
                    set_role(img2, Gtk.AccessibleRole.IMG)
                    art.append(img2)
                    art.append(label(f["code"], Gtk.AccessibleRole.PARAGRAPH))
                    art.append(label(f["math"], Gtk.AccessibleRole.MATH))
                    form = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=4)
                    set_role(form, Gtk.AccessibleRole.FORM, "form")
                    form.append(label(f["form_label"], Gtk.AccessibleRole.LABEL))
                    ent = Gtk.Entry()
                    ent.update_property([Gtk.AccessibleProperty.LABEL], [f["form_label"]])
                    set_role(ent, Gtk.AccessibleRole.TEXT_BOX, f["form_label"])
                    form.append(ent)
                    chk = Gtk.CheckButton(label=f["form_check"])
                    set_role(chk, Gtk.AccessibleRole.CHECKBOX, f["form_check"])
                    form.append(chk)
                    btn = Gtk.Button(label=f["form_button"])
                    set_role(btn, Gtk.AccessibleRole.BUTTON, f["form_button"])
                    form.append(btn)
                    art.append(form)
                    tv = Gtk.TextView()
                    tv.set_editable(False)
                    tv.set_cursor_visible(False)
                    tv.get_buffer().set_text(f["textview"])
                    tv.set_size_request(1000, 40)
                    art.append(tv)
                    art.append(label(f["footer"], Gtk.AccessibleRole.PARAGRAPH))
                    outer.append(art)
            sw = Gtk.ScrolledWindow()
            sw.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
            sw.set_child(outer)
            win.set_child(sw)
            win.present()
            GLib.timeout_add(120000, lambda: self.quit())

    App().run(None)
    return 0


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--toolkit", type=int, default=3, choices=[3, 4])
    ap.add_argument("--data", default="")
    ap.add_argument("--canary", action="store_true")
    args = ap.parse_args()
    data = {}
    if not args.canary and args.data:
        with open(args.data, encoding="utf-8") as f:
            data = json.load(f)
    if args.toolkit == 4:
        return build_gtk4(data, args.canary)
    return build_gtk3(data, args.canary)


if __name__ == "__main__":
    raise SystemExit(main())
