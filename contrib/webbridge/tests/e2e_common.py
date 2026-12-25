"""Shared end-to-end checks for the Web Bridge emulator matrix (Chromium + Firefox)."""

from __future__ import annotations

import http.server
import json
import os
import shutil
import socket
import sys
import tempfile
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
HOST_DIR = os.path.abspath(os.path.join(HERE, "..", "host"))
ROOT = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
EMULATOR_DIR = os.path.join(ROOT, "tests", "web", "telegram", "emulator")
sys.path.insert(0, HOST_DIR)

from gorca_webbridge_protocol import (  # noqa: E402
    CHROMIUM_EXT_ID,
    FIREFOX_EXT_ID,
    BridgeError,
    build_descriptor,
)
from gorca_webbridge_daemon import BridgeConfig, BridgeDaemon  # noqa: E402


def sandbox_assert() -> None:
    """Refuse to launch any browser outside tools/webbridge-sandbox.sh."""
    if os.environ.get("GORCA_WEBBRIDGE_SANDBOX") != "1":
        raise SystemExit("e2e tests must run under tools/webbridge-sandbox.sh")
    disp = os.environ.get("DISPLAY", "")
    if not disp.startswith(":") or disp in (":0", ":1"):
        raise SystemExit(f"unsafe DISPLAY={disp!r}")
    if os.environ.get("WAYLAND_DISPLAY"):
        raise SystemExit("WAYLAND_DISPLAY must be unset in the sandbox")
    xdg = os.environ.get("XDG_RUNTIME_DIR", "")
    root = os.environ.get("GORCA_WEBBRIDGE_SANDBOX_ROOT", "")
    if not root or not xdg.startswith(root + "/") or xdg.startswith("/run/user/"):
        raise SystemExit(f"unsafe XDG_RUNTIME_DIR={xdg!r}")
    dbus = os.environ.get("DBUS_SESSION_BUS_ADDRESS", "")
    if not dbus.startswith("unix:path=" + root + "/"):
        raise SystemExit(f"unsafe DBUS_SESSION_BUS_ADDRESS={dbus!r}")
    home = os.environ.get("HOME", "")
    if not home.startswith(root + "/"):
        raise SystemExit(f"unsafe HOME={home!r}")


class QuietHandler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, fmt, *args):  # noqa: A003
        pass


class LocalServer:
    def __init__(self, directory: str = EMULATOR_DIR):
        self.directory = directory
        self.httpd = None
        self.thread = None

    def start(self) -> int:
        handler = lambda *a, **kw: QuietHandler(*a, directory=self.directory, **kw)  # noqa: E731
        self.httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
        self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)
        self.thread.start()
        return self.httpd.server_address[1]

    def stop(self) -> None:
        if self.httpd:
            self.httpd.shutdown()
            self.httpd.server_close()


def start_daemon(tmp_root: str, enabled: bool = True) -> BridgeDaemon:
    sock = os.path.join(tmp_root, "wb.sock")
    d = BridgeDaemon(BridgeConfig(
        enabled=enabled,
        socket_path=sock,
        name_salt="e2e0123456789abcdef0123456789ab",
        peer_allow_same_uid=False,
        capture_frames=True,
        rate=1000.0,
        burst=1000,
    ))
    d.start()
    return d


def build_ext_test(out_dir: str) -> None:
    import subprocess
    build = os.path.join(ROOT, "contrib", "webbridge", "tools", "build_extension.py")
    subprocess.run([sys.executable, build, "--test", "--out", out_dir], check=True, capture_output=True)


def build_ext_prod(out_dir: str) -> None:
    import subprocess
    build = os.path.join(ROOT, "contrib", "webbridge", "tools", "build_extension.py")
    subprocess.run([sys.executable, build, "--out", out_dir], check=True, capture_output=True)


