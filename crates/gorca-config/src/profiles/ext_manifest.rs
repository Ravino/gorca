// SPDX-License-Identifier: GPL-3.0-or-later
//! Extension contributions to the profile stack (ADR-0016 L2/L3/L4, PK-1, PF-1..PF-6):
//! a data-only schema under `[settings]` and vendor rows under `[[profile]]` in an extension
//! manifest (`ext.toml` or a plugin package's `manifest.toml`), plus the `[ext.<id>]` values of
//! the global settings file.
//!
//! Pure: text in, parsed data and diagnostics out. The daemon's config task reads the files off
//! the event loop (with a deadline) and calls [`parse_extension_manifest`],
//! [`merge_contributions`] and [`parse_global_ext`].

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use toml_edit::{Document, Item, TableLike};

use crate::diag::{Diag, DiagMsg, did_you_mean};
use crate::glob::Glob;
use crate::load::MAX_FILE_BYTES;
use crate::patch::Value;

use super::file::{
    ExtKeyMeta, ExtSchema, ExtType, Profile, RowOrigin, parse_ext_value, parse_rows, span,
};

/// Largest manifest read as extension data.
pub const MAX_EXT_MANIFEST_BYTES: usize = 64 * 1024;
/// Most `[[dictionary]]` entries in one manifest.
pub const MAX_EXT_DICTIONARIES: usize = 8;
/// Most `[[symbols]]` entries in one manifest.
pub const MAX_EXT_SYMBOLS: usize = 8;

/// One `[[dictionary]]` file an extension manifest declares (ADR-0017 section 2.3).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExtDictFile {
    /// Path relative to the manifest directory.
    pub file: String,
    /// Optional default language tag for rules without `lang`.
    pub lang: Option<String>,
}

/// One `[[symbols]]` file an extension manifest declares (ADR-0017 section 2.5).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExtSymbolFile {
    /// Path relative to the manifest directory.
    pub file: String,
}

/// The manifest flavour read by the config task.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ExtManifestKind {
    /// `ext.toml`: root `name`, `[matcher].app_name`.
    ExtToml,
    /// A plugin package's `manifest.toml`: `[plugin].id`, `[match].apps`.
    Package,
}

/// Whether an extension's data contributions (D5 dictionaries, S2 symbol tables) are active
/// (ADR-0017 DF-4: only while enabled, loaded and matching).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum ExtState {
    /// Installed, enabled and loaded: contributes its data while its matchers match.
    Active,
    /// Switched off by the user or the trust state.
    Disabled,
    /// Failed to load or faulted at run time.
    Faulted,
    /// Not loaded (manifest missing or unreadable), or no loader state is known. Parsing a
    /// manifest alone does not make an extension active; the config task sets the real state
    /// from the extension host and trust records.
    #[default]
    Unloaded,
}

impl ExtState {
    /// Only an active extension contributes D5/S2.
    pub fn is_active(self) -> bool {
        matches!(self, Self::Active)
    }
}

/// Which layer an extension's rows belong to (PF-5).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ExtTier {
    /// L4: rows of an extension shipped with gorca; on by default.
    FirstParty,
    /// L3: rows of a third-party extension; off until enabled.
    ThirdParty,
}

/// The contributions of one extension manifest.
#[derive(Clone, Debug, Default)]
pub struct ExtContribution {
    /// File or directory name for diagnostics.
    pub source: String,
    /// Extension id; empty when the manifest could not be read.
    pub id: String,
    pub schema: ExtSchema,
    /// L2 defaults (`ext.<id>.<key>` -> value).
    pub defaults: BTreeMap<String, Value>,
    pub rows: Vec<Arc<Profile>>,
    /// Declared dictionary files (ADR-0017); empty when the manifest declares none.
    pub dictionaries: Vec<ExtDictFile>,
    /// Declared symbol files (ADR-0017); empty when the manifest declares none.
    pub symbols: Vec<ExtSymbolFile>,
    /// The extension's application matchers (for D5/S2 while the app is focused).
    pub app_names: Vec<Glob>,
    /// Enablement/load/fault state (ADR-0017 DF-4); only `Active` contributes D5/S2.
    pub state: ExtState,
    pub diags: Vec<Diag>,
}

