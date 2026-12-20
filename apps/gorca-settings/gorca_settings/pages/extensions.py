"""Extensions page: loaded extensions/plugins plus extension schema rows."""

from __future__ import annotations

from typing import Any

import gi

gi.require_version("Gtk", "4.0")
gi.require_version("Adw", "1")
from gi.repository import Adw, GLib, Gtk  # noqa: E402

from .. import schema as S
from ..i18n import _
from ..rows import SwitchControl, set_a11y
from .base import Page



class ExtensionsPage(Page):
    id = "extensions"
    title_key = "page-extensions"
    host_sections = {"extensions", "plugins", "ext.demo"}
    claim_paths = set()

    def __init__(self, app) -> None:
        super().__init__(app)
        self.extensions: list[S.ExtInfo] = []
        self._group: Adw.PreferencesGroup | None = None
        self._ext_rows: list[Gtk.Widget] = []
        self._ext_search: list[tuple[Gtk.Widget, str, object | None]] = []
        self._empty_row: Adw.ActionRow | None = None
        self._switches: dict[str, SwitchControl] = {}
        self._focus_ext: str | None = None

    def build(self, keys) -> None:
        self.schema_keys = keys
        self._group = self.add_group(_("extensions-group-list"))
        # Initial extension data is fetched asynchronously by the window refresh worker.
        self._apply_list([])
        self.render_schema_keys(keys, consumed=set())

    def fetch(self, client) -> list[S.ExtInfo]:
        return client.extensions_list()

    def apply(self, data: Any) -> None:
        if self._focus_ext is None:
            self._focus_ext = self._focused_extension()
        self._apply_list(list(data or []))
        self._apply_mutations()
        self._apply_custom_search()
        if self._focus_ext:
            GLib.idle_add(self._focus_row, self._focus_ext)

    def _apply_mutations(self) -> None:
        allowed = self.mutations_allowed()
        reason = self.mutation_reason()
        for ctrl in self._switches.values():
            ctrl.set_allowed(allowed, reason)

    def set_custom_state(self, is_global: bool, safe_mode: bool, allowed: bool) -> None:
        self._apply_mutations()

    def _apply_custom_search(self) -> int:
        q = self._search_query.strip().lower()
        matched = 0
        any_visible = False
        for widget, text, _focus in self._ext_search:
            visible = (q in text) if q else True
            widget.set_visible(visible)
            if visible:
                any_visible = True
                if q:
                    matched += 1
        if self._empty_row is not None:
            self._empty_row.set_visible(not q)
            if not q:
                any_visible = True
        if self._group is not None:
            self._group.set_visible(any_visible or not q)
        return matched

    def filter_custom_rows(self, query: str) -> int:
        self._search_query = query
        return self._apply_custom_search()

    def custom_search_rows(self) -> list[tuple[str, object]]:
        out: list[tuple[str, object]] = []
        for _widget, text, focus_cb in self._ext_search:
            if focus_cb is not None:
                out.append((text, focus_cb))
        return out

    def _focused_extension(self) -> str | None:
        focus = self.app.get_focus() if self.app is not None else None
        for ext_id, ctrl in self._switches.items():
            cur = focus
            while cur is not None:
                if cur is ctrl.switch:
                    return ext_id
                cur = cur.get_parent()
        return None

    def _focus_row(self, ext_id: str) -> bool:
        row = self._switches.get(ext_id)
        if row is not None:
            row.grab_focus()
            if self._focus_ext == ext_id:
                self._focus_ext = None
        return False

    def _apply_list(self, data: list[S.ExtInfo]) -> None:
        self.extensions = data
        group = self._group
        if group is None:
            return
        for w in self._ext_rows:
            try:
                group.remove(w)
            except Exception:
                pass
        self._ext_rows = []
        self._ext_search = []
        self._switches = {}
        self._empty_row = None
        if not data:
            row = Adw.ActionRow(title=_("extensions-none"))
            row.set_activatable(False)
            row.set_focusable(False)
            set_a11y(row, _("extensions-none"), _("extensions-none"))
            group.add(row)
            self._ext_rows.append(row)
            self._empty_row = row
            return
        for e in data:
            status_parts = [_("ext-version", version=e.version)]
            if e.kind == "plugin":
                status_parts.append(_("ext-kind-plugin"))
            else:
                status_parts.append(_("ext-running") if e.running else _("ext-stopped"))
            for d in e.diags:
                status_parts.append(d.message)
            subtitle = " · ".join(status_parts)
            search_text = " ".join(
                x.lower() for x in (e.id, e.name, e.version, e.kind, subtitle,
                                    " ".join(d.message for d in e.diags)) if x
            )
            if e.kind == "plugin":
                row = Adw.ActionRow(title=e.name, subtitle=subtitle + " · " + _("ext-plugin-readonly"))
                row.set_activatable(False)
                row.set_focusable(False)
                desc = _("ext-plugin-hint") + (" " + " ".join(d.message for d in e.diags) if e.diags else "")
                set_a11y(row, e.name, desc)
                group.add(row)
                self._ext_rows.append(row)
                self._ext_search.append((row, search_text, None))
                continue
            label = _("ext-switch-name", name=e.name)
            desc = _("ext-switch-help")
            if e.diags:
                desc += " " + " ".join(d.message for d in e.diags)
            row = SwitchControl(e.name, desc, active=bool(e.enabled), name=label, subtitle=subtitle)
            set_a11y(row.widget, e.name, desc)
            row.switch.connect("notify::active", self._toggle, e.id)
            group.add(row.widget)
            self._ext_rows.append(row.widget)
            self._switches[e.id] = row
            self._ext_search.append((row.widget, search_text, row.grab_focus))

    def _toggle(self, switch, _pspec, ext_id: str) -> None:
        on = bool(switch.get_active())
        client = self.app.client
        op = "toggle:" + ext_id
        if not self.begin_op(op):
            # Reconcile the widget from the server instead of queueing a second mutation.
            self.app.request_refresh({"extensions", "settings"})
            return

        def done(diags):
            self.end_op(op)
            self.app.handle_diags(diags)
            self._focus_ext = ext_id
            self.app.request_refresh({"extensions", "settings"})

        def fail(exc):
            self.end_op(op)
            self.app.show_exception(exc, focus_status=True)
            self.app.request_refresh({"extensions", "settings"})

        self.app.run_async(lambda: client.extensions_set_enabled(ext_id, on), done, fail)