def write_chromium_manifest(user_data_dir: str, host_path: str) -> str:
    d = os.path.join(user_data_dir, "NativeMessagingHosts")
    os.makedirs(d, mode=0o700, exist_ok=True)
    p = os.path.join(d, "com.gorca.webbridge.json")
    with open(p, "w", encoding="utf-8") as f:
        json.dump({
            "name": "com.gorca.webbridge",
            "description": "gorca Web Bridge native host (test)",
            "path": host_path,
            "type": "stdio",
            "allowed_origins": [f"chrome-extension://{CHROMIUM_EXT_ID}/"],
        }, f)
    os.chmod(p, 0o600)
    return p


def write_firefox_manifest(home: str, host_path: str) -> str:
    d = os.path.join(home, ".mozilla", "native-messaging-hosts")
    os.makedirs(d, mode=0o700, exist_ok=True)
    p = os.path.join(d, "com.gorca.webbridge.json")
    with open(p, "w", encoding="utf-8") as f:
        json.dump({
            "name": "com.gorca.webbridge",
            "description": "gorca Web Bridge native host (test)",
            "path": host_path,
            "type": "stdio",
            "allowed_extensions": [FIREFOX_EXT_ID],
        }, f)
    os.chmod(p, 0o600)
    return p


def source_descriptor(adapter, selector: str, salt: str) -> dict:
    """Test-side doc-source mirror helper: builds a structural descriptor from the page."""
    expr = (
        "(() => { const el = document.querySelector(" + json.dumps(selector) + ");"
        " if (!el) return null;"
        " const anc = []; let p = el.parentElement;"
        " while (p && anc.length < 4) { anc.push({tag: p.tagName.toLowerCase(), id: p.id || '', classes: Array.from(p.classList)}); p = p.parentElement; }"
        " let sib = 0; if (el.parentElement) { for (const k of el.parentElement.children) { if (k === el) break; if (k.nodeType === 1) sib++; } }"
        " return {tag: el.tagName.toLowerCase(), id: el.id || '', classes: Array.from(el.classList),"
        " role: el.getAttribute('role') || '', ancestors: anc, sibling_index: sib,"
        " name: el.getAttribute('aria-label') || el.getAttribute('title') || ''}; })()"
    )
    info = adapter.eval_json(expr)
    if not info:
        raise AssertionError(f"no element for {selector}")
    return build_descriptor(
        info["tag"],
        id=info["id"],
        classes=info["classes"],
        role=info["role"],
        ancestors=info["ancestors"],
        sibling_index=info["sibling_index"],
        name=info["name"],
        salt=salt,
    )


def expect_error(code: str, fn) -> BridgeError:
    try:
        fn()
    except BridgeError as exc:
        if exc.code != code:
            raise AssertionError(f"expected BridgeError({code}), got {exc.code} ({exc.detail})") from None
        return exc
    raise AssertionError(f"expected BridgeError({code}), call succeeded")


class Reporter:
    def __init__(self, browser: str, path: str | None = None):
        self.browser = browser
        self.path = path
        self.results: list[dict] = []

    def pass_(self, name: str, detail: str = ""):
        self.results.append({"name": name, "ok": True, "detail": detail})
        print(f"PASS [{self.browser}] {name} {detail}".rstrip(), flush=True)

    def fail(self, name: str, detail: str):
        self.results.append({"name": name, "ok": False, "detail": detail})
        print(f"FAIL [{self.browser}] {name} {detail}".rstrip(), flush=True)

    def save(self, extra: dict | None = None):
        if not self.path:
            return
        os.makedirs(os.path.dirname(self.path), exist_ok=True)
        obj = {"browser": self.browser, "results": self.results, "summary": {
            "total": len(self.results), "passed": sum(1 for r in self.results if r["ok"]),
            "failed": sum(1 for r in self.results if not r["ok"]),
        }}
        if extra:
            obj.update(extra)
        with open(self.path, "w", encoding="utf-8") as f:
            json.dump(obj, f, indent=2)
            f.write("\n")


def activate_ok(daemon, origin, adapter, selector, intent, salt, expect_delivered=True):
    desc = source_descriptor(adapter, selector, salt)
    out = daemon.activate(origin, desc, intent)
    if expect_delivered and not out["dispatched"].get("delivered"):
        raise AssertionError(f"not delivered for {selector}")
    return out


