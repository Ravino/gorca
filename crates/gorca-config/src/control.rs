// SPDX-License-Identifier: GPL-3.0-or-later
//! ADR-0011 control metadata and pure edit plans.
//!
//! Everything here is pure: it maps [`SETTINGS`] rows and extension schema keys to localized,
//! typed schema entries, and turns explicit-target edits, profile CRUD and keymap writes into new
//! immutable snapshots or new file text. File I/O, D-Bus types and locking stay in the daemon.

use std::collections::{BTreeMap, BTreeSet};

use gorca_i18n::{Arg, Lang, MsgId, catalog};
use toml_edit::{DocumentMut, Item, Table, Value as TomlValue, value};

use crate::diag::{Diag, Severity};
use crate::glob::Glob;
use crate::keymap::{ChordSpec, ContextName};
use crate::patch::{KeyId, Value, get_value, set_value};
use crate::profiles::edit::{DiskView, FileId, SavePlan, SaveRefusal, WriteStep};
use crate::profiles::file::{
    ExtKeyMeta, ExtSchema, ExtType, KeyRef, Origin, Profile, ProfileSource, VOLUME_FLOOR,
    admit_core, admit_ext, matrix_allows,
};
use crate::profiles::naming::{display_name, file_id};
use crate::profiles::resolve::LayerRef;
use crate::profiles::snapshot::{AppKey, LayerDelta, Pin, ProfileSnapshot};
use crate::profiles::trigger::{
    AppMatcher, FocusContext, MAX_GLOBS_PER_MATCHER, Trigger, TriggerKind, WindowKind,
};
use crate::settings::{Apply, KeyScope, SCHEMA, SETTINGS, SettingDef, SettingType, Settings, slug};

/// Flags of a `KeyDef` (ADR-0011 §2.3).
pub const FLAG_BASE: u32 = 1;
pub const FLAG_APP: u32 = 2;
pub const FLAG_DOC: u32 = 4;
pub const FLAG_FOCUS: u32 = 8;
pub const FLAG_VENDOR: u32 = 16;
pub const FLAG_PRIVACY: u32 = 32;
pub const FLAG_RESTART: u32 = 64;
pub const FLAG_ADVANCED: u32 = 128;

/// Cap on triggers per profile (ADR-0016 PF-6).
pub const MAX_TRIGGERS: usize = 16;

/// Type bounds of a key, rendered into `KeyDef.bounds`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Bounds {
    pub min: Option<i64>,
    pub max: Option<i64>,
    pub step: Option<i64>,
    pub max_len: Option<u32>,
}

/// Catalog keys and static metadata of one `SETTINGS` row.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ControlKeyMeta {
    pub label_key: String,
    pub help_key: String,
    pub section_key: String,
    /// `(canonical value, option label catalog key)` for an enum row.
    pub option_keys: Vec<(String, String)>,
    pub flags: u32,
    pub bounds: Bounds,
    pub since: u32,
}

/// A schema entry with all catalog strings resolved for one language.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedKeyMeta {
    pub ty: &'static str,
    pub default: Value,
    pub bounds: Bounds,
    /// `(canonical value, localized label)`.
    pub options: Vec<(String, String)>,
    pub label: String,
    pub help: String,
    pub section: String,
    pub flags: u32,
    pub since: u32,
}

/// The canonical enum options of a row, or `None` if the row is not an enum.
pub fn enum_options(def: &SettingDef) -> Option<&'static [&'static str]> {
    let opts: &'static [&'static str] = match (def.section, def.key) {
        ("keyboard", "preset") => &["nvda", "orca"],
        ("keyboard", "layout") => &["desktop", "laptop"],
        ("keyboard", "interrupt") => &["non-modifier", "never"],
        ("speech", "backend") => &["auto", "voicego", "ssip"],
        ("speech", "punctuation") => &["none", "some", "most", "all"],
        ("editing", "word") => &["auto", "fine", "medium", "coarse"],
        ("browse", "mode_default") => &["browse", "focus"],
        ("browse", "selection_model") => &["virtual", "native"],
        ("report", "position") => &["off", "focus", "always"],
        ("report", "addon_keys" | "input_profile") => &["cue", "word", "off"],
        ("report", "restart") => &["off", "once", "always"],
        ("report", "indentation") => &["off", "speech", "tones", "both"],
        ("report", "progress") => &["off", "speech", "tone", "both"],
        ("report", "actions_hint") => &["word", "cue", "off"],
        ("report", "destructive_warning") => &["full", "brief", "cue"],
        ("plugins", "scheduler") => &["labels", "sps"],
        ("plugins", "placement" | "idle_lease") => &["auto", "off"],
        ("mouse", "item_click") => &["action_first", "pointer"],
        ("mouse", "if_covered") => &["refuse", "click"],
        ("verbosity", "level") => &["brief", "normal", "verbose"],
        ("verbosity", "confirmations") => &["full", "brief"],
        ("sounds", "mode" | "error" | "lock_keys") => &["speech", "both", "cue", "off"],
        ("braille", "computer_braille") => &["auto", "always", "never"],
        ("braille", "dots") => &["auto", "6", "8"],
        ("braille", "cursor") => &["dots78", "dot7", "dot8", "blink", "off"],
        ("braille", "status_cells") => &["off", "left", "right", "both"],
        ("braille", "verbosity") => &["brief", "full"],
        _ => return None,
    };
    Some(opts)
}

/// Whether a core row belongs on the Advanced page when no curated page claims it.
pub fn is_advanced(section: &str, key: &str) -> bool {
    matches!(
        (section, key),
        ("keyboard", "multi_press_ms" | "double_tap_guard_ms")
            | ("speech", "caps_pitch_change")
            | ("text", "caret_edge_ms" | "caret_late_ms")
            | ("browse", "hedge_inferred")
            | ("terminal", "prompt_regex" | "secret_regex")
            | ("plugins", "placement" | "idle_lease" | "scheduler")
            | ("security", "sensitive_apps")
    )
}

fn max_len_for(section: &str, key: &str, ty: SettingType) -> Option<u32> {
    match ty {
        SettingType::Str | SettingType::StrList | SettingType::Enum(_) => match (section, key) {
            ("speech", "language") => Some(35),
            ("speech", "voice" | "voices") => Some(128),
            ("speech", "output_module")
            | ("terminal", "prompt_markers")
            | ("keyboard", "modifiers") => Some(64),
            ("terminal", "prompt_regex" | "secret_regex") => Some(4096),
            ("speech", "caps") | ("editing", "boundary") => Some(32),
            ("security", "sensitive_apps") => Some(256),
            _ => Some(1024),
        },
        SettingType::Bool | SettingType::Int { .. } | SettingType::Map(_) => None,
    }
}

