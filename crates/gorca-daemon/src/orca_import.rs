// SPDX-License-Identifier: GPL-3.0-or-later
//! Read-only Orca settings import (ADR-0012 §2.8, slice 0.9d2).
//!
//! Orca 48.1 stores its settings in `~/.local/share/orca/user-settings.conf` as JSON
//! (`orca/backends/json_backend.py`), not GKeyFile as the first ADR draft assumed. The importer
//! opens the file read-only under a 1 MiB cap, merges the active profile over `general`, maps
//! the supported speech/echo/keyboard fields into `gorca.toml` (clamping values and reporting
//! skipped keys), and only writes after `--yes`: it takes the normal settings lock, keeps an
//! explicit `gorca.toml.bak-import-<date>` backup, validates the result with `gorca-config`,
//! replaces the config atomically and records `imported_from = "orca"` in `onboarding.toml`.
//! Missing, unreadable, oversized or malformed files fail closed with no changes.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::io::Read as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use gorca_config::{KeyId, Overlay, Presets, SettingsPatch, Severity};
use gorca_i18n::{Arg, Lang, MsgId, t_in, tf_in};
use serde_json::{Map, Value};
use toml_edit::{DocumentMut, Item, Table, Value as TomlValue};

use crate::input_file::{lock_settings, replace_atomic};

/// Hard cap on the Orca settings file read into memory.
pub const MAX_ORCA_BYTES: usize = 1024 * 1024;

/// `gorca import-orca [--dry-run] [--yes]`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ImportOrcaCmd {
    pub dry_run: bool,
    pub yes: bool,
}

/// Input and output paths for the import (private-session tests construct their own).
#[derive(Clone, Debug)]
pub struct ImportPaths {
    pub orca: PathBuf,
    pub config: PathBuf,
    pub onboarding: PathBuf,
}