/// What the global file's `[ext.<id>]` tables contain, validated against the installed schema.
#[derive(Clone, Debug, Default)]
pub struct ParsedGlobalExt {
    pub values: BTreeMap<String, Value>,
    pub inactive: Vec<String>,
    pub diags: Vec<Diag>,
}

fn valid_ext_id(id: &str, package: bool) -> bool {
    if id.is_empty() || id.len() > 64 || id == "gorca" {
        return false;
    }
    if package {
        id.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
    } else {
        id.len() <= 48
            && id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
    }
}

fn valid_key_name(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

fn parse_type(t: &dyn TableLike, path: &str, diags: &mut Vec<Diag>) -> Option<ExtType> {
    let Some(ty) = t
        .get("type")
        .or_else(|| t.get("kind"))
        .and_then(Item::as_str)
    else {
        diags.push(Diag::error(
            path,
            None,
            DiagMsg::ProfileInvalid {
                what: "setting schema",
                why: "a setting needs `type` (bool, int, string, enum or str-list)".to_owned(),
            },
        ));
        return None;
    };
    match ty.to_ascii_lowercase().replace('_', "-").as_str() {
        "bool" | "boolean" => Some(ExtType::Bool),
        "int" | "integer" => {
            let mut bound = |name: &str, default: i64| -> i64 {
                match t.get(name) {
                    None => default,
                    Some(v) => {
                        if let Some(n) = v.as_integer() {
                            n
                        } else {
                            diags.push(Diag::error(
                                format!("{path}.{name}"),
                                span(v),
                                DiagMsg::WrongType {
                                    expected: "a whole number",
                                },
                            ));
                            default
                        }
                    }
                }
            };
            let min = bound("min", i64::MIN);
            let max = bound("max", i64::MAX);
            if min > max {
                diags.push(Diag::error(
                    path,
                    None,
                    DiagMsg::ProfileInvalid {
                        what: "setting schema",
                        why: "`min` is greater than `max`".to_owned(),
                    },
                ));
                return None;
            }
            Some(ExtType::Int { min, max })
        }
        "str" | "string" => Some(ExtType::Str),
        "str-list" | "string-list" | "list" => Some(ExtType::StrList),
        "enum" => {
            let arr = t
                .get("values")
                .or_else(|| t.get("choices"))
                .and_then(Item::as_array)?;
            let mut names = Vec::new();
            for e in arr {
                let Some(s) = e.as_str() else {
                    diags.push(Diag::error(
                        path,
                        None,
                        DiagMsg::WrongType {
                            expected: "a list of strings",
                        },
                    ));
                    return None;
                };
                if !names.iter().any(|n| n == s) {
                    names.push(s.to_owned());
                }
            }
            if names.is_empty() {
                diags.push(Diag::error(
                    path,
                    None,
                    DiagMsg::ProfileInvalid {
                        what: "setting schema",
                        why: "an enum needs at least one value".to_owned(),
                    },
                ));
                return None;
            }
            Some(ExtType::Enum(names))
        }
        other => {
            diags.push(Diag::error(
                path,
                None,
                DiagMsg::UnknownEnum {
                    value: other.to_owned(),
                    allowed: "bool, int, string, enum or str-list",
                },
            ));
            None
        }
    }
}

fn parse_setting(
    key: &str,
    item: &Item,
    path: &str,
    diags: &mut Vec<Diag>,
) -> Option<(ExtType, ExtKeyMeta)> {
    if !valid_key_name(key) {
        diags.push(Diag::error(
            path,
            span(item),
            DiagMsg::ProfileInvalid {
                what: "setting schema",
                why: "a setting name is [a-z0-9_-], at most 64 bytes".to_owned(),
            },
        ));
        return None;
    }
    let Some(t) = item.as_table_like() else {
        diags.push(Diag::error(
            path,
            span(item),
            DiagMsg::WrongType {
                expected: "a setting definition table",
            },
        ));
        return None;
    };
    for (k, v) in t.iter() {
        if !matches!(
            k,
            "type"
                | "kind"
                | "default"
                | "min"
                | "max"
                | "values"
                | "choices"
                | "profileable"
                | "privacy"
                | "label"
                | "help"
                | "description"
        ) {
            diags.push(Diag::warning(
                format!("{path}.{k}"),
                span(v),
                DiagMsg::UnknownKey {
                    suggestion: did_you_mean(
                        k,
                        [
                            "type",
                            "default",
                            "min",
                            "max",
                            "values",
                            "profileable",
                            "privacy",
                            "label",
                            "help",
                        ],
                    ),
                },
            ));
        }
    }
    let ty = parse_type(t, path, diags)?;
    let mut profileable = true;
    let mut privacy = false;
    for (name, slot) in [("profileable", &mut profileable), ("privacy", &mut privacy)] {
        if let Some(v) = t.get(name) {
            match v.as_bool() {
                Some(b) => *slot = b,
                None => diags.push(Diag::error(
                    format!("{path}.{name}"),
                    span(v),
                    DiagMsg::WrongType {
                        expected: "true or false",
                    },
                )),
            }
        }
    }
    let default = match t.get("default") {
        None => None,
        Some(v) => {
            let before = diags.len();
            let val = parse_ext_value(&ty, v, &format!("{path}.default"), diags);
            // An invalid default is reported and dropped; the key keeps its type.
            if diags.len() == before { val } else { None }
        }
    };
    let label = t
        .get("label")
        .and_then(Item::as_str)
        .and_then(super::file::sanitize_meta_text);
    let help = t
        .get("help")
        .or_else(|| t.get("description"))
        .and_then(Item::as_str)
        .and_then(super::file::sanitize_meta_text);
    Some((
        ty,
        ExtKeyMeta {
            profileable,
            privacy,
            default,
            label,
            help,
        },
    ))
}

fn read_app_names(doc: &Document<&str>, kind: ExtManifestKind, diags: &mut Vec<Diag>) -> Vec<Glob> {
    let (item, path) = match kind {
        ExtManifestKind::ExtToml => (
            doc.get("matcher")
                .and_then(Item::as_table_like)
                .and_then(|t| t.get("app_name")),
            "matcher.app_name",
        ),
        ExtManifestKind::Package => (
            doc.get("match")
                .and_then(Item::as_table_like)
                .and_then(|t| t.get("apps")),
            "match.apps",
        ),
    };
    let Some(item) = item else {
        return Vec::new();
    };
    let mut texts: Vec<&str> = Vec::new();
    if let Some(s) = item.as_str() {
        texts.push(s);
    } else if let Some(arr) = item.as_array() {
        for e in arr {
            if let Some(s) = e.as_str() {
                texts.push(s);
            } else {
                diags.push(Diag::error(
                    path,
                    span(item),
                    DiagMsg::WrongType {
                        expected: "a list of strings",
                    },
                ));
                return Vec::new();
            }
        }
    } else {
        diags.push(Diag::error(
            path,
            span(item),
            DiagMsg::WrongType {
                expected: "a list of strings",
            },
        ));
        return Vec::new();
    }
    if texts.len() > 32 {
        diags.push(Diag::error(
            path,
            span(item),
            DiagMsg::ProfileLimit {
                what: "application patterns in an extension matcher",
                limit: 32,
            },
        ));
        return Vec::new();
    }
    let mut out = Vec::new();
    for text in texts {
        match Glob::new(text) {
            Ok(g) => out.push(g),
            Err(e) => {
                diags.push(Diag::error(
                    path,
                    span(item),
                    DiagMsg::ProfileInvalid {
                        what: "application pattern",
                        why: e.to_string(),
                    },
                ));
                return Vec::new();
            }
        }
    }
    out
}

/// A dictionary or symbol file path relative to the manifest directory: non-empty, at most 200
/// bytes, no control characters, no absolute path and no `..`, `.` or empty component.
fn valid_ext_file(file: &str) -> Result<(), &'static str> {
    if file.is_empty() {
        return Err("a file path is required");
    }
    if file.len() > 200 {
        return Err("a file path is at most 200 bytes");
    }
    if file.chars().any(char::is_control) {
        return Err("a file path has no control characters");
    }
    if file.starts_with('/') {
        return Err("a file path is relative to the manifest directory");
    }
    if file
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err("a file path has no empty, `.` or `..` components");
    }
    Ok(())
}

