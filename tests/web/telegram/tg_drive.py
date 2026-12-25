#!/usr/bin/python3
"""Telegram A/K fixture driver: real keys through the private compositor, gorca speech from the mock SSIP log.

Run through run.sh (private headless GNOME Shell world, tests/shell/run_shell.sh). Env: TG_SCEN (scenario name),
TG_BROWSER (firefox|chromium, only to pick the AT-SPI app name), RDFIFO, MARKLOG (set by selcopy/inner.sh).
Every step prints one row: label, keys, focused element, what gorca said (list). Scenario verdict lines start
with PASS / FAIL / NOTE so a run can be grepped.
"""
import os, re, sys, time
import gi
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi

FIFO = os.environ["RDFIFO"]
OUT = os.path.dirname(os.environ["MARKLOG"])
SCEN = os.environ.get("TG_SCEN", "list")
BROWSER = os.environ.get("TG_BROWSER", "firefox")
DOWN, UP, RIGHT, LEFT, HOME, END, TAB, ESC, ENTER = 108, 103, 106, 105, 102, 107, 15, 1, 28
SHIFT, CTRL, INSERT, SPACE, PGUP, PGDN = 42, 29, 110, 57, 104, 109
L = {"l": 38, "f5": 63, "a": 30, "b": 48, "h": 35, "i": 23, "k": 37, "t": 20, "e": 18, "s": 31, "x": 45, "1": 2, "m": 50, "p": 25}
T0 = time.monotonic()
fails = 0


def key(*codes, wait=0.45):
    open(os.environ["MARKLOG"], "a").write(f"{time.monotonic():.3f} KEY {codes}\n")
    with open(FIFO, "w") as f:
        f.write("key " + " ".join(map(str, codes)) + "\n")
    time.sleep(wait)


def log_text():
    return open(os.path.join(OUT, "ssip.log"), errors="replace").read()


def spoken_len():
    return len(log_text())


def spoken_since(n):
    return [l.split(" SPEAK ", 1)[-1] for l in log_text()[n:].splitlines() if l.strip()]


def app_root():
    desk = Atspi.get_desktop(0)
    want = "irefox" if BROWSER == "firefox" else "hrom"
    for i in range(desk.get_child_count()):
        app = desk.get_child_at_index(i)
        if app and want in (app.get_name() or ""):
            return app


def walk(pred, limit=6000):
    app = app_root()
    stack = [app] if app else []
    seen = 0
    while stack and seen < limit:
        n = stack.pop()
        seen += 1
        try:
            if pred(n):
                return n
            for j in range(n.get_child_count() - 1, -1, -1):
                stack.append(n.get_child_at_index(j))
        except Exception:
            pass


def focused():
    n = walk(lambda n: n.get_state_set().contains(Atspi.StateType.FOCUSED) and n.get_role_name() not in ("frame", "application", "window"))
    return (n.get_role_name(), (n.get_name() or "")[:40]) if n else None


def doc_title():
    d = walk(lambda n: n.get_role_name() == "document web")
    return d.get_name() if d else None


def count_rows():
    """How many chat rows exist in the page's a11y tree right now (the windowed list)."""
    c = [0]

    def p(n):
        try:
            if n.get_role_name() in ("push button", "link") and (n.get_name() or "").strip():
                c[0] += 1
        except Exception:
            pass
        return False
    walk(p)
    return c[0]


def step(label, *codes, wait=0.45, settle=0.35, show=True):
    n = spoken_len()
    if codes:
        key(*codes, wait=wait)
    time.sleep(settle)
    said = spoken_since(n)
    if show:
        print(f"[{time.monotonic()-T0:6.1f}] {label:22s} focus={focused()} said={said}", flush=True)
    return said


def verdict(ok, label, detail=""):
    global fails
    fails += 0 if ok else 1
    print(f"{'PASS' if ok else 'FAIL'} {label} {detail}", flush=True)


def note(label, detail=""):
    print(f"NOTE {label} {detail}", flush=True)


def nums(said, pat=r"Message (\d+)"):
    out = []
    for s in said:
        m = re.search(pat, s)
        if m:
            out.append(int(m.group(1)))
    return out