/// Static metadata of a `SETTINGS` row.
pub fn core_key_meta(def: &SettingDef) -> ControlKeyMeta {
    let sec = slug(def.section);
    let key = slug(def.key);
    let option_keys = enum_options(def)
        .map(|opts| {
            opts.iter()
                .map(|v| {
                    (
                        (*v).to_owned(),
                        format!("settings-opt-{sec}-{key}-{}", slug(v)),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    let bounds = match def.ty {
        SettingType::Int { min, max } => Bounds {
            min: Some(min),
            max: Some(max),
            step: Some(1),
            max_len: None,
        },
        SettingType::Str | SettingType::StrList | SettingType::Enum(_) => Bounds {
            max_len: max_len_for(def.section, def.key, def.ty),
            ..Bounds::default()
        },
        SettingType::Bool | SettingType::Map(_) => Bounds::default(),
    };
    let mut flags = match def.scope {
        KeyScope::Base => FLAG_BASE,
        KeyScope::App => FLAG_APP,
        KeyScope::Doc => FLAG_DOC,
        KeyScope::Focus => FLAG_FOCUS,
    };
    if def.vendor {
        flags |= FLAG_VENDOR;
    }
    if def.privacy {
        flags |= FLAG_PRIVACY;
    }
    if def.apply == Apply::Restart {
        flags |= FLAG_RESTART;
    }
    if is_advanced(def.section, def.key) {
        flags |= FLAG_ADVANCED;
    }
    ControlKeyMeta {
        label_key: format!("settings-key-{sec}-{key}-label"),
        help_key: format!("settings-key-{sec}-{key}-help"),
        section_key: format!("settings-section-{sec}"),
        option_keys,
        flags,
        bounds,
        since: def.since,
    }
}

/// The type name used on the wire (`bool|int|enum|str|strlist|map`).
pub fn type_name_core(ty: SettingType) -> &'static str {
    match ty {
        SettingType::Bool => "bool",
        SettingType::Int { .. } => "int",
        SettingType::Enum(_) => "enum",
        SettingType::Str => "str",
        SettingType::StrList => "strlist",
        SettingType::Map(_) => "map",
    }
}

/// The type name of an extension key on the wire.
pub fn type_name_ext(ty: &ExtType) -> &'static str {
    match ty {
        ExtType::Bool => "bool",
        ExtType::Int { .. } => "int",
        ExtType::Enum(_) => "enum",
        ExtType::Str => "str",
        ExtType::StrList => "strlist",
    }
}

/// The default value of a core row.
pub fn default_of_def(def: &SettingDef) -> Value {
    KeyId::of(def.section, def.key)
        .map_or(Value::Bool(false), |k| get_value(&Settings::default(), k))
}

/// Render a catalog message in `lang` (plain or with arguments).
pub fn message_with(lang: Lang, key: &str, args: &[(&str, Arg<'_>)]) -> Option<String> {
    let id = MsgId::from_key(key)?;
    Some(catalog(lang).format(id, args))
}

/// Render a plain catalog message in `lang`.
pub fn message(lang: Lang, key: &str) -> Option<String> {
    message_with(lang, key, &[])
}

fn catalog_or(lang: Lang, key: &str, fallback: &str) -> String {
    message(lang, key).unwrap_or_else(|| fallback.to_owned())
}

/// The localized title of a section (`keyboard`, `extensions`, `ext.<id>`).
pub fn section_title(lang: Lang, section: &str) -> String {
    if let Some(id) = section.strip_prefix("ext.") {
        return message_with(lang, "settings-section-ext", &[("id", Arg::from(id))])
            .unwrap_or_else(|| section.to_owned());
    }
    let key = format!("settings-section-{}", slug(section));
    catalog_or(lang, &key, section)
}

/// Core sections in schema order, with localized titles.
pub fn core_sections(lang: Lang) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut last = "";
    for d in SETTINGS {
        if d.section != last {
            last = d.section;
            out.push((d.section.to_owned(), section_title(lang, d.section)));
        }
    }
    out
}

/// Resolve a core row's catalog strings in `lang`.
pub fn resolve_core_meta(lang: Lang, def: &SettingDef, meta: &ControlKeyMeta) -> ResolvedKeyMeta {
    let label = catalog_or(lang, &meta.label_key, def.key);
    let help = catalog_or(lang, &meta.help_key, "");
    // `KeyDef.section` is the stable section id the GUI groups pages by; the localized
    // title travels separately in `GetSchema`'s `sections` map (ADR-0011 §2.3).
    let section = def.section.to_owned();
    let options = meta
        .option_keys
        .iter()
        .map(|(v, k)| (v.clone(), catalog_or(lang, k, v)))
        .collect();
    ResolvedKeyMeta {
        ty: type_name_core(def.ty),
        default: default_of_def(def),
        bounds: meta.bounds.clone(),
        options,
        label,
        help,
        section,
        flags: meta.flags,
        since: meta.since,
    }
}

pub fn ext_default(ty: &ExtType, meta: &ExtKeyMeta) -> Value {
    if let Some(v) = &meta.default {
        return v.clone();
    }
    match ty {
        ExtType::Bool => Value::Bool(false),
        ExtType::Int { min, .. } => Value::Int(*min),
        ExtType::Str => Value::Str(String::new()),
        ExtType::StrList => Value::StrList(Vec::new()),
        ExtType::Enum(names) => Value::Str(names.first().cloned().unwrap_or_default()),
    }
}

/// Render an extension schema row with manifest label/help (sanitised, now localized fallback
/// stays the manifest text: extension-provided data is never catalog-keyed).
pub fn resolve_ext_meta(
    _lang: Lang,
    ext: &str,
    key: &str,
    ty: &ExtType,
    meta: &ExtKeyMeta,
    since: u32,
) -> ResolvedKeyMeta {
    let mut flags = if meta.profileable {
        FLAG_FOCUS
    } else {
        FLAG_BASE
    };
    flags |= FLAG_VENDOR;
    if meta.privacy {
        flags |= FLAG_PRIVACY;
    }
    let bounds = match ty {
        ExtType::Int { min, max } => Bounds {
            min: Some(*min),
            max: Some(*max),
            step: Some(1),
            max_len: None,
        },
        ExtType::Bool => Bounds::default(),
        ExtType::Str | ExtType::StrList | ExtType::Enum(_) => Bounds {
            max_len: Some(1024),
            ..Bounds::default()
        },
    };
    let options = match ty {
        ExtType::Enum(names) => names.iter().map(|n| (n.clone(), n.clone())).collect(),
        ExtType::Bool | ExtType::Int { .. } | ExtType::Str | ExtType::StrList => Vec::new(),
    };
    ResolvedKeyMeta {
        ty: type_name_ext(ty),
        default: ext_default(ty, meta),
        bounds,
        options,
        label: meta.label.clone().unwrap_or_else(|| key.to_owned()),
        help: meta.help.clone().unwrap_or_default(),
        // Stable section id; `sections` carries `ext.<id>`'s localized title.
        section: format!("ext.{ext}"),
        flags,
        since,
    }
}

/// A rendered diagnostic as Control1 carries it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ControlDiag {
    pub code: String,
    pub severity: Severity,
    pub path: String,
    pub message: String,
}

impl ControlDiag {
    pub fn severity_name(&self) -> &'static str {
        match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        }
    }
}

/// Render an existing loading/saving [`Diag`] in `lang`.
pub fn render_diag(lang: Lang, diag: &Diag) -> ControlDiag {
    ControlDiag {
        code: diag.code().to_owned(),
        severity: diag.severity,
        path: diag.path.clone(),
        message: diag.msg.localized(lang),
    }
}

/// A control error diagnostic (`severity = "error"`, stable code, localized message).
pub fn error_diag(lang: Lang, code: &str, path: impl Into<String>) -> ControlDiag {
    let key = format!("settings-err-{code}");
    let message = message(lang, &key).unwrap_or_else(|| code.to_owned());
    ControlDiag {
        code: code.to_owned(),
        severity: Severity::Error,
        path: path.into(),
        message,
    }
}

/// A warning diagnostic.
pub fn warning_diag(lang: Lang, code: &str, path: impl Into<String>) -> ControlDiag {
    let key = format!("settings-err-{code}");
    let message = message(lang, &key).unwrap_or_else(|| code.to_owned());
    ControlDiag {
        code: code.to_owned(),
        severity: Severity::Warning,
        path: path.into(),
        message,
    }
}

/// Refusals of pure edit plans, mapped 1:1 to the stable ADR-0011 error codes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ControlRefusal {
    UnknownKey,
    WrongType,
    Range,
    ForbiddenLayer,
    ReadOnly,
    VolumeFloor,
    BadTrigger,
    BadChord,
    ChordConflict,
    SavePending,
    DiskChanged,
    NewerSchema,
    Parse,
    NotFound,
    UnknownCommand,
    WrongContext,
}

