#!/usr/bin/python3
"""SM-6 watcher: snapshots the private GNOME Shell AT-SPI tree while 100 clipboard copies run.

Uses Cache.GetItems when the Shell exports it, otherwise walks Accessible.GetChildren
(the Shell's cache interface is not exported in this rig). Only paths that appear after the
baseline are resolved (role/name/description) and checked for indicator/prompt shapes.

Usage (inside the rig's private environment, never the live session):
  GORCA_SHELL_PID=$(cat $W/shell.pid) /usr/bin/python3 s10_shell_watch.py OUT_JSON READY_FILE STOP_FILE
"""
import json
import os
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "shell"))
import probe_shell as ps  # noqa: E402

ACC = ps.ACC
SENSITIVE_WORDS = (
    "shar", "record", "cast", "osd", "dialog", "consent", "prompt", "permission",
    "screen", "clipboard", "indicator", "locked", "unlock", "notification", "allow",
)
SENSITIVE_ROLES = {"dialog", "alert", "notification", "info-bar", "status-bar", "popup-menu", "window"}


def find_shell(peer, shell_pid):
    reg = peer.call("org.a11y.atspi.Registry", "/org/a11y/atspi/accessible/root", ACC, "GetChildren")
    if ps.iserr(reg):
        return None
    for bus, path in reg[0]:
        pid = peer.call(
            "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
            "GetConnectionUnixProcessID", (bus,), "(s)",
        )
        if not ps.iserr(pid) and pid[0] == shell_pid:
            return bus, path
    return None


def walk_paths(peer, bus, root, max_nodes=6000):
    """Return {path: parent_path} by walking Accessible.GetChildren (one call per node)."""
    parents = {root: None}
    stack = [root]
    while stack and len(parents) < max_nodes:
        path = stack.pop()
        kids = peer.call(bus, path, ACC, "GetChildren", timeout=1500)
        if ps.iserr(kids):
            continue
        for cbus, cpath in kids[0]:
            if cbus != bus or cpath in parents:
                continue
            parents[cpath] = path
            stack.append(cpath)
    return parents


def describe(peer, bus, path, parents):
    role = peer.call(bus, path, ACC, "GetRoleName", timeout=1500)
    role = role[0] if not ps.iserr(role) and role else "?"
    name = peer.prop(bus, path, ACC, "Name")
    name = "" if ps.iserr(name) or name is None else str(name)
    desc = peer.prop(bus, path, ACC, "Description")
    desc = "" if ps.iserr(desc) or desc is None else str(desc)
    chain = []
    cur = path
    for _ in range(6):
        cur = parents.get(cur)
        if not cur:
            break
        r = peer.call(bus, cur, ACC, "GetRoleName", timeout=1000)
        n = peer.prop(bus, cur, ACC, "Name")
        chain.append("%s:%s" % (r[0] if not ps.iserr(r) and r else "?", n if not ps.iserr(n) and n else "-"))
    return {
        "role": role,
        "name": name,
        "desc": desc,
        "chain": " < ".join(chain),
    }


def is_suspicious(node):
    label = ("%s %s %s %s" % (node["role"], node["name"], node["desc"], node["chain"])).lower()
    return node["role"] in SENSITIVE_ROLES or any(w in label for w in SENSITIVE_WORDS)


def main():
    out_path, ready_path, stop_path = sys.argv[1], sys.argv[2], sys.argv[3]
    shell_pid = int(os.environ.get("GORCA_SHELL_PID", "0") or 0)
    peer = ps.Peer(ps.A11Y)
    shell = None
    deadline = time.monotonic() + 30
    while shell is None and time.monotonic() < deadline:
        shell = find_shell(peer, shell_pid)
        if shell is None:
            time.sleep(0.2)
    result = {
        "shell_pid": shell_pid,
        "shell_bus": shell[0] if shell else None,
        "mode": "accessibility_walk",
        "polls": 0,
        "baseline_nodes": 0,
        "max_nodes": 0,
        "added_showing": [],
        "suspicious": [],
        "errors": [],
    }
    if shell is None:
        result["errors"].append("shell bus not found on the private a11y bus")
        open(out_path, "w").write(json.dumps(result, indent=1))
        open(ready_path, "w").write("error\n")
        return
    bus, root = shell
    base = walk_paths(peer, bus, root)
    if not base:
        result["errors"].append("baseline tree walk returned no nodes")
        open(out_path, "w").write(json.dumps(result, indent=1))
        open(ready_path, "w").write("error\n")
        return
    result["baseline_nodes"] = len(base)
    result["max_nodes"] = len(base)
    open(ready_path, "w").write("ready\n")

    seen_added = {}
    suspicious = {}
    end = time.monotonic() + 120
    while time.monotonic() < end and not os.path.exists(stop_path):
        parents = walk_paths(peer, bus, root)
        result["polls"] += 1
        result["max_nodes"] = max(result["max_nodes"], len(parents))
        for path in parents:
            if path in base or path in seen_added:
                continue
            node = describe(peer, bus, path, parents)
            seen_added[path] = node
            if is_suspicious(node):
                suspicious[path] = node
        time.sleep(0.05)

    result["added_showing"] = [
        "%s|%s|%s" % (n["role"], n["name"], n["desc"]) for n in seen_added.values()
    ]
    result["suspicious"] = [
        "%s|%s|%s|%s" % (n["role"], n["name"], n["desc"], n["chain"]) for n in suspicious.values()
    ]
    with open(out_path, "w") as f:
        json.dump(result, f, indent=1)


if __name__ == "__main__":
    main()
