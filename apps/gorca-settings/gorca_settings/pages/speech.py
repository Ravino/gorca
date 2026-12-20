"""Speech page: schema rows (rate/pitch/volume as slider+spin pairs) and voice preview."""

from __future__ import annotations

from typing import Any

from .. import schema as S
from ..i18n import _
from ..rows import set_a11y
from .base import (
    OptionCombo,
    Page,
    apply_entry_accessibility,
    make_button,
    make_entry_row,
)

SLIDER_KEYS = {"speech.rate", "speech.pitch", "speech.volume"}
VOICES_PAGE_SIZE = 500
MAX_VOICES = 4096
MAX_PREVIEW_TEXT = 256


class SpeechPage(Page):
    id = "speech"
    title_key = "page-speech"
    host_sections = {"speech"}
    claim_paths = set()

    def __init__(self, app) -> None:
        super().__init__(app)
        self._voices: list[S.VoiceInfo] = []
        self._voices_complete = False
        self._voices_total = 0
        self._voices_loaded = False
        self._voice_error = False
        self._inventory: OptionCombo | None = None
        self._preview_voice = None
        self._preview_text = None
        self._preview_button = None

    def build_extra(self, keys) -> None:
        group = self.add_group(_("voice-preview-group"))
        self._inventory = OptionCombo(
            group,
            _("voice-inventory-label"),
            _("voice-inventory-help"),
            options=self._voice_options(),
            on_change=self._pick_voice,
        )
        self._preview_voice = make_entry_row(
            group, _("voice-preview-voice-label"), _("voice-preview-voice-help"), ""
        )
        self._preview_text = make_entry_row(
            group, _("voice-preview-text-label"), _("voice-preview-text-help"), "",
            MAX_PREVIEW_TEXT,
        )
        self._preview_button = make_button(
            group,
            _("voice-preview-button"),
            _("voice-preview-button-help"),
            self._preview,
        )
        self._update_inventory_state()

    def build(self, keys) -> None:
        self.schema_keys = keys
        styles = {path: "slider" for path in SLIDER_KEYS}
        self.build_extra(keys)
        self.render_schema_keys(keys, styles=styles)

    def fetch(self, client) -> tuple[list[S.VoiceInfo], int, bool, bool]:
        """Fetch every voice page in the worker thread (bounded by the ADR total cap)."""
        voices: list[S.VoiceInfo] = []
        total = 0
        complete = True
        offset = 0
        try:
            while True:
                page, total, page_complete = client.speech_voices("", offset, VOICES_PAGE_SIZE)
                voices.extend(page)
                complete = complete and bool(page_complete)
                offset += len(page)
                if not page or offset >= total or offset >= MAX_VOICES or len(voices) >= MAX_VOICES:
                    break
            return voices, int(total), complete, False
        except Exception:
            return [], 0, False, True

    def apply(self, data: Any) -> None:
        voices, total, complete, error = data
        self._voices = list(voices)
        self._voices_total = int(total)
        self._voices_complete = bool(complete)
        self._voice_error = bool(error)
        self._voices_loaded = True
        if self._inventory is not None:
            current = self._inventory.value()
            self._inventory.set_options(self._voice_options(), selected=current)
        self._update_inventory_state()

    def on_show(self) -> None:
        if not self._voices_loaded or self._voice_error:
            self.app.request_refresh({"settings"})

    def _voice_options(self) -> list[tuple[str, str]]:
        out: list[tuple[str, str]] = []
        for v in self._voices:
            source = v.source
            source_keys = {
                "current": "voice-source-current",
                "configured": "voice-source-configured",
                "backend": "voice-source-backend",
            }
            source_key = source_keys.get(source)
            localized = _(source_key) if source_key else source
            label = _("voice-option", name=v.name, language=v.language, source=localized)
            out.append((v.name, label))
        return out

    def _update_inventory_state(self) -> None:
        if self._inventory is None:
            return
        if not self._voices_loaded:
            self._inventory.set_sensitive(False)
            self._inventory.set_description(_("voice-inventory-loading"))
        elif self._voice_error:
            self._inventory.set_sensitive(False)
            self._inventory.set_description(_("voice-inventory-error"))
        elif not self._voices:
            self._inventory.set_sensitive(False)
            self._inventory.set_description(_("voice-inventory-empty"))
        elif not self._voices_complete:
            self._inventory.set_sensitive(True)
            self._inventory.set_description(_("voice-inventory-incomplete"))
        else:
            self._inventory.set_sensitive(True)
            self._inventory.set_description(_("voice-inventory-help"))

    def _pick_voice(self, value: str | None) -> None:
        if value and self._preview_voice is not None:
            self._preview_voice.set_text(value)

    def _preview(self) -> None:
        voice = self._preview_voice.get_text() if self._preview_voice is not None else ""
        text = self._preview_text.get_text() if self._preview_text is not None else ""
        if len(text) > MAX_PREVIEW_TEXT:
            msg = _("voice-preview-too-long")
            self.app.show_status(_("status-error", message=msg), kind="error",
                                 detail=msg, focus=True)
            return
        client = self.app.client
        if not self.begin_op("preview"):
            return

        def done(diags):
            self.end_op("preview")
            self.app.handle_diags(diags, success_text=_("voice-previewed"))

        def fail(exc):
            self.end_op("preview")
            self.app.show_exception(exc, focus_status=True)

        self.app.run_async(
            lambda: client.speech_preview_voice(voice, text),
            done, fail,
        )