impl ControlRefusal {
    pub fn code(&self) -> &'static str {
        match self {
            ControlRefusal::UnknownKey => "unknown-key",
            ControlRefusal::WrongType => "wrong-type",
            ControlRefusal::Range => "range",
            ControlRefusal::ForbiddenLayer => "forbidden-layer",
            ControlRefusal::ReadOnly => "read-only",
            ControlRefusal::VolumeFloor => "volume-floor",
            ControlRefusal::BadTrigger => "bad-trigger",
            ControlRefusal::BadChord => "bad-chord",
            ControlRefusal::ChordConflict => "chord-conflict",
            ControlRefusal::SavePending => "save-pending",
            ControlRefusal::DiskChanged => "disk-changed",
            ControlRefusal::NewerSchema => "newer-schema",
            ControlRefusal::Parse => "parse",
            ControlRefusal::NotFound => "not-found",
            ControlRefusal::UnknownCommand => "unknown-command",
            ControlRefusal::WrongContext => "wrong-context",
        }
    }

    pub fn diag(&self, lang: Lang, path: impl Into<String>) -> ControlDiag {
        error_diag(lang, self.code(), path)
    }
}

impl From<SaveRefusal> for ControlRefusal {
    fn from(r: SaveRefusal) -> Self {
        match r {
            SaveRefusal::Text(crate::SaveError::NewerSchema(_)) => ControlRefusal::NewerSchema,
            SaveRefusal::NothingChanged(_) | SaveRefusal::NothingToSave | SaveRefusal::Text(_) => {
                ControlRefusal::Parse
            }
            SaveRefusal::UnknownProfile(_) | SaveRefusal::MissingOnDisk(_) => {
                ControlRefusal::NotFound
            }
            SaveRefusal::ChangedOnDisk(_) => ControlRefusal::DiskChanged,
        }
    }
}

/// The explicit write target of Control1: `global` or `profile:<id>` (ADR-0011 §2.3).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ControlTarget {
    Global,
    Profile(String),
}

impl ControlTarget {
    pub fn parse(text: &str) -> Option<Self> {
        if text == "global" {
            Some(ControlTarget::Global)
        } else {
            let id = text.strip_prefix("profile:")?;
            if id.is_empty() || id.len() > 160 {
                None
            } else {
                Some(ControlTarget::Profile(id.to_owned()))
            }
        }
    }

    pub fn render(&self) -> String {
        match self {
            ControlTarget::Global => "global".to_owned(),
            ControlTarget::Profile(id) => format!("profile:{id}"),
        }
    }
}

/// Split `ext.<id>.<key>` against the installed extension ids (ids may contain dots).
pub fn ext_parts<'a>(schema: &'a ExtSchema, path: &'a str) -> Option<(&'a str, &'a str)> {
    let id = schema.ext_id_of_path(path)?;
    let key = path
        .strip_prefix("ext.")?
        .strip_prefix(id)?
        .strip_prefix('.')?;
    (!key.is_empty()).then_some((id, key))
}

/// Resolve a dotted key path to a core row or an installed extension key (PK-1).
pub fn key_ref(snapshot: &ProfileSnapshot, path: &str) -> Result<KeyRef, ControlRefusal> {
    if let Some(k) = KeyId::parse(path) {
        return Ok(KeyRef::Core(k));
    }
    if ext_parts(&snapshot.base.ext_schema, path)
        .is_some_and(|(id, key)| snapshot.base.ext_schema.key(id, key).is_some())
    {
        Ok(KeyRef::Ext(path.to_owned()))
    } else {
        Err(ControlRefusal::UnknownKey)
    }
}

fn ext_fits(ty: &ExtType, v: &Value) -> Result<(), ControlRefusal> {
    match (ty, v) {
        (ExtType::Bool, Value::Bool(_))
        | (ExtType::Str, Value::Str(_))
        | (ExtType::StrList, Value::StrList(_)) => Ok(()),
        (ExtType::Int { min, max }, Value::Int(n)) => {
            if (*min..=*max).contains(n) {
                Ok(())
            } else {
                Err(ControlRefusal::Range)
            }
        }
        (ExtType::Enum(names), Value::Str(s)) => {
            if names.iter().any(|n| n == s) {
                Ok(())
            } else {
                Err(ControlRefusal::WrongType)
            }
        }
        (
            ExtType::Bool
            | ExtType::Str
            | ExtType::StrList
            | ExtType::Int { .. }
            | ExtType::Enum(_),
            Value::Bool(_) | Value::Int(_) | Value::Str(_) | Value::StrList(_) | Value::Map(_),
        ) => Err(ControlRefusal::WrongType),
    }
}

fn validate_value(
    snapshot: &ProfileSnapshot,
    key: &KeyRef,
    value: &Value,
) -> Result<(), ControlRefusal> {
    match key {
        KeyRef::Core(k) => {
            let d = k.def();
            if !value.fits(d.ty) {
                return Err(ControlRefusal::WrongType);
            }
            if let (Value::Int(n), SettingType::Int { min, max }) = (value, d.ty)
                && !(min..=max).contains(n)
            {
                return Err(ControlRefusal::Range);
            }
            let mut probe = Settings::default();
            if set_value(&mut probe, *k, value) {
                Ok(())
            } else {
                Err(ControlRefusal::WrongType)
            }
        }
        KeyRef::Ext(path) => {
            let (id, k) =
                ext_parts(&snapshot.base.ext_schema, path).ok_or(ControlRefusal::UnknownKey)?;
            let ty = snapshot
                .base
                .ext_schema
                .key(id, k)
                .ok_or(ControlRefusal::UnknownKey)?;
            ext_fits(ty, value)
        }
    }
}

fn check_profile_target(
    snapshot: &ProfileSnapshot,
    target: &ControlTarget,
    key: &KeyRef,
    value: Option<&Value>,
) -> Result<(), ControlRefusal> {
    let ControlTarget::Profile(id) = target else {
        return Ok(());
    };
    if snapshot.deltas.deleted.contains(id) {
        return Err(ControlRefusal::NotFound);
    }
    let pid = snapshot.set.id_of(id).ok_or(ControlRefusal::NotFound)?;
    let profile = snapshot.set.get(pid).ok_or(ControlRefusal::NotFound)?;
    if profile.source != ProfileSource::User {
        return Err(ControlRefusal::ForbiddenLayer);
    }
    match key {
        KeyRef::Core(k) => {
            if k.def().scope == KeyScope::Base {
                return Err(ControlRefusal::ForbiddenLayer);
            }
            admit_core(*k, &profile.triggers, Origin::User)
                .map_err(|_| ControlRefusal::ForbiddenLayer)?;
            if value.is_some()
                && k.def().section == "speech"
                && k.def().key == "volume"
                && matches!(value, Some(Value::Int(n)) if *n < VOLUME_FLOOR)
            {
                return Err(ControlRefusal::VolumeFloor);
            }
        }
        KeyRef::Ext(path) => {
            let (ext, ek) =
                ext_parts(&snapshot.base.ext_schema, path).ok_or(ControlRefusal::UnknownKey)?;
            if !snapshot.base.ext_schema.holds(path)
                || !snapshot.base.ext_schema.profileable(ext, ek)
            {
                return Err(ControlRefusal::ForbiddenLayer);
            }
            admit_ext(&profile.triggers, Origin::User, ext)
                .map_err(|_| ControlRefusal::ForbiddenLayer)?;
        }
    }
    Ok(())
}