def open_first_chat():
    """Tab to the first chat row, Enter. The page focuses the composer 150 ms later."""
    step("tab 1", TAB, wait=0.8)
    step("tab 2", TAB, wait=0.8)
    step("tab 3", TAB, wait=0.8)
    return step("enter", ENTER, wait=2.0)


# ---------------------------------------------------------------------------- warm-up
key(SHIFT, wait=0.6)
print("start focus=", focused(), "rows in tree:", count_rows(), flush=True)

if SCEN == "login":
    for i in range(6):
        step(f"down {i+1}", DOWN)
    step("h", L["h"])
    step("k", L["k"])

elif SCEN == "echo":
    # control page echo.html (APP=E, ?k=input|textarea|ce|cerole): type h i, Enter (clears), h i, Backspace
    step("click-focus", wait=0.2, settle=1.0)
    for ch in ("h", "i"):
        said = step(f"type {ch}", L[ch], wait=0.7)
        n = sum(1 for x in said if x == f"'{ch}'")
        verdict(n == 1, f"echo-once {ch}", f"speaks={n}")
    step("enter", ENTER, wait=1.0)
    for ch in ("h", "i"):
        said = step(f"type {ch}", L[ch], wait=0.7)
        n = sum(1 for x in said if x == f"'{ch}'")
        verdict(n == 1, f"echo-once {ch} (2nd)", f"speaks={n}")
    step("backspace", 14, wait=0.8)

elif SCEN == "list":
    # browse the chat list without opening a chat; then Enter on a row in browse mode
    for i in range(8):
        step(f"down {i+1}", DOWN)
    for i in range(3):
        step(f"up {i+1}", UP)
    step("enter (browse)", ENTER, wait=2.0)
    step("esc", ESC, wait=1.0)
    step("down", DOWN)

elif SCEN == "chat":
    # the owner flow: Tab to a chat, Enter, read the messages, Escape, Tab back
    open_first_chat()
    step("type hi", L["h"], L["i"], wait=0.6)
    said = step("enter (send)", ENTER, wait=1.2)
    nl = sum(1 for x in said if x == "'new line'")
    verdict(nl <= 1, "send speaks new line at most once", f"new_line={nl}")
    step("esc 1", ESC, wait=1.0)
    for i in range(6):
        step(f"up {i+1}", UP)
    step("home", HOME)
    step("end", END)
    step("esc 2", ESC, wait=1.5)
    step("tab", TAB, wait=0.8)
    step("tab", TAB, wait=0.8)
    step("enter again", ENTER, wait=2.0)

elif SCEN == "scrollup":
    # a long run of Up through the history: prepend of older messages must not jump the cursor
    open_first_chat()
    step("esc 1", ESC, wait=1.0)
    allsaid = []
    for i in range(150):
        s = step(f"up {i+1}", UP, wait=0.3, settle=0.2, show=(i < 2 or i % 25 == 0))
        if i % 25 == 0:
            print("   page:", doc_title(), flush=True)
        allsaid += s
    seq = nums(allsaid)
    print("sequence:", seq, flush=True)
    steps = [b - a for a, b in zip(seq, seq[1:])]
    bad = [(i, a, b) for i, (a, b) in enumerate(zip(seq, seq[1:])) if b - a != -1]
    verdict(len(seq) >= 45, "scrollup spoke message numbers across the prepend (about 3 stops per message)", f"{len(seq)}/150")
    verdict(not bad, "scrollup never skipped, repeated or jumped", f"anomalies={bad[:6]}")

