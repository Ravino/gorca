#!/usr/bin/python3
"""Keyboard-only walk through gorca-settings using the private Mutter RemoteDesktop.

    tools/private-session.sh --unsafe -- /usr/bin/python3 apps/gorca-settings/tests/keyboard_walk.py [walk|save-error|unavailable]

Run one scenario per private session (the default is `walk`). Drives the real application with virtual key events only (no widget method calls, no pointer
beyond focusing the window titlebar) and verifies focus order, sidebar navigation, search,
toggles, sliders/spin boxes, drop-downs, expanders, text entry, save/revert, dialogs, the target
selector, the menu popover, and the unavailable/error paths through AT-SPI and the fake server's
log.
"""

from __future__ import annotations

import argparse
import os
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import session_helpers as H  # noqa: E402

import gi  # noqa: E402

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi  # noqa: E402

sys.path.insert(0, str(H.APP_ROOT))
from gorca_settings.i18n import _, set_language  # noqa: E402

ALT_DIGIT = {1: 2, 2: 3, 3: 4, 4: 5, 5: 6, 6: 7, 7: 8, 8: 9, 9: 10}


def check(cond: bool, msg: str) -> None:
    if not cond:
        raise AssertionError(msg)


def focused(frame):
    nodes = H.focused_nodes(frame)
    if not nodes:
        return None
    return nodes[0]


def wait_focus(frame, pred, what: str, timeout: float = 4.0):
    end = time.monotonic() + timeout
    last = None
    while time.monotonic() < end:
        f = focused(frame)
        last = (f.role, f.name) if f else None
        if f is not None and pred(f):
            return f
        time.sleep(0.06)
    raise AssertionError(f"focus never matched {what}; last={last!r}")


def focus_search(desk: H.Desktop, frame):
    desk.tap(H.KEY_CTRL, 33, gap=0.05)  # Ctrl+F
    time.sleep(0.4)
    # clear a stray accelerator letter or any existing query, keeping the search entry focused
    desk.tap(H.KEY_CTRL, H.KEY_A, gap=0.05)
    time.sleep(0.2)
    desk.tap(H.KEY_BACKSPACE, gap=0.05)
    time.sleep(0.5)
    return wait_focus(frame, lambda f: f.name == _("search-label"), "search entry")


def focus_sidebar(desk: H.Desktop, frame):
    focus_search(desk, frame)
    time.sleep(0.2)
    desk.tap(H.KEY_TAB, gap=0.05)
    time.sleep(0.25)
    wait_focus(frame, lambda f: f.name == _("menu"), "menu button")
    desk.tap(H.KEY_TAB, gap=0.04)
    return wait_focus(frame, lambda f: f.role == "list item" and f.name != _("menu"),
                      "sidebar page row")


def focus_page_start(desk: H.Desktop, frame):
    row = focus_sidebar(desk, frame)
    time.sleep(0.2)
    desk.tap(H.KEY_TAB, gap=0.04)
    time.sleep(0.25)
    f = wait_focus(frame, lambda x: x.role != "list item" or x.name != row.name,
                   "page content focus")
    if f.role == "list item":
        raise AssertionError(f"Tab from sidebar stayed in a list item: {f.name!r}")
    return f


def goto_alt(desk: H.Desktop, frame, num: int, title: str) -> None:
    desk.tap(H.KEY_ALT, ALT_DIGIT[num], gap=0.05)
    time.sleep(0.35)
    H.wait_until(lambda: H.frame_title(frame).startswith(title + " — "), timeout=3.0,
                 what=f"page {title}")


def goto_next(desk: H.Desktop, frame, title: str) -> None:
    old = H.frame_title(frame)
    desk.tap(H.KEY_CTRL, H.KEY_PAGE_DOWN, gap=0.05)
    H.wait_title_change(frame, old, timeout=3.0)
    time.sleep(0.3)
    H.wait_until(lambda: H.frame_title(frame).startswith(title + " — "), timeout=2.0,
                 what=f"page {title}")


def tab_until(desk: H.Desktop, frame, pred, what: str, limit: int = 40):
    seen = []
    for _i in range(limit):
        f = focused(frame)
        if f is not None:
            if pred(f):
                return f
            if (f.role, f.name) not in seen:
                seen.append((f.role, f.name))
        desk.tap(H.KEY_TAB, gap=0.035)
        time.sleep(0.16)
    raise AssertionError(f"Tab never reached {what}; seen={seen}")