/// `Settings.Set(target, key, value)`: validate and store an unsaved delta on that layer.
pub fn plan_control_set(
    snapshot: &ProfileSnapshot,
    target: &ControlTarget,
    key: &KeyRef,
    value: Value,
) -> Result<ProfileSnapshot, ControlRefusal> {
    validate_value(snapshot, key, &value)?;
    check_profile_target(snapshot, target, key, Some(&value))?;
    let mut s = snapshot.bumped();
    let mut d = (*snapshot.deltas).clone();
    match target {
        ControlTarget::Global => {
            d.base.set(key, value);
        }
        ControlTarget::Profile(id) => {
            d.profiles.entry(id.clone()).or_default().set(key, value);
        }
    }
    s.deltas = std::sync::Arc::new(d);
    Ok(s)
}

/// `Settings.Reset(target, key)`: drop the delta; if the layer's file sets the key, record a
/// pending removal (applied as absent, written by `Save` with `remove_keys`).
pub fn plan_control_reset(
    snapshot: &ProfileSnapshot,
    target: &ControlTarget,
    key: &KeyRef,
) -> Result<ProfileSnapshot, ControlRefusal> {
    validate_value(snapshot, key, &default_of_key(snapshot, key)?)?;
    check_profile_target(snapshot, target, key, None)?;
    let mut d = (*snapshot.deltas).clone();
    let changed = match target {
        ControlTarget::Global => {
            let old = d.base.clone();
            let file_sets = match key {
                KeyRef::Core(k) => snapshot.base.user.file.contains(*k),
                KeyRef::Ext(path) => snapshot.base.user.ext.contains_key(path),
            };
            if file_sets {
                d.base.mark_removed(key);
            } else {
                d.base.remove(key);
                d.base.removed.remove(key);
            }
            d.base != old
        }
        ControlTarget::Profile(id) => {
            let pid = snapshot.set.id_of(id).ok_or(ControlRefusal::NotFound)?;
            let p = snapshot.set.get(pid).ok_or(ControlRefusal::NotFound)?;
            let old = d.profiles.get(id).cloned().unwrap_or_default();
            let file_sets = p.holds(key);
            let entry = d.profiles.entry(id.clone()).or_default();
            if file_sets {
                entry.mark_removed(key);
            } else {
                entry.remove(key);
                entry.removed.remove(key);
                if entry.is_empty() {
                    d.profiles.remove(id);
                }
            }
            d.profiles.get(id).cloned().unwrap_or_default() != old
        }
    };
    // Reset of a key the layer does not set and has no delta for is a no-op success (ADR-0011):
    // it must not bump the generation or flag the layer dirty.
    if !changed {
        return Ok(snapshot.clone());
    }
    let mut s = snapshot.bumped();
    s.deltas = std::sync::Arc::new(d);
    Ok(s)
}

fn default_of_key(snapshot: &ProfileSnapshot, key: &KeyRef) -> Result<Value, ControlRefusal> {
    match key {
        KeyRef::Core(k) => Ok(get_value(&snapshot.base.defaults, *k)),
        KeyRef::Ext(path) => {
            let (id, k) =
                ext_parts(&snapshot.base.ext_schema, path).ok_or(ControlRefusal::UnknownKey)?;
            let ty = snapshot
                .base
                .ext_schema
                .key(id, k)
                .ok_or(ControlRefusal::UnknownKey)?;
            let meta = snapshot
                .base
                .ext_schema
                .meta(id, k)
                .cloned()
                .unwrap_or_default();
            Ok(ext_default(ty, &meta))
        }
    }
}

// ---- trigger specs (D-Bus-neutral) ------------------------------------------------------------

/// One profile trigger, independent of the D-Bus encoding: raw GL-1 glob strings and the kind's
/// fields. Converted to/from [`Trigger`] losslessly; validation reuses the existing trigger
/// parser and glob rules.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TriggerSpec {
    /// `app.name` globs (also the matcher of a `window` or `site` trigger).
    pub app_name: Vec<String>,
    pub app_exe: Vec<String>,
    pub app_desktop_id: Vec<String>,
    pub kind: TriggerSpecKind,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TriggerSpecKind {
    App,
    Window {
        title: String,
        window_kind: Option<WindowKind>,
    },
    Context(FocusContext),
    Site {
        host: String,
        path: Option<String>,
    },
}

impl TriggerSpec {
    pub fn from_trigger(t: &Trigger) -> Self {
        let matcher = |m: &AppMatcher| {
            (
                m.name
                    .iter()
                    .map(|g| g.as_str().to_owned())
                    .collect::<Vec<_>>(),
                m.exe
                    .iter()
                    .map(|g| g.as_str().to_owned())
                    .collect::<Vec<_>>(),
                m.desktop_id
                    .iter()
                    .map(|g| g.as_str().to_owned())
                    .collect::<Vec<_>>(),
            )
        };
        let empty = (Vec::new(), Vec::new(), Vec::new());
        let (app_name, app_exe, app_desktop_id, kind) = match t {
            Trigger::App { app } => {
                let (n, e, d) = matcher(app);
                (n, e, d, TriggerSpecKind::App)
            }
            Trigger::Window { app, title, kind } => {
                let (n, e, d) = matcher(app);
                (
                    n,
                    e,
                    d,
                    TriggerSpecKind::Window {
                        title: title.as_str().to_owned(),
                        window_kind: *kind,
                    },
                )
            }
            Trigger::Context { ctx } => {
                let (n, e, d) = empty;
                (n, e, d, TriggerSpecKind::Context(*ctx))
            }
            Trigger::Site { app, host, path } => {
                let (n, e, d) = matcher(app);
                (
                    n,
                    e,
                    d,
                    TriggerSpecKind::Site {
                        host: host.as_str().to_owned(),
                        path: path.as_ref().map(|p| p.as_str().to_owned()),
                    },
                )
            }
        };
        TriggerSpec {
            app_name,
            app_exe,
            app_desktop_id,
            kind,
        }
    }

