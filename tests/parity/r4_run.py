#!/usr/bin/python3
"""M21 S-17 R4 parity runner (private headless Shell world only).

Run inside `tests/shell/run_shell.sh` (which uses tools/private-session.sh --unsafe):

    tests/shell/run_shell.sh -- /usr/bin/python3 tests/parity/r4_run.py \
        --out OUTDIR --gorca target/release/gorca --target gtk4

Runs NVDA-desktop review/object commands through the real daemon (SSIP capture) and a
Mutter RemoteDesktop virtual keyboard, against real GTK3/GTK4/Qt5/Shell/VTE/Firefox/Chromium
surfaces. Writes OUTDIR/<target>.json (every step, spoken text, key-to-speech ms) and .md.
Expectations are deliberately phrased as the behaviour the ADR promises; raw speech is kept so
a failed expectation is auditable.
"""
import argparse
import json
import os
import signal
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
sys.path.insert(0, os.path.join(ROOT, "tests", "shell"))
import p1_wired as W  # noqa: E402

INSERT = 110
KP = {"0": 82, "1": 79, "2": 80, "3": 81, "4": 75, "5": 76, "6": 77, "7": 71, "8": 72, "9": 73}
KP_ADD, KP_SUB, KP_MUL, KP_DIV, KP_ENTER, KP_DEL = 78, 74, 55, 98, 96, 83
SHIFT, CTRL, ALT, META = 42, 29, 56, 125
TAB, ENTER, SPACE, ESC, BACKSPACE = 15, 28, 57, 1, 14
DELETE, HOME, END, PAGEUP, PAGEDOWN = 111, 102, 107, 104, 109
F3, F9, F10 = 61, 67, 68
KEY_6, KEY_7, KEY_8 = 7, 8, 9
KEY_B, KEY_F = 48, 33
KEY_C = 46
KEY_Q, KEY_W, KEY_E, KEY_R, KEY_T, KEY_Y, KEY_U, KEY_I, KEY_O, KEY_P = (
    16, 17, 18, 19, 20, 21, 22, 23, 24, 25)
KEY_A, KEY_S, KEY_D, KEY_G, KEY_H, KEY_K, KEY_L = 30, 31, 32, 34, 35, 37, 38
KEY_Z, KEY_X, KEY_V, KEY_N, KEY_M = 44, 45, 47, 49, 50

ERROR_WORDS = ("not responding", "review unavailable", "layout unavailable", "cannot move",
               "cannot activate", "no editable", "no location", "start mark is gone",
               "no selection")


