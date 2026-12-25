"""Wire protocol for the gorca Web Bridge prototype (ADR-0040 W-2a/b, proto 1).

Closed, data-only protocol between:

* the first-party WebExtension ``gorca-web`` (isolated-world dispatcher),
* the native-messaging host ``gorca-webbridge`` (relays frames over a private
  same-user Unix socket), and
* the gorca daemon bridge actor (``BridgeDaemon``).

Frames are JSON objects prefixed with a 4-byte little-endian unsigned length
(native messaging framing on x86_64/arm64 Linux; the same framing is used on
the Unix socket).  No frame carries HTML, text, selectors or page coordinates
as input: resolve carries a structural descriptor, dispatch carries an opaque
handle and a closed recipe id.  Replies carry flags, rect, handle and a closed
state snapshot only.
"""

from __future__ import annotations

import hashlib
import json
import re
import struct
import time
from typing import Any, BinaryIO, Iterable, Optional

PROTO = 1
HOST_NAME = "com.gorca.webbridge"
FIREFOX_EXT_ID = "gorca-web@gorca.local"
CHROMIUM_EXT_ID = "kegjemngccbbnpafcjalhainckbniakg"
EXTENSION_VERSION = "0.2.0"

# Protocol frames are tiny; reject anything above 64 KiB before parsing JSON.
MAX_FRAME = 65536
MAX_NATIVE_OUT_FRAME = 1024 * 1024  # browser limit host -> browser is 1 MiB
HANDLE_RE = re.compile(r"^h_[0-9a-f]{32}$")

V = 1

INTENTS = ("primary", "double_click", "context_menu", "toggle", "select", "expand")
RECIPES = ("click", "double_click", "context_menu", "toggle", "select", "expand")
INTENT_TO_RECIPE = {
    "primary": "click",
    "double_click": "double_click",
    "context_menu": "context_menu",
    "toggle": "toggle",
    "select": "select",
    "expand": "expand",
}

ERRORS = (
    "NotFound",
    "Ambiguous",
    "Denied",
    "NotPermitted",
    "OriginMismatch",
    "Private",
    "Secret",
    "Disabled",
    "Inert",
    "AriaHidden",
    "NotVisible",
    "Covered",
    "Stale",
    "Changed",
    "BadDescriptor",
    "BadHandle",
    "BadRecipe",
    "BadIntent",
    "Malformed",
    "FrameTooLarge",
    "Busy",
    "Unsupported",
    "Timeout",
    "Disconnected",
    "NotReady",
    "NotEnabled",
    "VersionMismatch",
    "Forbidden",
    "RateLimited",
    "NotInjected",
    "Internal",
)

TAG_RE = re.compile(r"^[a-z][a-z0-9-]{0,31}$")
CLASS_RE = re.compile(r"^[A-Za-z0-9_:-]{1,64}$")
ROLE_RE = re.compile(r"^[a-z-]{0,32}$")
ID_MAX = 256
HEX64_RE = re.compile(r"^[0-9a-f]{64}$")

# Keys that must never appear in a reply (defence against content leakage).
FORBIDDEN_REPLY_KEYS = {"text", "html", "name", "label", "content", "title", "value", "attributes", "innerText", "textContent"}

ALLOWED_DESCRIPTOR_KEYS = {"tag", "id", "classes", "role", "ancestors", "sibling_index", "name_hash"}
ALLOWED_ANCESTOR_KEYS = {"tag", "id", "classes"}


class ProtocolError(Exception):
    """Malformed or disallowed protocol data; ``code`` is a closed error enum."""

    def __init__(self, code: str, detail: str = ""):
        if code not in ERRORS:
            code = "Malformed"
        self.code = code
        self.detail = detail
        super().__init__(f"{code}: {detail}" if detail else code)


class BridgeError(Exception):
    """A bridge operation failed closed; ``code`` is one of :data:`ERRORS`."""

    def __init__(self, code: str, detail: str = ""):
        if code not in ERRORS:
            code = "Internal"
        self.code = code
        self.detail = detail
        super().__init__(f"{code}: {detail}" if detail else code)


# --------------------------------------------------------------------------- framing


def encode_frame(msg: dict[str, Any]) -> bytes:
    """Serialize one protocol object as a length-prefixed frame."""
    if not isinstance(msg, dict):
        raise ProtocolError("Malformed", "frame must be a JSON object")
    raw = json.dumps(msg, ensure_ascii=False, allow_nan=False, separators=(",", ":")).encode("utf-8")
    if len(raw) > MAX_FRAME:
        raise ProtocolError("FrameTooLarge", f"{len(raw)} > {MAX_FRAME}")
    return struct.pack("<I", len(raw)) + raw


