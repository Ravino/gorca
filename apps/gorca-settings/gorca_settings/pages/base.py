"""Shared page scaffolding: PreferencesPage + schema row groups + search filter."""

from __future__ import annotations

import os
from typing import Any, Callable

import gi

gi.require_version("Gtk", "4.0")
gi.require_version("Adw", "1")
from gi.repository import Adw, Gtk  # noqa: E402

from ..i18n import _  # noqa: E402
from ..rows import (  # noqa: E402
    RowEditor,
    make_dropdown,
    make_row,
    set_a11y,
    set_tree_allowed,
    setting_description,
)
from ..schema import KeyDef  # noqa: E402


class Page:
    """Base page. Subclasses set id/title_key/host_sections/claim_paths and override hooks."""

    id: str = ""
    title_key: str = ""
    host_sections: set[str] = set()
    claim_paths: set[str] = set()
    dynamic_title: str = ""

    def __init__(self, app, page_id: str | None = None, title: str | None = None) -> None:
        self.app = app
        if page_id is not None:
            self.id = page_id
        if title is not None:
            self.dynamic_title = title
        self.widget = Adw.PreferencesPage()
        self.widget.set_title(self.title())
        self.units: list[tuple[Adw.PreferencesGroup, list[RowEditor]]] = []
        self.rows: dict[str, RowEditor] = {}
        self.extra_groups: list[Adw.PreferencesGroup] = []
        self.schema_keys: list[KeyDef] = []
        self._title_text = self.title()
        self._is_global = True
        self._safe_mode = False
        self._page_allowed = True
        self._search_query = ""
        self._op_busy: set[str] = set()

    # ---- async mutation guards --------------------------------------------------
    def begin_op(self, op: str) -> bool:
        """Claim a per-page mutation slot; returns False when the same op is already in flight."""
        key = "%s:%s" % (self.id, op)
        busy = getattr(self.app, "_busy_ops", None)
        if isinstance(busy, set):
            if key in busy:
                return False
            busy.add(key)
        self._op_busy.add(op)
        return True

    def end_op(self, op: str) -> None:
        self._op_busy.discard(op)
        busy = getattr(self.app, "_busy_ops", None)
        if isinstance(busy, set):
            busy.discard("%s:%s" % (self.id, op))

    # ---- identity ---------------------------------------------------------------
    def title(self) -> str:
        if self.title_key:
            return _(self.title_key)
        return self.dynamic_title or _("page-other")

    def refresh_title(self) -> None:
        self._title_text = self.title()
        self.widget.set_title(self._title_text)

    # ---- group / row helpers ----------------------------------------------------
    def add_group(self, title: str | None = None, description: str | None = None) -> Adw.PreferencesGroup:
        group = Adw.PreferencesGroup(title=title or None, description=description or None)
        if title:
            group.update_property([Gtk.AccessibleProperty.LABEL], [title])
        if description:
            group.update_property([Gtk.AccessibleProperty.DESCRIPTION], [description])
        self.widget.add(group)
        self.extra_groups.append(group)
        return group

    def add_schema_group(
        self,
        keys: list[KeyDef],
        title: str | None = None,
        description: str | None = None,
        styles: dict[str, str] | None = None,
        searchable: bool = True,
    ) -> Adw.PreferencesGroup:
        group = self.add_group(title, description)
        rows: list[RowEditor] = []
        for defn in keys:
            row = make_row(defn, self.app.on_row_change, style=(styles or {}).get(defn.path))
            group.add(row.widget)
            self.rows[defn.path] = row
            rows.append(row)
            self.app.attach_row(self, row)
        if searchable:
            if rows:
                self.units.append((group, rows))
        return group

    def render_schema_keys(
        self,
        keys: list[KeyDef],
        styles: dict[str, str] | None = None,
        consumed: set[str] | None = None,
    ) -> None:
        consumed = consumed or set()
        by_section: dict[str, list[KeyDef]] = {}
        order: list[str] = []
        for defn in keys:
            if defn.path in consumed:
                continue
            if defn.section not in by_section:
                by_section[defn.section] = []
                order.append(defn.section)
            by_section[defn.section].append(defn)
        for section in order:
            title = self.app.schema.section_title(section) if self.app.schema else ""
            self.add_schema_group(by_section[section], title=title or self.title(), styles=styles)

    # ---- lifecycle hooks --------------------------------------------------------
    def build(self, keys: list[KeyDef]) -> None:
        self.schema_keys = keys
        self.build_extra(keys)
        self.render_schema_keys(keys)

    def build_extra(self, keys: list[KeyDef]) -> None:
        return None

    def fetch(self, client) -> Any:
        return None

    def apply(self, data: Any) -> None:
        return None

    def on_show(self) -> None:
        return None

    def shutdown(self) -> None:
        return None

    # ---- search / target / dirty ------------------------------------------------
    def filter_rows(self, query: str) -> int:
        self._search_query = query
        matched = 0
        for group, rows in self.units:
            any_visible = False
            for row in rows:
                visible = (query in row.search_text) if query else True
                row.set_search_visible(visible)
                if visible:
                    any_visible = True
                    if query:
                        matched += 1
            group.set_visible(any_visible or not query)
        matched += self.filter_custom_rows(query)
        return matched

    def filter_custom_rows(self, query: str) -> int:
        """Filter page-specific rows/groups; returns the number of matching custom rows."""
        return 0

    def custom_search_rows(self) -> list[tuple[str, Callable[[], None]]]:
        """Return (search_text, focus callback) for custom rows in display order."""
        return []

    def apply_values(self, values: dict[str, Any], dirty_keys: set[str], skip: set[str]) -> None:
        for path, row in self.rows.items():
            if path in skip:
                continue
            if path in values:
                row.set_value(values[path], path in dirty_keys)
            row.set_dirty(path in dirty_keys)

    def set_target_state(self, is_global: bool, safe_mode: bool, allowed: bool) -> None:
        self._is_global = is_global
        self._safe_mode = safe_mode
        self._page_allowed = allowed
        for row in self.rows.values():
            row_allowed = allowed and (is_global or not row.defn.is_base)
            reason = None
            if safe_mode and not is_global:
                row_allowed = False
                reason = _("safe-mode-banner")
            elif not row_allowed and not is_global:
                reason = _("key-global-only")
            row.set_edit_allowed(row_allowed, reason)
        self.set_custom_state(is_global, safe_mode, allowed)

    def set_custom_state(self, is_global: bool, safe_mode: bool, allowed: bool) -> None:
        """Apply target/safe-mode state to non-schema controls (subclasses override)."""
        return None

    def mutations_allowed(self) -> bool:
        """True when this page's content mutations are allowed by target/safe-mode state."""
        return bool(self._page_allowed) and not self._safe_mode

    def mutation_reason(self) -> str | None:
        if self._safe_mode:
            return _("safe-mode-banner")
        if not self._page_allowed:
            return _("err-unavailable")
        return None