def run_emulator_matrix(adapter, port: int, daemon: BridgeDaemon, report: Reporter) -> None:
    origin = f"http://127.0.0.1:{port}"
    base = f"http://127.0.0.1:{port}"
    salt = daemon.name_salt

    def reload_page(name: str):
        adapter.goto(f"{base}/{name}")
        adapter.wait_ms(250)

    def state():
        return adapter.eval_json("window.__tgEmulator.state")

    def text(sel: str):
        return adapter.eval_json(f"(document.querySelector({json.dumps(sel)}) || {{}}).textContent || ''")

    def has_class(sel: str, cls: str):
        return adapter.eval_json(f"!!(document.querySelector({json.dumps(sel)}) && document.querySelector({json.dumps(sel)}).classList.contains({json.dumps(cls)}))")

    # --- 1. three-dot menu button -> Select -> row selection -> toolbar/count -> native select-all
    reload_page("emulator.html")
    out = activate_ok(daemon, origin, adapter, "#message-1 .message-action-button", "primary", salt)
    st = state()
    assert st["menuOpenFor"] == "message-1" and st["menuClicks"] == 1 and st["lastMenuSource"] == "three-dot", st
    assert out["dispatched"]["cancelled"] is True, out["dispatched"]  # page preventDefault on menu button
    report.pass_("menu_button_click", "opens .MessageContextMenu via three-dot recipe")

    activate_ok(daemon, origin, adapter, ".MenuItem[data-action=select]", "select", salt)
    st = state()
    assert st["inSelectionMode"] and st["selectedCount"] == 1 and st["menuItemClicks"]["select"] == 1, st
    assert has_class("#message-1", "is-selected")
    assert text("#sel-count") == "1 selected"
    assert not has_class("#sel-toolbar", "hidden")
    report.pass_("selection_mode_entry", "menu item Select enters selection; toolbar/count reflect state")

    # decorative select control is not a checkbox and must fail closed (pointer-events:none, hit test hits row)
    desc_dec = source_descriptor(adapter, "#message-1 .message-select-control", salt)
    expect_error("AriaHidden", lambda: daemon.resolve(origin, desc_dec, "toggle", secret=False))
    report.pass_("decorative_select_control_refused", "no fake checkbox: decorative aria-hidden div fails closed")

    # real selection toggle via row click (host state)
    activate_ok(daemon, origin, adapter, "#message-2", "select", salt)
    st = state()
    assert st["selectedCount"] == 2 and has_class("#message-2", "is-selected"), st
    assert text("#sel-count") == "2 selected"
    assert adapter.eval_json("document.getElementById('select-all').indeterminate === true")
    out = activate_ok(daemon, origin, adapter, "#message-2", "select", salt)
    st = state()
    assert st["selectedCount"] == 1 and not has_class("#message-2", "is-selected"), st
    report.pass_("selection_row_toggle", "row click toggles .is-selected; count/toolbar stay in sync")

    # native select-all checkbox: real checked state reflected in dispatch snapshot
    out = activate_ok(daemon, origin, adapter, "#select-all", "toggle", salt)
    assert out["dispatched"]["state"]["checked"] is True, out["dispatched"]
    st = state()
    assert st["selectedCount"] == 6 and adapter.eval_json("document.getElementById('select-all').checked === true"), st
    out = activate_ok(daemon, origin, adapter, "#select-all", "toggle", salt)
    assert out["dispatched"]["state"]["checked"] is False, out["dispatched"]
    st = state()
    assert st["selectedCount"] == 0 and st["inSelectionMode"] is False, st
    assert has_class("#sel-toolbar", "hidden")
    report.pass_("native_checkbox_state", "select-all native checkbox toggles checked and selection state")

    # re-enter selection and use batch toolbar buttons (real page controls)
    activate_ok(daemon, origin, adapter, "#message-3 .message-action-button", "primary", salt)
    activate_ok(daemon, origin, adapter, ".MenuItem[data-action=select]", "select", salt)
    assert state()["selectedCount"] == 1
    activate_ok(daemon, origin, adapter, "#btn-copy", "primary", salt)
    assert state()["copied"] == 1 and "Copied 1" in text("#reply-bar")
    activate_ok(daemon, origin, adapter, "#btn-delete", "primary", salt)
    st = state()
    assert st["deleted"] == 1 and st["selectedCount"] == 0, st
    report.pass_("toolbar_batch_actions", "copy/delete toolbar buttons run real handlers; delete exits mode")

    # --- 2. mention / sender / quote / double-click reply
    reload_page("emulator.html")
    out = activate_ok(daemon, origin, adapter, "#message-3 .text-entity-link", "primary", salt)
    st = state()
    assert st["mentionClicks"] == 1, st
    assert adapter.eval_json("document.querySelector('#message-3 .text-entity-link').getAttribute('data-activated') === 'true'")
    assert text("#mention-status") == "Mention activated"
    assert out["dispatched"]["delivered"] is True
    report.pass_("mention_click", "href-less span @mention document-level handler fires")

    # Sender titles sit 5 ancestor levels below .Message (wrapper>content>title>container>sender);
    # with the ADR-0040 <=4 ancestor bound the descriptor is ambiguous across messages and fails
    # closed (W-5 exact handles will resolve this).  Assert the documented fail-closed behaviour.
    desc_sender = source_descriptor(adapter, "#message-1 .sender-title", salt)
    expect_error("Ambiguous", lambda: daemon.resolve(origin, desc_sender, "primary"))
    report.pass_("sender_title_ambiguous_fail_closed", "bounded ancestor path keeps sender titles fail-closed")

    activate_ok(daemon, origin, adapter, "#message-5 .EmbeddedMessage", "primary", salt)
    st = state()
    assert st["quoteClicks"] == 1 and "Quote jump fired" in text("#reply-bar"), st
    report.pass_("quote_reply_click", ".EmbeddedMessage click handler fires")

    activate_ok(daemon, origin, adapter, "#message-1", "double_click", salt)
    st = state()
    assert st["doubleClicks"] == 1 and st["replyTo"] == "message-1", st
    report.pass_("double_click_reply", "double_click recipe fires click(detail=1/2)+dblclick")

    # --- 3. voice play / transcribe and custom aria-checked checkbox
    reload_page("emulator.html")
    out = activate_ok(daemon, origin, adapter, "#message-4 .toggle-play", "toggle", salt)
    assert out["dispatched"]["state"]["ariaPressed"] == "true", out["dispatched"]
    st = state()
    assert st["voicePlay"] == 1 and adapter.eval_json("document.querySelector('#message-4 .toggle-play').getAttribute('aria-pressed') === 'true'")
    activate_ok(daemon, origin, adapter, "#message-4 .toggle-play", "toggle", salt)
    assert adapter.eval_json("document.querySelector('#message-4 .toggle-play').getAttribute('aria-pressed') === 'false'")
    report.pass_("voice_play_toggle", "button.toggle-play click toggles aria-pressed; snapshot reflects it")

    out = activate_ok(daemon, origin, adapter, "#message-4 .transcribe-button", "primary", salt)
    st = state()
    assert st["transcribe"] == 1, st
    assert adapter.eval_json("document.querySelector('#message-4 .transcription').classList.contains('hidden') === false")
    assert out["dispatched"]["focused"] is True and out["dispatched"]["state"]["activeElement"] == "self", out["dispatched"]
    report.pass_("transcribe_button", "empty-name div[role=button] transcribe click works; focus snapshot")

    out = activate_ok(daemon, origin, adapter, "#message-6 .toggle-pin", "toggle", salt)
    assert out["dispatched"]["state"]["ariaChecked"] == "true", out["dispatched"]
    assert state()["pinToggles"] == 1
    out = activate_ok(daemon, origin, adapter, "#message-6 .toggle-pin", "toggle", salt)
    assert out["dispatched"]["state"]["ariaChecked"] == "false", out["dispatched"]
    report.pass_("custom_checkbox_state", "role=checkbox aria-checked reflects toggle state in snapshot")

    # --- 4. context_menu recipe on a row -> menu item Reply
    reload_page("emulator.html")
    out = activate_ok(daemon, origin, adapter, "#message-1", "context_menu", salt)
    st = state()
    assert st["menuOpenFor"] == "message-1" and st["lastMenuSource"] == "contextmenu", st
    assert out["dispatched"]["cancelled"] is True
    activate_ok(daemon, origin, adapter, ".MenuItem[data-action=reply]", "primary", salt)
    st = state()
    assert st["replyTo"] == "message-1" and st["menuItemClicks"]["reply"] == 1, st
    assert "Replying to message" in text("#reply-bar")
    report.pass_("context_menu_recipe", "contextmenu recipe opens .MessageContextMenu; Reply menu item works")

    # --- 5. origin mismatch inside the extension (daemon permits localhost pattern)
    desc = source_descriptor(adapter, "#message-1", salt)
    expect_error("OriginMismatch", lambda: daemon.resolve(f"http://localhost:{port}", desc, "primary"))
    report.pass_("origin_binding_extension", "serve origin mismatch refused by content script")

    # --- 6. canary / no content in frames
    frames_text = json.dumps(daemon.captured_frames())
    for canary in ("CANARY_TEXT_DO_NOT_LEAK_7f1e", "Hello there", "Quoted message preview", "@someone"):
        assert canary not in frames_text, f"content leaked in frames: {canary}"
    report.pass_("privacy_no_page_text_in_frames", f"{len(daemon.captured_frames())} frames scanned")


