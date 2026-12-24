#!/usr/bin/python3
"""Fake `orca` for takeover harness tests: logs its invocation path and exits 0."""
import os
import sys

ROOT = os.environ.get("GORCA_HARNESS_DIR", "")
if os.environ.get("GORCA_PRIVATE_SESSION") != "1" or not ROOT or "/gorca-h." not in ROOT:
    sys.exit("fake_orca: private session only")
log = os.environ.get("FAKE_ORCA_LOG")
if not log or not os.path.abspath(log).startswith(os.path.abspath(ROOT)):
    sys.exit("fake_orca: FAKE_ORCA_LOG must be under GORCA_HARNESS_DIR")
with open(log, "a") as f:
    f.write("pid=%d argv=%r\n" % (os.getpid(), sys.argv[1:]))
sys.exit(0)
