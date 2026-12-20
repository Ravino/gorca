"""Typed schema model and Control1 value conversion (ADR-0011 section 2.3).

Every value crossing the wire is a D-Bus variant `v` carrying exactly one of
`b` (bool), `x` (int64), `s` (string/enum), `as` (string list) or `a{sb}` (map).
This module is the single place that encodes and decodes them.
"""

from __future__ import annotations

from dataclasses import dataclass, field
from typing import Any, Iterable

import gi

gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib  # noqa: E402

# KeyDef flags (ADR-0011 Settings.GetSchema).
FLAG_BASE = 1
FLAG_APP = 2
FLAG_DOC = 4
FLAG_FOCUS = 8
FLAG_VENDOR = 16
FLAG_PRIVACY = 32
FLAG_RESTART = 64
FLAG_ADVANCED = 128

VALUE_SIGNATURES: dict[str, str] = {
    "bool": "b",
    "int": "x",
    "enum": "s",
    "str": "s",
    "strlist": "as",
    "map": "a{sb}",
}

INT_TYPE_STRINGS = ("x", "t", "i", "u", "n", "q")
STRING_TYPE_STRINGS = ("s", "o", "g")


@dataclass(frozen=True)
class KeyDef:
    path: str
    ty: str
    default: Any
    bounds: dict[str, Any]
    label: str
    help: str
    section: str
    flags: int
    since: int

    @property
    def is_advanced(self) -> bool:
        return bool(self.flags & FLAG_ADVANCED)

    @property
    def is_base(self) -> bool:
        return bool(self.flags & FLAG_BASE)

    @property
    def is_privacy(self) -> bool:
        return bool(self.flags & FLAG_PRIVACY)

    @property
    def needs_restart(self) -> bool:
        return bool(self.flags & FLAG_RESTART)

    @property
    def options(self) -> list[tuple[str, str]]:
        return list(self.bounds.get("options", []))

    @property
    def min_value(self) -> int | None:
        return self.bounds.get("min")

    @property
    def max_value(self) -> int | None:
        return self.bounds.get("max")

    @property
    def step(self) -> int:
        value = self.bounds.get("step")
        if isinstance(value, int) and value > 0:
            return value
        return 1

    @property
    def max_len(self) -> int | None:
        return self.bounds.get("max_len")


@dataclass(frozen=True)
class Diag:
    code: str
    severity: str
    path: str
    message: str

    @property
    def is_error(self) -> bool:
        return self.severity == "error"

    @property
    def is_warning(self) -> bool:
        return self.severity == "warning"


@dataclass
class Schema:
    keys: list[KeyDef]
    sections: dict[str, str]
    by_path: dict[str, KeyDef] = field(default_factory=dict)

    def __post_init__(self) -> None:
        self.by_path = {k.path: k for k in self.keys}

    def section_title(self, section: str) -> str:
        return self.sections.get(section, "")

    def keys_in_section(self, section: str) -> list[KeyDef]:
        return [k for k in self.keys if k.section == section]


@dataclass(frozen=True)
class Resolved:
    layer: str
    source: str
    value: Any
    dirty: bool


@dataclass(frozen=True)
class ProfileInfo:
    id: str
    name: str
    kind: str
    enabled: bool
    dirty: bool
    created: bool
    pending_delete: bool
    triggers: list[dict[str, Any]]


@dataclass(frozen=True)
class DictInfo:
    id: str
    kind: str
    path: str
    rules: int
    writable: bool
    active: bool
    diags: list[Diag]


@dataclass(frozen=True)
class Rule:
    id: int
    match: str
    pattern: str
    replace: str
    case_sensitive: bool
    lang: str


@dataclass(frozen=True)
class SymInfo:
    tag: str
    path: str
    rules: int
    writable: bool
    shipped: bool


@dataclass(frozen=True)
class SymRule:
    id: int
    key: str
    name: str
    level: str
    preserve: str


@dataclass(frozen=True)
class VoiceInfo:
    name: str
    language: str
    variant: str
    source: str


@dataclass(frozen=True)
class CueInfo:
    id: str
    name: str
    label: str
    audible: bool


@dataclass(frozen=True)
class CmdInfo:
    name: str
    chord: str
    help: str
    available: bool
    overridden: bool


