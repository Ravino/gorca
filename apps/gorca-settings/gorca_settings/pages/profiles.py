"""Profiles page: list with enable toggles, triggers, global diff, CRUD and session pins."""

from __future__ import annotations

from typing import Any

import gi

gi.require_version("Gtk", "4.0")
gi.require_version("Adw", "1")
from gi.repository import Adw, GLib, Gtk  # noqa: E402

from .. import schema as S
from ..i18n import _
from ..rows import SwitchControl, set_a11y, set_tree_allowed
from .base import (
    OptionCombo,
    Page,
    apply_entry_accessibility,
    make_action_row,
    make_button,
    make_button_row,
    make_entry_row,
)


def trigger_summary(trig: dict[str, Any]) -> str:
    kind = str(trig.get("kind", "app"))
    app = trig.get("app") or {}
    values: list[str] = []
    for key in ("name", "exe", "desktop_id"):
        for item in app.get(key) or []:
            if item not in values:
                values.append(str(item))
    value = ", ".join(values) if values else "*"
    if kind == "window":
        return _("trigger-summary-window", value=value, title=str(trig.get("title", "*")))
    if kind == "context":
        return _("trigger-summary-context", value=str(trig.get("context", "*")))
    if kind == "site":
        path = str(trig.get("path", "") or "")
        return _("trigger-summary-site", host=str(trig.get("host", "*")), path=path)
    return _("trigger-summary-app", value=value)


def triggers_summary(triggers: list[dict[str, Any]]) -> str:
    if not triggers:
        return _("profile-triggers-none")
    sep = _("trigger-summary-sep") + " "
    return _("profile-triggers-title", summary=sep.join(trigger_summary(t) for t in triggers))


def kind_label(kind: str) -> str:
    keys = {
        "user": "profile-kind-user",
        "first-party": "profile-kind-first-party",
        "third-party": "profile-kind-third-party",
    }
    key = keys.get(kind)
    return _(key) if key else kind


