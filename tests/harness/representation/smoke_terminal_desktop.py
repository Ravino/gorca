#!/usr/bin/python3
"""Private-session representation smoke for native, desktop and terminal scopes.

Run inside the private Shell world (never the live session):

    tests/shell/run_shell.sh -- /usr/bin/python3 \
        tests/harness/representation/smoke_terminal_desktop.py \
        --out OUTDIR --gorca target/debug/gorca

A real GTK4 window verifies non-zero coverage, a content-map chooser with cells and a related
chooser in Focus mode using the shipped default bindings. A real VTE terminal verifies that the
terminal privacy exclusion (X-7 off) is reported clearly for coverage, content map and related
instead of zero counts or a generic empty result. Writes OUTDIR/smoke.json and exits 1 on failure.
"""
import argparse
import json
import os
import signal
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
sys.path.insert(0, os.path.join(ROOT, "tests", "shell"))
import p1_wired as W  # noqa: E402

INSERT, ALT, SHIFT, ESC = 110, 56, 42, 1
KEY_C, KEY_M, KEY_R = 46, 50, 19
KEY_TAB, KEY_KP_UP = 15, 72


class SmokeRig(W.Rig):
    """p1_wired rig with click settling and gorca modifier chords."""

    def click(self, x=640.0, y=420.0):
        S_ = "org.gnome.Mutter.RemoteDesktop.Session"
        self.sess.call("org.gnome.Mutter.RemoteDesktop", self.rd, S_, "NotifyPointerMotionRelative",
                       (-5000.0, -5000.0), "(dd)")
        time.sleep(0.08)
        self.sess.call("org.gnome.Mutter.RemoteDesktop", self.rd, S_, "NotifyPointerMotionRelative",
                       (x, y), "(dd)")
        time.sleep(0.08)
        self.sess.call("org.gnome.Mutter.RemoteDesktop", self.rd, S_, "NotifyPointerButton",
                       (272, True), "(ib)")
        time.sleep(0.04)
        self.sess.call("org.gnome.Mutter.RemoteDesktop", self.rd, S_, "NotifyPointerButton",
                       (272, False), "(ib)")
        time.sleep(0.1)

    def chord(self, code, mods=(), hold=0.04, gap=0.04):
        held = [INSERT] + list(mods)
        for c in held:
            self.key(c, True)
            time.sleep(hold)
        try:
            self.tap(code, gap=gap)
        finally:
            for c in reversed(held):
                self.key(c, False)
                time.sleep(hold)


def speech_text(items):
    return " | ".join(items)


def run_step(rig, name, chords, expect, forbid=(), retries=0, wait=0.0):
    """Run one chord attempt; optionally retry after a worker wait and return every phrase."""
    phrases = []
    got = []
    for attempt in range(retries + 1):
        if attempt:
            time.sleep(wait)
        mark = rig.ssip.mark()
        chords()
        rig.settle(quiet=1.0, longest=6.0)
        got = rig.ssip.speech_since(mark)
        phrases.extend(got)
        low = speech_text(got).lower()
        if all(word.lower() in low for word in expect):
            break
    low = speech_text(got).lower()
    missing = [w for w in expect if w.lower() not in low]
    bad = [w for w in forbid if w.lower() in low]
    ok = not missing and not bad
    rec = {
        "name": name,
        "ok": ok,
        "spoken": phrases,
        "missing": missing,
        "forbidden": bad,
    }
    print("%-34s %s %r" % (name, "PASS" if ok else "FAIL", phrases), flush=True)
    return rec


def click_window_near_top(rig, title, fx=120.0, fy=70.0):
    r = rig.eval("JSON.stringify(global.get_window_actors().map(a=>{let r=a.meta_window.get_frame_rect();"
                 "return {t:a.meta_window.get_title(),x:r.x,y:r.y,w:r.width,h:r.height}}))")
    try:
        for w in json.loads(r[1]):
            if title.lower() in (w["t"] or "").lower():
                rig.click(w["x"] + fx, w["y"] + fy)
                return True
    except (TypeError, ValueError, KeyError, IndexError):
        pass
    return False


def launch_gtk(rig):
    p = rig.spawn(["/usr/bin/python3", os.path.join(HERE, "smoke_gtk4.py")], "gtk4")
    end = time.time() + 60
    while time.time() < end:
        w = rig.windows()
        if isinstance(w, str) and "Representation Smoke" in w:
            break
        time.sleep(0.4)
    time.sleep(1.5)
    # Click near the top edge so focus lands on the first button, not a middle row.
    if not click_window_near_top(rig, "Representation Smoke"):
        rig.click_window("Representation Smoke")
    time.sleep(1.0)
    # Grow the lazy focus sibling window (1 before + 6 after): Tab across the list once.
    for _ in range(8):
        rig.tap(KEY_TAB, gap=0.04)
        time.sleep(0.18)
    time.sleep(0.8)
    rig.settle(quiet=1.0, longest=5)
    return p