def ensure_focus_window(desk: H.Desktop, frame, appname: str) -> None:
    if H.focused_nodes(frame):
        return
    desk.tap(H.KEY_TAB, gap=0.05)
    time.sleep(0.5)
    if not H.focused_nodes(frame):
        desk.focus_app_window(appname)
        time.sleep(0.7)
        desk.tap(H.KEY_TAB, gap=0.05)
        time.sleep(0.5)
    H.wait_until(lambda: bool(H.focused_nodes(frame)), timeout=3.0,
                 what="keyboard focus inside the window")


def node_by(frame, pred, what: str, timeout: float = 4.0) -> H.A11yNode:
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        for n in H.walk(frame):
            if pred(n):
                return n
        time.sleep(0.1)
    raise AssertionError(f"no accessible node for {what}")


def status_text(frame) -> str:
    n = node_by(frame, lambda x: x.role == "button" and _("status-help") in x.desc,
                "status button")
    return n.name


def wait_status(frame, contains: str, timeout: float = 5.0) -> None:
    H.wait_until(lambda: contains in status_text(frame), timeout=timeout,
                 what=f"status containing {contains!r}")


def find_dialogs(app_name: str) -> list[H.A11yNode]:
    desktop = Atspi.get_desktop(0)
    for i in range(desktop.get_child_count()):
        a = desktop.get_child_at_index(i)
        if a is None or "gorca" not in (a.get_name() or "").lower():
            continue
        for c in H.children(a):
            try:
                if c.get_role_name() != "frame":
                    continue
            except Exception:
                continue
            return [n for n in H.walk(c) if n.role in ("alert", "dialog")]
    return []


def fake_has(fake: H.FakeServer, method: str, timeout: float = 4.0, **match) -> dict:
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        for ev in fake.events(method):
            if all(ev.get(k) == v for k, v in match.items()):
                return ev
        time.sleep(0.08)
    raise AssertionError(f"fake never logged {method} {match}; last={fake.events(method)[-5:]}")


