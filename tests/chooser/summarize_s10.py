#!/usr/bin/env python3
"""summarize_s10.py - build matrix.md for an S-10 attempt directory from the logs it holds."""
import glob
import os
import re
import sys

ATT = sys.argv[1]
out = ["# M15 S-10 acceptance results", "", "Attempt: `%s`" % ATT, ""]

meta = os.path.join(ATT, "meta.txt")
if os.path.exists(meta):
    out += ["## Environment", "", "```text", open(meta, encoding="utf-8").read().rstrip(), "```", ""]

status = os.path.join(ATT, "status.txt")
if os.path.exists(status):
    out += ["## Status", "", "```text", open(status, encoding="utf-8").read().rstrip(), "```", ""]

METRIC = re.compile(r"^(S10|S6)\|([A-Za-z0-9_.-]+)\|(PASS|FAIL|SKIP)\|(.*)$")
rows = []
for log in sorted(glob.glob(os.path.join(ATT, "*.log"))):
    name = os.path.basename(log)
    for line in open(log, errors="replace"):
        m = METRIC.match(line.strip())
        if m:
            rows.append((m.group(1), m.group(2), m.group(3), m.group(4), name))
if rows:
    out += ["## Metric rows", "", "| Suite | Row | Status | Detail | Log |", "|---|---|---|---|---|"]
    for suite, row, st, detail, log in rows:
        out.append("| %s | %s | %s | %s | %s |" % (suite, row, st, detail.replace("|", "\\|"), log))
    out.append("")

for name, prefix, title in (
    ("w5-release.log", "W5 ", "W5 release output (find 100k)"),
    ("w4-release.log", "W4 ", "W4 release output (elements list 10k)"),
):
    path = os.path.join(ATT, name)
    if os.path.exists(path):
        text = open(path, errors="replace").read()
        lines = [l for l in text.splitlines() if l.startswith(prefix)]
        if lines:
            out += ["## %s" % title, "", "```text"] + lines + ["```", ""]

ps = os.path.join(ATT, "private-shell-run.log")
if os.path.exists(ps):
    lines = [l for l in open(ps, errors="replace").read().splitlines()
             if l.startswith("S10|") or l.startswith("M15|") or "SM6_" in l or l.startswith("test result:") or l.startswith("private-shell rc=")]
    out += ["## Private Shell clipboard run", "", "```text"] + lines + ["```", ""]

STEP = re.compile(
    r"^\| (\S+) \| (P\d) \| ([A-Z/ ]+) \| ([^|]*) \| (.*?) \| (.*?) \| (.*) \|$"
)
for d in sorted(glob.glob(os.path.join(ATT, "e2e-*"))):
    if not os.path.isdir(d):
        continue
    label = os.path.basename(d)[len("e2e-"):]
    files = sorted(glob.glob(os.path.join(d, "*-steps.md")))
    if not files:
        continue
    out += ["## e2e %s" % label, ""]
    for path in files:
        out += ["Source: `%s`" % os.path.relpath(path, ATT), "",
                "| step | P | status | ms | what | wanted | heard / reason |", "|---|---|---|---|---|---|---|"]
        for line in open(path, encoding="utf-8"):
            m = STEP.match(line.rstrip("\n"))
            if m:
                sid, prio, st, ms, what, wanted, heard = m.groups()
                out.append("| %s | %s | %s | %s | %s | %s | %s |" % (
                    sid, prio, st.strip(), ms.strip(), what, wanted, heard.replace("|", "\\|")))
        out.append("")

open(os.path.join(ATT, "matrix.md"), "w", encoding="utf-8").write("\n".join(out) + "\n")
