"""Schema-driven row widgets (ADR-0011 section 2.7).

One widget per `KeyDef`, chosen by `ty`:
  bool -> Adw.SwitchRow, int -> Adw.ActionRow + Gtk.SpinButton (or a slider + spin pair
  for the Speech page), enum -> Adw.ComboRow, str -> Adw.EntryRow, strlist ->
  Adw.ExpanderRow list editor, map -> Adw.ExpanderRow of switches.

`Adw.SpinRow` is deliberately not used: in GTK 4.18 / libadwaita 1.7 it exposes its
accessible role as PRESENTATION, so the spin button and its value disappear from the
AT-SPI tree (measured 2026-12-19, see the M14 S-6 report). An ActionRow with a named
Gtk.SpinButton keeps the control and its value visible to screen readers.
"""

from __future__ import annotations

import copy
from typing import Any, Callable

import gi

gi.require_version("Gtk", "4.0")
gi.require_version("Adw", "1")
from gi.repository import Adw, GLib, Gtk  # noqa: E402

from .i18n import _  # noqa: E402
from .schema import KeyDef  # noqa: E402


def set_a11y(widget: Gtk.Widget, label: str | None = None, description: str | None = None) -> None:
    """Set the accessible name/description a screen reader reads for `widget`."""
    if label is not None:
        widget.update_property([Gtk.AccessibleProperty.LABEL], [label])
        try:
            widget._a11y_label = label
        except Exception:
            pass
    if description is not None:
        widget.update_property([Gtk.AccessibleProperty.DESCRIPTION], [description])
        try:
            widget._a11y_desc = description
        except Exception:
            pass


def setting_description(label: str, path: str, help_text: str) -> str:
    """Accessible description for a schema key, with a localized fallback for empty help.

    Extension manifests may omit `help` (ADR-0011 treats it as optional), and the server
    then reports `help=""`. Every interactive control still needs a description, so fall
    back to a sentence naming the setting.
    """
    text = (help_text or "").strip()
    if text:
        return text
    shown = (label or "").strip() or (path or "").strip() or _("group-other")
    return _("row-default-help", label=shown)


def make_text_button(visible: str, accessible_name: str, description: str) -> Gtk.Button:
    """A text button whose accessible name differs from its visible label.

    Gtk.Button(label=...) exposes the visible text as its AT-SPI name and ignores
    update_property(LABEL) (measured on GTK 4.18). A button with an explicit Gtk.Label child
    keeps the visible text while accepting its own accessible name and description.
    """
    btn = Gtk.Button()
    btn.set_child(Gtk.Label(label=visible))
    set_a11y(btn, accessible_name, description)
    btn.set_tooltip_text(description)
    return btn


def set_tree_allowed(widget: Gtk.Widget, allowed: bool, reason: str | None = None) -> None:
    """Enable/disable a control subtree and append a reason to accessible descriptions.

    The base description of every node that carries `_a11y_desc` is captured once in
    `_base_a11y_desc`, so repeated calls (safe mode, target changes, rebuilds) neither lose the
    original help text nor duplicate the reason.
    """
    for node in [widget, *descendants(widget)]:
        try:
            node.set_sensitive(bool(allowed))
        except Exception:
            pass
        if not hasattr(node, "_a11y_desc"):
            continue
        if not hasattr(node, "_base_a11y_desc"):
            try:
                node._base_a11y_desc = getattr(node, "_a11y_desc", "")
            except Exception:
                pass
        base = getattr(node, "_base_a11y_desc", "") or ""
        if allowed or not reason:
            desc = base
        else:
            desc = (base + " " + reason).strip() if base else reason
        label = getattr(node, "_a11y_label", None)
        if label is not None:
            set_a11y(node, label, desc)
        else:
            set_a11y(node, description=desc)
        try:
            node.set_tooltip_text(desc or None)
        except Exception:
            pass


def _label_text(widget: Gtk.Widget) -> str:
    for w in descendants(widget):
        if isinstance(w, Gtk.Label):
            return w.get_text()
    return ""