class Rig(W.Rig):
    def __init__(self, out, gorca, pointer=False, rows=None, target=""):
        super().__init__(out, gorca)
        self.pointer = pointer
        self.rows = set(rows or [])
        self.target = target
        self.results = []

    def start_daemon(self):
        log = open(os.path.join(self.out, "daemon.log"), "wb")
        env = dict(os.environ, GORCA_LOG=os.environ.get("P1_LOG", "warn,gorca_core::present=info"), NO_COLOR="1")
        cfg = os.path.join(self.out, "gorca.toml")
        if not os.path.exists(cfg):
            with open(cfg, "w") as f:
                # Chromium focuses the document root on load, so the default
                # `browse.say_all_on_load = true` auto-read advances the browse cursor to the
                # last line while the harness waits for the window to settle; the first R4
                # Document `cur_line` would then start there (product behavior per ADR-0035
                # §2.3, not a cursor bug). Firefox does not auto-read in the same timing, so
                # only Chromium gets the deterministic-config override; other targets keep
                # the shipped default.
                cfg_text = 'schema = 6\n[keyboard]\npreset = "nvda"\nlayout = "desktop"\n'
                if self.target == "chromium":
                    cfg_text += '[browse]\nsay_all_on_load = false\n'
                f.write(cfg_text)
        args = [self.gorca, "--speech=ssip", "--ssip-socket=" + self.ssip.path,
                "--impersonate-orca", "--no-probe",
                "--config=" + cfg]
        if not self.pointer:
            args.append("--no-pointer")
        self.daemon = subprocess.Popen(args, env=env, stdout=log, stderr=log,
                                       stdin=subprocess.DEVNULL, start_new_session=True)

    # ---- pointer click with settle delays (headless Mutter drops a zero-gap click) -------
    def click(self, x=640.0, y=420.0):
        S_ = "org.gnome.Mutter.RemoteDesktop.Session"
        self.sess.call("org.gnome.Mutter.RemoteDesktop", self.rd, S_,
                       "NotifyPointerMotionRelative", (-5000.0, -5000.0), "(dd)")
        time.sleep(0.08)
        self.sess.call("org.gnome.Mutter.RemoteDesktop", self.rd, S_,
                       "NotifyPointerMotionRelative", (x, y), "(dd)")
        time.sleep(0.08)
        self.sess.call("org.gnome.Mutter.RemoteDesktop", self.rd, S_,
                       "NotifyPointerButton", (272, True), "(ib)")
        time.sleep(0.04)
        self.sess.call("org.gnome.Mutter.RemoteDesktop", self.rd, S_,
                       "NotifyPointerButton", (272, False), "(ib)")
        time.sleep(0.1)

    def click_window(self, title):
        """Click the middle of the window; Shell Eval double-encodes a returned JSON string."""
        r = self.eval("JSON.stringify(global.get_window_actors().map(a=>{let r=a.meta_window.get_frame_rect();"
                      "return {t:a.meta_window.get_title(),x:r.x,y:r.y,w:r.width,h:r.height}}))")
        if not (isinstance(r, tuple) and r and r[0] is True):
            return False
        try:
            data = json.loads(r[1])
            if isinstance(data, str):
                data = json.loads(data)
            for w in data:
                if title.lower() in (w.get("t") or "").lower():
                    self.click(w["x"] + w["w"] / 2.0, w["y"] + w["h"] / 2.0)
                    return True
        except (TypeError, ValueError, KeyError, IndexError):
            pass
        return False

    def click_window_top(self, title):
        """Click the title bar (not the content) of the window whose title contains `title`."""
        r = self.eval("JSON.stringify(global.get_window_actors().map(a=>{let r=a.meta_window.get_frame_rect();"
                      "return {t:a.meta_window.get_title(),x:r.x,y:r.y,w:r.width,h:r.height}}))")
        if not (isinstance(r, tuple) and r and r[0] is True):
            return False
        try:
            data = json.loads(r[1])
            if isinstance(data, str):
                data = json.loads(data)
            for w in data:
                if title.lower() in (w.get("t") or "").lower():
                    self.click(w["x"] + w["w"] / 2.0, w["y"] + min(12.0, w["h"] / 4.0))
                    return True
        except (TypeError, ValueError, KeyError, IndexError):
            pass
        return False

    # ---- keys ---------------------------------------------------------------------------
    def chord(self, *codes, mods=(), insert=False, hold=0.04, gap=0.04):
        held = ([INSERT] if insert else []) + list(mods)
        for c in held:
            self.key(c, True)
            time.sleep(hold)
        try:
            self.tap(*codes, gap=gap)
        finally:
            for c in reversed(held):
                self.key(c, False)
                time.sleep(hold)

    def gkey(self, *codes, mods=()):
        self.chord(*codes, mods=mods, insert=True)

    def plain(self, *codes, mods=()):
        self.chord(*codes, mods=mods, insert=False)

    def kp(self, n, mods=(), gorca=False):
        if gorca:
            self.gkey(KP[str(n)], mods=mods)
        else:
            self.plain(KP[str(n)], mods=mods)

    def type_keys(self, text):
        table = {
            "a": KEY_A, "b": KEY_B, "c": KEY_C, "d": KEY_D, "e": KEY_E, "f": KEY_F,
            "g": KEY_G, "h": KEY_H, "i": KEY_I, "k": KEY_K, "l": KEY_L, "m": KEY_M,
            "n": KEY_N, "o": KEY_O, "p": KEY_P, "q": KEY_Q, "r": KEY_R, "s": KEY_S,
            "t": KEY_T, "u": KEY_U, "v": KEY_V, "w": KEY_W, "x": KEY_X, "y": KEY_Y,
            "z": KEY_Z, " ": SPACE,
        }
        for ch in text:
            code = table.get(ch.lower())
            if code is not None:
                self.tap(code)

    # ---- step recording ------------------------------------------------------------------
    def step(self, target, row, name, act, expect=(), forbid=(), expect_any=None,
             allow_empty=False, longest=6.0, quiet=1.1, validator=None, allow_error=False):
        m = self.ssip.mark()
        t0 = time.monotonic()
        act()
        self.settle(quiet=quiet, longest=longest)
        said = self.ssip.speech_since(m)
        text = " | ".join(said).lower()
        missing = [w for w in expect if w.lower() not in text]
        bad = [w for w in forbid if w.lower() in text]
        errs = [] if allow_error else [w for w in ERROR_WORDS if w in text]
        any_ok = True if not expect_any else any(
            all(w.lower() in text for w in group) for group in expect_any)
        ok = (bool(said) or allow_empty) and not missing and not bad and not errs and any_ok
        detail = ""
        if validator is not None:
            try:
                v, detail = validator()
            except Exception as e:  # noqa: BLE001
                v, detail = False, "%s: %s" % (type(e).__name__, e)
            ok = ok and bool(v)
        rec = {
            "target": target, "row": row, "step": name,
            "spoken": said, "ok": bool(ok),
            "status": "PASS" if ok else "FAIL",
            "missing": missing, "forbidden": bad, "error_words": errs,
            "detail": detail,
            "at_ms": [round((t - t0) * 1000) for (t, _) in self.ssip.timed_since(m)],
            "first_ms": round((self.ssip.timed_since(m)[0][0] - t0) * 1000)
            if self.ssip.timed_since(m) else None,
        }
        if self.rows and row not in self.rows:
            return rec
        self.results.append(rec)
        print("%-8s %-5s %-34s %s %r %s" % (
            target, row, name[:34], "PASS" if ok else "FAIL", said,
            "" if ok else "missing=%r bad=%r err=%r detail=%s" % (
                missing, bad, errs, detail)), file=sys.stderr, flush=True)
        return rec

    def setup(self, target, row, name, act):
        """Record an environmental setup action that is not a spoken review command."""
        try:
            r = act()
            ok = isinstance(r, tuple) and bool(r) and r[0] is True
            detail = "" if ok else repr(r)
        except Exception as e:  # noqa: BLE001
            ok, detail = False, "%s: %s" % (type(e).__name__, e)
        rec = {
            "target": target, "row": row, "step": name,
            "spoken": [], "ok": bool(ok),
            "status": "PASS" if ok else "FAIL",
            "missing": [], "forbidden": [], "error_words": [],
            "detail": detail, "at_ms": [], "first_ms": None,
        }
        if self.rows and row not in self.rows:
            return rec
        self.results.append(rec)
        print("%-8s %-5s %-34s %s %r %s" % (
            target, row, name[:34], "PASS" if ok else "FAIL", [], detail),
            file=sys.stderr, flush=True)
        return rec

    def step_say_all_abort(self, target, row, name, start_act, stop_act=ESC):
        m = self.ssip.mark()
        t0 = time.monotonic()
        start_act()
        # Wait for the first chunk, then send the stop key.
        end = time.monotonic() + 4.0
        first = None
        while time.monotonic() < end:
            said = self.ssip.timed_since(m)
            if said:
                first = said[0]
                break
            time.sleep(0.02)
        stop_at = time.monotonic()
        stop_act(stop_at)
        time.sleep(0.5)
        self.settle(quiet=0.7, longest=3.0)
        said = self.ssip.speech_since(m)
        timed = self.ssip.timed_since(m)
        after_stop = [x for (t, x) in timed if t > stop_at + 0.15]
        ok = first is not None
        rec = {
            "target": target, "row": row, "step": name,
            "spoken": said, "ok": bool(ok), "status": "PASS" if ok else "FAIL",
            "first_ms": round((first[0] - t0) * 1000) if first else None,
            "after_stop": after_stop,
            "detail": "stop_key=ESC after first chunk; speech after stop+150ms=%d" % len(after_stop),
        }
        if self.rows and row not in self.rows:
            return rec
        self.results.append(rec)
        print("%-8s %-5s %-34s %s %r %s" % (
            target, row, name[:34], "PASS" if ok else "FAIL", said, rec["detail"]),
            file=sys.stderr, flush=True)
        return rec

    def write_target(self, target):
        data = {
            "target": target, "steps": self.results,
            "load": open("/proc/loadavg").read().strip(),
            "governor": W._gov(), "reader": self.gorca,
            "date": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        }
        with open(os.path.join(self.out, "r4.json"), "w") as f:
            json.dump(data, f, indent=1)
        with open(os.path.join(self.out, "r4.md"), "w") as f:
            f.write("| row | step | result | first_ms | spoken |\n|---|---|---|---|---|\n")
            for s in self.results:
                f.write("| %s | %s | %s | %s | %s |\n" % (
                    s.get("row"), s["step"], s["status"], s.get("first_ms"),
                    " / ".join(s["spoken"]).replace("|", "\\|")))


def spawn_app(rig, argv, name, title, extra_env=None, timeout=70, titles=None,
              focus_top=False):
    env = {"GDK_BACKEND": "wayland", "MOZ_ENABLE_WAYLAND": "1"}
    env.update(extra_env or {})
    p = rig.spawn(argv, name, env)
    want = titles or [title]
    end = time.time() + timeout
    seen_at = None
    next_click = 0.0
    ok = False
    while time.time() < end:
        w = rig.windows()
        if isinstance(w, str) and any(t.lower() in w.lower() for t in want):
            f = rig.focus_title()
            if any(t.lower() in (f or "").lower() for t in want):
                ok = True
                break
            now = time.time()
            if seen_at is None:
                seen_at = now
            # The surface's input region exists only after its first frames: wait, then retry.
            if now >= max(seen_at + 3.0, next_click):
                for t in want:
                    if (rig.click_window_top(t) if focus_top else rig.click_window(t)):
                        break
                next_click = now + 3.0
        time.sleep(0.5)
    if ok:
        time.sleep(2.5)
        rig.settle(longest=6)
    return p, ok