@dataclass(frozen=True)
class ExtInfo:
    id: str
    name: str
    version: str
    kind: str
    enabled: bool
    running: bool
    diags: list[Diag]


def encode_value(ty: str, value: Any) -> GLib.Variant:
    """Encode a Python value into its typed D-Bus variant for `ty`."""
    sig = VALUE_SIGNATURES.get(ty)
    if sig is None:
        raise ValueError("unknown setting type: %r" % (ty,))
    if ty == "bool":
        return GLib.Variant("b", bool(value))
    if ty == "int":
        if isinstance(value, bool) or not isinstance(value, int):
            raise ValueError("not an integer: %r" % (value,))
        return GLib.Variant("x", value)
    if ty in ("enum", "str"):
        if not isinstance(value, str):
            raise ValueError("not a string: %r" % (value,))
        return GLib.Variant("s", value)
    if ty == "strlist":
        if not isinstance(value, (list, tuple)):
            raise ValueError("not a string list: %r" % (value,))
        if not all(isinstance(x, str) for x in value):
            raise ValueError("string list holds a non-string: %r" % (value,))
        return GLib.Variant("as", list(value))
    if ty == "map":
        if not isinstance(value, dict):
            raise ValueError("not a map: %r" % (value,))
        out: dict[str, bool] = {}
        for k, v in value.items():
            if not isinstance(k, str) or not isinstance(v, bool):
                raise ValueError("map entry is not s->b: %r=%r" % (k, v))
            out[k] = v
        return GLib.Variant("a{sb}", out)
    raise ValueError("unhandled setting type: %r" % (ty,))


def decode_variant(ty: str, variant: GLib.Variant) -> Any:
    """Decode a `v` variant (or an already unwrapped one) as `ty`."""
    if variant.get_type_string() == "v":
        variant = variant.get_variant()
    sig = variant.get_type_string()
    if ty == "bool":
        if sig != "b":
            raise ValueError("expected b, got %s" % sig)
        return variant.get_boolean()
    if ty == "int":
        if sig not in INT_TYPE_STRINGS:
            raise ValueError("expected integer, got %s" % sig)
        if sig in ("x", "i", "n", "q"):
            return variant.get_int64() if sig == "x" else variant.unpack()
        return variant.get_uint64() if sig in ("t", "u") else variant.unpack()
    if ty in ("enum", "str"):
        if sig not in STRING_TYPE_STRINGS:
            raise ValueError("expected string, got %s" % sig)
        return variant.get_string()
    if ty == "strlist":
        if sig != "as":
            raise ValueError("expected as, got %s" % sig)
        return list(variant.unpack())
    if ty == "map":
        if sig not in ("a{sb}", "a{sv}"):
            raise ValueError("expected a{sb}, got %s" % sig)
        if sig == "a{sv}":
            out: dict[str, bool] = {}
            for key, val in iter_dict(variant):
                out[key] = decode_variant("bool", val)
            return out
        return {str(k): bool(v) for k, v in variant.unpack().items()}
    raise ValueError("unknown setting type: %r" % (ty,))


def decode_any(variant: GLib.Variant) -> Any:
    """Decode a bare `v` variant without schema knowledge (used for unknown keys)."""
    if variant.get_type_string() == "v":
        variant = variant.get_variant()
    return variant.unpack()


def iter_dict(variant: GLib.Variant) -> Iterable[tuple[str, GLib.Variant]]:
    """Yield (key, value) for an a{s...} dictionary.

    For a{sv} the value is the `v` child variant; callers unwrap with decode_*.
    """
    sig = variant.get_type_string()
    if not sig.startswith("a{") and not sig.startswith("{") :
        raise ValueError("not a dictionary: %s" % sig)
    n = variant.n_children()
    for i in range(n):
        entry = variant.get_child_value(i)
        key = entry.get_child_value(0).get_string()
        yield key, entry.get_child_value(1)


def parse_diag(v: GLib.Variant) -> Diag:
    return Diag(
        code=v.get_child_value(0).get_string(),
        severity=v.get_child_value(1).get_string(),
        path=v.get_child_value(2).get_string(),
        message=v.get_child_value(3).get_string(),
    )


def parse_diags(v: GLib.Variant) -> list[Diag]:
    return [parse_diag(v.get_child_value(i)) for i in range(v.n_children())]


def diags_sig() -> str:
    return "a(ssss)"