    /// Check caps before any allocation-heavy work: at most 16 globs per matcher, each at most
    /// 256 bytes (GL-1), and at most 16 triggers per profile is enforced by the caller.
    pub fn validate(&self) -> Result<(), ControlRefusal> {
        let lists = [&self.app_name, &self.app_exe, &self.app_desktop_id];
        let mut total = 0usize;
        for list in lists {
            if list.len() > MAX_GLOBS_PER_MATCHER {
                return Err(ControlRefusal::BadTrigger);
            }
            for g in list {
                if g.len() > crate::glob::MAX_GLOB_BYTES {
                    return Err(ControlRefusal::BadTrigger);
                }
                total += 1;
            }
        }
        if total > MAX_GLOBS_PER_MATCHER {
            return Err(ControlRefusal::BadTrigger);
        }
        match &self.kind {
            TriggerSpecKind::App => {
                if total == 0 {
                    return Err(ControlRefusal::BadTrigger);
                }
            }
            TriggerSpecKind::Window { title, .. } => {
                if title.is_empty() || title.len() > crate::glob::MAX_GLOB_BYTES {
                    return Err(ControlRefusal::BadTrigger);
                }
            }
            TriggerSpecKind::Context(_) => {
                if total > 0 {
                    return Err(ControlRefusal::BadTrigger);
                }
            }
            TriggerSpecKind::Site { host, path } => {
                if host.is_empty() || host.len() > crate::glob::MAX_GLOB_BYTES {
                    return Err(ControlRefusal::BadTrigger);
                }
                if let Some(p) = path
                    && p.len() > crate::glob::MAX_GLOB_BYTES
                {
                    return Err(ControlRefusal::BadTrigger);
                }
            }
        }
        Ok(())
    }

    /// Parse and validate through the existing trigger parser (`parse_trigger`), so GL-1 globs,
    /// the 16-pattern cap and the NS-1 shape rules have one implementation.
    pub fn to_trigger(&self) -> Result<Trigger, ControlRefusal> {
        self.validate()?;
        let item = self.to_item();
        let mut diags = Vec::new();
        let t = crate::profiles::trigger::parse_trigger(&item, "trigger", &mut diags);
        match t {
            Some(t) if diags.iter().all(|d| d.severity != Severity::Error) => Ok(t),
            _ => Err(ControlRefusal::BadTrigger),
        }
    }

    fn to_item(&self) -> Item {
        let mut root = Table::new();
        let matcher = || {
            let mut m = Table::new();
            let arr = |g: &[String]| -> TomlValue {
                let mut a = toml_edit::Array::new();
                for s in g {
                    a.push(s.as_str());
                }
                TomlValue::Array(a)
            };
            if !self.app_name.is_empty() {
                m["name"] = value(arr(&self.app_name));
            }
            if !self.app_exe.is_empty() {
                m["exe"] = value(arr(&self.app_exe));
            }
            if !self.app_desktop_id.is_empty() {
                m["desktop_id"] = value(arr(&self.app_desktop_id));
            }
            m
        };
        let has_matcher = !self.app_name.is_empty()
            || !self.app_exe.is_empty()
            || !self.app_desktop_id.is_empty();
        match &self.kind {
            TriggerSpecKind::App => {
                root["app"] = Item::Table(matcher());
            }
            TriggerSpecKind::Window { title, window_kind } => {
                let mut w = Table::new();
                if has_matcher {
                    w["app"] = Item::Table(matcher());
                }
                w["title"] = value(title.as_str());
                if let Some(k) = window_kind {
                    w["kind"] = value(k.name());
                }
                root["window"] = Item::Table(w);
            }
            TriggerSpecKind::Context(ctx) => {
                root["context"] = value(ctx.name());
            }
            TriggerSpecKind::Site { host, path } => {
                let mut w = Table::new();
                if has_matcher {
                    w["app"] = Item::Table(matcher());
                }
                w["host"] = value(host.as_str());
                if let Some(p) = path {
                    w["path"] = value(p.as_str());
                }
                root["site"] = Item::Table(w);
            }
        }
        Item::Table(root)
    }
}

/// TriggerSpecs for a profile, converted with validation; `manual` profiles have none.
pub fn validate_trigger_specs(specs: &[TriggerSpec]) -> Result<Vec<Trigger>, ControlRefusal> {
    if specs.len() > MAX_TRIGGERS {
        return Err(ControlRefusal::BadTrigger);
    }
    let mut triggers = Vec::with_capacity(specs.len());
    let mut seen = BTreeSet::new();
    for spec in specs {
        let t = spec.to_trigger()?;
        if !seen.insert(t.canonical()) {
            return Err(ControlRefusal::BadTrigger);
        }
        triggers.push(t);
    }
    Ok(triggers)
}

/// Encode a trigger as its TriggerSpec for listings (lossless).
pub fn trigger_to_spec(t: &Trigger) -> TriggerSpec {
    TriggerSpec::from_trigger(t)
}

// ---- profile CRUD plans ------------------------------------------------------------------------

fn user_profile<'a>(
    snapshot: &'a ProfileSnapshot,
    id: &str,
) -> Result<&'a Profile, ControlRefusal> {
    if snapshot.deltas.deleted.contains(id) {
        return Err(ControlRefusal::NotFound);
    }
    let pid = snapshot.set.id_of(id).ok_or(ControlRefusal::NotFound)?;
    let p = snapshot.set.get(pid).ok_or(ControlRefusal::NotFound)?;
    if p.source != ProfileSource::User {
        return Err(ControlRefusal::ForbiddenLayer);
    }
    Ok(p)
}

/// `Profiles.Create(name, triggers)`: a new unsaved user profile with the PE-6 safe id.
pub fn plan_profile_create(
    snapshot: &ProfileSnapshot,
    name: &str,
    triggers: &[TriggerSpec],
) -> Result<(ProfileSnapshot, String), ControlRefusal> {
    let clean = display_name(name);
    if clean.is_empty() {
        return Err(ControlRefusal::Parse);
    }
    if triggers.len() > MAX_TRIGGERS {
        return Err(ControlRefusal::BadTrigger);
    }
    let parsed = validate_trigger_specs(triggers)?;
    // PM-1: two user profiles of one layer may not carry the same trigger.
    for t in &parsed {
        let canon = t.canonical();
        for (_, p) in snapshot.set.iter() {
            if p.source == ProfileSource::User
                && !snapshot.deltas.deleted.contains(&p.id)
                && p.triggers.iter().any(|q| q.canonical() == canon)
            {
                return Err(ControlRefusal::BadTrigger);
            }
        }
    }
    let base_id = file_id(&clean);
    let id = {
        let free =
            |c: &str| snapshot.set.id_of(c).is_none() && !snapshot.base.reserved_ids.contains(c);
        if free(&base_id) {
            base_id
        } else {
            let mut found = None;
            for n in 2..1000 {
                let c = format!("{base_id}-{n}");
                if free(&c) {
                    found = Some(c);
                    break;
                }
            }
            found.unwrap_or_else(|| format!("{base_id}-x"))
        }
    };
    let mut p = Profile::new(&id, &clean, ProfileSource::User, parsed);
    p.manual = p.triggers.is_empty();
    let p = std::sync::Arc::new(p);
    let mut s = snapshot.bumped();
    let (set, _) = s.set.with_profile(std::sync::Arc::clone(&p));
    s.set = std::sync::Arc::new(set);
    s.interner = std::sync::Arc::new(crate::profiles::snapshot::Interner::new());
    let mut d = (*snapshot.deltas).clone();
    d.created.insert(id.clone(), p);
    s.deltas = std::sync::Arc::new(d);
    Ok((s, id))
}