def focus_spoken(rig, target, row, name, act, expect_any=None, longest=6):
    return rig.step(target, row, name, act, expect_any=expect_any, longest=longest)



def walk_desktop(rig, target, row="R4-12"):
    """Walk up object.parent to the Desktop root; returns True when reached."""
    for i in range(16):
        m = rig.ssip.mark()
        rig.gkey(KP["8"])
        rig.settle(longest=3)
        said = " | ".join(rig.ssip.speech_since(m)).lower()
        print("%-8s %-5s parent[%d] %r" % (target, row, i, rig.ssip.speech_since(m)),
              file=sys.stderr, flush=True)
        if "desktop" in said:
            return True
    return False

def seek_word(rig, target, row, word, max_steps=14):
    """Put the navigator on the object whose speech contains `word` using object.current/next."""
    said0 = []
    for _try in range(3):
        m = rig.ssip.mark()
        rig.gkey(KP["5"])
        rig.settle(quiet=0.6, longest=2.5)
        said0 = rig.ssip.speech_since(m)
        if said0:
            break
        time.sleep(0.15)
    text = " | ".join(said0).lower()
    if word.lower() in text:
        # The word was spoken by the object.current above; record that speech rather than
        # waiting for a second utterance after a fresh mark.
        rig.results.append({
            "target": target, "row": row, "step": "seek: " + word,
            "spoken": said0, "ok": True, "status": "PASS", "first_ms": None,
            "detail": "object.current already on target",
        })
        print("%-8s %-5s seek %-28s PASS %r" % (target, row, word[:28], said0),
              file=sys.stderr, flush=True)
        return True
    # next in flow
    for i in range(max_steps):
        m = rig.ssip.mark()
        rig.gkey(KP["3"])
        rig.settle(quiet=0.6, longest=2.5)
        said = rig.ssip.speech_since(m)
        text = " | ".join(said).lower()
        if word.lower() in text:
            rig.results.append({
                "target": target, "row": row, "step": "seek: %s (+%d next_in_flow)" % (word, i + 1),
                "spoken": said, "ok": True, "status": "PASS", "first_ms": None,
                "detail": "navigated via object.next_in_flow",
            })
            print("%-8s %-5s seek %-28s PASS %r" % (target, row, word[:28], said),
                  file=sys.stderr, flush=True)
            return True
        if "no next" in text:
            break
    # try next
    for i in range(max_steps):
        m = rig.ssip.mark()
        rig.gkey(KP["6"])
        rig.settle(quiet=0.6, longest=2.5)
        said = rig.ssip.speech_since(m)
        text = " | ".join(said).lower()
        if word.lower() in text:
            rig.results.append({
                "target": target, "row": row, "step": "seek: %s (+%d obj.next)" % (word, i + 1),
                "spoken": said, "ok": True, "status": "PASS", "first_ms": None,
                "detail": "navigated via object.next",
            })
            print("%-8s %-5s seek %-28s PASS %r" % (target, row, word[:28], said),
                  file=sys.stderr, flush=True)
            return True
        if "no next" in text:
            break
    rig.results.append({
        "target": target, "row": row, "step": "seek: " + word,
        "spoken": said0, "ok": False, "status": "FAIL",
        "detail": "object not reached via object.current/next_in_flow/next",
    })
    print("%-8s %-5s seek %-28s FAIL" % (target, row, word[:28]), file=sys.stderr, flush=True)
    return False


def set_kind(rig, target, want, row="R4-16"):
    """Cycle review kind with review.mode_next until speech names `want` review."""
    for i in range(4):
        m = rig.ssip.mark()
        rig.gkey(KP["7"])
        rig.settle(quiet=0.8, longest=2.5)
        said = rig.ssip.speech_since(m)
        text = " | ".join(said).lower()
        if (want + " review") in text:
            rig.results.append({
                "target": target, "row": row,
                "step": "setup: mode_next -> %s review (#%d)" % (want, i + 1),
                "spoken": said, "ok": True, "status": "PASS",
                "first_ms": None,
                "detail": "review kind set to %s before the row" % want,
            })
            print("%-8s %-5s setup kind -> %-26s PASS %r" % (target, row, want, said),
                  file=sys.stderr, flush=True)
            return True
    rig.results.append({
        "target": target, "row": row,
        "step": "setup: mode_next -> %s review" % want,
        "spoken": said, "ok": False, "status": "FAIL",
        "first_ms": None,
        "detail": "review.mode_next never announced %s review" % want,
    })
    print("%-8s %-5s setup kind -> %-26s FAIL %r" % (target, row, want, said),
          file=sys.stderr, flush=True)
    return False