def diag_errors(diags: Iterable[Diag]) -> list[Diag]:
    return [d for d in diags if d.is_error]


def diag_warnings(diags: Iterable[Diag]) -> list[Diag]:
    return [d for d in diags if not d.is_error]


def _parse_bounds(v: GLib.Variant) -> dict[str, Any]:
    out: dict[str, Any] = {}
    for key, val in iter_dict(v):
        inner = val.get_variant() if val.get_type_string() == "v" else val
        sig = inner.get_type_string()
        if key in ("min", "max", "step"):
            out[key] = decode_any(inner)
        elif key == "max_len":
            out[key] = int(decode_any(inner))
        elif key == "options":
            if sig != "a(ss)":
                raise ValueError("bounds.options is %s, expected a(ss)" % sig)
            out[key] = [
                (
                    inner.get_child_value(i).get_child_value(0).get_string(),
                    inner.get_child_value(i).get_child_value(1).get_string(),
                )
                for i in range(inner.n_children())
            ]
        else:
            out[key] = decode_any(inner)
    return out


def _parse_keydef(v: GLib.Variant) -> KeyDef:
    path = v.get_child_value(0).get_string()
    ty = v.get_child_value(1).get_string()
    if ty not in VALUE_SIGNATURES:
        raise ValueError("key %s has unknown type %r" % (path, ty))
    default = decode_variant(ty, v.get_child_value(2))
    bounds = _parse_bounds(v.get_child_value(3))
    return KeyDef(
        path=path,
        ty=ty,
        default=default,
        bounds=bounds,
        label=v.get_child_value(4).get_string(),
        help=v.get_child_value(5).get_string(),
        section=v.get_child_value(6).get_string(),
        flags=int(v.get_child_value(7).get_uint32()),
        since=int(v.get_child_value(8).get_uint32()),
    )


def parse_schema(variant: GLib.Variant) -> Schema:
    keys_v = variant.get_child_value(0)
    sections_v = variant.get_child_value(1)
    keys = [_parse_keydef(keys_v.get_child_value(i)) for i in range(keys_v.n_children())]
    sections: dict[str, str] = {}
    for i in range(sections_v.n_children()):
        entry = sections_v.get_child_value(i)
        sections[entry.get_child_value(0).get_string()] = entry.get_child_value(1).get_string()
    return Schema(keys=keys, sections=sections)


def parse_layer(variant: GLib.Variant, schema: Schema) -> dict[str, Any]:
    """Parse GetLayer's a{sv} using the schema's types (unknown keys decoded loose)."""
    out: dict[str, Any] = {}
    for key, val in iter_dict(variant):
        kd = schema.by_path.get(key)
        if kd is not None:
            out[key] = decode_variant(kd.ty, val)
        else:
            out[key] = decode_any(val)
    return out


def parse_effective(variant: GLib.Variant, schema: Schema) -> dict[str, Resolved]:
    out: dict[str, Resolved] = {}
    for key, entry in iter_dict(variant):
        kd = schema.by_path.get(key)
        value_v = entry.get_child_value(2)
        value = decode_variant(kd.ty, value_v) if kd is not None else decode_any(value_v)
        out[key] = Resolved(
            layer=entry.get_child_value(0).get_string(),
            source=entry.get_child_value(1).get_string(),
            value=value,
            dirty=entry.get_child_value(3).get_boolean(),
        )
    return out


def parse_dirty(variant: GLib.Variant) -> dict[str, list[str]]:
    out: dict[str, list[str]] = {}
    for target, keys_v in iter_dict(variant):
        out[target] = [keys_v.get_child_value(i).get_string() for i in range(keys_v.n_children())]
    return out


def parse_triggers(variant: GLib.Variant) -> list[dict[str, Any]]:
    out: list[dict[str, Any]] = []
    for i in range(variant.n_children()):
        trig_v = variant.get_child_value(i)
        if trig_v.get_type_string() == "(a{sv})":
            trig_v = trig_v.get_child_value(0)
        trig: dict[str, Any] = {}
        for key, val in iter_dict(trig_v):
            inner = val.get_variant() if val.get_type_string() == "v" else val
            sig = inner.get_type_string()
            if key == "app":
                app: dict[str, list[str]] = {}
                for akey, aval in iter_dict(inner):
                    av = aval.get_variant() if aval.get_type_string() == "v" else aval
                    if av.get_type_string() == "as":
                        app[akey] = list(av.unpack())
                    else:
                        app[akey] = [str(av.unpack())] if av.unpack() else []
                trig["app"] = app
            elif key == "kind":
                trig["kind"] = inner.get_string()
            elif key in ("title", "window_kind", "context", "host", "path"):
                trig[key] = inner.get_string()
            else:
                trig[key] = decode_any(inner)
        out.append(trig)
    return out