def scenario_walk(d: Path) -> None:
    set_language("en")
    fake = H.start_fake(d, "--lang", "en")
    app, out, err = H.start_app(d)
    try:
        frame = H.wait_for_frame("gorca Settings", connected=True)
        if frame is None:
            raise AssertionError("window did not appear")
        desk = H.Desktop()
        if not desk.focus_app_window("gorca Settings"):
            raise AssertionError("could not focus window")
        time.sleep(0.5)
        ensure_focus_window(desk, frame, "gorca Settings")

        # 1. focus order: search -> menu -> sidebar -> page content
        search = focus_search(desk, frame)
        check(search.role in ("entry", "search", "text"), f"search role {search.role}")
        check(search.desc == _("search-help"), f"search desc {search.desc!r}")
        time.sleep(0.25)
        desk.tap(H.KEY_TAB, gap=0.05)
        time.sleep(0.25)
        menu = wait_focus(frame, lambda f: f.name == _("menu"), "menu")
        check(menu.role == "toggle button", f"menu role {menu.role}")
        desk.tap(H.KEY_TAB, gap=0.04)
        row = wait_focus(frame, lambda f: f.role == "list item" and f.name == "General",
                         "sidebar General row")
        check(_("page-open-description", page="General") == row.desc, f"sidebar desc {row.desc!r}")
        desk.tap(H.KEY_TAB, gap=0.04)
        first = wait_focus(frame, lambda f: f.role == "button" and f.name == "Restart gorca",
                           "General page content")
        check(first.desc, "Restart button without description")

        # 2. sidebar arrow keys switch pages and the sidebar is one Tab stop
        focus_sidebar(desk, frame)
        desk.tap(H.KEY_DOWN, gap=0.04)
        time.sleep(0.35)
        H.wait_until(lambda: H.frame_title(frame).startswith("Speech — "), timeout=3.0,
                     what="sidebar Down -> Speech")
        desk.tap(H.KEY_UP, gap=0.04)
        time.sleep(0.35)
        H.wait_until(lambda: H.frame_title(frame).startswith("General — "), timeout=3.0,
                     what="sidebar Up -> General")
        desk.tap(H.KEY_DOWN, gap=0.04)
        time.sleep(0.3)
        desk.tap(H.KEY_DOWN, gap=0.04)
        time.sleep(0.35)
        H.wait_until(lambda: H.frame_title(frame).startswith("Echo and Editing — "), timeout=3.0,
                     what="sidebar Down x2 -> Echo")
        # Tab leaves the sidebar into page content, Shift+Tab comes back to the sidebar
        desk.tap(H.KEY_TAB, gap=0.04)
        time.sleep(0.25)
        page_focus = wait_focus(frame, lambda f: f.role != "list item", "page content after sidebar")
        check(page_focus.desc, f"page focus {page_focus.name!r} has no description")
        desk.tap(H.KEY_SHIFT, H.KEY_TAB, gap=0.04)
        time.sleep(0.25)
        wait_focus(frame, lambda f: f.role == "list item" and f.name == "Echo and Editing",
                   "Shift+Tab back to sidebar")

        # 3. switches on Echo: Space toggles, dirty status, Ctrl+S saves, Ctrl+Z reverts
        f = focus_page_start(desk, frame)
        if f.name != "Speak typed words":
            f = tab_until(desk, frame, lambda x: x.name == "Speak typed words", "Speak typed words")
        check(f.role in ("switch", "check box"), f"typed words role {f.role}")
        check("checked" not in f.states, "Speak typed words should start off")
        desk.tap(H.KEY_SPACE, gap=0.05)
        time.sleep(0.5)
        fake_has(fake, "Settings.Set", key="echo.typed_words", value=True)
        wait_status(frame, _("status-unsaved"), timeout=4.0)
        # Save button becomes sensitive
        save_btn = node_by(frame, lambda x: x.role == "button" and x.name == _("save"), "Save button")
        check("sensitive" in save_btn.states, "Save button not sensitive after edit")
        desk.tap(H.KEY_CTRL, 31, gap=0.04)  # Ctrl+S
        fake_has(fake, "Root.Save")
        wait_status(frame, _("status-saved"), timeout=5.0)
        save_btn = node_by(frame, lambda x: x.role == "button" and x.name == _("save"), "Save button")
        check("sensitive" not in save_btn.states, "Save button still sensitive after save")
        # toggle back and revert
        desk.tap(H.KEY_SPACE, gap=0.05)
        time.sleep(0.4)
        fake_has(fake, "Settings.Set", key="echo.typed_words", value=False)
        wait_status(frame, _("status-unsaved"))
        desk.tap(H.KEY_CTRL, 44, gap=0.04)  # Ctrl+Z
        fake_has(fake, "Root.Revert")
        wait_status(frame, _("status-reverted"), timeout=5.0)

        # 4. sliders/spin boxes on Speech with arrow keys
        goto_alt(desk, frame, 2, "Speech")
        f = focus_page_start(desk, frame)
        f = tab_until(desk, frame, lambda x: "Speech rate" in x.name and x.role in
                      ("slider", "spin button"), "Speech rate control")
        check(f.role == "slider", f"first Speech rate control is {f.role}")
        desk.tap(H.KEY_RIGHT, gap=0.05)
        time.sleep(0.4)
        fake_has(fake, "Settings.Set", key="speech.rate", value=51)
        desk.tap(H.KEY_TAB, gap=0.04)
        time.sleep(0.25)
        spin = wait_focus(frame, lambda x: x.role == "spin button" and "Speech rate" in x.name,
                          "Speech rate spin box")
        desk.tap(H.KEY_UP, gap=0.05)
        time.sleep(0.4)
        fake_has(fake, "Settings.Set", key="speech.rate", value=52)
        wait_status(frame, _("status-unsaved"))
        desk.tap(H.KEY_CTRL, 44, gap=0.04)  # revert
        wait_status(frame, _("status-reverted"), timeout=5.0)

        # 5. drop-down keyboard operation (speech backend on General)
        goto_alt(desk, frame, 1, "General")
        focus_page_start(desk, frame)
        combo = tab_until(desk, frame, lambda x: x.role == "toggle button"
                          and "Speech server used" in x.desc, "Speech backend dropdown")
        check(combo.name == "Automatic", f"backend initial name {combo.name!r}")
        desk.tap(H.KEY_SPACE, gap=0.05)
        pop = wait_focus(frame, lambda x: x.role == "list item" and x.name == "Automatic",
                         "backend popup first option")
        check(pop.desc, "device dropdown popup option has no description")
        desk.tap(H.KEY_DOWN, gap=0.05)
        time.sleep(0.25)
        wait_focus(frame, lambda x: x.role == "list item" and "Speech Dispatcher" in x.name,
                   "backend popup second option")
        desk.tap(H.KEY_ENTER, gap=0.05)
        time.sleep(0.5)
        fake_has(fake, "Settings.Set", key="speech.backend", value="ssip")
        combo = node_by(frame, lambda x: x.role == "toggle button"
                        and "Speech server used" in x.desc, "backend dropdown after select")
        check(combo.name in ("Speech Dispatcher (SSIP)", "ssip"), f"backend name {combo.name!r}")
        # dropdown opens and Escape closes without changing
        desk.tap(H.KEY_SPACE, gap=0.05)  # reopen on focused dropdown
        time.sleep(0.25)
        desk.tap(H.KEY_ESC, gap=0.05)
        time.sleep(0.25)
        desk.tap(H.KEY_CTRL, 44, gap=0.04)
        wait_status(frame, _("status-reverted"), timeout=5.0)
        fake_has(fake, "Root.Revert")

        # 6. expander row and its switches
        focus_page_start(desk, frame)
        exp = tab_until(desk, frame, lambda x: x.name == "Extra flags" and x.role == "list item",
                        "Extra flags expander")
        desk.tap(H.KEY_SPACE, gap=0.05)
        time.sleep(0.35)
        # expanded state should now be reported on the row or a descendant
        expanded = False
        for n in H.walk(exp.acc):
            if "expanded" in n.states:
                expanded = True
                break
        check(expanded, "Extra flags did not expand with Space")
        desk.tap(H.KEY_TAB, gap=0.04)
        time.sleep(0.25)
        alpha = wait_focus(frame, lambda x: x.role in ("switch", "check box")
                           and "Extra flags" in x.name and "alpha" in x.name,
                           "alpha switch in expander")
        check(alpha.role in ("switch", "check box"), f"alpha role {alpha.role}")
        check("checked" in alpha.states, "alpha should start true")
        desk.tap(H.KEY_SPACE, gap=0.05)
        time.sleep(0.45)
        ev = fake_has(fake, "Settings.Set", key="general.extra_map")
        check("alpha" in str(ev.get("value")), f"extra_map value {ev.get('value')!r}")
        desk.tap(H.KEY_CTRL, 44, gap=0.04)
        wait_status(frame, _("status-reverted"), timeout=5.0)

        # 7. search typing + Enter jump + spin box adjustment
        focus_search(desk, frame)
        H.type_text(desk, "settle")
        time.sleep(0.5)
        H.wait_until(lambda: H.frame_title(frame).startswith("Terminal — "), timeout=3.0,
                     what="search switches to Terminal")
        desk.tap(H.KEY_ENTER, gap=0.05)
        time.sleep(0.35)
        settle = wait_focus(frame, lambda x: x.role == "spin button"
                            and "Terminal settle time" in x.name, "first search match")
        check("sensitive" in settle.states, "matched row not sensitive")
        desk.tap(H.KEY_UP, gap=0.05)
        time.sleep(0.4)
        fake_has(fake, "Settings.Set", key="terminal.settle_ms", value=40)
        desk.tap(H.KEY_CTRL, 44, gap=0.04)
        wait_status(frame, _("status-reverted"), timeout=5.0)
        # clear search with Escape while focused
        focus_search(desk, frame)
        H.type_text(desk, "settle")
        time.sleep(0.4)
        desk.tap(H.KEY_ESC, gap=0.05)
        time.sleep(0.4)
        H.wait_until(lambda: H.frame_title(frame).startswith("Terminal — "), timeout=2.0,
                     what="Terminal still current after clearing search")
        # sidebar rows all visible again: search for something that yields no match and check status
        focus_search(desk, frame)
        H.type_text(desk, "zzzz")
        time.sleep(0.5)
        wait_status(frame, _("search-no-results"), timeout=4.0)
        focus_search(desk, frame)  # clear
        time.sleep(0.3)

        # 8. text entry via keyboard in a schema row (Terminal secret prompt pattern)
        focus_search(desk, frame)
        H.type_text(desk, "secret")
        time.sleep(0.5)
        H.wait_until(lambda: H.frame_title(frame).startswith("Terminal — "), timeout=3.0,
                     what="search secret -> Terminal")
        desk.tap(H.KEY_ENTER, gap=0.05)
        time.sleep(0.35)
        wait_focus(frame, lambda x: x.role in ("entry", "text")
                   and "secret" in x.name.lower() or "secret" in (x.desc or "").lower(),
                   "secret prompt entry")
        H.type_text(desk, "abc")
        time.sleep(0.5)
        fake_has(fake, "Settings.Set", key="terminal.secret_regex", value="abc")
        desk.tap(H.KEY_CTRL, 44, gap=0.04)
        wait_status(frame, _("status-reverted"), timeout=5.0)
        focus_search(desk, frame)

        # 8b. Profiles page: Space toggles a profile switch and keyboard focus stays on it
        goto_alt(desk, frame, 6, "Profiles")
        f = focus_page_start(desk, frame)
        if f.name != "Firefox, enabled":
            f = tab_until(desk, frame, lambda x: x.name == "Firefox, enabled",
                          "Firefox profile switch")
        check(f.role in ("switch", "check box"), f"profile switch role {f.role}")
        check("checked" in f.states, "Firefox profile should start enabled")
        desk.tap(H.KEY_SPACE, gap=0.05)
        fake_has(fake, "Profiles.SetEnabled", id="firefox-1a2b3c4d", on=False)
        H.wait_until(lambda: focused(frame) is not None
                     and focused(frame).name == "Firefox, enabled"
                     and "checked" not in focused(frame).states,
                     timeout=5.0, what="profile toggle off keeps focus")
        desk.tap(H.KEY_SPACE, gap=0.05)
        fake_has(fake, "Profiles.SetEnabled", id="firefox-1a2b3c4d", on=True)
        H.wait_until(lambda: focused(frame) is not None
                     and focused(frame).name == "Firefox, enabled"
                     and "checked" in focused(frame).states,
                     timeout=5.0, what="profile toggle on keeps focus")
        desk.tap(H.KEY_CTRL, 31, gap=0.04)  # Ctrl+S saves the profile toggle cleanly
        fake_has(fake, "Root.Save")
        wait_status(frame, _("status-saved"), timeout=5.0)
        focus_search(desk, frame)

        # 8c. Cues page: each Play button has a unique cue-specific name and plays its cue
        goto_alt(desk, frame, 9, "Sounds and Cues")
        focus_page_start(desk, frame)
        cue_labels = ("Lock on", "Error", "Mode change")
        expected_play = sorted(_("cue-play-name", label=label) for label in cue_labels)
        play_buttons = [n for n in H.walk(frame)
                        if n.role == "button" and n.name.startswith(_("cue-play-name", label=""))]
        got_play = sorted(n.name for n in play_buttons)
        check(got_play == expected_play, f"cue Play names {got_play!r} != {expected_play!r}")
        check(len(set(got_play)) == len(got_play), f"duplicate cue Play names {got_play!r}")
        for n in play_buttons:
            check(n.desc.strip(), f"cue Play button {n.name!r} has no description")
        btn = tab_until(desk, frame, lambda x: x.role == "button"
                        and x.name == _("cue-play-name", label="Lock on"),
                        "first cue Play button")
        check("sensitive" in btn.states, "cue Play button is not sensitive")
        desk.tap(H.KEY_SPACE, gap=0.05)
        fake_has(fake, "Speech.PlayCue", id="lock-on")
        wait_status(frame, _("cue-played"), timeout=4.0)
        focus_search(desk, frame)

        # 9. target selector by keyboard: Global -> Profile: Firefox -> back
        desk.tap(H.KEY_SHIFT, H.KEY_TAB, gap=0.04)  # from search back to target dropdown
        time.sleep(0.25)
        target = wait_focus(frame, lambda x: x.name.startswith("Global") and
                            x.desc == _("target-description"), "target selector")
        check(target.role == "toggle button", f"target role {target.role}")
        desk.tap(H.KEY_SPACE, gap=0.05)
        pop = wait_focus(frame, lambda x: x.role == "list item"
                         and x.name == "Global (all applications)", "target popup first option")
        check(pop.desc, "target popup option has no description")
        desk.tap(H.KEY_DOWN, gap=0.05)
        time.sleep(0.25)
        wait_focus(frame, lambda x: x.role == "list item" and "Firefox" in x.name,
                   "target popup profile option")
        desk.tap(H.KEY_ENTER, gap=0.05)
        time.sleep(0.5)
        target = node_by(frame, lambda x: x.role == "toggle button"
                         and x.desc == _("target-description"), "target dropdown")
        check("Firefox" in target.name, f"target name after select {target.name!r}")
        goto_alt(desk, frame, 1, "General")
        # base key Interface language must be disabled with an explanation
        lang_btn = node_by(frame, lambda x: x.role == "toggle button"
                           and x.name == "English", "Interface language dropdown")
        check("sensitive" not in lang_btn.states, "base key still sensitive in profile")
        check(_("key-global-only") in lang_btn.desc, f"base key desc {lang_btn.desc!r}")
        # back to Global: Shift+Tab from search lands on the target dropdown
        focus_search(desk, frame)
        desk.tap(H.KEY_SHIFT, H.KEY_TAB, gap=0.04)
        wait_focus(frame, lambda x: x.desc == _("target-description"), "target again")
        desk.tap(H.KEY_SPACE, gap=0.05)
        opt = wait_focus(frame, lambda x: x.role == "list item"
                         and (x.name.startswith("Global") or "Firefox" in x.name),
                         "target popup option")
        check(opt.desc, "target popup option has no description")
        if "selected" not in opt.states or not opt.name.startswith("Global"):
            desk.tap(H.KEY_HOME, gap=0.05)
            time.sleep(0.25)
            wait_focus(frame, lambda x: x.role == "list item" and x.name.startswith("Global")
                       and "selected" in x.states, "target popup global option selected")
        desk.tap(H.KEY_ENTER, gap=0.05)
        time.sleep(0.5)
        target = node_by(frame, lambda x: x.role == "toggle button"
                         and x.desc == _("target-description"), "target dropdown global")
        check(target.name.startswith("Global"), f"target name back {target.name!r}")

        # 10. menu popover keyboard: open, Escape returns focus, open -> Diagnostics
        focus_search(desk, frame)
        desk.tap(H.KEY_TAB, gap=0.04)
        wait_focus(frame, lambda x: x.name == _("menu"), "menu button")
        desk.tap(H.KEY_SPACE, gap=0.05)
        time.sleep(0.35)
        diag_item = node_by(frame, lambda x: x.name == _("diagnostics-menu"), "Diagnostics menu item",
                            timeout=3.0)
        check(diag_item.role in ("button", "menu item", "list item"), f"menu item role {diag_item.role}")
        desk.tap(H.KEY_ESC, gap=0.05)
        time.sleep(0.3)
        wait_focus(frame, lambda x: x.name == _("menu"), "focus returned to menu after Escape")
        desk.tap(H.KEY_SPACE, gap=0.05)
        time.sleep(0.3)
        # navigate to Diagnostics in the popover: Down/Tab until focused item
        focus = tab_until(desk, frame, lambda x: x.name == _("diagnostics-menu"),
                          "Diagnostics item focus", limit=8)
        desk.tap(H.KEY_ENTER, gap=0.05)
        time.sleep(0.5)
        H.wait_until(lambda: H.frame_title(frame).startswith("Diagnostics — "), timeout=3.0,
                     what="menu -> Diagnostics")

        # 11. Diagnostics: save bundle, confirm dialog Escape + focus return, viewer, back via Ctrl+Page
        f = focus_page_start(desk, frame)
        bundle = tab_until(desk, frame, lambda x: x.role == "button"
                           and x.name == _("diag-save-bundle"), "Save diagnostics bundle")
        desk.tap(H.KEY_SPACE, gap=0.05)
        wait_status(frame, _("diag-bundle-path", path="").strip(), timeout=6.0)
        # Restart gorca opens the confirmation dialog
        restart = tab_until(desk, frame, lambda x: x.role == "button"
                            and x.name == _("diag-restart"), "Restart gorca button")
        desk.tap(H.KEY_SPACE, gap=0.05)
        time.sleep(0.4)
        H.wait_until(lambda: bool(find_dialogs(_("app-name"))), timeout=4.0,
                     what="restart confirmation dialog in AT-SPI")
        dialog_frame = find_dialogs(_("app-name"))[0]
        dnodes = H.walk(dialog_frame.acc)
        check(any(_("diag-restart-title") in n.name for n in dnodes) or
              any(_("diag-restart-title") in n.desc for n in dnodes),
              f"restart dialog title missing: {[n.name for n in dnodes][:20]}")
        for n in dnodes:
            if n.role == "button":
                check(n.name.strip(), "dialog button has no name")
                check(n.desc.strip(), f"dialog button {n.name!r} has no description")
        # focus is inside the dialog; Escape cancels and returns focus to Restart
        desk.tap(H.KEY_ESC, gap=0.05)
        time.sleep(0.5)
        H.wait_until(lambda: not find_dialogs(_("app-name")), timeout=3.0,
                     what="dialog closed with Escape")
        wait_focus(frame, lambda x: x.name == _("diag-restart"),
                   "focus returned to Restart after Escape")
        # go to the Speech Viewer with Ctrl+Page_Down and open it by keyboard
        goto_next(desk, frame, "Speech Viewer")
        f = focus_page_start(desk, frame)
        open_btn = tab_until(desk, frame, lambda x: x.role == "button"
                             and x.name == _("viewer-open"), "Open viewer button")
        desk.tap(H.KEY_SPACE, gap=0.05)
        wait_status(frame, _("viewer-open-status"), timeout=6.0)
        time.sleep(0.4)
        close_btn = tab_until(desk, frame, lambda x: x.role == "button"
                              and x.name == _("viewer-close"), "Close viewer button", limit=80)
        desk.tap(H.KEY_SPACE, gap=0.05)
        H.wait_until(lambda: _("viewer-closed-status") in status_text(frame)
                     or _("viewer-not-open") in status_text(frame), timeout=6.0,
                     what="viewer closed status")

        print("PASS keyboard-walk")
    finally:
        H.stop_process(app)
        fake.stop()
        for f in (out, err):
            try:
                f.close()
            except Exception:
                pass