/// `Profiles.Rename(id, name)`: user profiles only; the id never changes.
pub fn plan_profile_rename(
    snapshot: &ProfileSnapshot,
    id: &str,
    name: &str,
) -> Result<ProfileSnapshot, ControlRefusal> {
    let p = user_profile(snapshot, id)?;
    let clean = display_name(name);
    if clean.is_empty() {
        return Err(ControlRefusal::Parse);
    }
    if p.name == clean {
        return Ok(snapshot.clone());
    }
    let mut d = (*snapshot.deltas).clone();
    let mut q = p.clone();
    q.name.clone_from(&clean);
    let q = std::sync::Arc::new(q);
    let mut s = snapshot.bumped();
    if let Some(c) = d.created.get(id).cloned() {
        let mut cq = (*c).clone();
        cq.name = clean;
        d.created.insert(id.to_owned(), std::sync::Arc::new(cq));
    } else if snapshot.deltas.renamed_from.get(id) == Some(&clean) {
        // Renamed back to the file's name: no pending rename remains.
        d.renamed.remove(id);
        d.renamed_from.remove(id);
    } else {
        if !d.renamed.contains_key(id) {
            d.renamed_from.insert(id.to_owned(), p.name.clone());
        }
        d.renamed.insert(id.to_owned(), clean);
    }
    let (set, _) = s.set.with_profile(q);
    s.set = std::sync::Arc::new(set);
    s.interner = std::sync::Arc::new(crate::profiles::snapshot::Interner::new());
    s.deltas = std::sync::Arc::new(d);
    Ok(s)
}

/// `Profiles.Delete(id)`: user profiles only. An unsaved created profile disappears at once; an
/// existing profile is removed from the live snapshot and its file is deleted by `Save`.
pub fn plan_profile_delete(
    snapshot: &ProfileSnapshot,
    id: &str,
) -> Result<ProfileSnapshot, ControlRefusal> {
    let _p = user_profile(snapshot, id)?;
    let mut s = snapshot.bumped();
    let mut d = (*snapshot.deltas).clone();
    if snapshot.deltas.created.contains_key(id) {
        let (set, _) = s.set.without(id);
        s.set = std::sync::Arc::new(set);
        s.interner = std::sync::Arc::new(crate::profiles::snapshot::Interner::new());
        d.created.remove(id);
        d.profiles.remove(id);
        d.touched.remove(id);
        d.renamed.remove(id);
        d.renamed_from.remove(id);
    } else {
        d.deleted.insert(id.to_owned());
        // Unsaved key edits and renames of a deleted profile are discarded with it: the
        // deletion is pending through `deleted`, not through a stale profile delta.
        d.profiles.remove(id);
        d.touched.remove(id);
        d.renamed.remove(id);
        d.renamed_from.remove(id);
    }
    s.deltas = std::sync::Arc::new(d);
    Ok(s)
}

/// `Profiles.SetEnabled(id, on)`: a user profile gets an `enabled` delta, a row an entry of
/// `profiles.rows` in the global delta (PF-2).
pub fn plan_profile_enabled(
    snapshot: &ProfileSnapshot,
    id: &str,
    on: bool,
) -> Result<ProfileSnapshot, ControlRefusal> {
    if snapshot.deltas.deleted.contains(id) {
        return Err(ControlRefusal::NotFound);
    }
    let pid = snapshot.set.id_of(id).ok_or(ControlRefusal::NotFound)?;
    let p = snapshot.set.get(pid).ok_or(ControlRefusal::NotFound)?;
    if p.source == ProfileSource::User {
        if snapshot.is_enabled(p) == on
            && snapshot
                .deltas
                .profiles
                .get(id)
                .is_none_or(|d| d.enabled.is_none())
            && p.enabled == on
        {
            return Ok(snapshot.clone());
        }
        let mut s = snapshot.bumped();
        let mut d = (*snapshot.deltas).clone();
        let entry = d.profiles.entry(id.to_owned()).or_default();
        if on == p.enabled {
            entry.enabled = None;
        } else {
            entry.enabled = Some(on);
        }
        if entry.is_empty() && !d.created.contains_key(id) {
            d.profiles.remove(id);
        }
        s.deltas = std::sync::Arc::new(d);
        Ok(s)
    } else {
        // Rows: the global `profiles.rows` map. Third-party rows default off (PF-5).
        if snapshot.is_enabled(p) == on {
            return Ok(snapshot.clone());
        }
        let Some(k) = KeyId::of("profiles", "rows") else {
            return Err(ControlRefusal::UnknownKey);
        };
        let mut m = snapshot.rows_map();
        m.insert(id.to_owned(), on);
        let file_map = match snapshot.base.user.file.get(k) {
            Some(Value::Map(m)) => Some(m),
            _ => None,
        };
        let mut s = snapshot.bumped();
        let mut d = (*snapshot.deltas).clone();
        if file_map == Some(&m) {
            d.base.core.remove(k);
        } else {
            d.base.core.set(k, Value::Map(m));
        }
        s.deltas = std::sync::Arc::new(d);
        Ok(s)
    }
}

/// `Profiles.SetPin(app, pin)`: session only (`""` = auto, `"global"` = global only, else a user
/// profile id).
pub fn plan_profile_pin(
    snapshot: &ProfileSnapshot,
    app: &str,
    pin: &str,
) -> Result<ProfileSnapshot, ControlRefusal> {
    let app = display_name(app);
    if app.is_empty() {
        return Err(ControlRefusal::Parse);
    }
    let key = AppKey::of(&app);
    let selection = match pin {
        "" => None,
        "global" => Some(Pin::GlobalOnly),
        id => {
            if snapshot.deltas.deleted.contains(id) {
                return Err(ControlRefusal::NotFound);
            }
            let pid = snapshot.set.id_of(id).ok_or(ControlRefusal::NotFound)?;
            let p = snapshot.set.get(pid).ok_or(ControlRefusal::NotFound)?;
            if p.source != ProfileSource::User {
                return Err(ControlRefusal::ForbiddenLayer);
            }
            Some(Pin::Profile(id.to_owned()))
        }
    };
    Ok(snapshot.with_pin(&key, selection))
}

// ---- keymap edits ------------------------------------------------------------------------------

/// Result of a pure keymap bind/unbind plan: the new `gorca.toml` text and the schema it was
/// migrated from (the config task backs up `.bak-vN` when `Some`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeymapPlan {
    pub text: String,
    pub upgraded_from: Option<u32>,
}

fn parse_keymap_doc(text: &str) -> Result<(DocumentMut, Option<u32>), ControlRefusal> {
    let mut doc: DocumentMut = text.parse().map_err(|_| ControlRefusal::Parse)?;
    if let Some(n) = doc.get("schema").and_then(Item::as_integer)
        && n > i64::from(SCHEMA)
    {
        return Err(ControlRefusal::NewerSchema);
    }
    if let Some(item) = doc.get("keymap")
        && !item.is_table()
    {
        return Err(ControlRefusal::Parse);
    }
    let mut diags = Vec::new();
    let upgraded_from = crate::load::migrate_for_save(&mut doc, &mut diags);
    doc["schema"] = value(i64::from(SCHEMA));
    Ok((doc, upgraded_from))
}

fn keymap_table(doc: &mut DocumentMut, ctx: ContextName) -> Result<&mut Table, ControlRefusal> {
    let root = doc.as_table_mut();
    let km = root
        .entry("keymap")
        .or_insert_with(|| Item::Table(Table::new()));
    if !km.is_table() {
        *km = Item::Table(Table::new());
    }
    let t = km.as_table_mut().ok_or(ControlRefusal::Parse)?;
    let name = ctx.name();
    let c = t.entry(name).or_insert_with(|| Item::Table(Table::new()));
    if !c.is_table() {
        *c = Item::Table(Table::new());
    }
    c.as_table_mut().ok_or(ControlRefusal::Parse)
}

