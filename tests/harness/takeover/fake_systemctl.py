#!/usr/bin/python3
"""Stateful fake `systemctl --user` for takeover harness tests (private sessions only).

State lives in $FAKE_SYSTEMD_DIR/state.json (JSON: unit -> {"state": ..., "starts": n}).
Every call is appended to $FAKE_SYSTEMD_DIR/calls.log as one line with the arguments.
Only the commands the dispatcher uses are implemented, plus control commands prefixed `_`.
Never talks to the host user manager; refuses to run outside a private session.
"""
import fcntl
import json
import os
import sys

ROOT = os.environ.get("GORCA_HARNESS_DIR", "")
if os.environ.get("GORCA_PRIVATE_SESSION") != "1" or not ROOT or "/gorca-h." not in ROOT:
    sys.exit("fake_systemctl: private session only")
DIR = os.environ.get("FAKE_SYSTEMD_DIR")
if not DIR or not os.path.abspath(DIR).startswith(os.path.abspath(ROOT)):
    sys.exit("fake_systemctl: FAKE_SYSTEMD_DIR must be under GORCA_HARNESS_DIR")
os.makedirs(DIR, exist_ok=True)
STATE = os.path.join(DIR, "state.json")
LOCK = os.path.join(DIR, "state.lock")
CALLS = os.path.join(DIR, "calls.log")


def load():
    try:
        with open(STATE) as f:
            return json.load(f)
    except (OSError, ValueError):
        return {}


def save(state):
    tmp = STATE + ".tmp"
    with open(tmp, "w") as f:
        json.dump(state, f, sort_keys=True)
    os.replace(tmp, STATE)


def main(argv):
    args = [a for a in argv if a not in ("--user", "--quiet", "-q")]
    with open(CALLS, "a") as f:
        f.write(" ".join(argv) + "\n")
    with open(LOCK, "w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        state = load()
        if not args:
            return 1
        cmd = args[0]
        rest = args[1:]
        if cmd == "daemon-reload":
            return 0
        if cmd == "_set":
            unit, value = rest[0], rest[1]
            state.setdefault(unit, {"state": "inactive", "starts": 0})["state"] = value
            save(state)
            return 0
        if cmd == "_get":
            unit = rest[0]
            print(state.get(unit, {}).get("state", "inactive"))
            return 0
        if cmd == "_reset":
            save({})
            return 0
        if cmd == "is-active":
            if not rest:
                return 1
            unit = rest[-1]
            st = state.get(unit, {}).get("state", "inactive")
            if "--quiet" not in argv and "-q" not in argv:
                print(st)
            return 0 if st in ("active", "activating", "reloading") else 3
        if cmd == "reset-failed":
            if not rest:
                return 1
            unit = rest[-1]
            u = state.setdefault(unit, {"state": "inactive", "starts": 0})
            if u.get("state") in ("failed", "activating"):
                u["state"] = "inactive"
            save(state)
            return 0
        if cmd == "start":
            if not rest:
                return 1
            unit = rest[-1]
            u = state.setdefault(unit, {"state": "inactive", "starts": 0})
            u["starts"] = u.get("starts", 0) + 1
            if unit == "gorca.service":
                mode = os.environ.get("FAKE_SYSTEMCTL_START", "active")
                if mode == "fail":
                    u["state"] = "failed"
                    save(state)
                    return 1
                if mode == "crash":
                    u["state"] = "failed"
                    fb = state.setdefault("gorca-fallback.service", {"state": "inactive", "starts": 0})
                    fb["state"] = "active"
                    save(state)
                    return 0
            u["state"] = "active"
            save(state)
            return 0
        if cmd == "stop":
            if not rest:
                return 1
            unit = rest[-1]
            state.setdefault(unit, {"state": "inactive", "starts": 0})["state"] = "inactive"
            save(state)
            return 0
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