def scenario_save_error(d: Path) -> None:
    set_language("en")
    fake = H.start_fake(d, "--lang", "en", "--save-error", "disk-changed")
    app, out, err = H.start_app(d)
    try:
        frame = H.wait_for_frame("gorca Settings", connected=True)
        desk = H.Desktop()
        if not desk.focus_app_window("gorca Settings"):
            raise AssertionError("could not focus window")
        time.sleep(0.5)
        ensure_focus_window(desk, frame, "gorca Settings")
        goto_alt(desk, frame, 3, "Echo and Editing")
        f = focus_page_start(desk, frame)
        if f.name != "Speak typed words":
            tab_until(desk, frame, lambda x: x.name == "Speak typed words", "Speak typed words")
        desk.tap(H.KEY_SPACE, gap=0.05)
        time.sleep(0.4)
        fake_has(fake, "Settings.Set", key="echo.typed_words", value=True)
        wait_status(frame, _("status-unsaved"))
        desk.tap(H.KEY_CTRL, 31, gap=0.04)  # Ctrl+S
        fake_has(fake, "Root.Save", error="disk-changed")
        H.wait_until(lambda: "Error:" in status_text(frame) and "changed on disk" in status_text(frame),
                     timeout=5.0, what="save error status")
        # focus must move to the status button on error
        st = wait_focus(frame, lambda x: x.role == "button" and _("status-help") in x.desc,
                        "status button focus on error")
        check("changed on disk" in st.name, f"error status name {st.name!r}")
        # status dialog opens by keyboard, Escape closes and returns focus to status
        desk.tap(H.KEY_SPACE, gap=0.05)
        H.wait_until(lambda: bool(find_dialogs(_("app-name"))), timeout=4.0,
                     what="status dialog in AT-SPI")
        dnodes = H.walk(find_dialogs(_("app-name"))[0].acc)
        check(any(_("status-dialog-title") in n.name for n in dnodes),
              f"status dialog title missing: {[n.name for n in dnodes][:20]}")
        for n in dnodes:
            if n.role == "button":
                check(n.name.strip() and n.desc.strip(),
                      f"status dialog button {n.name!r} missing name/description")
        desk.tap(H.KEY_ESC, gap=0.05)
        time.sleep(0.45)
        H.wait_until(lambda: not find_dialogs(_("app-name")), timeout=3.0,
                     what="status dialog closed")
        wait_focus(frame, lambda x: x.role == "button" and _("status-help") in x.desc,
                   "focus back on status after dialog close")
        # error remains dirty and Save remains sensitive
        save_btn = node_by(frame, lambda x: x.role == "button" and x.name == _("save"), "Save button")
        check("sensitive" in save_btn.states, "Save button disabled after failed save")
        print("PASS keyboard-walk-save-error")
    finally:
        H.stop_process(app)
        fake.stop()
        for f in (out, err):
            try:
                f.close()
            except Exception:
                pass