fn existing_chord_key(doc: &DocumentMut, ctx: ContextName, chord: &ChordSpec) -> Option<String> {
    let km = doc.get("keymap")?.as_table_like()?;
    let t = km.get(ctx.name())?.as_table_like()?;
    for (k, _) in t.iter() {
        if let Ok(c) = ChordSpec::parse(k)
            && c == *chord
        {
            return Some(k.to_owned());
        }
    }
    None
}

fn bind_target_binding(doc: &DocumentMut, ctx: ContextName, chord: &ChordSpec) -> Option<String> {
    let km = doc.get("keymap")?.as_table_like()?;
    let t = km.get(ctx.name())?.as_table_like()?;
    let mut found = None;
    for (k, v) in t.iter() {
        if let Ok(c) = ChordSpec::parse(k)
            && c == *chord
        {
            found = match v.as_str() {
                Some("none") | None => None,
                Some(x) => Some(x.to_owned()),
            };
        }
    }
    found
}

fn check_keymap_chord(chord: &str, ctx: ContextName) -> Result<ChordSpec, ControlRefusal> {
    if chord.len() > 128 {
        return Err(ControlRefusal::BadChord);
    }
    let c = ChordSpec::parse(chord).map_err(|_| ControlRefusal::BadChord)?;
    if !c.allowed_without_gorca(ctx) {
        return Err(ControlRefusal::BadChord);
    }
    if c.is_plain_text_key() && matches!(ctx, ContextName::Global | ContextName::Focus) {
        return Err(ControlRefusal::BadChord);
    }
    Ok(c)
}

/// `Commands.Bind(ctx, chord, cmd)`: writes the user keymap override into `gorca.toml` text.
pub fn plan_keymap_bind(
    global_toml_text: &str,
    ctx: &str,
    chord: &str,
    cmd: &str,
) -> Result<KeymapPlan, ControlRefusal> {
    let ctx = ContextName::parse(ctx).ok_or(ControlRefusal::BadChord)?;
    let chord_spec = check_keymap_chord(chord, ctx)?;
    if cmd.is_empty()
        || cmd.len() > 128
        || cmd == "none"
        || !cmd
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(ControlRefusal::Parse);
    }
    let (mut doc, upgraded_from) = parse_keymap_doc(global_toml_text)?;
    if let Some(other) = bind_target_binding(&doc, ctx, &chord_spec)
        && other != cmd
    {
        return Err(ControlRefusal::ChordConflict);
    }
    let existing = existing_chord_key(&doc, ctx, &chord_spec);
    let key_text = existing.unwrap_or_else(|| chord.trim().to_owned());
    let t = keymap_table(&mut doc, ctx)?;
    t[&key_text] = value(cmd);
    Ok(KeymapPlan {
        text: doc.to_string(),
        upgraded_from,
    })
}

/// `Commands.Unbind(ctx, chord)`: writes `"none"` (KC-3).
pub fn plan_keymap_unbind(
    global_toml_text: &str,
    ctx: &str,
    chord: &str,
) -> Result<KeymapPlan, ControlRefusal> {
    let ctx = ContextName::parse(ctx).ok_or(ControlRefusal::BadChord)?;
    let chord_spec = check_keymap_chord(chord, ctx)?;
    let (mut doc, upgraded_from) = parse_keymap_doc(global_toml_text)?;
    let existing = existing_chord_key(&doc, ctx, &chord_spec);
    let key_text = existing.unwrap_or_else(|| chord.trim().to_owned());
    let t = keymap_table(&mut doc, ctx)?;
    t[&key_text] = value("none");
    Ok(KeymapPlan {
        text: doc.to_string(),
        upgraded_from,
    })
}

// ---- read helpers for the control server ------------------------------------------------------

/// Unsaved changes by target: target -> sorted key paths (set deltas and pending removals).
/// Created/deleted profiles are reported through `Profiles.List`.
pub fn dirty_map(snapshot: &ProfileSnapshot) -> BTreeMap<String, Vec<String>> {
    let mut out = BTreeMap::new();
    let mut base: BTreeSet<String> = BTreeSet::new();
    for (k, _) in snapshot.deltas.base.core.iter() {
        base.insert(KeyRef::Core(k).path());
    }
    for p in snapshot.deltas.base.ext.keys() {
        base.insert(KeyRef::Ext(p.clone()).path());
    }
    for k in &snapshot.deltas.base.removed {
        base.insert(k.path());
    }
    if !base.is_empty() {
        out.insert("global".to_owned(), base.into_iter().collect());
    }
    for (id, delta) in &snapshot.deltas.profiles {
        if snapshot.deltas.deleted.contains(id) {
            continue;
        }
        let mut keys: BTreeSet<String> = BTreeSet::new();
        for (k, _) in delta.core.iter() {
            keys.insert(KeyRef::Core(k).path());
        }
        for p in delta.ext.keys() {
            keys.insert(KeyRef::Ext(p.clone()).path());
        }
        for k in &delta.removed {
            keys.insert(k.path());
        }
        if !keys.is_empty() {
            out.insert(format!("profile:{id}"), keys.into_iter().collect());
        }
    }
    // Profile-level pending work with no key paths (renames, creations and deletions) still
    // makes the target dirty: content edits on that profile must be refused as save-pending.
    for id in snapshot
        .deltas
        .renamed
        .keys()
        .chain(snapshot.deltas.created.keys())
        .chain(snapshot.deltas.deleted.iter())
    {
        out.entry(format!("profile:{id}")).or_default();
    }
    out
}

/// The own values of a `GetLayer` target (file ⊕ delta with pending removals applied), or
/// `defaults`, `preset`, `row:<id>`, `ext-defaults:<ext-id>`.
pub fn layer_values(
    snapshot: &ProfileSnapshot,
    target: &str,
) -> Result<BTreeMap<String, Value>, ControlRefusal> {
    let mut out = BTreeMap::new();
    if target == "global" {
        for (k, v) in snapshot.base.user.file.iter() {
            if !snapshot.deltas.base.removed.contains(&KeyRef::Core(k)) {
                out.insert(KeyRef::Core(k).path(), v.clone());
            }
        }
        for (p, v) in &snapshot.base.user.ext {
            if !snapshot
                .deltas
                .base
                .removed
                .contains(&KeyRef::Ext(p.clone()))
            {
                out.insert(KeyRef::Ext(p.clone()).path(), v.clone());
            }
        }
        for (k, v) in snapshot.deltas.base.core.iter() {
            out.insert(KeyRef::Core(k).path(), v.clone());
        }
        for (p, v) in &snapshot.deltas.base.ext {
            out.insert(KeyRef::Ext(p.clone()).path(), v.clone());
        }
        return Ok(out);
    }
    if let Some(id) = target.strip_prefix("profile:") {
        if snapshot.deltas.deleted.contains(id) {
            return Err(ControlRefusal::NotFound);
        }
        let pid = snapshot.set.id_of(id).ok_or(ControlRefusal::NotFound)?;
        let p = snapshot.set.get(pid).ok_or(ControlRefusal::NotFound)?;
        let delta = snapshot.deltas.profiles.get(id);
        let removed = delta.map(|d| &d.removed);
        for (k, v) in p.values.iter() {
            if !removed.is_some_and(|r| r.contains(&KeyRef::Core(k))) {
                out.insert(KeyRef::Core(k).path(), v.clone());
            }
        }
        for (path, v) in &p.ext {
            if !removed.is_some_and(|r| r.contains(&KeyRef::Ext(path.clone()))) {
                out.insert(KeyRef::Ext(path.clone()).path(), v.clone());
            }
        }
        if let Some(d) = delta {
            for (k, v) in d.core.iter() {
                out.insert(KeyRef::Core(k).path(), v.clone());
            }
            for (p, v) in &d.ext {
                out.insert(KeyRef::Ext(p.clone()).path(), v.clone());
            }
        }
        return Ok(out);
    }
    if target == "defaults" {
        for (i, d) in SETTINGS.iter().enumerate() {
            if let Some(k) = KeyId::from_index(i) {
                out.insert(d.path(), get_value(&Settings::default(), k));
            }
        }
        return Ok(out);
    }
    if target == "preset" {
        // L1 carries preset-implied defaults; no core key rows are owned by the preset alone
        // beyond `base.defaults` (L0), so the own-values map is empty.
        return Ok(out);
    }
    if let Some(id) = target.strip_prefix("row:") {
        let pid = snapshot.set.id_of(id).ok_or(ControlRefusal::NotFound)?;
        let p = snapshot.set.get(pid).ok_or(ControlRefusal::NotFound)?;
        for (k, v) in p.values.iter() {
            out.insert(KeyRef::Core(k).path(), v.clone());
        }
        for (path, v) in &p.ext {
            out.insert(KeyRef::Ext(path.clone()).path(), v.clone());
        }
        return Ok(out);
    }
    if let Some(ext) = target.strip_prefix("ext-defaults:") {
        if !snapshot.base.ext_schema.installed(ext) {
            return Err(ControlRefusal::NotFound);
        }
        let prefix = format!("ext.{ext}.");
        for (path, v) in &snapshot.base.ext_defaults {
            if path.starts_with(&prefix) {
                out.insert(path.clone(), v.clone());
            }
        }
        return Ok(out);
    }
    Err(ControlRefusal::Parse)
}

