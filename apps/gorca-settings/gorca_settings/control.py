"""Session-bus client of org.gorca.Control1 (ADR-0011 section 2.3).

The proxy is built from the shipped `org.gorca.Control1.xml`; every method signature is
read from that XML, so the code and the wire contract cannot drift silently. Calls carry
the documented deadlines (250 ms quick, 2 s file, 10 s diagnostics), never retry a
mutation, and check that the name owner's Unix user id equals ours.
"""

from __future__ import annotations

import os
import re
import select
import tempfile
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable, Iterable

import gi

gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib  # noqa: E402

from . import schema as S  # noqa: E402

NAME = "org.gorca.Control1"
PATH = "/org/gorca/Control1"
ROOT_IFACE = "org.gorca.Control1"
SETTINGS_IFACE = "org.gorca.Control1.Settings"
PROFILES_IFACE = "org.gorca.Control1.Profiles"
DICT_IFACE = "org.gorca.Control1.Dictionaries"
SYMBOLS_IFACE = "org.gorca.Control1.Symbols"
SPEECH_IFACE = "org.gorca.Control1.Speech"
COMMANDS_IFACE = "org.gorca.Control1.Commands"
EXTENSIONS_IFACE = "org.gorca.Control1.Extensions"

INTERFACES = (
    ROOT_IFACE,
    SETTINGS_IFACE,
    PROFILES_IFACE,
    DICT_IFACE,
    SYMBOLS_IFACE,
    SPEECH_IFACE,
    COMMANDS_IFACE,
    EXTENSIONS_IFACE,
)

TIMEOUT_QUICK_MS = 250
TIMEOUT_FILE_MS = 2000
TIMEOUT_DIAGNOSTICS_MS = 10000
TIMEOUT_SPEECH_VOICES_MS = 1000

PROPERTY_TYPES = {
    "Version": "u",
    "UiLanguage": "s",
    "SafeMode": "b",
    "Dirty": "b",
}

ERROR_PREFIX = "org.gorca.Control1.Error."


def xml_path() -> Path:
    override = os.environ.get("GORCA_SETTINGS_XML")
    if override:
        return Path(override)
    return Path(__file__).resolve().parent.parent / "org.gorca.Control1.xml"


class ControlError(Exception):
    """A protocol-level failure (D-Bus error, timeout, missing daemon, bad owner)."""

    def __init__(self, kind: str, message: str = "", code: str = "") -> None:
        super().__init__(message or kind)
        self.kind = kind
        self.message = message
        self.code = code or kind


def _map_dbus_error(err: GLib.Error) -> ControlError:
    raw = err.message or ""
    name = ""
    detail = raw
    try:
        name = Gio.DBusError.get_remote_error(err) or ""
    except Exception:
        name = ""
    m = re.search(r"GDBus\.Error:([A-Za-z0-9_.]+):\s*(.*)", raw, re.S)
    if m:
        name = name or m.group(1)
        detail = m.group(2)
    if name:
        if name.startswith(ERROR_PREFIX):
            suffix = name[len(ERROR_PREFIX):]
            kinds = {
                "AccessDenied": "access-denied",
                "Invalid": "invalid",
                "NotFound": "not-found",
                "Forbidden": "forbidden",
                "Conflict": "conflict",
                "Busy": "busy",
                "Timeout": "timeout",
                "Failed": "failed",
                "Unavailable": "unavailable",
            }
            kind = kinds.get(suffix, "failed")
            return ControlError(kind, detail or raw, suffix)
        if name in (
            "org.freedesktop.DBus.Error.NoReply",
            "org.freedesktop.DBus.Error.Timeout",
            "org.freedesktop.DBus.Error.TimedOut",
        ):
            return ControlError("timeout", detail or raw, "timeout")
        if name in (
            "org.freedesktop.DBus.Error.ServiceUnknown",
            "org.freedesktop.DBus.Error.NameHasNoOwner",
            "org.freedesktop.DBus.Error.NoServer",
            "org.freedesktop.DBus.Error.Disconnected",
        ):
            return ControlError("unavailable", detail or raw, "unavailable")
        if name.startswith("org.freedesktop.DBus.Error.AccessDenied"):
            return ControlError("access-denied", detail or raw, "AccessDenied")
        return ControlError("failed", detail or raw, name)
    low = raw.lower()
    if "timed out" in low or "timeout" in low:
        return ControlError("timeout", raw, "timeout")
    if "no such name" in low or "service unknown" in low or "not provided by any" in low:
        return ControlError("unavailable", raw, "unavailable")
    if "connection" in low:
        return ControlError("unavailable", raw, "unavailable")
    return ControlError("failed", raw, "failed")