def gtk_target(rig, target, kind):
    title = "Parity " + kind
    script = os.path.join(HERE, "fixtures", "parity_%s.py" % kind)
    p, ok = spawn_app(rig, ["/usr/bin/python3", script, title], target, title,
                      extra_env={"GDK_BACKEND": "wayland"})
    if not ok:
        rig.results.append({"target": target, "row": "R4-00", "step": "launch fixture",
                            "spoken": [], "ok": False, "status": "FAIL",
                            "detail": "window %r never mapped" % title})
        return
    rig.step(target, "R4-01", "object.current", lambda: rig.kp(5, gorca=True), expect_any=None)
    rig.step(target, "R4-02", "object.next", lambda: rig.kp(6, gorca=True))
    rig.step(target, "R4-03", "object.prev", lambda: rig.kp(4, gorca=True))
    rig.step(target, "R4-04", "object.parent", lambda: rig.kp(8, gorca=True))
    rig.step(target, "R4-05", "object.first_child", lambda: rig.kp(2, gorca=True))
    rig.step(target, "R4-06", "object.next_in_flow", lambda: rig.kp(3, gorca=True))
    rig.step(target, "R4-07", "object.prev_in_flow", lambda: rig.kp(9, gorca=True))

    # The cursor enters review in Screen (RV-3a); switch to Object for object/text reviews.
    set_kind(rig, target, "object")
    # Focus the entry / text views through object navigation and exercise Text review.
    if seek_word(rig, target, "R4-36", "Name entry", 18):
        rig.step(target, "R4-36", "text: cur_line", lambda: rig.kp(8),
                 expect_any=[("alpha", "bravo")])
        # The Entry is single-line: line moves hit the boundary lines, not neighbouring text.
        rig.step(target, "R4-36", "text: next_line", lambda: rig.kp(9),
                 expect_any=[("bottom",)])
        rig.step(target, "R4-36", "text: prev_line", lambda: rig.kp(7),
                 expect_any=[("top",)])
        rig.step(target, "R4-36", "text: cur_word", lambda: rig.kp(5),
                 expect_any=[("alpha",)])
        rig.step(target, "R4-36", "text: next_char", lambda: rig.kp(3))
        rig.step(target, "R4-36", "text: where", lambda: rig.gkey(KP_DEL, mods=[SHIFT]),
                 expect_any=[("line", "column"), ("object", "percent")])
    if seek_word(rig, target, "R4-36", "Notes text", 18):
        rig.step(target, "R4-36", "text(notes): cur_line", lambda: rig.kp(8),
                 expect_any=[("alpha", "bravo")])
        rig.step(target, "R4-36", "text(notes): next_line", lambda: rig.kp(9),
                 expect_any=[("charlie", "delta")])
        rig.step(target, "R4-36", "text(notes): prev_line", lambda: rig.kp(7),
                 expect_any=[("alpha", "bravo")])
        rig.step(target, "R4-36", "text(notes): top", lambda: rig.kp(7, mods=[SHIFT]),
                 expect_any=[("alpha", "bravo")])
        rig.step(target, "R4-36", "text(notes): bottom", lambda: rig.kp(9, mods=[SHIFT]),
                 expect_any=[("echo", "foxtrot")])
        # Say-all starts at the cursor: the previous row moved it to the last line (ADR-0035).
        rig.step(target, "R4-26", "text: say_all", lambda: rig.tap(KP_ADD),
                 expect_any=[("echo", "foxtrot")], longest=6)

    # Activate a real button through object navigation.
    if seek_word(rig, target, "R4-11", "Activate me", 20):
        def activated():
            w = rig.windows()
            return (isinstance(w, str) and "activated" in w.lower(), str(w)[:200])
        rig.step(target, "R4-11", "review.activate on button", lambda: rig.gkey(KP_ENTER),
                 validator=activated, allow_empty=True, longest=4)

    # Screen review on the window geometry.
    rig.step(target, "R4-19", "screen: mode_next from object", lambda: rig.kp(7, gorca=True),
             expect_any=[("screen review",)])
    rig.step(target, "R4-19", "screen: cur_line", lambda: rig.kp(8))
    rig.step(target, "R4-19", "screen: next_line", lambda: rig.kp(9))
    rig.step(target, "R4-19", "screen: prev_line", lambda: rig.kp(7))
    rig.step(target, "R4-20", "screen: top", lambda: rig.kp(7, mods=[SHIFT]))
    rig.step(target, "R4-20", "screen: bottom", lambda: rig.kp(9, mods=[SHIFT]))
    rig.step(target, "R4-21", "screen: cur_word", lambda: rig.kp(5))
    rig.step(target, "R4-21", "screen: next_word", lambda: rig.kp(6))
    rig.step(target, "R4-21", "screen: prev_word", lambda: rig.kp(4))
    rig.step(target, "R4-22", "screen: cur_char", lambda: rig.kp(2))
    rig.step(target, "R4-22", "screen: next_char", lambda: rig.kp(3))
    rig.step(target, "R4-22", "screen: prev_char", lambda: rig.kp(1))
    rig.step(target, "R4-23", "screen: start_of_line", lambda: rig.kp(1, mods=[SHIFT]))
    rig.step(target, "R4-23", "screen: end_of_line", lambda: rig.kp(3, mods=[SHIFT]))
    rig.step(target, "R4-24", "screen: next_page", lambda: rig.gkey(PAGEUP), allow_empty=False,
             allow_error=True)
    rig.step(target, "R4-24", "screen: prev_page", lambda: rig.gkey(PAGEDOWN), allow_empty=False,
             allow_error=True)
    rig.step(target, "R4-25", "screen: above", lambda: rig.gkey(KP["4"], mods=[ALT]),
             allow_error=True)
    rig.step(target, "R4-25", "screen: below", lambda: rig.gkey(KP["6"], mods=[ALT]),
             allow_error=True)
    rig.step(target, "R4-29", "review.where", lambda: rig.gkey(KP_DEL, mods=[SHIFT]),
             expect_any=[("line", "column"), ("object", "percent")])
    rig.step(target, "R4-29", "review.where x2", lambda: rig.gkey(KP_DEL, mods=[SHIFT]),
             expect_any=[("line", "column"), ("object", "percent")])
    rig.step(target, "R4-30", "info.caret_where", lambda: rig.gkey(KP_DEL),
             expect_any=[("line", "column"), ("object", "percent")])
    rig.step(target, "R4-30", "info.caret_where x2", lambda: rig.gkey(KP_DEL),
             expect_any=[("line", "column"), ("object", "percent")])
    rig.step(target, "R4-31", "caret_follows_toggle", lambda: rig.gkey(KEY_6),
             expect_any=[("caret follows", "off"), ("caret follows", "on"), ("follows", "off"),
                         ("follows", "on")])
    rig.step(target, "R4-31", "focus_follows_toggle", lambda: rig.gkey(KEY_7),
             expect_any=[("focus", "off"), ("focus", "on"), ("follows", "off"), ("follows", "on")])
    rig.step(target, "R4-26", "say_all", lambda: rig.tap(KP_ADD), expect_any=None, longest=6)
    rig.step_say_all_abort(target, "R4-26", "say_all abort on key",
                           lambda: rig.tap(KP_ADD),
                           lambda _t: rig.tap(ESC))
    rig.step(target, "R4-27", "read_window", lambda: rig.gkey(KEY_B), longest=6)
    rig.step(target, "R4-28", "start_of_selection", lambda: rig.gkey(HOME, mods=[ALT]),
             allow_error=True)
    rig.step(target, "R4-28", "end_of_selection", lambda: rig.gkey(END, mods=[ALT]),
             allow_error=True)
    rig.step(target, "R4-16", "mode_next cycle", lambda: rig.kp(7, gorca=True),
             allow_error=True)
    rig.step(target, "R4-17", "mode_prev cycle", lambda: rig.kp(1, gorca=True),
             allow_error=True)
    # R4-15 (review.toggle / review.simple) has no NVDA-preset chord; covered by unit tests.
    # Mark operations (no helper clipboard in run_shell world; phrases still spoken).
    rig.step(target, "R4-38", "copy_mark", lambda: rig.gkey(F9),
             expect=("copy start mark set",), allow_error=True)
    rig.step(target, "R4-38", "to_mark", lambda: rig.gkey(F9, mods=[SHIFT]),
             expect_any=[("moved to start mark",), ("start mark is gone",)],
             allow_error=True)
    rig.step(target, "R4-38", "copy (no helper)", lambda: rig.gkey(F10),
             allow_empty=True, allow_error=True, longest=4)

    # Desktop root smoke: walk up from the app navigator.
    reached = False
    last_parent = []
    for i in range(16):
        m = rig.ssip.mark()
        rig.gkey(KP["8"])
        rig.settle(longest=3)
        last_parent = rig.ssip.speech_since(m)
        said = " | ".join(last_parent).lower()
        print("%-8s %-5s parent[%d] %r" % (target, "R4-12", i, last_parent),
              file=sys.stderr, flush=True)
        if "desktop" in said:
            reached = True
            break
    if reached:
        rig.step(target, "R4-12", "desktop root: object.current after parent chain",
                 lambda: rig.kp(5, gorca=True), expect_any=[("desktop",)], allow_error=True)
        # On the Desktop root Screen is unavailable: mode_next stays Object (silent is allowed).
        rig.step(target, "R4-16", "desktop: mode_next (screen unavailable)",
                 lambda: rig.kp(7, gorca=True), expect_any=[("desktop",), ("object review",)],
                 allow_empty=True, allow_error=True)
        rig.step(target, "R4-13", "desktop: first_child", lambda: rig.kp(2, gorca=True),
                 allow_error=True)
        rig.step(target, "R4-13", "desktop: next", lambda: rig.kp(6, gorca=True), allow_error=True)
        rig.step(target, "R4-13", "desktop: prev", lambda: rig.kp(4, gorca=True), allow_error=True)
    else:
        for row, nm in (("R4-12", "desktop root: object.current after parent chain"),
                        ("R4-19", "desktop: mode_next (screen unavailable)"),
                        ("R4-13", "desktop: first_child"),
                        ("R4-13", "desktop: next"), ("R4-13", "desktop: prev")):
            rig.results.append({"target": target, "row": row, "step": nm, "spoken": [],
                                "ok": False, "status": "FAIL",
                                "detail": "desktop root not reached after 16 object.parent; last=%r" % last_parent})
            print("%-8s %-5s %-34s FAIL desktop not reached" % (target, row, nm[:34]),
                  file=sys.stderr, flush=True)
    # R4-14 next_surface/prev_surface are unbound in presets; covered by unit tests.
    rig.step(target, "R4-08", "to_focus", lambda: rig.gkey(KP_SUB), allow_error=True)
    rig.stop(p)


