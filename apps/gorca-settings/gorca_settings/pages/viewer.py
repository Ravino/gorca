"""Speech Viewer page: live JSONL stream over a passed Unix socket."""

from __future__ import annotations

import collections
import os
import select
import threading
import traceback
from typing import Any

import gi

gi.require_version("Gtk", "4.0")
gi.require_version("Adw", "1")
from gi.repository import Adw, GLib, Gtk  # noqa: E402

from ..i18n import _
from ..rows import set_a11y
from .base import Page, make_button

MAX_EVENTS = 200
MAX_LINE_BYTES = 8192
MAX_PENDING_LINES = 1024

STATE_CLOSED = "closed"
STATE_OPENING = "opening"
STATE_OPEN = "open"
STATE_CLOSING = "closing"


class ViewerPage(Page):
    id = "viewer"
    title_key = "page-viewer"
    host_sections = set()
    claim_paths = set()

    def __init__(self, app) -> None:
        super().__init__(app)
        self._state = STATE_CLOSED
        self._generation = 0
        self._fd: int | None = None
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None
        self._buffer: Gtk.TextBuffer | None = None
        self._view: Gtk.TextView | None = None
        self._count_row: Adw.ActionRow | None = None
        self._status_row: Adw.ActionRow | None = None
        self._open_btn: Gtk.Button | None = None
        self._close_btn: Gtk.Button | None = None
        self._clear_btn: Gtk.Button | None = None
        self._count = 0
        self._lines = 0
        self._pending_lock = threading.Lock()
        self._pending_lines: collections.deque[str] = collections.deque(maxlen=MAX_PENDING_LINES)
        self._pending_scheduled = False

    def build_extra(self, keys) -> None:
        actions = self.add_group(_("viewer-actions-label"))
        self._open_btn = make_button(actions, _("viewer-open"), _("viewer-open-help"), self._open)
        self._close_btn = make_button(actions, _("viewer-close"), _("viewer-close-help"), self._close)
        self._clear_btn = make_button(actions, _("viewer-clear"), _("viewer-clear-help"), self._clear)
        self._count_row = Adw.ActionRow(title=_("viewer-not-open"))
        self._count_row.set_activatable(False)
        self._count_row.set_focusable(False)
        set_a11y(self._count_row, _("viewer-not-open"), _("viewer-open-help"))
        actions.add(self._count_row)
        self._status_row = Adw.ActionRow(title=_("viewer-not-open"))
        self._status_row.set_activatable(False)
        self._status_row.set_focusable(False)
        set_a11y(self._status_row, _("viewer-not-open"), _("viewer-open-help"))
        self._status_row.set_visible(False)
        actions.add(self._status_row)

        events = self.add_group(_("viewer-events-label"))
        self._buffer = Gtk.TextBuffer()
        view = Gtk.TextView.new_with_buffer(self._buffer)
        view.set_editable(False)
        view.set_cursor_visible(False)
        view.set_wrap_mode(Gtk.WrapMode.WORD_CHAR)
        view.set_monospace(True)
        view.add_css_class("view")
        set_a11y(view, _("viewer-events-label"), _("viewer-events-help"))
        self._view = view
        scrolled = Gtk.ScrolledWindow()
        scrolled.set_policy(Gtk.PolicyType.AUTOMATIC, Gtk.PolicyType.AUTOMATIC)
        scrolled.set_min_content_height(200)
        scrolled.set_hexpand(True)
        scrolled.set_child(view)
        frame = Gtk.Frame()
        frame.set_child(scrolled)
        frame.set_margin_top(6)
        frame.set_margin_bottom(6)
        frame.set_margin_start(6)
        frame.set_margin_end(6)
        set_a11y(frame, _("viewer-events-label"), _("viewer-events-help"))
        events.add(frame)
        self._update_buttons()

    def _update_buttons(self) -> None:
        if self._open_btn is not None:
            self._open_btn.set_sensitive(self._state == STATE_CLOSED)
        if self._close_btn is not None:
            self._close_btn.set_sensitive(self._state in (STATE_OPEN, STATE_OPENING))
        if self._clear_btn is not None:
            self._clear_btn.set_sensitive(self._state != STATE_CLOSED or self._count > 0)

    def _set_status(self, text: str, desc: str = "") -> None:
        self._set_row(self._status_row, text, desc)

    def _set_row(self, row: Adw.ActionRow | None, text: str, desc: str = "") -> None:
        if row is None:
            return
        row.set_title(text)
        row.set_visible(True)
        set_a11y(row, text, desc or text)

    def _open(self) -> None:
        if self._state != STATE_CLOSED:
            return
        self._state = STATE_OPENING
        self._update_buttons()
        self._set_status(_("status-loading"), _("viewer-open-help"))
        client = self.app.client

        def done(fd):
            if self._state != STATE_OPENING:
                try:
                    os.close(int(fd))
                except Exception:
                    pass
                return
            self._fd = int(fd)
            self._generation += 1
            gen = self._generation
            self._stop = threading.Event()
            self._state = STATE_OPEN
            self._update_buttons()
            self._set_status(_("viewer-open-status"), _("viewer-open-help"))
            self.app.show_status(_("viewer-open-status"), kind="info")
            stop = self._stop
            thread = threading.Thread(target=self._read_loop, args=(fd, gen, stop), daemon=True)
            self._thread = thread
            thread.start()

        def fail(exc):
            self._state = STATE_CLOSED
            self._update_buttons()
            self._set_status(_("viewer-not-open"), _("viewer-open-help"))
            self.app.show_exception(exc, focus_status=True)

        self.app.run_async(lambda: client.open_speech_viewer(), done, fail)

    def _read_loop(self, fd: int, gen: int, stop: threading.Event) -> None:
        pending = b""
        discard = False
        reason = "closed"
        try:
            while not stop.is_set():
                try:
                    ready, _w, _x = select.select([fd], [], [], 0.1)
                except (OSError, ValueError):
                    reason = "eof"
                    break
                if not ready:
                    continue
                try:
                    chunk = os.read(fd, 65536)
                except OSError:
                    reason = "eof"
                    break
                if not chunk:
                    reason = "eof"
                    break
                pending += chunk
                while True:
                    nl = pending.find(b"\n")
                    if nl < 0:
                        if len(pending) > MAX_LINE_BYTES:
                            if not discard:
                                self._enqueue_line(gen, pending[:MAX_LINE_BYTES].decode("utf-8", "replace"))
                                self._enqueue_line(gen, _("viewer-line-limit"))
                                discard = True
                            pending = b""
                        break
                    raw = pending[:nl]
                    pending = pending[nl + 1:]
                    if discard:
                        discard = False
                        continue
                    line = raw.decode("utf-8", "replace")
                    if len(raw) > MAX_LINE_BYTES:
                        line = line[:MAX_LINE_BYTES]
                    self._enqueue_line(gen, line)
        except Exception:
            traceback.print_exc()
            reason = "eof"
        finally:
            try:
                os.close(fd)
            except OSError:
                pass
            GLib.idle_add(self._closed_cb, gen, reason)

    def _enqueue_line(self, gen: int, line: str) -> None:
        with self._pending_lock:
            if gen != self._generation:
                return
            self._pending_lines.append(line)
            if not self._pending_scheduled:
                self._pending_scheduled = True
                GLib.idle_add(self._drain_lines_cb, gen)

    def _line_cb(self, gen: int, line: str) -> bool:
        self._enqueue_line(gen, line)
        return False

    def _drain_lines_cb(self, gen: int) -> bool:
        with self._pending_lock:
            self._pending_scheduled = False
            lines = list(self._pending_lines)
            self._pending_lines.clear()
        return self._apply_lines(gen, lines)

    def _apply_lines(self, gen: int, lines: list[str]) -> bool:
        if gen != self._generation or self._state != STATE_OPEN or self._buffer is None:
            return False
        if not lines:
            return False
        self._count += len(lines)
        old_lines = self._lines
        self._lines = old_lines + len(lines)
        buf = self._buffer
        end = buf.get_end_iter()
        prefix = "" if old_lines == 0 else "\n"
        buf.insert(end, prefix + "\n".join(lines))
        if self._lines > MAX_EVENTS:
            drop = self._lines - MAX_EVENTS
            start = buf.get_start_iter()
            it = buf.get_start_iter()
            for _idx in range(drop):
                if not it.forward_line():
                    break
            buf.delete(start, it)
            self._lines = MAX_EVENTS
        if self._count_row is not None:
            text = _("viewer-count", count=self._count)
            self._count_row.set_title(text)
            set_a11y(self._count_row, text, _("viewer-events-help"))
        if self._view is not None:
            mark = buf.get_insert()
            buf.place_cursor(buf.get_end_iter())
            try:
                self._view.scroll_to_mark(mark, 0.0, True, 0.0, 0.0)
            except Exception:
                pass
        return False

    def _closed_cb(self, gen: int, reason: str) -> bool:
        if gen != self._generation:
            return False
        if self._state == STATE_OPEN or self._state == STATE_CLOSING:
            self._fd = None
            self._state = STATE_CLOSED
            self._update_buttons()
            if reason == "eof":
                self._set_status(_("viewer-closed-status"), _("viewer-close-help"))
                self.app.show_status(_("viewer-closed-status"), kind="warning")
            else:
                self._set_status(_("viewer-not-open"), _("viewer-close-help"))
                self.app.show_status(_("viewer-not-open"), kind="info")
        return False

    def _close(self) -> None:
        if self._state not in (STATE_OPEN, STATE_OPENING):
            return
        if self._state == STATE_OPENING:
            self._state = STATE_CLOSED
            self._update_buttons()
            self._set_status(_("viewer-not-open"), _("viewer-close-help"))
            return
        self._state = STATE_CLOSING
        self._update_buttons()
        self._stop.set()
        self._set_status(_("viewer-not-open"), _("viewer-close-help"))
        self._update_buttons()

    def _clear(self) -> None:
        if self._buffer is not None:
            self._buffer.set_text("")
        self._count = 0
        self._lines = 0
        if self._count_row is not None:
            if self._state in (STATE_OPEN, STATE_OPENING):
                text = _("viewer-count", count=0)
                self._count_row.set_title(text)
                set_a11y(self._count_row, text, _("viewer-events-help"))
            else:
                self._count_row.set_title(_("viewer-not-open"))
                set_a11y(self._count_row, _("viewer-not-open"), _("viewer-open-help"))
        self._update_buttons()

    def shutdown(self) -> None:
        if self._state in (STATE_OPEN, STATE_OPENING):
            self._stop.set()
            self._generation += 1
            self._state = STATE_CLOSED
            self._fd = None