elif SCEN == "scrollprobe":
    # What does Component.ScrollTo do on this browser? (a2 root-cause probe, bypasses gorca)
    open_first_chat()
    step("esc 1", ESC, wait=1.0)
    print("page before:", doc_title(), flush=True)

    def cand(n):
        try:
            if (n.get_name() or "").startswith("Message 3"):
                return True
            if n.get_child_count() == 0:
                t = n.get_text_iface()
                if t:
                    return (Atspi.Text.get_text(n, 0, 20) or "").startswith("Message 3")
            return False
        except Exception:
            return False
    seen = []

    def dump(n):
        try:
            t = n.get_text_iface()
            tx = Atspi.Text.get_text(n, 0, 30) if t else None
            if "Message 39" in (n.get_name() or "") or "Message 39" in (tx or ""):
                seen.append((n.get_role_name(), n.get_name(), tx, n.get_child_count()))
        except Exception as e:
            seen.append(("ERR", str(e)))
        return False
    walk(dump, limit=60000)
    print("NOTE probe seen", seen[:8], flush=True)
    tgt = walk(cand, limit=60000)
    if tgt is None:
        print("NOTE probe no node named Message 3*", flush=True)
    else:
        c = tgt.get_component_iface()
        for ty in (Atspi.ScrollType.TOP_LEFT, Atspi.ScrollType.ANYWHERE, Atspi.ScrollType.TOP_EDGE):
            ok = c.scroll_to(ty)
            time.sleep(0.6)
            print("NOTE probe", tgt.get_role_name(), repr(tgt.get_name())[:40], ty, "->", ok, doc_title(), flush=True)
        kid = tgt.get_child_at_index(0) if tgt.get_child_count() else None
        if kid is not None:
            ok = kid.get_component_iface().scroll_to(Atspi.ScrollType.TOP_LEFT)
            time.sleep(0.6)
            print("NOTE probe child", kid.get_role_name(), "->", ok, doc_title(), flush=True)

elif SCEN == "scrollshort":
    # a2 quick check: 40 Up presses must move the page (scrollTop) and load older messages (lo)
    open_first_chat()
    step("esc 1", ESC, wait=1.0)
    p0 = doc_title()
    for i in range(40):
        step(f"up {i+1}", UP, wait=0.3, settle=0.1, show=False)
    time.sleep(0.5)
    p1 = doc_title()
    print("page before:", p0, "after:", p1, flush=True)
    verdict(p0 != p1, "scrollshort: the page followed the browse cursor", f"{p0} -> {p1}")

elif SCEN == "closepane":
    # a1: Escape closes the chat pane under the browse cursor; Tab and Enter must keep working
    open_first_chat()
    step("esc 1", ESC, wait=1.0)
    step("up", UP)
    evs = []
    from gi.repository import GLib
    lis = Atspi.EventListener.new(lambda e, *a: evs.append((e.type, e.detail1, e.detail2, e.source.get_role_name() if e.source else None, (e.source.get_name() or "")[:20] if e.source else None, e.any_data.get_name()[:20] if hasattr(e.any_data, "get_name") and e.any_data is not None else None)))
    for t in ("object:children-changed", "object:state-changed:showing"):
        lis.register(t)
    key(ESC, wait=0.1)
    t_end = time.monotonic() + 2.0
    ctx = GLib.MainContext.default()
    while time.monotonic() < t_end:
        while ctx.pending():
            ctx.iteration(False)
        time.sleep(0.02)
    print("NOTE events after esc2:", len(evs), flush=True)
    for e in evs[:40]:
        print("NOTE   ev", e, flush=True)
    cnt = [0]

    def cm(n):
        try:
            if n.get_child_count() == 0 and n.get_text_iface() and (Atspi.Text.get_text(n, 0, 9) or "") == "Message 3":
                cnt[0] += 1
        except Exception:
            pass
        return False
    walk(cm, limit=60000)
    print("NOTE page truth: messages still in the a11y tree after the pane closed:", cnt[0], flush=True)
    a = step("tab", TAB, wait=0.8)
    b = step("tab", TAB, wait=0.8)
    c = step("enter", ENTER, wait=2.0)
    step("up", UP)
    step("up", UP)
    step("home", HOME)
    step("down", DOWN)
    dead = any("no next focusable" in x for x in a + b)
    verdict(not dead, "closepane: Tab finds the next focusable after the pane closed", f"{a} {b}")
    verdict(any(x.startswith("'") for x in c), "closepane: Enter speaks after the pane closed", f"{c}")
    verdict(not any(re.search(r"Message \d+ from", x) for x in a + b), "closepane: nothing from the removed pane is spoken", f"{a} {b} {c}")