# ---- shared form widgets --------------------------------------------------------------------
def make_action_row(group: Adw.PreferencesGroup, title: str, subtitle: str = "",
                    description: str | None = None) -> Adw.ActionRow:
    row = Adw.ActionRow(title=title, subtitle=subtitle or None)
    row.set_activatable(False)
    row.set_focusable(False)
    set_a11y(row, title, description if description is not None else (subtitle or title))
    group.add(row)
    return row


def make_button(group: Adw.PreferencesGroup, label: str, description: str,
                on_click) -> Gtk.Button:
    btn = Gtk.Button(label=label)
    btn.set_halign(Gtk.Align.START)
    set_a11y(btn, label, description)
    btn.connect("clicked", lambda *_a: on_click())
    group.add(btn)
    return btn


def make_button_row(group: Adw.PreferencesGroup, title: str, subtitle: str,
                    button_label: str, description: str, on_click):
    row = make_action_row(group, title, subtitle, description)
    btn = Gtk.Button(label=button_label)
    btn.set_valign(Gtk.Align.CENTER)
    set_a11y(btn, button_label, description)
    btn.connect("clicked", lambda *_a: on_click())
    row.add_suffix(btn)
    return row, btn


def make_entry_row(group: Adw.PreferencesGroup, title: str, description: str,
                   text: str = "", max_length: int | None = None) -> Adw.EntryRow:
    from ..rows import tune_entry_row
    row = Adw.EntryRow(title=title)
    row.set_text(text)
    row.set_show_apply_button(False)
    if max_length:
        try:
            row.set_max_length(max_length)
        except Exception:
            pass
    tune_entry_row(row, title, description, max_length)
    group.add(row)
    return row


def make_readonly_entry_row(group: Adw.PreferencesGroup, title: str, description: str,
                            text: str = "") -> Adw.EntryRow:
    from ..rows import tune_entry_row
    row = Adw.EntryRow(title=title)
    row.set_text(text)
    row.set_show_apply_button(False)
    row.set_editable(False)
    try:
        row.set_can_focus(False)
    except Exception:
        pass
    tune_entry_row(row, title, description)
    group.add(row)
    return row


