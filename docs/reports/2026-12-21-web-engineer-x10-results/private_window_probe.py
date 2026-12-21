#!/usr/bin/python3
"""X-10 private-window end-to-end probe (private headless Shell session only).

Launches the real gorca daemon, opens a private/incognito Firefox/Chromium window on a canary
page, and records the daemon `phase="private_window"` log, the window title seen by the Shell,
and whether the canary appears in browse speech.

Usage (inside tools/private-session.sh --unsafe):
  private_window_probe.py OUTDIR firefox|chromium /path/to/gorca
"""
import json
import os
import shutil
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "tests" / "parity"))
import r4_run as R  # noqa: E402

CANARY = "X10_PRIVATE_CANARY_5c31"
PAGE = """<!doctype html><html><head><meta charset="utf-8"><title>X10 Private Probe</title></head>
<body><main><h1>Private Probe Heading</h1><p>alpha bravo x10privatecanary</p>
<p><button>Private Button</button></p></main></body></html>
"""


def main():
    out = os.path.abspath(sys.argv[1])
    engine = sys.argv[2]
    gorca = os.path.abspath(sys.argv[3])
    os.makedirs(out, exist_ok=True)
    page = os.path.join(out, "page.html")
    with open(page, "w", encoding="utf-8") as f:
        f.write(PAGE)
    os.environ["P1_LOG"] = "warn,gorca_phase=info"
    rig = R.Rig(out, gorca, target=engine)
    rig.start_daemon()
    time.sleep(2.5)
    prof = tempfile.mkdtemp(prefix="x10-%s-" % engine, dir=os.environ.get("TMPDIR", "/tmp"))
    p = None
    speech = []
    title = ""
    ok_window = False
    try:
        rig.rd_start()
        if engine == "firefox":
            with open(os.path.join(prof, "user.js"), "w", encoding="utf-8") as f:
                f.write(
                    'user_pref("accessibility.force_disabled", 0);\n'
                    'user_pref("browser.shell.checkDefaultBrowser", false);\n'
                    'user_pref("browser.startup.homepage_override.mstone","ignore");\n'
                    'user_pref("datareporting.policy.dataSubmissionEnabled", false);\n'
                    'user_pref("browser.aboutwelcome.enabled", false);\n'
                    'user_pref("browser.tabs.warnOnClose", false);\n'
                )
            argv = [
                "firefox-esr", "--no-remote", "--new-instance", "--profile", prof,
                "--width", "1000", "--height", "760", "--private-window",
                "file://" + page,
            ]
            extra = {"MOZ_ENABLE_WAYLAND": "1"}
        else:
            argv = [
                os.environ.get("S10_CHROMIUM", "/usr/bin/chromium"),
                "--user-data-dir=" + prof, "--no-first-run", "--no-default-browser-check",
                "--ozone-platform=wayland", "--window-size=1000,760", "--password-store=basic",
                "--disable-sync", "--disable-background-networking",
                "--disable-component-update", "--disable-features=Translate,MediaRouter",
                "--no-proxy-server", "--force-renderer-accessibility", "--incognito",
                "file://" + page,
            ]
            extra = {}
        p, ok_window = R.spawn_app(
            rig, argv, engine + "-private", "X10 Private Probe", extra_env=extra,
            timeout=90, titles=["X10 Private Probe"], focus_top=True,
        )
        if ok_window:
            time.sleep(4.0)
            title = rig.focus_title() or ""
            # Say-all from browse; a secret document must not speak the canary.
            m = rig.ssip.mark()
            rig.tap(R.KP_ADD)
            rig.settle(longest=8)
            speech = rig.ssip.speech_since(m)
            # Also exercise Document review line speech.
            m2 = rig.ssip.mark()
            rig.kp(8)
            rig.settle(longest=4)
            speech += rig.ssip.speech_since(m2)
    finally:
        result = {
            "engine": engine,
            "window_ok": ok_window,
            "title": title,
            "speech": speech,
            "canary_in_speech": any(CANARY.lower() in s.lower() or "private canary" in s.lower()
                                    for s in speech),
        }
        with open(os.path.join(out, "probe.json"), "w", encoding="utf-8") as f:
            json.dump(result, f, indent=2)
        if p is not None:
            rig.stop(p)
        if rig.daemon is not None:
            try:
                os.killpg(rig.daemon.pid, 15)
            except ProcessLookupError:
                pass
        shutil.rmtree(prof, ignore_errors=True)
    print(json.dumps(result), flush=True)


if __name__ == "__main__":
    main()