class ProfilesPage(Page):
    id = "profiles"
    title_key = "page-profiles"
    host_sections = {"profiles"}
    claim_paths = {"profiles.rows"}

    def __init__(self, app) -> None:
        super().__init__(app)
        self.profiles: list[S.ProfileInfo] = []
        self.pins: dict[str, str] = {}
        self._global_values: dict[str, Any] = {}
        self._layers: dict[str, dict[str, Any]] = {}
        self.selected_id: str | None = None
        self._updating = False
        self._profile_rows: list[Gtk.Widget] = []
        self._switches: dict[str, SwitchControl] = {}
        self._row_order: list[str] = []
        self._profile_search: list[tuple[str, SwitchControl, str]] = []
        self._empty_row: Adw.ActionRow | None = None
        self._focus_after: dict[str, Any] | None = None
        self._rows_defn: S.KeyDef | None = None
        self._list_group: Adw.PreferencesGroup | None = None
        self._details_group: Adw.PreferencesGroup | None = None
        self._combo: OptionCombo | None = None
        self._triggers_row: Adw.ActionRow | None = None
        self._overrides_row: Adw.ActionRow | None = None
        self._rename_entry: Adw.EntryRow | None = None
        self._rename_button: Gtk.Button | None = None
        self._delete_button: Gtk.Button | None = None
        self._create_name: Adw.EntryRow | None = None
        self._create_kind: OptionCombo | None = None
        self._create_fields: dict[str, Adw.EntryRow] = {}
        self._create_window_kind: OptionCombo | None = None
        self._create_button: Gtk.Button | None = None
        self._pin_app: Adw.EntryRow | None = None
        self._pin_combo: OptionCombo | None = None
        self._pin_button: Gtk.Button | None = None
        self._pin_summary: Adw.ActionRow | None = None

    # ---- build --------------------------------------------------------------------------------
    def build(self, keys) -> None:
        self.schema_keys = keys
        self.build_extra(keys)
        rest = [k for k in keys if k.path != "profiles.rows"]
        if rest:
            self.render_schema_keys(rest)

    def build_extra(self, keys) -> None:
        self._rows_defn = next((k for k in keys if k.path == "profiles.rows"), None)
        title = self._rows_defn.label if self._rows_defn else _("profiles-list-group")
        desc = self._rows_defn.help if self._rows_defn else None
        self._list_group = self.add_group(title, desc)
        self._details_group = self.add_group(_("profiles-select"))
        self._combo = OptionCombo(
            self._details_group,
            _("profiles-select"),
            _("profiles-select-help"),
            options=[],
            on_change=self._select_profile,
        )
        self._triggers_row = make_action_row(self._details_group, _("profile-triggers-none"), "")
        self._overrides_row = make_action_row(self._details_group, _("profile-overrides-none"), "")

        self._build_create_group()
        self._build_rename_group()
        self._build_delete_group()
        self._build_pin_group()

        # Render the profiles already fetched by the startup snapshot; pins, layers and the
        # fresh profile list arrive through the asynchronous refresh worker (SF-20).
        self.apply({
            "profiles": list(getattr(self.app, "profiles", []) or []),
            "pins": {},
            "global": dict(getattr(self.app, "values", {}) or {}),
            "layers": {},
        })

    def _build_create_group(self) -> None:
        g = self.add_group(_("profiles-new-group"))
        self._create_name = make_entry_row(g, _("profiles-new-name"), _("profiles-new-name-help"), "", 128)
        self._create_kind = OptionCombo(
            g,
            _("profiles-new-trigger-kind"),
            _("profiles-new-trigger-kind-help"),
            options=[
                ("app", _("trigger-kind-app")),
                ("window", _("trigger-kind-window")),
                ("context", _("trigger-kind-context")),
                ("site", _("trigger-kind-site")),
            ],
            on_change=self._create_kind_changed,
        )
        self._create_fields["app_name"] = make_entry_row(
            g, _("trigger-app-name"), _("trigger-app-name-help"), "", 128
        )
        self._create_fields["app_exe"] = make_entry_row(
            g, _("trigger-app-exe"), _("trigger-app-exe-help"), "", 128
        )
        self._create_fields["app_desktop"] = make_entry_row(
            g, _("trigger-app-desktop"), _("trigger-app-desktop-help"), "", 128
        )
        self._create_fields["window_title"] = make_entry_row(
            g, _("trigger-window-title"), _("trigger-window-title-help"), "", 128
        )
        self._create_window_kind = OptionCombo(
            g,
            _("trigger-window-kind"),
            _("trigger-window-kind-help"),
            options=[
                ("normal", _("window-kind-normal")),
                ("dialog", _("window-kind-dialog")),
                ("popup", _("window-kind-popup")),
            ],
        )
        self._create_fields["context"] = make_entry_row(
            g, _("trigger-context"), _("trigger-context-help"), "", 64
        )
        self._create_fields["host"] = make_entry_row(
            g, _("trigger-host"), _("trigger-host-help"), "", 128
        )
        self._create_fields["path"] = make_entry_row(
            g, _("trigger-path"), _("trigger-path-help"), "", 128
        )
        self._create_button = make_button(
            g, _("profiles-create"), _("profiles-create-help"), self._create
        )
        self._create_kind_changed("app")

    def _create_kind_changed(self, value: str | None) -> None:
        kind = value or "app"
        show_app = kind in ("app", "window", "site")
        for key in ("app_name", "app_exe", "app_desktop"):
            if key in self._create_fields:
                self._create_fields[key].set_visible(show_app)
        for key in ("window_title",):
            if key in self._create_fields:
                self._create_fields[key].set_visible(kind == "window")
        if self._create_window_kind is not None:
            self._create_window_kind.row.set_visible(kind == "window")
        if "context" in self._create_fields:
            self._create_fields["context"].set_visible(kind == "context")
        if "host" in self._create_fields:
            self._create_fields["host"].set_visible(kind == "site")
        if "path" in self._create_fields:
            self._create_fields["path"].set_visible(kind == "site")

    def _build_rename_group(self) -> None:
        g = self.add_group(_("profiles-rename-group"))
        self._rename_entry = make_entry_row(g, _("profiles-rename-name"), _("profiles-rename-name-help"), "", 128)
        row, btn = make_button_row(
            g,
            _("profiles-rename"),
            _("profiles-rename-help"),
            _("profiles-rename"),
            _("profiles-rename-help"),
            self._rename,
        )
        self._rename_button = btn
        self._rename_row = row

    def _build_delete_group(self) -> None:
        g = self.add_group()
        self._delete_button = make_button(g, _("profiles-delete"), _("profiles-delete-help"), self._delete_clicked)

    def _build_pin_group(self) -> None:
        g = self.add_group(_("profiles-pins-group"))
        self._pin_app = make_entry_row(g, _("profiles-pin-app"), _("profiles-pin-app-help"), "", 128)
        self._pin_combo = OptionCombo(
            g,
            _("profiles-pin-value"),
            _("profiles-pin-value-help"),
            options=[("", _("profiles-pin-auto")), ("global", _("profiles-pin-global"))],
        )
        self._pin_button = make_button(
            g, _("profiles-pin-apply"), _("profiles-pin-apply-help"), self._apply_pin
        )
        self._pin_summary = make_action_row(g, _("profiles-pins-none"), "")

    # ---- data ---------------------------------------------------------------------------------
    def fetch(self, client) -> dict[str, Any]:
        profiles = client.profiles_list()
        pins = client.profiles_pins()
        schema = self.app.schema
        global_values: dict[str, Any] = {}
        layers: dict[str, dict[str, Any]] = {}
        try:
            eff = client.get_effective({}, [], schema)
            global_values = {path: r.value for path, r in eff.items()}
        except Exception:
            global_values = {}
        for p in profiles:
            if p.kind == "user":
                try:
                    layers[p.id] = client.get_layer("profile:" + p.id, schema)
                except Exception:
                    layers[p.id] = {}
        return {"profiles": profiles, "pins": pins, "global": global_values, "layers": layers}

    @staticmethod
    def _row_info(p: S.ProfileInfo) -> tuple[str, str, str]:
        status: list[str] = [kind_label(p.kind)]
        if p.created:
            status.append(_("profile-created"))
        if p.pending_delete:
            status.append(_("profile-pending-delete"))
        if p.dirty:
            status.append(_("profile-dirty"))
        status.append(triggers_summary(p.triggers))
        subtitle = " · ".join(status)
        label = _("profile-enabled-switch", name=p.name)
        desc = " ".join(status) + " " + _("profile-enabled-help")
        return label, desc, subtitle

    def apply(self, data: Any) -> None:
        if not data:
            return
        focused = self._focused_profile_id()
        self.profiles = list(data.get("profiles") or [])
        self.pins = dict(data.get("pins") or {})
        self._global_values = dict(data.get("global") or {})
        self._layers = dict(data.get("layers") or {})
        ids = [p.id for p in self.profiles]
        if self.selected_id not in ids:
            user_ids = [p.id for p in self.profiles if p.kind == "user"]
            self.selected_id = user_ids[0] if user_ids else (ids[0] if ids else None)
        self._update_profile_rows()
        self._rebuild_combo()
        self._update_details()
        self._update_pins()
        self._apply_mutations()
        self._apply_custom_search()
        if self._focus_after is None and focused is not None:
            self._focus_after = {"kind": "id", "id": focused}
        if self._focus_after is not None:
            spec = self._focus_after
            self._focus_after = None
            GLib.idle_add(self._restore_focus, spec)

    def _focused_profile_id(self) -> str | None:
        focus = self.app.get_focus() if self.app is not None else None
        for pid, ctrl in self._switches.items():
            cur = focus
            while cur is not None:
                if cur is ctrl.switch:
                    return pid
                cur = cur.get_parent()
        return None

    def _update_profile_rows(self) -> None:
        ids = [p.id for p in self.profiles]
        if ids != self._row_order or (not ids and self._empty_row is None):
            self._rebuild_list()
            return
        group = self._list_group
        if group is None:
            return
        old = self._updating
        self._updating = True
        try:
            self._profile_search = []
            for p in self.profiles:
                ctrl = self._switches.get(p.id)
                if ctrl is None:
                    continue
                label, desc, subtitle = self._row_info(p)
                ctrl.update(p.name, desc, active=bool(p.enabled), name=label, subtitle=subtitle)
                self._profile_search.append((p.id, ctrl, self._search_text(p, subtitle)))
            self._apply_switch_state()
        finally:
            self._updating = old

    def _rebuild_list(self) -> None:
        group = self._list_group
        if group is None:
            return
        old = self._updating
        self._updating = True
        try:
            for w in self._profile_rows:
                try:
                    group.remove(w)
                except Exception:
                    pass
            self._profile_rows = []
            self._switches = {}
            self._row_order = []
            self._profile_search = []
            self._empty_row = None
            if not self.profiles:
                empty = make_action_row(group, _("profiles-list-group"), _("no-settings"))
                self._empty_row = empty
                self._profile_rows.append(empty)
            for p in self.profiles:
                label, desc, subtitle = self._row_info(p)
                row = SwitchControl(p.name, desc, active=bool(p.enabled), name=label, subtitle=subtitle)
                set_a11y(row.widget, p.name, desc)
                row.switch.connect("notify::active", self._toggle_profile, p.id)
                group.add(row.widget)
                self._profile_rows.append(row.widget)
                self._switches[p.id] = row
                self._row_order.append(p.id)
                self._profile_search.append((p.id, row, self._search_text(p, subtitle)))
            self._apply_switch_state()
        finally:
            self._updating = old
        # keep schema coverage: the group title is the profiles.rows key label

    @staticmethod
    def _search_text(p: S.ProfileInfo, subtitle: str) -> str:
        return " ".join(
            x.lower() for x in (p.id, p.name, p.kind, kind_label(p.kind), subtitle,
                                triggers_summary(p.triggers)) if x
        )

    def _apply_search_to_profile_rows(self, query: str) -> int:
        q = query.strip().lower()
        matched = 0
        any_visible = False
        for _pid, ctrl, text in self._profile_search:
            visible = (q in text) if q else True
            ctrl.widget.set_visible(visible)
            if visible:
                any_visible = True
                if q:
                    matched += 1
        if self._empty_row is not None:
            self._empty_row.set_visible(not q)
            if not q:
                any_visible = True
        if self._list_group is not None:
            self._list_group.set_visible(any_visible or not q)
        return matched

    def _apply_custom_search(self) -> None:
        self._apply_search_to_profile_rows(self._search_query)

    def filter_custom_rows(self, query: str) -> int:
        self._search_query = query
        return self._apply_search_to_profile_rows(query)

    def custom_search_rows(self) -> list[tuple[str, Any]]:
        return [(text, ctrl.grab_focus) for _pid, ctrl, text in self._profile_search]

    def _apply_switch_state(self) -> None:
        allowed = self.mutations_allowed()
        reason = self.mutation_reason()
        for ctrl in self._switches.values():
            ctrl.set_allowed(allowed, reason)

    def _apply_mutations(self) -> None:
        mut = self.mutations_allowed()
        reason = self.mutation_reason()
        create_allowed = mut and "create" not in self._op_busy
        rename_allowed = mut and "rename" not in self._op_busy
        pin_allowed = mut and "pin" not in self._op_busy
        create_widgets: list[Gtk.Widget | None] = [
            self._create_name, *self._create_fields.values(), self._create_button,
        ]
        for widget in create_widgets:
            if widget is not None:
                set_tree_allowed(widget, create_allowed, reason)
        for combo in (self._create_kind, self._create_window_kind):
            if combo is not None:
                combo.set_allowed(create_allowed, reason)
        if self._rename_entry is not None:
            set_tree_allowed(self._rename_entry, rename_allowed, reason)
        if self._pin_app is not None:
            set_tree_allowed(self._pin_app, pin_allowed, reason)
        if self._pin_combo is not None:
            self._pin_combo.set_allowed(pin_allowed, reason)
        if self._pin_button is not None:
            set_tree_allowed(self._pin_button, pin_allowed, reason)
        self._set_detail_buttons()
        self._apply_switch_state()

    def set_custom_state(self, is_global: bool, safe_mode: bool, allowed: bool) -> None:
        self._apply_mutations()

    def _rebuild_combo(self) -> None:
        if self._combo is None:
            return
        opts = [
            (p.id, "%s (%s)" % (p.name, kind_label(p.kind)))
            for p in self.profiles
        ]
        self._combo.set_options(opts, selected=self.selected_id)
        if self._pin_combo is not None:
            pin_opts = [("", _("profiles-pin-auto")), ("global", _("profiles-pin-global"))]
            pin_opts += [(p.id, p.name) for p in self.profiles if p.kind == "user"]
            current = self._pin_combo.value()
            self._pin_combo.set_options(pin_opts, selected=current if current is not None else "")

    def _selected_profile(self) -> S.ProfileInfo | None:
        return next((p for p in self.profiles if p.id == self.selected_id), None)

    def _update_details(self) -> None:
        p = self._selected_profile()
        if self._triggers_row is not None:
            summary = triggers_summary(p.triggers) if p else _("profile-selected-none")
            self._triggers_row.set_title(summary)
            set_a11y(self._triggers_row, label=summary, description=summary)
        if self._overrides_row is not None:
            if p is None:
                text = _("profile-selected-none")
            else:
                layer = self._layers.get(p.id, {})
                parts: list[str] = []
                for key in sorted(layer):
                    val = layer[key]
                    if self._global_values.get(key) != val:
                        parts.append(_("profile-override-item", key=key, value=val))
                if parts:
                    summary = _("profile-overrides-title", summary=_("trigger-summary-sep") + " ".join(parts))
                else:
                    summary = _("profile-overrides-none")
                text = summary
            self._overrides_row.set_title(text)
            set_a11y(self._overrides_row, label=text, description=text)
        if self._rename_entry is not None and p is not None:
            self._rename_entry.set_text(p.name)
        self._set_detail_buttons()

    def _set_detail_buttons(self) -> None:
        p = self._selected_profile()
        mut = self.mutations_allowed()
        reason = self.mutation_reason()
        rename_allowed = bool(
            p and p.kind == "user" and not p.pending_delete and mut
            and "rename" not in self._op_busy
        )
        delete_allowed = bool(
            p and p.kind == "user" and not p.pending_delete and mut
            and "delete" not in self._op_busy
        )
        if self._rename_button is not None:
            set_tree_allowed(self._rename_button, rename_allowed, reason)
        if self._delete_button is not None:
            set_tree_allowed(self._delete_button, delete_allowed, reason)

    def _update_pins(self) -> None:
        if self._pin_summary is None:
            return
        if not self.pins:
            text = _("profiles-pins-none")
        else:
            names = {p.id: p.name for p in self.profiles}
            sep = _("trigger-summary-sep") + " "
            text = sep.join(
                _("profiles-pins-summary", app=app, pin=names.get(pin, pin))
                for app, pin in sorted(self.pins.items())
            )
        self._pin_summary.set_title(text)
        set_a11y(self._pin_summary, label=text, description=text)

    def _update_buttons(self) -> None:
        self._update_details()

    def _restore_focus(self, spec: dict[str, Any]) -> bool:
        if spec.get("kind") == "profile":
            idx = int(spec.get("index", 0))
            rows = [self._switches[p.id] for p in self.profiles if p.id in self._switches]
            if rows:
                idx = max(0, min(idx, len(rows) - 1))
                rows[idx].grab_focus()
            elif self._create_name is not None:
                apply_entry_accessibility(
                    self._create_name, _("profiles-new-name"), _("profiles-new-name-help")
                )
                self._create_name.grab_focus()
        elif spec.get("kind") in ("create", "id") and spec.get("id"):
            row = self._switches.get(str(spec["id"]))
            if row is not None:
                row.grab_focus()
        return False

    # ---- actions ------------------------------------------------------------------------------
    def _select_profile(self, value: str | None) -> None:
        if self._updating:
            return
        if value is None:
            return
        self.selected_id = value
        self._update_details()
        self._update_pins()
        self._update_buttons()

    def _toggle_profile(self, switch, _pspec, profile_id: str) -> None:
        if self._updating:
            return
        op = "toggle:" + profile_id
        if not self.begin_op(op):
            # A second activation while the first is in flight: reconcile the switch.
            self.app.request_refresh({"profiles", "settings"})
            return
        on = bool(switch.get_active())
        client = self.app.client

        def done(diags):
            self.end_op(op)
            err = self.app.handle_diags(diags)
            if not err:
                self.selected_id = self.selected_id or profile_id
                self._focus_after = {"kind": "id", "id": profile_id}
            self.app.request_refresh({"profiles", "settings"})

        def fail(exc):
            self.end_op(op)
            self.app.show_exception(exc, focus_status=True)
            self.app.request_refresh({"profiles", "settings"})

        self.app.run_async(lambda: client.profiles_set_enabled(profile_id, on), done, fail)

    def _create(self) -> None:
        if self._create_name is None or self._create_kind is None:
            return
        name = self._create_name.get_text().strip()
        kind = self._create_kind.value() or "app"
        fields = {k: r.get_text().strip() for k, r in self._create_fields.items()}

        def split(v: str) -> list[str]:
            return [x.strip() for x in v.split(",") if x.strip()]

        app: dict[str, list[str]] = {}
        if fields.get("app_name"):
            app["name"] = split(fields["app_name"])
        if fields.get("app_exe"):
            app["exe"] = split(fields["app_exe"])
        if fields.get("app_desktop"):
            app["desktop_id"] = split(fields["app_desktop"])
        triggers: list[dict[str, Any]] = []
        if kind == "app":
            if app:
                triggers.append({"kind": "app", "app": app})
        elif kind == "window":
            trig: dict[str, Any] = {"kind": "window"}
            if app:
                trig["app"] = app
            if fields.get("window_title"):
                trig["title"] = fields["window_title"]
            if self._create_window_kind is not None:
                trig["window_kind"] = self._create_window_kind.value() or "normal"
            triggers.append(trig)
        elif kind == "context":
            if fields.get("context"):
                triggers.append({"kind": "context", "context": fields["context"]})
        elif kind == "site":
            trig = {"kind": "site"}
            if app:
                trig["app"] = app
            if fields.get("host"):
                trig["host"] = fields["host"]
            if fields.get("path"):
                trig["path"] = fields["path"]
            if trig.get("host"):
                triggers.append(trig)
        client = self.app.client
        display_name = name
        if not self.begin_op("create"):
            return
        self._apply_mutations()

        def done(result):
            self.end_op("create")
            self._apply_mutations()
            pid, diags = result
            success = _("profiles-created", name=display_name) if pid else None
            self.app.handle_diags(diags, success_text=success)
            if pid:
                self.selected_id = pid
                self._focus_after = {"kind": "create", "id": pid}
                if self._create_name is not None:
                    self._create_name.set_text("")
            self.app.request_refresh({"profiles", "settings"})

        def fail(exc):
            self.end_op("create")
            self._apply_mutations()
            self.app.show_exception(exc, focus_status=True)

        self.app.run_async(lambda: client.profiles_create(name, triggers), done, fail)

    def _rename(self) -> None:
        p = self._selected_profile()
        if p is None or self._rename_entry is None:
            return
        name = self._rename_entry.get_text().strip()
        client = self.app.client
        if not self.begin_op("rename"):
            return
        self._apply_mutations()

        def done(diags):
            self.end_op("rename")
            self._apply_mutations()
            self.app.handle_diags(diags, success_text=_("profile-renamed"))
            self.app.request_refresh({"profiles", "settings"})

        def fail(exc):
            self.end_op("rename")
            self._apply_mutations()
            self.app.show_exception(exc, focus_status=True)

        self.app.run_async(lambda: client.profiles_rename(p.id, name), done, fail)

    def _delete_clicked(self) -> None:
        p = self._selected_profile()
        if p is None:
            return
        idx = next((i for i, x in enumerate([q for q in self.profiles if q.kind == "user"]) if x.id == p.id), 0)
        self.app.show_confirm(
            _("delete-dialog-title"),
            _("delete-dialog-body", name=p.name),
            _("delete-dialog-confirm"),
            lambda: self._delete_confirmed(p.id, idx),
            self._delete_button,
        )

    def _delete_confirmed(self, profile_id: str, idx: int) -> None:
        client = self.app.client
        if not self.begin_op("delete"):
            return
        self._apply_mutations()

        def done(diags):
            self.end_op("delete")
            self._apply_mutations()
            err = self.app.handle_diags(diags, success_text=_("profile-deleted"))
            if not err:
                self._focus_after = {"kind": "profile", "index": idx}
            self.app.request_refresh({"profiles", "settings"})

        def fail(exc):
            self.end_op("delete")
            self._apply_mutations()
            self.app.show_exception(exc, focus_status=True)

        self.app.run_async(lambda: client.profiles_delete(profile_id), done, fail)

    def _apply_pin(self) -> None:
        if self._pin_app is None or self._pin_combo is None:
            return
        app_name = self._pin_app.get_text().strip()
        pin = self._pin_combo.value() or ""
        client = self.app.client
        if not self.begin_op("pin"):
            return
        self._apply_mutations()

        def done(diags):
            self.end_op("pin")
            self._apply_mutations()
            self.app.handle_diags(diags, success_text=_("profile-pin-set", app=app_name))
            self.app.request_refresh({"profiles"})

        def fail(exc):
            self.end_op("pin")
            self._apply_mutations()
            self.app.show_exception(exc, focus_status=True)

        self.app.run_async(lambda: client.profiles_set_pin(app_name, pin), done, fail)