def _fix_dropdown_popup(dropdown: Gtk.DropDown) -> None:
    popover = next((w for w in descendants(dropdown) if isinstance(w, Gtk.Popover)), None)
    if popover is None:
        return
    desc = getattr(dropdown, "_a11y_desc", "") or _("dropdown-option-help")

    def apply_names() -> bool:
        for w in descendants(popover):
            try:
                if w.get_accessible_role() == Gtk.AccessibleRole.LIST_ITEM:
                    text = _label_text(w)
                    if text:
                        w.update_property([Gtk.AccessibleProperty.LABEL], [text])
                    w.update_property(
                        [Gtk.AccessibleProperty.DESCRIPTION],
                        [getattr(dropdown, "_a11y_desc", "") or desc],
                    )
            except Exception:
                pass
        return False

    def on_show(*_a) -> None:
        GLib.idle_add(apply_names)

    try:
        popover.connect("show", on_show)
        popover.connect("map", on_show)
    except Exception:
        pass


def make_dropdown(labels: list[str] | None = None) -> Gtk.DropDown:
    """Gtk.DropDown whose popup options are named and described over AT-SPI.

    Gtk.DropDown's default popup rows are focusable GtkListItemWidgets with an empty
    accessible name and description (measured 2026-12-19); the focused option was therefore
    an unnamed list item. The popup's internal GtkListItemWidgets are patched when it opens
    with the option label and the dropdown's help description.
    """
    dropdown = Gtk.DropDown(model=Gtk.StringList.new(list(labels or [])))
    _fix_dropdown_popup(dropdown)
    return dropdown


def descendants(widget: Gtk.Widget):
    """Yield every descendant widget in depth-first order."""
    stack = [widget.get_first_child()]
    while stack:
        node = stack.pop()
        if node is None:
            continue
        yield node
        sibling = node.get_next_sibling()
        if sibling is not None:
            stack.append(sibling)
        child = node.get_first_child()
        if child is not None:
            stack.append(child)


def find_editable_child(row: Gtk.Widget) -> Gtk.Widget | None:
    for w in descendants(row):
        try:
            role = w.get_accessible_role()
        except Exception:
            role = Gtk.AccessibleRole.NONE
        if role in (Gtk.AccessibleRole.TEXT_BOX, Gtk.AccessibleRole.SEARCH):
            return w
    return None


def tune_entry_row(row: Adw.EntryRow, label: str, description: str, max_len: int | None = None) -> Gtk.Widget | None:
    set_a11y(row, label, description)
    if max_len is not None and max_len > 0:
        try:
            row.set_max_length(int(max_len))
        except Exception:
            pass
    inner = find_editable_child(row)
    if inner is not None:
        set_a11y(inner, label, description)
    return inner


class SwitchControl:
    """An ActionRow with a plain Gtk.Switch suffix.

    Adw.SwitchRow is deliberately not used: in GTK 4.18 / libadwaita 1.7 its accessible
    description is dropped over AT-SPI (both the row and its inner switch report an empty
    description, measured 2026-12-19, see the M14 S-6 report). A plain Gtk.Switch inside
    an ActionRow exposes the accessible name and help description and is keyboard-operable.
    """

    def __init__(self, label: str, description: str, active: bool = False,
                 name: str | None = None, subtitle: str | None = None) -> None:
        self.label = label
        self.name = name or label
        description = setting_description(label, "", description)
        self.description = description
        self._base_description = description
        self._allowed = True
        self._reason: str | None = None
        self.widget = Adw.ActionRow(title=label, subtitle=subtitle if subtitle is not None else description)
        self.widget.set_activatable(False)
        self.widget.set_focusable(False)
        set_a11y(self.widget, label, description)
        sw = Gtk.Switch()
        sw.set_active(bool(active))
        sw.set_valign(Gtk.Align.CENTER)
        sw.set_halign(Gtk.Align.CENTER)
        set_a11y(sw, self.name, description)
        sw.set_tooltip_text(description)
        self.widget.add_suffix(sw)
        self.switch = sw

    def get_active(self) -> bool:
        return bool(self.switch.get_active())

    def set_active(self, value: bool) -> None:
        self.switch.set_active(bool(value))

    def set_sensitive(self, value: bool) -> None:
        self.widget.set_sensitive(bool(value))

    def grab_focus(self) -> None:
        try:
            self.switch.grab_focus()
        except Exception:
            pass

    def _effective_description(self) -> str:
        base = self._base_description
        if not self._allowed and self._reason:
            return (base + " " + self._reason).strip() if base else self._reason
        return base

    def _apply_description(self) -> None:
        desc = self._effective_description()
        self.description = desc
        set_a11y(self.widget, self.label, desc)
        set_a11y(self.switch, self.name, desc)
        self.switch.set_tooltip_text(desc)

    def set_allowed(self, allowed: bool, reason: str | None = None) -> None:
        self._allowed = bool(allowed)
        self._reason = None if allowed else reason
        self.widget.set_sensitive(bool(allowed))
        self.switch.set_sensitive(bool(allowed))
        self._apply_description()

    def update(self, label: str, description: str, active: bool | None = None,
               name: str | None = None, subtitle: str | None = None) -> None:
        """Update an existing row in place without replacing its widgets (keeps keyboard focus)."""
        self.label = label
        if name is not None:
            self.name = name
        self._base_description = description
        self.widget.set_title(label)
        if subtitle is not None:
            self.widget.set_subtitle(subtitle)
        if active is not None:
            self.switch.set_active(bool(active))
        self._apply_description()

    def set_description(self, desc: str) -> None:
        self._base_description = desc
        self._apply_description()

    def set_name(self, name: str) -> None:
        self.name = name
        self._apply_description()