/// The effective (display) settings of the user base plus defaults and extension defaults,
/// with no focused application: a shortcut for values read by Control1 outside a focus context.
pub fn effective_without_focus(snapshot: &ProfileSnapshot) -> crate::profiles::Effective {
    snapshot.resolve_for(&crate::profiles::FocusFacts::default())
}

/// Convert a `LayerRef` into the Control1 `(layer, source_id)` pair.
pub fn layer_name(snapshot: &ProfileSnapshot, layer: &LayerRef) -> (String, String) {
    match layer {
        LayerRef::Default => ("default".to_owned(), String::new()),
        LayerRef::Preset => ("preset".to_owned(), String::new()),
        LayerRef::ExtDefault(id) => ("ext-default".to_owned(), id.to_string()),
        LayerRef::ThirdParty(pid) => {
            let id = snapshot
                .set
                .get(*pid)
                .map(|p| p.id.clone())
                .unwrap_or_default();
            ("third-party".to_owned(), id)
        }
        LayerRef::FirstParty(pid) => {
            let id = snapshot
                .set
                .get(*pid)
                .map(|p| p.id.clone())
                .unwrap_or_default();
            ("first-party".to_owned(), id)
        }
        LayerRef::UserBase => ("user-base".to_owned(), String::new()),
        LayerRef::User(pid) => {
            let id = snapshot
                .set
                .get(*pid)
                .map(|p| p.id.clone())
                .unwrap_or_default();
            ("profile".to_owned(), id)
        }
    }
}

/// Preview of a pending save for tests and `Save` integration: plan and complete all steps.
pub fn complete_all(
    snapshot: &ProfileSnapshot,
    disk: &DiskView,
) -> Result<ProfileSnapshot, SaveRefusal> {
    let plan: SavePlan = snapshot.plan_save(disk)?;
    Ok(snapshot.complete(&plan, plan.steps.len()))
}

/// Helper for tests and S-4: the text a single write step carries (empty for a deletion).
pub fn write_step_text(step: &WriteStep) -> Option<&str> {
    (!step.delete).then_some(step.text.as_str())
}

/// Helper for tests: whether a save plan contains a deletion of `id`.
pub fn plan_deletes(plan: &SavePlan, id: &str) -> bool {
    plan.steps
        .iter()
        .any(|s| s.delete && s.file == FileId::Profile(id.to_owned()))
}

/// The `Produced` names of a profile trigger's kinds for `matrix_allows` tests.
pub fn trigger_kind_matrix(spec: &TriggerSpec, scope: KeyScope) -> bool {
    let kind = match spec.kind {
        TriggerSpecKind::App => TriggerKind::App,
        TriggerSpecKind::Window { .. } => TriggerKind::Window,
        TriggerSpecKind::Context(_) => TriggerKind::Context,
        TriggerSpecKind::Site { .. } => TriggerKind::Site,
    };
    matrix_allows(kind, scope)
}

/// Re-export for callers that build layer deltas in tests.
pub fn empty_delta() -> LayerDelta {
    LayerDelta::default()
}

/// Construct a new profile file from a snapshot's pending create (for S-3/S-4 tests).
pub fn created_profile_text(profile: &Profile) -> String {
    crate::save::render_profile(profile, &[])
}

/// Add keys to a layer delta; used by S-3/S-4 tests and shared helpers.
pub fn set_delta(
    snapshot: &ProfileSnapshot,
    target: &ControlTarget,
    key: &KeyRef,
    value: Value,
) -> Result<ProfileSnapshot, ControlRefusal> {
    plan_control_set(snapshot, target, key, value)
}

/// Remove a pending profile rename (internal helper for tests).
pub fn clear_rename(snapshot: &ProfileSnapshot, id: &str) -> ProfileSnapshot {
    let mut s = snapshot.bumped();
    let mut d = (*snapshot.deltas).clone();
    d.renamed.remove(id);
    d.renamed_from.remove(id);
    s.deltas = std::sync::Arc::new(d);
    s
}

/// Validate a layer target name without reading values (used by the daemon before dispatch).
pub fn is_valid_layer_target(target: &str) -> bool {
    target == "global"
        || target == "defaults"
        || target == "preset"
        || target
            .strip_prefix("profile:")
            .is_some_and(|s| !s.is_empty() && s.len() <= 160)
        || target
            .strip_prefix("row:")
            .is_some_and(|s| !s.is_empty() && s.len() <= 160)
        || target
            .strip_prefix("ext-defaults:")
            .is_some_and(|s| !s.is_empty() && s.len() <= 160)
}

// Make sure the helpers above stay used in library builds without dead-code warnings.
#[allow(dead_code)]
/// Command names the user's `[keymap.<context>]` tables bind (anything but `none`), for
/// `Commands.List`'s `overridden` flag. Unparseable text yields an empty set.
pub fn user_keymap_commands(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Ok(doc) = text.parse::<DocumentMut>() else {
        return out;
    };
    let Some(km) = doc.get("keymap").and_then(Item::as_table_like) else {
        return out;
    };
    for (ctx, v) in km.iter() {
        if ContextName::parse(ctx).is_none() {
            continue;
        }
        let Some(table) = v.as_table_like() else {
            continue;
        };
        for (_, cmd) in table.iter() {
            if let Some(c) = cmd.as_str() {
                let c = c.trim();
                if !c.is_empty() && c != "none" {
                    out.insert(c.to_owned());
                }
            }
        }
    }
    out
}

fn _keep_glob(_: Option<Glob>, _: Option<ExtSchema>) {}