@dataclass(frozen=True)
class OwnerInfo:
    unique_name: str
    uid: int
    pid: int | None = None


class ControlClient:
    """Synchronous typed client; callers that must not block run it on a worker thread."""

    def __init__(self, connection: Gio.DBusConnection | None = None) -> None:
        self._xml_path = xml_path()
        try:
            text = self._xml_path.read_text(encoding="utf-8")
            self._node = Gio.DBusNodeInfo.new_for_xml(text)
        except Exception as exc:  # pragma: no cover - installation error
            raise ControlError("failed", "cannot read Control1 XML: %s" % exc) from exc
        self._ifaces = {i.name: i for i in self._node.interfaces}
        self._conn = connection or Gio.bus_get_sync(Gio.BusType.SESSION, None)
        if self._conn is None:
            raise ControlError("unavailable", "no session bus", "unavailable")
        self._proxies: dict[str, Gio.DBusProxy] = {}
        for iface in INTERFACES:
            self._proxies[iface] = Gio.DBusProxy.new_sync(
                self._conn,
                Gio.DBusProxyFlags.DO_NOT_AUTO_START,
                None,
                NAME,
                PATH,
                iface,
                None,
            )
        self._root = self._proxies[ROOT_IFACE]
        self._changed_listeners: list[Callable[[list[str]], None]] = []
        self._property_listeners: list[Callable[[dict[str, Any]], None]] = []
        self._owner_listeners: list[Callable[[str | None], None]] = []
        self._pending_kinds: set[str] = set()
        self._changed_source: int | None = None
        self._owner_cache: dict[str, OwnerInfo] = {}
        self._signal_ids = [
            self._root.connect("g-signal", self._on_signal),
            self._root.connect("g-properties-changed", self._on_properties_changed),
            self._root.connect("notify::g-name-owner", self._on_name_owner_changed),
        ]

    def close(self) -> None:
        """Detach listeners and proxy handlers (used when replacing an ownerless client)."""
        self._changed_listeners.clear()
        self._property_listeners.clear()
        self._owner_listeners.clear()
        self._pending_kinds.clear()
        if self._changed_source is not None:
            try:
                GLib.source_remove(self._changed_source)
            except Exception:
                pass
            self._changed_source = None
        for sid in self._signal_ids:
            try:
                self._root.disconnect(sid)
            except Exception:
                pass
        self._signal_ids = []

    # ---- signals ---------------------------------------------------------------------------
    def on_changed(self, callback: Callable[[list[str]], None]) -> None:
        self._changed_listeners.append(callback)

    def on_properties(self, callback: Callable[[dict[str, Any]], None]) -> None:
        self._property_listeners.append(callback)

    def on_owner_changed(self, callback: Callable[[str | None], None]) -> None:
        self._owner_listeners.append(callback)

    def _on_signal(self, _proxy, _sender, signal_name, parameters) -> None:
        if signal_name != "Changed":
            return
        try:
            kinds = list(parameters.unpack()[0])
        except Exception:
            return
        self._pending_kinds.update(str(k) for k in kinds)
        if self._changed_source is None:
            self._changed_source = GLib.timeout_add(100, self._flush_changed)

    def _flush_changed(self) -> bool:
        self._changed_source = None
        kinds = sorted(self._pending_kinds)
        self._pending_kinds.clear()
        if kinds:
            for listener in list(self._changed_listeners):
                try:
                    listener(kinds)
                except Exception:
                    pass
        return False

    def _on_properties_changed(self, _proxy, changed: GLib.Variant, _invalidated) -> None:
        props: dict[str, Any] = {}
        try:
            if changed.get_type_string() == "a{sv}":
                for key, val in S.iter_dict(changed):
                    ty = PROPERTY_TYPES.get(key)
                    if ty is None:
                        continue
                    inner = val.get_variant() if val.get_type_string() == "v" else val
                    if ty == "u":
                        props[key] = int(inner.get_uint32())
                    elif ty == "s":
                        props[key] = inner.get_string()
                    else:
                        props[key] = inner.get_boolean()
        except Exception:
            return
        if props:
            for listener in list(self._property_listeners):
                try:
                    listener(props)
                except Exception:
                    pass

    def _on_name_owner_changed(self, proxy, _pspec) -> None:
        owner = proxy.get_property("g-name-owner")
        for listener in list(self._owner_listeners):
            try:
                listener(owner)
            except Exception:
                pass

    # ---- owner / availability --------------------------------------------------------------
    def _fdo_call(self, method: str, params: GLib.Variant, reply_sig: str | None, timeout: int = TIMEOUT_QUICK_MS):
        try:
            reply_type = GLib.VariantType.new(reply_sig) if reply_sig else None
            return self._conn.call_sync(
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                method,
                params,
                reply_type,
                Gio.DBusCallFlags.NONE,
                timeout,
                None,
            )
        except GLib.Error as err:
            raise _map_dbus_error(err) from err

    def owner(self) -> OwnerInfo:
        owner_v = self._fdo_call("GetNameOwner", GLib.Variant("(s)", (NAME,)), "(s)")
        unique = owner_v.get_child_value(0).get_string()
        cached = self._owner_cache.get(unique)
        if cached is not None:
            return cached
        creds_v = self._fdo_call(
            "GetConnectionCredentials", GLib.Variant("(s)", (unique,)), "(a{sv})"
        )
        creds = creds_v.get_child_value(0)
        uid: int | None = None
        pid: int | None = None
        for key, val in S.iter_dict(creds):
            inner = val.get_variant() if val.get_type_string() == "v" else val
            if key == "UnixUserID" and inner.get_type_string() in ("u", "t", "i", "x"):
                uid = int(S.decode_any(inner))
            elif key == "ProcessID" and inner.get_type_string() in ("u", "t", "i", "x"):
                pid = int(S.decode_any(inner))
        if uid is None:
            # Missing credentials fail closed (ADR-0011 section 2.2).
            raise ControlError("access-denied", "name owner has no UnixUserID", "AccessDenied")
        if uid != os.getuid():
            raise ControlError(
                "access-denied",
                "name owner uid %d differs from ours %d" % (uid, os.getuid()),
                "AccessDenied",
            )
        info = OwnerInfo(unique_name=unique, uid=uid, pid=pid)
        if len(self._owner_cache) > 64:
            self._owner_cache.clear()
        self._owner_cache[unique] = info
        return info

    def check_owner(self) -> OwnerInfo:
        return self.owner()

    def available(self) -> bool:
        try:
            self.owner()
            return True
        except ControlError:
            return False

    def get_properties(self) -> dict[str, Any]:
        """Fresh read of the root properties via Properties.GetAll."""
        self.owner()
        try:
            r = self._conn.call_sync(
                NAME,
                PATH,
                "org.freedesktop.DBus.Properties",
                "GetAll",
                GLib.Variant("(s)", (ROOT_IFACE,)),
                GLib.VariantType.new("(a{sv})"),
                Gio.DBusCallFlags.NONE,
                TIMEOUT_QUICK_MS,
                None,
            )
        except GLib.Error as err:
            raise _map_dbus_error(err) from err
        props: dict[str, Any] = {}
        for key, val in S.iter_dict(r.get_child_value(0)):
            ty = PROPERTY_TYPES.get(key)
            if ty is None:
                continue
            inner = val.get_variant() if val.get_type_string() == "v" else val
            if ty == "u":
                props[key] = int(inner.get_uint32())
            elif ty == "s":
                props[key] = inner.get_string()
            else:
                props[key] = inner.get_boolean()
        return props

    # ---- generic call plumbing -------------------------------------------------------------
    def _method_info(self, iface: str, method: str):
        info = self._ifaces.get(iface)
        if info is None:
            raise ControlError("failed", "unknown interface %s" % iface)
        m = info.lookup_method(method)
        if m is None:
            raise ControlError("failed", "unknown method %s.%s" % (iface, method))
        return m

    def _params(self, iface: str, method: str, args: tuple) -> tuple[GLib.Variant | None, str | None]:
        m = self._method_info(iface, method)
        in_sigs = tuple(a.signature for a in m.in_args)
        if not args:
            if in_sigs:
                raise ControlError("failed", "%s.%s expects %d arguments" % (iface, method, len(in_sigs)))
            params = None
        else:
            if len(args) != len(in_sigs):
                raise ControlError(
                    "failed",
                    "%s.%s expects %d arguments, got %d" % (iface, method, len(in_sigs), len(args)),
                )
            children = []
            for sig, arg in zip(in_sigs, args):
                if sig == "v":
                    if isinstance(arg, GLib.Variant):
                        children.append(arg if arg.get_type_string() == "v" else GLib.Variant("v", arg))
                    else:
                        raise ControlError("failed", "%s.%s expects a variant argument" % (iface, method))
                elif isinstance(arg, GLib.Variant):
                    if arg.get_type_string() != sig:
                        raise ControlError(
                            "failed",
                            "%s.%s argument signature %s, expected %s"
                            % (iface, method, arg.get_type_string(), sig),
                        )
                    children.append(arg)
                else:
                    children.append(GLib.Variant(sig, arg))
            params = GLib.Variant.new_tuple(*children)
        out_sigs = tuple(a.signature for a in m.out_args)
        reply_sig = "(" + "".join(out_sigs) + ")" if out_sigs else None
        return params, reply_sig

    def _call(
        self,
        iface: str,
        method: str,
        args: tuple = (),
        timeout: int = TIMEOUT_QUICK_MS,
        check_reply: bool = True,
    ) -> GLib.Variant:
        self.owner()
        params, reply_sig = self._params(iface, method, args)
        proxy = self._proxies[iface]
        try:
            reply = proxy.call_sync(method, params, Gio.DBusCallFlags.NONE, timeout, None)
        except GLib.Error as err:
            raise _map_dbus_error(err) from err
        if check_reply and reply_sig is not None and reply.get_type_string() != reply_sig:
            raise ControlError(
                "failed",
                "%s.%s reply signature %s, expected %s"
                % (iface, method, reply.get_type_string(), reply_sig),
                "protocol",
            )
        return reply

    def _call_fd(
        self,
        iface: str,
        method: str,
        args: tuple,
        timeout: int,
        fd_list: Gio.UnixFDList | None = None,
    ) -> tuple[GLib.Variant, Gio.UnixFDList | None]:
        self.owner()
        params, reply_sig = self._params(iface, method, args)
        proxy = self._proxies[iface]
        reply_type = GLib.VariantType.new(reply_sig) if reply_sig else None
        try:
            reply, out_list = proxy.call_with_unix_fd_list_sync(
                method, params, Gio.DBusCallFlags.NONE, timeout, fd_list, None
            )
        except GLib.Error as err:
            raise _map_dbus_error(err) from err
        if reply_sig is not None and reply.get_type_string() != reply_sig:
            raise ControlError(
                "failed",
                "%s.%s reply signature %s, expected %s"
                % (iface, method, reply.get_type_string(), reply_sig),
                "protocol",
            )
        return reply, out_list

    # ---- root interface --------------------------------------------------------------------
    def ping(self) -> int:
        r = self._call(ROOT_IFACE, "Ping")
        return int(r.get_child_value(0).get_uint32())

    def save(self) -> list[S.Diag]:
        r = self._call(ROOT_IFACE, "Save", timeout=TIMEOUT_FILE_MS)
        return S.parse_diags(r.get_child_value(0))

    def revert(self) -> list[S.Diag]:
        r = self._call(ROOT_IFACE, "Revert")
        return S.parse_diags(r.get_child_value(0))

    def reload(self) -> list[S.Diag]:
        r = self._call(ROOT_IFACE, "Reload", timeout=TIMEOUT_FILE_MS)
        return S.parse_diags(r.get_child_value(0))

    def set_safe_mode(self, on: bool) -> list[S.Diag]:
        r = self._call(ROOT_IFACE, "SetSafeMode", (bool(on),))
        return S.parse_diags(r.get_child_value(0))

    def restart(self) -> list[S.Diag]:
        r = self._call(ROOT_IFACE, "Restart", timeout=TIMEOUT_FILE_MS)
        return S.parse_diags(r.get_child_value(0))

    def diagnostics(self) -> tuple[str, list[S.Diag]]:
        r = self._call(ROOT_IFACE, "Diagnostics", timeout=TIMEOUT_DIAGNOSTICS_MS)
        return r.get_child_value(0).get_string(), S.parse_diags(r.get_child_value(1))

    # ---- Settings --------------------------------------------------------------------------
    def get_schema(self, lang: str) -> S.Schema:
        r = self._call(SETTINGS_IFACE, "GetSchema", (lang,))
        return S.parse_schema(r)

    def get_effective(
        self, ctx: dict[str, Any], keys: Iterable[str], schema: S.Schema
    ) -> dict[str, S.Resolved]:
        ctx_v = {k: GLib.Variant("s", str(v)) for k, v in ctx.items()}
        r = self._call(SETTINGS_IFACE, "GetEffective", (ctx_v, list(keys)))
        return S.parse_effective(r.get_child_value(0), schema)

    def get_layer(self, target: str, schema: S.Schema) -> dict[str, Any]:
        r = self._call(SETTINGS_IFACE, "GetLayer", (target,))
        return S.parse_layer(r.get_child_value(0), schema)

    def dirty(self) -> dict[str, list[str]]:
        r = self._call(SETTINGS_IFACE, "Dirty")
        return S.parse_dirty(r.get_child_value(0))

    def set_value(self, target: str, key: str, ty: str, value: Any) -> list[S.Diag]:
        value_v = S.encode_value(ty, value)
        r = self._call(SETTINGS_IFACE, "Set", (target, key, value_v))
        return S.parse_diags(r.get_child_value(0))

    def reset(self, target: str, key: str) -> list[S.Diag]:
        r = self._call(SETTINGS_IFACE, "Reset", (target, key))
        return S.parse_diags(r.get_child_value(0))

    # ---- Profiles --------------------------------------------------------------------------
    def profiles_list(self) -> list[S.ProfileInfo]:
        r = self._call(PROFILES_IFACE, "List")
        return S.parse_profiles(r.get_child_value(0))

    def profiles_create(self, name: str, triggers: list[dict[str, Any]]) -> tuple[str, list[S.Diag]]:
        trig_v = S.encode_triggers(triggers)
        r = self._call(PROFILES_IFACE, "Create", (name, trig_v))
        return r.get_child_value(0).get_string(), S.parse_diags(r.get_child_value(1))

    def profiles_rename(self, profile_id: str, name: str) -> list[S.Diag]:
        r = self._call(PROFILES_IFACE, "Rename", (profile_id, name))
        return S.parse_diags(r.get_child_value(0))

    def profiles_delete(self, profile_id: str) -> list[S.Diag]:
        r = self._call(PROFILES_IFACE, "Delete", (profile_id,))
        return S.parse_diags(r.get_child_value(0))

    def profiles_set_enabled(self, profile_id: str, on: bool) -> list[S.Diag]:
        r = self._call(PROFILES_IFACE, "SetEnabled", (profile_id, bool(on)))
        return S.parse_diags(r.get_child_value(0))

    def profiles_pins(self) -> dict[str, str]:
        r = self._call(PROFILES_IFACE, "Pins")
        out: dict[str, str] = {}
        for key, val in S.iter_dict(r.get_child_value(0)):
            v = val.get_variant() if val.get_type_string() == "v" else val
            out[key] = v.get_string()
        return out

    def profiles_set_pin(self, app: str, pin: str) -> list[S.Diag]:
        r = self._call(PROFILES_IFACE, "SetPin", (app, pin))
        return S.parse_diags(r.get_child_value(0))

    def profiles_active(self, ctx: dict[str, Any]) -> list[tuple[str, str]]:
        ctx_v = {k: GLib.Variant("s", str(v)) for k, v in ctx.items()}
        r = self._call(PROFILES_IFACE, "Active", (ctx_v,))
        arr = r.get_child_value(0)
        return [
            (
                arr.get_child_value(i).get_child_value(0).get_string(),
                arr.get_child_value(i).get_child_value(1).get_string(),
            )
            for i in range(arr.n_children())
        ]

    # ---- Dictionaries ----------------------------------------------------------------------
    def dictionaries_list(self) -> list[S.DictInfo]:
        r = self._call(DICT_IFACE, "List")
        return S.parse_dict_infos(r.get_child_value(0))

    def dictionaries_rules(self, dict_id: str, offset: int = 0, limit: int = 100) -> tuple[list[S.Rule], int]:
        r = self._call(DICT_IFACE, "Rules", (dict_id, int(offset), int(limit)))
        return S.parse_rules(r.get_child_value(0)), int(r.get_child_value(1).get_uint32())

    def _rule_to_variant(self, rule: dict[str, Any]) -> GLib.Variant:
        fields: dict[str, GLib.Variant] = {}
        if "match" in rule:
            fields["match"] = GLib.Variant("s", str(rule["match"]))
        if "pattern" in rule:
            fields["pattern"] = GLib.Variant("s", str(rule["pattern"]))
        if "replace" in rule:
            fields["replace"] = GLib.Variant("s", str(rule["replace"]))
        if "case" in rule:
            fields["case"] = GLib.Variant("b", bool(rule["case"]))
        if "lang" in rule:
            fields["lang"] = GLib.Variant("s", str(rule["lang"]))
        return GLib.Variant("a{sv}", fields)

    def dictionaries_put_rule(self, dict_id: str, rule: dict[str, Any]) -> tuple[int, list[S.Diag]]:
        r = self._call(DICT_IFACE, "PutRule", (dict_id, self._rule_to_variant(rule)))
        return int(r.get_child_value(0).get_uint32()), S.parse_diags(r.get_child_value(1))

    def dictionaries_delete_rule(self, dict_id: str, rule_id: int) -> list[S.Diag]:
        r = self._call(DICT_IFACE, "DeleteRule", (dict_id, int(rule_id)))
        return S.parse_diags(r.get_child_value(0))

    @staticmethod
    def _write_all(fd: int, data: bytes) -> None:
        view = memoryview(data)
        while view:
            try:
                written = os.write(fd, view)
            except InterruptedError:
                continue
            if written <= 0:
                raise OSError("short write to fd %d" % fd)
            view = view[written:]

    @staticmethod
    def _memfd_for_bytes(data: bytes) -> int:
        if hasattr(os, "memfd_create"):
            fd = os.memfd_create("gorca-settings-import", 0)
            try:
                ControlClient._write_all(fd, data)
                os.lseek(fd, 0, os.SEEK_SET)
            except BaseException:
                try:
                    os.close(fd)
                except OSError:
                    pass
                raise
            return fd
        tmp = tempfile.TemporaryFile()
        try:
            ControlClient._write_all(tmp.fileno(), data)
            tmp.flush()
            os.lseek(tmp.fileno(), 0, os.SEEK_SET)
            return os.dup(tmp.fileno())
        finally:
            tmp.close()

    def dictionaries_import_bytes(self, dict_id: str, fmt: str, data: bytes) -> tuple[bool, int, int, list[S.Diag]]:
        if len(data) > 4 * 1024 * 1024:
            raise ControlError("invalid", "import payload exceeds 4 MiB", "Invalid")
        fd = self._memfd_for_bytes(data)
        try:
            fd_list = Gio.UnixFDList.new()
            fd_list.append(fd)
            r, _out = self._call_fd(
                DICT_IFACE, "Import", (dict_id, fmt, 0), TIMEOUT_FILE_MS, fd_list=fd_list
            )
        finally:
            try:
                os.close(fd)
            except OSError:
                pass
        return (
            r.get_child_value(0).get_boolean(),
            int(r.get_child_value(1).get_uint32()),
            int(r.get_child_value(2).get_uint32()),
            S.parse_diags(r.get_child_value(3)),
        )

    @staticmethod
    def _read_export_fd(fd: int, limit: int = 4 * 1024 * 1024,
                        timeout_ms: int = TIMEOUT_FILE_MS) -> bytes:
        deadline = time.monotonic() + timeout_ms / 1000.0
        chunks: list[bytes] = []
        total = 0
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise ControlError("timeout", "export fd read timed out", "timeout")
            try:
                ready, _w, _x = select.select([fd], [], [], remaining)
            except (OSError, ValueError) as err:
                raise ControlError("failed", "export fd unavailable: %s" % err, "protocol") from err
            if not ready:
                raise ControlError("timeout", "export fd read timed out", "timeout")
            try:
                chunk = os.read(fd, 65536)
            except InterruptedError:
                continue
            except OSError as err:
                raise ControlError("failed", "export read failed: %s" % err, "protocol") from err
            if not chunk:
                break
            total += len(chunk)
            if total > limit:
                raise ControlError("failed", "export exceeds 4 MiB", "protocol")
            chunks.append(chunk)
        return b"".join(chunks)

    def dictionaries_export(self, dict_id: str, fmt: str) -> tuple[bytes, list[S.Diag]]:
        r, out_list = self._call_fd(DICT_IFACE, "Export", (dict_id, fmt), TIMEOUT_FILE_MS)
        idx = int(r.get_child_value(0).get_handle())
        diags = S.parse_diags(r.get_child_value(1))
        if out_list is None:
            raise ControlError("failed", "export reply had no fd list", "protocol")
        fd = out_list.get(idx)
        try:
            return self._read_export_fd(fd), diags
        finally:
            try:
                os.close(fd)
            except OSError:
                pass

    def dictionaries_preview(self, text: str, lang: str, app: str) -> str:
        r = self._call(DICT_IFACE, "Preview", (text, lang, app))
        return r.get_child_value(0).get_string()

    # ---- Symbols ---------------------------------------------------------------------------
    def symbols_list(self) -> list[S.SymInfo]:
        r = self._call(SYMBOLS_IFACE, "List")
        return S.parse_symbol_infos(r.get_child_value(0))

    def symbols_rules(self, tag: str, offset: int = 0, limit: int = 100) -> tuple[list[S.SymRule], int]:
        r = self._call(SYMBOLS_IFACE, "Rules", (tag, int(offset), int(limit)))
        return S.parse_sym_rules(r.get_child_value(0)), int(r.get_child_value(1).get_uint32())

    def symbols_put_rule(self, tag: str, rule: dict[str, Any]) -> tuple[int, list[S.Diag]]:
        fields: dict[str, GLib.Variant] = {}
        for key in ("key", "name", "level", "preserve"):
            if key in rule:
                fields[key] = GLib.Variant("s", str(rule[key]))
        r = self._call(SYMBOLS_IFACE, "PutRule", (tag, GLib.Variant("a{sv}", fields)))
        return int(r.get_child_value(0).get_uint32()), S.parse_diags(r.get_child_value(1))

    def symbols_delete_rule(self, tag: str, rule_id: int) -> list[S.Diag]:
        r = self._call(SYMBOLS_IFACE, "DeleteRule", (tag, int(rule_id)))
        return S.parse_diags(r.get_child_value(0))

    def symbols_import_bytes(self, tag: str, fmt: str, data: bytes) -> tuple[bool, int, int, list[S.Diag]]:
        if len(data) > 4 * 1024 * 1024:
            raise ControlError("invalid", "import payload exceeds 4 MiB", "Invalid")
        fd = self._memfd_for_bytes(data)
        try:
            fd_list = Gio.UnixFDList.new()
            fd_list.append(fd)
            r, _out = self._call_fd(
                SYMBOLS_IFACE, "Import", (tag, fmt, 0), TIMEOUT_FILE_MS, fd_list=fd_list
            )
        finally:
            try:
                os.close(fd)
            except OSError:
                pass
        return (
            r.get_child_value(0).get_boolean(),
            int(r.get_child_value(1).get_uint32()),
            int(r.get_child_value(2).get_uint32()),
            S.parse_diags(r.get_child_value(3)),
        )

    # ---- Speech ----------------------------------------------------------------------------
    def speech_voices(self, lang: str = "", offset: int = 0, limit: int = 500,
                      timeout: int = TIMEOUT_SPEECH_VOICES_MS):
        r = self._call(SPEECH_IFACE, "Voices", (lang, int(offset), int(limit)), timeout=timeout)
        return (
            S.parse_voices(r.get_child_value(0)),
            int(r.get_child_value(1).get_uint32()),
            r.get_child_value(2).get_boolean(),
        )

    def speech_preview_voice(self, voice: str, text: str) -> list[S.Diag]:
        r = self._call(SPEECH_IFACE, "PreviewVoice", (voice, text))
        return S.parse_diags(r.get_child_value(0))

    def speech_cues(self) -> list[S.CueInfo]:
        r = self._call(SPEECH_IFACE, "Cues")
        return S.parse_cues(r.get_child_value(0))

    def speech_play_cue(self, cue_id: str) -> list[S.Diag]:
        r = self._call(SPEECH_IFACE, "PlayCue", (cue_id,))
        return S.parse_diags(r.get_child_value(0))

    def open_speech_viewer(self) -> int:
        r, out_list = self._call_fd(SPEECH_IFACE, "OpenSpeechViewer", (), TIMEOUT_QUICK_MS)
        idx = int(r.get_child_value(0).get_handle())
        if out_list is None:
            raise ControlError("failed", "viewer reply had no fd list", "protocol")
        return out_list.get(idx)

    # ---- Commands --------------------------------------------------------------------------
    def commands_list(self, lang: str, app: str = "") -> list[S.CmdInfo]:
        r = self._call(COMMANDS_IFACE, "List", (lang, app))
        return S.parse_commands(r.get_child_value(0))

    def commands_bind(self, ctx: str, chord: str, cmd: str) -> list[S.Diag]:
        r = self._call(COMMANDS_IFACE, "Bind", (ctx, chord, cmd))
        return S.parse_diags(r.get_child_value(0))

    def commands_unbind(self, ctx: str, chord: str) -> list[S.Diag]:
        r = self._call(COMMANDS_IFACE, "Unbind", (ctx, chord))
        return S.parse_diags(r.get_child_value(0))

    # ---- Extensions ------------------------------------------------------------------------
    def extensions_list(self) -> list[S.ExtInfo]:
        r = self._call(EXTENSIONS_IFACE, "List")
        return S.parse_extensions(r.get_child_value(0))

    def extensions_set_enabled(self, ext_id: str, on: bool) -> list[S.Diag]:
        r = self._call(EXTENSIONS_IFACE, "SetEnabled", (ext_id, bool(on)))
        return S.parse_diags(r.get_child_value(0))
