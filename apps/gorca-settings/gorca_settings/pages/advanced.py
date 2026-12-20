"""Advanced page: unclaimed keys with the advanced flag, plus a short note."""

from __future__ import annotations

from ..i18n import _
from .base import Page, make_action_row


class AdvancedPage(Page):
    id = "advanced"
    title_key = "page-advanced"
    host_sections = set()
    claim_paths = set()

    def build_extra(self, keys) -> None:
        group = self.add_group()
        make_action_row(group, _("advanced-note"), "", _("advanced-note"))