def scenario_unavailable(d: Path) -> None:
    set_language("en")
    app, out, err = H.start_app(d, tag="unavailable")
    fake = None
    try:
        frame = H.wait_for_frame(_("app-name"))
        check(frame is not None, "unavailable window did not appear")
        H.wait_until(
            lambda: any(n.role == "button" and n.name == _("retry") for n in H.walk(frame)),
            timeout=8.0, what="Retry button in the unavailable window",
        )
        desk = H.Desktop()
        if not desk.focus_app_window(_("app-name")):
            raise AssertionError("could not focus unavailable window")
        time.sleep(0.8)
        desk.tap(H.KEY_TAB, gap=0.05)
        time.sleep(0.4)
        f = wait_focus(frame, lambda x: x.role == "button" and x.name == _("retry"),
                       "Retry button focus")
        check(f.desc, "Retry button has no description")
        # Alt+F4 closes the window; the process exits 3 (daemon unavailable)
        desk.tap(H.KEY_ALT, H.KEY_F4, gap=0.1)
        end = time.monotonic() + 6.0
        while app.poll() is None and time.monotonic() < end:
            time.sleep(0.1)
        check(app.poll() is not None, "unavailable window did not close on Alt+F4")
        check(app.returncode == 3, f"unavailable exit code {app.returncode}, expected 3")
        print("PASS keyboard-walk-unavailable")
    finally:
        H.stop_process(app)
        if fake is not None:
            fake.stop()
        for f in (out, err):
            try:
                f.close()
            except Exception:
                pass


