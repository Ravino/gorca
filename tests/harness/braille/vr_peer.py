"""Virtual braille display peer for brltty's `vr` driver (ADR-0009 P-10).

The peer connects to the socket that private brltty listens on
(`brltty -b vr -d server:<socket>`), sends `cells <cols> [rows]`, records every
`Braille`/`Status`/`Visual` line with a monotonic timestamp, and injects
display keys, routing cells, resizes, unplug/replug and restart reconnects.

Pure stdlib.  Importable (VrPeer class) or runnable standalone for debugging.
"""

from __future__ import annotations

import argparse
import json
import os
import socket
import sys
import threading
import time
from dataclasses import dataclass, field
from typing import Callable


class VrProtocolError(Exception):
    """Malformed line received from brltty or invalid peer command."""


def parse_dots(spec: str) -> list[int]:
    """Parse a vr dots description into ISO/TR 11548-1 cell masks.

    Cells are separated by `|`; a blank cell is an empty or whitespace token;
    a non-blank token lists dot numbers 1..8 (bit 0 = dot 1).
    """
    cells: list[int] = []
    for token in spec.split("|"):
        token = token.strip()
        if not token:
            cells.append(0)
            continue
        mask = 0
        for ch in token:
            if ch < "1" or ch > "8":
                raise VrProtocolError(f"invalid dot number {ch!r} in {token!r}")
            mask |= 1 << (ord(ch) - ord("1"))
        cells.append(mask)
    return cells


def format_dots(cells: list[int]) -> str:
    parts = []
    for mask in cells:
        digits = "".join(str(i + 1) for i in range(8) if mask & (1 << i))
        parts.append(digits)
    return "|".join(parts)


def unquote_vr_string(raw: bytes) -> str:
    """Decode a vr protocol quoted string (bytes, escapes \\\\ \\\" \\Xhh)."""
    body = raw.strip()
    if body.startswith(b'"'):
        body = body[1:]
    out = bytearray()
    i = 0
    n = len(body)
    while i < n:
        c = body[i]
        if c == ord('"'):
            break
        if c == ord("\\") and i + 1 < n:
            nxt = body[i + 1]
            if nxt in (ord("\\"), ord('"')):
                out.append(nxt)
                i += 2
                continue
            if nxt in (ord("X"), ord("x")) and i + 3 < n:
                try:
                    value = int(body[i + 2 : i + 4].decode("ascii"), 16)
                except (ValueError, UnicodeDecodeError):
                    out.append(nxt)
                    i += 2
                    continue
                out.append(value)
                i += 4
                continue
            out.append(nxt)
            i += 2
            continue
        out.append(c)
        i += 1
    return bytes(out).decode("utf-8", "replace")


@dataclass(frozen=True)
class VrFrame:
    seq: int
    timestamp: float
    session: int
    kind: str  # "braille" or "status"
    cells: tuple[int, ...]
    raw: str


@dataclass(frozen=True)
class VrEvent:
    timestamp: float
    kind: str
    detail: str


def parse_output_line(raw: bytes) -> dict:
    """Parse one line from brltty's vr driver into a structured event.

    Returns {"kind": "braille"|"status"|"visual"|"attribute"|"unknown", ...}.
    Raises VrProtocolError for a malformed quoted field or dots list.
    """
    line = raw.rstrip(b"\r")
    text = line.decode("utf-8", "replace")
    for prefix, kind in ((b"Braille ", "braille"), (b"Status ", "status")):
        if line.startswith(prefix):
            spec = unquote_vr_string(line[len(prefix):])
            cells = parse_dots(spec)
            return {"kind": kind, "cells": cells, "text": spec, "raw": text}
    if line.startswith(b"Visual "):
        content = unquote_vr_string(line[len(b"Visual "):])
        return {"kind": "visual", "text": content, "raw": text}
    parts = text.split()
    if parts and all(ch.isupper() or ch.isdigit() or ch == "_" for ch in parts[0]):
        if len(parts) == 2 and parts[1].lstrip("-").isdigit():
            return {"kind": "attribute", "name": parts[0], "value": int(parts[1]), "raw": text}
    if not line.strip():
        return {"kind": "empty", "raw": text}
    return {"kind": "unknown", "raw": text}


