#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Build the S-6 pass/fail matrix from a preserved attempt directory.

Usage: tests/chooser/summarize.py <attempt-dir>

Reads every ``*.log`` in the attempt directory, extracts the ``S6|row|status|detail`` lines and
the cargo test results, and writes ``matrix.md`` next to the logs. Missing or malformed input is
an error (exit 2); an empty matrix is written when nothing matched so a failed run is visible.
"""

from __future__ import annotations

import pathlib
import re
import sys

ANSI = re.compile(r"\x1b\[[0-9;]*m")
# Under --nocapture, cargo prints `test <name> ... ` before the test's eprintln, so the metric
# line may follow the test name on the same physical line.
S6 = re.compile(r"S6\|([^|]+)\|([^|]+)\|(.*)$")
TEST_LINE = re.compile(r"^test (\S+) \.\.\. (ok|FAILED|ignored)\s*$")
TEST_START = re.compile(r"^test (\S+) \.\.\.\s")
RESULT = re.compile(
    r"^test result: (ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;"
)
PANIC = re.compile(r"^thread '([^']+)' \(\d+\) panicked at ([^:]+):(\d+):(\d+):$")
EXIT = re.compile(r"^### exit: (-?\d+)\s*$")


def cell(text: str) -> str:
    return str(text).replace("|", "\\|").replace("\n", " ").strip()


def parse_log(path: pathlib.Path) -> dict:
    text = path.read_text(errors="replace")
    rows: list[tuple[str, str, str]] = []
    tests: dict[str, str] = {}
    order: list[str] = []
    panics: dict[str, str] = {}
    result: tuple[str, int, int, int] | None = None
    exit_code: int | None = None
    pending: str | None = None
    pending_panic: str | None = None

    for raw in text.splitlines():
        line = ANSI.sub("", raw).rstrip("\r")
        m_exit = EXIT.match(line)
        if m_exit:
            exit_code = int(m_exit.group(1))
            continue
        m_s6 = S6.search(line)
        if m_s6:
            rows.append((m_s6.group(1).strip(), m_s6.group(2).strip(), m_s6.group(3).strip()))
            # Do not continue: under --nocapture an S6 line can share the physical line with
            # `test <name> ... `, which must still open the pending test.
        m = RESULT.match(line)
        if m:
            result = (m.group(1), int(m.group(2)), int(m.group(3)), int(m.group(4)))
            continue
        m = PANIC.match(line)
        if m:
            pending_panic = m.group(1)
            continue
        if pending_panic is not None:
            if line and not line.startswith("note:"):
                panics.setdefault(pending_panic, line.strip())
                pending_panic = None
            elif line.startswith("note:"):
                pending_panic = None
            continue
        m = TEST_LINE.match(line)
        if m:
            name, status = m.group(1), m.group(2)
            if name not in tests:
                order.append(name)
            tests[name] = status
            if pending == name:
                pending = None
            continue
        m = TEST_START.match(line)
        if m:
            pending = m.group(1)
            continue
        stripped = line.strip()
        if pending is not None and stripped in ("ok", "FAILED", "ignored"):
            if pending not in tests:
                order.append(pending)
            tests[pending] = stripped
            pending = None
    return {
        "name": path.stem,
        "rows": rows,
        "tests": [(name, tests[name], panics.get(name, "")) for name in order],
        "result": result,
        "exit": exit_code,
    }


def main(argv: list[str]) -> int:
    if len(argv) != 2:
        print(__doc__.strip(), file=sys.stderr)
        return 2
    attempt = pathlib.Path(argv[1])
    if not attempt.is_dir():
        print(f"not a directory: {attempt}", file=sys.stderr)
        return 2
    logs = sorted(attempt.glob("*.log"))
    if not logs:
        print(f"no *.log files in {attempt}", file=sys.stderr)
        return 2
    meta_path = attempt / "meta.txt"
    meta = meta_path.read_text(errors="replace") if meta_path.exists() else ""
    parsed = [parse_log(p) for p in logs]

    lines: list[str] = []
    lines.append(f"# S-6 acceptance results — {attempt.name}")
    lines.append("")
    lines.append(f"Attempt directory: `{attempt}`")
    lines.append("")
    if meta.strip():
        lines.append("## Environment")
        lines.append("")
        lines.append("```text")
        lines.append(meta.rstrip())
        lines.append("```")
        lines.append("")

    lines.append("## S6 metrics")
    lines.append("")
    all_rows = [(r, s, d, log["name"]) for log in parsed for (r, s, d) in log["rows"]]
    lines.append("| Row | Status | Detail | Log |")
    lines.append("|---|---|---|---|")
    for row, status, detail, logname in all_rows:
        lines.append(f"| {cell(row)} | {cell(status)} | {cell(detail)} | {cell(logname)} |")
    if not all_rows:
        lines.append("| _none_ | — | no `S6|...` lines captured | — |")
    lines.append("")
    s6_counts: dict[str, int] = {}
    for _row, status, _detail, _logname in all_rows:
        s6_counts[status] = s6_counts.get(status, 0) + 1
    lines.append(
        "S6 row totals: "
        + ", ".join(f"{k}={v}" for k, v in sorted(s6_counts.items()))
        if s6_counts
        else "S6 row totals: none"
    )
    lines.append("")

    lines.append("## Test functions")
    lines.append("")
    lines.append("| Test | Status | Log | Panic / failure line |")
    lines.append("|---|---|---|---|")
    any_tests = False
    for log in parsed:
        for name, status, panic in log["tests"]:
            any_tests = True
            lines.append(
                f"| `{cell(name)}` | {cell(status)} | {cell(log['name'])} | {cell(panic)} |"
            )
    if not any_tests:
        lines.append("| _none_ | — | — | no cargo test results captured |")
    lines.append("")

    lines.append("## Suites")
    lines.append("")
    lines.append("| Log | Exit | Result | Passed | Failed | Ignored |")
    lines.append("|---|---|---|---|---|---|")
    totals_passed = totals_failed = totals_ignored = 0
    for log in parsed:
        if log["result"] is None:
            result = "no test result line"
            passed = failed = ignored = 0
        else:
            status, passed, failed, ignored = log["result"]
            result = status
            totals_passed += passed
            totals_failed += failed
            totals_ignored += ignored
        exit_text = "?" if log["exit"] is None else str(log["exit"])
        lines.append(
            f"| {cell(log['name'])} | {exit_text} | {cell(result)} | {passed} | {failed} | {ignored} |"
        )
    lines.append("")
    lines.append(
        f"Totals across logs: passed={totals_passed}, failed={totals_failed}, ignored={totals_ignored}"
    )
    lines.append("")

    failed_tests = [
        (name, log["name"], panic)
        for log in parsed
        for (name, status, panic) in log["tests"]
        if status == "FAILED"
    ]
    failed_rows = [(r, d, logname) for (r, s, d, logname) in all_rows if s == "FAIL"]
    if failed_tests or failed_rows:
        lines.append("## Failures")
        lines.append("")
        for row, detail, logname in failed_rows:
            lines.append(f"- S6 row `{row}` FAIL ({logname}): {detail}")
        seen: set[str] = set()
        for name, logname, panic in failed_tests:
            if name in seen:
                continue
            seen.add(name)
            msg = f": {panic}" if panic else ""
            lines.append(f"- Test `{name}` FAILED ({logname}){msg}")
        lines.append("")

    out = attempt / "matrix.md"
    out.write_text("\n".join(lines) + "\n")
    print(f"matrix: {out}")
    print(
        f"S6 rows: {s6_counts or {}}; tests: passed={totals_passed} failed={totals_failed}; "
        f"failed rows={len(failed_rows)} failed tests={len(failed_tests)}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
