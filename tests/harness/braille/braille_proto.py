"""Helper protocol v1 codec for the braille harness (ADR-0009 section 8.7).

Mirrors the wire format implemented by crates/gorca-braille/src/proto.rs:
little-endian u32 payload length, u8 tag, payload.  Client messages are
encoded here; helper messages are decoded here.  Pure stdlib, no I/O.
"""

from __future__ import annotations

import struct
from dataclasses import dataclass, field
from typing import Any, Iterable, Sequence

PROTO_VERSION = 1
MAX_FRAME_LEN = 1024 * 1024
MAX_REGIONS = 8
MAX_ROUTE_SPANS = 64
MAX_REGION_SCALARS = 4096
MAX_PRESENT_SCALARS = 8192
MAX_OVERRIDE_ENTRIES = 32

TAG_CLIENT_HELLO = 0x01
TAG_CLIENT_CONFIGURE = 0x02
TAG_CLIENT_SHOW = 0x03
TAG_CLIENT_CONTROL = 0x04
TAG_CLIENT_PING = 0x05

TAG_HELPER_HELLO = 0x81
TAG_HELPER_STATE = 0x82
TAG_HELPER_KEY = 0x83
TAG_HELPER_ROUTE = 0x84
TAG_HELPER_SHOWN = 0x85
TAG_HELPER_NOTICE = 0x86
TAG_HELPER_PONG = 0x87
TAG_HELPER_ERROR = 0x88

PRESENT_KINDS = {
    "focus": 0,
    "change": 1,
    "review": 2,
    "browse": 3,
    "chooser": 4,
    "prompt": 5,
    "info": 6,
    "notice": 7,
}
STYLE_HINTS = {"auto": 0, "literary": 1, "computer": 2}
JOINS = {"space": 0, "none": 1}
ROUTE_DESTS = {"none": 0, "linear": 1, "browse": 2, "review_line": 3, "fixed": 4}
COMPUTER_BRAILLE = {"auto": 0, "always": 1, "never": 2}
DOTS_POLICY = {"auto": 0, "six": 1, "8": 2, "eight": 2, "6": 1}
CURSOR_STYLES = {"dots78": 0, "dot7": 1, "dot8": 2, "blink": 3, "off": 4}
STATUS_CELLS = {"off": 0, "left": 1, "right": 2, "both": 3}
UNAVAILABLE_REASONS = {0: "missing_lib", 1: "abi_unsupported", 2: "invalid_display"}


class CodecError(Exception):
    """Framing or payload error (mirrors gorca_braille::proto::CodecError)."""


class CodecTruncated(CodecError):
    pass


class CodecFrameTooLarge(CodecError):
    pass


class CodecUnknownTag(CodecError):
    pass


class CodecInvalidUtf8(CodecError):
    pass


class CodecOutOfRange(CodecError):
    pass


class CodecLimitExceeded(CodecError):
    pass


class CodecTrailingBytes(CodecError):
    pass


def _u8(v: int) -> bytes:
    if not 0 <= v <= 0xFF:
        raise CodecOutOfRange(f"u8 out of range: {v}")
    return struct.pack("<B", v)


def _u16(v: int) -> bytes:
    if not 0 <= v <= 0xFFFF:
        raise CodecOutOfRange(f"u16 out of range: {v}")
    return struct.pack("<H", v)


def _u32(v: int) -> bytes:
    if not 0 <= v <= 0xFFFFFFFF:
        raise CodecOutOfRange(f"u32 out of range: {v}")
    return struct.pack("<I", v)


def _u64(v: int) -> bytes:
    if not 0 <= v <= 0xFFFFFFFFFFFFFFFF:
        raise CodecOutOfRange(f"u64 out of range: {v}")
    return struct.pack("<Q", v)


def _bool(v: bool) -> bytes:
    return b"\x01" if v else b"\x00"


def _str(value: str, max_bytes: int) -> bytes:
    raw = value.encode("utf-8")
    if len(raw) > max_bytes or len(raw) > 0xFFFF:
        raise CodecLimitExceeded(f"string of {len(raw)} bytes exceeds {max_bytes}")
    return _u16(len(raw)) + raw