class VrPeer:
    """Virtual display peer connected to a private brltty vr server socket."""

    def __init__(self, socket_path: str, cols: int = 20, rows: int = 1) -> None:
        self.socket_path = socket_path
        self.cols = cols
        self.rows = rows
        self._lock = threading.RLock()
        self._cv = threading.Condition(self._lock)
        self._sock: socket.socket | None = None
        self._reader: threading.Thread | None = None
        self._session = 0
        self._reader_stop = False
        self._reader_sock: socket.socket | None = None
        self.connected = False
        self.frames: list[VrFrame] = []
        self.status_frames: list[VrFrame] = []
        self.visual_lines: list[tuple[float, str]] = []
        self.events: list[VrEvent] = []
        self.outbound: list[tuple[float, str]] = []
        self.malformed_lines: list[str] = []
        self._next_seq = 1
        self._connect_time = 0.0
        self._unplug_time: float | None = None
        self._closed = False

    # -- connection lifecycle -------------------------------------------------

    def connect(self, timeout: float = 5.0) -> None:
        """Wait for brltty's socket and connect, sending the initial `cells`."""
        if self._closed:
            raise RuntimeError("peer is closed")
        deadline = time.monotonic() + timeout
        last_error: OSError | None = None
        while time.monotonic() < deadline:
            if os.path.exists(self.socket_path):
                sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                try:
                    sock.connect(self.socket_path)
                except OSError as exc:
                    last_error = exc
                    sock.close()
                else:
                    self._attach(sock)
                    return
            time.sleep(0.01)
        raise TimeoutError(
            f"vr peer could not connect to {self.socket_path}: {last_error}"
        )

    def _attach(self, sock: socket.socket) -> None:
        with self._lock:
            self._session += 1
            session = self._session
            self._sock = sock
            self._reader_sock = sock
            self.connected = True
            self._reader_stop = False
            self._connect_time = time.monotonic()
            self._send_raw_locked(sock, f"cells {self.cols} {self.rows}\n")
            self.events.append(
                VrEvent(self._connect_time, "connected", f"session={session} cols={self.cols} rows={self.rows}")
            )
            self._reader = threading.Thread(
                target=self._reader_loop,
                args=(sock, session),
                name=f"vr-peer-reader-{session}",
                daemon=True,
            )
            self._reader.start()
            self._cv.notify_all()

    def _send_raw_locked(self, sock: socket.socket, line: str) -> None:
        sock.sendall(line.encode("utf-8"))

    def _reader_loop(self, sock: socket.socket, session: int) -> None:
        sock.settimeout(0.2)
        buf = bytearray()
        end_reason = "eof"
        last_err: str | None = None
        while True:
            with self._lock:
                if self._reader_stop or self._session != session:
                    end_reason = "closed"
                    break
            try:
                data = sock.recv(65536)
            except socket.timeout:
                continue
            except OSError as exc:
                end_reason = "error"
                last_err = str(exc)
                break
            if not data:
                end_reason = "eof"
                break
            buf += data
            while True:
                idx = buf.find(b"\n")
                if idx < 0:
                    break
                raw_line = bytes(buf[:idx])
                del buf[: idx + 1]
                self._handle_line(raw_line, session)
        with self._lock:
            if self._session == session:
                self.connected = False
                try:
                    sock.close()
                except OSError:
                    pass
                self.events.append(
                    VrEvent(time.monotonic(), "disconnected", f"session={session} reason={end_reason} err={last_err}")
                )
                self._cv.notify_all()

    def _handle_line(self, raw: bytes, session: int) -> None:
        now = time.monotonic()
        try:
            parsed = parse_output_line(raw)
        except VrProtocolError as exc:
            with self._lock:
                self.malformed_lines.append(f"{raw!r}: {exc}")
                self._cv.notify_all()
            return
        with self._lock:
            kind = parsed["kind"]
            if kind in ("braille", "status"):
                frame = VrFrame(
                    seq=self._next_seq,
                    timestamp=now,
                    session=session,
                    kind=kind,
                    cells=tuple(parsed["cells"]),
                    raw=parsed["raw"],
                )
                self._next_seq += 1
                if kind == "braille":
                    self.frames.append(frame)
                else:
                    self.status_frames.append(frame)
                self._cv.notify_all()
            elif kind == "visual":
                self.visual_lines.append((now, parsed["text"]))
                self._cv.notify_all()
            elif kind in ("attribute", "unknown"):
                self.events.append(VrEvent(now, kind, parsed["raw"]))

    # -- outbound commands ----------------------------------------------------

    def _send_line(self, line: str) -> None:
        with self._lock:
            if self._sock is None or not self.connected:
                raise RuntimeError("vr peer is not connected")
            self._send_raw_locked(self._sock, line + "\n")
            self.outbound.append((time.monotonic(), line))

    def inject(self, line: str) -> None:
        """Send a raw protocol command line (without newline) to brltty."""
        self._send_line(line)

    def inject_basic(self, command: str, state: str | None = None) -> None:
        self._send_line(f"{command} {state}" if state else command)

    def inject_route(self, cell_1based: int) -> None:
        """Inject `Route <n>`; brltty's vr protocol cell numbers are 1-based."""
        if cell_1based < 1:
            raise ValueError("vr Route cell number is 1-based")
        self._send_line(f"Route {cell_1based}")

    def inject_key(self, command: str, argument: int | None = None) -> None:
        self._send_line(f"{command} {argument}" if argument is not None else command)

    def resize(self, cols: int, rows: int = 1) -> None:
        if cols <= 0 or rows <= 0:
            raise ValueError("display dimensions must be positive")
        self._send_line(f"cells {cols} {rows}")
        with self._lock:
            self.cols = cols
            self.rows = rows

    def send_quit(self) -> None:
        self._send_line("quit")

    def unplug(self) -> float:
        """Close the display connection (simulates a display disconnect)."""
        with self._lock:
            sock = self._sock
            reader = self._reader
            self._reader_stop = True
            self._sock = None
            self.connected = False
            now = time.monotonic()
            self._unplug_time = now
            self.events.append(VrEvent(now, "unplug", "peer closed socket"))
            self._cv.notify_all()
        if sock is not None:
            try:
                sock.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            try:
                sock.close()
            except OSError:
                pass
        if reader is not None and reader is not threading.current_thread():
            reader.join(timeout=1.0)
        return now

    def replug(self, timeout: float = 3.0) -> float:
        """Reconnect after unplug/brltty restart; returns seconds spent reconnecting.

        Re-sends the current `cells` dimensions, matching a display reconnect.
        """
        start = time.monotonic()
        deadline = start + timeout
        last_error: OSError | None = None
        while time.monotonic() < deadline:
            sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            try:
                sock.connect(self.socket_path)
            except OSError as exc:
                last_error = exc
                sock.close()
                time.sleep(0.01)
                continue
            self._attach(sock)
            elapsed = time.monotonic() - start
            with self._lock:
                self.events.append(
                    VrEvent(time.monotonic(), "replug", f"reconnected in {elapsed:.3f}s")
                )
                self._cv.notify_all()
            return elapsed
        raise TimeoutError(f"vr peer could not replug within {timeout}s: {last_error}")

    def close(self) -> None:
        with self._lock:
            self._closed = True
            self._reader_stop = True
            sock = self._sock
            reader = self._reader
            self._sock = None
            self.connected = False
            self._cv.notify_all()
        if sock is not None:
            try:
                sock.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            try:
                sock.close()
            except OSError:
                pass
        if reader is not None and reader is not threading.current_thread():
            reader.join(timeout=1.0)

    # -- waiting / assertions -------------------------------------------------

    def last_frame(self, kind: str = "braille") -> VrFrame | None:
        with self._lock:
            frames = self.frames if kind == "braille" else self.status_frames
            return frames[-1] if frames else None

    def frame_count(self, kind: str = "braille") -> int:
        with self._lock:
            return len(self.frames if kind == "braille" else self.status_frames)

    def wait_for_frame(
        self,
        *,
        kind: str = "braille",
        timeout: float = 2.0,
        after_seq: int = 0,
        predicate: Callable[[VrFrame], bool] | None = None,
    ) -> VrFrame | None:
        deadline = time.monotonic() + timeout
        with self._cv:
            while True:
                frames = self.frames if kind == "braille" else self.status_frames
                for frame in frames:
                    if frame.seq <= after_seq:
                        continue
                    if predicate is None or predicate(frame):
                        return frame
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    return None
                self._cv.wait(remaining)

    def wait_for_dots(
        self,
        expected: list[int] | tuple[int, ...] | None = None,
        *,
        timeout: float = 2.0,
        after_seq: int = 0,
        cols: int | None = None,
        rows: int | None = None,
    ) -> VrFrame | None:
        """Wait for a Braille frame matching `expected` (or any new frame)."""

        def matches(frame: VrFrame) -> bool:
            cells = list(frame.cells)
            if cols is not None and rows is not None and len(cells) != cols * rows:
                return False
            if expected is None:
                return True
            exp = list(expected)
            if len(cells) < len(exp):
                return False
            if cells[: len(exp)] != exp:
                return False
            return all(cell == 0 for cell in cells[len(exp):])

        return self.wait_for_frame(
            kind="braille", timeout=timeout, after_seq=after_seq, predicate=matches
        )

    def wait_disconnected(self, timeout: float = 2.0) -> bool:
        deadline = time.monotonic() + timeout
        with self._cv:
            while self.connected:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    return False
                self._cv.wait(remaining)
            return True

    def snapshot(self) -> dict:
        with self._lock:
            last = self.frames[-1] if self.frames else None
            return {
                "connected": self.connected,
                "frames": len(self.frames),
                "status_frames": len(self.status_frames),
                "last_cells": list(last.cells) if last else None,
                "last_seq": last.seq if last else 0,
                "malformed_lines": list(self.malformed_lines),
                "events": [e.kind for e in self.events],
            }