def read_exact(stream: BinaryIO, n: int) -> Optional[bytes]:
    """Read exactly ``n`` bytes; return None on clean EOF before any byte."""
    chunks = []
    got = 0
    while got < n:
        chunk = stream.read(n - got)
        if not chunk:
            if got == 0:
                return None
            raise ProtocolError("Malformed", "truncated frame")
        chunks.append(chunk)
        got += len(chunk)
    return b"".join(chunks)


def read_frame(stream: BinaryIO, max_frame: int = MAX_FRAME) -> Optional[dict[str, Any]]:
    """Read one frame; None on clean EOF; ProtocolError on bad size/JSON."""
    header = read_exact(stream, 4)
    if header is None:
        return None
    (n,) = struct.unpack("<I", header)
    if n == 0:
        raise ProtocolError("Malformed", "empty frame")
    if n > max_frame:
        raise ProtocolError("FrameTooLarge", f"{n} > {max_frame}")
    body = read_exact(stream, n)
    if body is None:
        raise ProtocolError("Malformed", "truncated frame body")
    try:
        obj = json.loads(body.decode("utf-8"))
    except Exception as exc:  # noqa: BLE001 - closed error mapping
        raise ProtocolError("Malformed", f"invalid JSON: {exc}") from None
    if not isinstance(obj, dict):
        raise ProtocolError("Malformed", "frame is not an object")
    return obj


def write_frame(stream: BinaryIO, msg: dict[str, Any], max_frame: int = MAX_FRAME) -> None:
    data = encode_frame(msg)
    if len(data) - 4 > max_frame:
        raise ProtocolError("FrameTooLarge", f"{len(data) - 4} > {max_frame}")
    stream.write(data)
    stream.flush()


# --------------------------------------------------------------------------- validation


def _require(cond: bool, code: str, detail: str) -> None:
    if not cond:
        raise ProtocolError(code, detail)


def _is_int(v: Any) -> bool:
    return isinstance(v, int) and not isinstance(v, bool)


def validate_hello(msg: dict[str, Any]) -> dict[str, Any]:
    _require(msg.get("v") == V and msg.get("type") == "hello", "Malformed", "not hello")
    proto = msg.get("proto")
    _require(_is_int(proto), "Malformed", "proto")
    ext_id = msg.get("extension_id")
    _require(isinstance(ext_id, str) and 1 <= len(ext_id) <= 256, "Malformed", "extension_id")
    browser = msg.get("browser")
    _require(isinstance(browser, str) and 1 <= len(browser) <= 32, "Malformed", "browser")
    version = msg.get("version")
    _require(isinstance(version, str) and 1 <= len(version) <= 32, "Malformed", "version")
    private = msg.get("private")
    _require(isinstance(private, bool), "Malformed", "private")
    origins = msg.get("origins", [])
    _require(isinstance(origins, list) and len(origins) <= 64, "Malformed", "origins")
    clean_origins = []
    for o in origins:
        _require(isinstance(o, str) and 1 <= len(o) <= 256, "Malformed", "origin entry")
        clean_origins.append(o)
    return {
        "v": V,
        "type": "hello",
        "proto": proto,
        "extension_id": ext_id,
        "browser": browser,
        "version": version,
        "private": private,
        "origins": clean_origins,
    }


def validate_origin(origin: Any) -> str:
    """Validate an origin (scheme://host[:port]) without path/query/fragment."""
    _require(isinstance(origin, str) and 1 <= len(origin) <= 256, "Malformed", "origin")
    _require("\r" not in origin and "\n" not in origin and "\x00" not in origin, "Malformed", "origin")
    m = re.match(r"^(https?)://(\[[0-9A-Fa-f:.]+\]|[A-Za-z0-9.-]+)(?::(\d{1,5}))?$", origin)
    _require(m is not None, "Malformed", "origin shape")
    if m.group(3) is not None:
        p = int(m.group(3))
        _require(1 <= p <= 65535, "Malformed", "origin port")
    return origin


def origin_pattern(origin: str) -> str:
    """Return the WebExtension match pattern covering an origin (ports omitted)."""
    origin = validate_origin(origin)
    m = re.match(r"^(https?)://(\[[0-9A-Fa-f:.]+\]|[A-Za-z0-9.-]+)(?::\d{1,5})?$", origin)
    assert m is not None
    return f"{m.group(1)}://{m.group(2)}/*"