def run_edge_matrix(adapter, port: int, daemon: BridgeDaemon, report: Reporter) -> None:
    origin = f"http://127.0.0.1:{port}"
    salt = daemon.name_salt
    adapter.goto(f"{origin}/edge.html")
    adapter.wait_ms(250)

    def ev(expr):
        return adapter.eval_json(expr)

    def log_for(target_id: str):
        return ev(f"window.__eventLog.filter(e => e.targetId === {json.dumps(target_id)})")

    # click recipe full sequence, isTrusted=false, focus
    out = activate_ok(daemon, origin, adapter, "#btn-click", "primary", salt)
    assert out["dispatched"]["focused"] is True and out["dispatched"]["state"]["activeElement"] == "self", out["dispatched"]
    log = log_for("btn-click")
    types = [e["type"] for e in log]
    want = ["pointerover", "mouseover", "pointermove", "mousemove", "pointerdown", "mousedown", "pointerup", "mouseup", "click"]
    pos = []
    for w in want:
        assert w in types, f"missing {w} in {types}"
        pos.append(types.index(w))
    assert pos == sorted(pos), f"wrong order: {types}"
    assert all(e["isTrusted"] is False for e in log), "synthetic events must be untrusted"
    click_ev = log[types.index("click")]
    assert click_ev["button"] == 0 and click_ev["detail"] == 1
    assert ev("window.__edgeState.clicks.click === 1")
    report.pass_("recipe_click_sequence", f"events={types}")

    # hover-only listens get full pointer/mouse enter/over sequence
    activate_ok(daemon, origin, adapter, "#hover-target", "primary", salt)
    es = ev("window.__edgeState")
    assert es.get("pointerOver", 0) >= 1 and es.get("hoverEnter", 0) >= 1 and es.get("pointerenter", 0) >= 1 and es.get("mouseenter", 0) >= 1, es
    report.pass_("recipe_hover_events", "pointerover/enter + mouseover/enter fire on target")

    # preventDefault: delivered + cancelled
    out = activate_ok(daemon, origin, adapter, "#prevented-btn", "primary", salt)
    assert out["dispatched"]["delivered"] is True and out["dispatched"]["cancelled"] is True, out["dispatched"]
    assert ev("window.__edgeState.prevented === 1")
    report.pass_("recipe_prevented", "preventDefault reports delivered+cancelled without retry")

    # context_menu recipe order + button 2 coordinates
    out = activate_ok(daemon, origin, adapter, "#context-target", "context_menu", salt)
    assert out["dispatched"]["cancelled"] is True
    es = ev("window.__edgeState")
    assert es["contextmenus"]["context"] == 1 and es["lastContext"]["button"] == 2, es
    log = log_for("context-target")
    types = [e["type"] for e in log]
    for w in ("pointerdown", "mousedown", "contextmenu", "pointerup", "mouseup"):
        assert w in types, f"missing {w}: {types}"
    assert types.index("mousedown") < types.index("contextmenu") < types.index("mouseup"), types
    btn2 = [e for e in log if e["type"] in ("mousedown", "contextmenu", "mouseup")]
    assert all(e["button"] == 2 for e in btn2), btn2
    cm = log[types.index("contextmenu")]
    assert cm["clientX"] > 0 and cm["clientY"] > 0 and cm["isTrusted"] is False
    report.pass_("recipe_context_menu", f"events={types}, button=2, untrusted")

    # double click recipe
    out = activate_ok(daemon, origin, adapter, "#dblclick-target", "double_click", salt)
    assert ev("window.__edgeState.dblclicks.dbl === 1")
    log = log_for("dblclick-target")
    types = [e["type"] for e in log]
    clicks = [e for e in log if e["type"] == "click"]
    assert [c["detail"] for c in clicks] == [1, 2], clicks
    assert "dblclick" in types and [e for e in log if e["type"] == "dblclick"][0]["detail"] == 2
    report.pass_("recipe_double_click", f"clicks detail=[1,2] + dblclick(detail=2)")

    # toggle / select / expand on native checkbox, custom aria-checked and aria-expanded
    out = activate_ok(daemon, origin, adapter, "#native-check", "toggle", salt)
    assert out["dispatched"]["state"]["checked"] is True, out["dispatched"]
    out = activate_ok(daemon, origin, adapter, "#native-check", "toggle", salt)
    assert out["dispatched"]["state"]["checked"] is False, out["dispatched"]
    report.pass_("native_checkbox_toggle", "dispatchEvent click triggers native default action")

    out = activate_ok(daemon, origin, adapter, "#custom-check", "toggle", salt)
    assert out["dispatched"]["state"]["ariaChecked"] == "true", out["dispatched"]
    out = activate_ok(daemon, origin, adapter, "#custom-check", "toggle", salt)
    assert out["dispatched"]["state"]["ariaChecked"] == "false", out["dispatched"]
    report.pass_("custom_checkbox_toggle", "aria-checked changes verified in state snapshot")

    out = activate_ok(daemon, origin, adapter, "#expandable", "expand", salt)
    assert out["dispatched"]["state"]["ariaExpanded"] == "true", out["dispatched"]
    report.pass_("expand_recipe", "aria-expanded changes verified in state snapshot")

    # fail-closed matrix: zero dispatch / expected errors
    cases = [
        ("#hidden-target", "NotVisible"),
        ("#inert-target", "Inert"),
        ("#ariahidden-target", "AriaHidden"),
        ("#disabled-target", "Disabled"),
        ("#password-field", "Secret"),
        ("#secret-marked", "Secret"),
        ("#covered-target", "Covered"),
        ("#offscreen-target", "NotVisible"),
        (".DupTarget", "Ambiguous"),
    ]
    for sel, code in cases:
        try:
            desc = source_descriptor(adapter, sel, salt)
        except AssertionError:
            raise
        expect_error(code, lambda d=desc: daemon.resolve(origin, d, "primary"))
    # ensure none of the refused targets received any event
    assert ev("window.__eventLog.filter(e => ['hidden-target','inert-target','ariahidden-target','disabled-target','password-field','secret-marked','covered-target','offscreen-target'].includes(e.targetId)).length === 0")
    report.pass_("fail_closed_resolve", ", ".join(f"{s}->{c}" for s, c in cases))

    # secret flag refused before bridge
    desc_ok = source_descriptor(adapter, "#unique-btn", salt)
    before = len(daemon.captured_frames())
    expect_error("Secret", lambda: daemon.resolve(origin, desc_ok, "primary", secret=True))
    assert len(daemon.captured_frames()) == before, "secret request must send zero frames"
    report.pass_("secret_no_frames", "secret flag refused before any frame")

    # ungranted origin refused by daemon before bridge
    before = len(daemon.captured_frames())
    expect_error("Denied", lambda: daemon.resolve("https://example.com", desc_ok, "primary"))
    assert len(daemon.captured_frames()) == before, "ungranted origin must send zero frames"
    report.pass_("origin_denied_no_frames", "ungranted origin refused before any frame")

    # missing handle / stale handle
    expect_error("Stale", lambda: daemon.dispatch("h_" + "0" * 32, "click"))
    report.pass_("missing_handle_fail_closed", "unknown handle refused as Stale")

    # release then dispatch -> Stale
    res = daemon.resolve(origin, source_descriptor(adapter, "#unique-btn", salt), "primary")
    daemon.release(res["handle"])
    expect_error("Stale", lambda: daemon.dispatch(res["handle"], "click"))
    report.pass_("released_handle_stale", "released handle cannot be replayed")

    # handle invalidation (document generation) -> Stale; new resolve works
    res = daemon.resolve(origin, source_descriptor(adapter, "#unique-btn", salt), "primary")
    daemon.invalidate()
    expect_error("Stale", lambda: daemon.dispatch(res["handle"], "click"))
    out = activate_ok(daemon, origin, adapter, "#unique-btn", "primary", salt)
    report.pass_("invalidate_generation", "invalidate revokes handles; fresh resolve works")

    # element removed after resolve -> Stale (no dispatch to another node)
    res = daemon.resolve(origin, source_descriptor(adapter, "#remove-target", salt), "primary")
    ev("document.getElementById('remove-target').remove()")
    expect_error("Stale", lambda: daemon.dispatch(res["handle"], "click"))
    assert ev("window.__edgeState.clicks.remove === undefined")
    report.pass_("removed_element_stale", "removed target refuses dispatch; zero handler calls")

    # element changed after resolve (descriptor mismatch) -> Changed
    res = daemon.resolve(origin, source_descriptor(adapter, "#changed-target", salt), "primary")
    ev("document.getElementById('changed-target').id = 'changed-target-moved'")
    expect_error("Changed", lambda: daemon.dispatch(res["handle"], "click"))
    assert ev("window.__edgeState.clicks.changed === undefined")
    report.pass_("changed_descriptor_refused", "changed target attributes -> Changed; zero handler calls")

    # canary: resolve/click canary target; frames must contain no page text
    out = activate_ok(daemon, origin, adapter, "#canary", "primary", salt)
    frames_text = json.dumps(daemon.captured_frames())
    assert "CANARY_TEXT_DO_NOT_LEAK_7f1e" not in frames_text
    for leak in ("Hidden target", "Inert target", "Aria hidden target", "Disabled target", "Secret marked", "Covered target", "Offscreen target", "Dup A", "Dup B"):
        assert leak not in frames_text, f"leaked page text: {leak}"
    report.pass_("privacy_canary", "canary and labels absent from all bridge frames")


def static_hygiene_checks() -> dict:
    """Static checks on the extension sources: no page listeners/eval/network/DOM mutation."""
    src_dir = os.path.join(ROOT, "contrib", "webbridge", "extension", "src")
    with open(os.path.join(src_dir, "content.js"), encoding="utf-8") as f:
        content = f.read()
    with open(os.path.join(src_dir, "background.js"), encoding="utf-8") as f:
        bg = f.read()
    content_forbidden = ["addEventListener", "eval(", "new Function", "createElement", "innerHTML",
                         "textContent", "postMessage", "querySelector", "javascript:", "fetch(",
                         "XMLHttpRequest", "WebSocket", "window.parent"]
    bg_forbidden = ["eval(", "new Function", "fetch(", "XMLHttpRequest", "WebSocket", "innerHTML",
                    "textContent", "querySelector"]
    bad = []
    for tok in content_forbidden:
        if tok in content:
            bad.append(f"content.js:{tok}")
    for tok in bg_forbidden:
        if tok in bg:
            bad.append(f"background.js:{tok}")
    # the dispatcher must not install page listeners (extension runtime listeners absent too)
    return {"ok": not bad, "violations": bad, "content_bytes": len(content.encode()), "background_bytes": len(bg.encode())}