def _cli() -> int:
    parser = argparse.ArgumentParser(description="virtual vr display peer")
    parser.add_argument("--socket", required=True)
    parser.add_argument("--cols", type=int, default=20)
    parser.add_argument("--rows", type=int, default=1)
    parser.add_argument("--timeout", type=float, default=5.0)
    args = parser.parse_args()
    peer = VrPeer(args.socket, cols=args.cols, rows=args.rows)
    peer.connect(timeout=args.timeout)
    print(json.dumps({"event": "connected", "cols": args.cols, "rows": args.rows}), flush=True)
    seen = 0
    try:
        for line in sys.stdin:
            line = line.strip()
            if not line:
                continue
            if line == "unplug":
                peer.unplug()
                print(json.dumps({"event": "unplugged"}), flush=True)
            elif line.startswith("replug"):
                elapsed = peer.replug()
                print(json.dumps({"event": "replugged", "elapsed": elapsed}), flush=True)
            elif line.startswith("cells "):
                parts = line.split()
                peer.resize(int(parts[1]), int(parts[2]) if len(parts) > 2 else 1)
            else:
                peer.inject(line)
            for frame in peer.frames[seen:]:
                print(
                    json.dumps(
                        {"event": "braille", "seq": frame.seq, "cells": list(frame.cells)}
                    ),
                    flush=True,
                )
            seen = len(peer.frames)
    finally:
        peer.close()
    return 0


if __name__ == "__main__":
    raise SystemExit(_cli())