def origin_matches_origin(pattern: str, origin: str) -> bool:
    try:
        want = origin_pattern(origin)
    except ProtocolError:
        return False
    if pattern == want:
        return True
    # Extension reports granted match patterns; accept patterns with port too.
    try:
        p_scheme, rest = pattern.split("://", 1)
    except ValueError:
        return False
    o_scheme = origin.split("://", 1)[0]
    if p_scheme != o_scheme:
        return False
    o_host = origin.split("://", 1)[1].split(":")[0] if not origin.split("://", 1)[1].startswith("[") else origin.split("://", 1)[1].split("]")[0] + "]"
    p_host = rest.split("/", 1)[0]
    if p_host == o_host or p_host == "*":
        return True
    return False


def _validate_token_list(v: Any, key: str, max_len: int) -> list[str]:
    _require(isinstance(v, list) and len(v) <= max_len, "BadDescriptor", key)
    out = []
    for tok in v:
        _require(isinstance(tok, str) and CLASS_RE.match(tok) is not None, "BadDescriptor", key)
        out.append(tok)
    return out


def validate_descriptor(desc: Any) -> dict[str, Any]:
    """Validate a structural descriptor; reject unknown keys and raw selectors."""
    _require(isinstance(desc, dict), "BadDescriptor", "descriptor")
    extra = set(desc.keys()) - ALLOWED_DESCRIPTOR_KEYS
    _require(not extra, "BadDescriptor", f"unexpected keys: {sorted(extra)[:4]}")
    tag = desc.get("tag")
    _require(isinstance(tag, str) and TAG_RE.match(tag) is not None, "BadDescriptor", "tag")
    ident = desc.get("id", "")
    _require(isinstance(ident, str) and len(ident) <= ID_MAX and "\x00" not in ident, "BadDescriptor", "id")
    classes = _validate_token_list(desc.get("classes", []), "classes", 16)
    role = desc.get("role", "")
    _require(isinstance(role, str) and ROLE_RE.match(role) is not None, "BadDescriptor", "role")
    ancestors_in = desc.get("ancestors", [])
    _require(isinstance(ancestors_in, list) and len(ancestors_in) <= 4, "BadDescriptor", "ancestors")
    ancestors = []
    for anc in ancestors_in:
        _require(isinstance(anc, dict), "BadDescriptor", "ancestor")
        _require(not (set(anc.keys()) - ALLOWED_ANCESTOR_KEYS), "BadDescriptor", "ancestor keys")
        a_tag = anc.get("tag")
        _require(isinstance(a_tag, str) and TAG_RE.match(a_tag) is not None, "BadDescriptor", "ancestor tag")
        a_id = anc.get("id", "")
        _require(isinstance(a_id, str) and len(a_id) <= ID_MAX and "\x00" not in a_id, "BadDescriptor", "ancestor id")
        a_cls = _validate_token_list(anc.get("classes", []), "ancestor classes", 16)
        ancestors.append({"tag": a_tag, "id": a_id, "classes": a_cls})
    sib = desc.get("sibling_index", 0)
    _require(_is_int(sib) and 0 <= sib <= 100000, "BadDescriptor", "sibling_index")
    nh = desc.get("name_hash", "")
    _require(isinstance(nh, str) and (nh == "" or HEX64_RE.match(nh) is not None), "BadDescriptor", "name_hash")
    return {
        "tag": tag,
        "id": ident,
        "classes": classes,
        "role": role,
        "ancestors": ancestors,
        "sibling_index": sib,
        "name_hash": nh,
    }


def normalize_name(name: str) -> str:
    return " ".join(name.split())


def name_hash(salt: str, name: str) -> str:
    data = (salt + "\x00" + normalize_name(name)).encode("utf-8")
    return hashlib.sha256(data).hexdigest()


def build_descriptor(
    tag: str,
    *,
    id: str = "",  # noqa: A002 - protocol field name
    classes: Iterable[str] = (),
    role: str = "",
    ancestors: Iterable[dict[str, Any]] = (),
    sibling_index: int = 0,
    name: str = "",
    salt: str = "",
) -> dict[str, Any]:
    """Build a descriptor the way the doc source does (test/source helper)."""
    clean_anc = []
    for anc in ancestors:
        clean_anc.append(
            {
                "tag": str(anc["tag"]).lower(),
                "id": str(anc.get("id", "")),
                "classes": sorted(set(anc.get("classes", []))),
            }
        )
    desc = {
        "tag": str(tag).lower(),
        "id": id,
        "classes": sorted(set(classes)),
        "role": role,
        "ancestors": clean_anc[:4],
        "sibling_index": int(sibling_index),
        "name_hash": name_hash(salt, name),
    }
    return validate_descriptor(desc)


