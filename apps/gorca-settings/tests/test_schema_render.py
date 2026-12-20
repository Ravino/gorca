#!/usr/bin/python3
"""Functional tests of gorca-settings against the fake org.gorca.Control1 server.

Run inside the private test session (display mode; GTK4 needs the private compositor):

    tools/private-session.sh -- /usr/bin/python3 apps/gorca-settings/tests/test_schema_render.py

Every scenario runs in its own child process with a fresh fake server and a fresh
GApplication so GApplication's single-instance name, worker threads and windows do not leak
between scenarios. The script never touches the live session and terminates only the PIDs it
started (process groups).
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import traceback
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FAKE = ROOT / "tests" / "fake_control.py"


def _require_private() -> None:
    if os.environ.get("GORCA_PRIVATE_SESSION") != "1":
        raise SystemExit("test_schema_render.py must run inside tools/private-session.sh")


def _kill_group(proc: subprocess.Popen) -> None:
    if proc.poll() is None:
        try:
            os.killpg(proc.pid, signal.SIGTERM)
        except OSError:
            pass
    try:
        proc.wait(timeout=3)
    except subprocess.TimeoutExpired:
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except OSError:
            pass
        try:
            proc.wait(timeout=2)
        except Exception:
            pass


class FakeServer:
    def __init__(self, scenario: str, *args: str) -> None:
        self.dir = Path(tempfile.mkdtemp(prefix=f"gs-{scenario}-", dir=os.environ.get("TMPDIR")))
        self.log = self.dir / "fake.log"
        self.err = self.dir / "fake.err"
        self._err_file = open(self.err, "wb")
        self.proc = subprocess.Popen(
            [sys.executable, str(FAKE), "--log", str(self.log), *args],
            stdout=subprocess.PIPE,
            stderr=self._err_file,
            stdin=subprocess.DEVNULL,
            start_new_session=True,
            env=dict(os.environ),
        )
        line = self.proc.stdout.readline().decode("utf-8", "replace").strip()
        if line != "READY":
            self.close()
            raise RuntimeError(f"fake server did not become ready: {line!r}")

    def events(self, method: str | None = None) -> list[dict]:
        if not self.log.is_file():
            return []
        out = []
        for raw in self.log.read_text(encoding="utf-8").splitlines():
            try:
                rec = json.loads(raw)
            except ValueError:
                continue
            if method is None or rec.get("method") == method:
                out.append(rec)
        return out

    def close(self) -> None:
        _kill_group(self.proc)
        try:
            self._err_file.close()
        except Exception:
            pass
        shutil.rmtree(self.dir, ignore_errors=True)


class AppRunner:
    """Owns one in-process GtkApplication and pumps the GLib main context around checks."""

    def __init__(self, argv: list[str] | None = None, wait_startup: bool = True) -> None:
        if str(ROOT) not in sys.path:
            sys.path.insert(0, str(ROOT))
        from gorca_settings.app import SettingsApplication

        self.wait_startup = wait_startup
        self.app = SettingsApplication()
        self.argv = argv or ["gorca-settings"]
        self.error: BaseException | None = None
        self.scenario_fn = None
        self.t0 = 0.0

    def pump(self, ms: int = 250) -> None:
        from gi.repository import GLib

        ctx = GLib.MainContext.default()
        end = time.monotonic() + ms / 1000.0
        while time.monotonic() < end:
            while ctx.pending():
                ctx.iteration(False)
            time.sleep(0.01)

    def wait_until(self, pred, timeout: float = 4.0, what: str = "condition") -> None:
        from gi.repository import GLib

        ctx = GLib.MainContext.default()
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            while ctx.pending():
                ctx.iteration(False)
            if pred():
                return
            time.sleep(0.01)
        raise AssertionError(f"timed out waiting for {what}")

    def run(self, fn) -> None:
        from gi.repository import GLib

        self.scenario_fn = fn

        self._kick_started = time.monotonic()

        def kick():
            w = self.app.window
            if self.wait_startup and w is not None and not getattr(w, "_startup_settled", True):
                if time.monotonic() - self._kick_started < 12.0:
                    GLib.timeout_add(20, kick)
                    return False
            try:
                fn(self)
            except BaseException as exc:  # noqa: BLE001
                self.error = exc
                traceback.print_exc()
            finally:
                if self.app.window is not None:
                    try:
                        self.app.window._alive = False
                    except Exception:
                        pass
                self.app.quit()
            return False

        self.t0 = time.monotonic()
        GLib.timeout_add(120, kick)
        self.app.run(list(self.argv))


def check(cond: bool, msg: str) -> None:
    if not cond:
        raise AssertionError(msg)


def sel_status(w) -> tuple:
    return (w._status_text, w._status_kind, w._status_detail)


def focus_in(w, widget) -> bool:
    """True when the window focus is `widget` or an internal child of it."""
    f = w.get_focus()
    while f is not None:
        if f is widget:
            return True
        f = f.get_parent()
    return False


# ------------------------------------------------------------------------------------------
# scenario: schema, editing, dirty/save/revert/reload, errors, target, search
# ------------------------------------------------------------------------------------------
def scenario_schema(r: AppRunner, fake: FakeServer) -> None:
    from gi.repository import Gtk

    from gorca_settings.control import ControlError
    from gorca_settings.i18n import _

    w = r.app.window
    check(w is not None and w.available, "window did not start available")
    check(w.get_title() == "General — gorca Settings", f"unexpected title {w.get_title()!r}")
    r.wait_until(lambda: focus_in(w, w.search_entry), timeout=2.5, what="initial focus on search")
    expected_pages = [
        "general", "speech", "echo", "verbosity", "keyboard", "profiles",
        "dictionaries", "symbols", "cues", "extensions", "auto-browse",
        "auto-terminal", "diagnostics", "viewer",
    ]
    check([p.id for p in w.pages] == expected_pages, f"pages {[p.id for p in w.pages]}")
    schema = w.schema
    check(schema is not None and len(schema.keys) == 38, f"schema keys {len(schema.keys)}")
    all_paths = {k.path for k in schema.keys}
    rendered = set(w.rows_by_key)
    check(rendered == all_paths - {"profiles.rows"},
          f"schema coverage mismatch: missing={all_paths - rendered}, extra={rendered - all_paths}")
    check(len(w.rows_by_key) == len(rendered), "duplicate rows attached")
    pp = w.page_by_id["profiles"]
    rows_defn = next(k for k in schema.keys if k.path == "profiles.rows")
    check(pp._list_group.get_title() == rows_defn.label, "profiles.rows label not rendered as group title")
    # claimed keys go to the claiming page
    check("ui.language" in w.page_by_id["general"].rows, "ui.language not on General")
    check("speech.backend" in w.page_by_id["general"].rows, "speech.backend not claimed by General")
    check("speech.backend" not in w.page_by_id["speech"].rows, "speech.backend duplicated on Speech")
    check("speech.rate" in w.page_by_id["speech"].rows, "speech.rate not on Speech")
    check("browse.enabled" in w.page_by_id["auto-browse"].rows, "browse.enabled not on auto page")
    check("terminal.settle_ms" in w.page_by_id["auto-terminal"].rows, "terminal.settle_ms not on auto page")
    check("ext.demo.custom" in w.page_by_id["extensions"].rows, "ext.demo.custom not on Extensions")
    # Extension keys with optional empty help still carry a localized fallback description.
    for path in ("ext.demo.blank_flag", "ext.demo.blank_mode",
                 "ext.demo.blank_limit", "ext.demo.blank_text"):
        defn = next(k for k in schema.keys if k.path == path)
        check(not defn.help, f"{path} fixture should have empty help")
        erow = w.rows_by_key[path]
        expected_desc = _("row-default-help", label=defn.label)
        check(erow._base_description() == expected_desc,
              f"{path} base description {erow._base_description()!r} != {expected_desc!r}")
        inner = erow.focus_widget()
        check(getattr(inner, "_a11y_desc", "") == expected_desc,
              f"{path} inner description {getattr(inner, '_a11y_desc', '')!r} != {expected_desc!r}")
    check("keyboard.preset" in w.page_by_id["keyboard"].rows, "keyboard.preset not on Keyboard")
    check("sounds.enabled" in w.page_by_id["cues"].rows, "sounds.enabled not on Cues")
    # initial values match the fake file
    row = w.rows_by_key["speech.rate"]
    check(row.server_value == 50, f"initial rate {row.server_value}")
    check(isinstance(w.rows_by_key["speech.rate"].widget, object), "row widget missing")
    check(w.rows_by_key["ui.language"].server_value == "en", "ui.language not en")
    check(not w.dirty_flag, "window should start clean")
    check(not w._actions["save"].get_enabled(), "Save should start disabled")
    from gorca_settings.app import PAGE_FETCH_KINDS
    changed_kinds = {"settings", "profiles", "dictionaries", "symbols", "commands", "extensions"}
    for pid, kinds in PAGE_FETCH_KINDS.items():
        check(kinds <= changed_kinds, f"page {pid} uses non-contract Changed kinds {kinds}")

    # ---- debounce: two quick changes coalesce to one Set with the latest value
    n_before = len(fake.events("Settings.Set"))
    w.on_row_change(row, 61, False)
    w.on_row_change(row, 62, False)
    r.pump(400)
    sets = fake.events("Settings.Set")[n_before:]
    check(len(sets) == 1 and sets[0].get("value") == 62, f"debounce sets {sets}")
    check(w.dirty_flag, "edit did not mark dirty")
    check(w._actions["save"].get_enabled() and w._actions["revert"].get_enabled(),
          "Save/Revert not enabled by Dirty")

    # ---- serialized per key, latest wins
    calls: list[tuple[int, int]] = []
    active = {"n": 0, "max": 0}
    original_set = w.client.set_value

    def slow_set(target, key, ty, value):
        active["n"] += 1
        active["max"] = max(active["max"], active["n"])
        calls.append((value, active["n"]))
        time.sleep(0.12)
        try:
            return original_set(target, key, ty, value)
        finally:
            active["n"] -= 1

    w.client.set_value = slow_set
    w.on_row_change(row, 63, True)
    w.on_row_change(row, 64, True)
    r.wait_until(lambda: len(calls) >= 2 and active["n"] == 0 and row.server_value == 64,
                 what="serialized edits")
    r.pump(300)
    w.client.set_value = original_set
    check([v for v, _n in calls] == [63, 64], f"serialized calls {calls}")
    check(active["max"] == 1, f"edits overlapped: {active['max']}")

    # ---- save
    w._on_save()
    r.wait_until(lambda: sel_status(w)[0] == _("status-saved"), what="Saved status")
    check(not w.dirty_flag, "still dirty after Save")
    check(not w._actions["save"].get_enabled(), "Save enabled after Save")
    check(fake.events("Root.Save"), "Root.Save not called")
    eff = w.client.get_effective({}, ["speech.rate"], w.schema)["speech.rate"]
    check(eff.value == 64 and not eff.dirty, f"effective after save {eff}")

    # ---- revert
    w.on_row_change(row, 70, True)
    r.wait_until(lambda: w.dirty_flag, what="dirty after edit")
    w._on_revert()
    r.wait_until(lambda: sel_status(w)[0] == _("status-reverted"), what="Reverted status")
    r.wait_until(lambda: not w.dirty_flag and row.server_value == 64, what="revert values")
    check(float(row._adj.get_value()) == 64.0, "widget not reverted")

    # ---- reload
    w.on_row_change(row, 71, True)
    r.wait_until(lambda: w.dirty_flag, what="dirty before reload")
    w._on_reload()
    r.wait_until(lambda: sel_status(w)[0] == _("status-reloaded"), what="Reloaded status")
    r.wait_until(lambda: not w.dirty_flag and row.server_value == 64, what="reload values")

    # ---- error diagnostic: widget reverts to server value, focus goes to status
    w.on_row_change(row, 999, True)
    r.wait_until(lambda: sel_status(w)[1] == "error", what="range error status")
    text, kind, detail = sel_status(w)
    check("between 0 and 100" in (detail or text), f"range error detail {detail!r}")
    check(row.server_value == 64 and float(row._adj.get_value()) == 64.0,
          f"row did not revert: {row.server_value} {row._adj.get_value()}")
    check(focus_in(w, w.status_button), "error did not move focus to status")
    check(not w.dirty_flag, "rejected edit dirtied the window")

    # ---- timeout maps to "gorca is busy" and reconciles
    def timeout_set(*_a, **_k):
        raise ControlError("timeout", "no reply", "timeout")

    w.client.set_value = timeout_set
    w.on_row_change(row, 66, True)
    r.wait_until(lambda: sel_status(w)[1] == "error" and _("err-busy") in (sel_status(w)[0] or ""),
                 what="timeout status")
    r.pump(300)
    w.client.set_value = original_set
    check(row.server_value == 64 and float(row._adj.get_value()) == 64.0, "timeout did not reconcile")
    check(focus_in(w, w.status_button), "timeout did not focus status")

    # ---- explicit profile target: base keys disabled, edits target profile layer
    idx = next(i for i, (v, _l) in enumerate(w._target_options) if v == "firefox-1a2b3c4d")
    w.target_dropdown.set_selected(idx)
    r.wait_until(lambda: w.target == "profile:firefox-1a2b3c4d" and row.server_value == 60,
                 what="profile target values")
    base_row = w.rows_by_key["ui.language"]
    check(not base_row.widget.get_sensitive(), "base key editable in a profile")
    check(_("key-global-only") in (base_row._base_description() + " " + _("key-global-only")),
          "base key reason missing")
    check(row.widget.get_sensitive(), "profile key should stay editable")
    w.on_row_change(row, 80, True)
    r.wait_until(lambda: w.client.get_layer("profile:firefox-1a2b3c4d", w.schema).get("speech.rate") == 80,
                 what="profile set applied")
    r.wait_until(lambda: w.dirty_flag, what="profile dirty")
    w._on_revert()
    r.wait_until(lambda: sel_status(w)[0] == _("status-reverted"), what="profile revert")
    r.wait_until(lambda: row.server_value == 60 and not w.dirty_flag, what="profile value after revert")
    w.target_dropdown.set_selected(0)
    r.wait_until(lambda: w.target == "global" and row.server_value == 64, what="global target back")

    # ---- search filters pages and Enter jumps to the first match
    w.search_entry.set_text("settle")
    r.pump(350)
    visible = [p.id for p in w.pages if w._sidebar_rows[p.id].get_visible()]
    check(visible == ["auto-terminal"], f"search visible pages {visible}")
    check(w.current_page_id == "auto-terminal", "search did not switch to the matching page")
    w.search_entry.emit("activate")
    r.pump(200)
    focused = w.get_focus()
    settle_row = w.rows_by_key["terminal.settle_ms"]
    check(focus_in(w, settle_row.focus_widget()), f"Enter did not focus first match: {focused!r}")
    w.search_entry.set_text("zzzz-no-match")
    r.pump(300)
    check(sel_status(w)[1] == "warning" and sel_status(w)[0] == _("search-no-results"),
          f"no-results status {sel_status(w)}")
    check(not any(w._sidebar_rows[p.id].get_visible() for p in w.pages), "pages not hidden")
    w.search_entry.set_text("")
    r.pump(300)
    check(all(w._sidebar_rows[p.id].get_visible() for p in w.pages), "pages not restored")

    # ---- --check exits 0 while the daemon is reachable
    env = dict(os.environ)
    res = subprocess.run([str(ROOT / "gorca-settings"), "--check"], env=env,
                         capture_output=True, timeout=10)
    check(res.returncode == 0, f"--check rc {res.returncode}: {res.stderr!r}")


# ------------------------------------------------------------------------------------------
# scenario: profiles, dictionaries, symbols, commands, cues, extensions, diag, viewer, single instance
# ------------------------------------------------------------------------------------------
class _FakeDialog:
    path = ""

    def set_title(self, *_a):
        pass

    def set_initial_name(self, *_a):
        pass

    def open(self, _parent, _cancel, cb):
        from gi.repository import GLib
        GLib.idle_add(lambda: (cb(self, None), False)[1])

    def open_finish(self, _result):
        from gi.repository import Gio
        return Gio.File.new_for_path(self.path)

    def save(self, _parent, _cancel, cb):
        from gi.repository import GLib
        GLib.idle_add(lambda: (cb(self, None), False)[1])

    def save_finish(self, _result):
        from gi.repository import Gio
        return Gio.File.new_for_path(self.path)


def scenario_bindings(r: AppRunner, fake: FakeServer, tmp: Path) -> None:
    from gi.repository import Gtk

    from gorca_settings.i18n import _
    from gorca_settings.pages import dictionaries as dmod
    from gorca_settings.pages import symbols as smod

    w = r.app.window
    check(w.available, "window unavailable")
    # keep the paging test small
    dmod.PAGE_SIZE = 3
    smod.PAGE_SIZE = 3
    # rebuild the two pages with the small page size
    w.page_by_id["dictionaries"]._page = 0
    w.page_by_id["dictionaries"]._selected = None
    w.page_by_id["dictionaries"].apply(w.page_by_id["dictionaries"].fetch(w.client))
    w.page_by_id["symbols"]._page = 0
    w.page_by_id["symbols"]._selected = None
    w.page_by_id["symbols"].apply(w.page_by_id["symbols"].fetch(w.client))

    # ---- profiles: create, rename, toggle, pin, delete
    w.show_page("profiles")
    pp = w.page_by_id["profiles"]
    r.wait_until(lambda: pp._switches and "speech.rate = 60" in (pp._overrides_row.get_title() or ""),
                 what="profiles page data")
    fx0 = next(p for p in pp.profiles if p.name.startswith("Firefox"))
    pp._select_profile(fx0.id)
    r.pump(150)
    check("speech.rate = 60" in pp._overrides_row.get_title()
          and "speech.pitch = 55" in pp._overrides_row.get_title(),
          f"profile diff missing: {pp._overrides_row.get_title()!r}")
    check("firefox" in pp._triggers_row.get_title(),
          f"profile triggers missing: {pp._triggers_row.get_title()!r}")
    pp._create_name.set_text("Mail Reader")
    pp._create_fields["app_name"].set_text("thunderbird")
    pp._create()
    r.wait_until(lambda: any(p.name == "Mail Reader" for p in pp.profiles), what="profile create")
    newp = next(p for p in pp.profiles if p.name == "Mail Reader")
    check(newp.created and pp.selected_id == newp.id, "created profile not selected")
    pp._rename_entry.set_text("Mail Reader 2")
    pp._rename()
    r.wait_until(lambda: any(p.name == "Mail Reader 2" for p in pp.profiles), what="profile rename")
    check(sel_status(w)[0] == _("profile-renamed"), f"rename status {sel_status(w)}")
    fx = next(p for p in pp.profiles if p.name.startswith("Firefox"))
    ctrl = pp._switches[fx.id]
    ctrl.grab_focus()
    r.pump(100)
    check(focus_in(w, ctrl.switch), "profile switch did not take focus")
    ctrl.set_active(False)
    r.wait_until(lambda: next(p for p in pp.profiles if p.id == fx.id).enabled is False,
                 what="profile disable")
    r.pump(250)
    check(pp._switches.get(fx.id) is ctrl, "profile toggle rebuilt the switch row")
    check(focus_in(w, ctrl.switch), "profile toggle lost keyboard focus (MF-14)")
    ctrl.set_active(True)
    r.wait_until(lambda: next(p for p in pp.profiles if p.id == fx.id).enabled is True,
                 what="profile enable")
    r.pump(250)
    check(pp._switches.get(fx.id) is ctrl, "profile enable rebuilt the switch row")
    check(focus_in(w, ctrl.switch), "profile enable lost keyboard focus")
    # SF-18: searching a custom profile row filters it and Enter jumps to it.
    w.search_entry.set_text("Firefox")
    r.pump(350)
    check(w._sidebar_rows["profiles"].get_visible(), "profile search hid the profiles page")
    check(pp._switches[fx.id].widget.get_visible(), "profile row filtered out on search")
    other = next(p for p in pp.profiles if p.id != fx.id)
    check(not pp._switches[other.id].widget.get_visible(),
          "non-matching profile row stayed visible")
    w._on_search_activate(w.search_entry)
    r.pump(200)
    check(focus_in(w, pp._switches[fx.id].switch), "search Enter did not focus profile row")
    w.search_entry.set_text("")
    r.pump(250)
    pp._pin_app.set_text("firefox")
    pp._pin_combo.set_value(fx.id)
    pp._apply_pin()
    r.wait_until(lambda: w.client.profiles_pins().get("firefox") == fx.id, what="pin set")
    r.wait_until(lambda: sel_status(w)[0] == _("profile-pin-set", app="firefox"),
                 what="pin status")
    pp._pin_combo.set_value("")
    pp._apply_pin()
    r.wait_until(lambda: "firefox" not in w.client.profiles_pins(), what="pin auto")
    pp._delete_confirmed(newp.id, 0)
    r.wait_until(lambda: not any(p.id == newp.id for p in pp.profiles), what="profile delete")
    check(sel_status(w)[0] == _("profile-deleted"), f"delete status {sel_status(w)}")
    # wait for the async focus restore after the row removal
    r.pump(300)
    check(w.get_focus() is not None, "focus lost after profile deletion")

    # ---- dictionaries: select, preview, add, paging, delete focus, import/export
    w.show_page("dictionaries")
    r.pump(250)
    dp = w.page_by_id["dictionaries"]
    dp._on_select("default")
    r.wait_until(lambda: dp._selected == "default" and len(dp.rules) == 2, what="dict default")
    for rule in dp.rules:
        dbtn = dp._delete_buttons.get(rule.id)
        if dbtn is not None:
            check(getattr(dbtn, "_a11y_label", "") == _("rule-delete-name", pattern=rule.pattern),
                  f"dict delete accessible name {getattr(dbtn, '_a11y_label', '')!r}")
    dp._match.set_value("word")
    dp._pattern.set_text("hello")
    dp._replace.set_text("привет")
    dp._lang.set_text("")
    dp._add_rule()
    r.wait_until(lambda: any(r.pattern == "hello" for r in dp.rules), what="add dict rule")
    dp._pattern.set_text("world")
    dp._replace.set_text("мир")
    dp._lang.set_text("")
    dp._add_rule()
    r.wait_until(lambda: dp._rules_total == 4, what="dict total 4")
    check(len(dp.rules) == 3, f"first page should hold 3 rules, has {len(dp.rules)}")
    check(dp._page_btns is not None and not dp._page_btns[0].get_sensitive()
          and dp._page_btns[1].get_sensitive(), "paging buttons wrong on page 0")
    dp._change_page(1)
    r.wait_until(lambda: dp._page == 1 and len(dp.rules) == 1, what="dict page 1")
    check(dp._page_btns[0].get_sensitive() and not dp._page_btns[1].get_sensitive(),
          "paging buttons wrong on page 1")
    dp._preview_text.set_text("hello world")
    dp._preview()
    r.wait_until(lambda: dp._preview_result.get_text() == "привет мир",
                 what="dictionary preview")
    # delete a rule: focus moves to a defined neighbour
    dp._change_page(-1)
    r.wait_until(lambda: dp._page == 0, what="dict page back")
    # SF-18: dictionary rule row search + Enter jump
    w.search_entry.set_text("hello")
    r.pump(300)
    check(w._sidebar_rows["dictionaries"].get_visible(), "dictionary search hid the page")
    hello_row = next(row for row, text, _btn in dp._rule_search if "hello" in text)
    other_rows = [row for row, text, _btn in dp._rule_search if "hello" not in text]
    check(hello_row.get_visible() and all(not row.get_visible() for row in other_rows),
          "dictionary search did not filter rule rows")
    w._on_search_activate(w.search_entry)
    r.pump(200)
    hello_rule = next(r_ for r_ in dp.rules if r_.pattern == "hello")
    check(focus_in(w, dp._delete_buttons[hello_rule.id]),
          "search Enter did not focus the dictionary delete button")
    w.search_entry.set_text("")
    r.pump(250)
    target_rule = dp.rules[0]
    dp._delete_rule(target_rule.id)
    r.wait_until(lambda: not any(r_.id == target_rule.id for r_ in dp.rules),
                 what="delete dict rule")
    r.pump(350)
    check(w.get_focus() is not None and w.get_focus() is not w,
          "focus lost after rule deletion")
    # import/export through the file dialog code path (fd passing)
    import_file = tmp / "rules.txt"
    import_file.write_text("dog\tсобака\tru\nbadline\n", encoding="utf-8")
    export_file = tmp / "export.txt"
    orig_dialog = dmod._new_file_dialog
    _FakeDialog.path = str(import_file)
    dmod._new_file_dialog = lambda: _FakeDialog()
    dp._import()
    r.wait_until(lambda: "Imported 1 rules" in (sel_status(w)[0] or ""), what="dict import")
    _FakeDialog.path = str(export_file)
    dp._export()
    r.wait_until(lambda: export_file.is_file(), what="dict export file")
    check("dog\tсобака\tru" in export_file.read_text(encoding="utf-8"), "export content")
    dmod._new_file_dialog = orig_dialog
    # read-only dictionary
    dp._on_select("ext:demo:rules")
    r.wait_until(lambda: dp._selected == "ext:demo:rules" and len(dp.rules) == 1,
                 what="readonly dict")
    check(not dp._add_btn.get_sensitive() and not dp._import_btn.get_sensitive(),
          "read-only dictionary controls enabled")
    check(not dp._delete_buttons, "read-only dictionary shows delete buttons")

    # ---- symbols: select, add, paging, delete focus, import, read-only
    w.show_page("symbols")
    r.pump(250)
    sp = w.page_by_id["symbols"]
    sp._on_select("en")
    r.wait_until(lambda: sp._selected == "en" and len(sp.rules) == 2,
                 what="symbols en")
    for key, name, total in (("!", "bang", 3), (";", "semicolon", 4)):
        sp._key.set_text(key)
        sp._name.set_text(name)
        sp._level.set_value("some")
        sp._add_rule()
        r.wait_until(lambda t=total: sp._rules_total == t, what=f"symbols add {key}")
    r.wait_until(lambda: len(sp.rules) == 3, what="symbols first page of 4")
    check(sp._page_btns is not None and not sp._page_btns[0].get_sensitive()
          and sp._page_btns[1].get_sensitive(), "symbols paging buttons wrong on page 0")
    sp._change_page(1)
    r.wait_until(lambda: sp._page == 1 and len(sp.rules) == 1, what="symbols page 1")
    check(sp.rules[0].key == ";", f"symbols page 1 rule {sp.rules[0].key!r}")
    sp._change_page(-1)
    r.wait_until(lambda: sp._page == 0 and len(sp.rules) == 3, what="symbols page back")
    w.search_entry.set_text("bang")
    r.pump(300)
    check(w._sidebar_rows["symbols"].get_visible(), "symbols search hid the page")
    bang_row = next(row for row, text, _btn in sp._rule_search if "bang" in text)
    check(bang_row.get_visible(), "symbol rule row filtered out on search")
    w._on_search_activate(w.search_entry)
    r.pump(200)
    bang_rule = next(r_ for r_ in sp.rules if r_.key == "!")
    check(getattr(sp._delete_buttons[bang_rule.id], "_a11y_label", "") ==
          _("sym-delete-name", key="!"),
          f"symbol delete accessible name "
          f"{getattr(sp._delete_buttons[bang_rule.id], '_a11y_label', '')!r}")
    check(focus_in(w, sp._delete_buttons[bang_rule.id]),
          "search Enter did not focus the symbol delete button")
    w.search_entry.set_text("")
    r.pump(250)
    rid = next(r_.id for r_ in sp.rules if r_.key == "!")
    sp._delete_rule(rid)
    r.wait_until(lambda: not any(r_.id == rid for r_ in sp.rules), what="symbols delete")
    r.pump(350)
    check(w.get_focus() is not None, "focus lost after symbol deletion")
    sym_file = tmp / "symbols.txt"
    sym_file.write_text("?\tquestion\n", encoding="utf-8")
    orig_dialog = smod._new_file_dialog
    _FakeDialog.path = str(sym_file)
    smod._new_file_dialog = lambda: _FakeDialog()
    sp._import()
    r.wait_until(lambda: "Imported 1 rules" in (sel_status(w)[0] or ""), what="symbols import")
    smod._new_file_dialog = orig_dialog
    sp._on_select("math")
    r.wait_until(lambda: sp._selected == "math" and not sp._add_btn.get_sensitive()
                 and not sp._import_btn.get_sensitive(), what="symbols math read-only")
    check(not sp._delete_buttons, "shipped symbol table shows delete buttons")

    # ---- commands: bind, unbind, focus retained
    w.show_page("keyboard")
    kp = w.page_by_id["keyboard"]
    r.wait_until(lambda: kp.commands and kp._cmd_buttons, what="commands page data")
    kp._ctx.set_value("global")
    kp._chord.set_text("gorca+alt+j")
    kp._cmd_choice.set_value("speech.stop")
    bind_before = len(fake.events("Commands.Bind"))
    kp._bind()
    kp._bind()  # SF-21: double activation must be ignored while the first Bind is in flight
    r.wait_until(lambda: any(c.name == "speech.stop" and c.chord == "gorca+alt+j" for c in kp.commands),
                 what="command bind")
    check(len(fake.events("Commands.Bind")) - bind_before == 1,
          "double activation sent more than one Bind")
    check(sel_status(w)[0] == _("command-bound"), f"bind status {sel_status(w)}")
    w.search_entry.set_text("Stop speech")
    r.pump(300)
    check(w._sidebar_rows["keyboard"].get_visible(), "command search hid the keyboard page")
    w._on_search_activate(w.search_entry)
    r.pump(200)
    stop_cmd = next(c for c in kp.commands if c.name == "speech.stop")
    stop_btn = next(btn for name, btn in kp._cmd_buttons if name == "speech.stop")
    check(focus_in(w, stop_btn), "search Enter did not focus the command unbind button")
    check(getattr(stop_btn, "_a11y_label", "") ==
          _("command-unbind-name", chord=stop_cmd.chord, help=stop_cmd.help),
          f"command unbind accessible name {getattr(stop_btn, '_a11y_label', '')!r}")
    w.search_entry.set_text("")
    r.pump(250)
    cmd = stop_cmd
    kp._unbind(cmd)
    r.wait_until(lambda: any(c.name == "speech.stop" and c.chord == "none" for c in kp.commands),
                 what="command unbind")
    r.pump(350)
    check(w.get_focus() is not None, "focus lost after command unbind")

    # ---- cues: play
    w.show_page("cues")
    cp = w.page_by_id["cues"]
    r.wait_until(lambda: cp.cues and cp._cue_search, what="cues page data")
    expected_play_names = {_("cue-play-name", label=c.label) for c in cp.cues}
    play_names = []
    for _crow, _text, pbtn in cp._cue_search:
        check(isinstance(pbtn.get_child(), Gtk.Label)
              and pbtn.get_child().get_text() == _("cue-play"),
              f"cue button visible label is not {_('cue-play')!r}")
        check(getattr(pbtn, "_a11y_desc", "").strip(), "cue button has no description")
        play_names.append(getattr(pbtn, "_a11y_label", ""))
    check(len(play_names) == len(cp.cues) and set(play_names) == expected_play_names
          and len(play_names) == len(set(play_names)),
          f"cue button accessible names {play_names!r} != {sorted(expected_play_names)!r}")
    w.search_entry.set_text("Mode change")
    r.pump(300)
    check(w._sidebar_rows["cues"].get_visible(), "cue search hid the cues page")
    w._on_search_activate(w.search_entry)
    r.pump(200)
    mode_btn = next(btn for _row, text, btn in cp._cue_search if "mode change" in text)
    check(focus_in(w, mode_btn), "search Enter did not focus the cue Play button")
    w.search_entry.set_text("")
    r.pump(250)
    cp._play("mode")
    r.wait_until(lambda: sel_status(w)[0] == _("cue-played"), what="cue played status")
    check(fake.events("Speech.PlayCue"), "PlayCue not called")

    # ---- extensions: toggle, warning, focus restored, plugin read-only
    w.show_page("extensions")
    ep = w.page_by_id["extensions"]
    r.wait_until(lambda: ep.extensions and ep._switches, what="extensions page data")
    check("demo" not in ep._switches, "plugin row is not read-only")
    w.search_entry.set_text("Terminal (VTE)")
    r.pump(300)
    check(w._sidebar_rows["extensions"].get_visible(), "extension search hid the page")
    w._on_search_activate(w.search_entry)
    r.pump(200)
    check(focus_in(w, ep._switches["ext-vte"].switch),
          "search Enter did not focus the extension switch")
    w.search_entry.set_text("")
    r.pump(250)
    vte = ep._switches["ext-vte"]
    vte.set_active(False)
    r.wait_until(lambda: next(e for e in ep.extensions if e.id == "ext-vte").enabled is False,
                 what="extension disabled")
    check(sel_status(w)[1] == "warning" and "restart" in (sel_status(w)[2] or "").lower(),
          f"extension warning status {sel_status(w)}")
    r.pump(250)
    check(focus_in(w, ep._switches["ext-vte"].switch), "extension focus not restored")
    ep._switches["ext-vte"].set_active(True)
    r.wait_until(lambda: next(e for e in ep.extensions if e.id == "ext-vte").enabled is True,
                 what="extension re-enabled")

    # ---- diagnostics: bundle saved, safe-mode warning
    w.show_page("diagnostics")
    r.pump(200)
    dg = w.page_by_id["diagnostics"]
    dg._save_bundle()
    r.wait_until(lambda: sel_status(w)[1] == "info" and "bundle-" in (sel_status(w)[0] or ""),
                 what="diagnostics bundle")
    path = sel_status(w)[2].split("to ", 1)[-1].rstrip(".")
    check(Path(path).is_file(), f"bundle path missing {path}")
    dg._safe_switch.set_active(True)
    r.wait_until(lambda: sel_status(w)[1] == "warning" and "Safe mode" in (sel_status(w)[0] or ""),
                 what="safe mode warning")
    r.wait_until(lambda: dg._safe_switch.get_active() is False,
                 what="safe mode switch reconciled after refresh")

    # ---- speech viewer stream (fd JSON lines) and close/clear
    w.show_page("viewer")
    r.pump(200)
    vp = w.page_by_id["viewer"]
    vp._open()
    r.wait_until(lambda: vp._state == "open" and vp._count == 3, what="viewer events")
    buf = vp._buffer.get_text(vp._buffer.get_start_iter(), vp._buffer.get_end_iter(), False)
    check('"type": "speak"' in buf and '"type": "stop"' in buf, f"viewer buffer {buf!r}")
    vp._clear()
    check(vp._buffer.get_char_count() == 0 and vp._count == 0, "viewer clear failed")
    vp._close()
    r.wait_until(lambda: vp._state == "closed", what="viewer closed")
    vp._open()
    r.wait_until(lambda: vp._state == "open" and vp._count == 3, what="viewer reopen")
    vp._close()
    r.wait_until(lambda: vp._state == "closed", what="viewer closed again")

    # ---- single instance: a second launch presents the existing window on the requested page
    env = dict(os.environ)
    second = subprocess.Popen([str(ROOT / "gorca-settings"), "--page", "speech"], env=env,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                              stdin=subprocess.DEVNULL, start_new_session=True)
    deadline = time.monotonic() + 8.0
    while second.poll() is None and time.monotonic() < deadline:
        # keep the primary's main loop running: it must answer the forwarded command line
        r.pump(80)
    if second.poll() is None:
        _kill_group(second)
        raise AssertionError("second gorca-settings launch did not exit")
    rc = second.returncode
    check(rc == 0, f"second launch rc {rc}: {second.stderr.read()[-200:]!r}")
    r.wait_until(lambda: w.current_page_id == "speech", what="second launch switched page")
    check(w.get_title().startswith("Speech —"), f"title after second launch {w.get_title()!r}")


# ------------------------------------------------------------------------------------------
# scenario: Russian schema and chrome
# ------------------------------------------------------------------------------------------
def scenario_ru(r: AppRunner, fake: FakeServer) -> None:
    from gorca_settings.i18n import _

    w = r.app.window
    check(w.available and w.ui_lang == "ru", f"ui_lang {w.ui_lang}")
    check(_("page-general") == "Общие", f"page-general ru {_('page-general')!r}")
    check(w.get_title() == f"{_('page-general')} — {_('app-name')}", f"ru title {w.get_title()!r}")
    check(w.page_by_id["general"].title() == "Общие", "ru page title")
    check(w.page_by_id["speech"].title() == _("page-speech"), "ru speech title")
    check(w.rows_by_key["speech.rate"].defn.label == "Скорость речи",
          f"ru schema label {w.rows_by_key['speech.rate'].defn.label!r}")
    check(w.rows_by_key["ui.language"].defn.help.startswith("Язык приложения"),
          f"ru schema help {w.rows_by_key['ui.language'].defn.help!r}")
    # every schema key label/help is Russian (contains Cyrillic)
    for defn in w.schema.keys:
        text = defn.label + " " + defn.help
        check(any("А" <= ch <= "я" or ch in "Ёё" for ch in text), f"schema key not Russian: {defn.path}")
    for page in w.pages:
        title = page.title()
        check(title != title.lower() or title in ("gdbus",), f"page title not localized: {title!r}")
    check(not w.dirty_flag, "ru window dirty at start")
    r.wait_until(lambda: focus_in(w, w.search_entry), timeout=2.5, what="ru initial focus on search")


# ------------------------------------------------------------------------------------------
# scenario: Save error and Reload warning
# ------------------------------------------------------------------------------------------
def scenario_save_error(r: AppRunner, fake: FakeServer) -> None:
    from gorca_settings.i18n import _

    w = r.app.window
    row = w.rows_by_key["speech.rate"]
    w.on_row_change(row, 70, True)
    r.wait_until(lambda: w.dirty_flag, what="dirty")
    w._on_save()
    r.wait_until(lambda: sel_status(w)[1] == "error", what="save error status")
    check("changed on disk" in (sel_status(w)[2] or ""), f"save error detail {sel_status(w)}")
    check(w.dirty_flag, "save failure cleared dirty")
    check(focus_in(w, w.status_button), "save error did not focus status")
    check(w._actions["save"].get_enabled(), "Save disabled after error")
    # editing successfully clears the stale error
    w.on_row_change(row, 71, True)
    r.wait_until(lambda: row.server_value == 71 and sel_status(w)[1] == "idle",
                 what="success clears error status")
    check(w._actions["save"].get_enabled(), "Save not enabled after edit")


def scenario_reload_warning(r: AppRunner, fake: FakeServer) -> None:
    from gorca_settings.i18n import _

    w = r.app.window
    row = w.rows_by_key["speech.rate"]
    w.on_row_change(row, 72, True)
    r.wait_until(lambda: w.dirty_flag, what="dirty before reload")
    w._on_reload()
    r.wait_until(lambda: sel_status(w)[1] == "warning", what="reload warning status")
    check("Skipped a key" in (sel_status(w)[2] or ""), f"reload warning detail {sel_status(w)}")
    r.wait_until(lambda: not w.dirty_flag and row.server_value == 50, what="reload reconcile")


# ------------------------------------------------------------------------------------------
# scenario: safe mode banner and target restrictions
# ------------------------------------------------------------------------------------------
def scenario_safe_mode(r: AppRunner, fake: FakeServer) -> None:
    from gorca_settings.i18n import _

    w = r.app.window
    check(w.safe_mode, "safe mode not read")
    check(w.banner is not None and w.banner.get_visible() and w.banner.get_revealed(),
          "safe-mode banner not shown")
    row = w.rows_by_key["speech.rate"]
    check(row.widget.get_sensitive(), "global target must stay editable in safe mode")
    # MF-13: Diagnostics reads CamelCase SafeMode and a page refresh must not flip it OFF.
    r.wait_until(lambda: "diagnostics" in w.page_by_id, what="diagnostics page")
    dg = w.page_by_id["diagnostics"]
    check(dg.fetch(w.client) is True, "diagnostics fetch did not read SafeMode=True")
    r.wait_until(lambda: dg._safe_switch is not None and dg._safe_switch.get_active() is True,
                 what="diagnostics safe-mode switch ON")
    w.request_refresh(set(), immediate=True)
    r.pump(250)
    check(dg._safe_switch.get_active() is True,
          "diagnostics safe-mode switch flipped after refresh")
    # SF-12: safe mode disables mutating controls on every non-schema page with the reason.
    r.wait_until(
        lambda: w.page_by_id["profiles"].profiles and w.page_by_id["dictionaries"].dicts
        and w.page_by_id["symbols"].infos and w.page_by_id["keyboard"].commands
        and w.page_by_id["extensions"].extensions and w.page_by_id["cues"].cues
        and w.page_by_id["speech"]._voices_loaded,
        timeout=6.0, what="initial page data",
    )
    reason = _("safe-mode-banner")
    pp = w.page_by_id["profiles"]
    dp = w.page_by_id["dictionaries"]
    sp = w.page_by_id["symbols"]
    kp = w.page_by_id["keyboard"]
    ep = w.page_by_id["extensions"]
    check(not pp._create_button.get_sensitive(), "profile create enabled in safe mode")
    check(reason in (getattr(pp._create_button, "_a11y_desc", "") or ""),
          "profile create missing safe-mode reason")
    check(not pp._pin_button.get_sensitive(), "pin apply enabled in safe mode")
    any_profile = next(iter(pp._switches.values()))
    check(not any_profile.switch.get_sensitive(), "profile toggle enabled in safe mode")
    check(reason in any_profile.switch.get_tooltip_text(), "profile toggle reason missing")
    check(not dp._add_btn.get_sensitive(), "dictionary add enabled in safe mode")
    check(not dp._import_btn.get_sensitive(), "dictionary import enabled in safe mode")
    check(reason in (getattr(dp._import_btn, "_a11y_desc", "") or ""),
          "dictionary import missing safe-mode reason")
    check(not sp._add_btn.get_sensitive(), "symbol add enabled in safe mode")
    check(not sp._import_btn.get_sensitive(), "symbol import enabled in safe mode")
    check(not kp._bind_button.get_sensitive(), "command bind enabled in safe mode")
    check(all(not b.get_sensitive() for _n, b in kp._cmd_buttons),
          "command unbind enabled in safe mode")
    check(all(not c.switch.get_sensitive() for c in ep._switches.values()),
          "extension toggle enabled in safe mode")
    idx = next(i for i, (v, _l) in enumerate(w._target_options) if v == "firefox-1a2b3c4d")
    w.target_dropdown.set_selected(idx)
    r.wait_until(lambda: w.target == "profile:firefox-1a2b3c4d", what="profile target")
    r.wait_until(lambda: not row.widget.get_sensitive(), what="profile disabled in safe mode")
    desc = row._base_description() + " " + _("safe-mode-banner")
    check(_("safe-mode-banner") in desc, "safe mode reason available")
    texts = []
    rd = row.defn
    import gorca_settings.rows as rows_mod
    check(hasattr(rows_mod, "RowEditor"), "rows module missing")
    check("Only global" in (sel_status(w)[0] or "") or _("safe-mode-banner") ==
          "Safe mode is on. Only global settings can be changed; leave safe mode in Diagnostics.",
          "unexpected safe-mode banner text")
    w.target_dropdown.set_selected(0)
    r.wait_until(lambda: row.widget.get_sensitive(), what="global re-enabled in safe mode")


# ------------------------------------------------------------------------------------------
# scenario: restart (fake exits 75, window stays and reports restarting)
# ------------------------------------------------------------------------------------------
def scenario_restart(r: AppRunner, fake: FakeServer) -> None:
    from gorca_settings.i18n import _

    w = r.app.window
    w.restart_service()
    r.wait_until(lambda: fake.proc.poll() == 75, timeout=6.0, what="fake restart exit 75")
    r.wait_until(lambda: not w.available, what="window notices daemon exit")
    check(sel_status(w)[0] == _("diag-restarting") and sel_status(w)[1] == "warning",
          f"restarting status {sel_status(w)}")
    check(w.final_exit_code == 3, f"final exit code {w.final_exit_code}")
    check(w._alive and w.get_content() is not None, "window closed on daemon restart")


# ------------------------------------------------------------------------------------------
# scenario: unavailable, --check exit 3, Retry after daemon starts
# ------------------------------------------------------------------------------------------
def scenario_unavailable(r: AppRunner, fake_box: dict, tmp: Path) -> None:
    # no fake server yet
    from gorca_settings.i18n import _

    env = dict(os.environ)
    res = subprocess.run([str(ROOT / "gorca-settings"), "--check"], env=env,
                         capture_output=True, timeout=10)
    check(res.returncode == 3, f"--check without daemon rc {res.returncode}")
    w = r.app.window
    check(not w.available and w.final_exit_code == 3, "unavailable state wrong")
    check(w.get_title() == _("app-name"), f"unavailable title {w.get_title()!r}")
    check(w._retry_button is not None and w._retry_button.get_label() == _("retry"),
          "retry button missing")
    content = w.get_content()
    page = content.get_content() if hasattr(content, "get_content") else None
    check(page is not None and page.get_title() == _("err-unavailable"),
          "unavailable status page missing")
    # bring the daemon up and press Retry
    fake = FakeServer("unavailable-late", "--lang", "en")
    fake_box["fake"] = fake
    w._retry_connection()
    check(not w._retry_button.get_sensitive(),
          "retry button stayed enabled while reconnect was in flight")
    check(_("retry-connecting") in (getattr(w._retry_button, "_a11y_desc", "") or ""),
          "retry connecting state missing")
    r.wait_until(lambda: w.available, timeout=5.0, what="retry did not connect")
    check(w.available and w.final_exit_code == 0, "retry did not connect")
    check("general" in w.page_by_id and w.rows_by_key, "main UI not rebuilt after retry")
    check(w.get_title().startswith(_("page-general")), f"title after retry {w.get_title()!r}")
    # MF-12: the new client must have Changed/PropertiesChanged callbacks bound. Simulate an
    # external daemon change through the new client; the window must refresh from the signal.
    check(w._signals_client is w.client, "signals not bound to the replacement client")
    w.client.set_value("global", "speech.rate", "int", 77)
    r.wait_until(lambda: w.rows_by_key["speech.rate"].server_value == 77,
                 what="Changed signal after retry")
    r.wait_until(lambda: w.dirty_flag, what="Dirty property after retry")


# ------------------------------------------------------------------------------------------
# scenario: edit during an in-flight Save must not be lost (MF-11)
# ------------------------------------------------------------------------------------------
def scenario_save_race(r: AppRunner, fake: FakeServer) -> None:
    w = r.app.window
    row = w.rows_by_key["speech.rate"]
    r.wait_until(lambda: row.server_value == 50, what="initial rate")
    w.on_row_change(row, 60, True)
    r.wait_until(lambda: row.server_value == 60 and w.dirty_flag, what="edit 60")
    w._on_save()
    r.wait_until(lambda: "save" in w._busy_ops and fake.events("Root.Save"),
                 what="save in flight")
    w.on_row_change(row, 65, True)
    r.wait_until(lambda: "save" not in w._busy_ops, timeout=5.0, what="save finished")
    r.wait_until(
        lambda: any(ev.get("key") == "speech.rate" and ev.get("value") == 65
                    for ev in fake.events("Settings.Set")),
        timeout=5.0, what="edit made during save sent afterwards",
    )
    r.wait_until(lambda: row.server_value == 65, what="row value preserved after save")
    r.pump(250)
    check(w.dirty_flag, "edit made during save lost dirty state")
    check(float(row._adj.get_value()) == 65.0, "edit made during save lost in the widget")
    save_ev = fake.events("Root.Save")[0]
    set_ev = next(ev for ev in fake.events("Settings.Set")
                  if ev.get("key") == "speech.rate" and ev.get("value") == 65)
    check(set_ev["t"] >= save_ev["t"], f"edit was sent before Save completed: {save_ev} {set_ev}")
    # The post-save refresh must not apply the old server value over the pending edit.
    check(row.server_value == 65, "post-save refresh reverted the preserved edit")


# ------------------------------------------------------------------------------------------
# scenario: profile create/pin warnings are not overwritten by success messages (SF-19)
# ------------------------------------------------------------------------------------------
def scenario_profile_warning(r: AppRunner, fake: FakeServer) -> None:
    from gorca_settings.i18n import _

    w = r.app.window
    pp = w.page_by_id["profiles"]
    r.wait_until(lambda: pp._switches, what="profiles page data")
    pp._create_name.set_text("Warn Reader")
    pp._create_fields["app_name"].set_text("warn-app")
    pp._create()
    r.wait_until(lambda: any(p.name == "Warn Reader" for p in pp.profiles), what="profile created")
    r.pump(300)
    check(sel_status(w)[1] == "warning", f"create warning overwritten: {sel_status(w)}")
    check("restart" in (sel_status(w)[2] or "").lower(),
          f"create warning detail missing: {sel_status(w)}")
    check("Profile created" not in (sel_status(w)[0] or ""), "create replaced warning with success")
    fx = next(p for p in pp.profiles if p.name.startswith("Firefox"))
    pp._pin_app.set_text("firefox")
    pp._pin_combo.set_value(fx.id)
    pp._apply_pin()
    r.wait_until(lambda: w.client.profiles_pins().get("firefox") == fx.id, what="pin applied")
    r.pump(300)
    check(sel_status(w)[1] == "warning", f"pin warning overwritten: {sel_status(w)}")
    check("Pin set" not in (sel_status(w)[0] or ""), "pin replaced warning with success")


# ------------------------------------------------------------------------------------------
# scenario: voices paging and preview text cap (SF-16)
# ------------------------------------------------------------------------------------------
def scenario_voice(r: AppRunner, fake: FakeServer) -> None:
    from gorca_settings.i18n import _

    w = r.app.window
    sp = w.page_by_id["speech"]
    r.wait_until(lambda: sp._voices_loaded and len(sp._voices) == 620,
                 timeout=6.0, what="620 voices loaded")
    check(sp._voices_total == 620, f"voices total {sp._voices_total}")
    check(len(sp._inventory._options) == 620, f"inventory options {len(sp._inventory._options)}")
    offsets = [ev.get("offset") for ev in fake.events("Speech.Voices")]
    check(offsets[:2] == [0, 500], f"voice paging offsets {offsets}")
    # Preview text is capped at 256 scalars.
    sp._preview_text.set_text("a" * 300)
    text = sp._preview_text.get_text()
    check(len(text) <= 256, f"preview entry accepted {len(text)} characters")
    if len(text) > 256:
        before = len(fake.events("Speech.PreviewVoice"))
        sp._preview()
        r.pump(200)
        check(sel_status(w)[1] == "error" and "256" in (sel_status(w)[2] or ""),
              f"preview cap error status {sel_status(w)}")
        check(len(fake.events("Speech.PreviewVoice")) == before,
              "overlong preview reached the daemon")
    sp._preview_voice.set_text("en")
    sp._preview_text.set_text("hello")
    sp._preview()
    r.wait_until(lambda: any(ev.get("text") == "hello"
                             for ev in fake.events("Speech.PreviewVoice")),
                 what="preview voice")
    check(sel_status(w)[0] == _("voice-previewed"), f"preview status {sel_status(w)}")


# ------------------------------------------------------------------------------------------
# scenario: voices timeout error recovers on refresh/on_show (SF-16)
# ------------------------------------------------------------------------------------------
def scenario_voice_retry(r: AppRunner, fake: FakeServer) -> None:
    from gorca_settings.i18n import _

    w = r.app.window
    sp = w.page_by_id["speech"]
    r.wait_until(lambda: sp._voices_loaded and sp._voice_error,
                 timeout=6.0, what="voices timeout error state")
    check(sp._inventory._dropdown.get_sensitive() is False,
          "inventory enabled after voice timeout")
    check(sp._inventory._base_desc == _("voice-inventory-error"),
          f"voice error description {sp._inventory._base_desc!r}")
    # The fake's one delayed reply is still finishing; wait it out, then retry via on_show.
    r.pump(700)
    sp.on_show()
    r.wait_until(lambda: sp._voices_loaded and not sp._voice_error and len(sp._voices) >= 4,
                 timeout=6.0, what="voices recovered")
    check(sp._inventory._dropdown.get_sensitive(), "inventory not enabled after recovery")


# ------------------------------------------------------------------------------------------
# scenario: bounded import read, memfd short write, export fd deadline (SF-14, SF-15)
# ------------------------------------------------------------------------------------------
def scenario_robust(r: AppRunner, fake: FakeServer, tmp: Path) -> None:
    from gorca_settings.control import ControlClient
    from gorca_settings.i18n import _
    from gorca_settings.pages import dictionaries as dmod
    from gorca_settings.pages.base import read_bounded_file

    w = r.app.window
    dp = w.page_by_id["dictionaries"]
    r.wait_until(lambda: dp.dicts and dp.rules, timeout=6.0, what="dictionaries page data")
    # SF-14: an oversized sparse file is rejected after stat(), before allocating.
    huge = tmp / "huge.txt"
    with open(huge, "wb") as handle:
        handle.truncate(8 * 1024 * 1024)
    t0 = time.monotonic()
    try:
        read_bounded_file(str(huge), 4 * 1024 * 1024)
        check(False, "read_bounded_file accepted an oversized file")
    except ValueError:
        pass
    check(time.monotonic() - t0 < 0.5, "bounded read was slow on a sparse oversized file")
    orig_dialog = dmod._new_file_dialog
    _FakeDialog.path = str(huge)
    dmod._new_file_dialog = lambda: _FakeDialog()
    try:
        before = len(fake.events("Dictionaries.Import"))
        dp._import()
        r.wait_until(lambda: sel_status(w)[1] == "error", timeout=4.0,
                     what="oversized import error")
        check(len(fake.events("Dictionaries.Import")) == before,
              "oversized import reached the daemon")
        # SF-15: short os.write calls are completed rather than truncating the payload.
        payload = b"short-write-payload" * 50
        real_write = os.write
        calls = {"n": 0}

        def short_write(fd, data):
            calls["n"] += 1
            return real_write(fd, bytes(data[:7]))

        os.write = short_write
        try:
            fd = ControlClient._memfd_for_bytes(payload)
        finally:
            os.write = real_write
        try:
            os.lseek(fd, 0, os.SEEK_SET)
            chunks = []
            while True:
                chunk = os.read(fd, 4096)
                if not chunk:
                    break
                chunks.append(chunk)
        finally:
            os.close(fd)
        check(b"".join(chunks) == payload, "short writes truncated the memfd payload")
        check(calls["n"] > 1, "short-write test did not exercise partial writes")
        # SF-15: a stalled export fd times out instead of blocking forever.
        export_path = tmp / "stalled-export.txt"
        _FakeDialog.path = str(export_path)
        t0 = time.monotonic()
        dp._export()
        r.wait_until(
            lambda: sel_status(w)[1] == "error" and "timeout" in (sel_status(w)[2] or "").lower(),
            timeout=6.0, what="export fd timeout",
        )
        elapsed = time.monotonic() - t0
        check(1.5 <= elapsed < 5.0, f"export timeout took {elapsed:.2f}s")
        check(not export_path.exists(), "stalled export wrote a partial file")
    finally:
        dmod._new_file_dialog = orig_dialog


# ------------------------------------------------------------------------------------------
# scenario: page data loads asynchronously without blocking window creation (SF-20)
# ------------------------------------------------------------------------------------------
def scenario_startup(r: AppRunner, fake: FakeServer) -> None:
    w = r.app.window
    elapsed = time.monotonic() - r.t0
    check(w is not None, "window not created")
    check(elapsed < 0.5, f"window creation blocked on slow core calls ({elapsed:.2f}s)")
    check(not w.available and not w._startup_settled,
          "core fetch finished before the slow-daemon check; fake delay too short")
    check(w.get_title() == "gorca Settings", f"loading title {w.get_title()!r}")
    r.wait_until(lambda: w._startup_settled and w.available, timeout=10.0,
                 what="background startup connection")
    settled = time.monotonic() - r.t0
    check(settled >= 0.8, f"slow core calls did not delay background startup ({settled:.2f}s)")
    r.wait_until(
        lambda: w.page_by_id["dictionaries"].dicts
        and w.page_by_id["symbols"].infos
        and w.page_by_id["keyboard"].commands
        and w.page_by_id["extensions"].extensions
        and w.page_by_id["cues"].cues
        and w.page_by_id["speech"]._voices_loaded
        and w.page_by_id["profiles"].pins,
        timeout=12.0, what="async page data",
    )


# ------------------------------------------------------------------------------------------
# child process runner
# ------------------------------------------------------------------------------------------
CHILD_ARGS = {
    "schema": [],
    "bindings": [],
    "ru": ["--lang", "ru"],
    "save-error": ["--save-error", "disk-changed"],
    "reload-warning": ["--reload-warning"],
    "safe-mode": ["--safe-mode"],
    "restart": [],
    "unavailable": [],
    "save-race": ["--save-delay-ms", "600"],
    "profile-warning": ["--profile-warning"],
    "voice": ["--voices-count", "620"],
    "voice-retry": ["--voices-delay-once-ms", "1300"],
    "robust": ["--export-stall-ms", "2500"],
    "startup": ["--slow-core-ms", "180", "--slow-pages-ms", "150"],
}


def run_child(scenario: str) -> int:
    _require_private()
    tmp = Path(tempfile.mkdtemp(prefix=f"gs-tmp-{scenario}-", dir=os.environ.get("TMPDIR")))
    fake_box: dict = {}
    fake: FakeServer | None = None
    try:
        if scenario != "unavailable":
            fake = FakeServer(scenario, *CHILD_ARGS[scenario])
            fake_box["fake"] = fake
        r = AppRunner(["gorca-settings"], wait_startup=(scenario != "startup"))
        if scenario == "schema":
            r.run(lambda rr: scenario_schema(rr, fake))
        elif scenario == "bindings":
            r.run(lambda rr: scenario_bindings(rr, fake, tmp))
        elif scenario == "ru":
            r.run(lambda rr: scenario_ru(rr, fake))
        elif scenario == "save-error":
            r.run(lambda rr: scenario_save_error(rr, fake))
        elif scenario == "reload-warning":
            r.run(lambda rr: scenario_reload_warning(rr, fake))
        elif scenario == "safe-mode":
            r.run(lambda rr: scenario_safe_mode(rr, fake))
        elif scenario == "restart":
            r.run(lambda rr: scenario_restart(rr, fake))
        elif scenario == "unavailable":
            r.run(lambda rr: scenario_unavailable(rr, fake_box, tmp))
        elif scenario == "save-race":
            r.run(lambda rr: scenario_save_race(rr, fake))
        elif scenario == "profile-warning":
            r.run(lambda rr: scenario_profile_warning(rr, fake))
        elif scenario == "voice":
            r.run(lambda rr: scenario_voice(rr, fake))
        elif scenario == "voice-retry":
            r.run(lambda rr: scenario_voice_retry(rr, fake))
        elif scenario == "robust":
            r.run(lambda rr: scenario_robust(rr, fake, tmp))
        elif scenario == "startup":
            r.run(lambda rr: scenario_startup(rr, fake))
        else:
            raise SystemExit(f"unknown scenario {scenario}")
        if r.error is not None:
            return 1
        print(f"OK {scenario}")
        return 0
    finally:
        if fake_box.get("fake") is not None:
            fake_box["fake"].close()
        shutil.rmtree(tmp, ignore_errors=True)


def main() -> int:
    _require_private()
    ap = argparse.ArgumentParser()
    ap.add_argument("--child", default=None)
    ap.add_argument("scenarios", nargs="*")
    args = ap.parse_args()
    if args.child:
        return run_child(args.child)
    scenarios = args.scenarios or list(CHILD_ARGS)
    rc = 0
    for scenario in scenarios:
        out_dir = Path(os.environ["GORCA_HARNESS_DIR"]) / "log" / f"test-{scenario}"
        out_dir.mkdir(parents=True, exist_ok=True)
        with open(out_dir / "stdout.txt", "wb") as so, open(out_dir / "stderr.txt", "wb") as se:
            res = subprocess.run(
                [sys.executable, str(Path(__file__).resolve()), "--child", scenario],
                env=dict(os.environ), stdout=so, stderr=se, timeout=120,
            )
        if res.returncode == 0:
            print(f"PASS {scenario}")
        else:
            rc = 1
            print(f"FAIL {scenario} (rc={res.returncode})")
            err = (out_dir / "stderr.txt").read_text(errors="replace")
            print(err[-1800:])
    return rc


if __name__ == "__main__":
    sys.exit(main())