def _opt_str(value: str | None, max_bytes: int) -> bytes:
    if value is None:
        return b"\x00"
    return b"\x01" + _str(value, max_bytes)


def _node(node: Sequence[int]) -> bytes:
    connector, serial, local = node
    return _u16(connector) + _u32(serial) + _u64(local)


def frame(tag: int, payload: bytes = b"") -> bytes:
    """Frame one tag+payload; validates the 1 MiB limit."""
    if len(payload) > MAX_FRAME_LEN:
        raise CodecFrameTooLarge(f"payload length {len(payload)} exceeds limit")
    return _u32(len(payload)) + _u8(tag) + payload


def _encode_region(region: dict[str, Any]) -> bytes:
    text = region["text"]
    scalars = len(text)
    if scalars > MAX_REGION_SCALARS:
        raise CodecLimitExceeded("region scalars")
    spans = list(region.get("spans", ()))
    if len(spans) > MAX_ROUTE_SPANS:
        raise CodecLimitExceeded("route spans")
    out = bytearray()
    out += _str(text, 0xFFFF)
    out += _opt_str(region.get("lang"), 35)
    out += _u8(STYLE_HINTS[region.get("style", "auto")])
    out += _u8(JOINS[region.get("join", "space")])
    out += _u16(len(spans))
    for span in spans:
        start, end = span["src"]
        if start > end or end > scalars:
            raise CodecOutOfRange("route span")
        out += _u32(start) + _u32(end)
        dest = span.get("dest", {"kind": "none"})
        kind = dest["kind"]
        out += _u8(ROUTE_DESTS[kind])
        if kind == "linear":
            out += _node(dest["node"])
        elif kind == "browse":
            out += _u32(dest["doc"])
        elif kind == "review_line":
            out += _u32(dest["line"])
        elif kind == "fixed":
            out += _node(dest["node"]) + _u32(dest["offset"])
        out += _u32(span.get("base", 0))
    return bytes(out)


def make_span(
    src: tuple[int, int],
    dest: dict[str, Any] | None = None,
    base: int = 0,
) -> dict[str, Any]:
    return {"src": src, "dest": dest or {"kind": "none"}, "base": base}


def make_region(
    text: str,
    *,
    lang: str | None = None,
    style: str = "auto",
    join: str = "space",
    spans: Iterable[dict[str, Any]] = (),
) -> dict[str, Any]:
    return {
        "text": text,
        "lang": lang,
        "style": style,
        "join": join,
        "spans": list(spans),
    }


def make_presentation(
    *,
    id: int = 1,
    epoch: int = 1,
    kind: str = "focus",
    ui_lang: str = "en",
    regions: Iterable[dict[str, Any]] = (),
    cursor: tuple[int, int] | None = None,
    selection: tuple[int, int, int] | None = None,
    withheld: bool = False,
    flash: bool = False,
) -> dict[str, Any]:
    return {
        "id": id,
        "epoch": epoch,
        "kind": kind,
        "ui_lang": ui_lang,
        "regions": list(regions),
        "cursor": cursor,
        "selection": selection,
        "withheld": withheld,
        "flash": flash,
    }


def _encode_presentation(pres: dict[str, Any]) -> bytes:
    regions = list(pres.get("regions", ()))
    if len(regions) > MAX_REGIONS:
        raise CodecLimitExceeded("regions")
    total_scalars = 0
    for region in regions:
        total_scalars += len(region["text"])
        if total_scalars > MAX_PRESENT_SCALARS:
            raise CodecLimitExceeded("presentation scalars")
    out = bytearray()
    out += _u64(pres["id"])
    out += _u64(pres["epoch"])
    out += _u8(PRESENT_KINDS[pres.get("kind", "focus")])
    out += _str(pres.get("ui_lang", "en"), 35)
    out += _bool(pres.get("withheld", False))
    out += _bool(pres.get("flash", False))
    cursor = pres.get("cursor")
    if cursor is None:
        out += b"\x00"
    else:
        region, offset = cursor
        if region >= len(regions):
            raise CodecOutOfRange("cursor region")
        out += b"\x01" + _u8(region) + _u32(offset)
    selection = pres.get("selection")
    if selection is None:
        out += b"\x00"
    else:
        region, start, end = selection
        if region >= len(regions) or start > end:
            raise CodecOutOfRange("selection")
        out += b"\x01" + _u8(region) + _u32(start) + _u32(end)
    out += _u8(len(regions))
    for region in regions:
        out += _encode_region(region)
    return bytes(out)


