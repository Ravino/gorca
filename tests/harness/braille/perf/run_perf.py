#!/usr/bin/python3
"""Braille performance harness entry point (ADR-0009 sections 14.5 and 15, slice 0.4d).

Runs the B1/B2/B3 measurements in the same isolated user+mount+network
namespace as the functional braille harness (bin/braille-ns.sh): a private
brltty with the virtual `vr` driver, a virtual display peer and gorca's own
helper/daemon.  Never touches the live desktop, a11y bus, system brltty,
speech services or audio device.

Modes:
  helper   helper-boundary measurements (Show/Shown write ack, translation
           cache, routing forwarding, reconnect state machine)
  daemon   real daemon end-to-end measurements in a nested private AT-SPI
           session (fakeapp + fake_mutter + mock SSIP + braille helper +
           private brltty/vr): B1 focus/caret, B2 routing + app SetCaret,
           B3 L1 speech latency around reconnect events
  all      both (default)

Raw JSON reports and samples are written under --out (unique file names; an
existing report is never overwritten).
"""

from __future__ import annotations

import argparse
import os
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
BRAILLE_HARNESS = HERE.parent
REPO_ROOT = BRAILLE_HARNESS.parents[2]
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))
if str(BRAILLE_HARNESS) not in sys.path:
    sys.path.insert(0, str(BRAILLE_HARNESS))


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mode", choices=("helper", "daemon", "all"), default="all")
    parser.add_argument("--helper", help="gorca-braille-helper binary")
    parser.add_argument("--gorca", help="gorca daemon binary (daemon mode)")
    parser.add_argument(
        "--profile",
        choices=("debug", "release"),
        default="debug",
        help="profile label recorded in the report and used to pick default binaries",
    )
    parser.add_argument("--iterations", type=int, default=200, help="B1/B2 samples (helper)")
    parser.add_argument("--daemon-iterations", type=int, default=100, help="B1/B2 samples (daemon)")
    parser.add_argument("--b3-samples", type=int, default=120, help="L1 baseline/event samples")
    parser.add_argument("--out", default=str(REPO_ROOT / "docs" / "reports"))
    parser.add_argument("--label", default="block040-b3")
    parser.add_argument("--in-ns", action="store_true", help=argparse.SUPPRESS)
    return parser.parse_args(argv)


def resolve_binary(explicit: str | None, name: str, profile: str) -> str | None:
    if explicit:
        return str(Path(explicit).expanduser().resolve())
    target_env = os.environ.get("CARGO_TARGET_DIR")
    target = Path(target_env) if target_env else REPO_ROOT / "target"
    for prof in (profile, "release", "debug"):
        candidate = target / prof / name
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return str(candidate.resolve())
    return None


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    helper = resolve_binary(args.helper, "gorca-braille-helper", args.profile)
    gorca = resolve_binary(args.gorca, "gorca", args.profile)

    if not args.in_ns and os.environ.get("GORCA_BRAILLE_NS") != "1":
        wrapper = BRAILLE_HARNESS / "bin" / "braille-ns.sh"
        if not wrapper.is_file():
            print(f"missing namespace wrapper {wrapper}", file=sys.stderr)
            return 2
        python = "/usr/bin/python3" if os.path.exists("/usr/bin/python3") else sys.executable
        inner: list[str] = [python, str(Path(__file__).resolve()), "--in-ns"]
        # Forward options explicitly so resolved paths survive the wrapper.
        for flag, value in (
            ("--mode", args.mode),
            ("--profile", args.profile),
            ("--iterations", str(args.iterations)),
            ("--daemon-iterations", str(args.daemon_iterations)),
            ("--b3-samples", str(args.b3_samples)),
            ("--out", str(Path(args.out).expanduser().resolve())),
            ("--label", args.label),
        ):
            inner.extend([flag, value])
        if helper:
            inner.extend(["--helper", helper])
        if gorca:
            inner.extend(["--gorca", gorca])
        os.execv(str(wrapper), [str(wrapper), *inner])
        return 2

    root = os.environ.get("GORCA_BRAILLE_ROOT", "")
    out_dir = str(Path(args.out).expanduser().resolve())
    reports: list[str] = []
    failed = False
    if args.mode in ("helper", "all"):
        if not helper:
            print("FAIL helper: gorca-braille-helper binary not found", flush=True)
            failed = True
        else:
            from helper_perf import run_helper_perf

            payload = run_helper_perf(
                root=root,
                helper_binary=helper,
                out_dir=out_dir,
                profile=args.profile,
                iterations=args.iterations,
                label=args.label,
            )
            reports.append(payload["report_path"])
            if any(r.get("status") != "PASS" for r in payload["results"].values()):
                failed = True
            for name, result in payload["results"].items():
                print(
                    f"REPORT helper/{name} {result.get('status')} "
                    f"metrics={result.get('metrics', result.get('error'))}",
                    flush=True,
                )
    if args.mode in ("daemon", "all"):
        if not gorca or not helper:
            print(
                f"FAIL daemon: missing binary (gorca={gorca}, helper={helper})", flush=True
            )
            failed = True
        else:
            from daemon_perf import run_daemon_perf

            payload = run_daemon_perf(
                gorca_binary=gorca,
                helper_binary=helper,
                out_dir=out_dir,
                profile=args.profile,
                iterations=args.daemon_iterations,
                b3_samples=args.b3_samples,
                label=args.label,
            )
            reports.append(payload["report_path"])
            if any(r.get("status") != "PASS" for r in payload["results"].values()):
                failed = True
            for name, result in payload["results"].items():
                print(
                    f"REPORT daemon/{name} {result.get('status')} "
                    f"metrics={result.get('metrics', result.get('error'))}",
                    flush=True,
                )
    for path in reports:
        print(f"JSON {path}", flush=True)
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