def launch_terminal(rig):
    app_id = "org.gnome.Terminal.RepSmoke"
    env = dict(os.environ, GDK_BACKEND="wayland", LANG="C.UTF-8")
    server = rig.spawn(["/usr/libexec/gnome-terminal-server", "--app-id", app_id], "vte-server", env)
    end = time.time() + 20
    while time.time() < end:
        r = rig.sess.call("org.freedesktop.DBus", "/org/freedesktop/DBus",
                          "org.freedesktop.DBus", "NameHasOwner", (app_id,), "(s)")
        if isinstance(r, tuple) and r and r[0]:
            break
        time.sleep(0.2)
    client = rig.spawn(
        ["gnome-terminal", "--app-id", app_id, "--window", "--title=RepSmokeTerm",
         "--geometry=100x30", "--", "env", "PS1=$ ", "bash", "--norc", "--noprofile", "-c",
         "printf 'alpha bravo\\ncharlie delta\\ngarden watering notes\\necho foxtrot'; sleep 600"],
        "vte-client", env)
    end = time.time() + 35
    while time.time() < end:
        w = rig.windows()
        if isinstance(w, str) and ("repsmoketerm" in w.lower() or "terminal" in w.lower()):
            break
        time.sleep(0.5)
    time.sleep(1.5)
    for title in ("RepSmokeTerm", "Terminal"):
        if rig.click_window(title):
            break
    time.sleep(2.0)
    rig.tap(SHIFT)
    time.sleep(0.6)
    rig.settle(quiet=1.0, longest=5)
    return server, client


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", required=True)
    ap.add_argument("--gorca", default="target/debug/gorca")
    args = ap.parse_args()
    if os.environ.get("GORCA_PRIVATE_SESSION") != "1" or "/gorca-h." not in os.environ.get(
            "AT_SPI_BUS_ADDRESS", ""):
        sys.exit("smoke_terminal_desktop: refusing to run outside a private session")
    out = os.path.abspath(args.out)
    os.makedirs(out, exist_ok=True)
    with open(os.path.join(out, "gorca.toml"), "w", encoding="utf-8") as f:
        f.write('schema = 13\n[keyboard]\npreset = "nvda"\nlayout = "desktop"\n'
                '[keymap.review]\n"gorca+kp_up" = "object.parent"\n')
    rig = SmokeRig(out, os.path.abspath(args.gorca))
    os.environ.setdefault("P1_LOG", "warn,gorca_core::present=info")
    rig.start_daemon()
    time.sleep(2.5)
    rig.rd_start()
    results = []
    ok = False
    apps = []
    try:
        rig.eval("Main.overview.hide(); 1")
        time.sleep(0.4)
        # ---- native GTK4 window in Focus: coverage, map chooser, related chooser ----
        gtk = launch_gtk(rig)
        apps.append(gtk)
        results.append(run_step(
            rig, "gtk focus info.coverage",
            lambda: rig.chord(KEY_C, mods=(ALT,)),
            ("window:", "nodes", "covered"),
            retries=2, wait=1.2))
        results.append(run_step(
            rig, "gtk focus browse.map",
            lambda: rig.chord(KEY_M, mods=(ALT,)),
            ("content map", "item"),
            forbid=("preview disabled", "not enabled", "not in a web page"),
            retries=4, wait=2.0))
        rig.tap(ESC)
        time.sleep(0.3)
        results.append(run_step(
            rig, "gtk focus browse.related",
            lambda: rig.chord(KEY_R, mods=(ALT,)),
            ("related here", "items"),
            forbid=("preview disabled", "no related content"),
            retries=3, wait=1.5))
        rig.tap(ESC)
        time.sleep(0.3)
        # Walk object.parent up to the desktop root; coverage and map use Desktop scope.
        for _ in range(5):
            rig.chord(KEY_KP_UP)
            time.sleep(0.35)
        rig.settle(quiet=1.0, longest=5)
        results.append(run_step(
            rig, "desktop info.coverage",
            lambda: rig.chord(KEY_C, mods=(ALT,)),
            ("desktop:", "nodes", "covered"),
            forbid=("0 nodes", "preview disabled"),
            retries=2, wait=1.2))
        results.append(run_step(
            rig, "desktop browse.map",
            lambda: rig.chord(KEY_M, mods=(ALT,)),
            ("content map", "item"),
            forbid=("preview disabled", "not enabled", "not in a web page"),
            retries=4, wait=2.0))
        rig.tap(ESC)
        time.sleep(0.3)
        rig.stop(gtk)
        apps.remove(gtk)

        # ---- real VTE terminal in Focus: privacy boundaries from default bindings ----
        server, client = launch_terminal(rig)
        apps.extend([server, client])
        cov = run_step(
            rig, "vte focus info.coverage",
            lambda: rig.chord(KEY_C, mods=(ALT,)),
            ("terminal content is excluded from coverage for privacy",),
            forbid=("0 nodes",),
            retries=2, wait=1.0)
        results.append(cov)
        results.append(run_step(
            rig, "vte focus browse.map",
            lambda: rig.chord(KEY_M, mods=(ALT,)),
            ("terminal content is excluded from the content map for privacy",),
            forbid=("preview disabled", "not enabled"),
            retries=1, wait=0.5))
        results.append(run_step(
            rig, "vte focus browse.related",
            lambda: rig.chord(KEY_R, mods=(ALT,)),
            ("terminal content is excluded from related content for privacy",),
            forbid=("no related content", "preview disabled"),
            retries=1, wait=0.5))
        ok = all(r["ok"] for r in results)
    finally:
        data = {
            "ok": ok,
            "results": results,
            "load": open("/proc/loadavg").read().strip(),
            "governor": W._gov(),
            "reader": rig.gorca,
            "date": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        }
        with open(os.path.join(out, "smoke.json"), "w", encoding="utf-8") as f:
            json.dump(data, f, indent=1)
        for a in apps:
            try:
                rig.stop(a)
            except Exception:  # noqa: BLE001
                pass
        if getattr(rig, "daemon", None) is not None:
            try:
                os.killpg(rig.daemon.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            try:
                rig.daemon.wait(timeout=3)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(rig.daemon.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
        try:
            os.unlink(rig.ssip.path)
        except OSError:
            pass
    bad = [r for r in results if not r["ok"]]
    print("smoke: %d steps, %d failed (out=%s)" % (len(results), len(bad), out), flush=True)
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