def _encode_config(config: dict[str, Any]) -> bytes:
    entries = list(config.get("table_entries", ()))
    if len(entries) > MAX_OVERRIDE_ENTRIES:
        raise CodecLimitExceeded("table override entries")
    out = bytearray()
    out += _bool(config.get("enabled", True))
    display_size = config.get("display_size", 0)
    if not 0 <= display_size <= 120:
        raise CodecOutOfRange("display_size")
    out += _u16(display_size)
    out += _u16(len(entries))
    for lang, table in entries:
        out += _str(lang, 35)
        out += _str(table, 64)
    out += _u8(COMPUTER_BRAILLE[config.get("computer_braille", "auto")])
    out += _u8(DOTS_POLICY[str(config.get("dots", "auto"))])
    out += _u8(CURSOR_STYLES[config.get("cursor", "dots78")])
    out += _u8(STATUS_CELLS[config.get("status_cells", "off")])
    out += _bool(config.get("routing_keys", True))
    out += _bool(config.get("extended_keys", False))
    out += _str(config.get("ui_lang", "en"), 35)
    return bytes(out)


DEFAULT_CONFIG: dict[str, Any] = {
    "enabled": True,
    "display_size": 0,
    "table_entries": [],
    "computer_braille": "auto",
    "dots": "auto",
    "cursor": "dots78",
    "status_cells": "off",
    "routing_keys": True,
    "extended_keys": False,
    "ui_lang": "en",
}


def make_config(**overrides: Any) -> dict[str, Any]:
    config = dict(DEFAULT_CONFIG)
    config.update(overrides)
    return config


def encode_hello(version: int = PROTO_VERSION) -> bytes:
    return frame(TAG_CLIENT_HELLO, _u16(version))


def encode_configure(config: dict[str, Any] | None = None, **overrides: Any) -> bytes:
    if config is None:
        config = make_config(**overrides)
    elif overrides:
        config = {**config, **overrides}
    return frame(TAG_CLIENT_CONFIGURE, _encode_config(config))


def encode_show(presentation: dict[str, Any]) -> bytes:
    return frame(TAG_CLIENT_SHOW, _encode_presentation(presentation))


def encode_control_pan(direction: str, step: str) -> bytes:
    dir_code = {"left": 0, "right": 1}[direction]
    step_code = {"page": 0, "half": 1, "cell": 2}[step]
    return frame(TAG_CLIENT_CONTROL, b"\x00" + _u8(dir_code) + _u8(step_code))


def encode_control_refresh() -> bytes:
    return frame(TAG_CLIENT_CONTROL, b"\x01")


def encode_ping() -> bytes:
    return frame(TAG_CLIENT_PING, b"")


# ---------------------------------------------------------------------------
# Helper -> client decoding