def encode_trigger(trig: dict[str, Any]) -> GLib.Variant:
    """Encode a UI trigger dict into the a{sv} trigger structure of ADR-0011."""
    fields: dict[str, GLib.Variant] = {}
    kind = trig.get("kind", "app")
    fields["kind"] = GLib.Variant("s", kind)
    app_in = trig.get("app")
    if isinstance(app_in, dict):
        app_fields: dict[str, GLib.Variant] = {}
        for name in ("name", "exe", "desktop_id"):
            vals = app_in.get(name)
            if isinstance(vals, str):
                vals = [vals] if vals else []
            if vals:
                app_fields[name] = GLib.Variant("as", [str(v) for v in vals])
        if app_fields:
            fields["app"] = GLib.Variant("a{sv}", app_fields)
    if kind == "window":
        if trig.get("title"):
            fields["title"] = GLib.Variant("s", str(trig["title"]))
        if trig.get("window_kind"):
            fields["window_kind"] = GLib.Variant("s", str(trig["window_kind"]))
    elif kind == "context":
        if trig.get("context"):
            fields["context"] = GLib.Variant("s", str(trig["context"]))
    elif kind == "site":
        if trig.get("host"):
            fields["host"] = GLib.Variant("s", str(trig["host"]))
        if trig.get("path"):
            fields["path"] = GLib.Variant("s", str(trig["path"]))
    return GLib.Variant("a{sv}", fields)


def encode_triggers(triggers: list[dict[str, Any]]) -> GLib.Variant:
    # D-Bus a(a{sv}): an array of single-field structs holding the trigger dict.
    items = [GLib.Variant.new_tuple(encode_trigger(t)) for t in triggers]
    return GLib.Variant.new_array(GLib.VariantType.new("(a{sv})"), items)


def parse_profiles(variant: GLib.Variant) -> list[ProfileInfo]:
    out: list[ProfileInfo] = []
    for i in range(variant.n_children()):
        p = variant.get_child_value(i)
        out.append(
            ProfileInfo(
                id=p.get_child_value(0).get_string(),
                name=p.get_child_value(1).get_string(),
                kind=p.get_child_value(2).get_string(),
                enabled=p.get_child_value(3).get_boolean(),
                dirty=p.get_child_value(4).get_boolean(),
                created=p.get_child_value(5).get_boolean(),
                pending_delete=p.get_child_value(6).get_boolean(),
                triggers=parse_triggers(p.get_child_value(7)),
            )
        )
    return out


def parse_dict_infos(variant: GLib.Variant) -> list[DictInfo]:
    out: list[DictInfo] = []
    for i in range(variant.n_children()):
        d = variant.get_child_value(i)
        out.append(
            DictInfo(
                id=d.get_child_value(0).get_string(),
                kind=d.get_child_value(1).get_string(),
                path=d.get_child_value(2).get_string(),
                rules=int(d.get_child_value(3).get_uint32()),
                writable=d.get_child_value(4).get_boolean(),
                active=d.get_child_value(5).get_boolean(),
                diags=parse_diags(d.get_child_value(6)),
            )
        )
    return out


def parse_rules(variant: GLib.Variant) -> list[Rule]:
    out: list[Rule] = []
    for i in range(variant.n_children()):
        r = variant.get_child_value(i)
        out.append(
            Rule(
                id=int(r.get_child_value(0).get_uint32()),
                match=r.get_child_value(1).get_string(),
                pattern=r.get_child_value(2).get_string(),
                replace=r.get_child_value(3).get_string(),
                case_sensitive=r.get_child_value(4).get_boolean(),
                lang=r.get_child_value(5).get_string(),
            )
        )
    return out


