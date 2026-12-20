"""Keyboard and Commands page: keyboard schema rows, command list, bind/unbind."""

from __future__ import annotations

from typing import Any

import gi

gi.require_version("Gtk", "4.0")
gi.require_version("Adw", "1")
from gi.repository import Adw, GLib, Gtk  # noqa: E402

from .. import schema as S
from ..i18n import _
from ..rows import find_editable_child, make_text_button, set_a11y, set_tree_allowed
from .base import OptionCombo, Page, make_button, make_entry_row

CONTEXTS = [
    ("global", "ctx-global"),
    ("focus", "ctx-focus"),
    ("browse", "ctx-browse"),
    ("review", "ctx-review"),
]


class KeyboardPage(Page):
    id = "keyboard"
    title_key = "page-keyboard"
    host_sections = {"keyboard", "keymap"}
    claim_paths = set()

    def __init__(self, app) -> None:
        super().__init__(app)
        self.commands: list[S.CmdInfo] = []
        self._cmd_group: Adw.PreferencesGroup | None = None
        self._bind_group: Adw.PreferencesGroup | None = None
        self._cmd_rows: list[Gtk.Widget] = []
        self._cmd_search: list[tuple[Adw.ActionRow, str, Gtk.Button | None]] = []
        self._ctx: OptionCombo | None = None
        self._chord: Adw.EntryRow | None = None
        self._cmd_choice: OptionCombo | None = None
        self._bind_button: Gtk.Button | None = None
        self._focus_command: str | None = None
        self._cmd_buttons: list[tuple[str, Gtk.Button]] = []

    def build_extra(self, keys) -> None:
        self._cmd_group = self.add_group(_("commands-list-group"))
        bind_group = self.add_group(_("commands-bind-group"))
        self._bind_group = bind_group
        self._ctx = OptionCombo(
            bind_group,
            _("commands-bind-ctx"),
            _("commands-bind-ctx-help"),
            options=[(val, _(key)) for val, key in CONTEXTS],
            on_change=lambda _v: None,
        )
        self._chord = make_entry_row(
            bind_group, _("commands-bind-chord"), _("commands-bind-chord-help"), "", 128
        )
        self._cmd_choice = OptionCombo(
            bind_group,
            _("commands-bind-cmd"),
            _("commands-bind-cmd-help"),
            options=[],
            on_change=lambda _v: None,
        )
        self._bind_button = make_button(
            bind_group, _("commands-bind-apply"), _("commands-bind-apply-help"), self._bind
        )
        # Initial command data is fetched asynchronously by the window refresh worker.
        self.apply([])

    def fetch(self, client) -> list[S.CmdInfo]:
        return client.commands_list(self.app.ui_lang, "")

    def apply(self, data: Any) -> None:
        self.commands = list(data or [])
        if self._focus_command:
            name = self._focus_command
            self._focus_command = None
            GLib.idle_add(self._focus_command_neighbor, name)
        if self._cmd_choice is not None:
            current = self._cmd_choice.value()
            opts = [
                (c.name, _("command-option", name=c.name, help=c.help))
                for c in self.commands
            ]
            self._cmd_choice.set_options(opts, selected=current or (opts[0][0] if opts else None))
        self._rebuild_list()
        self._apply_mutations()
        self._apply_custom_search()

    def _rebuild_list(self) -> None:
        group = self._cmd_group
        if group is None:
            return
        for w in self._cmd_rows:
            try:
                group.remove(w)
            except Exception:
                pass
        self._cmd_rows = []
        self._cmd_buttons = []
        self._cmd_search = []
        if not self.commands:
            row = Adw.ActionRow(title=_("commands-none"))
            row.set_activatable(False)
            row.set_focusable(False)
            set_a11y(row, _("commands-none"), _("commands-none"))
            group.add(row)
            self._cmd_rows.append(row)
            return
        for c in self.commands:
            chord = c.chord if c.chord else "none"
            flags: list[str] = []
            if not c.available:
                flags.append(_("command-unavailable"))
            if c.overridden:
                flags.append(_("command-overridden"))
            subtitle = _("command-row-subtitle", name=c.name, chord=chord)
            if flags:
                subtitle += " · " + " · ".join(flags)
            row = Adw.ActionRow(title=c.help, subtitle=subtitle)
            row.set_activatable(False)
            row.set_focusable(False)
            set_a11y(row, c.help, subtitle)
            name = _("command-unbind-name", chord=chord, help=c.help)
            btn = make_text_button(_("command-unbind"), name, _("command-unbind-help"))
            btn.set_valign(Gtk.Align.CENTER)
            btn.set_sensitive(c.chord not in ("", "none"))
            btn.connect("clicked", lambda _b, cmd=c: self._unbind(cmd))
            row.add_suffix(btn)
            group.add(row)
            self._cmd_rows.append(row)
            self._cmd_buttons.append((c.name, btn))
            search_text = " ".join(
                x.lower() for x in (c.name, c.help, c.chord, subtitle, *flags) if x
            )
            self._cmd_search.append((row, search_text, btn))

    def _apply_mutations(self) -> None:
        mut = self.mutations_allowed()
        reason = self.mutation_reason()
        bind_allowed = mut and "bind" not in self._op_busy
        for widget in (self._chord, self._bind_button):
            if widget is not None:
                set_tree_allowed(widget, bind_allowed, reason)
        for combo in (self._ctx, self._cmd_choice):
            if combo is not None:
                combo.set_allowed(bind_allowed, reason)
        chords = {c.name: c.chord for c in self.commands}
        for name, btn in self._cmd_buttons:
            chord = chords.get(name, "")
            set_tree_allowed(
                btn,
                mut and "unbind" not in self._op_busy and chord not in ("", "none"),
                reason,
            )

    def set_custom_state(self, is_global: bool, safe_mode: bool, allowed: bool) -> None:
        self._apply_mutations()

    def _apply_custom_search(self) -> int:
        q = self._search_query.strip().lower()
        matched = 0
        any_visible = False
        for row, text, _btn in self._cmd_search:
            visible = (q in text) if q else True
            row.set_visible(visible)
            if visible:
                any_visible = True
                if q:
                    matched += 1
        if self._cmd_group is not None:
            self._cmd_group.set_visible(any_visible or not q or not self.commands)
        if self._bind_group is not None:
            self._bind_group.set_visible(not q)
        return matched

    def filter_custom_rows(self, query: str) -> int:
        self._search_query = query
        return self._apply_custom_search()

    def custom_search_rows(self) -> list[tuple[str, Any]]:
        out: list[tuple[str, Any]] = []
        for _row, text, btn in self._cmd_search:
            if btn is not None:
                if btn.get_sensitive():
                    out.append((text, btn.grab_focus))
                elif self._chord is not None:
                    from ..rows import find_editable_child
                    target = find_editable_child(self._chord) or self._chord
                    out.append((text, target.grab_focus))
        return out

    def _focus_command_neighbor(self, name: str) -> bool:
        for cname, btn in self._cmd_buttons:
            if cname == name and btn.get_sensitive():
                btn.grab_focus()
                return False
        for _cname, btn in self._cmd_buttons:
            if btn.get_sensitive():
                btn.grab_focus()
                return False
        if self._chord is not None:
            target = find_editable_child(self._chord) or self._chord
            target.grab_focus()
        elif self._ctx is not None:
            self._ctx.focus()
        return False

    def _bind(self) -> None:
        if self._ctx is None or self._chord is None or self._cmd_choice is None:
            return
        ctx = self._ctx.value() or "global"
        chord = self._chord.get_text().strip()
        cmd = self._cmd_choice.value() or ""
        if not cmd:
            return
        client = self.app.client
        if not self.begin_op("bind"):
            return
        self._apply_mutations()

        def done(diags):
            self.end_op("bind")
            self._apply_mutations()
            if self.app.handle_diags(diags, success_text=_("command-bound")):
                return
            if self._chord is not None:
                self._chord.set_text("")
            self.app.request_refresh({"commands"})

        def fail(exc):
            self.end_op("bind")
            self._apply_mutations()
            self.app.show_exception(exc, focus_status=True)

        self.app.run_async(lambda: client.commands_bind(ctx, chord, cmd), done, fail)

    def _unbind(self, cmd: S.CmdInfo) -> None:
        if self._ctx is None:
            return
        ctx = self._ctx.value() or "global"
        chord = cmd.chord
        if not chord or chord == "none":
            return
        client = self.app.client
        if not self.begin_op("unbind"):
            return
        self._apply_mutations()

        def done(diags):
            self.end_op("unbind")
            self._apply_mutations()
            if self.app.handle_diags(diags, success_text=_("command-unbound")):
                self.app.request_refresh({"commands"})
                return
            self._focus_command = cmd.name
            self.app.request_refresh({"commands"})

        def fail(exc):
            self.end_op("unbind")
            self._apply_mutations()
            self.app.show_exception(exc, focus_status=True)

        self.app.run_async(lambda: client.commands_unbind(ctx, chord), done, fail)