elif SCEN == "kfocus":
    # a4: what does the browser itself say about the focused scroll container? (name, description, attributes)
    step("tab 1", TAB, wait=0.8)
    step("tab 2", TAB, wait=0.8)
    n = walk(lambda n: n.get_state_set().contains(Atspi.StateType.FOCUSED) and n.get_role_name() not in ("frame", "application", "window"))
    if n:
        print("NOTE focused", n.get_role_name(), "name_len", len(n.get_name() or ""), "desc", repr((n.get_description() or "")[:60]), "attrs", dict(n.get_attributes() or {}), flush=True)
    long_ = [x for x in spoken_since(0) if len(x) > 120 and "browse mode" in x]
    verdict(not long_, "kfocus: the focused scroll container is not named by its whole content", f"{[x[:80] for x in long_]}")

elif SCEN == "listscroll":
    # Down through more rows than the windowed chat list renders (22 of 300)
    allsaid = []
    for i in range(120):
        allsaid += step(f"down {i+1}", DOWN, wait=0.3, settle=0.2, show=(i % 12 == 0))
    names = [s for s in allsaid]
    print("rows spoken:", names[-8:], flush=True)
    last = names[-1] if names else ""
    verdict(any(k in " ".join(names[-5:]) for k in ("Mallory 2", "Niaj 2", "Olivia 2", "Peggy 2", "Rupert 2", "Alice 3", "Bob 3", "Carol 3", "Dave 3")),
            "listscroll reached chats beyond the first window", f"last={last!r} rows_in_tree={count_rows()}")

elif SCEN == "incoming":
    # flags: f=incoming,typing: messages arrive while the cursor rests on the last message
    open_first_chat()
    step("esc 1", ESC, wait=1.0)
    step("end", END)
    step("up", UP)
    n = spoken_len()
    time.sleep(14)
    said = spoken_since(n)
    print("silent window 14 s, gorca said:", said, flush=True)
    note("incoming-count", f"{len(said)} utterances in 14 s")
    step("down", DOWN)
    step("down", DOWN)
    step("down", DOWN)

elif SCEN == "flood":
    open_first_chat()
    step("esc 1", ESC, wait=1.0)
    step("end", END)
    n = spoken_len()
    time.sleep(12)
    said = spoken_since(n)
    print("flood window 12 s, gorca said", len(said), "utterances:", said[:8], flush=True)
    note("flood-count", f"{len(said)}")
    for i in range(4):
        step(f"up {i+1}", UP)

elif SCEN == "churn":
    # f=churn: the list re-sorts every 2 s while the cursor rests on a row
    for i in range(28):
        step(f"down {i+1}", DOWN, wait=0.3, settle=0.15, show=(i % 9 == 0))
    n = spoken_len()
    time.sleep(7)
    said = spoken_since(n)
    print("idle 7 s with churn, gorca said:", said, flush=True)
    note("churn-idle-utterances", f"{len(said)}")
    step("down", DOWN)
    step("up", UP)
    step("enter", ENTER, wait=2.0)

elif SCEN == "dumprow":
    # Print the a11y subtree of the first chat row and the first message with role, name and class.
    time.sleep(2.0)

    def dump(n, depth=0):
        try:
            attrs = n.get_attributes() or {}
            print("  " * depth + f"{n.get_role_name()!r} name={(n.get_name() or '')[:40]!r} class={attrs.get('class')!r} tag={attrs.get('tag')!r} xml-roles={attrs.get('xml-roles')!r}", flush=True)
            if depth < 8:
                for j in range(n.get_child_count()):
                    dump(n.get_child_at_index(j), depth + 1)
        except Exception as e:
            print("  " * depth + f"ERR {e}", flush=True)

    row = walk(lambda n: n.get_role_name() in ("push button", "button", "link") and "Alice" in (n.get_name() or ""))
    print("ROW", row.get_name() if row else None, flush=True)
    if row:
        dump(row)
    msg = walk(lambda n: n.get_role_name() != "application" and (n.get_attributes() or {}).get("class", "").split()[:1] == ["Message"])
    print("MESSAGE", bool(msg), flush=True)
    if msg:
        dump(msg)
    doc = walk(lambda n: n.get_role_name() == "document web")
    if doc:
        try:
            print("DOCURL", Atspi.Document.get_document_attributes(doc), flush=True)
        except Exception as e:
            print("DOCURL ERR", e, flush=True)

