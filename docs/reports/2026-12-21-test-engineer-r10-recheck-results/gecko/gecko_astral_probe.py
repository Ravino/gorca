#!/usr/bin/python3
"""R10-M1 real Gecko astral probe: raw AT-SPI GetStringAtOffset on an emoji line and gorca
Document review over it. Private headless Shell session only (run inside tests/shell/run_shell.sh).

    tests/shell/run_shell.sh -- /usr/bin/python3 tests/parity/gecko_astral_probe.py OUTDIR GORCA
"""
import json
import os
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
sys.path.insert(0, os.path.join(ROOT, "tests", "shell"))
sys.path.insert(0, HERE)
import r4_run as R  # noqa: E402

EMOJI_LINE = "a\U0001f600b"


def write_page(tmp):
    page = os.path.join(tmp, "astral_page.html")
    with open(page, "w", encoding="utf-8") as f:
        f.write(
            "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">"
            "<title>Astral Probe</title></head><body>\n"
            "<h1>Astral Probe</h1>\n"
            "<p>start alpha</p>\n"
            "<p>" + EMOJI_LINE + "</p>\n"
            "<p>tail omega</p>\n"
            "</body></html>\n")
    return page


def raw_text_probe(out):
    """Walk AT-SPI for Text nodes containing the emoji line and call GetStringAtOffset."""
    findings = []
    try:
        import pyatspi
        desk = pyatspi.Registry.getDesktop(0)
        nodes = []

        def walk(acc, depth=0):
            try:
                if depth > 40:
                    return
                nodes.append((depth, acc))
                for i in range(min(acc.childCount, 200)):
                    ch = acc.getChildAtIndex(i)
                    if ch is not None:
                        walk(ch, depth + 1)
            except Exception:  # noqa: BLE001
                pass

        app_names = []
        for a in desk:
            if a is None:
                continue
            try:
                app_name = a.name or ""
                app_names.append(app_name)
                # Skip our own python probe / shell helper apps; keep Firefox/browser apps.
                if app_name.lower() in ("python3", "python", "gnome-shell"):
                    continue
                walk(a)
            except Exception:  # noqa: BLE001
                pass
        print("ATSPI_APPS", app_names, "NODES", len(nodes), flush=True)
        targets = []
        for depth, acc in nodes:
            try:
                name = acc.name or ""
                role = acc.getRoleName()
                txt = ""
                ifaces = [str(x) for x in acc.get_interfaces()]
                if "Text" in ifaces:
                    ti = acc.queryText()
                    cnt = ti.characterCount
                    txt = ti.getText(0, min(cnt, 400))
                if (EMOJI_LINE in txt or "a\U0001f600" in txt
                        or "start alpha" in txt or "tail omega" in txt):
                    targets.append((depth, acc, role, name, txt))
                    print("TARGET_NODE", depth, role, repr(name), "len=", len(txt),
                          "text=", repr(txt[:200]), flush=True)
                elif role in ("document web", "paragraph", "static text", "section"):
                    print("SHAPE_NODE", depth, role, repr(name), "len=", len(txt),
                          "ifaces=", [i for i in ifaces if i in ("Text", "Hypertext")],
                          "text=", repr(txt[:120]), flush=True)
            except Exception as e:  # noqa: BLE001
                print("NODE_ERR", type(e).__name__, e, flush=True)

        # Raw D-Bus GetStringAtOffset(LINE) on each target node.
        try:
            import gi
            gi.require_version("Gio", "2.0")
            from gi.repository import Gio, GLib  # noqa: F401
            bus = Gio.DBusConnection.new_for_address_sync(
                os.environ["AT_SPI_BUS_ADDRESS"],
                Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT
                | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,
                None, None)
            names = [n for n in bus.call_sync(
                "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                "ListNames", None, None, Gio.DBusCallFlags.NONE, 3000, None).unpack()[0]
                if n.startswith(":") and n != bus.get_unique_name()]
            working = None
            for depth, acc, role, name, txt in targets[:6]:
                path = acc.path
                print("RAW_NODE", role, repr(name), "path=", path, flush=True)
            for depth, acc, role, name, txt in targets[:6]:
                path = acc.path
                print("RAW_NODE", role, repr(name), "path=", path, flush=True)
                # Query one past the end too, to see the LINE terminator convention.
                for off in range(0, min(len(txt) + 3, 60)):
                    got = None
                    order = ([working] if working else []) + [
                        n for n in names if n != working]
                    for nm in order:
                        try:
                            r = bus.call_sync(
                                nm, path, "org.a11y.atspi.Text", "GetStringAtOffset",
                                GLib.Variant("(iu)", (off, 3)), None,
                                Gio.DBusCallFlags.NONE, 800, None).unpack()
                            got = r
                            working = nm
                            break
                        except Exception as e:  # noqa: BLE001
                            msg = str(e)
                            if "Timeout" in msg or "InvalidArgs" in msg:
                                continue
                            if not any(x in msg for x in (
                                    "UnknownMethod", "UnknownObject", "UnknownInterface",
                                    "No such object")):
                                got = "ERR " + msg[:300]
                                break
                    if got is not None:
                        findings.append({"role": role, "offset": off, "gso": got})
                        print("RAW_GSO", role, "off=", off, "->", repr(got), flush=True)
        except Exception as e:  # noqa: BLE001
            print("RAW_PROBE_ERR", type(e).__name__, e, flush=True)
    except Exception as e:  # noqa: BLE001
        print("PYATSPI_ERR", type(e).__name__, e, flush=True)
    return findings


def main():
    if len(sys.argv) < 3:
        sys.exit("usage: gecko_astral_probe.py OUTDIR GORCA")
    out = os.path.abspath(sys.argv[1])
    gorca = os.path.abspath(sys.argv[2])
    os.makedirs(out, exist_ok=True)
    if os.environ.get("GORCA_PRIVATE_SESSION") != "1" or "/gorca-h." not in os.environ.get(
            "AT_SPI_BUS_ADDRESS", ""):
        sys.exit("gecko_astral_probe: refusing to run outside a private session")
    rig = R.Rig(out, gorca, target="firefox")
    rig.start_daemon()
    time.sleep(2.5)
    rig.rd_start()
    result = {"page": None, "raw": [], "steps": [], "probe_checks": []}
    try:
        tmp = tempfile.mkdtemp(prefix="astral-", dir=os.environ.get("TMPDIR", "/tmp"))
        page = write_page(tmp)
        result["page"] = page
        prof = tempfile.mkdtemp(prefix="astral-prof-", dir=os.environ.get("TMPDIR", "/tmp"))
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
        p, ok = R.spawn_app(rig, argv, "firefox", "Astral Probe",
                            extra_env={"MOZ_ENABLE_WAYLAND": "1"}, timeout=90,
                            titles=["Astral Probe"], focus_top=True)
        add = lambda step, okv, detail="", spoken=None: result["probe_checks"].append(
            {"step": step, "ok": bool(okv), "detail": detail, "spoken": spoken or []})
        add("launch Firefox Astral Probe", ok, "window mapped and focused")
        if not ok:
            return
        time.sleep(1.5)

        # Gorca Document review: enter, top, step next_line across all lines.
        m = rig.ssip.mark()
        rig.kp(8)
        rig.settle(quiet=0.8, longest=5)
        said = rig.ssip.speech_since(m)
        result["steps"].append({"step": "document: cur_line", "spoken": said})
        print("GORCA cur_line", said, flush=True)

        m = rig.ssip.mark()
        rig.kp(7, mods=[R.SHIFT])
        rig.settle(quiet=0.8, longest=5)
        said = rig.ssip.speech_since(m)
        result["steps"].append({"step": "document: top", "spoken": said})
        print("GORCA top", said, flush=True)

        seen = [" ".join(said).lower()]
        for i in range(1, 7):
            m = rig.ssip.mark()
            rig.kp(9)
            rig.settle(quiet=0.8, longest=5)
            said = rig.ssip.speech_since(m)
            joined = " ".join(said).lower()
            result["steps"].append({"step": "document: next_line %d" % i, "spoken": said})
            print("GORCA next_line", i, said, flush=True)
            seen.append(joined)
            if "tail omega" in joined:
                break
        joined_all = " | ".join(seen)
        add("document next_line reaches tail omega after emoji line",
            "tail omega" in joined_all and "start alpha" in joined_all,
            "lines traversed=%d" % (len(seen) - 1), seen)
        add("document next_line has no error/stall",
            not any(w in joined_all for w in R.ERROR_WORDS),
            "error_words=%r" % (R.ERROR_WORDS,), seen)
        # Raw AT-SPI probe after the document tree is populated by navigation.
        result["raw"] = raw_text_probe(out)
        # Say-all across the document from the top.
        rig.kp(7, mods=[R.SHIFT])
        rig.settle(quiet=0.8, longest=5)
        m = rig.ssip.mark()
        rig.tap(R.KP_ADD)
        rig.settle(quiet=0.9, longest=10)
        said = rig.ssip.speech_since(m)
        result["steps"].append({"step": "document: say_all", "spoken": said})
        print("GORCA say_all", said, flush=True)
        sp = " ".join(said).lower()
        add("say_all covers start alpha .. tail omega without error",
            "start alpha" in sp and "tail omega" in sp
            and not any(w in sp for w in R.ERROR_WORDS),
            "chunks=%d" % len(said), said)
        # Any phantom U+FEFF or literal BOM in spoken text would be a leak.
        add("spoken text has no U+FEFF", "﻿" not in sp, repr(sp[:300]), said)
        rig.tap(R.ESC)
        rig.stop(p)
    finally:
        result["load"] = open("/proc/loadavg").read().strip()
        result["governor"] = R.W._gov()
        result["reader"] = gorca
        result["date"] = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
        with open(os.path.join(out, "gecko_astral.json"), "w") as f:
            json.dump(result, f, indent=1, ensure_ascii=False)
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
            import signal
            try:
                os.killpg(rig.daemon.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
    bad = [c for c in result["probe_checks"] if not c["ok"]]
    print("GECKO_ASTRAL: %d checks, %d failed" % (len(result["probe_checks"]), len(bad)),
          flush=True)
    for c in result["probe_checks"]:
        print("CHECK", "PASS" if c["ok"] else "FAIL", c["step"], c["detail"], flush=True)


if __name__ == "__main__":
    main()
