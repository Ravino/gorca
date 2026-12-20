#!/usr/bin/python3
"""Run the M16 terminal corpus against a real VTE in a private session.

  tests/term/run_m16.sh [--out DIR] [--only id,id...]

Inside `tests/term/run_real_vte.sh`. For every scenario in `m16_scenarios.SCENARIOS` it starts a
fresh gnome-terminal-server and shell (bash, zsh or fish) with a private HOME, drives it through
AT-SPI and the compositor's RemoteDesktop keyboard, writes `<out>/<id>.jsonl` (the recording
replayed by `extensions/ext-vte/tests/m16_replay.rs`), runs the scenario's VTE ground-truth checks,
and prints a PASS/FAIL table (`<out>/summary.json`). Existing result directories are never
overwritten: the default name carries the UTC timestamp.
"""
import argparse
import json
import os
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

from m16_scenarios import SCENARIOS  # noqa: E402
from m16_vte import Rig  # noqa: E402


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", default=None)
    ap.add_argument("--only", default="")
    ap.add_argument("--quiet", action="store_true")
    args = ap.parse_args()
    stamp = time.strftime("%Y%m%dT%H%M%SZ", time.gmtime())
    out_dir = args.out or os.path.join(HERE, "results", "m16-" + stamp)
    os.makedirs(out_dir, exist_ok=True)
    ids = [x for x in args.only.split(",") if x] or list(SCENARIOS)
    results = {}
    failed = 0
    for sid in ids:
        sc = SCENARIOS.get(sid)
        if sc is None:
            print("unknown scenario", sid, file=sys.stderr)
            return 2
        out_file = os.path.join(out_dir, sid + ".jsonl")
        if os.path.exists(out_file):
            sys.exit("refusing to overwrite existing recording " + out_file)
        t0 = time.monotonic()
        rec = {"id": sid, "shell": sc["shell"], "checks": [], "error": None}
        rig = None
        try:
            rig = Rig(out_file)
            rig.start_terminal(sc["shell"], sc.get("spec"), settle=1.5)
            rig.marker("start")
            sc["run"](rig)
            rig.pump(0.2)
            rec["checks"] = [
                {"what": w, "ok": bool(ok), "detail": str(detail)}
                for (w, ok, detail) in sc["check"](rig)
            ]
        except Exception as e:  # noqa: BLE001
            rec["error"] = "%s: %s" % (type(e).__name__, e)
        finally:
            if rig is not None:
                try:
                    rig.teardown()
                except Exception as e:  # noqa: BLE001
                    rec["error"] = (rec["error"] or "") + " teardown: %s" % e
        rec["secs"] = round(time.monotonic() - t0, 1)
        rec["recording"] = out_file
        bad = rec["error"] is not None or any(not c["ok"] for c in rec["checks"])
        rec["status"] = "FAIL" if bad else "PASS"
        if bad:
            failed += 1
        results[sid] = rec
        if not args.quiet:
            print("%-28s %s %5.1fs" % (sid, rec["status"], rec["secs"]))
            if rec["error"]:
                print("    error:", rec["error"])
            for c in rec["checks"]:
                if not c["ok"]:
                    print("    FAIL %s: %s" % (c["what"], c["detail"][:160]))
            sys.stdout.flush()
    summary = {
        "stamp": stamp,
        "results": results,
        "passed": sum(1 for r in results.values() if r["status"] == "PASS"),
        "failed": failed,
    }
    with open(os.path.join(out_dir, "summary.json"), "w") as f:
        json.dump(summary, f, ensure_ascii=False, indent=2)
    print("summary: %s  (%d passed, %d failed)" % (
        os.path.join(out_dir, "summary.json"), summary["passed"], failed))
    return 0 if failed == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