impl ImportPaths {
    /// Resolve the default XDG paths from an environment closure (main passes the process
    /// environment; private-session tests construct `ImportPaths` directly).
    #[must_use]
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> Self {
        let var = |k: &str| get(k).filter(|v| !v.is_empty());
        let home = var("HOME").map(PathBuf::from);
        let config_dir = var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".config")))
            .unwrap_or_else(|| PathBuf::from(".config"))
            .join("gorca");
        let data_dir = var("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".local/share")))
            .unwrap_or_else(|| PathBuf::from(".local/share"));
        Self {
            orca: data_dir.join("orca/user-settings.conf"),
            config: config_dir.join("gorca.toml"),
            onboarding: config_dir.join("onboarding.toml"),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum TValue {
    Bool(bool),
    Int(i64),
    Str(String),
    StrList(Vec<String>),
}

impl TValue {
    fn toml(&self) -> TomlValue {
        match self {
            Self::Bool(b) => TomlValue::from(*b),
            Self::Int(n) => TomlValue::from(*n),
            Self::Str(s) => TomlValue::from(s.as_str()),
            Self::StrList(list) => {
                let mut arr = toml_edit::Array::new();
                for s in list {
                    arr.push(s.as_str());
                }
                TomlValue::Array(arr)
            }
        }
    }

    fn display(&self) -> String {
        match self {
            Self::Bool(b) => b.to_string(),
            Self::Int(n) => n.to_string(),
            Self::Str(s) => format!("\"{s}\""),
            Self::StrList(list) => {
                let vals = list
                    .iter()
                    .map(|s| format!("\"{s}\""))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("[{vals}]")
            }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Change {
    target: &'static str,
    source: String,
    value: TValue,
    clamped_from: Option<String>,
    overwrite: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Skip {
    source: String,
    reason: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Plan {
    changes: Vec<Change>,
    skips: Vec<Skip>,
}

impl Plan {
    fn clamped_count(&self) -> usize {
        let mut seen = BTreeSet::new();
        for c in &self.changes {
            if let Some(from) = &c.clamped_from {
                seen.insert((c.source.as_str(), from.as_str()));
            }
        }
        seen.len()
    }
}

#[derive(Debug)]
enum ImportError {
    Missing(PathBuf),
    TooLarge(PathBuf),
    Unreadable(PathBuf, String),
    Malformed(PathBuf, String),
    ConfigNewer,
    ConfigInvalid,
    ConfigWrite(String),
    Backup(String),
    ConflictingFlags,
}

fn env_lang(get: &impl Fn(&str) -> Option<String>) -> Lang {
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Some(v) = get(var)
            && !v.trim().is_empty()
        {
            return Lang::from_code(&v);
        }
    }
    Lang::En
}

fn error_text(lang: Lang, err: &ImportError) -> String {
    match err {
        ImportError::Missing(path) => tf_in(
            lang,
            MsgId::ImportOrcaMissing,
            &[("path", Arg::Str(&path.display().to_string()))],
        ),
        ImportError::TooLarge(path) => tf_in(
            lang,
            MsgId::ImportOrcaTooLarge,
            &[("path", Arg::Str(&path.display().to_string()))],
        ),
        ImportError::Unreadable(path, reason) => {
            let s = format!("{}: {reason}", path.display());
            tf_in(lang, MsgId::ImportOrcaUnreadable, &[("path", Arg::Str(&s))])
        }
        ImportError::Malformed(path, reason) => {
            let s = format!("{}: {reason}", path.display());
            tf_in(lang, MsgId::ImportOrcaMalformed, &[("path", Arg::Str(&s))])
        }
        ImportError::ConfigNewer => t_in(lang, MsgId::ImportOrcaConfigNewer).to_owned(),
        ImportError::ConfigInvalid => t_in(lang, MsgId::ImportOrcaConfigInvalid).to_owned(),
        ImportError::ConfigWrite(reason) => tf_in(
            lang,
            MsgId::ImportOrcaConfigFailed,
            &[("reason", Arg::Str(reason))],
        ),
        ImportError::Backup(reason) => tf_in(
            lang,
            MsgId::ImportOrcaBackupFailed,
            &[("reason", Arg::Str(reason))],
        ),
        ImportError::ConflictingFlags => t_in(lang, MsgId::ImportOrcaConflictingFlags).to_owned(),
    }
}

fn read_orca(path: &Path) -> Result<Value, ImportError> {
    let meta = std::fs::metadata(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ImportError::Missing(path.to_owned())
        } else {
            ImportError::Unreadable(path.to_owned(), e.to_string())
        }
    })?;
    if meta.len() > u64::try_from(MAX_ORCA_BYTES).unwrap_or(u64::MAX) {
        return Err(ImportError::TooLarge(path.to_owned()));
    }
    let file = std::fs::File::open(path)
        .map_err(|e| ImportError::Unreadable(path.to_owned(), e.to_string()))?;
    let mut bytes = Vec::new();
    file.take(u64::try_from(MAX_ORCA_BYTES).unwrap_or(u64::MAX) + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| ImportError::Unreadable(path.to_owned(), e.to_string()))?;
    if bytes.len() > MAX_ORCA_BYTES {
        return Err(ImportError::TooLarge(path.to_owned()));
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|e| ImportError::Malformed(path.to_owned(), e.to_string()))?;
    serde_json::from_str(text).map_err(|e| ImportError::Malformed(path.to_owned(), e.to_string()))
}

fn json_int(v: &Value) -> Option<i64> {
    if let Some(n) = v.as_i64() {
        return Some(n);
    }
    let f = v.as_f64()?;
    // Orca fields are small integers; accept only exactly representable integral floats.
    if !f.is_finite() || f.fract() != 0.0 || f.abs() > 9_007_199_254_740_992.0 {
        return None;
    }
    format!("{f:.0}").parse::<i64>().ok()
}

fn scaled_i64(x: f64, lo: f64, hi: f64, scale: f64) -> i64 {
    let v = (x.clamp(lo, hi) * scale).round().clamp(0.0, 100.0);
    format!("{v:.0}").parse::<i64>().unwrap_or(0)
}

fn was_clamped(x: f64, lo: f64, hi: f64) -> bool {
    !(lo..=hi).contains(&x)
}

fn member<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    map.get(key)
}

fn push_change(
    changes: &mut Vec<Change>,
    patch: &SettingsPatch,
    target: &'static str,
    source: impl Into<String>,
    value: TValue,
    clamped_from: Option<String>,
) {
    let overwrite = KeyId::parse(target).is_some_and(|id| patch.contains(id));
    changes.push(Change {
        target,
        source: source.into(),
        value,
        clamped_from,
        overwrite,
    });
}

fn map_voices(
    eff: &Map<String, Value>,
    patch: &SettingsPatch,
    changes: &mut Vec<Change>,
    skips: &mut Vec<Skip>,
    consumed: &mut BTreeSet<String>,
) {
    let Some(voices) = eff.get("voices").and_then(Value::as_object) else {
        return;
    };
    consumed.insert("voices".to_owned());
    let Some(default_voice) = voices.get("default").and_then(Value::as_object) else {
        if voices.contains_key("default") {
            skips.push(Skip {
                source: "voices.default".to_owned(),
                reason: "unsupported type",
            });
        }
        return;
    };
    let mut vcons: BTreeSet<String> = BTreeSet::new();
    // rate: Orca ACSS percent (0..100) -> speech.rate.
    if let Some(raw) = default_voice.get("rate") {
        vcons.insert("rate".to_owned());
        if let Some(x) = raw.as_f64().filter(|f| f.is_finite()) {
            let value = scaled_i64(x, 0.0, 100.0, 1.0);
            let from = was_clamped(x, 0.0, 100.0).then(|| raw.to_string());
            push_change(
                changes,
                patch,
                "speech.rate",
                "voices.default.rate",
                TValue::Int(value),
                from,
            );
        } else {
            skips.push(Skip {
                source: "voices.default.rate".to_owned(),
                reason: "unsupported type",
            });
        }
    }
    // average-pitch: Orca ACSS 0..10 -> gorca pitch 0..100.
    if let Some(raw) = default_voice.get("average-pitch") {
        vcons.insert("average-pitch".to_owned());
        if let Some(x) = raw.as_f64().filter(|f| f.is_finite()) {
            let value = scaled_i64(x, 0.0, 10.0, 10.0);
            let from = was_clamped(x, 0.0, 10.0).then(|| raw.to_string());
            push_change(
                changes,
                patch,
                "speech.pitch",
                "voices.default.average-pitch",
                TValue::Int(value),
                from,
            );
        } else {
            skips.push(Skip {
                source: "voices.default.average-pitch".to_owned(),
                reason: "unsupported type",
            });
        }
    }
    // gain: Orca ACSS 0..10 -> gorca volume 0..100.
    if let Some(raw) = default_voice.get("gain") {
        vcons.insert("gain".to_owned());
        if let Some(x) = raw.as_f64().filter(|f| f.is_finite()) {
            let value = scaled_i64(x, 0.0, 10.0, 10.0);
            let from = was_clamped(x, 0.0, 10.0).then(|| raw.to_string());
            push_change(
                changes,
                patch,
                "speech.volume",
                "voices.default.gain",
                TValue::Int(value),
                from,
            );
        } else {
            skips.push(Skip {
                source: "voices.default.gain".to_owned(),
                reason: "unsupported type",
            });
        }
    }
    // voice family name -> speech.voice.
    if let Some(family) = default_voice.get("family") {
        vcons.insert("family".to_owned());
        let name = family
            .as_str()
            .or_else(|| family.get("name").and_then(Value::as_str))
            .unwrap_or("")
            .trim();
        if name.is_empty() {
            skips.push(Skip {
                source: "voices.default.family".to_owned(),
                reason: "no voice name",
            });
        } else {
            push_change(
                changes,
                patch,
                "speech.voice",
                "voices.default.family.name",
                TValue::Str(name.to_owned()),
                None,
            );
        }
    }
    for k in default_voice.keys() {
        if !vcons.contains(k) {
            skips.push(Skip {
                source: format!("voices.default.{k}"),
                reason: "unsupported",
            });
        }
    }
    for k in voices.keys() {
        if k != "default" {
            skips.push(Skip {
                source: format!("voices.{k}"),
                reason: "only the default voice is imported",
            });
        }
    }
}

fn build_plan(root: &Value, patch: &SettingsPatch) -> Result<Plan, ImportError> {
    let malformed = |reason: &str| {
        ImportError::Malformed(PathBuf::from("user-settings.conf"), reason.to_owned())
    };
    let root_obj = root
        .as_object()
        .ok_or_else(|| malformed("root is not an object"))?;
    let general = root_obj
        .get("general")
        .and_then(Value::as_object)
        .ok_or_else(|| malformed("missing `general` object"))?;
    let mut eff: Map<String, Value> = general.clone();
    let profiles = root_obj.get("profiles").and_then(Value::as_object);
    let profile_name = general
        .get("startingProfile")
        .and_then(Value::as_array)
        .and_then(|a| a.get(1))
        .and_then(Value::as_str)
        .unwrap_or("default")
        .to_owned();
    if let Some(profile) = profiles
        .and_then(|p| p.get(&profile_name))
        .and_then(Value::as_object)
    {
        for (k, v) in profile {
            if k != "startingProfile" && k != "activeProfile" {
                eff.insert(k.clone(), v.clone());
            }
        }
    }

    let mut changes = Vec::new();
    let mut skips = Vec::new();
    let mut consumed: BTreeSet<String> = BTreeSet::new();

    map_voices(&eff, patch, &mut changes, &mut skips, &mut consumed);

    // verbalizePunctuationStyle: Orca 0 all, 1 most, 2 some, 3 none.
    if let Some(raw) = member(&eff, "verbalizePunctuationStyle") {
        consumed.insert("verbalizePunctuationStyle".to_owned());
        if let Some(style) = json_int(raw) {
            let clamped = style.clamp(0, 3);
            let name = match clamped {
                0 => "all",
                1 => "most",
                2 => "some",
                _ => "none",
            };
            let from = (clamped != style).then(|| raw.to_string());
            push_change(
                &mut changes,
                patch,
                "speech.punctuation",
                "general.verbalizePunctuationStyle",
                TValue::Str(name.to_owned()),
                from,
            );
        } else {
            skips.push(Skip {
                source: "general.verbalizePunctuationStyle".to_owned(),
                reason: "unsupported type",
            });
        }
    }

    // capitalizationStyle: none / spell / icon.
    if let Some(raw) = member(&eff, "capitalizationStyle") {
        consumed.insert("capitalizationStyle".to_owned());
        match raw.as_str().map(str::to_ascii_lowercase).as_deref() {
            Some("none") => push_change(
                &mut changes,
                patch,
                "speech.caps",
                "general.capitalizationStyle",
                TValue::StrList(Vec::new()),
                None,
            ),
            Some("spell") => push_change(
                &mut changes,
                patch,
                "speech.caps",
                "general.capitalizationStyle",
                TValue::StrList(vec!["word".to_owned()]),
                None,
            ),
            Some("icon") => push_change(
                &mut changes,
                patch,
                "speech.caps",
                "general.capitalizationStyle",
                TValue::StrList(vec!["sound".to_owned()]),
                None,
            ),
            Some(other) => skips.push(Skip {
                source: format!("general.capitalizationStyle={other}"),
                reason: "unsupported value",
            }),
            None => skips.push(Skip {
                source: "general.capitalizationStyle".to_owned(),
                reason: "unsupported type",
            }),
        }
    }

    // Key echo switches.
    for (orca_key, target) in [
        ("enableEchoByCharacter", "echo.typed_characters"),
        ("enableEchoByWord", "echo.typed_words"),
        ("enableKeyEcho", "echo.command_keys"),
    ] {
        if let Some(raw) = member(&eff, orca_key) {
            consumed.insert(orca_key.to_owned());
            if let Some(b) = raw.as_bool() {
                push_change(
                    &mut changes,
                    patch,
                    target,
                    format!("general.{orca_key}"),
                    TValue::Bool(b),
                    None,
                );
            } else {
                skips.push(Skip {
                    source: format!("general.{orca_key}"),
                    reason: "unsupported type",
                });
            }
        }
    }

    // keyboardLayout: 1 desktop, 2 laptop -> orca keymap preset + layout.
    if let Some(raw) = member(&eff, "keyboardLayout") {
        consumed.insert("keyboardLayout".to_owned());
        if let Some(layout) = json_int(raw) {
            let clamped = layout.clamp(1, 2);
            let (preset, layout_name) = if clamped == 1 {
                ("orca", "desktop")
            } else {
                ("orca", "laptop")
            };
            let from = (clamped != layout).then(|| raw.to_string());
            push_change(
                &mut changes,
                patch,
                "keyboard.preset",
                "general.keyboardLayout",
                TValue::Str(preset.to_owned()),
                from.clone(),
            );
            push_change(
                &mut changes,
                patch,
                "keyboard.layout",
                "general.keyboardLayout",
                TValue::Str(layout_name.to_owned()),
                from,
            );
        } else {
            skips.push(Skip {
                source: "general.keyboardLayout".to_owned(),
                reason: "unsupported type",
            });
        }
    }

    // Every other effective key (including Orca keybindings/modifier keys) is skipped.
    for k in eff.keys() {
        if !consumed.contains(k) {
            skips.push(Skip {
                source: format!("general.{k}"),
                reason: "unsupported",
            });
        }
    }
    for top in ["keybindings", "pronunciations"] {
        if root_obj.get(top).is_some() {
            skips.push(Skip {
                source: top.to_owned(),
                reason: "not imported",
            });
        }
    }
    Ok(Plan { changes, skips })
}

fn set_doc_key(doc: &mut DocumentMut, target: &str, value: TomlValue) -> bool {
    let Some((section, key)) = target.split_once('.') else {
        return false;
    };
    if !doc.get(section).is_some_and(Item::is_table) {
        doc[section] = Item::Table(Table::new());
    }
    let Some(table) = doc.get_mut(section).and_then(Item::as_table_mut) else {
        return false;
    };
    let mut new = value;
    if let Some(old) = table.get(key).and_then(Item::as_value) {
        *new.decor_mut() = old.decor().clone();
    }
    table[key] = Item::Value(new);
    true
}

fn render_config(original: Option<&str>, plan: &Plan) -> Result<String, ImportError> {
    let original_text = original.unwrap_or("");
    let saved = gorca_config::save(original_text, &Overlay::default()).map_err(|e| match e {
        gorca_config::SaveError::NewerSchema(_) => ImportError::ConfigNewer,
        gorca_config::SaveError::Syntax(_) | gorca_config::SaveError::InputProfileShape => {
            ImportError::ConfigInvalid
        }
    })?;
    let mut doc: DocumentMut = saved.text.parse().map_err(|_| ImportError::ConfigInvalid)?;
    for change in &plan.changes {
        if !set_doc_key(&mut doc, change.target, change.value.toml()) {
            return Err(ImportError::ConfigInvalid);
        }
    }
    let text = doc.to_string();
    let check = gorca_config::load(Some(&text), &Presets::builtin());
    if check.newer_schema || !check.file_ok {
        return Err(ImportError::ConfigInvalid);
    }
    if check.diags.iter().any(|d| d.severity == Severity::Error) {
        return Err(ImportError::ConfigInvalid);
    }
    Ok(text)
}

fn utc_date_ymd() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    // Howard Hinnant's civil_from_days (UTC).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

fn backup_config(config: &Path, bytes: &[u8]) -> Result<PathBuf, ImportError> {
    let date = utc_date_ymd();
    for n in 0..100u32 {
        let name = if n == 0 {
            format!("gorca.toml.bak-import-{date}")
        } else {
            format!("gorca.toml.bak-import-{date}.{n}")
        };
        let path = config.with_file_name(name);
        let mut f = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits().cast_signed())
            .open(&path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(ImportError::Backup(e.to_string())),
        };
        if let Err(e) = (|| -> std::io::Result<()> {
            use std::io::Write as _;
            f.write_all(bytes)?;
            f.sync_all()
        })() {
            let _ = std::fs::remove_file(&path);
            return Err(ImportError::Backup(e.to_string()));
        }
        return Ok(path);
    }
    Err(ImportError::Backup("too many import backups".to_owned()))
}

fn read_config(path: &Path) -> Result<Option<String>, ImportError> {
    match std::fs::read(path) {
        Ok(bytes) => String::from_utf8(bytes)
            .map(Some)
            .map_err(|e| ImportError::ConfigWrite(e.to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(ImportError::ConfigWrite(e.to_string())),
    }
}

fn loaded_patch(original: Option<&str>) -> Result<SettingsPatch, ImportError> {
    let loaded = gorca_config::load(original, &Presets::builtin());
    if loaded.newer_schema {
        return Err(ImportError::ConfigNewer);
    }
    if !loaded.file_ok {
        return Err(ImportError::ConfigInvalid);
    }
    Ok(loaded.patch)
}

fn lang_for(original: Option<&str>, get: &impl Fn(&str) -> Option<String>) -> Lang {
    let loaded = gorca_config::load(original, &Presets::builtin());
    let code = gorca_config::resolve_language(&loaded.settings.speech.language, get);
    Lang::from_code(&code)
}

/// Execute `gorca import-orca [--dry-run] [--yes]`, returning stdout, stderr and success.
#[must_use]
pub fn run_import_cmd(
    cmd: ImportOrcaCmd,
    paths: &ImportPaths,
    get_env: &impl Fn(&str) -> Option<String>,
) -> (String, String, bool) {
    if cmd.dry_run && cmd.yes {
        let lang = env_lang(get_env);
        return (
            String::new(),
            format!(
                "gorca: {}\n",
                error_text(lang, &ImportError::ConflictingFlags)
            ),
            false,
        );
    }
    let apply = cmd.yes;
    // Apply holds the settings lock; preview reads without it.
    let _lock = if apply {
        match lock_settings(&paths.config) {
            Ok(lock) => Some(lock),
            Err(e) => {
                let lang = env_lang(get_env);
                return (
                    String::new(),
                    format!(
                        "gorca: {}\n",
                        error_text(lang, &ImportError::ConfigWrite(e.to_string()))
                    ),
                    false,
                );
            }
        }
    } else {
        None
    };

    let original = match read_config(&paths.config) {
        Ok(o) => o,
        Err(e) => {
            let lang = env_lang(get_env);
            return (
                String::new(),
                format!("gorca: {}\n", error_text(lang, &e)),
                false,
            );
        }
    };
    let lang = lang_for(original.as_deref(), get_env);
    let fail = |err: ImportError| -> (String, String, bool) {
        (
            String::new(),
            format!("gorca: {}\n", error_text(lang, &err)),
            false,
        )
    };
    let patch = match loaded_patch(original.as_deref()) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    let root = match read_orca(&paths.orca) {
        Ok(v) => v,
        Err(e) => return fail(e),
    };
    let plan = match build_plan(&root, &patch) {
        Ok(p) => p,
        Err(ImportError::Malformed(_, reason)) => {
            return fail(ImportError::Malformed(paths.orca.clone(), reason));
        }
        Err(e) => return fail(e),
    };
    let rendered = match render_config(original.as_deref(), &plan) {
        Ok(t) => t,
        Err(e) => return fail(e),
    };

    let mut out = String::new();
    let _ = writeln!(out, "source = {}", paths.orca.display());
    let _ = writeln!(
        out,
        "mode = {}",
        if apply {
            "apply"
        } else if cmd.dry_run {
            "dry-run"
        } else {
            "preview"
        }
    );
    for change in &plan.changes {
        let mut detail = vec![format!("source: {}", change.source)];
        if let Some(from) = &change.clamped_from {
            detail.push(format!("clamped from {from}"));
        }
        if change.overwrite {
            detail.push("overwrite".to_owned());
        }
        let _ = writeln!(
            out,
            "import {} = {} ({})",
            change.target,
            change.value.display(),
            detail.join("; ")
        );
    }
    for skip in &plan.skips {
        let _ = writeln!(out, "skip {} ({})", skip.source, skip.reason);
    }
    let _ = writeln!(out, "imported = {}", plan.changes.len());
    let _ = writeln!(out, "skipped = {}", plan.skips.len());
    let _ = writeln!(out, "clamped = {}", plan.clamped_count());

    if !apply {
        if !cmd.dry_run {
            let _ = writeln!(out, "note = {}", t_in(lang, MsgId::ImportOrcaPreview));
        }
        let _ = writeln!(
            out,
            "summary = {}",
            tf_in(
                lang,
                MsgId::ImportOrcaSummaryPreview,
                &[
                    (
                        "imported",
                        Arg::Num(i64::try_from(plan.changes.len()).unwrap_or(i64::MAX))
                    ),
                    (
                        "skipped",
                        Arg::Num(i64::try_from(plan.skips.len()).unwrap_or(i64::MAX))
                    ),
                    (
                        "clamped",
                        Arg::Num(i64::try_from(plan.clamped_count()).unwrap_or(i64::MAX))
                    ),
                ]
            )
        );
        return (out, String::new(), true);
    }

    // Apply: explicit backup, then atomic config replace, then onboarding marker.
    if let Some(bytes) = original.as_deref().map(str::as_bytes) {
        match backup_config(&paths.config, bytes) {
            Ok(path) => {
                let _ = writeln!(out, "backup = {}", path.display());
            }
            Err(e) => return fail(e),
        }
    }
    if let Err(e) = replace_atomic(&paths.config, rendered.as_bytes()) {
        return fail(ImportError::ConfigWrite(e.to_string()));
    }
    let date = utc_date_ymd();
    let existing_onboarding = std::fs::read_to_string(&paths.onboarding).ok();
    let onboarding_text =
        gorca_core::onboarding::Onboarding::with_import(existing_onboarding.as_deref(), &date);
    if let Err(e) = replace_atomic(&paths.onboarding, onboarding_text.as_bytes()) {
        return fail(ImportError::ConfigWrite(e.to_string()));
    }
    let _ = writeln!(out, "onboarding = {}", paths.onboarding.display());
    let _ = writeln!(
        out,
        "summary = {}",
        tf_in(
            lang,
            MsgId::ImportOrcaSummary,
            &[
                (
                    "imported",
                    Arg::Num(i64::try_from(plan.changes.len()).unwrap_or(i64::MAX))
                ),
                (
                    "skipped",
                    Arg::Num(i64::try_from(plan.skips.len()).unwrap_or(i64::MAX))
                ),
                (
                    "clamped",
                    Arg::Num(i64::try_from(plan.clamped_count()).unwrap_or(i64::MAX))
                ),
            ]
        )
    );
    (out, String::new(), true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_paths(dir: &Path) -> ImportPaths {
        ImportPaths {
            orca: dir.join("data/orca/user-settings.conf"),
            config: dir.join("config/gorca/gorca.toml"),
            onboarding: dir.join("config/gorca/onboarding.toml"),
        }
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        std::fs::write(path, text).expect("write");
    }

    fn orca_fixture() -> &'static str {
        r#"{
  "general": {
    "startingProfile": ["Default", "custom"],
    "enableEchoByCharacter": true,
    "enableEchoByWord": false,
    "enableKeyEcho": true,
    "enableEchoBySentence": false,
    "capitalizationStyle": "spell",
    "verbalizePunctuationStyle": 0,
    "keyboardLayout": 2,
    "orcaModifierKeys": ["Insert"],
    "speechVerbosityLevel": 1,
    "voices": {
      "default": {
        "rate": 42.0,
        "average-pitch": 7.0,
        "gain": 8.0,
        "family": {"name": "ru+english", "lang": "ru", "dialect": "", "variant": "", "established": true}
      }
    }
  },
  "profiles": {
    "default": {},
    "custom": {
      "verbalizePunctuationStyle": 1,
      "voices": {
        "default": {
          "rate": 55.0,
          "average-pitch": 7.0,
          "gain": 8.0,
          "family": {"name": "ru+english"}
        }
      }
    }
  },
  "keybindings": {"a": "x"},
  "pronunciations": {"x": "y"}
}"#
    }

    #[test]
    fn dry_run_reports_mapping_and_never_writes() {
        let tmp = tempfile::tempdir().expect("tmp");
        let paths = fixture_paths(tmp.path());
        let orca = orca_fixture();
        write(&paths.orca, orca);
        let before = orca.as_bytes().to_vec();
        let (out, err, ok) = run_import_cmd(
            ImportOrcaCmd {
                dry_run: true,
                yes: false,
            },
            &paths,
            &|_| None,
        );
        assert!(ok, "{out}{err}");
        assert!(out.contains("mode = dry-run"));
        assert!(out.contains("import speech.rate = 55"));
        assert!(out.contains("import speech.pitch = 70"));
        assert!(out.contains("import speech.volume = 80"));
        assert!(out.contains("import speech.voice = \"ru+english\""));
        assert!(out.contains("import speech.punctuation = \"most\""));
        assert!(out.contains("import speech.caps = [\"word\"]"));
        assert!(out.contains("import echo.typed_characters = true"));
        assert!(out.contains("import echo.typed_words = false"));
        assert!(out.contains("import echo.command_keys = true"));
        assert!(out.contains("import keyboard.preset = \"orca\""));
        assert!(out.contains("import keyboard.layout = \"laptop\""));
        // Orca modifier keys and unsupported keys are reported, not imported.
        assert!(out.contains("skip general.orcaModifierKeys"));
        assert!(out.contains("skip keybindings"));
        assert!(out.contains("imported = 11"));
        assert!(out.contains("clamped = 0"));
        // No config, backup or onboarding writes in dry-run; Orca file untouched.
        assert!(!paths.config.exists());
        assert!(!paths.onboarding.exists());
        assert_eq!(std::fs::read(&paths.orca).expect("read"), before);
        let files: Vec<_> = std::fs::read_dir(paths.config.parent().unwrap())
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(files.is_empty(), "{files:?}");
    }

    #[test]
    fn yes_applies_with_backup_onboarding_and_clamps() {
        let tmp = tempfile::tempdir().expect("tmp");
        let paths = fixture_paths(tmp.path());
        let original = "# keep me\nschema = 12\n[speech]\nlanguage = \"ru\"\nrate = 10\n";
        write(&paths.config, original);
        let mut fixture: Value = serde_json::from_str(orca_fixture()).expect("json");
        fixture["profiles"]["custom"]["voices"]["default"]["rate"] = Value::from(250.0);
        fixture["profiles"]["custom"]["voices"]["default"]["average-pitch"] = Value::from(-1.0);
        fixture["profiles"]["custom"]["verbalizePunctuationStyle"] = Value::from(9);
        fixture["profiles"]["custom"]["keyboardLayout"] = Value::from(7);
        let orca = serde_json::to_string(&fixture).expect("json");
        write(&paths.orca, &orca);
        let (out, err, ok) = run_import_cmd(
            ImportOrcaCmd {
                dry_run: false,
                yes: true,
            },
            &paths,
            &|_| None,
        );
        assert!(ok, "{out}{err}");
        assert!(out.contains("mode = apply"));
        assert!(out.contains("clamped from 250"));
        assert!(out.contains("clamped from -1"));
        assert!(out.contains("overwrite"));
        assert!(out.contains("backup = "));
        assert!(out.contains("onboarding = "));
        // Localized summary uses the config language (ru).
        assert!(out.contains("Импорт Orca: импортировано 11"));
        assert!(out.contains("clamped = 4"));
        // Backup is the exact previous file and preserves the comment.
        let backup = out
            .lines()
            .find_map(|l| l.strip_prefix("backup = "))
            .expect("backup line");
        assert_eq!(std::fs::read_to_string(backup).expect("backup"), original);
        // Resulting config keeps comments/other fields and has the mapped settings.
        let saved = std::fs::read_to_string(&paths.config).expect("config");
        assert!(saved.contains("# keep me"));
        assert!(saved.contains("language = \"ru\""));
        let loaded = gorca_config::load(Some(&saved), &Presets::builtin());
        assert!(loaded.file_ok);
        assert_eq!(loaded.settings.speech.rate, 100);
        assert_eq!(loaded.settings.speech.pitch, 0);
        assert_eq!(loaded.settings.speech.volume, 80);
        assert_eq!(loaded.settings.speech.voice, "ru+english");
        assert_eq!(
            loaded.settings.speech.punctuation,
            gorca_config::Punct::None
        );
        assert_eq!(
            loaded.settings.speech.caps,
            gorca_config::Caps {
                pitch: false,
                sound: false,
                word: true
            }
        );
        assert!(loaded.settings.echo.typed_characters);
        assert!(!loaded.settings.echo.typed_words);
        assert!(loaded.settings.echo.command_keys);
        assert_eq!(loaded.settings.keyboard.preset, gorca_config::Preset::Orca);
        assert_eq!(
            loaded.settings.keyboard.layout,
            gorca_config::Layout::Laptop
        );
        // Onboarding records the import without changing the settings schema.
        let onboarding = std::fs::read_to_string(&paths.onboarding).expect("onboarding");
        assert!(onboarding.contains("imported_from = \"orca\""));
        let (parsed, diags) = gorca_core::onboarding::Onboarding::parse(Some(&onboarding));
        assert!(diags.is_empty(), "{diags:?}");
        assert_eq!(
            parsed.state,
            gorca_core::onboarding::OnboardingState::NotStarted
        );
        // Orca file is never modified.
        assert_eq!(std::fs::read_to_string(&paths.orca).expect("orca"), orca);
    }

    #[test]
    fn preview_without_yes_reports_note_and_writes_nothing() {
        let tmp = tempfile::tempdir().expect("tmp");
        let paths = fixture_paths(tmp.path());
        write(&paths.orca, orca_fixture());
        let (out, err, ok) = run_import_cmd(ImportOrcaCmd::default(), &paths, &|_| None);
        assert!(ok, "{out}{err}");
        assert!(out.contains("mode = preview"));
        assert!(out.contains("note = Preview only"));
        assert!(!paths.config.exists());
        assert!(!paths.onboarding.exists());
    }

    #[test]
    fn missing_malformed_and_oversized_fail_closed() {
        let tmp = tempfile::tempdir().expect("tmp");
        let paths = fixture_paths(tmp.path());
        let original = "schema = 12\n[speech]\nrate = 17\n";
        write(&paths.config, original);
        let (out, err, ok) = run_import_cmd(
            ImportOrcaCmd {
                dry_run: true,
                yes: false,
            },
            &paths,
            &|_| None,
        );
        assert!(!ok);
        assert!(out.is_empty());
        assert!(err.contains("Orca settings not found"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&paths.config).expect("cfg"),
            original
        );
        write(&paths.orca, "{broken");
        let (_, err, ok) = run_import_cmd(
            ImportOrcaCmd {
                dry_run: false,
                yes: true,
            },
            &paths,
            &|_| None,
        );
        assert!(!ok);
        assert!(err.contains("not valid"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&paths.config).expect("cfg"),
            original
        );
        assert!(!paths.onboarding.exists());
        write(&paths.orca, &"x".repeat(MAX_ORCA_BYTES + 1));
        let (_, err, ok) = run_import_cmd(
            ImportOrcaCmd {
                dry_run: true,
                yes: false,
            },
            &paths,
            &|_| None,
        );
        assert!(!ok);
        assert!(err.contains("too large"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&paths.config).expect("cfg"),
            original
        );
    }

    #[test]
    fn conflicting_flags_and_bad_config_fail_closed() {
        let tmp = tempfile::tempdir().expect("tmp");
        let paths = fixture_paths(tmp.path());
        write(&paths.orca, orca_fixture());
        let (_, err, ok) = run_import_cmd(
            ImportOrcaCmd {
                dry_run: true,
                yes: true,
            },
            &paths,
            &|_| None,
        );
        assert!(!ok);
        assert!(err.contains("--dry-run") || err.contains("--yes"), "{err}");
        write(&paths.config, "schema = 999\n");
        let (_, err, ok) = run_import_cmd(
            ImportOrcaCmd {
                dry_run: true,
                yes: false,
            },
            &paths,
            &|_| None,
        );
        assert!(!ok);
        assert!(err.contains("newer version"), "{err}");
        write(&paths.config, "not toml = [");
        let (_, err, ok) = run_import_cmd(
            ImportOrcaCmd {
                dry_run: false,
                yes: true,
            },
            &paths,
            &|_| None,
        );
        assert!(!ok);
        assert!(
            err.contains("not be validated") || err.contains("could not"),
            "{err}"
        );
        assert_eq!(
            std::fs::read_to_string(&paths.config).expect("cfg"),
            "not toml = ["
        );
        assert!(!paths.onboarding.exists());
    }

    #[test]
    fn existing_onboarding_state_is_preserved_on_import() {
        let tmp = tempfile::tempdir().expect("tmp");
        let paths = fixture_paths(tmp.path());
        write(&paths.orca, orca_fixture());
        write(
            &paths.onboarding,
            "version = 1\nstate = \"speech\"\nlast_version = \"0.8.1\"\n",
        );
        let (out, err, ok) = run_import_cmd(
            ImportOrcaCmd {
                dry_run: false,
                yes: true,
            },
            &paths,
            &|_| None,
        );
        assert!(ok, "{out}{err}");
        let text = std::fs::read_to_string(&paths.onboarding).expect("onboarding");
        let (parsed, diags) = gorca_core::onboarding::Onboarding::parse(Some(&text));
        assert!(diags.is_empty(), "{diags:?}");
        assert_eq!(
            parsed.state,
            gorca_core::onboarding::OnboardingState::Speech
        );
        assert_eq!(parsed.last_version.as_deref(), Some("0.8.1"));
        assert_eq!(parsed.imported_from.as_deref(), Some("orca"));
        assert_eq!(parsed.imported_at.as_deref(), Some(utc_date_ymd().as_str()));
    }
}