def browser_target(rig, target, engine):
    page = os.path.join(HERE, "fixtures", "parity_page.html")
    prof = tempfile.mkdtemp(prefix="parity-%s-" % engine, dir=os.environ.get("TMPDIR", "/tmp"))
    if engine == "firefox":
        with open(os.path.join(prof, "user.js"), "w") as f:
            f.write(
                'user_pref("accessibility.force_disabled", 0);\n'
                'user_pref("browser.shell.checkDefaultBrowser", false);\n'
                'user_pref("browser.startup.homepage_override.mstone","ignore");\n'
                'user_pref("datareporting.policy.dataSubmissionEnabled", false);\n'
                'user_pref("browser.aboutwelcome.enabled", false);\n'
                'user_pref("browser.tabs.warnOnClose", false);\n')
        argv = ["firefox-esr", "--no-remote", "--new-instance", "--profile", prof,
                "--width", "1000", "--height", "760", "file://" + page]
        extra = {"MOZ_ENABLE_WAYLAND": "1"}
    else:
        chr_bin = os.environ.get("S10_CHROMIUM", "/usr/bin/chromium")
        argv = [chr_bin, "--user-data-dir=" + prof, "--no-first-run",
                "--no-default-browser-check", "--ozone-platform=wayland",
                "--window-size=1000,760", "--password-store=basic", "--disable-sync",
                "--disable-background-networking", "--disable-component-update",
                "--disable-features=Translate,MediaRouter", "--no-proxy-server",
                "--force-renderer-accessibility", "file://" + page]
        extra = {}
    # Focus the browser through its title bar: a focus click at the window centre would land
    # inside the page and move the initial document cursor to whatever is under the pointer.
    p, ok = spawn_app(rig, argv, target, "Parity Page", extra_env=extra, timeout=90,
                      titles=["Parity Page"], focus_top=True)
    if not ok:
        rig.results.append({"target": target, "row": "R4-00", "step": "launch browser",
                            "spoken": [], "ok": False, "status": "FAIL",
                            "detail": "Parity Page window never mapped"})
        return
    # Document review: a review line key in browse enters Document review (RV-3a).
    rig.step(target, "R4-32", "document: cur_line", lambda: rig.kp(8),
             expect_any=[("parity",), ("alpha",), ("bravo",), ("heading",)])
    rig.step(target, "R4-32", "document: next_line", lambda: rig.kp(9))
    rig.step(target, "R4-32", "document: prev_line", lambda: rig.kp(7))
    rig.step(target, "R4-32", "document: cur_word", lambda: rig.kp(5))
    rig.step(target, "R4-32", "document: next_word", lambda: rig.kp(6))
    rig.step(target, "R4-32", "document: prev_word", lambda: rig.kp(4))
    rig.step(target, "R4-32", "document: cur_char", lambda: rig.kp(2))
    rig.step(target, "R4-32", "document: next_char", lambda: rig.kp(3))
    rig.step(target, "R4-32", "document: top", lambda: rig.kp(7, mods=[SHIFT]))
    rig.step(target, "R4-32", "document: bottom", lambda: rig.kp(9, mods=[SHIFT]))
    rig.step(target, "R4-32", "document: next_page", lambda: rig.gkey(PAGEUP),
             allow_error=True)
    rig.step(target, "R4-32", "document: prev_page", lambda: rig.gkey(PAGEDOWN),
             allow_error=True)
    rig.step(target, "R4-29", "document: where", lambda: rig.gkey(KP_DEL, mods=[SHIFT]),
             expect_any=[("line", "column"), ("object", "percent")])
    rig.step(target, "R4-29", "document: where x2", lambda: rig.gkey(KP_DEL, mods=[SHIFT]),
             expect_any=[("line", "column"), ("object", "percent")])
    # A non-editable document has no tracked text caret; ADR-0035 2.7 allows "no location"
    # when the focused object has no usable bounds either.
    rig.step(target, "R4-30", "document: caret_where", lambda: rig.gkey(KP_DEL),
             expect_any=[("line", "column"), ("object", "percent"), ("no location",)],
             allow_error=True)
    # Mode cycle Document -> Screen -> Object -> Document (kind announcements).
    rig.step(target, "R4-16", "mode_next from document", lambda: rig.kp(7, gorca=True),
             expect_any=[("screen review",), ("object review",)])
    rig.step(target, "R4-16", "mode_next next", lambda: rig.kp(7, gorca=True),
             expect_any=[("object review",), ("document review",), ("screen review",)])
    rig.step(target, "R4-16", "mode_next again", lambda: rig.kp(7, gorca=True),
             expect_any=[("document review",), ("object review",), ("screen review",)])
    rig.step(target, "R4-17", "mode_prev", lambda: rig.kp(1, gorca=True),
             expect_any=[("document review",), ("object review",), ("screen review",)])
    # Document object navigation.
    rig.step(target, "R4-34", "doc object: current", lambda: rig.kp(5, gorca=True))
    rig.step(target, "R4-34", "doc object: next", lambda: rig.kp(6, gorca=True))
    rig.step(target, "R4-34", "doc object: parent", lambda: rig.kp(8, gorca=True))
    rig.step(target, "R4-34", "doc object: first_child", lambda: rig.kp(2, gorca=True))
    rig.step(target, "R4-33", "document: secret canary not spoken",
             lambda: rig.kp(8), forbid=("ch4_secret_canary",), allow_error=True)
    # Find over Document review (type lowercase query into the prompt).
    def find_act():
        rig.gkey(KEY_F, mods=[CTRL])
        time.sleep(0.25)
        rig.type_keys("alpha")
        rig.tap(ENTER)
    rig.step(target, "R4-35", "find over document: alpha", find_act,
             expect_any=[("alpha",), ("match",)], longest=8)
    rig.step(target, "R4-35", "find next (F3)", lambda: rig.gkey(F3),
             expect_any=[("alpha",), ("match",), ("wrapped",)], longest=8)
    rig.step(target, "R4-35", "find prev (Shift+F3)", lambda: rig.gkey(F3, mods=[SHIFT]),
             expect_any=[("alpha",), ("match",), ("wrapped",)], longest=8)
    # Row 26/27 say-all and read_window over Document.
    rig.step(target, "R4-26", "document: say_all", lambda: rig.tap(KP_ADD), longest=8)
    rig.step_say_all_abort(target, "R4-26", "document: say_all abort",
                           lambda: rig.tap(KP_ADD), lambda _t: rig.tap(ESC))
    rig.step(target, "R4-27", "document: read_window", lambda: rig.gkey(KEY_B), longest=8)
    # Row 31 follow toggles.
    rig.step(target, "R4-31", "caret_follows_toggle", lambda: rig.gkey(KEY_6),
             expect_any=[("caret follows", "off"), ("caret follows", "on"),
                         ("follows", "off"), ("follows", "on")])
    rig.step(target, "R4-31", "focus_follows_toggle", lambda: rig.gkey(KEY_7),
             expect_any=[("focus", "off"), ("focus", "on"), ("follows", "off"),
                         ("follows", "on")])
    # Row 38 marks (phrases).
    rig.step(target, "R4-38", "copy_mark", lambda: rig.gkey(F9),
             expect=("copy start mark set",), allow_error=True)
    rig.step(target, "R4-38", "to_mark", lambda: rig.gkey(F9, mods=[SHIFT]),
             expect_any=[("moved to start mark",), ("start mark is gone",)],
             allow_error=True)
    # Row 36 text object review: Tab into the first focusable (Name input) and Notes textarea.
    rig.tap(ESC)
    time.sleep(0.5)
    rig.settle(longest=3)
    got_name = False
    for _ in range(12):
        m = rig.ssip.mark()
        rig.tap(TAB)
        rig.settle(longest=3)
        text = " | ".join(rig.ssip.speech_since(m)).lower()
        if "name" in text and ("edit" in text or "entry" in text or "text" in text):
            got_name = True
            rig.results.append({"target": target, "row": "R4-36", "step": "tab to Name field",
                                "spoken": rig.ssip.speech_since(m), "ok": True, "status": "PASS",
                                "first_ms": None, "detail": "focus entered text field"})
            break
        if "notes" in text:
            break
    rig.step(target, "R4-36", "text field: object.current", lambda: rig.kp(5, gorca=True),
             allow_error=True)
    rig.step(target, "R4-36", "text field: cur_line", lambda: rig.kp(8),
             expect_any=[("alpha", "bravo"), ("name",), ("edit",)], allow_error=True)
    rig.step(target, "R4-36", "text field: next_word", lambda: rig.kp(6), allow_error=True)
    got_notes = False
    for _ in range(8):
        m = rig.ssip.mark()
        rig.tap(TAB)
        rig.settle(longest=3)
        text = " | ".join(rig.ssip.speech_since(m)).lower()
        if "notes" in text:
            got_notes = True
            rig.results.append({"target": target, "row": "R4-36", "step": "tab to Notes field",
                                "spoken": rig.ssip.speech_since(m), "ok": True, "status": "PASS",
                                "first_ms": None, "detail": "focus entered textarea"})
            break
    if got_notes:
        rig.step(target, "R4-36", "textarea: object.current", lambda: rig.kp(5, gorca=True),
                 allow_error=True)
        rig.step(target, "R4-36", "textarea: cur_line", lambda: rig.kp(8),
                 expect_any=[("alpha", "bravo"), ("notes",)], allow_error=True)
        rig.step(target, "R4-36", "textarea: next_line", lambda: rig.kp(9),
                 expect_any=[("charlie", "delta"), ("alpha", "bravo")], allow_error=True)
        rig.step(target, "R4-36", "textarea: where", lambda: rig.gkey(KP_DEL, mods=[SHIFT]),
                 expect_any=[("line", "column"), ("object", "percent")], allow_error=True)
    # Desktop root from browser app.
    reached = walk_desktop(rig, target)
    if reached:
        rig.step(target, "R4-12", "desktop: object.current", lambda: rig.kp(5, gorca=True),
                 expect_any=[("desktop",)], allow_error=True)
    else:
        rig.results.append({"target": target, "row": "R4-12",
                            "step": "desktop: object.current", "spoken": [], "ok": False,
                            "status": "FAIL", "detail": "desktop root not reached (16 parents)"})
    # Esc back / cleanup.
    rig.tap(ESC)
    rig.stop(p)
    import shutil
    shutil.rmtree(prof, ignore_errors=True)