class _Decoder:
    def __init__(self, data: bytes) -> None:
        self.data = data
        self.pos = 0

    def take(self, n: int) -> bytes:
        end = self.pos + n
        if end > len(self.data):
            raise CodecTruncated("truncated payload")
        out = self.data[self.pos:end]
        self.pos = end
        return out

    def u8(self) -> int:
        return self.take(1)[0]

    def bool(self) -> bool:
        value = self.u8()
        if value == 0:
            return False
        if value == 1:
            return True
        raise CodecOutOfRange("bool")

    def u16(self) -> int:
        return struct.unpack("<H", self.take(2))[0]

    def u32(self) -> int:
        return struct.unpack("<I", self.take(4))[0]

    def u64(self) -> int:
        return struct.unpack("<Q", self.take(8))[0]

    def string(self, max_bytes: int) -> str:
        length = self.u16()
        if length > max_bytes:
            raise CodecLimitExceeded(f"string of {length} bytes exceeds {max_bytes}")
        raw = self.take(length)
        try:
            return raw.decode("utf-8")
        except UnicodeDecodeError as exc:
            raise CodecInvalidUtf8("invalid UTF-8 string") from exc

    def opt_string(self, max_bytes: int) -> str | None:
        if self.bool():
            return self.string(max_bytes)
        return None

    def node(self) -> tuple[int, int, int]:
        return (self.u16(), self.u32(), self.u64())

    def finish(self) -> None:
        if self.pos != len(self.data):
            raise CodecTrailingBytes("trailing bytes after frame")


@dataclass(frozen=True)
class LinkWire:
    kind: str
    reason: str | None = None
    attempt: int | None = None
    next_ms: int | None = None
    cols: int | None = None
    rows: int | None = None
    cell_dots: int | None = None
    driver: str | None = None
    model: str | None = None
    since_ms: int | None = None


@dataclass(frozen=True)
class RouteHit:
    kind: str
    node: tuple[int, int, int] | None = None
    offset: int | None = None
    line: int | None = None
    doc: int | None = None


@dataclass(frozen=True)
class HelperHello:
    version: int
    brlapi: str | None
    louis: str | None


@dataclass(frozen=True)
class StateMsg:
    link: LinkWire


@dataclass(frozen=True)
class KeyMsg:
    key: str
    driver: str | None
    at_ms: int


@dataclass(frozen=True)
class RouteMsg:
    present: int
    hit: RouteHit
    at_ms: int


@dataclass(frozen=True)
class ShownMsg:
    id: int
    epoch: int
    cells: int


@dataclass(frozen=True)
class NoticeMsg:
    kind: str
    requested: str | None = None
    fallback: str | None = None
    reason: str | None = None


@dataclass(frozen=True)
class PongMsg:
    pass


@dataclass(frozen=True)
class ErrorMsg:
    code: int
    message: str


HelperMsg = (
    HelperHello | StateMsg | KeyMsg | RouteMsg | ShownMsg | NoticeMsg | PongMsg | ErrorMsg
)


def _decode_link(dec: _Decoder) -> LinkWire:
    code = dec.u8()
    if code == 0:
        return LinkWire(kind="disabled")
    if code == 1:
        reason_code = dec.u8()
        if reason_code not in UNAVAILABLE_REASONS:
            raise CodecOutOfRange("unavailable reason")
        return LinkWire(kind="unavailable", reason=UNAVAILABLE_REASONS[reason_code])
    if code == 2:
        return LinkWire(
            kind="disconnected", attempt=dec.u8(), next_ms=dec.u64()
        )
    if code == 3:
        return LinkWire(kind="connecting")
    if code == 4:
        cols = dec.u16()
        rows = dec.u16()
        cell_dots = dec.u8()
        if cols > 1024 or rows > 256 or cell_dots not in (6, 8):
            raise CodecOutOfRange("display info")
        driver = dec.string(128)
        model = dec.string(128)
        return LinkWire(
            kind="ready",
            cols=cols,
            rows=rows,
            cell_dots=cell_dots,
            driver=driver,
            model=model,
        )
    if code == 5:
        return LinkWire(kind="lost", since_ms=dec.u64())
    raise CodecOutOfRange("link state")


def _decode_cell_route(dec: _Decoder) -> RouteHit:
    code = dec.u8()
    if code == 0:
        return RouteHit(kind="none")
    if code == 1:
        return RouteHit(kind="caret", node=dec.node(), offset=dec.u32())
    if code == 2:
        return RouteHit(kind="review", line=dec.u32(), offset=dec.u32())
    if code == 3:
        return RouteHit(kind="browse", doc=dec.u32(), offset=dec.u32())
    if code == 4:
        return RouteHit(kind="fixed", node=dec.node(), offset=dec.u32())
    raise CodecOutOfRange("cell route")