fn valid_ext_lang(tag: &str) -> bool {
    if tag.is_empty() || tag.len() > 35 {
        return false;
    }
    tag.split('-').all(|part| {
        !part.is_empty() && part.len() <= 8 && part.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

fn read_ext_dict_files(doc: &Document<&str>, diags: &mut Vec<Diag>) -> Vec<ExtDictFile> {
    let mut dictionaries = Vec::new();
    let Some(item) = doc.get("dictionary") else {
        return dictionaries;
    };
    let Some(tables) = item.as_array_of_tables() else {
        diags.push(Diag::error(
            "dictionary",
            span(item),
            DiagMsg::WrongType {
                expected: "an array of tables",
            },
        ));
        return Vec::new();
    };
    if tables.len() > MAX_EXT_DICTIONARIES {
        diags.push(Diag::error(
            "dictionary",
            span(item),
            DiagMsg::ProfileLimit {
                what: "dictionary files in an extension manifest",
                limit: MAX_EXT_DICTIONARIES,
            },
        ));
        return Vec::new();
    }
    let mut ok = true;
    for table in tables {
        let Some(file) = table.get("file").and_then(Item::as_str) else {
            diags.push(Diag::error(
                "dictionary.file",
                table.get("file").and_then(span),
                DiagMsg::WrongType {
                    expected: "a string",
                },
            ));
            ok = false;
            continue;
        };
        if let Err(why) = valid_ext_file(file) {
            diags.push(Diag::error(
                "dictionary.file",
                table.get("file").and_then(span),
                DiagMsg::ProfileInvalid {
                    what: "dictionary file path",
                    why: why.to_owned(),
                },
            ));
            ok = false;
            continue;
        }
        let mut lang = None;
        if let Some(item) = table.get("lang") {
            match item.as_str() {
                Some(t) if t.is_empty() || t == "*" => {}
                Some(t) if valid_ext_lang(t) => lang = Some(t.to_ascii_lowercase()),
                Some(t) => {
                    diags.push(Diag::error(
                        "dictionary.lang",
                        span(item),
                        DiagMsg::ProfileInvalid {
                            what: "dictionary language tag",
                            why: format!("`{t}` is not a language tag"),
                        },
                    ));
                    ok = false;
                }
                None => {
                    diags.push(Diag::error(
                        "dictionary.lang",
                        span(item),
                        DiagMsg::WrongType {
                            expected: "a string",
                        },
                    ));
                    ok = false;
                }
            }
        }
        dictionaries.push(ExtDictFile {
            file: file.to_owned(),
            lang,
        });
    }
    if !ok {
        dictionaries.clear();
    }
    dictionaries
}

fn read_ext_symbol_files(doc: &Document<&str>, diags: &mut Vec<Diag>) -> Vec<ExtSymbolFile> {
    let mut symbols = Vec::new();
    let Some(item) = doc.get("symbols") else {
        return symbols;
    };
    let Some(tables) = item.as_array_of_tables() else {
        diags.push(Diag::error(
            "symbols",
            span(item),
            DiagMsg::WrongType {
                expected: "an array of tables",
            },
        ));
        return Vec::new();
    };
    if tables.len() > MAX_EXT_SYMBOLS {
        diags.push(Diag::error(
            "symbols",
            span(item),
            DiagMsg::ProfileLimit {
                what: "symbol files in an extension manifest",
                limit: MAX_EXT_SYMBOLS,
            },
        ));
        return Vec::new();
    }
    let mut ok = true;
    for table in tables {
        let Some(file) = table.get("file").and_then(Item::as_str) else {
            diags.push(Diag::error(
                "symbols.file",
                table.get("file").and_then(span),
                DiagMsg::WrongType {
                    expected: "a string",
                },
            ));
            ok = false;
            continue;
        };
        if let Err(why) = valid_ext_file(file) {
            diags.push(Diag::error(
                "symbols.file",
                table.get("file").and_then(span),
                DiagMsg::ProfileInvalid {
                    what: "symbol file path",
                    why: why.to_owned(),
                },
            ));
            ok = false;
            continue;
        }
        symbols.push(ExtSymbolFile {
            file: file.to_owned(),
        });
    }
    if !ok {
        symbols.clear();
    }
    symbols
}

fn read_ext_data_files(
    doc: &Document<&str>,
    diags: &mut Vec<Diag>,
) -> (Vec<ExtDictFile>, Vec<ExtSymbolFile>) {
    // Both sections are parsed independently: a malformed one never discards the other.
    (
        read_ext_dict_files(doc, diags),
        read_ext_symbol_files(doc, diags),
    )
}

/// Parse one extension manifest's data contributions. Never panics; every problem is a
/// diagnostic and the rest of the manifest is still honoured where possible.
pub fn parse_extension_manifest(
    source: &str,
    text: &str,
    kind: ExtManifestKind,
    tier: ExtTier,
) -> ExtContribution {
    let mut out = ExtContribution {
        source: source.to_owned(),
        ..ExtContribution::default()
    };
    let diags = &mut out.diags;
    if text.len() > MAX_EXT_MANIFEST_BYTES {
        diags.push(Diag::error(
            "",
            None,
            DiagMsg::TooLarge {
                limit: MAX_EXT_MANIFEST_BYTES,
            },
        ));
        return out;
    }
    let doc = match Document::parse(text) {
        Ok(d) => d,
        Err(e) => {
            diags.push(Diag::error(
                "",
                None,
                DiagMsg::Syntax(e.message().to_owned()),
            ));
            return out;
        }
    };
    let (id, id_path, package_id) = match kind {
        ExtManifestKind::ExtToml => (
            doc.get("name")
                .and_then(Item::as_str)
                .unwrap_or("")
                .to_owned(),
            "name",
            false,
        ),
        ExtManifestKind::Package => (
            doc.get("plugin")
                .and_then(Item::as_table_like)
                .and_then(|t| t.get("id"))
                .and_then(Item::as_str)
                .unwrap_or("")
                .to_owned(),
            "plugin.id",
            true,
        ),
    };
    if !valid_ext_id(&id, package_id) {
        diags.push(Diag::error(
            id_path,
            None,
            DiagMsg::ProfileInvalid {
                what: "extension manifest",
                why: "a valid extension id is required".to_owned(),
            },
        ));
        return out;
    }
    out.id.clone_from(&id);

    // `[settings]`: one schema per extension, under the manifest id.
    if let Some(item) = doc.get("settings") {
        if let Some(t) = item.as_table_like() {
            for (key, def) in t.iter() {
                if let Some((ty, meta)) = parse_setting(key, def, &format!("settings.{key}"), diags)
                {
                    if let Some(v) = &meta.default {
                        out.defaults.insert(format!("ext.{id}.{key}"), v.clone());
                    }
                    out.schema.add_key(&id, key, ty, meta);
                }
            }
        } else {
            diags.push(Diag::error(
                "settings",
                span(item),
                DiagMsg::WrongType {
                    expected: "a table",
                },
            ));
        }
    }

    let app_names = read_app_names(&doc, kind, diags);
    let (dictionaries, symbols) = read_ext_data_files(&doc, diags);
    out.app_names.clone_from(&app_names);
    out.dictionaries = dictionaries;
    out.symbols = symbols;
    if doc.get("profile").is_some() {
        let origin = match tier {
            ExtTier::FirstParty => RowOrigin::FirstParty {
                ext: &id,
                app_names: &app_names,
            },
            ExtTier::ThirdParty => RowOrigin::ThirdParty {
                ext: &id,
                app_names: &app_names,
            },
        };
        let parsed = parse_rows(text, origin, &out.schema);
        out.rows.extend(parsed.rows.into_iter().map(Arc::new));
        out.diags.extend(parsed.diags);
    }
    out
}

/// Merge parsed manifests into one contribution set. Duplicate extension ids are a conflict:
/// the first (in input order) is kept and a diagnostic names the other manifest.
pub fn merge_contributions(
    contribs: impl IntoIterator<Item = ExtContribution>,
) -> super::build::ExtLayers {
    let mut out = super::build::ExtLayers::default();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for c in contribs {
        let source = c.source.clone();
        for d in c.diags {
            out.diags.push((source.clone(), d));
        }
        if c.id.is_empty() {
            continue;
        }
        if !seen.insert(c.id.clone()) {
            out.diags.push((
                source,
                Diag::error(
                    format!("ext.{}", c.id),
                    None,
                    DiagMsg::Other(format!(
                        "extension `{}` is already defined by another manifest, ignored",
                        c.id
                    )),
                ),
            ));
            continue;
        }
        out.schema.merge(&c.schema);
        out.states.insert(c.id.clone(), c.state);
        if !c.app_names.is_empty() {
            out.matchers.insert(c.id.clone(), c.app_names);
        }
        out.defaults.extend(c.defaults);
        out.rows.extend(c.rows);
    }
    out
}

/// Parse the global settings file's `[ext.<id>]` tables against the installed schema. Unknown
/// keys and uninstalled extensions are diagnosed and left inactive; the file is never rewritten.
pub fn parse_global_ext(text: Option<&str>, schema: &ExtSchema) -> ParsedGlobalExt {
    let mut out = ParsedGlobalExt::default();
    let Some(text) = text else {
        return out;
    };
    if text.len() > MAX_FILE_BYTES {
        return out;
    }
    let Ok(doc) = Document::parse(text) else {
        return out;
    };
    let Some(item) = doc.get("ext") else {
        return out;
    };
    let Some(t) = item.as_table_like() else {
        out.diags.push(Diag::error(
            "ext",
            span(item),
            DiagMsg::WrongType {
                expected: "a table",
            },
        ));
        return out;
    };
    let mut warned: BTreeSet<String> = BTreeSet::new();
    for (id, body) in t.iter() {
        let Some(keys) = body.as_table_like() else {
            out.diags.push(Diag::error(
                format!("ext.{id}"),
                span(body),
                DiagMsg::WrongType {
                    expected: "a table",
                },
            ));
            continue;
        };
        for (k, v) in keys.iter() {
            let path = format!("ext.{id}.{k}");
            if !schema.installed(id) {
                out.inactive.push(path);
                if warned.insert(id.to_owned()) {
                    out.diags.push(Diag::warning(
                        format!("ext.{id}"),
                        span(body),
                        DiagMsg::InactiveExtension { ext: id.to_owned() },
                    ));
                }
                continue;
            }
            let Some(ty) = schema.key(id, k) else {
                out.diags.push(Diag::warning(
                    path,
                    span(v),
                    DiagMsg::UnknownKey {
                        suggestion: did_you_mean(k, schema.keys(id)),
                    },
                ));
                continue;
            };
            if let Some(val) = parse_ext_value(ty, v, &path, &mut out.diags) {
                out.values.insert(path, val);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;

    const EXT: &str = r#"
name = "ext-vte"
backend = "wasm"
module = "ext_vte.wasm"
[matcher]
app_name = ["gnome-terminal*", "org.gnome.Terminal"]

[settings]
level = { type = "int", min = 0, max = 10, default = 3, profileable = true }
mode = { type = "enum", values = ["a", "b"], default = "a" }
secret = { type = "bool", default = false, privacy = true }
internal = { type = "str", default = "x", profileable = false }

[[profile]]
id = "terminal-defaults"
name = "Terminal defaults"
triggers = [{ app = { name = ["org.gnome.Terminal"] } }]
[profile.values]
speech.punctuation = "most"
ext.ext-vte.level = 5
"#;

    #[test]
    fn settings_schema_defaults_and_rows_parse() {
        let c = parse_extension_manifest(
            "ext-vte",
            EXT,
            ExtManifestKind::ExtToml,
            ExtTier::FirstParty,
        );
        assert!(c.diags.is_empty(), "{:?}", c.diags);
        assert_eq!(c.id, "ext-vte");
        assert_eq!(
            c.schema.key("ext-vte", "level"),
            Some(&ExtType::Int { min: 0, max: 10 })
        );
        assert!(c.schema.profileable("ext-vte", "level"));
        assert!(!c.schema.profileable("ext-vte", "internal"));
        assert!(c.schema.privacy("ext-vte", "secret"));
        assert_eq!(c.defaults.get("ext.ext-vte.level"), Some(&Value::Int(3)));
        assert_eq!(
            c.defaults.get("ext.ext-vte.mode"),
            Some(&Value::Str("a".into()))
        );
        assert_eq!(c.rows.len(), 1);
        assert_eq!(c.rows[0].id, "ext-vte/terminal-defaults");
        assert_eq!(c.rows[0].ext.get("ext.ext-vte.level"), Some(&Value::Int(5)));
        assert_eq!(
            c.rows[0]
                .values
                .get(crate::patch::KeyId::of("speech", "punctuation").unwrap()),
            Some(&Value::Str("most".into()))
        );
    }

    #[test]
    fn rows_cannot_set_privacy_or_unprofileable_extension_keys_or_voice_keys() {
        let text = r#"
name = "ext-x"
[matcher]
app_name = ["firefox"]
[settings]
secret = { type = "bool", default = false, privacy = true }
internal = { type = "str", profileable = false }
[[profile]]
id = "r"
triggers = [{ app = { name = ["firefox"] } }]
[profile.values]
speech.rate = 80
speech.punctuation = "all"
ext.ext-x.secret = true
ext.ext-x.internal = "y"
ext.ext-other.k = true
"#;
        let c =
            parse_extension_manifest("ext-x", text, ExtManifestKind::ExtToml, ExtTier::ThirdParty);
        assert_eq!(c.rows.len(), 1);
        let p = &c.rows[0];
        assert!(p.ext.is_empty(), "ext keys rejected: {:?}", p.ext);
        assert!(
            p.values
                .get(crate::patch::KeyId::of("speech", "rate").unwrap())
                .is_none(),
            "a row cannot set voice rate"
        );
        assert_eq!(
            p.values
                .get(crate::patch::KeyId::of("speech", "punctuation").unwrap()),
            Some(&Value::Str("all".into()))
        );
        assert!(c.diags.len() >= 3, "{:?}", c.diags);
    }

    #[test]
    fn duplicate_extension_ids_conflict_and_the_first_wins() {
        let a = parse_extension_manifest("a", EXT, ExtManifestKind::ExtToml, ExtTier::FirstParty);
        let b = parse_extension_manifest("b", EXT, ExtManifestKind::ExtToml, ExtTier::FirstParty);
        let m = merge_contributions([a, b]);
        assert_eq!(m.rows.len(), 1);
        assert_eq!(m.diags.len(), 1);
        assert!(m.diags[0].1.to_string().contains("already defined"));
    }

    #[test]
    fn package_manifest_contributions_read_plugin_id_and_match_apps() {
        let text = r#"
manifest-version = 2
[plugin]
id = "gorca.signal"
name = "Signal"
version = "1.0.0"
author = "Gorca"
world = "app-module"
min-gorca = "0.12.0"
[match]
apps = ["signal-desktop"]
[settings]
level = { type = "int", min = 0, max = 9, default = 2 }
[[profile]]
id = "focus"
triggers = [{ app = { name = ["signal-desktop"] } }]
[profile.values]
browse.mode_default = "focus"
"#;
        let c = parse_extension_manifest(
            "signal/manifest.toml",
            text,
            ExtManifestKind::Package,
            ExtTier::FirstParty,
        );
        assert!(c.diags.is_empty(), "{:?}", c.diags);
        assert_eq!(c.id, "gorca.signal");
        assert_eq!(c.rows.len(), 1);
        assert_eq!(c.rows[0].id, "gorca.signal/focus");
        assert!(c.schema.holds("ext.gorca.signal.level"));
        // A dotted package id is written quoted in the global file, as `profiles.save` does.
        let m = merge_contributions([c]);
        let g = parse_global_ext(Some("[ext.\"gorca.signal\"]\nlevel = 3\n"), &m.schema);
        assert!(g.diags.is_empty(), "{:?}", g.diags);
        assert_eq!(g.values.get("ext.gorca.signal.level"), Some(&Value::Int(3)));
    }

    #[test]
    fn dictionary_and_symbol_contributions_are_validated_and_carried_to_matchers() {
        let text = r#"
name = "ext-a"
[matcher]
app_name = ["app-a", "app-b*"]
[[dictionary]]
file = "dictionaries/ru.toml"
lang = "RU"
[[dictionary]]
file = "dict/en.toml"
lang = "*"
[[symbols]]
file = "symbols/ru.dic"
"#;
        let c = parse_extension_manifest(
            "ext-a/ext.toml",
            text,
            ExtManifestKind::ExtToml,
            ExtTier::FirstParty,
        );
        assert!(c.diags.is_empty(), "{:?}", c.diags);
        assert_eq!(c.dictionaries.len(), 2);
        assert_eq!(c.dictionaries[0].file, "dictionaries/ru.toml");
        assert_eq!(c.dictionaries[0].lang.as_deref(), Some("ru"));
        assert_eq!(c.dictionaries[1].lang, None);
        assert_eq!(c.symbols.len(), 1);
        assert_eq!(c.symbols[0].file, "symbols/ru.dic");
        let m = merge_contributions([c]);
        let globs = m.matchers.get("ext-a").expect("app matchers");
        assert!(globs.iter().any(|g| g.matches("app-a")));
        assert!(globs.iter().any(|g| g.matches("app-beta")));

        for (what, body) in [
            ("dictionary", "[[dictionary]]\nfile = \"../escape.toml\"\n"),
            ("dictionary", "[[dictionary]]\nfile = \"/abs.toml\"\n"),
            ("dictionary", "[[dictionary]]\nfile = \"a/./b.toml\"\n"),
            ("dictionary", "[[dictionary]]\nfile = \"a//b.toml\"\n"),
            ("dictionary", "[[dictionary]]\nfile = \"\"\n"),
            ("dictionary", "[[dictionary]]\nfile = 1\n"),
            ("dictionary", "dictionary = \"x\"\n"),
            (
                "dictionary",
                "[[dictionary]]\nfile = \"a.toml\"\nlang = \"bad lang\"\n",
            ),
            (
                "dictionary",
                "[[dictionary]]\nfile = \"a.toml\"\nlang = 3\n",
            ),
            ("symbols", "[[symbols]]\nfile = \"../x.dic\"\n"),
            ("symbols", "[[symbols]]\nfile = 1\n"),
            ("symbols", "symbols = \"x\"\n"),
        ] {
            let bad = format!("name = \"ext-b\"\n{body}");
            let c = parse_extension_manifest(
                "ext-b/ext.toml",
                &bad,
                ExtManifestKind::ExtToml,
                ExtTier::FirstParty,
            );
            assert!(!c.diags.is_empty(), "{what}: {body} should be diagnosed");
            assert!(
                c.dictionaries.is_empty(),
                "{what}: {body}: no partial dictionary list"
            );
            assert!(
                c.symbols.is_empty(),
                "{what}: {body}: no partial symbol list"
            );
        }
        // More than eight entries of either kind are refused whole.
        let mut many = String::from("name = \"ext-c\"\n");
        for i in 0..=MAX_EXT_DICTIONARIES {
            let _ = writeln!(many, "[[dictionary]]\nfile = \"d{i}.toml\"");
        }
        let c = parse_extension_manifest(
            "ext-c/ext.toml",
            &many,
            ExtManifestKind::ExtToml,
            ExtTier::FirstParty,
        );
        assert!(c.dictionaries.is_empty());
        assert!(!c.diags.is_empty());
        let mut many = String::from("name = \"ext-c\"\n");
        for i in 0..=MAX_EXT_SYMBOLS {
            let _ = writeln!(many, "[[symbols]]\nfile = \"s{i}.dic\"");
        }
        let c = parse_extension_manifest(
            "ext-c/ext.toml",
            &many,
            ExtManifestKind::ExtToml,
            ExtTier::FirstParty,
        );
        assert!(c.symbols.is_empty());
        assert!(!c.diags.is_empty());
    }

    #[test]
    fn global_ext_values_validate_against_installed_schema() {
        let c = parse_extension_manifest(
            "ext-vte",
            EXT,
            ExtManifestKind::ExtToml,
            ExtTier::FirstParty,
        );
        let m = merge_contributions([c]);
        let g = parse_global_ext(
            Some("[ext.ext-vte]\nlevel = 4\nmode = \"b\"\n[ext.ext-gone]\na = 1\n"),
            &m.schema,
        );
        assert_eq!(g.values.get("ext.ext-vte.level"), Some(&Value::Int(4)));
        assert_eq!(
            g.values.get("ext.ext-vte.mode"),
            Some(&Value::Str("b".into()))
        );
        assert!(g.inactive.contains(&"ext.ext-gone.a".to_owned()));
        assert!(
            g.diags
                .iter()
                .any(|d| matches!(d.msg, DiagMsg::InactiveExtension { .. }))
        );
    }
}