elif SCEN == "plugin":
    # M18a: the first-party telegram-web plugin on (TG_PLUGINS=on) or off (control). Chat rows: no
    # avatar initials or doubled label, an "unread" word; Web A messages get a role.
    on = os.environ.get("TG_PLUGINS", "off") == "on"
    time.sleep(2.0)
    said_all = []
    for i in range(6):
        said_all += step(f"down {i+1}", DOWN)
    # Tab onto a row: the focus path (the plugin's interactive turn).
    open_first = step("tab 1", TAB, wait=0.8) + step("tab 2", TAB, wait=0.8) + step("tab 3", TAB, wait=0.8)
    said_all += open_first
    # A row spoken from the observed name: "BO Bob 14:59 ok thanks" (A), "Bob Bob 14:59" (K).
    raw = [s for s in said_all if re.search(r"\b[A-Z]{2} [A-Z][a-z]+ \d\d:\d\d|([A-Z][a-z]+) \1 \d\d:\d\d", s)]
    # A row spoken from the plugin's name: "Bob, ok thanks, 14:59" or "Alice, 1 unread, see you soon, 15:00".
    good = [s for s in said_all if re.search(r"[A-Z][a-z]+, ([0-9]+ unread, )?[a-z][^,]*, \d\d:\d\d", s)]
    print("plugin rows said:", good[:3], "raw rows said:", raw[:3], flush=True)
    if on:
        verdict(bool(good), "plugin on: a chat row is named title, unread, preview, time", f"{len(good)} utterances")
        verdict(not raw, "plugin on: no avatar initials or doubled label is spoken", f"{raw[:2]}")
    else:
        verdict(bool(raw) and not good, "plugin off (control): the observed row name is spoken", f"raw={len(raw)} good={len(good)}")
    if os.environ.get("TG_PAGE") == "A":
        open_first_chat()
        step("esc 1", ESC, wait=1.0)
        msg = []
        for i in range(8):
            msg += step(f"up {i+1}", UP)
        # Quick navigation to the next article: the message rows are articles only through the plugin.
        step("home", HOME)
        art = []
        for i in range(2):
            art += step(f"next article {i+1}", L["a"])
        print("article quick nav said:", art[:4], flush=True)
        found = [s for s in art if re.search(r"article.*Message \d+", s)]
        verdict(bool(found) == on, "Web A message rows are articles for quick navigation exactly when the plugin is on", f"found={len(found)} on={on}")
        def _dump(n, depth=0, out=None):
            a = n.get_attributes() or {}
            out.append("  " * depth + f"{a.get('tag','?')}.{a.get('class','')[:40]}[{n.get_role_name()}] kids={n.get_child_count()}")
            for j in range(n.get_child_count()):
                if depth < 7: _dump(n.get_child_at_index(j), depth + 1, out)
        title = walk(lambda n: "message-title" == (n.get_attributes() or {}).get("class", ""))
        if title:
            o = []; _dump(title, 0, o); print("TITLE TREE", o, flush=True)
        # Sender names and @mentions are links only through the plugin (K: next link).
        step("home 2", HOME)
        lk = []
        for i in range(6):
            lk += step(f"next link {i+1}", L["k"])
        print("link quick nav said:", lk[:8], flush=True)
        names = [s for s in lk if re.search(r"link", s) and "no next link" not in s]
        verdict(bool(names) == on, "Web A sender names and mentions are links exactly when the plugin is on", f"found={len(names)} on={on}")

