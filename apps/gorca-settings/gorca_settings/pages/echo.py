"""Echo and Editing page (schema rows only)."""

from __future__ import annotations

from .base import Page


class EchoPage(Page):
    id = "echo"
    title_key = "page-echo"
    host_sections = {"echo", "editing"}