def parse_symbol_infos(variant: GLib.Variant) -> list[SymInfo]:
    out: list[SymInfo] = []
    for i in range(variant.n_children()):
        s = variant.get_child_value(i)
        out.append(
            SymInfo(
                tag=s.get_child_value(0).get_string(),
                path=s.get_child_value(1).get_string(),
                rules=int(s.get_child_value(2).get_uint32()),
                writable=s.get_child_value(3).get_boolean(),
                shipped=s.get_child_value(4).get_boolean(),
            )
        )
    return out


def parse_sym_rules(variant: GLib.Variant) -> list[SymRule]:
    out: list[SymRule] = []
    for i in range(variant.n_children()):
        r = variant.get_child_value(i)
        out.append(
            SymRule(
                id=int(r.get_child_value(0).get_uint32()),
                key=r.get_child_value(1).get_string(),
                name=r.get_child_value(2).get_string(),
                level=r.get_child_value(3).get_string(),
                preserve=r.get_child_value(4).get_string(),
            )
        )
    return out


def parse_voices(variant: GLib.Variant) -> list[VoiceInfo]:
    out: list[VoiceInfo] = []
    for i in range(variant.n_children()):
        v = variant.get_child_value(i)
        out.append(
            VoiceInfo(
                name=v.get_child_value(0).get_string(),
                language=v.get_child_value(1).get_string(),
                variant=v.get_child_value(2).get_string(),
                source=v.get_child_value(3).get_string(),
            )
        )
    return out


def parse_cues(variant: GLib.Variant) -> list[CueInfo]:
    out: list[CueInfo] = []
    for i in range(variant.n_children()):
        c = variant.get_child_value(i)
        out.append(
            CueInfo(
                id=c.get_child_value(0).get_string(),
                name=c.get_child_value(1).get_string(),
                label=c.get_child_value(2).get_string(),
                audible=c.get_child_value(3).get_boolean(),
            )
        )
    return out


def parse_commands(variant: GLib.Variant) -> list[CmdInfo]:
    out: list[CmdInfo] = []
    for i in range(variant.n_children()):
        c = variant.get_child_value(i)
        out.append(
            CmdInfo(
                name=c.get_child_value(0).get_string(),
                chord=c.get_child_value(1).get_string(),
                help=c.get_child_value(2).get_string(),
                available=c.get_child_value(3).get_boolean(),
                overridden=c.get_child_value(4).get_boolean(),
            )
        )
    return out


def parse_extensions(variant: GLib.Variant) -> list[ExtInfo]:
    out: list[ExtInfo] = []
    for i in range(variant.n_children()):
        e = variant.get_child_value(i)
        out.append(
            ExtInfo(
                id=e.get_child_value(0).get_string(),
                name=e.get_child_value(1).get_string(),
                version=e.get_child_value(2).get_string(),
                kind=e.get_child_value(3).get_string(),
                enabled=e.get_child_value(4).get_boolean(),
                running=e.get_child_value(5).get_boolean(),
                diags=parse_diags(e.get_child_value(6)),
            )
        )
    return out