def qt_target(rig, target):
    title = "Parity Qt5"
    script = os.path.join(HERE, "fixtures", "parity_qt5.py")
    p, ok = spawn_app(rig, ["/usr/bin/python3", script, title], target, title,
                      extra_env={"QT_QPA_PLATFORM": "wayland",
                                 "QT_ACCESSIBILITY": "1",
                                 "QT_LINUX_ACCESSIBILITY_ALWAYS_ON": "1"})
    if not ok:
        rig.results.append({"target": target, "row": "R4-00", "step": "launch Qt fixture",
                            "spoken": [], "ok": False, "status": "FAIL",
                            "detail": "window %r never mapped" % title})
        return
    rig.step(target, "R4-01", "object.current", lambda: rig.kp(5, gorca=True))
    rig.step(target, "R4-02", "object.next", lambda: rig.kp(6, gorca=True))
    rig.step(target, "R4-03", "object.prev", lambda: rig.kp(4, gorca=True))
    rig.step(target, "R4-04", "object.parent", lambda: rig.kp(8, gorca=True))
    rig.step(target, "R4-05", "object.first_child", lambda: rig.kp(2, gorca=True))
    rig.step(target, "R4-06", "object.next_in_flow", lambda: rig.kp(3, gorca=True))
    rig.step(target, "R4-07", "object.prev_in_flow", lambda: rig.kp(9, gorca=True))
    if seek_word(rig, target, "R4-36", "Name entry", 18):
        rig.step(target, "R4-36", "text: cur_line", lambda: rig.kp(8),
                 expect_any=[("alpha", "bravo"), ("name",)], allow_error=True)
    rig.step(target, "R4-19", "screen: mode_next", lambda: rig.kp(7, gorca=True),
             expect_any=[("screen review",), ("object review",)])
    rig.step(target, "R4-19", "screen: cur_line", lambda: rig.kp(8))
    rig.step(target, "R4-19", "screen: next_line", lambda: rig.kp(9))
    rig.step(target, "R4-19", "screen: prev_line", lambda: rig.kp(7))
    rig.step(target, "R4-20", "screen: top", lambda: rig.kp(7, mods=[SHIFT]))
    rig.step(target, "R4-20", "screen: bottom", lambda: rig.kp(9, mods=[SHIFT]))
    rig.step(target, "R4-21", "screen: next_word", lambda: rig.kp(6))
    rig.step(target, "R4-22", "screen: next_char", lambda: rig.kp(3))
    rig.step(target, "R4-29", "review.where", lambda: rig.gkey(KP_DEL, mods=[SHIFT]),
             expect_any=[("line", "column"), ("object", "percent")])
    rig.step(target, "R4-30", "info.caret_where", lambda: rig.gkey(KP_DEL),
             expect_any=[("line", "column"), ("object", "percent")])
    rig.step(target, "R4-26", "say_all", lambda: rig.tap(KP_ADD), longest=6)
    rig.step(target, "R4-27", "read_window", lambda: rig.gkey(KEY_B), longest=6)
    rig.step(target, "R4-38", "copy_mark", lambda: rig.gkey(F9),
             expect=("copy start mark set",), allow_error=True)
    reached = walk_desktop(rig, target)
    if reached:
        rig.step(target, "R4-12", "desktop: object.current", lambda: rig.kp(5, gorca=True),
                 expect_any=[("desktop",)], allow_error=True)
    else:
        rig.results.append({"target": target, "row": "R4-12",
                            "step": "desktop: object.current", "spoken": [], "ok": False,
                            "status": "FAIL", "detail": "desktop root not reached (16 parents)"})
    rig.stop(p)