elif SCEN == "sel":
    # Selection mode / message menu / mention fixture (sel.html): the plugin on; real keys.
    on = os.environ.get("TG_PLUGINS", "off") == "on"
    time.sleep(2.0)
    print("title0", doc_title(), flush=True)
    step("next list item", L["i"], wait=0.8)
    step("vactions menu", L["m"], wait=0.8)
    step("run first action", ENTER, wait=1.5, settle=1.0)
    print("after menu title=", doc_title(), flush=True)
    step("select menu item", ENTER, wait=1.5, settle=1.0)
    print("after select title=", doc_title(), flush=True)
    step("next list item 2", L["i"], wait=0.6)
    step("toggle row", ENTER, wait=1.2, settle=1.0)
    print("after toggle title=", doc_title(), flush=True)

elif SCEN == "chatlist":
    # The owner's report (2026-10-26): after a page refresh, in the chat list, Enter on a row does nothing,
    # H and I are typed as letters, rows are not list items. Page: a2.html (telegram-tt ListItem markup:
    # the chat opens on MOUSEDOWN of a.ListItem-button; a native Enter opens nothing). ?focus=container|
    # wrapper|link|none is where the refresh leaves the focus; &f=churn re-sorts the list. The page title
    # becomes "OPENED n id" when a chat opens.
    on = os.environ.get("TG_PLUGINS", "off") == "on"
    time.sleep(2.0)
    step("before refresh", show=True)
    step("F5", L["f5"], wait=1.0, settle=5.0)
    print("after refresh focus=", focused(), "title=", doc_title(), flush=True)
    for i in range(int(os.environ.get("TG_TABS", "0"))):
        step(f"tab {i+1}", TAB, wait=0.8)
    for i in range(2 if not os.environ.get("TG_TABS") else 0):
        step(f"down {i+1}", DOWN)
    h = step("h (heading)", L["h"])
    verdict(bool(h) and not all(len(x.strip()) <= 2 for x in h), "H after refresh speaks a heading, it is not typed as a letter", f"said={h}")
    li = step("i (list item)", L["i"])
    verdict(bool(li) and not all(len(x.strip()) <= 2 for x in li), "I after refresh speaks a list item", f"said={li}")
    en = step("enter", ENTER, wait=1.5, settle=1.0)
    t = doc_title() or ""
    verdict("OPENED" in t, "Enter on a chat row opens the chat", f"title={t!r} said={en}")

elif SCEN == "chatrefresh":
    # The owner's trace (2026-10-26 09:36-09:41): right after a refresh the page is still re-rendering and the
    # accessibility focus lands on nodes the screen reader has not mirrored yet. Every such focus put gorca in
    # `Loading` with the browse grabs OFF for a second or more, and each key sent to the page moved the focus
    # again, so the wait never ended: letters reached the page (title KEYS:...), Enter was dead. Page: a2.html
    # with ?f=hydrate (rows re-created every 350 ms for 6 s, focus restored on the new link) and ?focus=link.
    time.sleep(2.0)
    step("F5", L["f5"], wait=0.5, settle=0.3)
    for i in range(3):
        step(f"tab {i+1}", TAB, wait=0.3, settle=0.05)
    for i in range(8):
        step("h" if i % 2 == 0 else "i", L["h"] if i % 2 == 0 else L["i"], wait=0.2, settle=0.05, show=False)
    time.sleep(8.0)
    t = doc_title() or ""
    print("title after the burst:", t, flush=True)
    verdict("KEYS:" not in t, "no letter key reached the page during the refresh (H and I were gorca's)", f"title={t!r}")
    step("down", DOWN)
    step("i", L["i"])
    en = step("enter", ENTER, wait=1.5, settle=1.0)
    t = doc_title() or ""
    verdict("OPENED" in t, "Enter after the refresh opens a chat", f"title={t!r} said={en}")