def validate_signature_against_xml(xml_text: str) -> list[str]:
    """Return mismatches between this module's wire assumptions and the shipped XML."""
    problems: list[str] = []
    node = Gio.DBusNodeInfo.new_for_xml(xml_text)
    interfaces = {i.name: i for i in node.interfaces}
    expected = {
        ("org.gorca.Control1", "Ping"): ((), "u"),
        ("org.gorca.Control1", "Save"): ((), "a(ssss)"),
        ("org.gorca.Control1", "Revert"): ((), "a(ssss)"),
        ("org.gorca.Control1", "Reload"): ((), "a(ssss)"),
        ("org.gorca.Control1", "SetSafeMode"): (("b",), "a(ssss)"),
        ("org.gorca.Control1", "Restart"): ((), "a(ssss)"),
        ("org.gorca.Control1", "Diagnostics"): ((), ("s", "a(ssss)")),
        ("org.gorca.Control1.Settings", "GetSchema"): (("s",), ("a(ssva{sv}sssuu)", "a(ss)")),
        ("org.gorca.Control1.Settings", "GetEffective"): (("a{sv}", "as"), ("a{s(ssvb)}",)),
        ("org.gorca.Control1.Settings", "GetLayer"): (("s",), ("a{sv}",)),
        ("org.gorca.Control1.Settings", "Dirty"): ((), ("a{sas}",)),
        ("org.gorca.Control1.Settings", "Set"): (("s", "s", "v"), ("a(ssss)",)),
        ("org.gorca.Control1.Settings", "Reset"): (("s", "s"), ("a(ssss)",)),
        ("org.gorca.Control1.Profiles", "List"): ((), ("a(sssbbbba(a{sv}))",)),
        ("org.gorca.Control1.Profiles", "Create"): (("s", "a(a{sv})"), ("s", "a(ssss)")),
        ("org.gorca.Control1.Profiles", "Rename"): (("s", "s"), ("a(ssss)",)),
        ("org.gorca.Control1.Profiles", "Delete"): (("s",), ("a(ssss)",)),
        ("org.gorca.Control1.Profiles", "SetEnabled"): (("s", "b"), ("a(ssss)",)),
        ("org.gorca.Control1.Profiles", "Pins"): ((), ("a{ss}",)),
        ("org.gorca.Control1.Profiles", "SetPin"): (("s", "s"), ("a(ssss)",)),
        ("org.gorca.Control1.Profiles", "Active"): (("a{sv}",), ("a(ss)",)),
        ("org.gorca.Control1.Dictionaries", "List"): ((), ("a(sssubba(ssss))",)),
        ("org.gorca.Control1.Dictionaries", "Rules"): (("s", "u", "u"), ("a(usssbs)", "u")),
        ("org.gorca.Control1.Dictionaries", "PutRule"): (("s", "a{sv}"), ("u", "a(ssss)")),
        ("org.gorca.Control1.Dictionaries", "DeleteRule"): (("s", "u"), ("a(ssss)",)),
        ("org.gorca.Control1.Dictionaries", "Import"): (("s", "s", "h"), ("b", "u", "u", "a(ssss)")),
        ("org.gorca.Control1.Dictionaries", "Export"): (("s", "s"), ("h", "a(ssss)")),
        ("org.gorca.Control1.Dictionaries", "Preview"): (("s", "s", "s"), ("s",)),
        ("org.gorca.Control1.Symbols", "List"): ((), ("a(ssubb)",)),
        ("org.gorca.Control1.Symbols", "Rules"): (("s", "u", "u"), ("a(ussss)", "u")),
        ("org.gorca.Control1.Symbols", "PutRule"): (("s", "a{sv}"), ("u", "a(ssss)")),
        ("org.gorca.Control1.Symbols", "DeleteRule"): (("s", "u"), ("a(ssss)",)),
        ("org.gorca.Control1.Symbols", "Import"): (("s", "s", "h"), ("b", "u", "u", "a(ssss)")),
        ("org.gorca.Control1.Speech", "Voices"): (("s", "u", "u"), ("a(ssss)", "u", "b")),
        ("org.gorca.Control1.Speech", "PreviewVoice"): (("s", "s"), ("a(ssss)",)),
        ("org.gorca.Control1.Speech", "Cues"): ((), ("a(sssb)",)),
        ("org.gorca.Control1.Speech", "PlayCue"): (("s",), ("a(ssss)",)),
        ("org.gorca.Control1.Speech", "OpenSpeechViewer"): ((), ("h",)),
        ("org.gorca.Control1.Commands", "List"): (("s", "s"), ("a(sssbb)",)),
        ("org.gorca.Control1.Commands", "Bind"): (("s", "s", "s"), ("a(ssss)",)),
        ("org.gorca.Control1.Commands", "Unbind"): (("s", "s"), ("a(ssss)",)),
        ("org.gorca.Control1.Extensions", "List"): ((), ("a(ssssbba(ssss))",)),
        ("org.gorca.Control1.Extensions", "SetEnabled"): (("s", "b"), ("a(ssss)",)),
    }
    for (iname, mname), (in_sig, out_sig) in expected.items():
        iface = interfaces.get(iname)
        if iface is None:
            problems.append("missing interface %s" % iname)
            continue
        m = iface.lookup_method(mname)
        if m is None:
            problems.append("missing method %s.%s" % (iname, mname))
            continue
        got_in = tuple(a.signature for a in m.in_args)
        got_out = tuple(a.signature for a in m.out_args)
        want_out = out_sig if isinstance(out_sig, tuple) else (out_sig,)
        if got_in != tuple(in_sig):
            problems.append("%s.%s in %r != %r" % (iname, mname, got_in, in_sig))
        if got_out != want_out:
            problems.append("%s.%s out %r != %r" % (iname, mname, got_out, want_out))
    return problems
