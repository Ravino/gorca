"""Dictionaries page: dictionary selector, paged rules, add/delete, import/export, preview."""

from __future__ import annotations

from pathlib import Path
from typing import Any

import gi

gi.require_version("Gtk", "4.0")
gi.require_version("Adw", "1")
from gi.repository import Adw, Gio, GLib, Gtk  # noqa: E402

from .. import schema as S
from ..i18n import _
from ..rows import SwitchControl, make_text_button, set_a11y, set_tree_allowed
from .base import (
    OptionCombo,
    Page,
    make_button,
    make_entry_row,
    make_readonly_entry_row,
    read_bounded_file,
)

PAGE_SIZE = 50
MAX_IMPORT = 4 * 1024 * 1024


def _new_file_dialog():
    return Gtk.FileDialog()


class DictionariesPage(Page):
    id = "dictionaries"
    title_key = "page-dictionaries"
    host_sections = set()
    claim_paths = set()

    def __init__(self, app) -> None:
        super().__init__(app)
        self.dicts: list[S.DictInfo] = []
        self._selected: str | None = None
        self._page = 0
        self.rules: list[S.Rule] = []
        self._rules_total = 0
        self._selector: OptionCombo | None = None
        self._info: Adw.ActionRow | None = None
        self._rules_group: Adw.PreferencesGroup | None = None
        self._rule_rows: list[Gtk.Widget] = []
        self._rule_search: list[tuple[Adw.ActionRow, str, Gtk.Button | None]] = []
        self._empty_rule_row: Adw.ActionRow | None = None
        self._paging_row: Adw.ActionRow | None = None
        self._delete_buttons: dict[int, Gtk.Button] = {}
        self._delete_order: list[Gtk.Button] = []
        self._focus_rule_delete: tuple[int, int] | None = None
        self._focus_rule_id: int | None = None
        self._page_row: Adw.ActionRow | None = None
        self._page_btns: tuple[Gtk.Button, Gtk.Button] | None = None
        self._info_group: Adw.PreferencesGroup | None = None
        self._add_group: Adw.PreferencesGroup | None = None
        self._actions_group: Adw.PreferencesGroup | None = None
        self._match: OptionCombo | None = None
        self._pattern: Adw.EntryRow | None = None
        self._replace: Adw.EntryRow | None = None
        self._case: SwitchControl | None = None
        self._lang: Adw.EntryRow | None = None
        self._add_btn: Gtk.Button | None = None
        self._format: OptionCombo | None = None
        self._import_btn: Gtk.Button | None = None
        self._export_btn: Gtk.Button | None = None
        self._preview_text: Adw.EntryRow | None = None
        self._preview_btn: Gtk.Button | None = None
        self._preview_result: Adw.EntryRow | None = None

    # ---- build ------------------------------------------------------------------------------
    def build_extra(self, keys) -> None:
        info_group = self.add_group(_("dict-select"))
        self._info_group = info_group
        self._selector = OptionCombo(
            info_group,
            _("dict-select"),
            _("dict-select-help"),
            options=[],
            on_change=self._on_select,
        )
        self._info = Adw.ActionRow(title="")
        self._info.set_activatable(False)
        self._info.set_focusable(False)
        info_group.add(self._info)

        self._rules_group = self.add_group(_("dict-rules-group"))

        add_group = self.add_group(_("dict-add-group"))
        self._add_group = add_group
        self._match = OptionCombo(
            add_group,
            _("rule-match"),
            _("rule-match-help"),
            options=[("word", _("match-word")), ("regex", _("match-regex"))],
            on_change=lambda _v: None,
        )
        self._pattern = make_entry_row(add_group, _("rule-pattern"), _("rule-pattern-help"), "", 1024)
        self._replace = make_entry_row(add_group, _("rule-replace"), _("rule-replace-help"), "", 1024)
        self._case = SwitchControl(_("rule-case"), _("rule-case-help"), active=False)
        add_group.add(self._case.widget)
        self._lang = make_entry_row(add_group, _("rule-lang"), _("rule-lang-help"), "", 64)
        self._add_btn = make_button(add_group, _("rule-add"), _("rule-add-help"), self._add_rule)

        actions = self.add_group(_("dict-actions-group"))
        self._actions_group = actions
        self._format = OptionCombo(
            actions,
            _("dict-format"),
            _("dict-format-help"),
            options=[("nvda", _("format-nvda")), ("orca", _("format-orca"))],
            on_change=lambda _v: None,
        )
        self._import_btn = make_button(actions, _("dict-import"), _("dict-import-help"), self._import)
        self._export_btn = make_button(actions, _("dict-export"), _("dict-export-help"), self._export)
        self._preview_text = make_entry_row(
            actions, _("dict-preview-text"), _("dict-preview-text-help"), "", 512
        )
        self._preview_btn = make_button(actions, _("dict-preview"), _("dict-preview-help"), self._preview)
        self._preview_result = make_readonly_entry_row(
            actions, _("dict-preview-result"), _("dict-preview-result-help"), ""
        )
        # Initial data is fetched asynchronously by the window refresh worker.
        self.apply(([], None, [], 0))

    # ---- fetch / apply ----------------------------------------------------------------------
    def fetch(self, client) -> tuple[list[S.DictInfo], str | None, list[S.Rule], int]:
        infos = client.dictionaries_list()
        ids = {d.id for d in infos}
        selected = self._selected if self._selected in ids else (infos[0].id if infos else None)
        offset = self._page * PAGE_SIZE if selected == self._selected else 0
        if selected is None:
            return infos, None, [], 0
        rules, total = client.dictionaries_rules(selected, offset, PAGE_SIZE)
        return infos, selected, rules, total

    def apply(self, data: Any) -> None:
        infos, selected, rules, total = data
        self.dicts = list(infos)
        if selected != self._selected:
            self._page = 0
        self._selected = selected
        self.rules = list(rules)
        self._rules_total = int(total)
        self._update_selector()
        self._update_info()
        self._rebuild_rules()
        self._apply_mutations()
        self._apply_custom_search()
        if self._focus_rule_id is not None:
            rid = self._focus_rule_id
            self._focus_rule_id = None
            GLib.idle_add(self._focus_delete_button, rid)
        if self._focus_rule_delete is not None:
            spec = self._focus_rule_delete
            self._focus_rule_delete = None
            GLib.idle_add(self._focus_delete_neighbor, spec)

    def _current(self) -> S.DictInfo | None:
        for d in self.dicts:
            if d.id == self._selected:
                return d
        return None

    def _update_selector(self) -> None:
        if self._selector is None:
            return
        opts = [
            (d.id, _("dict-item-name", id=d.id, rules=d.rules))
            for d in self.dicts
        ]
        self._selector.set_options(opts, selected=self._selected)
        self._selector.set_sensitive(bool(opts))

    def _update_info(self) -> None:
        row = self._info
        if row is None:
            return
        cur = self._current()
        if cur is None:
            row.set_title(_("status-ready"))
            set_a11y(row, _("status-ready"), _("status-ready"))
            return
        title = _("dict-info", path=cur.path)
        parts = [cur.kind]
        if cur.active:
            parts.append(_("dict-active"))
        parts.append(_("dict-writable") if cur.writable else _("dict-read-only"))
        for d in cur.diags:
            parts.append(d.message)
        subtitle = " · ".join(parts)
        row.set_title(title)
        row.set_subtitle(subtitle)
        set_a11y(row, title, subtitle)

    def _update_controls(self) -> None:
        self._apply_mutations()

    def _apply_mutations(self) -> None:
        cur = self._current()
        writable = bool(cur and cur.writable)
        mut = self.mutations_allowed()
        reason = self.mutation_reason()
        rule_busy = "rule" in self._op_busy
        add_allowed = writable and mut and not rule_busy
        import_allowed = writable and mut and "import" not in self._op_busy
        export_allowed = bool(cur) and "export" not in self._op_busy
        preview_allowed = bool(cur) and "preview" not in self._op_busy
        for widget in (self._pattern, self._replace, self._lang, self._add_btn):
            if widget is not None:
                set_tree_allowed(widget, add_allowed, reason)
        if self._match is not None:
            self._match.set_allowed(add_allowed, reason)
        if self._case is not None:
            self._case.set_allowed(add_allowed, reason)
        if self._import_btn is not None:
            set_tree_allowed(self._import_btn, import_allowed, reason)
        if self._export_btn is not None:
            set_tree_allowed(self._export_btn, export_allowed, reason)
        if self._preview_btn is not None:
            set_tree_allowed(self._preview_btn, preview_allowed, reason)
        if self._format is not None:
            self._format.set_allowed(bool(cur))
        if self._rules_group is not None:
            title = _("dict-rules-group") if cur is None else _("dict-rules-group-title", id=cur.id)
            self._rules_group.set_title(title)
            self._rules_group.update_property([Gtk.AccessibleProperty.LABEL], [title])
        for btn in self._delete_buttons.values():
            set_tree_allowed(
                btn,
                writable and mut and not rule_busy,
                reason,
            )

    def set_custom_state(self, is_global: bool, safe_mode: bool, allowed: bool) -> None:
        self._apply_mutations()

    def _rebuild_rules(self) -> None:
        group = self._rules_group
        if group is None:
            return
        for w in self._rule_rows:
            try:
                group.remove(w)
            except Exception:
                pass
        self._rule_rows = []
        self._rule_search = []
        self._delete_buttons = {}
        self._delete_order = []
        self._empty_rule_row = None
        self._page_row = None
        self._paging_row = None
        self._page_btns = None
        cur = self._current()
        writable = bool(cur and cur.writable)
        if not self.rules:
            row = Adw.ActionRow(title=_("dict-rules-none"))
            row.set_activatable(False)
            row.set_focusable(False)
            set_a11y(row, _("dict-rules-none"), _("dict-rules-none"))
            group.add(row)
            self._rule_rows.append(row)
            self._empty_rule_row = row
        for rule in self.rules:
            match_label = _("match-word") if rule.match == "word" else _("match-regex")
            subtitle = f"{rule.match} · {match_label}"
            if rule.case_sensitive:
                subtitle += " · " + _("rule-case")
            if rule.lang:
                subtitle += f" · {rule.lang}"
            text = _("dict-rule-summary", match=match_label, pattern=rule.pattern, replace=rule.replace, lang=rule.lang or "*")
            row = Adw.ActionRow(title=text, subtitle=subtitle)
            row.set_activatable(False)
            row.set_focusable(False)
            set_a11y(row, text, subtitle)
            btn = None
            if writable:
                btn = make_text_button(
                    _("rule-delete"),
                    _("rule-delete-name", pattern=rule.pattern),
                    _("rule-delete-help"),
                )
                btn.set_valign(Gtk.Align.CENTER)
                btn.connect("clicked", lambda _b, rid=rule.id: self._delete_rule(rid))
                row.add_suffix(btn)
                self._delete_buttons[rule.id] = btn
                self._delete_order.append(btn)
            group.add(row)
            self._rule_rows.append(row)
            search_text = " ".join(
                x.lower() for x in (rule.pattern, rule.replace, rule.match, match_label,
                                    rule.lang, subtitle, text) if x
            )
            self._rule_search.append((row, search_text, btn))
        if self._rules_total > 0:
            first = self._page * PAGE_SIZE + 1
            last = min(first + len(self.rules) - 1, self._rules_total)
            status = _("dict-page-status", first=first, last=last, total=self._rules_total)
            prow = Adw.ActionRow(title=status)
            prow.set_activatable(False)
            prow.set_focusable(False)
            set_a11y(prow, status, status)
            prev_btn = Gtk.Button(label=_("dict-page-prev"))
            set_a11y(prev_btn, _("dict-page-prev"), _("dict-page-prev-help"))
            prev_btn.set_valign(Gtk.Align.CENTER)
            prev_btn.set_sensitive(self._page > 0)
            prev_btn.connect("clicked", lambda _b: self._change_page(-1))
            next_btn = Gtk.Button(label=_("dict-page-next"))
            set_a11y(next_btn, _("dict-page-next"), _("dict-page-next-help"))
            next_btn.set_valign(Gtk.Align.CENTER)
            next_btn.set_sensitive(first + len(self.rules) - 1 < self._rules_total)
            next_btn.connect("clicked", lambda _b: self._change_page(1))
            prow.add_suffix(prev_btn)
            prow.add_suffix(next_btn)
            group.add(prow)
            self._rule_rows.append(prow)
            self._page_row = prow
            self._paging_row = prow
            self._page_btns = (prev_btn, next_btn)

    def _apply_custom_search(self) -> int:
        q = self._search_query.strip().lower()
        matched = 0
        any_visible = False
        for row, text, _btn in self._rule_search:
            visible = (q in text) if q else True
            row.set_visible(visible)
            if visible:
                any_visible = True
                if q:
                    matched += 1
        if self._empty_rule_row is not None:
            self._empty_rule_row.set_visible(not q)
            if not q:
                any_visible = True
        if self._paging_row is not None:
            self._paging_row.set_visible(not q)
        if self._rules_group is not None:
            self._rules_group.set_visible(any_visible or not q)
        for group in (self._info_group, self._add_group, self._actions_group):
            if group is not None:
                group.set_visible(not q)
        return matched

    def filter_custom_rows(self, query: str) -> int:
        self._search_query = query
        return self._apply_custom_search()

    def custom_search_rows(self) -> list[tuple[str, Any]]:
        out: list[tuple[str, Any]] = []
        for _row, text, btn in self._rule_search:
            if btn is not None:
                out.append((text, btn.grab_focus))
            elif self._selector is not None:
                out.append((text, self._selector.focus))
        return out

    def _focus_delete_button(self, rule_id: int) -> bool:
        btn = self._delete_buttons.get(rule_id)
        if btn is not None and btn.get_sensitive():
            try:
                btn.grab_focus()
                return False
            except Exception:
                pass
        if self._delete_order:
            for cand in self._delete_order:
                if cand.get_sensitive():
                    try:
                        cand.grab_focus()
                        return False
                    except Exception:
                        pass
        if self._add_btn is not None and self._add_btn.get_sensitive():
            try:
                self._add_btn.grab_focus()
                return False
            except Exception:
                pass
        if self._selector is not None:
            self._selector.focus()
        return False

    def _focus_delete_neighbor(self, spec: tuple[int, int]) -> bool:
        idx, rule_id = spec
        btn = self._delete_buttons.get(rule_id)
        if btn is None and self._delete_order:
            btn = self._delete_order[min(idx, len(self._delete_order) - 1)]
        if btn is not None:
            try:
                btn.grab_focus()
                return False
            except Exception:
                pass
        if self._pattern is not None:
            from ..rows import find_editable_child
            target = find_editable_child(self._pattern) or self._pattern
            try:
                target.grab_focus()
                return False
            except Exception:
                pass
        if self._add_btn is not None:
            try:
                self._add_btn.grab_focus()
            except Exception:
                pass
        return False

    # ---- selection / paging -----------------------------------------------------------------
    def _on_select(self, value: str | None) -> None:
        if value is None or value == self._selected:
            return
        self._selected = value
        self._page = 0
        self._load_rules()

    def _change_page(self, delta: int) -> None:
        if self._page + delta < 0:
            return
        self._page += delta
        self._load_rules()

    def _load_rules(self) -> None:
        selected = self._selected
        if selected is None:
            self.apply((self.dicts, None, [], 0))
            return
        page = self._page
        client = self.app.client

        def fetch():
            rules, total = client.dictionaries_rules(selected, page * PAGE_SIZE, PAGE_SIZE)
            return rules, total

        def done(result):
            if self._selected != selected or self._page != page:
                return
            rules, total = result
            self.rules = list(rules)
            self._rules_total = int(total)
            self._update_info()
            self._rebuild_rules()
            self._apply_mutations()
            self._apply_custom_search()

        self.app.run_async(fetch, done)

    # ---- mutations --------------------------------------------------------------------------
    def _add_rule(self) -> None:
        cur = self._current()
        if cur is None or self._pattern is None or self._replace is None or self._match is None:
            return
        rule = {
            "match": self._match.value() or "word",
            "pattern": self._pattern.get_text(),
            "replace": self._replace.get_text(),
            "case": bool(self._case.get_active()) if self._case is not None else False,
            "lang": self._lang.get_text().strip() if self._lang is not None else "",
        }
        dict_id = cur.id
        client = self.app.client
        if not self.begin_op("rule"):
            return
        self._apply_mutations()

        def done(result):
            self.end_op("rule")
            self._apply_mutations()
            rule_id, diags = result
            if self.app.handle_diags(diags, success_text=_("dict-rule-added")):
                return
            if self._pattern is not None:
                self._pattern.set_text("")
            if self._replace is not None:
                self._replace.set_text("")
            self._focus_rule_id = rule_id
            self.app.request_refresh({"dictionaries"})

        def fail(exc):
            self.end_op("rule")
            self._apply_mutations()
            self.app.show_exception(exc, focus_status=True)

        self.app.run_async(lambda: client.dictionaries_put_rule(dict_id, rule), done, fail)

    def _delete_rule(self, rule_id: int) -> None:
        cur = self._current()
        if cur is None:
            return
        dict_id = cur.id
        client = self.app.client
        idx = next((i for i, r in enumerate(self.rules) if r.id == rule_id), 0)
        if not self.begin_op("rule"):
            return
        self._apply_mutations()

        def done(diags):
            self.end_op("rule")
            self._apply_mutations()
            if self.app.handle_diags(diags, success_text=_("dict-rule-deleted")):
                return
            self._focus_rule_delete = (idx, rule_id)
            self.app.request_refresh({"dictionaries"})

        def fail(exc):
            self.end_op("rule")
            self._apply_mutations()
            self.app.show_exception(exc, focus_status=True)

        self.app.run_async(lambda: client.dictionaries_delete_rule(dict_id, rule_id), done, fail)

    def _preview(self) -> None:
        if self._preview_text is None or self._preview_result is None:
            return
        text = self._preview_text.get_text()
        lang = self.app.ui_lang.split("-")[0].split("_")[0]
        client = self.app.client
        if not self.begin_op("preview"):
            return
        self._apply_mutations()

        def done(out):
            self.end_op("preview")
            self._apply_mutations()
            if self._preview_result is not None:
                self._preview_result.set_text(str(out))

        def fail(exc):
            self.end_op("preview")
            self._apply_mutations()
            self.app.show_exception(exc, focus_status=True)

        self.app.run_async(lambda: client.dictionaries_preview(text, lang, ""), done, fail)

    def _import(self) -> None:
        cur = self._current()
        if cur is None or self._format is None:
            return
        dict_id = cur.id
        fmt = self._format.value() or "nvda"
        dialog = _new_file_dialog()
        dialog.set_title(_("file-dialog-open-title"))

        def chosen(dlg, result):
            try:
                gfile = dlg.open_finish(result)
            except GLib.Error:
                return
            path = gfile.get_path() if gfile is not None else None
            if not path:
                self.app.show_status(_("dict-import-failed"), kind="error")
                return
            client = self.app.client

            def work():
                try:
                    data = read_bounded_file(path, MAX_IMPORT)
                except (OSError, ValueError):
                    return None
                return client.dictionaries_import_bytes(dict_id, fmt, data)

            def done(result):
                self.end_op("import")
                self._apply_mutations()
                if result is None:
                    self.app.show_status(_("dict-import-failed"), kind="error", focus=True)
                    return
                ok, imported, skipped, diags = result
                msg = _("dict-import-summary", imported=imported, skipped=skipped)
                if not self.app.handle_diags(diags, success_text=msg if ok else _("dict-import-failed")):
                    if ok:
                        self.app.request_refresh({"dictionaries"})
                    else:
                        self.app.show_status(_("dict-import-failed"), kind="error")

            def fail(exc):
                self.end_op("import")
                self._apply_mutations()
                self.app.show_exception(exc, focus_status=True)

            if not self.begin_op("import"):
                return
            self._apply_mutations()
            self.app.run_async(work, done, fail)

        dialog.open(self.app, None, chosen)

    def _export(self) -> None:
        cur = self._current()
        if cur is None or self._format is None:
            return
        dict_id = cur.id
        fmt = self._format.value() or "nvda"
        dialog = _new_file_dialog()
        dialog.set_title(_("file-dialog-save-title"))
        dialog.set_initial_name(f"{dict_id.replace(':', '-')}-rules.txt")

        def chosen(dlg, result):
            try:
                gfile = dlg.save_finish(result)
            except GLib.Error:
                return
            path = gfile.get_path() if gfile is not None else None
            if not path:
                self.app.show_status(_("dict-export-failed"), kind="error")
                return
            client = self.app.client

            def work():
                data, diags = client.dictionaries_export(dict_id, fmt)
                errs = S.diag_errors(diags)
                if errs:
                    return False, "", diags
                Path(path).write_bytes(data)
                return True, path, diags

            def done(result):
                self.end_op("export")
                self._apply_mutations()
                ok, out_path, diags = result
                msg = _("dict-export-summary", path=out_path) if ok else _("dict-export-failed")
                if not self.app.handle_diags(diags, success_text=msg):
                    if not ok:
                        self.app.show_status(_("dict-export-failed"), kind="error")
                    else:
                        self.app.request_refresh({"dictionaries"})

            def fail(exc):
                self.end_op("export")
                self._apply_mutations()
                self.app.show_exception(exc, focus_status=True)

            if not self.begin_op("export"):
                return
            self._apply_mutations()
            self.app.run_async(work, done, fail)

        dialog.save(self.app, None, chosen)