class RowEditor:
    """Base class: one schema key rendered as a preferences row."""

    def __init__(self, defn: KeyDef, on_change: Callable[["RowEditor", Any, bool], None]) -> None:
        self.defn = defn
        self.on_change = on_change
        self.server_value: Any = copy.deepcopy(defn.default)
        self._updating = False
        self._available_reason: str | None = None
        self._dirty = False
        self._a11y_help = setting_description(defn.label, defn.path, defn.help)
        self.widget: Gtk.Widget = self._build()
        self._apply_description()
        self.search_text = " ".join(
            x.lower() for x in (defn.path, defn.label, defn.help, defn.section) if x
        )

    # -- overridable --------------------------------------------------------------
    def _build(self) -> Gtk.Widget:  # pragma: no cover - abstract
        raise NotImplementedError

    def _update_widget(self, value: Any) -> None:  # pragma: no cover - abstract
        raise NotImplementedError

    def focus_widget(self) -> Gtk.Widget:
        return self.widget

    # -- shared -------------------------------------------------------------------
    def emit(self, value: Any, immediate: bool = False) -> None:
        if self._updating:
            return
        self.on_change(self, value, immediate)

    def set_value(self, value: Any, dirty: bool = False) -> None:
        self.server_value = copy.deepcopy(value)
        self._updating = True
        try:
            self._update_widget(value)
        finally:
            self._updating = False

    def set_edit_allowed(self, allowed: bool, reason: str | None = None) -> None:
        self._available_reason = None if allowed else (reason or _("key-global-only"))
        self.widget.set_sensitive(bool(allowed))
        # GTK propagates sensitivity for input, but AT-SPI reports the inner control's own
        # sensitive property; set it explicitly so a disabled row reads as disabled.
        for child in descendants(self.widget):
            try:
                child.set_sensitive(bool(allowed))
            except Exception:
                pass
        self._apply_description()

    def _base_description(self) -> str:
        return self._a11y_help

    def _apply_description(self) -> None:
        desc = self._base_description()
        if self._available_reason:
            desc = (desc + " " if desc else "") + self._available_reason
        if self._dirty:
            desc = (desc + " " if desc else "") + _("row-dirty-hint")
        self._set_description(desc)

    def set_dirty(self, dirty: bool) -> None:
        dirty = bool(dirty)
        if dirty != self._dirty:
            self._dirty = dirty
            self._apply_description()

    def _set_description(self, desc: str) -> None:
        set_a11y(self.widget, description=desc)

    def set_search_visible(self, visible: bool) -> None:
        self.widget.set_visible(bool(visible))

    def focus(self) -> None:
        target = self.focus_widget()
        try:
            target.grab_focus()
        except Exception:
            pass

    def row_name(self) -> str:
        return self.defn.label


