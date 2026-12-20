"""Sounds and Cues page: sound schema rows plus the cue list with Play actions."""

from __future__ import annotations

from typing import Any

import gi

gi.require_version("Gtk", "4.0")
gi.require_version("Adw", "1")
from gi.repository import Adw, Gtk  # noqa: E402

from .. import schema as S
from ..i18n import _
from ..rows import make_text_button, set_a11y
from .base import Page


class CuesPage(Page):
    id = "cues"
    title_key = "page-cues"
    host_sections = {"sounds"}
    claim_paths = set()

    def __init__(self, app) -> None:
        super().__init__(app)
        self.cues: list[S.CueInfo] = []
        self._group: Adw.PreferencesGroup | None = None
        self._cue_rows: list[Gtk.Widget] = []
        self._cue_search: list[tuple[Adw.ActionRow, str, Gtk.Button]] = []
        self._empty_row: Adw.ActionRow | None = None

    def build_extra(self, keys) -> None:
        self._group = self.add_group(_("cues-group-list"))
        # Initial cue data is fetched asynchronously by the window refresh worker.
        self.apply([])

    def fetch(self, client) -> list[S.CueInfo]:
        return client.speech_cues()

    def apply(self, data: Any) -> None:
        self.cues = list(data or [])
        self._rebuild()
        self._apply_custom_search()

    def _rebuild(self) -> None:
        group = self._group
        if group is None:
            return
        for w in self._cue_rows:
            try:
                group.remove(w)
            except Exception:
                pass
        self._cue_rows = []
        self._cue_search = []
        self._empty_row = None
        if not self.cues:
            row = Adw.ActionRow(title=_("cues-none"))
            row.set_activatable(False)
            row.set_focusable(False)
            set_a11y(row, _("cues-none"), _("cues-none"))
            group.add(row)
            self._cue_rows.append(row)
            self._empty_row = row
            return
        for cue in self.cues:
            subtitle = _("cues-description", id=cue.id, label=cue.label)
            if not cue.audible:
                subtitle += " · " + _("cue-not-audible")
            row = Adw.ActionRow(title=cue.label, subtitle=subtitle)
            row.set_activatable(False)
            row.set_focusable(False)
            desc = _("cue-play-help") if cue.audible else _("cue-not-audible")
            set_a11y(row, cue.label, desc)
            btn = make_text_button(_("cue-play"), _("cue-play-name", label=cue.label), desc)
            btn.set_valign(Gtk.Align.CENTER)
            btn.connect("clicked", lambda _b, cid=cue.id: self._play(cid))
            row.add_suffix(btn)
            group.add(row)
            self._cue_rows.append(row)
            search_text = " ".join(
                x.lower() for x in (cue.id, cue.name, cue.label, subtitle, desc) if x
            )
            self._cue_search.append((row, search_text, btn))

    def _apply_custom_search(self) -> int:
        q = self._search_query.strip().lower()
        matched = 0
        any_visible = False
        for row, text, _btn in self._cue_search:
            visible = (q in text) if q else True
            row.set_visible(visible)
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

    def custom_search_rows(self) -> list[tuple[str, Any]]:
        return [(text, btn.grab_focus) for _row, text, btn in self._cue_search]

    def _play(self, cue_id: str) -> None:
        client = self.app.client
        if not self.begin_op("play"):
            return

        def done(diags):
            self.end_op("play")
            self.app.handle_diags(diags, success_text=_("cue-played"))

        def fail(exc):
            self.end_op("play")
            self.app.show_exception(exc, focus_status=True)

        self.app.run_async(lambda: client.speech_play_cue(cue_id), done, fail)
