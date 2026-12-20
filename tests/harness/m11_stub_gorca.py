#!/usr/bin/env python3
"""Stub `gorca` for the M11 supervisor emulator self-tests (not the real daemon).

Behaviour per start comes from M11_STUB_PLAN, a colon-separated list like
`exit70:exit70:reset75:run`; the last action repeats. Supported actions:

  exit0 exit1 exit70 exit75      exit with that status
  segv sigkill                   die by that signal (SIGKILL tests RestartPreventExitStatus)
  run                            stay alive; on SIGTERM send STOPPING=1 (when NOTIFY_SOCKET is
                                 set) and exit 0
  notify_run                     send READY=1, then WATCHDOG=1 every 100 ms until stopped
  notify_no_watchdog             send READY=1 and never a watchdog ping (WatchdogSec test)
  notify_no_ready                stay alive without READY=1 (TimeoutStartSec test)
  reset75                        run `systemctl --user reset-failed <unit>` (PATH shim) and exit 75
                                 (the leave-safe-mode path at the start limit)

Writes start records to M11_STUB_LOG when set.
"""
import json
import os
import signal
import socket
import subprocess
import sys
import time
from pathlib import Path

stop = False


def _on_signal(signum, _frame):
    global stop
    stop = True


def notify(text):
    sock = os.environ.get("NOTIFY_SOCKET")
    if not sock:
        return
    s = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
    try:
        addr = "\0" + sock[1:] if sock.startswith("@") else sock
        s.sendto((text + "\n").encode(), addr)
    except OSError:
        pass
    finally:
        s.close()


def main():
    signal.signal(signal.SIGTERM, _on_signal)
    signal.signal(signal.SIGINT, _on_signal)
    counter_path = Path(os.environ.get("M11_STUB_COUNTER", "stub.count"))
    n = int(counter_path.read_text()) if counter_path.exists() else 0
    n += 1
    counter_path.write_text(str(n))
    plan = os.environ.get("M11_STUB_PLAN", "exit0").split(":")
    action = plan[min(n - 1, len(plan) - 1)]
    log = os.environ.get("M11_STUB_LOG")
    if log:
        with open(log, "a") as f:
            f.write(json.dumps({"event": "start", "n": n, "action": action, "pid": os.getpid(),
                                "t": time.monotonic(), "argv": sys.argv}) + "\n")
    if action.startswith("exit"):
        return int(action[4:] or "0")
    if action == "segv":
        os.kill(os.getpid(), signal.SIGSEGV)
        time.sleep(5)
        return 139
    if action == "sigkill":
        os.kill(os.getpid(), signal.SIGKILL)
        time.sleep(5)
        return 137
    if action == "reset75":
        unit = os.environ.get("M11_STUB_UNIT", "gorca.service")
        subprocess.run(["systemctl", "--user", "reset-failed", unit], check=False)
        return 75
    if action == "notify_run":
        notify("READY=1")
        while not stop:
            notify("WATCHDOG=1")
            time.sleep(0.1)
        notify("STOPPING=1")
        return 0
    if action == "notify_no_watchdog":
        notify("READY=1")
        while not stop:
            time.sleep(0.05)
        notify("STOPPING=1")
        return 0
    if action == "notify_no_ready":
        while not stop:
            time.sleep(0.05)
        return 0
    if action == "run":
        while not stop:
            time.sleep(0.02)
        notify("STOPPING=1")
        return 0
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