def run_child(scenario: str) -> int:
    H.require_private()
    d = H.log_dir(f"keyboard-{scenario}")
    if scenario == "walk":
        scenario_walk(d)
    elif scenario == "save-error":
        scenario_save_error(d)
    elif scenario == "unavailable":
        scenario_unavailable(d)
    else:
        raise SystemExit(f"unknown scenario {scenario}")
    return 0


def main() -> int:
    H.require_private()
    ap = argparse.ArgumentParser()
    ap.add_argument("--child", default=None)
    ap.add_argument("scenarios", nargs="*")
    args = ap.parse_args()
    if args.child:
        try:
            return run_child(args.child)
        except Exception:
            import traceback
            traceback.print_exc()
            return 1
    scenarios = args.scenarios or ["walk"]
    rc = 0
    for scenario in scenarios:
        d = H.log_dir(f"keyboard-{scenario}")
        with open(d / "runner.out", "wb") as so, open(d / "runner.err", "wb") as se:
            res = subprocess.run(
                [sys.executable, str(Path(__file__).resolve()), "--child", scenario],
                env=dict(os.environ), stdout=so, stderr=se, timeout=240,
            )
        out = (d / "runner.out").read_text(errors="replace")
        err = (d / "runner.err").read_text(errors="replace")
        if res.returncode == 0:
            for line in out.splitlines():
                if line.startswith("PASS"):
                    print(line)
        else:
            rc = 1
            print(f"FAIL keyboard-walk-{scenario} (rc={res.returncode})")
            if out.strip():
                print("stdout tail:\n" + out[-1200:])
            if err.strip():
                print("stderr tail:\n" + err[-2500:])
    return rc


if __name__ == "__main__":
    sys.exit(main())
