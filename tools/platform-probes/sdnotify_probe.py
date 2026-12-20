#!/usr/bin/env python3
"""M11 platform probe for the systemd contract of gorca.service (ADR-0013).

Two read-only/local probes:

  listen
      Bind a temporary Unix datagram socket and print `NOTIFY_SOCKET=<path>` so a private-run
      gorca (or any sd_notify sender) can send READY=1 / WATCHDOG=1 / STOPPING=1 / STATUS=...
      datagrams. Every datagram is echoed to stdout, one line per notification. The socket lives
      in a private temporary directory and is removed on exit. Never touches the live bus.

  state-dir
      Start a transient *user* unit with a unique StateDirectory=gorca-m11probe-<rand>,
      ProtectSystem=strict and PrivateUsers=yes, write one file into $STATE_DIRECTORY, verify
      it, then remove the transient unit and its unique directory. It never starts, stops or
      signals gorca.service or any other live unit.

Run with the system Python (3.11+): /usr/bin/python3 -I tools/platform-probes/sdnotify_probe.py ...
"""

import argparse
import os
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path


def cmd_listen(args: argparse.Namespace) -> int:
    tmp = None
    sock_path = args.socket
    if not sock_path:
        tmp = tempfile.mkdtemp(prefix="gorca-sdnotify-")
        sock_path = os.path.join(tmp, "notify.sock")
    else:
        try:
            os.unlink(sock_path)
        except FileNotFoundError:
            pass
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
    try:
        sock.bind(sock_path)
        if args.ready_file:
            ready = Path(args.ready_file)
            ready.parent.mkdir(parents=True, exist_ok=True)
            tmp_ready = ready.with_name(ready.name + ".tmp")
            tmp_ready.write_text(sock_path + "\n", encoding="utf-8")
            tmp_ready.replace(ready)
        print(f"NOTIFY_SOCKET={sock_path}", flush=True)
        deadline = time.monotonic() + args.timeout
        seen: list[str] = []
        stop = False
        while not stop:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                break
            sock.settimeout(min(remaining, 0.25))
            try:
                data = sock.recv(65536)
            except socket.timeout:
                continue
            except OSError:
                break
            text = data.decode("utf-8", "replace")
            for line in text.splitlines():
                if not line:
                    continue
                seen.append(line)
                print(line, flush=True)
                if any(req in line for req in args.stop_on):
                    stop = True
        missing = [req for req in args.require if not any(req in line for line in seen)]
        if missing:
            print("missing: " + ", ".join(missing), file=sys.stderr, flush=True)
            return 1
        return 0
    finally:
        sock.close()
        try:
            os.unlink(sock_path)
        except FileNotFoundError:
            pass
        if tmp:
            shutil.rmtree(tmp, ignore_errors=True)


def cmd_state_dir(args: argparse.Namespace) -> int:
    rand = secrets.token_hex(4)
    name = f"gorca-m11probe-{rand}"
    unit = f"{name}.service"
    state_root = Path(
        os.environ.get("XDG_STATE_HOME") or os.path.join(os.environ.get("HOME", ""), ".local/state")
    )
    state_dir = state_root / name
    shell = (
        'set -eu; '
        'printf "probe-ok" > "$STATE_DIRECTORY/probe.txt"; '
        'cat "$STATE_DIRECTORY/probe.txt"'
    )
    cmd = [
        "systemd-run",
        "--user",
        f"--unit={unit}",
        "--wait",
        "--pipe",
        "--collect",
        "--description=gorca M11 StateDirectory sandbox probe (transient)",
        "--property=ProtectSystem=strict",
        "--property=PrivateUsers=yes",
        "--property=NoNewPrivileges=yes",
        f"--property=StateDirectory={name}",
        "--property=StateDirectoryMode=0700",
        "/bin/sh",
        "-c",
        shell,
    ]
    ok = False
    rc = 1
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, timeout=args.timeout)
        out = proc.stdout.strip()
        err = proc.stderr.strip()
        if proc.returncode == 0 and out == "probe-ok" and (state_dir / "probe.txt").is_file():
            mode = (state_dir.stat().st_mode & 0o777)
            ok = mode == 0o700
            rc = 0 if ok else 1
            print(f"state-dir probe: ok unit={unit} dir={state_dir} mode={oct(mode)}")
        else:
            print(
                f"state-dir probe: FAILED rc={proc.returncode} out={out!r} err={err!r} "
                f"dir_exists={state_dir.is_dir()}",
                file=sys.stderr,
            )
    except subprocess.TimeoutExpired:
        print(f"state-dir probe: timed out after {args.timeout}s (unit {unit})", file=sys.stderr)
        # Stop only our own uniquely named transient unit; never any live gorca unit.
        subprocess.run(["systemctl", "--user", "stop", unit], capture_output=True)
        subprocess.run(["systemctl", "--user", "reset-failed", unit], capture_output=True)
    finally:
        shutil.rmtree(state_dir, ignore_errors=True)
        subprocess.run(["systemctl", "--user", "reset-failed", unit], capture_output=True)
    return rc if ok else 1


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(
        description="gorca M11 sd_notify and StateDirectory sandbox probes (ADR-0013)"
    )
    sub = parser.add_subparsers(dest="cmd", required=True)

    listen = sub.add_parser("listen", help="receive sd_notify datagrams on a temporary socket")
    listen.add_argument("--socket", help="socket path (default: private temp directory)")
    listen.add_argument(
        "--ready-file", help="write the socket path here once bound (for a launcher)"
    )
    listen.add_argument("--timeout", type=float, default=10.0, help="seconds to listen (default 10)")
    listen.add_argument(
        "--require", action="append", default=[], help="a substring that must be seen (repeatable)"
    )
    listen.add_argument(
        "--stop-on",
        action="append",
        default=[],
        help="stop listening when a line contains this substring (repeatable)",
    )

    sdir = sub.add_parser(
        "state-dir",
        help="transient systemd-run --user probe with a unique StateDirectory",
    )
    sdir.add_argument("--timeout", type=float, default=10.0, help="seconds for the transient unit")

    args = parser.parse_args(argv)
    if args.cmd == "listen":
        return cmd_listen(args)
    if args.cmd == "state-dir":
        return cmd_state_dir(args)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