elif SCEN == "tabflap":
    # The owner's report (2026-10-31): Tab through the chat list sometimes reads the rows and sometimes says
    # "browse mode" over and over. Page: a2.html ?f=rerender&focus=link (the focus lands on re-created rows the
    # mirror has not seen yet). A mode word must never repeat for the same mode, and a Tab onto a row speaks the row.
    time.sleep(2.0)
    step("F5", L["f5"], wait=1.0, settle=4.0)
    allsaid = []
    rows_ok = 0
    n_tabs = int(os.environ.get("TG_TABS", "8"))
    for i in range(n_tabs):
        s = step(f"tab {i+1}", TAB, wait=0.7, settle=0.5)
        allsaid += s
        if any(re.search(r"Alice|Bob|Carol|Dave|Erin|Frank|Grace|Heidi|Ivan|Judy|Mallory|Niaj|Olivia|Peggy|Rupert|Sybil|Trent|Victor|Walter|Zoe", x) for x in s):
            rows_ok += 1
    words = [x for x in allsaid if re.search(r"browse mode", x, re.I)]
    print("mode words spoken:", len(words), flush=True)
    verdict(len(words) <= 1, "the browse mode word is spoken at most once while tabbing through the list", f"count={len(words)}")
    verdict(rows_ok >= n_tabs - 1, "every Tab onto a chat row speaks the row", f"rows={rows_ok}/{n_tabs}")

elif SCEN == "escenter":
    # The owner's report (2026-10-31): after leaving a chat with Escape, Enter on a chat in the list often does
    # not activate it any more (until gorca is restarted or the page refreshed). Page: a2.html (?f=rerender
    # optional). Round: K (next link = a chat row) and Enter open a chat, Escape leaves focus mode, Escape again
    # reaches the page, which closes the chat and re-renders the list; Ctrl+Home goes back to the top of the list. Title
    # "OPENED n id": n must grow every round.
    time.sleep(2.0)
    pace = float(os.environ.get("TG_PACE", "0.5"))   # seconds between the keys after the second Escape
    step("F5", L["f5"], wait=1.0, settle=4.0)
    step("top", CTRL, HOME)
    for rnd in range(4):
        step(f"k r{rnd}", L["k"], wait=pace + 0.1, settle=0.0)
        step(f"k r{rnd}", L["k"], wait=pace + 0.1, settle=0.0)
        before = doc_title() or ""
        en = step(f"enter r{rnd}", ENTER, wait=1.5, settle=1.0)
        t = doc_title() or ""
        verdict(t != before and "OPENED" in t, f"round {rnd+1}: Enter on a chat row opens the chat", f"title={t!r} said={en}")
        step(f"esc1 r{rnd}", ESC, wait=0.8, settle=0.5)
        step(f"esc2 r{rnd}", ESC, wait=pace, settle=0.0)
        step(f"top r{rnd}", CTRL, HOME, wait=pace, settle=0.0)

elif SCEN == "tabenter":
    # Tab onto a chat row the mirror has not seen yet and press Enter at once (TG_PACE seconds later), then leave the
    # chat with Escape twice and do it again. Page: a2.html ?focus=link&f=rerender[,reroll]. Every Enter must open.
    pace = float(os.environ.get("TG_PACE", "0.15"))
    time.sleep(2.0)
    step("F5", L["f5"], wait=1.0, settle=4.0)
    for rnd in range(4):
        for i in range(2 if rnd == 0 else 5):
            step(f"tab r{rnd}.{i}", TAB, wait=pace, settle=0.0)
        before = doc_title() or ""
        step(f"settle r{rnd}", wait=0.0, settle=0.15)
        en = step(f"enter r{rnd}", ENTER, wait=1.5, settle=1.0)
        t = doc_title() or ""
        verdict(t != before and "OPENED" in t, f"round {rnd+1}: Tab then Enter on a chat row opens the chat", f"title={t!r} said={en}")
        step(f"esc1 r{rnd}", ESC, wait=0.8, settle=0.3)
        step(f"esc2 r{rnd}", ESC, wait=0.8, settle=0.8)

elif SCEN == "typing":
    open_first_chat()
    n = spoken_len()
    time.sleep(8)
    said = spoken_since(n)
    print("typing flag 8 s in focus mode, said:", said, flush=True)
    note("typing-utterances", f"{len(said)}")

else:
    print("unknown scenario", SCEN)
    sys.exit(2)

print("DONE fails=%d" % fails, flush=True)
sys.exit(1 if fails else 0)
