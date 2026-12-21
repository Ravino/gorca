#!/usr/bin/python3
"""Braille harness entry point: self-tests + end-to-end helper scenarios.

Runs inside `bin/braille-ns.sh` (private user+mount+network namespace) and
prints one PASS/FAIL/SKIP line per test.  Missing brltty/liblouis/helper are
reported as explicit SKIPs, never silent passes.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parents[2]

from common import (  # noqa: E402
    Result,
    check_brltty,
    check_libbrlapi,
    check_liblouis,
    check_unshare,
)
from helper_client import find_helper, helper_source_present  # noqa: E402
from scenarios import SCENARIOS, run_scenario  # noqa: E402
from selftest import run_selftests  # noqa: E402


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="gorca braille virtual-display harness (ADR-0009 section 14.4)"
    )
    parser.add_argument("--selftest-only", action="store_true", help="run self-tests only")
    parser.add_argument("--scenarios-only", action="store_true", help="run scenarios only")
    parser.add_argument("--only", action="append", default=[], metavar="NAME", help="run one scenario")
    parser.add_argument("--list", action="store_true", help="list scenario names and exit")
    parser.add_argument("--helper", metavar="PATH", help="gorca-braille-helper binary")
    parser.add_argument("--build", action="store_true", help="build the helper with cargo first")
    parser.add_argument("--json", metavar="PATH", help="write a JSON report to PATH")
    parser.add_argument("--fail-on-skip", action="store_true", help="exit 1 if anything was skipped")
    parser.add_argument("--in-ns", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--ns-reason", metavar="TEXT", help=argparse.SUPPRESS)
    return parser.parse_args(argv)


def maybe_build_helper() -> None:
    if not helper_source_present():
        print(
            "NOTE: crates/gorca-braille-brlapi/src/bin/gorca-braille-helper.rs is not present; "
            "cannot build the helper yet",
            flush=True,
        )
        return
    # One cargo build at a time: wait briefly for another active cargo process.
    if shutil.which("pgrep"):
        for attempt in range(60):
            probe = subprocess.run(
                ["pgrep", "-x", "cargo"],
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                check=False,
            )
            if probe.returncode != 0:
                break
            if attempt == 0:
                print("waiting for another cargo build to finish...", flush=True)
            time.sleep(2.0)
    cmd = ["cargo", "build", "-p", "gorca-braille-brlapi", "--bin", "gorca-braille-helper"]
    print("building: " + " ".join(cmd), flush=True)
    proc = subprocess.run(cmd, cwd=str(REPO_ROOT), check=False)
    if proc.returncode != 0:
        print(f"NOTE: helper build failed with status {proc.returncode}", flush=True)


def _print_result(result: Result) -> None:
    print(result.line(), flush=True)
    if result.status == "FAIL" and result.log_dir:
        print(f"  artifacts: {result.log_dir}", flush=True)


def _write_json(path: str, results: list[Result], meta: dict) -> None:
    data = {
        "timestamp": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "meta": meta,
        "results": [
            {
                "name": r.name,
                "status": r.status,
                "detail": r.detail,
                "metrics": r.metrics,
                "duration_s": round(r.duration, 3),
                "log_dir": r.log_dir,
            }
            for r in results
        ],
    }
    target = Path(path)
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")


def _pure_fallback(reason: str, args: argparse.Namespace) -> int:
    print(f"SKIP selftest/environment: {reason}", flush=True)
    print(f"SKIP all scenarios: {reason}", flush=True)
    tmp_root = tempfile.mkdtemp(prefix="gorca-brl-pure-")
    try:
        results = run_selftests(tmp_root)
    finally:
        shutil.rmtree(tmp_root, ignore_errors=True)
    # Drop the namespace-dependent env selftest result already emitted as SKIP above.
    filtered = [
        r
        for r in results
        if not (r.name == "selftest/environment" and r.status == "SKIP")
    ]
    for result in filtered:
        _print_result(result)
    if args.json:
        _write_json(args.json, filtered, {"namespace": reason})
    failed = any(r.status == "FAIL" for r in filtered)
    return 1 if failed else 0


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    if args.list:
        for name, _ in SCENARIOS:
            print(name)
        return 0
    if args.only:
        known = {name for name, _ in SCENARIOS}
        unknown = [name for name in args.only if name not in known]
        if unknown:
            print(f"unknown scenario(s): {', '.join(unknown)}", file=sys.stderr)
            return 2
        args.only = list(dict.fromkeys(args.only))

    in_ns = os.environ.get("GORCA_BRAILLE_NS") == "1" or args.in_ns
    if not in_ns:
        if args.build:
            maybe_build_helper()
        unshare_ok, reason = check_unshare()
        if not unshare_ok:
            return _pure_fallback(reason, args)
        wrapper = HERE / "bin" / "braille-ns.sh"
        if not wrapper.is_file():
            print(f"missing namespace wrapper {wrapper}", file=sys.stderr)
            return 2
        python = "/usr/bin/python3" if os.path.exists("/usr/bin/python3") else sys.executable
        inner_args = [a for a in argv if a != "--build"]
        if args.helper:
            helper_abs = str(Path(args.helper).expanduser().resolve())
            if "--helper" in inner_args:
                idx = inner_args.index("--helper")
                inner_args[idx + 1] = helper_abs
        cmd = [str(wrapper), python, str(Path(__file__).resolve()), "--in-ns", *inner_args]
        os.execv(str(wrapper), cmd)
        return 2  # unreachable

    root = os.environ.get("GORCA_BRAILLE_ROOT") or tempfile.mkdtemp(prefix="gorca-brl-")
    os.makedirs(root, exist_ok=True)
    results: list[Result] = []
    meta: dict = {
        "namespace_root": root,
        "helper": None,
        "brltty": None,
        "libbrlapi": None,
        "liblouis": None,
    }

    if not args.scenarios_only:
        results.extend(run_selftests(root))

    if not args.selftest_only:
        brltty_ok, brltty_detail = check_brltty()
        brlapi_ok, brlapi_detail = check_libbrlapi()
        louis_ok, louis_detail = check_liblouis()
        meta["brltty"] = brltty_detail
        meta["libbrlapi"] = brlapi_detail
        meta["liblouis"] = louis_detail
        helper_path = find_helper(args.helper)
        meta["helper"] = str(helper_path) if helper_path else None
        skip_reason: str | None = None
        if not brltty_ok:
            skip_reason = f"brltty unavailable: {brltty_detail}"
        elif not brlapi_ok:
            skip_reason = f"libbrlapi unavailable: {brlapi_detail}"
        elif not louis_ok:
            skip_reason = f"liblouis unavailable: {louis_detail}"
        elif helper_path is None:
            expected = os.environ.get("CARGO_TARGET_DIR", str(REPO_ROOT / "target"))
            skip_reason = (
                "gorca-braille-helper not built "
                f"(looked for {expected}/debug/gorca-braille-helper and release; "
                "set GORCA_BRAILLE_HELPER, pass --helper PATH, or use --build)"
            )
        selected = [
            (name, fn)
            for name, fn in SCENARIOS
            if not args.only or name in args.only
        ]
        for name, fn in selected:
            if skip_reason is not None:
                results.append(Result(f"scenario/{name}", "SKIP", skip_reason))
                continue
            assert helper_path is not None
            result = run_scenario(name, fn, root, str(helper_path))
            results.append(result)

    for result in results:
        _print_result(result)

    pass_count = sum(1 for r in results if r.status == "PASS")
    fail_count = sum(1 for r in results if r.status == "FAIL")
    skip_count = sum(1 for r in results if r.status == "SKIP")
    selftest_pass = sum(1 for r in results if r.status == "PASS" and r.name.startswith("selftest/"))
    selftest_fail = sum(1 for r in results if r.status == "FAIL" and r.name.startswith("selftest/"))
    scen_pass = sum(1 for r in results if r.status == "PASS" and r.name.startswith("scenario/"))
    scen_fail = sum(1 for r in results if r.status == "FAIL" and r.name.startswith("scenario/"))
    scen_skip = sum(1 for r in results if r.status == "SKIP" and r.name.startswith("scenario/"))
    print(
        f"SUMMARY: selftest pass={selftest_pass} fail={selftest_fail}; "
        f"scenarios pass={scen_pass} fail={scen_fail} skip={scen_skip}; "
        f"total pass={pass_count} fail={fail_count} skip={skip_count}",
        flush=True,
    )

    if args.json:
        _write_json(args.json, results, meta)
    if fail_count:
        return 1
    if args.fail_on_skip and skip_count:
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
