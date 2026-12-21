#!/usr/bin/python3
"""Transparent timestamping proxy for gorca-braille-helper protocol v1.

Used only by the daemon perf harness (GORCA_BRAILLE_HELPER points here).
Spawns the real helper named by GORCA_BRAILLE_REAL_HELPER, forwards every
frame byte-for-byte in both directions, and appends one JSON line per frame
to GORCA_BRAILLE_PROXY_LOG with CLOCK_MONOTONIC nanoseconds:

    {"t_ns":..., "dir":"c2s"|"s2c", "tag":<int>, "len":<payload len>}

The real helper's PID is written to GORCA_BRAILLE_PROXY_PIDFILE so the B3
scenario can kill only that recorded child.  On stdin EOF the proxy closes the
child's stdin and exits after the child flushes; on SIGTERM it terminates the
recorded child and exits.  It never signals any other process.
"""

from __future__ import annotations

import json
import os
import signal
import subprocess
import sys
import threading
import time


def _log_line(log, direction: str, tag: int, payload_len: int) -> None:
    record = {
        "t_ns": time.monotonic_ns(),
        "dir": direction,
        "tag": tag,
        "len": payload_len,
    }
    line = json.dumps(record, separators=(",", ":")) + "\n"
    log.write(line)
    log.flush()


def _read_exact(fd: int, n: int) -> bytes | None:
    chunks = bytearray()
    while len(chunks) < n:
        try:
            data = os.read(fd, n - len(chunks))
        except InterruptedError:
            continue
        except OSError:
            return None
        if not data:
            return None
        chunks += data
    return bytes(chunks)


def _pump(src_fd: int, dst_fd: int, direction: str, log, stop: threading.Event) -> None:
    while not stop.is_set():
        header = _read_exact(src_fd, 4)
        if header is None:
            break
        payload_len = int.from_bytes(header, "little")
        if payload_len > 1 << 20:
            break
        body = _read_exact(src_fd, payload_len + 1)
        if body is None:
            break
        tag = body[0]
        _log_line(log, direction, tag, payload_len)
        try:
            os.write(dst_fd, header + body)
        except OSError:
            break
    stop.set()
    try:
        if direction == "c2s":
            # Client went away: close the child's stdin so it exits cleanly.
            pass
    except OSError:
        pass


def main() -> int:
    real = os.environ.get("GORCA_BRAILLE_REAL_HELPER")
    log_path = os.environ.get("GORCA_BRAILLE_PROXY_LOG")
    if not real or not log_path:
        sys.stderr.write("helper_proxy: GORCA_BRAILLE_REAL_HELPER and GORCA_BRAILLE_PROXY_LOG required\n")
        return 64
    log = open(log_path, "a", buffering=1, encoding="utf-8")
    child = subprocess.Popen(
        [real],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=None,
        close_fds=True,
    )
    assert child.stdin is not None and child.stdout is not None
    c_in = child.stdin.fileno()
    c_out = child.stdout.fileno()
    pidfile = os.environ.get("GORCA_BRAILLE_PROXY_PIDFILE")
    if pidfile:
        try:
            with open(pidfile, "w", encoding="utf-8") as handle:
                handle.write(f"{child.pid}\n")
        except OSError:
            pass
    stop = threading.Event()

    def on_term(_signum, _frame):
        stop.set()
        try:
            child.terminate()
        except OSError:
            pass

    signal.signal(signal.SIGTERM, on_term)
    signal.signal(signal.SIGINT, on_term)

    t_up = threading.Thread(
        target=_pump, args=(0, c_in, "c2s", log, stop), name="proxy-c2s", daemon=True
    )
    t_down = threading.Thread(
        target=_pump, args=(c_out, 1, "s2c", log, stop), name="proxy-s2c", daemon=True
    )
    t_up.start()
    t_down.start()
    t_down.join()
    try:
        if child.stdin:
            child.stdin.close()
    except OSError:
        pass
    try:
        child.wait(timeout=1.5)
    except subprocess.TimeoutExpired:
        try:
            child.kill()
        except OSError:
            pass
        try:
            child.wait(timeout=1.0)
        except subprocess.TimeoutExpired:
            pass
    stop.set()
    try:
        log.close()
    except OSError:
        pass
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