class BoolRow(RowEditor):
    def _build(self) -> Gtk.Widget:
        d = self.defn
        ctrl = SwitchControl(d.label, self._a11y_help, active=bool(d.default), subtitle=d.help)
        self._ctrl = ctrl
        self._row = ctrl.widget
        ctrl.switch.connect("notify::active", self._on_active)
        return ctrl.widget

    def _on_active(self, switch, _pspec) -> None:
        if self._updating:
            return
        self.emit(bool(switch.get_active()))

    def _update_widget(self, value: Any) -> None:
        self._ctrl.set_active(bool(value))

    def _set_description(self, desc: str) -> None:
        set_a11y(self._row, description=desc)
        self._ctrl.set_description(desc)

    def focus_widget(self) -> Gtk.Widget:
        return self._ctrl.switch


class IntRow(RowEditor):
    """ActionRow + Gtk.SpinButton (keyboard reachable, visible to AT-SPI)."""

    def _build(self) -> Gtk.Widget:
        d = self.defn
        row = Adw.ActionRow(title=d.label, subtitle=d.help)
        row.set_activatable(False)
        row.set_focusable(False)
        set_a11y(row, d.label, self._a11y_help)
        lo = d.min_value if d.min_value is not None else -2147483648
        hi = d.max_value if d.max_value is not None else 2147483647
        step = d.step
        page = max(step, (hi - lo) // 10 if hi > lo else step)
        adj = Gtk.Adjustment(
            lower=lo, upper=hi, step_increment=step, page_increment=page,
            value=float(d.default if isinstance(d.default, (int, float)) else lo),
        )
        spin = Gtk.SpinButton(adjustment=adj, climb_rate=1.0, digits=0)
        spin.set_numeric(True)
        spin.set_width_chars(6)
        spin.set_valign(Gtk.Align.CENTER)
        set_a11y(spin, _("row-value-name", label=d.label), self._a11y_help)
        row.add_suffix(spin)
        self._row = row
        self._spin = spin
        self._adj = adj
        spin.connect("value-changed", self._on_value)
        try:
            spin.connect("activate", self._on_activate)
        except Exception:
            pass
        return row

    def _on_value(self, spin) -> None:
        if self._updating:
            return
        value = int(round(spin.get_value()))
        low = self.defn.min_value
        high = self.defn.max_value
        if low is not None:
            value = max(low, value)
        if high is not None:
            value = min(high, value)
        self.emit(value)

    def _on_activate(self, spin) -> None:
        if self._updating:
            return
        value = int(round(spin.get_value()))
        self.emit(value, True)

    def _update_widget(self, value: Any) -> None:
        self._adj.set_value(float(int(value)))

    def _set_description(self, desc: str) -> None:
        set_a11y(self._row, description=desc)
        set_a11y(self._spin, description=desc)

    def focus_widget(self) -> Gtk.Widget:
        return self._spin


class SliderIntRow(IntRow):
    """Speech rate/pitch/volume: a slider with a linked spin box (A11Y-2)."""

    def _build(self) -> Gtk.Widget:
        d = self.defn
        row = Adw.ActionRow(title=d.label, subtitle=d.help)
        row.set_activatable(False)
        row.set_focusable(False)
        set_a11y(row, d.label, self._a11y_help)
        lo = d.min_value if d.min_value is not None else 0
        hi = d.max_value if d.max_value is not None else 100
        step = d.step
        adj = Gtk.Adjustment(
            lower=lo, upper=hi, step_increment=step, page_increment=max(step, (hi - lo) // 10),
            value=float(d.default if isinstance(d.default, (int, float)) else lo),
        )
        box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
        box.set_valign(Gtk.Align.CENTER)
        scale = Gtk.Scale(orientation=Gtk.Orientation.HORIZONTAL, adjustment=adj)
        scale.set_draw_value(False)
        scale.set_hexpand(True)
        scale.set_size_request(160, -1)
        set_a11y(scale, _("row-slider-name", label=d.label), _("row-slider-help", label=d.label))
        spin = Gtk.SpinButton(adjustment=adj, climb_rate=1.0, digits=0)
        spin.set_numeric(True)
        spin.set_width_chars(5)
        set_a11y(spin, _("row-value-name", label=d.label), self._a11y_help)
        box.append(scale)
        box.append(spin)
        row.add_suffix(box)
        self._row = row
        self._adj = adj
        self._scale = scale
        self._spin = spin
        scale.connect("value-changed", self._on_scale)
        spin.connect("value-changed", self._on_value)
        return row

    def _on_scale(self, scale) -> None:
        if self._updating:
            return
        self.emit(self._clamped(scale.get_value()))

    def _clamped(self, raw: float) -> int:
        value = int(round(raw))
        low = self.defn.min_value
        high = self.defn.max_value
        if low is not None:
            value = max(low, value)
        if high is not None:
            value = min(high, value)
        return value

    def _update_widget(self, value: Any) -> None:
        self._adj.set_value(float(int(value)))

    def _set_description(self, desc: str) -> None:
        set_a11y(self._row, description=desc)
        set_a11y(self._spin, description=desc)
        set_a11y(self._scale, description=desc)

    def focus_widget(self) -> Gtk.Widget:
        return self._scale


class EnumRow(RowEditor):
    """Enum row: ActionRow + Gtk.DropDown.

    Adw.ComboRow is deliberately not used: in GTK 4.18 / libadwaita 1.7 its accessible
    description is not exposed over AT-SPI (measured 2026-12-19, see the M14 S-6 report);
    a Gtk.DropDown inside an ActionRow keeps both the accessible name and the help
    description visible to screen readers and is fully keyboard-operable.
    """

    def _build(self) -> Gtk.Widget:
        d = self.defn
        row = Adw.ActionRow(title=d.label, subtitle=d.help)
        row.set_activatable(False)
        row.set_focusable(False)
        set_a11y(row, d.label, self._a11y_help)
        self._options = d.options
        labels = [label for _value, label in self._options]
        dropdown = make_dropdown(labels)
        dropdown.set_valign(Gtk.Align.CENTER)
        dropdown.set_size_request(180, -1)
        set_a11y(dropdown, d.label, self._a11y_help)
        dropdown.set_tooltip_text(self._a11y_help)
        idx = self._index_of(d.default)
        if idx is not None:
            dropdown.set_selected(idx)
        row.add_suffix(dropdown)
        self._row = row
        self._dropdown = dropdown
        self._desc = self._a11y_help
        dropdown.connect("notify::selected", self._on_selected)
        dropdown.connect("map", lambda _d: self._sync_a11y())
        self._sync_a11y()
        return row

    def _sync_a11y(self) -> None:
        d = self.defn
        idx = int(self._dropdown.get_selected())
        cur = self._options[idx][1] if 0 <= idx < len(self._options) else ""
        name = f"{d.label}: {cur}" if cur else d.label
        desc = getattr(self, "_desc", self._a11y_help)
        set_a11y(self._dropdown, name, desc)
        self._dropdown.set_tooltip_text(desc)

    def _index_of(self, value: Any) -> int | None:
        for i, (val, _label) in enumerate(self._options):
            if val == value:
                return i
        return None

    def _on_selected(self, dropdown, _pspec) -> None:
        if self._updating:
            return
        self._sync_a11y()
        idx = int(dropdown.get_selected())
        if 0 <= idx < len(self._options):
            self.emit(self._options[idx][0])

    def _update_widget(self, value: Any) -> None:
        idx = self._index_of(value)
        if idx is not None:
            self._dropdown.set_selected(idx)
            self._sync_a11y()

    def _set_description(self, desc: str) -> None:
        self._desc = desc
        set_a11y(self._row, description=desc)
        self._sync_a11y()

    def focus_widget(self) -> Gtk.Widget:
        return self._dropdown


class StrRow(RowEditor):
    def _build(self) -> Gtk.Widget:
        d = self.defn
        row = Adw.EntryRow(title=d.label)
        row.set_text(str(d.default if isinstance(d.default, str) else ""))
        row.set_show_apply_button(False)
        self._inner = tune_entry_row(row, d.label, self._a11y_help, d.max_len)
        self._row = row
        row.connect("changed", self._on_changed)
        for sig in ("entry-activated", "activate", "apply"):
            try:
                row.connect(sig, self._on_activate)
                break
            except TypeError:
                continue
        return row

    def _on_changed(self, row) -> None:
        if self._updating:
            return
        text = row.get_text()
        if self.defn.max_len is not None:
            text = text[: self.defn.max_len]
        self.emit(text)

    def _on_activate(self, row, _arg=None) -> None:
        if self._updating:
            return
        self.emit(row.get_text(), True)

    def _update_widget(self, value: Any) -> None:
        self._row.set_text(str(value))

    def _set_description(self, desc: str) -> None:
        set_a11y(self._row, description=desc)
        if self._inner is not None:
            set_a11y(self._inner, description=desc)

    def focus_widget(self) -> Gtk.Widget:
        return self._inner or self._row


class StrListRow(RowEditor):
    """ExpanderRow list editor: one entry + remove button per item, plus Add."""

    def _build(self) -> Gtk.Widget:
        d = self.defn
        exp = Adw.ExpanderRow(title=d.label, subtitle=d.help)
        set_a11y(exp, d.label, self._a11y_help)
        self._exp = exp
        self._children: list[Gtk.Widget] = []
        self._items: list[str] = []
        self._item_widgets: list[tuple[Adw.EntryRow, Gtk.Button, Gtk.Widget | None]] = []
        self._populate(list(d.default) if isinstance(d.default, (list, tuple)) else [])
        return exp

    def _clear(self) -> None:
        for child in self._children:
            try:
                self._exp.remove(child)
            except Exception:
                pass
        self._children = []
        self._item_widgets = []

    def _populate(self, items: list[str], focus_index: int | None = None) -> None:
        was_updating = self._updating
        self._updating = True
        try:
            self._clear()
            self._items = [str(x) for x in items]
            for i, text in enumerate(self._items):
                entry = Adw.EntryRow(title=self.defn.label)
                entry.set_text(text)
                if self.defn.max_len:
                    try:
                        entry.set_max_length(int(self.defn.max_len))
                    except Exception:
                        pass
                entry_label = _("row-item-entry", label=self.defn.label, n=i + 1)
                inner = tune_entry_row(entry, entry_label, _("row-item-help", n=i + 1), self.defn.max_len)
                entry.connect("changed", self._on_item_changed, i)
                for sig in ("entry-activated", "activate", "apply"):
                    try:
                        entry.connect(sig, self._on_item_activate, i)
                        break
                    except TypeError:
                        continue
                remove = Gtk.Button.new_from_icon_name("list-remove-symbolic")
                remove.set_tooltip_text(_("row-remove"))
                remove.set_valign(Gtk.Align.CENTER)
                set_a11y(remove, _("row-remove-item-name", n=i + 1), _("row-remove-help"))
                remove.connect("clicked", self._on_remove, i)
                entry.add_suffix(remove)
                self._exp.add_row(entry)
                self._children.append(entry)
                self._item_widgets.append((entry, remove, inner))
            if not self._items:
                empty = Adw.ActionRow(title=_("row-no-items"))
                empty.set_activatable(False)
                empty.set_focusable(False)
                self._exp.add_row(empty)
                self._children.append(empty)
            add = Gtk.Button(label=_("row-add-item"))
            add.set_halign(Gtk.Align.START)
            add.set_margin_top(6)
            add.set_margin_bottom(6)
            add.set_margin_start(12)
            set_a11y(add, _("row-add-item"), _("row-add-help"))
            add.connect("clicked", self._on_add)
            self._exp.add_row(add)
            self._children.append(add)
            self._add_button = add
        finally:
            self._updating = was_updating
        if focus_index is not None:
            self._focus_item(focus_index)

    def _focus_item(self, index: int) -> None:
        def do_focus():
            if 0 <= index < len(self._item_widgets):
                _entry, _remove, inner = self._item_widgets[index]
                target = inner or _entry
                try:
                    target.grab_focus()
                except Exception:
                    pass
            else:
                try:
                    (self._add_button if index < 0 else self._exp).grab_focus()
                except Exception:
                    pass
            return False
        from gi.repository import GLib
        GLib.idle_add(do_focus)

    def _on_item_changed(self, entry, index: int) -> None:
        if self._updating or not (0 <= index < len(self._items)):
            return
        self._items[index] = entry.get_text()
        self.emit(list(self._items))

    def _on_item_activate(self, entry, _arg, index: int) -> None:
        if self._updating or not (0 <= index < len(self._items)):
            return
        self._items[index] = entry.get_text()
        self.emit(list(self._items), True)

    def _on_add(self, _button) -> None:
        if self._updating:
            return
        self._items.append("")
        self._populate(self._items, focus_index=len(self._items) - 1)
        self.emit(list(self._items), True)

    def _on_remove(self, _button, index: int) -> None:
        if self._updating or not (0 <= index < len(self._items)):
            return
        del self._items[index]
        next_index = min(index, len(self._items) - 1)
        self._populate(self._items, focus_index=next_index)
        self.emit(list(self._items), True)

    def _update_widget(self, value: Any) -> None:
        items = [str(x) for x in value] if isinstance(value, (list, tuple)) else []
        if items != self._items:
            self._populate(items)

    def _set_description(self, desc: str) -> None:
        set_a11y(self._exp, description=desc)

    def focus_widget(self) -> Gtk.Widget:
        if self._exp.get_expanded() and self._item_widgets:
            return self._item_widgets[0][2] or self._item_widgets[0][0]
        return self._exp


class MapRow(RowEditor):
    """ExpanderRow of switches for a `map` setting (string -> bool)."""

    def _build(self) -> Gtk.Widget:
        d = self.defn
        exp = Adw.ExpanderRow(title=d.label, subtitle=d.help)
        set_a11y(exp, d.label, self._a11y_help)
        self._exp = exp
        self._children: list[Gtk.Widget] = []
        self._switches: dict[str, SwitchControl] = {}
        init = dict(d.default) if isinstance(d.default, dict) else {}
        self._populate(init)
        return exp

    def _clear(self) -> None:
        for child in self._children:
            try:
                self._exp.remove(child)
            except Exception:
                pass
        self._children = []
        self._switches = {}

    def _populate(self, values: dict[str, bool]) -> None:
        self._clear()
        if not values:
            empty = Adw.ActionRow(title=_("row-map-empty"))
            empty.set_activatable(False)
            empty.set_focusable(False)
            self._exp.add_row(empty)
            self._children.append(empty)
            return
        for key in sorted(values):
            name = _("row-map-switch-name", label=self.defn.label, key=key)
            desc = _("row-map-switch-help", key=key)
            ctrl = SwitchControl(name, desc, active=bool(values[key]))
            ctrl.switch.connect("notify::active", self._on_switch, key)
            self._exp.add_row(ctrl.widget)
            self._children.append(ctrl.widget)
            self._switches[key] = ctrl

    def _on_switch(self, switch, _pspec, key: str) -> None:
        if self._updating:
            return
        values = {k: bool(r.get_active()) for k, r in self._switches.items()}
        values[key] = bool(switch.get_active())
        self.emit(values)

    def _update_widget(self, value: Any) -> None:
        values = {str(k): bool(v) for k, v in (value or {}).items()} if isinstance(value, dict) else {}
        current = {k: bool(r.get_active()) for k, r in self._switches.items()}
        if values != current:
            self._populate(values)

    def _set_description(self, desc: str) -> None:
        set_a11y(self._exp, description=desc)

    def focus_widget(self) -> Gtk.Widget:
        if self._exp.get_expanded() and self._switches:
            return next(iter(self._switches.values())).switch
        return self._exp


def make_row(
    defn: KeyDef,
    on_change: Callable[[RowEditor, Any, bool], None],
    style: str | None = None,
) -> RowEditor:
    if defn.ty == "bool":
        return BoolRow(defn, on_change)
    if defn.ty == "int":
        if style == "slider":
            return SliderIntRow(defn, on_change)
        return IntRow(defn, on_change)
    if defn.ty == "enum":
        return EnumRow(defn, on_change)
    if defn.ty == "str":
        return StrRow(defn, on_change)
    if defn.ty == "strlist":
        return StrListRow(defn, on_change)
    if defn.ty == "map":
        return MapRow(defn, on_change)
    return StrRow(defn, on_change)