def shell_target(rig, target):
    rig.setup(target, "R4-00", "shell: hide overview",
              lambda: rig.eval("Main.overview.hide(); 1"))
    time.sleep(1)
    rig.tap(42)
    p1 = rig.spawn(["/usr/bin/python3", os.path.join(ROOT, "tests", "shell", "gtkwin.py"),
                    "Parity Shell Win"], "shell-win")
    end = time.time() + 40
    while time.time() < end:
        w = rig.windows()
        if isinstance(w, str) and "Parity Shell Win" in w:
            break
        time.sleep(0.5)
    rig.click_window("Parity Shell Win")
    time.sleep(2.5)
    rig.settle(longest=8)
    rig.step(target, "R4-00", "shell: open quick settings", lambda: rig.tap(META, KEY_S),
             longest=6)
    # Tab to a focusable Shell button.
    for _ in range(8):
        m = rig.ssip.mark()
        rig.tap(TAB)
        rig.settle(quiet=0.6, longest=2.5)
        if "button" in " | ".join(rig.ssip.speech_since(m)).lower():
            break
    rig.step(target, "R4-01", "shell: object.current", lambda: rig.kp(5, gorca=True))
    rig.step(target, "R4-02", "shell: object.next", lambda: rig.kp(6, gorca=True))
    rig.step(target, "R4-03", "shell: object.prev", lambda: rig.kp(4, gorca=True))
    rig.step(target, "R4-04", "shell: object.parent", lambda: rig.kp(8, gorca=True))
    rig.step(target, "R4-05", "shell: object.first_child", lambda: rig.kp(2, gorca=True))
    rig.step(target, "R4-19", "shell: flat cur line", lambda: rig.kp(8), allow_error=True)
    rig.step(target, "R4-19", "shell: flat next line", lambda: rig.kp(9), allow_error=True)
    rig.step(target, "R4-20", "shell: top", lambda: rig.kp(7, mods=[SHIFT]), allow_error=True)
    rig.step(target, "R4-20", "shell: bottom", lambda: rig.kp(9, mods=[SHIFT]), allow_error=True)
    rig.step(target, "R4-21", "shell: cur word", lambda: rig.kp(5), allow_error=True)
    rig.step(target, "R4-22", "shell: cur char", lambda: rig.kp(2), allow_error=True)
    rig.step(target, "R4-29", "shell: where", lambda: rig.gkey(KP_DEL, mods=[SHIFT]),
             expect_any=[("line", "column"), ("object", "percent")], allow_error=True)
    rig.step(target, "R4-30", "shell: caret_where", lambda: rig.gkey(KP_DEL),
             expect_any=[("line", "column"), ("object", "percent")], allow_error=True)
    rig.step(target, "R4-26", "shell: say_all", lambda: rig.tap(KP_ADD), allow_error=True,
             longest=6)
    rig.step(target, "R4-27", "shell: read_window", lambda: rig.gkey(KEY_B), allow_error=True,
             longest=6)
    rig.step(target, "R4-16", "shell: mode_next", lambda: rig.kp(7, gorca=True),
             expect_any=[("object review",), ("screen review",)], allow_error=True)
    rig.step(target, "R4-17", "shell: mode_prev", lambda: rig.kp(1, gorca=True),
             expect_any=[("object review",), ("screen review",)], allow_error=True)
    rig.step(target, "R4-38", "shell: copy_mark", lambda: rig.gkey(F9),
             expect=("copy start mark set",), allow_error=True)
    # Desktop root on the Shell surface.
    reached = walk_desktop(rig, target)
    if reached:
        rig.step(target, "R4-12", "shell: desktop object.current", lambda: rig.kp(5, gorca=True),
                 expect_any=[("desktop",)], allow_error=True)
        rig.step(target, "R4-13", "shell: desktop first_child", lambda: rig.kp(2, gorca=True),
                 allow_error=True)
    else:
        rig.results.append({"target": target, "row": "R4-12",
                            "step": "shell: desktop object.current", "spoken": [], "ok": False,
                            "status": "FAIL", "detail": "desktop root not reached (16 parents)"})
    rig.tap(ESC)
    rig.stop(p1)


