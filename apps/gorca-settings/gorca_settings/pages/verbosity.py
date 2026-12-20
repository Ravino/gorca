"""Verbosity and Reports page (schema rows only)."""

from __future__ import annotations

from .base import Page


class VerbosityPage(Page):
    id = "verbosity"
    title_key = "page-verbosity"
    host_sections = {"verbosity", "report"}
