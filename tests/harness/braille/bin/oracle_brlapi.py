#!/usr/bin/python3
"""Test-only BrlAPI oracle for braille harness self-tests.

Uses the system python3-brlapi module (not the gorca helper) to prove that the
private brltty + vr peer + namespace wrapper work end-to-end: writes dots,
accepts keys and reports key codes.  Never used by gorca itself.
"""

from __future__ import annotations

import argparse
import binascii
import sys
import time

import brlapi


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--cells", help="hex ISO cell byte string to write with writeDots")
    parser.add_argument("--duration", type=float, default=2.0)
    parser.add_argument("--accept", choices=("all", "basic", "ignore"), default="all")
    args = parser.parse_args()

    conn = brlapi.Connection()
    conn.enterTtyMode(0)
    if args.accept == "all":
        conn.acceptAllKeys()
    elif args.accept == "ignore":
        conn.ignoreAllKeys()
    else:
        conn.ignoreKeyRanges(
            [(brlapi.KEY_TYPE_CMD, brlapi.KEY_TYPE_CMD | brlapi.KEY_CODE_MASK)]
        )
        basic = [1, 2, 3, 4, 9, 10, 27, 28, 19, 20, 21, 22, 23, 24, 29, 30, 127]
        conn.acceptKeys(
            brlapi.rangeType_command, [brlapi.KEY_TYPE_CMD | code for code in basic]
        )
        conn.acceptKeyRanges([(0x20010000, 0x2001FFFF), (0x20180000, 0x2018FFFF)])
    print("READY", flush=True)
    if args.cells:
        cells = binascii.unhexlify(args.cells)
        rc = conn.writeDots(cells)
        print(f"WRITTEN {rc} {len(cells)}", flush=True)
    deadline = time.monotonic() + args.duration
    while time.monotonic() < deadline:
        key = conn.readKeyWithTimeout(50)
        if key is not None:
            print(f"KEY {key:#x}", flush=True)
    try:
        conn.leaveTtyMode()
    except Exception:
        pass
    try:
        conn.closeConnection()
    except Exception:
        pass
    print("DONE", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