def apply_entry_accessibility(row: Adw.EntryRow, label: str, description: str) -> None:
    from ..rows import tune_entry_row
    tune_entry_row(row, label, description)


MAX_IMPORT_BYTES = 4 * 1024 * 1024


def read_bounded_file(path: str, limit: int = MAX_IMPORT_BYTES) -> bytes:
    """Read a regular file only after checking its size and reading at most limit+1 bytes."""
    st = os.stat(path)
    if st.st_size > limit:
        raise ValueError("file exceeds %d bytes" % limit)
    with open(path, "rb") as handle:
        data = handle.read(limit + 1)
    if len(data) > limit:
        raise ValueError("file exceeds %d bytes" % limit)
    return data


class OptionCombo:
    """A non-schema selector row: ActionRow + Gtk.DropDown with (value, label) options.

    Like EnumRow, it avoids Adw.ComboRow because libadwaita 1.7 does not expose the
    accessible description of ComboRow over AT-SPI.
    """

    def __init__(self, group: Adw.PreferencesGroup, title: str, description: str,
                 options: list[tuple[str, str]] | None = None,
                 on_change=None) -> None:
        description = setting_description(title, "", description)
        self.row = Adw.ActionRow(title=title, subtitle=description)
        self.row.set_activatable(False)
        self.row.set_focusable(False)
        self._title = title
        self._base_desc = description
        self._allowed = True
        self._reason: str | None = None
        self._dropdown = make_dropdown([])
        self._dropdown.set_valign(Gtk.Align.CENTER)
        self._dropdown.set_size_request(180, -1)
        set_a11y(self.row, title, description)
        set_a11y(self._dropdown, title, description)
        self._dropdown.set_tooltip_text(description)
        self.on_change = on_change
        self._options: list[tuple[str, str]] = []
        self._updating = False
        self.set_options(options or [])
        self._dropdown.connect("notify::selected", self._changed)
        self._dropdown.connect("map", lambda _d: self._sync_a11y())
        group.add(self.row)
        self._sync_a11y()

    def set_options(self, options: list[tuple[str, str]], selected: str | None = None) -> None:
        options = list(options)
        current = self.value()
        if options == self._options and (selected is None or selected == current):
            return
        self._updating = True
        try:
            self._options = options
            self._dropdown.set_model(Gtk.StringList.new([label for _v, label in self._options]))
            idx = 0
            if selected is not None:
                for i, (value, _label) in enumerate(self._options):
                    if value == selected:
                        idx = i
                        break
                else:
                    idx = 0 if self._options else int(self._dropdown.get_selected())
            if self._options:
                self._dropdown.set_selected(idx)
        finally:
            self._updating = False
        self._sync_a11y()

    def value(self) -> str | None:
        idx = int(self._dropdown.get_selected())
        if 0 <= idx < len(self._options):
            return self._options[idx][0]
        return None

    def set_value(self, value: str | None) -> None:
        if value is None:
            return
        self._updating = True
        try:
            for i, (val, _label) in enumerate(self._options):
                if val == value:
                    self._dropdown.set_selected(i)
                    break
        finally:
            self._updating = False

    def _effective_desc(self) -> str:
        if not self._allowed and self._reason:
            return (self._base_desc + " " + self._reason).strip() if self._base_desc else self._reason
        return self._base_desc

    def _sync_a11y(self) -> None:
        idx = int(self._dropdown.get_selected())
        cur = self._options[idx][1] if 0 <= idx < len(self._options) else ""
        name = f"{self._title}: {cur}" if cur else self._title
        desc = self._effective_desc()
        set_a11y(self._dropdown, name, desc)
        set_a11y(self.row, self._title, desc)
        self._dropdown.set_tooltip_text(desc)

    def _changed(self, _dropdown, _pspec) -> None:
        if self._updating:
            return
        self._sync_a11y()
        if self.on_change:
            self.on_change(self.value())

    def set_sensitive(self, value: bool) -> None:
        self._dropdown.set_sensitive(bool(value))

    def set_allowed(self, allowed: bool, reason: str | None = None) -> None:
        self._allowed = bool(allowed)
        self._reason = None if allowed else reason
        self._dropdown.set_sensitive(bool(allowed))
        self._sync_a11y()

    def set_description(self, description: str) -> None:
        self._base_desc = description
        self._sync_a11y()

    def focus(self) -> None:
        try:
            self._dropdown.grab_focus()
        except Exception:
            pass
