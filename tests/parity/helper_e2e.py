#!/usr/bin/python3
"""M21 S-17 helper-world e2e: copy marks/clipboard through the real ShellHelper v4 and pointer
routing/clicks through the real helper + daemon.

Run inside tests/parity/helper_world.sh WORKDIR GORCA -- /usr/bin/python3 tests/parity/helper_e2e.py
OUTDIR WORKDIR. Only private buses/display; never the live session.
"""
import json
import os
import signal
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "..", "tests", "shell"))
sys.path.insert(0, HERE)
import p1_wired as W  # noqa: E402
from r4_run import (  # noqa: E402
    ALT, CTRL, END, ESC, F9, F10, HOME, INSERT, KEY_6, KEY_7, KEY_8, KEY_B, KP, KP_ADD,
    KP_DEL, KP_DIV, KP_ENTER, KP_MUL, KP_SUB, SHIFT, Rig, seek_word, set_kind, spawn_app,
)


def read_clipboard(workdir):
    env = dict(os.environ, PYTHONHOME="/usr", PYTHONUNBUFFERED="1",
               DBUS_SESSION_BUS_ADDRESS=os.environ["DBUS_SESSION_BUS_ADDRESS"])
    out = subprocess.run(
        [os.path.join(workdir, "py-d"), os.path.join(HERE, "read_clipboard.py")],
        env=env, capture_output=True, text=True, timeout=10)
    if out.returncode != 0:
        return None, out.stderr.strip()
    return out.stdout.rstrip("\n"), ""


def clicks(logpath):
    try:
        with open(logpath, errors="replace") as f:
            return [float(l.split()[1]) for l in f if l.startswith("CLICK ")]
    except (OSError, ValueError, IndexError):
        return []


