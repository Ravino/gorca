"""Diagnostics page: bundle export, restart, safe-mode switch."""

from __future__ import annotations

from typing import Any

import gi

gi.require_version("Gtk", "4.0")
gi.require_version("Adw", "1")
from gi.repository import Adw, Gtk  # noqa: E402

from ..i18n import _
from ..rows import SwitchControl, set_a11y
from .base import Page, make_button_row

GROUP_ACTIONS = "diag-group-actions"
GROUP_SAFE = "diag-safe-mode-switch"


class DiagnosticsPage(Page):
    id = "diagnostics"
    title_key = "page-diagnostics"
    host_sections = set()
    claim_paths = set()

    def __init__(self, app) -> None:
        super().__init__(app)
        self._safe_switch: SwitchControl | None = None
        self._updating = False
        self._bundle_row: Adw.ActionRow | None = None
        self._safe_hint: Adw.ActionRow | None = None

    def build_extra(self, keys) -> None:
        group = self.add_group(_("diag-group-actions"))
        _row, bundle_btn = make_button_row(
            group,
            _("diag-save-bundle"),
            _("diag-save-bundle-help"),
            _("diag-save-bundle"),
            _("diag-save-bundle-help"),
            self._save_bundle,
        )
        self._bundle_btn = bundle_btn

        _row2, restart_btn = make_button_row(
            group,
            _("diag-restart"),
            _("diag-restart-help"),
            _("diag-restart"),
            _("diag-restart-help"),
            self.app.confirm_restart,
        )
        self._restart_btn = restart_btn

        # Keep the result row in its own group: a plain non-focusable Adw.ActionRow placed
        # between two rows with focusable suffix buttons breaks forward Tab traversal between
        # those buttons in GTK 4.18 / libadwaita 1.7 (measured 2026-12-19).
        result_group = self.add_group(_("diag-result-group"))
        self._bundle_row = Adw.ActionRow(title=_("diag-bundle-none"))
        self._bundle_row.set_activatable(False)
        self._bundle_row.set_focusable(False)
        set_a11y(self._bundle_row, _("diag-bundle-none"), _("diag-save-bundle-help"))
        result_group.add(self._bundle_row)

        safe_group = self.add_group(_("diag-safe-mode-switch"))
        self._safe_switch = SwitchControl(_("diag-safe-mode-switch"), _("diag-safe-mode-help"), active=False)
        self._safe_switch.switch.connect("notify::active", self._toggle_safe)
        safe_group.add(self._safe_switch.widget)
        self._safe_hint = Adw.ActionRow(title=_("diag-safe-mode-hint"))
        self._safe_hint.set_activatable(False)
        self._safe_hint.set_focusable(False)
        set_a11y(self._safe_hint, _("diag-safe-mode-hint"), _("diag-safe-mode-help"))
        safe_group.add(self._safe_hint)

    def fetch(self, client) -> bool:
        props = client.get_properties()
        # Control1 root properties are CamelCase (SafeMode); keep the lowercase fallback for
        # older fakes/tests.
        return bool(props.get("SafeMode", props.get("safe_mode", False)))

    def apply(self, data: Any) -> None:
        if self._safe_switch is None:
            return
        self._updating = True
        try:
            self._safe_switch.set_active(bool(data))
        finally:
            self._updating = False

    def _save_bundle(self) -> None:
        client = self.app.client
        if not self.begin_op("bundle"):
            return

        def done(result):
            self.end_op("bundle")
            path, diags = result
            if self.app.handle_diags(diags, success_text=_("diag-bundle-path", path=path)):
                return
            if self._bundle_row is not None:
                text = _("diag-bundle-path", path=path)
                self._bundle_row.set_title(text)
                set_a11y(self._bundle_row, text, _("diag-save-bundle-help"))

        def fail(exc):
            self.end_op("bundle")
            self.app.show_exception(exc, focus_status=True)

        self.app.run_async(lambda: client.diagnostics(), done, fail)

    def _toggle_safe(self, switch, _pspec) -> None:
        if self._updating:
            return
        if not self.begin_op("safe-mode"):
            self.apply(self.app.safe_mode)
            return
        on = bool(switch.get_active())
        client = self.app.client

        def done(diags):
            self.end_op("safe-mode")
            self.app.handle_diags(diags, success_text=_("diag-safe-mode-hint"))
            # Root properties are fetched on every refresh; no page fetch kind is involved.
            self.app.request_refresh(set())

        def fail(exc):
            self.end_op("safe-mode")
            self.app.show_exception(exc, focus_status=True)
            self.app.request_refresh(set())

        self.app.run_async(lambda: client.set_safe_mode(on), done, fail)