def validate_resolve_reply(msg: Any) -> dict[str, Any]:
    _require(isinstance(msg, dict), "Malformed", "reply")
    _require(msg.get("v") == V and msg.get("type") == "resolved", "Malformed", "resolved type")
    _require(_is_int(msg.get("id")), "Malformed", "reply id")
    if msg.get("ok") is True:
        handle = msg.get("handle")
        _require(isinstance(handle, str) and HANDLE_RE.match(handle) is not None, "Malformed", "handle")
        _require(not (set(msg.keys()) & FORBIDDEN_REPLY_KEYS), "Malformed", "forbidden reply key")
        rect = msg.get("rect")
        _validate_rect(rect)
        _validate_flags(msg.get("flags", {}))
        _validate_state(msg.get("state", {}))
        return msg
    _require(msg.get("ok") is False, "Malformed", "ok")
    _require(msg.get("error") in ERRORS, "Malformed", "reply error")
    return msg


def _validate_rect(rect: Any) -> None:
    _require(isinstance(rect, dict) and set(rect.keys()) == {"x", "y", "width", "height"}, "Malformed", "rect")
    for k in ("x", "y", "width", "height"):
        v = rect[k]
        _require(isinstance(v, (int, float)) and not isinstance(v, bool), "Malformed", f"rect.{k}")
    _require(rect["width"] >= 0 and rect["height"] >= 0, "Malformed", "rect size")


def _validate_flags(flags: Any) -> None:
    _require(isinstance(flags, dict), "Malformed", "flags")
    allowed = {"visible", "onScreen", "hitTest", "disabled", "inert", "ariaHidden", "password", "secret", "focusable", "covered"}
    _require(set(flags.keys()) <= allowed, "Malformed", "flags keys")
    for k, v in flags.items():
        _require(isinstance(v, bool), "Malformed", f"flag {k}")


def _validate_state(state: Any) -> None:
    _require(isinstance(state, dict), "Malformed", "state")
    allowed = {"checked", "ariaChecked", "ariaExpanded", "ariaSelected", "ariaPressed", "activeElement"}
    _require(set(state.keys()) <= allowed, "Malformed", "state keys")
    for k in ("checked",):
        if k in state:
            _require(state[k] is None or isinstance(state[k], bool), "Malformed", "state checked")
    for k in ("ariaChecked", "ariaExpanded", "ariaSelected", "ariaPressed"):
        if k in state:
            _require(state[k] is None or (isinstance(state[k], str) and state[k] in ("true", "false", "mixed")), "Malformed", f"state {k}")
    if "activeElement" in state:
        _require(state["activeElement"] in ("self", "descendant", "other", "none"), "Malformed", "activeElement")


def validate_dispatch_reply(msg: Any) -> dict[str, Any]:
    _require(isinstance(msg, dict), "Malformed", "reply")
    _require(msg.get("v") == V and msg.get("type") == "dispatched", "Malformed", "dispatched type")
    _require(_is_int(msg.get("id")), "Malformed", "reply id")
    if msg.get("ok") is True:
        _require(not (set(msg.keys()) & FORBIDDEN_REPLY_KEYS), "Malformed", "forbidden reply key")
        _require(isinstance(msg.get("delivered"), bool), "Malformed", "delivered")
        _require(isinstance(msg.get("cancelled", False), bool), "Malformed", "cancelled")
        _require(isinstance(msg.get("focused", False), bool), "Malformed", "focused")
        _validate_state(msg.get("state", {}))
        if "rect" in msg and msg["rect"] is not None:
            _validate_rect(msg["rect"])
        return msg
    _require(msg.get("ok") is False, "Malformed", "ok")
    _require(msg.get("error") in ERRORS, "Malformed", "reply error")
    return msg


def validate_generic_reply(msg: Any, reply_type: str) -> dict[str, Any]:
    _require(isinstance(msg, dict), "Malformed", "reply")
    _require(msg.get("v") == V and msg.get("type") == reply_type, "Malformed", reply_type)
    _require(_is_int(msg.get("id")), "Malformed", "reply id")
    return msg


# --------------------------------------------------------------------------- rate limiting


class TokenBucket:
    """Simple token bucket: 20 requests/s burst 40 by default (ADR-0040 §2.5)."""

    def __init__(self, rate: float = 20.0, burst: int = 40, clock=time.monotonic):
        self.rate = float(rate)
        self.burst = float(burst)
        self._tokens = float(burst)
        self._clock = clock
        self._last = clock()

    def allow(self, now: Optional[float] = None) -> bool:
        t = self._clock() if now is None else now
        dt = max(0.0, t - self._last)
        self._last = t
        self._tokens = min(self.burst, self._tokens + dt * self.rate)
        if self._tokens >= 1.0:
            self._tokens -= 1.0
            return True
        return False
