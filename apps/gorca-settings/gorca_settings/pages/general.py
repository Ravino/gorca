"""General page: interface language, speech backend/output module, service actions."""

from __future__ import annotations

from typing import Any

from ..i18n import _
from .base import Page, make_button_row


class GeneralPage(Page):
    id = "general"
    title_key = "page-general"
    host_sections = {"general", "ui"}
    claim_paths = {"ui.language", "speech.backend", "speech.output_module"}

    def __init__(self, app) -> None:
        super().__init__(app)
        self._restart_button = None

    def build_extra(self, keys) -> None:
        group = self.add_group(_("service-group"))
        _row, btn = make_button_row(
            group,
            _("diag-restart"),
            _("diag-restart-help"),
            _("diag-restart"),
            _("diag-restart-help"),
            self.app.confirm_restart,
        )
        self._restart_button = btn