def main():
    if len(sys.argv) < 3:
        sys.exit("usage: helper_e2e.py OUTDIR WORKDIR")
    out = os.path.abspath(sys.argv[1])
    workdir = os.path.abspath(sys.argv[2])
    os.makedirs(out, exist_ok=True)
    if os.environ.get("GORCA_PRIVATE_SESSION") != "1" or "/gorca-h." not in os.environ.get(
            "AT_SPI_BUS_ADDRESS", ""):
        sys.exit("helper_e2e: refusing to run outside a private session")
    gorca = os.path.join(workdir, "rs-a")
    if not os.path.exists(gorca):
        sys.exit("helper_e2e: missing allow-listed daemon " + gorca)
    rig = Rig(out, gorca, pointer=True)
    os.environ.setdefault("P1_LOG", os.environ.get("P3_LOG", "warn,gorca_core::present=info"))
    rig.start_daemon()
    time.sleep(2.5)
    rig.rd_start()
    results = []

    def add(step, ok, detail="", spoken=None):
        rec = {"step": step, "ok": bool(ok), "status": "PASS" if ok else "FAIL",
               "detail": detail, "spoken": spoken or []}
        results.append(rec)
        print("HELPER %-40s %s %s %r" % (step, rec["status"], detail, spoken or []),
              file=sys.stderr, flush=True)

    try:
        title = "Parity Helper"
        script = os.path.join(HERE, "fixtures", "parity_gtk4.py")
        p, ok = spawn_app(rig, ["/usr/bin/python3", script, title], "gtk4", title,
                          extra_env={"GDK_BACKEND": "wayland"})
        applog = os.path.join(out, "app-gtk4.log")
        if not ok:
            add("launch GTK4 fixture", False, "window never mapped")
            return 1
        add("launch GTK4 fixture + focus", True, "")

        # ---- R4-38: copy marks + clipboard through real helper v4 -------------------------
        # Enter review explicitly (object.current) and wait until Screen is the active kind;
        # then the screen line keys act on the window model, not the app.
        rig.step("helper", "R4-38", "enter review (object.current)",
                 lambda: rig.kp(5, gorca=True), expect_any=None, longest=4)
        set_kind(rig, "helper", "screen", row="R4-38")
        rig.step("helper", "R4-38", "screen: cur_line", lambda: rig.kp(8),
                 expect_any=None)
        rig.step("helper", "R4-38", "copy_mark", lambda: rig.gkey(F9),
                 expect=("copy start mark set",), longest=5)
        rig.step("helper", "R4-38", "next_line", lambda: rig.kp(9))
        rig.step("helper", "R4-38", "end_of_line", lambda: rig.kp(3, mods=[SHIFT]))
        rec = rig.step("helper", "R4-38", "copy through helper", lambda: rig.gkey(F10),
                       expect_any=[("copied",)], longest=5, quiet=1.0)
        text, err = read_clipboard(workdir)
        ok_copy = rec["ok"] and text is not None and len(text) > 0 and "ch4_secret_canary" not in text.lower()
        add("clipboard readback after review.copy", ok_copy,
            "err=%s len=%s text=%r" % (err, len(text or ""), (text or "")[:200]),
            rec["spoken"])
        results.append({"step": "clipboard_content", "value": text, "ok": ok_copy})
        to_mark = rig.step("helper", "R4-38", "to_mark", lambda: rig.gkey(F9, mods=[SHIFT]),
                           expect_any=[("moved to start mark",)], longest=5)
        add("to_mark after move", to_mark["ok"], "", to_mark["spoken"])

        # Text-object copy: switch to Object kind, navigate to Name entry, read/mark/copy.
        set_kind(rig, "helper", "object", row="R4-38")
        if seek_word(rig, "helper", "R4-38", "Name entry", 20):
            rig.step("helper", "R4-38", "text: cur_line", lambda: rig.kp(8),
                     expect_any=[("alpha", "bravo"), ("name",)], allow_error=True)
            rig.step("helper", "R4-38", "text: copy_mark", lambda: rig.gkey(F9),
                     expect=("copy start mark set",), allow_error=True)
            rig.step("helper", "R4-38", "text: next_word", lambda: rig.kp(6),
                     allow_error=True)
            rec2 = rig.step("helper", "R4-38", "text: copy", lambda: rig.gkey(F10),
                            allow_empty=True, allow_error=True, longest=5, quiet=1.0)
            text2, err2 = read_clipboard(workdir)
            add("text-object clipboard readback", text2 is not None and len(text2) > 0,
                "len=%s text=%r err=%s" % (len(text2 or ""), (text2 or "")[:120], err2),
                rec2["spoken"])

        # ---- R4-39/R3: pointer routing and left click through real helper -----------------
        if seek_word(rig, "helper", "R4-39", "Activate me", 20):
            route = rig.step("helper", "R4-39", "mouse.route_to_review",
                             lambda: rig.gkey(KP_DIV), allow_empty=True, allow_error=False,
                             longest=3)
            add("route_to_review from object navigator", route["ok"],
                "silent success allowed", route["spoken"])
            pos = rig.step("helper", "R4-39", "mouse.say_position",
                           lambda: rig.gkey(KP_DIV, mods=[SHIFT]), longest=4,
                           allow_error=True)
            add("pointer moved onto the button (say_position)", pos["ok"], "", pos["spoken"])
            before = len(clicks(applog))
            t0 = time.monotonic()
            click = rig.step("helper", "R4-39", "mouse.left_click at routed pointer",
                             lambda: rig.plain(KP_DIV), expect_any=[("left click",)],
                             longest=4)
            # wait for the button side effect in the app log
            end = time.time() + 2.0
            got = None
            while time.time() < end:
                hits = clicks(applog)[before:]
                if hits:
                    got = hits[0]
                    break
                time.sleep(0.005)
            delta_ms = round((got - t0) * 1000, 2) if got is not None else None
            add("left_click delivered to GTK button (R3 wall ms)",
                click["ok"] and got is not None,
                "key_to_button_delta_ms=%s" % delta_ms, click["spoken"])
            results.append({"step": "R3_left_click_wall_ms", "value": delta_ms,
                            "ok": got is not None})

            # AT-SPI action path through review.activate (R3 action delivery). Re-enter
            # review and put the Object navigator back on the button if the click moved
            # focus away from the window.
            rig.step("helper", "R4-39", "re-enter review", lambda: rig.kp(5, gorca=True),
                     allow_empty=True, allow_error=True, longest=4)
            set_kind(rig, "helper", "object", row="R4-39")
            seek_word(rig, "helper", "R4-39", "Activate me", 20)
            before = len(clicks(applog))
            t0 = time.monotonic()
            act = rig.step("helper", "R4-39", "review.activate on button",
                           lambda: rig.gkey(KP_ENTER), allow_empty=True, allow_error=True,
                           longest=4)
            end = time.time() + 2.0
            got2 = None
            while time.time() < end:
                hits = clicks(applog)[before:]
                if hits:
                    got2 = hits[0]
                    break
                time.sleep(0.005)
            delta2 = round((got2 - t0) * 1000, 2) if got2 is not None else None
            add("review.activate AT-SPI action delivered (R3 wall ms)", got2 is not None,
                "key_to_button_delta_ms=%s" % delta2, act["spoken"])
            results.append({"step": "R3_activate_wall_ms", "value": delta2,
                            "ok": got2 is not None})

            # review_to_pointer: GetPointer + hit test back to the review cursor.
            hit = rig.step("helper", "R4-39", "mouse.review_to_pointer",
                           lambda: rig.gkey(KP_MUL), allow_empty=True, longest=5)
            add("review_to_pointer hit test", hit["ok"], "", hit["spoken"])

            # Lock toggles and say_position.
            l1 = rig.step("helper", "R4-40", "left_lock_toggle on",
                          lambda: rig.plain(KP_DIV, mods=[SHIFT]),
                          expect_any=[("left button locked",), ("left click",)],
                          allow_error=True, longest=4)
            l2 = rig.step("helper", "R4-40", "left_lock_toggle off",
                          lambda: rig.plain(KP_DIV, mods=[SHIFT]),
                          expect_any=[("left button unlocked",), ("left click",)],
                          allow_error=True, longest=4)
            add("lock toggle on/off", l1["ok"] and l2["ok"], "", l1["spoken"] + l2["spoken"])
        else:
            add("navigate to Activate me", False, "object not found")

        # ---- CH4 e2e: secret fixture through review lines/marks/say-all/clipboard ----------
        try:
            rig.stop(p)
        except Exception:  # noqa: BLE001
            pass
        time.sleep(0.8)
        sec_title = "Parity Secret"
        sec_script = os.path.join(HERE, "fixtures", "parity_gtk4_secret.py")
        ps, ok_s = spawn_app(rig, ["/usr/bin/python3", sec_script, sec_title], "gtk4-secret",
                             sec_title, extra_env={"GDK_BACKEND": "wayland"})
        sec_log = os.path.join(out, "app-gtk4-secret.log")
        if not ok_s:
            add("launch CH4 secret fixture", False, "window never mapped")
        else:
            add("launch CH4 secret fixture + focus", True, "")
            canary_l = "ch4_secret_canary"
            # Ensure Screen review regardless of the kind left by the pointer section.
            for _ in range(4):
                m = rig.ssip.mark()
                rig.kp(7, gorca=True)
                rig.settle(quiet=0.7, longest=2.5)
                if "screen review" in " | ".join(rig.ssip.speech_since(m)).lower():
                    break
            rig.step("helper", "R4-33", "secret: cur_line", lambda: rig.kp(8), allow_error=True)
            rig.step("helper", "R4-33", "secret: next_line", lambda: rig.kp(9), allow_error=True)
            rig.step("helper", "R4-33", "secret: top", lambda: rig.kp(7, mods=[SHIFT]),
                     allow_error=True)
            rig.step("helper", "R4-33", "secret: bottom", lambda: rig.kp(9, mods=[SHIFT]),
                     allow_error=True)
            rig.step("helper", "R4-33", "secret: top before mark",
                     lambda: rig.kp(7, mods=[SHIFT]), allow_error=True)
            rig.step("helper", "R4-33", "secret: copy_mark", lambda: rig.gkey(F9),
                     allow_error=True, expect_any=None)
            rig.step("helper", "R4-33", "secret: next_line", lambda: rig.kp(9), allow_error=True)
            rig.step("helper", "R4-33", "secret: end_of_line", lambda: rig.kp(3, mods=[SHIFT]),
                     allow_error=True)
            rig.step("helper", "R4-33", "secret: copy", lambda: rig.gkey(F10),
                     allow_empty=True, allow_error=True, longest=4)
            sec_clip, sec_err = read_clipboard(workdir)
            rig.step("helper", "R4-33", "secret: say_all", lambda: rig.tap(KP_ADD),
                     allow_empty=True, allow_error=True, longest=5)
            speech_sec = " ".join(" ".join(r.get("spoken", [])) for r in rig.results).lower()
            clip_state = (sec_clip or "").lower()
            leaked = canary_l in speech_sec or canary_l in clip_state
            add("CH4 secret review/marks/clipboard canary absent", not leaked,
                "clipboard_len=%s clip_err=%s speech_hit=%s clipboard_hit=%s" % (
                    len(sec_clip or ""), sec_err, canary_l in speech_sec,
                    canary_l in clip_state),
                [sec_clip or ""])
            results.append({"step": "CH4_secret_clipboard", "value": sec_clip,
                            "ok": not leaked})
            try:
                rig.stop(ps)
            except Exception:  # noqa: BLE001
                pass

        # ---- CH4 scan: no secret canary in helper journal, daemon log, speech ------------
        canary = "ch4_secret_canary"
        hits = []
        scan_paths = [("shell.log", os.path.join(workdir, "shell.log")),
                      ("daemon.log", os.path.join(out, "daemon.log")),
                      ("app.log", applog)]
        if os.path.exists(os.path.join(out, "app-gtk4-secret.log")):
            scan_paths.append(("secret-app.log", os.path.join(out, "app-gtk4-secret.log")))
        for name, path in scan_paths:
            try:
                data = open(path, errors="replace").read().lower()
                if canary in data:
                    hits.append(name)
            except OSError:
                pass
        spoken_all = " ".join(
            " ".join(s.get("spoken", [])) for s in rig.results).lower()
        add("CH4 helper world canary scan", canary not in spoken_all and not hits,
            "hits=%r" % hits)
    finally:
        payload = {"steps": results, "r4": rig.results,
                   "load": open("/proc/loadavg").read().strip(),
                   "governor": W._gov(), "reader": gorca,
                   "date": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())}
        with open(os.path.join(out, "helper_e2e.json"), "w") as f:
            json.dump(payload, f, indent=1)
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
    bad = [s for s in results if not s["ok"]]
    print("HELPER: %d checks, %d failed" % (len(results), len(bad)), file=sys.stderr, flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
