#!/usr/bin/env python3
"""Write a machine-readable Cargo test result JSON for an representation evidence suite.

Parses `cargo test -- --nocapture` output even when test output interleaves with the harness
line: a "test <name> ... " line with output after it is resolved by the following standalone
ok/FAILED/ignored result or by an explicit SKIP: marker. Never overwrites an existing result
file (a suffixed path is used instead).
"""
import argparse
import datetime
import json
import os
import re
import sys

ANSI = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")


def strip_ansi(s):
    return ANSI.sub("", s)


def host_info():
    u = os.uname()
    try:
        load = os.getloadavg()
    except OSError:
        load = [0.0, 0.0, 0.0]
    gov = None
    for path in (
        "/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor",
        "/sys/devices/system/cpu/cpufreq/policy0/scaling_governor",
    ):
        try:
            with open(path, encoding="utf-8") as f:
                gov = f.read().strip()
                break
        except OSError:
            pass
    mem_available_kb = None
    try:
        with open("/proc/meminfo", encoding="utf-8") as f:
            for line in f:
                if line.startswith("MemAvailable:"):
                    mem_available_kb = int(line.split()[1])
                    break
    except OSError:
        pass
    return {
        "sysname": u.sysname,
        "release": u.release,
        "machine": u.machine,
        "cpus": os.cpu_count(),
        "loadavg": [round(x, 3) for x in load],
        "cpu_governor": gov,
        "mem_available_kb": mem_available_kb,
    }


def parse_log(path):
    tests = {}
    pending = None
    summary = None
    skip_lines = []
    try:
        with open(path, encoding="utf-8", errors="replace") as f:
            lines = [strip_ansi(line.rstrip("\n")) for line in f]
    except OSError:
        lines = []

    for line in lines:
        if "SKIP:" in line or line.startswith("SKIPPED"):
            skip_lines.append(line.strip())
        m = re.match(r"^test (\S+) \.\.\.\s*(.*)$", line)
        if m:
            name, rest = m.group(1), m.group(2).strip()
            status = None
            reason = None
            if rest.startswith("ok"):
                status = "PASS"
            elif rest.startswith("FAILED"):
                status = "FAIL"
            elif rest.startswith("ignored"):
                status = "IGNORED"
            elif rest.startswith("SKIP"):
                status = "SKIP"
                reason = rest
            if status is None:
                pending = name
                tests[name] = {"status": "RUNNING"}
            else:
                tests[name] = {"status": status}
                if reason:
                    tests[name]["reason"] = reason
                pending = None
            continue
        stripped = line.strip()
        if pending is not None:
            if stripped == "ok":
                if tests[pending].get("status") == "RUNNING":
                    tests[pending]["status"] = "PASS"
                pending = None
            elif stripped == "FAILED":
                tests[pending]["status"] = "FAIL"
                pending = None
            elif stripped == "ignored":
                tests[pending]["status"] = "IGNORED"
                pending = None
            elif "SKIP:" in stripped:
                tests[pending] = {"status": "SKIP", "reason": stripped}
                pending = None
        m = re.search(
            r"test result: (\w+)\. (\d+) passed; (\d+) failed; (\d+) ignored", line
        )
        if m:
            passed, failed, ignored = int(m.group(2)), int(m.group(3)), int(m.group(4))
            if summary is None:
                summary = {
                    "result": m.group(1),
                    "passed": passed,
                    "failed": failed,
                    "ignored": ignored,
                    "binaries": 1,
                }
            else:
                # A workspace/package run executes several test binaries (lib, integration,
                # doc-tests); aggregate all summaries instead of keeping only the last one.
                summary["result"] = (
                    "ok"
                    if summary["result"] == "ok" and m.group(1) == "ok"
                    else "FAILED"
                )
                summary["passed"] += passed
                summary["failed"] += failed
                summary["ignored"] += ignored
                summary["binaries"] += 1
    for name, info in list(tests.items()):
        if info.get("status") == "RUNNING":
            tests[name] = {"status": "FAIL", "reason": "test did not finish"}
    return tests, summary, skip_lines


def unique_path(path):
    if not os.path.exists(path):
        return path
    base, ext = os.path.splitext(path)
    for i in range(1, 1000):
        cand = f"{base}.{i}{ext}"
        if not os.path.exists(cand):
            return cand
    raise RuntimeError(f"cannot find a unique result path for {path}")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--suite", required=True)
    ap.add_argument("--log", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--command", required=True)
    ap.add_argument("--exit-code", type=int, required=True)
    ap.add_argument(
        "--private-session",
        choices=["yes", "no", "na"],
        default="na",
    )
    ap.add_argument("--evidence-dir", default=None)
    ap.add_argument("--profile", default=None)
    args = ap.parse_args()

    tests, summary, skip_lines = parse_log(args.log)
    skipped = [(n, t) for n, t in tests.items() if t.get("status") == "SKIP"]
    ignored = [(n, t) for n, t in tests.items() if t.get("status") == "IGNORED"]
    failed = [(n, t) for n, t in tests.items() if t.get("status") == "FAIL"]

    reasons = []
    if args.exit_code == 70 and not tests:
        status = "SKIP"
        reasons.append("private-session setup failed (exit 70); see log")
    elif args.exit_code != 0:
        status = "FAIL"
        reasons.append(f"command exited {args.exit_code}")
    elif skipped or ignored or (summary and summary["ignored"] > 0):
        status = "SKIP"
        reasons.extend(t.get("reason", "ignored") for _, t in skipped)
        if ignored or (summary and summary["ignored"] > 0):
            reasons.append(
                f"{summary['ignored'] if summary else len(ignored)} test(s) ignored (documented marker; run the private-session wrapper)"
            )
        reasons.extend(skip_lines)
        # Keep the first reason concise and deterministic.
        reasons = list(dict.fromkeys(reasons))
    elif summary is None:
        status = "FAIL"
        reasons.append("no cargo test summary found in log")
    elif summary["failed"] > 0 or failed:
        status = "FAIL"
        reasons.append(f"{summary['failed']} test(s) failed")
    elif summary["passed"] == 0:
        status = "SKIP"
        reasons.append("no tests were executed")
    else:
        status = "PASS"

    artifacts = []
    if args.evidence_dir and os.path.isdir(args.evidence_dir):
        for root, _dirs, files in os.walk(args.evidence_dir):
            for fn in sorted(files):
                full = os.path.join(root, fn)
                artifacts.append(os.path.relpath(full, args.evidence_dir))
    payload = {
        "schema": 1,
        "kind": "gorca-representation-result",
        "suite": args.suite,
        "generated_utc": datetime.datetime.now(datetime.timezone.utc).strftime(
            "%Y-%m-%dT%H:%M:%SZ"
        ),
        "status": status,
        "skip_reasons": reasons,
        "command": args.command,
        "exit_code": args.exit_code,
        "private_session": args.private_session == "yes",
        "profile": args.profile,
        "log": os.path.abspath(args.log),
        "evidence_dir": os.path.abspath(args.evidence_dir)
        if args.evidence_dir
        else None,
        "artifacts": artifacts,
        "tests": tests,
        "summary": summary,
        "host": host_info(),
    }
    out = unique_path(os.path.abspath(args.out))
    os.makedirs(os.path.dirname(out), exist_ok=True)
    with open(out, "w", encoding="utf-8") as f:
        json.dump(payload, f, sort_keys=True, indent=2)
        f.write("\n")
    print(f"RESULT_JSON={out}")
    print(f"STATUS={status}")
    if status == "FAIL":
        return 1
    if status == "SKIP":
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