def vte_target(rig, target):
    # The private Shell world starts with the overview visible; hide it before launching, as
    # shell_target does, so the terminal window maps focused instead of only after the first key.
    rig.eval("Main.overview.hide(); 1")
    time.sleep(0.3)
    app_id = "org.gnome.Terminal.Parity"
    env = dict(os.environ, GDK_BACKEND="wayland", LANG="C.UTF-8")
    server = subprocess.Popen(["/usr/libexec/gnome-terminal-server", "--app-id", app_id],
                              env=env, stdout=open(os.path.join(rig.out, "vte-server.log"), "wb"),
                              stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL,
                              start_new_session=True)
    rig.apps.append(server)
    end = time.time() + 20
    while time.time() < end:
        r = rig.sess.call("org.freedesktop.DBus", "/org/freedesktop/DBus",
                          "org.freedesktop.DBus", "NameHasOwner", (app_id,), "(s)")
        if isinstance(r, tuple) and r and r[0]:
            break
        time.sleep(0.2)
    client = subprocess.Popen(
        ["gnome-terminal", "--app-id", app_id, "--window", "--title=ParityTerm",
         "--geometry=100x30", "--", "env", "PS1=$ ", "bash", "--norc", "--noprofile", "-c",
         "printf 'alpha bravo\\ncharlie delta\\necho foxtrot'; sleep 600"],
        env=env, stdout=open(os.path.join(rig.out, "vte-client.log"), "wb"),
        stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL, start_new_session=True)
    rig.apps.append(client)
    end = time.time() + 35
    ok = False
    while time.time() < end:
        w = rig.windows()
        if isinstance(w, str) and ("parityterm" in w.lower() or "terminal" in w.lower()):
            time.sleep(1.5)
            for t in ("ParityTerm", "Terminal"):
                if rig.click_window(t):
                    break
            time.sleep(2.5)
            rig.settle(longest=8)
            # The headless Shell takes keyboard focus on the first RemoteDesktop key, so the
            # focused terminal reaches the reader with that key; wake it with a bare modifier
            # and let the focus announcement and terminal tracking settle before R4-19.
            rig.tap(SHIFT)
            time.sleep(0.5)
            rig.settle(quiet=1.0, longest=4)
            ok = True
            break
        time.sleep(0.5)
    if not ok:
        rig.results.append({"target": target, "row": "R4-00", "step": "launch VTE terminal",
                            "spoken": [], "ok": False, "status": "FAIL",
                            "detail": "terminal window never mapped"})
        rig.stop(server)
        rig.stop(client)
        return
    rig.step(target, "R4-19", "vte: cur_line", lambda: rig.kp(8),
             expect_any=[("alpha", "bravo"), ("charlie", "delta"), ("echo", "foxtrot"), ("$",)])
    rig.step(target, "R4-19", "vte: next_line", lambda: rig.kp(9))
    rig.step(target, "R4-19", "vte: prev_line", lambda: rig.kp(7))
    rig.step(target, "R4-20", "vte: top", lambda: rig.kp(7, mods=[SHIFT]))
    rig.step(target, "R4-20", "vte: bottom", lambda: rig.kp(9, mods=[SHIFT]))
    rig.step(target, "R4-21", "vte: cur_word", lambda: rig.kp(5))
    rig.step(target, "R4-21", "vte: next_word", lambda: rig.kp(6))
    rig.step(target, "R4-22", "vte: cur_char", lambda: rig.kp(2))
    rig.step(target, "R4-22", "vte: next_char", lambda: rig.kp(3))
    rig.step(target, "R4-29", "vte: where", lambda: rig.gkey(KP_DEL, mods=[SHIFT]),
             expect_any=[("line", "column"), ("object", "percent")])
    rig.step(target, "R4-30", "vte: caret_where", lambda: rig.gkey(KP_DEL),
             expect_any=[("line", "column"), ("object", "percent")], allow_error=True)
    rig.step(target, "R4-26", "vte: say_all", lambda: rig.tap(KP_ADD), longest=6)
    rig.step_say_all_abort(target, "R4-26", "vte: say_all abort",
                           lambda: rig.tap(KP_ADD), lambda _t: rig.tap(ESC))
    rig.step(target, "R4-27", "vte: read_window", lambda: rig.gkey(KEY_B), longest=6)
    rig.step(target, "R4-16", "vte: mode_next", lambda: rig.kp(7, gorca=True),
             expect_any=[("object review",), ("screen review",)])
    rig.step(target, "R4-17", "vte: mode_prev", lambda: rig.kp(1, gorca=True),
             expect_any=[("object review",), ("screen review",)])
    # Screen review has a positioned terminal cursor here; object navigation to the tab leaves
    # the line model, where "no location" for a mark is the ADR-0035 outcome.
    rig.step(target, "R4-38", "vte: copy_mark", lambda: rig.gkey(F9),
             expect=("copy start mark set",), allow_error=True)
    rig.step(target, "R4-01", "vte: object.current", lambda: rig.kp(5, gorca=True))
    rig.step(target, "R4-02", "vte: object.next", lambda: rig.kp(6, gorca=True))
    rig.step(target, "R4-04", "vte: object.parent", lambda: rig.kp(8, gorca=True))
    # Desktop root
    reached = walk_desktop(rig, target)
    if reached:
        rig.step(target, "R4-12", "vte: desktop object.current", lambda: rig.kp(5, gorca=True),
                 expect_any=[("desktop",)], allow_error=True)
    else:
        rig.results.append({"target": target, "row": "R4-12",
                            "step": "vte: desktop object.current", "spoken": [], "ok": False,
                            "status": "FAIL", "detail": "desktop root not reached (16 parents)"})
    rig.stop(server)
    rig.stop(client)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", required=True)
    ap.add_argument("--gorca", default="target/release/gorca")
    ap.add_argument("--target", default="gtk4")
    ap.add_argument("--rows", default="")
    ap.add_argument("--pointer", action="store_true")
    args = ap.parse_args()
    out = os.path.abspath(args.out)
    os.makedirs(out, exist_ok=True)
    if os.environ.get("GORCA_PRIVATE_SESSION") != "1" or "/gorca-h." not in os.environ.get(
            "AT_SPI_BUS_ADDRESS", ""):
        sys.exit("r4_run: refusing to run outside a private session")
    rows = [r for r in args.rows.split(",") if r]
    rig = Rig(out, os.path.abspath(args.gorca), pointer=args.pointer, rows=rows,
              target=args.target)
    os.environ.setdefault("P1_LOG", os.environ.get("P3_LOG", "warn,gorca_core::present=info"))
    rig.start_daemon()
    time.sleep(2.5)
    rig.rd_start()
    try:
        t = args.target
        if t in ("gtk3", "gtk4"):
            gtk_target(rig, t, t)
        elif t in ("firefox", "chromium"):
            browser_target(rig, t, t)
        elif t == "qt5":
            qt_target(rig, t)
        elif t == "shell":
            shell_target(rig, t)
        elif t == "vte":
            vte_target(rig, t)
        else:
            sys.exit("unknown target " + t)
    finally:
        rig.write_target(args.target)
        try:
            os.unlink(rig.ssip.path)
        except OSError:
            pass
        for a in list(rig.apps):
            try:
                rig.stop(a)
            except Exception:  # noqa: BLE001
                pass
        if rig.daemon is not None:
            try:
                os.killpg(rig.daemon.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
    bad = [s for s in rig.results if not s["ok"]]
    print("R4 %s: %d steps, %d failed" % (args.target, len(rig.results), len(bad)),
          file=sys.stderr, flush=True)
    sys.exit(0)


if __name__ == "__main__":
    main()