def decode_helper_payload(tag: int, payload: bytes) -> HelperMsg:
    dec = _Decoder(payload)
    if tag == TAG_HELPER_HELLO:
        version = dec.u16()
        brlapi = dec.opt_string(64)
        louis = dec.opt_string(64)
        msg: HelperMsg = HelperHello(version=version, brlapi=brlapi, louis=louis)
    elif tag == TAG_HELPER_STATE:
        msg = StateMsg(link=_decode_link(dec))
    elif tag == TAG_HELPER_KEY:
        name = dec.string(32)
        driver = dec.opt_string(128)
        at_ms = dec.u64()
        msg = KeyMsg(key=name, driver=driver, at_ms=at_ms)
    elif tag == TAG_HELPER_ROUTE:
        present = dec.u64()
        hit = _decode_cell_route(dec)
        at_ms = dec.u64()
        msg = RouteMsg(present=present, hit=hit, at_ms=at_ms)
    elif tag == TAG_HELPER_SHOWN:
        msg = ShownMsg(id=dec.u64(), epoch=dec.u64(), cells=dec.u32())
    elif tag == TAG_HELPER_NOTICE:
        kind_code = dec.u8()
        if kind_code == 0:
            msg = NoticeMsg(
                kind="table_fallback",
                requested=dec.string(64),
                fallback=dec.string(64),
            )
        elif kind_code == 1:
            reason_code = dec.u8()
            if reason_code not in UNAVAILABLE_REASONS:
                raise CodecOutOfRange("unavailable reason")
            msg = NoticeMsg(kind="unavailable", reason=UNAVAILABLE_REASONS[reason_code])
        elif kind_code == 2:
            msg = NoticeMsg(kind="display_lost")
        elif kind_code == 3:
            msg = NoticeMsg(kind="display_connected")
        else:
            raise CodecOutOfRange("notice")
    elif tag == TAG_HELPER_PONG:
        msg = PongMsg()
    elif tag == TAG_HELPER_ERROR:
        code = dec.u16()
        message = dec.string(1024)
        msg = ErrorMsg(code=code, message=message)
    else:
        raise CodecUnknownTag(f"unknown helper tag 0x{tag:02x}")
    dec.finish()
    return msg


def decode_helper(data: bytes) -> HelperMsg:
    """Decode one complete framed helper message."""
    if len(data) < 5:
        raise CodecTruncated("truncated frame")
    (length,) = struct.unpack("<I", data[:4])
    if length > MAX_FRAME_LEN:
        raise CodecFrameTooLarge(f"frame length {length} exceeds limit")
    total = 5 + length
    if len(data) < total:
        raise CodecTruncated("truncated frame")
    if len(data) > total:
        raise CodecTrailingBytes("trailing bytes after frame")
    return decode_helper_payload(data[4], data[5:])


def read_frame(stream: Any) -> tuple[int, bytes] | None:
    """Read one framed message from a binary stream; None on clean EOF.

    Bounded by MAX_FRAME_LEN before allocating the payload buffer.
    """
    header = _read_exact(stream, 4)
    if header is None:
        return None
    (length,) = struct.unpack("<I", header)
    if length > MAX_FRAME_LEN:
        raise CodecFrameTooLarge(f"frame length {length} exceeds limit")
    tag_raw = _read_exact(stream, 1)
    if tag_raw is None:
        raise CodecTruncated("truncated frame tag")
    payload = b""
    if length:
        payload = _read_exact(stream, length)
        if payload is None:
            raise CodecTruncated("truncated frame payload")
    return tag_raw[0], payload


def _read_exact(stream: Any, n: int) -> bytes | None:
    chunks = bytearray()
    while len(chunks) < n:
        chunk = stream.read(n - len(chunks))
        if not chunk:
            if not chunks:
                return None
            raise CodecTruncated("truncated frame")
        chunks += chunk
    return bytes(chunks)


def decode_helper_stream_frame(tag: int, payload: bytes) -> HelperMsg:
    return decode_helper_payload(tag, payload)
