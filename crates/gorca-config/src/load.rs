// SPDX-License-Identifier: GPL-3.0-or-later
//! `load`: parse, migrate, validate and layer. It never fails and never panics (ADR-0005 7.4).
//!
//! Parsing goes to a TOML tree first and every key is extracted on its own (CV-1), so one bad
//! key never invalidates the others.

use toml_edit::{Document, DocumentMut, Item};

use crate::diag::{Diag, DiagMsg, did_you_mean, fnv1a};
use crate::input_profile::{InputMode, InputProfiles, ProfileKey, parse_origin};
use crate::keymap::{ContextName, LayerEntry, ResolvedKeymap, merge_layer};
use crate::patch::{KeyId, SettingsPatch, Value, enum_name, parse_lang_voice, set_value};
use crate::presets::Presets;
use crate::settings::{
    BoundaryMode, Caps, SCHEMA, SETTINGS, SettingType, Settings, sections, socket_path_problem,
};

/// Files larger than this are ignored (ADR-0005 7.4).
pub const MAX_FILE_BYTES: usize = 1024 * 1024;

const KNOWN_MODIFIERS: &[&str] = &["Insert", "KP_Insert", "Caps_Lock"];

/// The result of loading. Always usable.
#[derive(Clone, Debug)]
pub struct Loaded {
    pub settings: Settings,
    /// The keys the file sets (valid ones only), as a sparse layer: the user base L5 of the
    /// profile stack (ADR-0016 UB-1 needs to tell "set" from "default").
    pub patch: SettingsPatch,
    pub keymap: ResolvedKeymap,
    /// User input profiles from `[[input.profile]]` (ADR-0032 UP-1/UP-6).
    pub input_profiles: InputProfiles,
    pub diags: Vec<Diag>,
    /// FNV-1a of the file text (of the empty string when the file is missing).
    pub hash: u64,
    /// The `schema` the file declared (the current one when absent).
    pub schema: u32,
    /// The file came from a newer gorca: `save` must refuse (SV-3).
    pub newer_schema: bool,
    /// `false` when the file could not be parsed or was too large: everything is defaults and a
    /// reload should keep the last good settings (HR-2).
    pub file_ok: bool,
}

/// Load `text` (`None` for a missing file). Never fails.
pub fn load(text: Option<&str>, presets: &Presets) -> Loaded {
    let mut diags = Vec::new();
    let hash = fnv1a(text.unwrap_or("").as_bytes());
    let mut out = Loaded {
        settings: Settings::default(),
        patch: SettingsPatch::new(),
        keymap: ResolvedKeymap::default(),
        input_profiles: InputProfiles::new(),
        diags: Vec::new(),
        hash,
        schema: SCHEMA,
        newer_schema: false,
        file_ok: true,
    };
    let mut user_entries = Vec::new();
    if let Some(text) = text {
        if text.len() > MAX_FILE_BYTES {
            diags.push(Diag::error(
                "",
                None,
                DiagMsg::TooLarge {
                    limit: MAX_FILE_BYTES,
                },
            ));
            out.file_ok = false;
        } else {
            match Document::parse(text) {
                Ok(doc) => {
                    let migrated = migrate_text(text, &doc, &mut diags, &mut out);
                    match migrated {
                        Some(m) => {
                            if let Ok(doc2) = Document::parse(m.as_str()) {
                                user_entries = read_document(&doc2, &mut out, &mut diags);
                            }
                        }
                        None => user_entries = read_document(&doc, &mut out, &mut diags),
                    }
                }
                Err(e) => {
                    let span = e.span().map(|r| (clamp_u32(r.start), clamp_u32(r.end)));
                    diags.push(Diag::error(
                        "",
                        span,
                        DiagMsg::Syntax(e.message().to_owned()),
                    ));
                    out.file_ok = false;
                }
            }
        }
    }
    experimental_dependency_warnings(&out.settings, &mut diags);
    build_keymap(&mut out, user_entries, presets, &mut diags);
    out.diags = diags;
    out
}

/// ADR-0036 §4.3: diagnostic (never fatal) for preview keys enabled without their parent.
fn experimental_dependency_warnings(settings: &crate::Settings, diags: &mut Vec<Diag>) {
    let exp = &settings.experimental;
    if exp.related && !exp.representation {
        diags.push(Diag::warning(
            "experimental.related",
            None,
            DiagMsg::ExperimentalDependency {
                key: "related",
                needs: "representation",
            },
        ));
    }
    if exp.summaries && !(exp.representation && exp.related) {
        diags.push(Diag::warning(
            "experimental.summaries",
            None,
            DiagMsg::ExperimentalDependency {
                key: "summaries",
                needs: "related",
            },
        ));
    }
    if exp.semantic_graph && !exp.representation {
        diags.push(Diag::warning(
            "experimental.semantic_graph",
            None,
            DiagMsg::ExperimentalDependency {
                key: "semantic_graph",
                needs: "representation",
            },
        ));
    }
    if exp.semantic_alternative {
        let needs = if !exp.semantic_graph {
            "semantic_graph"
        } else if !exp.representation {
            "representation"
        } else {
            ""
        };
        if !needs.is_empty() {
            diags.push(Diag::warning(
                "experimental.semantic_alternative",
                None,
                DiagMsg::ExperimentalDependency {
                    key: "semantic_alternative",
                    needs,
                },
            ));
        }
    }
    for (key, on) in [
        ("experience_heuristics", exp.experience_heuristics),
        ("experience_model", exp.experience_model),
        ("experience_map", exp.experience_map),
    ] {
        if on && !exp.experience {
            diags.push(Diag::warning(
                format!("experimental.{key}"),
                None,
                DiagMsg::ExperimentalDependency {
                    key,
                    needs: "experience",
                },
            ));
        }
    }
    if exp.map_surface {
        let needs = if !exp.representation {
            "representation"
        } else if !exp.semantic_graph {
            "semantic_graph"
        } else {
            ""
        };
        if !needs.is_empty() {
            diags.push(Diag::warning(
                "experimental.map_surface",
                None,
                DiagMsg::ExperimentalDependency {
                    key: "map_surface",
                    needs,
                },
            ));
        }
    }
    if exp.learned_weights {
        if !exp.semantic_graph {
            diags.push(Diag::warning(
                "experimental.learned_weights",
                None,
                DiagMsg::ExperimentalDependency {
                    key: "learned_weights",
                    needs: "semantic_graph",
                },
            ));
        }
        if !exp.representation {
            diags.push(Diag::warning(
                "experimental.learned_weights",
                None,
                DiagMsg::ExperimentalDependency {
                    key: "learned_weights",
                    needs: "representation",
                },
            ));
        }
        // Config check cannot read/verify a pack; the daemon verifies at startup and falls
        // back to the closed-form path with a runtime warning if it is missing or invalid.
        diags.push(Diag::warning(
            "experimental.learned_weights",
            None,
            DiagMsg::ExperimentalNoVerifiedPack {
                key: "learned_weights",
            },
        ));
    }
}

fn clamp_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn span_of(item: &Item) -> Option<(u32, u32)> {
    item.span().map(|r| (clamp_u32(r.start), clamp_u32(r.end)))
}

fn span_of_table(t: &toml_edit::Table) -> Option<(u32, u32)> {
    t.span().map(|r| (clamp_u32(r.start), clamp_u32(r.end)))
}

/// One schema migration step: from version `n` to `n + 1`.
pub type Migration = fn(&mut DocumentMut, &mut Vec<Diag>);

/// The chain of migrations; entry `i` migrates schema `i + 1` to `i + 2`. Every step is pure
/// on the document and keeps comments and unknown keys (SV-4, ADR-0013 section 2.8).
pub(crate) const MIGRATIONS: &[Migration] = &[
    migrate_1_to_2,
    migrate_2_to_3,
    migrate_3_to_4,
    migrate_4_to_5,
    migrate_5_to_6,
    migrate_6_to_7,
    migrate_7_to_8,
    migrate_8_to_9,
    migrate_9_to_10,
    migrate_10_to_11,
    migrate_11_to_12,
    migrate_12_to_13,
    migrate_13_to_14,
];

/// Schema 1 to 2 (ADR-0013 section 2.8): stamps the new schema; no key was renamed. New keys
/// (`report.restart`, `report.safe_mode`, `report.diagnostics`) keep their defaults.
fn migrate_1_to_2(doc: &mut DocumentMut, _diags: &mut Vec<Diag>) {
    doc["schema"] = toml_edit::value(2i64);
}

/// Schema 2 to 3 (ADR-0017 section 2.12): stamps the new schema; no key was renamed. New keys
/// (`speech.dictionaries`, `report.indentation`, `report.progress`, `text.tab_width`,
/// `sounds.*`) keep their defaults.
fn migrate_2_to_3(doc: &mut DocumentMut, _diags: &mut Vec<Diag>) {
    doc["schema"] = toml_edit::value(3i64);
}

/// Schema 3 to 4 (ADR-0011): stamps the new schema; no key was renamed. The new Base key
/// `extensions.disabled` keeps its empty default (every installed extension enabled).
fn migrate_3_to_4(doc: &mut DocumentMut, _diags: &mut Vec<Diag>) {
    doc["schema"] = toml_edit::value(4i64);
}

/// Schema 4 to 5 (ADR-0034, ADR-0035 §2.7; CF-8): stamps the new schema; no key was renamed.
/// The new `report.*` keys default to true, the `[review]` follow keys to their
/// `ReviewSettings::default()` values and `browse.selection_model` to `virtual`.
fn migrate_4_to_5(doc: &mut DocumentMut, _diags: &mut Vec<Diag>) {
    doc["schema"] = toml_edit::value(5i64);
}

/// Schema 5 to 6 (ADR-0002 X-5): stamps the new schema; no key was renamed. The new Base key
/// `security.sensitive_apps` keeps the shipped denylist default.
fn migrate_5_to_6(doc: &mut DocumentMut, _diags: &mut Vec<Diag>) {
    doc["schema"] = toml_edit::value(6i64);
}

/// Schema 6 to 7 (ADR-0031 12e): stamps the new schema; no key was renamed. New keys
/// (`report.addon_found`, `report.addon_changed`, `report.addon_incompatible`) keep their
/// defaults (on).
fn migrate_6_to_7(doc: &mut DocumentMut, _diags: &mut Vec<Diag>) {
    doc["schema"] = toml_edit::value(7i64);
}

/// Schema 7 to 8 (ADR-0009 section 9): stamps the new schema; no key was renamed. The
/// `[braille]` keys and `report.braille` keep their defaults.
fn migrate_7_to_8(doc: &mut DocumentMut, _diags: &mut Vec<Diag>) {
    doc["schema"] = toml_edit::value(8i64);
}

/// Schema 8 to 9 (ADR-0014 section 10): stamps the new schema; no key was renamed. The new
/// `[sources]` keys (`accesskit`, `accesskit_socket`, `prefer`) keep their defaults (off, empty,
/// `"atspi"`).
fn migrate_8_to_9(doc: &mut DocumentMut, _diags: &mut Vec<Diag>) {
    doc["schema"] = toml_edit::value(9i64);
}

/// Schema 9 to 10 (ADR-0036 §4.3): stamps the new schema; no key was renamed. The new
/// `[experimental]` keys (`representation`, `related`, `summaries`, `map_surface`) keep their
/// false defaults.
fn migrate_9_to_10(doc: &mut DocumentMut, _diags: &mut Vec<Diag>) {
    doc["schema"] = toml_edit::value(10i64);
}

/// Schema 10 to 11 (ADR-0037 §4.3): stamps the new schema; no key was renamed. The new
/// `[experimental]` keys (`semantic_graph`, `semantic_alternative`) keep their false defaults.
fn migrate_10_to_11(doc: &mut DocumentMut, _diags: &mut Vec<Diag>) {
    doc["schema"] = toml_edit::value(11i64);
}

/// Schema 11 to 12 (ADR-0039 §7): stamps the new schema; no key was renamed. The new
/// `[experimental]` keys (`experience`, `experience_heuristics`, `experience_model`,
/// `experience_map`, `learned_weights`) keep their false defaults.
fn migrate_11_to_12(doc: &mut DocumentMut, _diags: &mut Vec<Diag>) {
    doc["schema"] = toml_edit::value(12i64);
}

/// Schema 12 to 13: stamps the new schema; no key was renamed. The implemented preview features,
/// plugin runtime, virtual actions and synthetic structures become defaults; explicit values in
/// the file (including explicit `false`) are kept unchanged. `learned_weights` stays off because
/// no qualified pack is bundled.
fn migrate_12_to_13(doc: &mut DocumentMut, _diags: &mut Vec<Diag>) {
    doc["schema"] = toml_edit::value(13i64);
}

/// Schema 13 to 14 (ADR-0040 §2.9, W-2): stamps the new schema; no key was renamed. The new
/// `[webbridge] enabled` key keeps its false default (two-key consent; preview off).
fn migrate_13_to_14(doc: &mut DocumentMut, _diags: &mut Vec<Diag>) {
    doc["schema"] = toml_edit::value(14i64);
}

/// Run the chain on a saved document: returns the schema it was upgraded from, if it declared
/// an older one. Callers have already refused a newer schema (SV-3).
pub(crate) fn migrate_for_save(doc: &mut DocumentMut, diags: &mut Vec<Diag>) -> Option<u32> {
    let declared = doc.get("schema").and_then(Item::as_integer)?;
    let declared = u32::try_from(declared).ok().filter(|n| *n >= 1)?;
    if declared >= SCHEMA {
        return None;
    }
    migrate_with(doc, declared, MIGRATIONS, diags);
    Some(declared)
}

/// Run `chain` from `from` up to `SCHEMA` on `doc`.
pub(crate) fn migrate_with(
    doc: &mut DocumentMut,
    from: u32,
    chain: &[Migration],
    diags: &mut Vec<Diag>,
) {
    let start = usize::try_from(from.saturating_sub(1)).unwrap_or(usize::MAX);
    for step in chain.iter().skip(start) {
        step(doc, diags);
    }
}

/// Returns migrated text when the file declares an older schema.
fn migrate_text(
    text: &str,
    doc: &Document<&str>,
    diags: &mut Vec<Diag>,
    out: &mut Loaded,
) -> Option<String> {
    let declared = declared_schema(doc, diags, out);
    if declared >= SCHEMA {
        return None;
    }
    let mut m: DocumentMut = text.parse().ok()?;
    migrate_with(&mut m, declared, MIGRATIONS, diags);
    out.schema = SCHEMA;
    Some(m.to_string())
}

fn declared_schema(doc: &Document<&str>, diags: &mut Vec<Diag>, out: &mut Loaded) -> u32 {
    let Some(item) = doc.as_table().get("schema") else {
        // SV-1: absent means current.
        return SCHEMA;
    };
    match item.as_integer() {
        Some(n) if n >= 1 => {
            let n32 = u32::try_from(n).unwrap_or(u32::MAX);
            out.schema = n32.min(SCHEMA);
            if n32 > SCHEMA {
                out.newer_schema = true;
                diags.push(Diag::warning(
                    "schema",
                    span_of(item),
                    DiagMsg::NewerSchema {
                        found: n,
                        supported: SCHEMA,
                    },
                ));
                return SCHEMA;
            }
            n32
        }
        Some(_) | None => {
            diags.push(Diag::error("schema", span_of(item), DiagMsg::BadSchema));
            SCHEMA
        }
    }
}

fn read_document(doc: &Document<&str>, out: &mut Loaded, diags: &mut Vec<Diag>) -> Vec<LayerEntry> {
    let root = doc.as_table();
    let quiet = out.newer_schema;
    let mut user_entries = Vec::new();

    for (key, item) in root {
        match key {
            // `[ext.<id>]` is validated against the installed extension schemas once the config
            // task has loaded them (ADR-0016 PK-1); it is not an unknown section here.
            "schema" | "ext" => {}
            "keymap" => user_entries = read_keymap_section(item, out, diags, quiet),
            "input" => read_input_section(item, out, diags, quiet),
            s if sections().any(|x| x == s) => {
                read_section(s, item, out, diags, quiet);
            }
            other => {
                if !quiet {
                    diags.push(Diag::warning(
                        other,
                        span_of(item),
                        DiagMsg::UnknownKey {
                            suggestion: did_you_mean(
                                other,
                                sections().chain(["schema", "keymap", "ext", "input"]),
                            ),
                        },
                    ));
                }
            }
        }
    }
    user_entries
}

fn read_input_section(item: &Item, out: &mut Loaded, diags: &mut Vec<Diag>, quiet: bool) {
    let Some(table) = item.as_table_like() else {
        diags.push(Diag::error(
            "input",
            span_of(item),
            DiagMsg::WrongType {
                expected: "a table",
            },
        ));
        return;
    };
    for (key, value) in table.iter() {
        if key != "profile" {
            if !quiet {
                diags.push(Diag::warning(
                    format!("input.{key}"),
                    span_of(value),
                    DiagMsg::UnknownKey {
                        suggestion: did_you_mean(key, ["profile"]),
                    },
                ));
            }
            continue;
        }
        let Some(tables) = value.as_array_of_tables() else {
            diags.push(Diag::error(
                "input.profile",
                span_of(value),
                DiagMsg::WrongType {
                    expected: "an array of tables",
                },
            ));
            continue;
        };
        for (i, entry) in tables.iter().enumerate() {
            read_input_profile(entry, i, out, diags, quiet);
        }
    }
}

fn read_input_profile(
    table: &toml_edit::Table,
    i: usize,
    out: &mut Loaded,
    diags: &mut Vec<Diag>,
    quiet: bool,
) {
    let path = format!("input.profile[{}]", i + 1);
    let index = i + 1;
    let invalid = |why: &'static str, span: Option<(u32, u32)>, diags: &mut Vec<Diag>| {
        diags.push(Diag::error(
            path.clone(),
            span,
            DiagMsg::InputProfileInvalid { index, why },
        ));
    };
    for (key, value) in table {
        if !matches!(key, "site" | "app" | "mode") && !quiet {
            diags.push(Diag::warning(
                format!("{path}.{key}"),
                span_of(value),
                DiagMsg::UnknownKey {
                    suggestion: did_you_mean(key, ["site", "app", "mode"]),
                },
            ));
        }
    }
    let field = |key: &str| table.get(key);
    let (site, app, mode) = (field("site"), field("app"), field("mode"));
    let key = match (site, app) {
        (Some(site), None) => {
            let Some(text) = site.as_str() else {
                invalid("site must be a string", span_of(site), diags);
                return;
            };
            let Some(origin) = parse_origin(text) else {
                invalid("site is not an http or https origin", span_of(site), diags);
                return;
            };
            ProfileKey::Site(origin)
        }
        (None, Some(app)) => {
            let Some(text) = app.as_str() else {
                invalid("app must be a string", span_of(app), diags);
                return;
            };
            let Some(key) = ProfileKey::app(text) else {
                invalid("app is not a valid identity", span_of(app), diags);
                return;
            };
            key
        }
        (Some(_), Some(_)) | (None, None) => {
            invalid(
                "expected exactly one of site or app",
                span_of_table(table),
                diags,
            );
            return;
        }
    };
    let mode = match mode {
        None => {
            invalid("missing mode", span_of_table(table), diags);
            return;
        }
        Some(value) => {
            let Some(text) = value.as_str() else {
                invalid("mode must be a string", span_of(value), diags);
                return;
            };
            let Some(mode) = InputMode::parse(text) else {
                invalid("unknown mode", span_of(value), diags);
                return;
            };
            mode
        }
    };
    if out.input_profiles.insert(key, mode).is_some() && !quiet {
        diags.push(Diag::warning(
            path,
            span_of_table(table),
            DiagMsg::InputProfileDuplicate { index },
        ));
    }
}

fn read_section(section: &str, item: &Item, out: &mut Loaded, diags: &mut Vec<Diag>, quiet: bool) {
    let Some(t) = item.as_table_like() else {
        diags.push(Diag::error(
            section,
            span_of(item),
            DiagMsg::WrongType {
                expected: "a table",
            },
        ));
        return;
    };
    for (key, v) in t.iter() {
        let Some(def) = SETTINGS
            .iter()
            .find(|d| d.section == section && d.key == key)
        else {
            if !quiet {
                diags.push(Diag::warning(
                    format!("{section}.{key}"),
                    span_of(v),
                    DiagMsg::UnknownKey {
                        suggestion: did_you_mean(
                            key,
                            SETTINGS
                                .iter()
                                .filter(|d| d.section == section)
                                .map(|d| d.key),
                        ),
                    },
                ));
            }
            continue;
        };
        if let Some(key) = KeyId::of(def.section, def.key) {
            apply_key(key, v, out, diags);
        }
    }
}

/// Read one schema row's TOML value as a typed [`Value`], reporting problems; `None` keeps the
/// default (CV-1). Shared by the global file and the profile files (PK-1: same type and range).
pub(crate) fn parse_value(
    key: KeyId,
    v: &Item,
    path: &str,
    diags: &mut Vec<Diag>,
) -> Option<Value> {
    let def = key.def();
    let wrong = |expected: &'static str, diags: &mut Vec<Diag>| {
        diags.push(Diag::error(
            path,
            span_of(v),
            DiagMsg::WrongType { expected },
        ));
    };
    match (def.section, def.key, def.ty) {
        ("braille", "table", _) => {
            let Some(text) = v.as_str() else {
                wrong("a string", diags);
                return None;
            };
            let (_, issues) = gorca_braille::tables::TableOverride::parse(
                text,
                &gorca_braille::LangTag::default(),
            );
            if !issues.is_empty() {
                for issue in issues {
                    diags.push(Diag::error(
                        path,
                        span_of(v),
                        DiagMsg::Other(issue.to_string()),
                    ));
                }
                return None;
            }
            Some(Value::Str(text.to_owned()))
        }
        ("keyboard", "modifiers", _) => read_modifiers(v, path, diags).map(Value::StrList),
        ("speech", "caps", _) => read_caps(v, path, diags)
            .map(|c| Value::StrList(c.names().into_iter().map(str::to_owned).collect())),
        ("speech", "voices", _) => read_lang_voices(v, path, diags).map(Value::StrList),
        ("editing", "boundary", _) => read_boundary(v, path, diags)
            .map(|m| Value::StrList(m.names().into_iter().map(str::to_owned).collect())),
        ("sources", "accesskit_socket", _) => {
            let Some(text) = v.as_str() else {
                wrong("a string", diags);
                return None;
            };
            if let Some(problem) = socket_path_problem(text) {
                diags.push(Diag::error(
                    path,
                    span_of(v),
                    DiagMsg::Other(format!("invalid socket path: {problem}")),
                ));
                return None;
            }
            Some(Value::Str(text.to_owned()))
        }
        (_, _, SettingType::Bool) => {
            let b = v.as_bool();
            if b.is_none() {
                wrong("true or false", diags);
            }
            b.map(Value::Bool)
        }
        (_, _, SettingType::Int { min, max }) => read_int(v, path, min, max, diags).map(Value::Int),
        (_, _, SettingType::Enum(names)) => {
            let Some(text) = v.as_str() else {
                wrong("a string", diags);
                return None;
            };
            let name = enum_name(key, text);
            if name.is_none() {
                diags.push(Diag::error(
                    path,
                    span_of(v),
                    DiagMsg::UnknownEnum {
                        value: text.to_owned(),
                        allowed: names,
                    },
                ));
            }
            name.map(|n| Value::Str(n.to_owned()))
        }
        (_, _, SettingType::Str) => {
            let s = v.as_str();
            if s.is_none() {
                wrong("a string", diags);
            }
            s.map(|x| Value::Str(x.to_owned()))
        }
        (_, _, SettingType::StrList) => read_str_list(v, path, diags).map(Value::StrList),
        (_, _, SettingType::Map(_)) => {
            let Some(t) = v.as_table_like() else {
                wrong("a table of true or false", diags);
                return None;
            };
            let mut m = std::collections::BTreeMap::new();
            for (name, item) in t.iter() {
                match item.as_bool() {
                    Some(b) => {
                        m.insert(name.to_owned(), b);
                    }
                    None => diags.push(Diag::error(
                        format!("{path}.{name}"),
                        span_of(item),
                        DiagMsg::WrongType {
                            expected: "true or false",
                        },
                    )),
                }
            }
            Some(Value::Map(m))
        }
    }
}

fn apply_key(key: KeyId, v: &Item, out: &mut Loaded, diags: &mut Vec<Diag>) {
    let path = key.def().path();
    if let Some(val) = parse_value(key, v, &path, diags)
        && set_value(&mut out.settings, key, &val)
    {
        let _ = out.patch.set(key, val);
    }
}

fn read_int(v: &Item, path: &str, min: i64, max: i64, diags: &mut Vec<Diag>) -> Option<i64> {
    let Some(n) = v.as_integer() else {
        diags.push(Diag::error(
            path,
            span_of(v),
            DiagMsg::WrongType {
                expected: "a whole number",
            },
        ));
        return None;
    };
    let used = n.clamp(min, max);
    if used != n {
        diags.push(Diag::error(
            path,
            span_of(v),
            DiagMsg::OutOfRange {
                value: n,
                min,
                max,
                used,
            },
        ));
    }
    Some(used)
}

/// A list of non-empty strings, at most 32 of them.
fn read_str_list(v: &Item, path: &str, diags: &mut Vec<Diag>) -> Option<Vec<String>> {
    let Some(arr) = v.as_array() else {
        diags.push(Diag::error(
            path,
            span_of(v),
            DiagMsg::WrongType {
                expected: "a list of strings",
            },
        ));
        return None;
    };
    let mut out: Vec<String> = Vec::new();
    for e in arr {
        match e.as_str() {
            Some(x) if !x.is_empty() && out.len() < 32 => out.push(x.to_owned()),
            Some(_) | None => diags.push(Diag::error(
                path,
                e.span().map(|r| (clamp_u32(r.start), clamp_u32(r.end))),
                DiagMsg::WrongType {
                    expected: "a non-empty string",
                },
            )),
        }
    }
    Some(out)
}

/// `speech.voices`: a list of `"lang=voice"` entries. An invalid entry reports a problem and
/// keeps the default list, so a typo never silently drops the mapping.
fn read_lang_voices(v: &Item, path: &str, diags: &mut Vec<Diag>) -> Option<Vec<String>> {
    let Some(arr) = v.as_array() else {
        diags.push(Diag::error(
            path,
            span_of(v),
            DiagMsg::WrongType {
                expected: "a list of \"lang=voice\" strings",
            },
        ));
        return None;
    };
    let mut out = Vec::with_capacity(arr.len());
    let mut bad = false;
    for e in arr {
        let span = e.span().map(|r| (clamp_u32(r.start), clamp_u32(r.end)));
        let entry = e.as_str().and_then(parse_lang_voice);
        match entry {
            Some((lang, voice)) if out.len() < 32 => {
                out.push(format!("{lang}={voice}"));
            }
            Some(_) => {
                bad = true;
                diags.push(Diag::error(
                    path,
                    span,
                    DiagMsg::Other("more than 32 speech voices".to_owned()),
                ));
            }
            None => {
                bad = true;
                diags.push(Diag::error(
                    path,
                    span,
                    DiagMsg::WrongType {
                        expected: "an \"lang=voice\" entry",
                    },
                ));
            }
        }
    }
    (!bad).then_some(out)
}

/// `speech.caps`: a list of `pitch`, `sound` and `word` (any case). A single string still reads
/// (those three and the old `say` and `off`). Anything invalid (a wrong type, an unknown name)
/// reports a problem and keeps the default, so a typo never silences the indication; `[]` and
/// `"off"` turn it off on purpose.
fn read_caps(v: &Item, path: &str, diags: &mut Vec<Diag>) -> Option<Caps> {
    let mut caps = Caps::OFF;
    let mut bad = false;
    let mut name = |text: Option<&str>, span: Option<(u32, u32)>, diags: &mut Vec<Diag>| {
        let known = text.is_some_and(|t| caps.add(&t.to_ascii_lowercase()));
        if known {
            return;
        }
        bad = true;
        diags.push(Diag::error(
            path,
            span,
            match text {
                Some(t) => DiagMsg::UnknownEnum {
                    value: t.to_owned(),
                    allowed: Caps::NAMES,
                },
                None => DiagMsg::WrongType {
                    expected: "a list of strings",
                },
            },
        ));
    };
    if let Some(arr) = v.as_array() {
        for e in arr {
            let span = e.span().map(|r| (clamp_u32(r.start), clamp_u32(r.end)));
            name(e.as_str(), span, diags);
        }
    } else {
        name(v.as_str(), span_of(v), diags);
    }
    if bad {
        return None;
    }
    if caps.sound {
        diags.push(Diag::warning(
            path,
            span_of(v),
            DiagMsg::Other(
                "\"sound\" plays as an audio cue only on a speech server with overlapping cues (voicego); speech-dispatcher drops it; the other options work"
                    .to_owned(),
            ),
        ));
    }
    Some(caps)
}

/// `editing.boundary`: a list of `cue`, `say` and `repeat`, or one of the strings `off`, `cue`,
/// `say`, `cue+say`, `repeat`.
fn read_boundary(v: &Item, path: &str, diags: &mut Vec<Diag>) -> Option<BoundaryMode> {
    let mut mode = BoundaryMode::OFF;
    let mut bad = false;
    let mut name = |text: Option<&str>, span: Option<(u32, u32)>, diags: &mut Vec<Diag>| {
        if text.is_some_and(|t| mode.add(&t.to_ascii_lowercase())) {
            return;
        }
        bad = true;
        diags.push(Diag::error(
            path,
            span,
            match text {
                Some(t) => DiagMsg::UnknownEnum {
                    value: t.to_owned(),
                    allowed: BoundaryMode::NAMES,
                },
                None => DiagMsg::WrongType {
                    expected: "a list of strings",
                },
            },
        ));
    };
    if let Some(arr) = v.as_array() {
        for e in arr {
            let span = e.span().map(|r| (clamp_u32(r.start), clamp_u32(r.end)));
            name(e.as_str(), span, diags);
        }
    } else {
        name(v.as_str(), span_of(v), diags);
    }
    (!bad).then_some(mode)
}

fn read_modifiers(v: &Item, path: &str, diags: &mut Vec<Diag>) -> Option<Vec<String>> {
    let Some(arr) = v.as_array() else {
        diags.push(Diag::error(
            path,
            span_of(v),
            DiagMsg::WrongType {
                expected: "a list of key names",
            },
        ));
        return None;
    };
    let mut out: Vec<String> = Vec::new();
    for e in arr {
        let Some(name) = e.as_str() else {
            diags.push(Diag::error(
                path,
                e.span().map(|r| (clamp_u32(r.start), clamp_u32(r.end))),
                DiagMsg::WrongType {
                    expected: "a key name string",
                },
            ));
            continue;
        };
        match KNOWN_MODIFIERS
            .iter()
            .find(|k| k.eq_ignore_ascii_case(name))
        {
            Some(k) => {
                if !out.iter().any(|o| o == k) {
                    out.push((*k).to_owned());
                }
            }
            None => diags.push(Diag::error(
                path,
                e.span().map(|r| (clamp_u32(r.start), clamp_u32(r.end))),
                DiagMsg::UnknownEnum {
                    value: name.to_owned(),
                    allowed: "Insert, KP_Insert or Caps_Lock",
                },
            )),
        }
    }
    if out.is_empty() {
        diags.push(Diag::error(
            path,
            span_of(v),
            DiagMsg::Other("no valid modifier left, using the default".to_owned()),
        ));
        return None;
    }
    Some(out)
}

/// `[keymap.<context>]` tables of the user file, in file order.
fn read_keymap_section(
    item: &Item,
    out: &mut Loaded,
    diags: &mut Vec<Diag>,
    quiet: bool,
) -> Vec<LayerEntry> {
    let mut entries = Vec::new();
    let Some(t) = item.as_table_like() else {
        diags.push(Diag::error(
            "keymap",
            span_of(item),
            DiagMsg::WrongType {
                expected: "a table",
            },
        ));
        return entries;
    };
    for (key, v) in t.iter() {
        if key == "replace_preset" {
            if let Some(k) = KeyId::of("keymap", "replace_preset") {
                apply_key(k, v, out, diags);
            }
            continue;
        }
        if let Some(driver) = key.strip_prefix("brl:") {
            read_driver_section(driver, v, &mut entries, diags, quiet);
            continue;
        }
        let Some(ctx) = ContextName::parse(key) else {
            if !quiet {
                diags.push(Diag::warning(
                    format!("keymap.{key}"),
                    span_of(v),
                    if key.starts_with("app:") || v.is_table_like() && key.contains(':') {
                        DiagMsg::Other("application contexts need extensions, ignored".to_owned())
                    } else {
                        DiagMsg::UnknownContext
                    },
                ));
            }
            continue;
        };
        collect_context(ctx, v, &mut entries, diags);
    }
    entries
}

/// `[keymap."brl:<driver>".<context>]`: a per-display-driver braille layer (ADR-0009 §10.3).
fn read_driver_section(
    driver: &str,
    v: &Item,
    entries: &mut Vec<LayerEntry>,
    diags: &mut Vec<Diag>,
    quiet: bool,
) {
    let lower = driver.to_ascii_lowercase();
    let valid = !lower.is_empty()
        && lower.len() <= 32
        && lower
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'));
    if !valid {
        if !quiet {
            diags.push(Diag::warning(
                format!("keymap.{driver}"),
                span_of(v),
                DiagMsg::Other("invalid braille driver code, ignored".to_owned()),
            ));
        }
        return;
    }
    let Some(t) = v.as_table_like() else {
        diags.push(Diag::error(
            format!("keymap.brl:{lower}"),
            span_of(v),
            DiagMsg::WrongType {
                expected: "a table",
            },
        ));
        return;
    };
    for (key, ctx_item) in t.iter() {
        let Some(ctx) = ContextName::parse(key) else {
            if !quiet {
                diags.push(Diag::warning(
                    format!("keymap.brl:{lower}.{key}"),
                    span_of(ctx_item),
                    DiagMsg::UnknownContext,
                ));
            }
            continue;
        };
        collect_context_driver(ctx, &lower, ctx_item, entries, diags);
    }
}

fn collect_context_driver(
    ctx: ContextName,
    driver: &str,
    v: &Item,
    entries: &mut Vec<LayerEntry>,
    diags: &mut Vec<Diag>,
) {
    let Some(t) = v.as_table_like() else {
        diags.push(Diag::error(
            format!("keymap.brl:{driver}.{}", ctx.name()),
            span_of(v),
            DiagMsg::WrongType {
                expected: "a table",
            },
        ));
        return;
    };
    for (chord, cmd) in t.iter() {
        match cmd.as_str() {
            Some(c) => entries.push(LayerEntry {
                ctx,
                chord_text: chord.to_owned(),
                command: c.to_owned(),
                span: span_of(cmd),
                driver: Some(Box::from(driver)),
            }),
            None => diags.push(Diag::error(
                format!("keymap.brl:{driver}.{}.\"{chord}\"", ctx.name()),
                span_of(cmd),
                DiagMsg::WrongType {
                    expected: "a command name",
                },
            )),
        }
    }
}

fn collect_context(
    ctx: ContextName,
    v: &Item,
    entries: &mut Vec<LayerEntry>,
    diags: &mut Vec<Diag>,
) {
    let Some(t) = v.as_table_like() else {
        diags.push(Diag::error(
            format!("keymap.{}", ctx.name()),
            span_of(v),
            DiagMsg::WrongType {
                expected: "a table",
            },
        ));
        return;
    };
    for (chord, cmd) in t.iter() {
        match cmd.as_str() {
            Some(c) => entries.push(LayerEntry {
                ctx,
                chord_text: chord.to_owned(),
                command: c.to_owned(),
                span: span_of(cmd),
                driver: None,
            }),
            None => diags.push(Diag::error(
                format!("keymap.{}.\"{chord}\"", ctx.name()),
                span_of(cmd),
                DiagMsg::WrongType {
                    expected: "a command name",
                },
            )),
        }
    }
}

/// Preset layer (unless `replace_preset`), then the user layer.
fn build_keymap(
    out: &mut Loaded,
    user_entries: Vec<LayerEntry>,
    presets: &Presets,
    diags: &mut Vec<Diag>,
) {
    let mut map = ResolvedKeymap::default();
    if !out.settings.keyboard.replace_preset {
        let texts = [
            presets.get(out.settings.keyboard.preset, out.settings.keyboard.layout),
            presets.braille,
        ];
        for text in texts {
            let mut preset_diags = Vec::new();
            match Document::parse(text) {
                Ok(doc) => {
                    let entries = preset_entries(&doc, &mut preset_diags);
                    merge_layer(&mut map, entries, "preset", &mut preset_diags);
                }
                Err(e) => preset_diags.push(Diag::error(
                    "preset",
                    None,
                    DiagMsg::Syntax(format!("built-in preset is invalid: {}", e.message())),
                )),
            }
            // A diagnostic here is a bug in a shipped file: the test suite keeps this list empty.
            // At runtime the preset diagnostics are still reported, never hidden.
            for mut d in preset_diags {
                d.span = None;
                d.path = format!("preset.{}", d.path);
                diags.push(d);
            }
        }
    }
    merge_layer(&mut map, user_entries, "user", diags);
    out.keymap = map;
}

fn preset_entries(doc: &Document<&str>, diags: &mut Vec<Diag>) -> Vec<LayerEntry> {
    let mut entries = Vec::new();
    let Some(km) = doc.as_table().get("keymap").and_then(Item::as_table_like) else {
        return entries;
    };
    for (key, v) in km.iter() {
        if let Some(driver) = key.strip_prefix("brl:") {
            read_driver_section(driver, v, &mut entries, diags, false);
        } else if let Some(ctx) = ContextName::parse(key) {
            collect_context(ctx, v, &mut entries, diags);
        }
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diag::Severity;
    use crate::{Backend, Layout, Preset, WordLevel};

    fn load_text(t: &str) -> Loaded {
        load(Some(t), &Presets::builtin())
    }

    #[test]
    fn missing_file_is_all_defaults_without_a_problem() {
        let l = load(None, &Presets::builtin());
        assert_eq!(l.settings, Settings::default());
        assert!(l.diags.is_empty(), "{:?}", l.diags);
        assert!(l.file_ok);
        assert_eq!(l.schema, SCHEMA);
    }

    #[test]
    fn minimal_hand_written_files_are_valid() {
        let l = load_text("[speech]\nrate = 70\n");
        assert_eq!(l.settings.speech.rate, 70);
        assert!(l.diags.is_empty(), "{:?}", l.diags);
        assert!(!l.newer_schema);
    }

    #[test]
    fn one_bad_key_does_not_invalidate_the_others() {
        let l = load_text(
            "[speech]\nrate = \"fast\"\npitch = 60\nvolume = 400\n[echo]\ntyped_words = 3\ntyped_characters = false\n",
        );
        assert_eq!(l.settings.speech.rate, 50, "wrong type: default");
        assert_eq!(l.settings.speech.pitch, 60);
        assert_eq!(l.settings.speech.volume, 100, "clamped to the maximum");
        assert!(!l.settings.echo.typed_words);
        assert!(!l.settings.echo.typed_characters);
        assert_eq!(l.diags.len(), 3, "{:?}", l.diags);
        assert!(l.diags.iter().all(|d| d.severity == Severity::Error));
        assert!(l.file_ok);
    }

    #[test]
    fn unknown_keys_and_sections_get_did_you_mean() {
        let l = load_text("[speech]\nvolum = 5\n[keybord]\nx = 1\n");
        let msgs: Vec<_> = l.diags.iter().map(ToString::to_string).collect();
        assert!(
            msgs.iter()
                .any(|m| m.contains("speech.volum") && m.contains("did you mean `volume`")),
            "{msgs:?}"
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("keybord") && m.contains("keyboard")),
            "{msgs:?}"
        );
    }

    #[test]
    fn unknown_enum_values_fall_back_with_a_diagnostic() {
        let l = load_text("[keyboard]\npreset = \"emacs\"\nlayout = \"laptop\"\n");
        assert_eq!(l.settings.keyboard.preset, Preset::Nvda);
        assert_eq!(l.settings.keyboard.layout, Layout::Laptop);
        assert_eq!(l.diags.len(), 1);
    }

    #[test]
    fn syntax_errors_give_defaults_and_a_span() {
        let text = "[speech]\nrate = = 5\n";
        let l = load_text(text);
        assert!(!l.file_ok);
        assert_eq!(l.settings, Settings::default());
        assert_eq!(l.diags.len(), 1);
        let (line, _) = l.diags[0].line_col(text).unwrap();
        assert_eq!(line, 2);
    }

    #[test]
    fn oversized_and_binary_inputs_never_panic() {
        let big = "#".repeat(MAX_FILE_BYTES + 1);
        let l = load_text(&big);
        assert!(!l.file_ok);
        assert_eq!(l.diags.len(), 1);
        for junk in [
            "\u{0}\u{1}",
            "[[[[",
            "a = ",
            "= 1",
            "[a.b.c]\nx=[1,{y=2}]",
            "schema = -3",
            "[keymap]\nglobal = 4",
        ] {
            let l = load_text(junk);
            assert!(l.settings.speech.rate <= 100);
        }
    }

    #[test]
    fn schema_rules() {
        // SV-1: absent is current.
        assert_eq!(load_text("").schema, SCHEMA);
        // SV-3: newer: known keys honoured, unknown ignored with one diagnostic.
        let l = load_text("schema = 15\n[speech]\nrate = 61\nfuture = 1\n[future]\nx = 1\n");
        assert!(l.newer_schema);
        assert_eq!(l.settings.speech.rate, 61);
        assert_eq!(l.diags.len(), 1, "{:?}", l.diags);
        assert!(matches!(
            l.diags[0].msg,
            DiagMsg::NewerSchema { found: 15, .. }
        ));
        // Nonsense schema values are reported and treated as current.
        let l = load_text("schema = 0\n");
        assert!(matches!(l.diags[0].msg, DiagMsg::BadSchema));
        assert!(!l.newer_schema);
    }

    #[test]
    fn migration_chain_runs_each_step_in_order() {
        fn m1(d: &mut DocumentMut, _: &mut Vec<Diag>) {
            d["a"] = toml_edit::value(1);
        }
        fn m2(d: &mut DocumentMut, _: &mut Vec<Diag>) {
            let a = d["a"].as_integer().unwrap_or(0);
            d["a"] = toml_edit::value(a + 10);
        }
        let mut doc: DocumentMut = "".parse().unwrap();
        migrate_with(&mut doc, 1, &[m1, m2], &mut Vec::new());
        assert_eq!(doc["a"].as_integer(), Some(11));
        let mut doc: DocumentMut = "a = 5".parse().unwrap();
        migrate_with(&mut doc, 2, &[m1, m2], &mut Vec::new());
        assert_eq!(
            doc["a"].as_integer(),
            Some(15),
            "starts at the declared version"
        );
    }

    #[test]
    fn user_keymap_layers_over_the_preset() {
        let l = load_text(
            "[keymap.global]\n\"gorca+w\" = \"info.window_title\"\n\"gorca+F12\" = \"none\"\n",
        );
        let g = l.keymap.table(ContextName::Global).unwrap();
        let w = crate::ChordSpec::parse("gorca+w").unwrap();
        assert_eq!(g[&w].as_deref(), Some("info.window_title"));
        let f12 = crate::ChordSpec::parse("gorca+F12").unwrap();
        assert_eq!(g[&f12], None, "unbound by the user");
        assert!(g.len() > 5, "the preset is still there");
    }

    #[test]
    fn replace_preset_starts_from_an_empty_keymap() {
        let l = load_text(
            "[keymap]\nreplace_preset = true\n[keymap.global]\n\"gorca+w\" = \"info.window_title\"\n",
        );
        assert_eq!(l.keymap.table(ContextName::Global).unwrap().len(), 1);
    }

    #[test]
    fn app_contexts_are_ignored_until_extensions_exist() {
        let l = load_text("[keymap.\"app:firefox\".browse]\n\"j\" = \"x\"\n");
        assert_eq!(l.diags.len(), 1);
        assert!(l.diags[0].to_string().contains("extensions"));
    }

    #[test]
    fn braille_preset_is_loaded_and_user_rows_layer_over_it() {
        let l = load_text("");
        let g = l.keymap.table(ContextName::Global).unwrap();
        let pan = crate::ChordSpec::parse("brl+pan_left").unwrap();
        assert_eq!(g[&pan].as_deref(), Some("braille.pan_left"));
        let line_up = crate::ChordSpec::parse("brl+line_up").unwrap();
        assert_eq!(g[&line_up].as_deref(), Some("review.above"));
        let b = l.keymap.table(ContextName::Browse).unwrap();
        assert_eq!(b[&line_up].as_deref(), Some("browse.cursor_prev_line"));
        assert!(l.diags.is_empty(), "{:?}", l.diags);
        let l = load_text(
            "[keymap.global]\n\"brl+pan_left\" = \"none\"\n[keymap.browse]\n\"brl+pan_right\" = \"braille.pan_right\"\n",
        );
        assert!(l.diags.is_empty(), "{:?}", l.diags);
        assert_eq!(
            l.keymap.table(ContextName::Global).unwrap()[&pan],
            None,
            "a user tombstone overrides the braille preset"
        );
        let pan_right = crate::ChordSpec::parse("brl+pan_right").unwrap();
        assert_eq!(
            l.keymap.table(ContextName::Browse).unwrap()[&pan_right].as_deref(),
            Some("braille.pan_right")
        );
    }

    #[test]
    fn braille_driver_tables_parse_and_validate() {
        let l = load_text(
            "[keymap.\"brl:vr\".global]\n\"brl+top\" = \"review.top\"\n\"gorca+t\" = \"info.window_title\"\n",
        );
        assert_eq!(l.diags.len(), 1, "{:?}", l.diags);
        assert_eq!(l.diags[0].severity, Severity::Error);
        let top = crate::ChordSpec::parse("brl+top").unwrap();
        assert_eq!(
            l.keymap.driver_table("vr", ContextName::Global).unwrap()[&top].as_deref(),
            Some("review.top")
        );
        assert!(
            !l.keymap
                .driver_table("vr", ContextName::Global)
                .unwrap()
                .contains_key(&crate::ChordSpec::parse("gorca+t").unwrap())
        );
        // Driver codes normalise to lower case; a bad one is ignored.
        let l = load_text("[keymap.\"brl:FS\".global]\n\"brl+top\" = \"review.top\"\n");
        assert!(l.diags.is_empty(), "{:?}", l.diags);
        assert!(l.keymap.driver_table("fs", ContextName::Global).is_some());
        let l = load_text("[keymap.\"brl:bad driver\".global]\n\"brl+top\" = \"review.top\"\n");
        assert_eq!(l.diags.len(), 1, "{:?}", l.diags);
        assert!(l.diags[0].to_string().contains("driver"));
        assert!(l.keymap.drivers.is_empty());
    }

    #[test]
    fn braille_settings_reject_bad_values_and_malformed_tables() {
        let l = load_text(
            "[braille]\ndisplay_size=200\ncursor=\"nope\"\ndots=\"7\"\ntable=\"en=../passwd\"\n",
        );
        assert_eq!(l.diags.len(), 4, "{:?}", l.diags);
        assert_eq!(
            l.settings.braille.display_size,
            gorca_braille::config::MAX_DISPLAY_SIZE
        );
        assert_eq!(
            l.settings.braille.cursor,
            gorca_braille::CursorStyle::Dots78
        );
        assert_eq!(l.settings.braille.dots, gorca_braille::DotsPolicy::Auto);
        assert_eq!(l.settings.braille.table, "auto");
        let l = load_text("[braille]\ncursor=\"blink\"\nstatus_cells=\"left\"\n");
        assert!(l.diags.is_empty(), "{:?}", l.diags);
        assert_eq!(l.settings.braille.cursor, gorca_braille::CursorStyle::Blink);
        assert_eq!(
            l.settings.braille.status_cells,
            gorca_braille::StatusCells::Left
        );
    }

    #[test]
    fn caps_reads_a_list_of_independent_options() {
        let c = |t: &str| load_text(t);
        let l = c("[speech]\ncaps = [\"pitch\", \"sound\", \"word\"]\n");
        assert!(
            l.diags
                .iter()
                .all(|d| d.severity == crate::Severity::Warning),
            "{:?}",
            l.diags
        );
        assert_eq!(l.settings.speech.caps.names(), ["pitch", "sound", "word"]);
        let l = c("[speech]\ncaps = [\"word\", \"sound\"]\n");
        assert_eq!(l.settings.speech.caps.names(), ["sound", "word"]);
        let l = c("[speech]\ncaps = []\n");
        assert!(l.diags.is_empty() && !l.settings.speech.caps.any());
        // The values of the old single-choice setting still read.
        let l = c("[speech]\ncaps = \"say\"\n");
        assert_eq!(l.settings.speech.caps.names(), ["word"]);
        let l = c("[speech]\ncaps = \"off\"\n");
        assert!(l.diags.is_empty() && !l.settings.speech.caps.any());
        let l = c("[speech]\ncaps = \"pitch\"\n");
        assert_eq!(l.settings.speech.caps, Caps::PITCH);
        // Names read in any case.
        let l = c("[speech]\ncaps = [\"Pitch\", \"WORD\"]\n");
        assert!(l.diags.is_empty(), "{:?}", l.diags);
        assert_eq!(l.settings.speech.caps.names(), ["pitch", "word"]);
        let l = c("[speech]\ncaps = \"Pitch\"\n");
        assert_eq!(l.settings.speech.caps, Caps::PITCH);
        // Anything invalid keeps the default and says so: indication is never silenced by a typo.
        for bad in ["3", "\"loud\"", "[\"lod\"]", "[\"pitch\", \"loud\"]", "[1]"] {
            let l = c(&format!("[speech]\ncaps = {bad}\n"));
            assert_eq!(l.diags.len(), 1, "{bad}: {:?}", l.diags);
            assert!(l.diags[0].to_string().contains("using the default"));
            assert_eq!(l.settings.speech.caps, Caps::PITCH, "{bad}");
        }
        let l = c("[speech]\ncaps = [\"pitch\", \"loud\"]\n");
        assert!(l.diags[0].to_string().contains("loud"));
    }

    #[test]
    fn sound_is_accepted_with_a_warning_about_backend_support() {
        let l = load_text("[speech]\ncaps = [\"pitch\", \"sound\"]\n");
        assert_eq!(l.diags.len(), 1);
        assert_eq!(l.diags[0].severity, crate::Severity::Warning);
        assert!(l.diags[0].to_string().contains("overlapping cues"));
        assert!(l.settings.speech.caps.sound && l.settings.speech.caps.pitch);
    }

    #[test]
    fn caps_pitch_change_is_a_percent() {
        let l = load_text("[speech]\ncaps_pitch_change = 12\n");
        assert_eq!(l.settings.speech.caps_pitch_change, 12);
        assert_eq!(Settings::default().speech.caps_pitch_change, 30);
        let l = load_text("[speech]\ncaps_pitch_change = 101\n");
        assert_eq!(l.diags.len(), 1);
    }

    #[test]
    fn editing_defaults_and_bad_values() {
        let d = Settings::default().editing;
        assert!(d.announce_clipboard);
        assert_eq!(d.boundary, BoundaryMode::CUE);
        assert_eq!(d.word, WordLevel::Auto);
        let l = load_text("[editing]\nboundary = \"loud\"\nword = \"huge\"\n");
        assert_eq!(l.diags.len(), 2, "{:?}", l.diags);
        assert_eq!(l.settings.editing, d);
    }

    #[test]
    fn report_clickable_defaults_on_and_a_bad_value_is_a_diagnostic() {
        // ADR-0028 2.2.1: the first `report.*` key, on by default (NVDA "Report if clickable").
        assert!(Settings::default().report.clickable);
        let l = load_text("[report]\nclickable = \"yes\"\n");
        assert_eq!(l.diags.len(), 1, "{:?}", l.diags);
        assert!(
            l.settings.report.clickable,
            "the default survives a bad value"
        );
        let l = load_text("[report]\nclickable = false\n");
        assert!(l.diags.is_empty(), "{:?}", l.diags);
        assert!(!l.settings.report.clickable);
        let l = load_text("[report]\nclickabel = false\n");
        assert_eq!(
            l.diags.len(),
            1,
            "an unknown key under [report] is reported"
        );
    }

    #[test]
    fn schema_three_keys_parse_and_reject_bad_values() {
        let l = load_text(
            "[speech]\ndictionaries=false\n[sounds]\nenabled=false\nmode=\"both\"\nerror=\"cue\"\nlock_keys=\"off\"\n[report]\nindentation=\"tones\"\nprogress=\"both\"\n[text]\ntab_width=4\n",
        );
        assert!(l.diags.is_empty(), "{:?}", l.diags);
        assert!(!l.settings.speech.dictionaries);
        assert!(!l.settings.sounds.enabled);
        assert_eq!(l.settings.sounds.mode, crate::SoundMode::Both);
        assert_eq!(l.settings.sounds.error, crate::SoundMode::Cue);
        assert_eq!(l.settings.sounds.lock_keys, crate::SoundMode::Off);
        assert_eq!(
            l.settings.report.indentation,
            crate::IndentationReport::Tones
        );
        assert_eq!(l.settings.report.progress, crate::ProgressReport::Both);
        assert_eq!(l.settings.text.tab_width, 4);
        let d = Settings::default();
        assert!(d.speech.dictionaries);
        assert!(d.sounds.enabled);
        assert_eq!(d.sounds.mode, crate::SoundMode::Speech);
        assert_eq!(d.sounds.error, crate::SoundMode::Speech);
        assert_eq!(d.sounds.lock_keys, crate::SoundMode::Speech);
        assert_eq!(d.report.indentation, crate::IndentationReport::Off);
        assert_eq!(d.report.progress, crate::ProgressReport::Off);
        assert_eq!(d.text.tab_width, 8);

        for bad in [
            "[speech]\ndictionaries=\"yes\"\n",
            "[sounds]\nenabled=1\n",
            "[sounds]\nmode=\"loud\"\n",
            "[sounds]\nerror=\"tone\"\n",
            "[sounds]\nlock_keys=\"none\"\n",
            "[report]\nindentation=\"tone\"\n",
            "[report]\nprogress=\"tones\"\n",
            "[text]\ntab_width=0\n",
            "[text]\ntab_width=33\n",
            "[text]\ntab_width=-1\n",
            "[text]\ntab_width=\"8\"\n",
        ] {
            let l = load_text(bad);
            assert_eq!(l.diags.len(), 1, "{bad}: {:?}", l.diags);
        }
    }

    #[test]
    fn every_setting_row_is_read() {
        // Setting every key to a non-default value must change `Settings`, so a row without a
        // matching arm in `apply_key` is caught.
        let text = "\
[keyboard]\npreset=\"orca\"\nlayout=\"laptop\"\nmodifiers=[\"Insert\"]\ncaps_lock_layout_guard=false\n\
multi_press_ms=300\ndouble_tap_guard_ms=20\ninterrupt=\"never\"\nstop_speech_on_control=false\npause_speech_on_shift=false\n\
[keymap]\nreplace_preset=true\n[speech]\nrate=10\npitch=11\nvolume=12\nrate_step=7\nvoice=\"x\"\nlanguage=\"ru\"\noutput_module=\"rhvoice\"\nbackend=\"ssip\"\npunctuation=\"all\"\ncaps=[\"word\"]\ncaps_pitch_change=10\nauto_switch=false\nvoices=[\"en=en-us\"]\ndictionaries=false\n\
[echo]\ntyped_characters=false\ntyped_words=true\ncommand_keys=true\ninserted_text=false\n\
[editing]\nannounce_clipboard=false\nboundary=[\"cue\",\"say\"]\nword=\"coarse\"\n[text]\nsay_all_moves_caret=false\ncaret_edge_ms=50\ncaret_late_ms=300\ntab_width=4\n[browse]\nsay_all_on_load=false\ndescription_pause=false\nhedge_inferred=true\naddon_input=false\nselection_model=\"native\"\n[report]\nclickable=false\naddon_keys=\"word\"\nposition=\"always\"\nlist_item_count=false\nindentation=\"both\"\nprogress=\"tone\"\nactions_hint=\"cue\"\nvirtual_buttons=false\ndestructive_warning=\"brief\"\nsynthetic_structure=false\nchooser_status=false\nchooser_timeout=false\nfind_wrap=false\nfind_count=false\nreview_follows=false\nreview_marks=false\naddon_found=false\naddon_changed=false\naddon_incompatible=false\nbraille=false\n[review]\nfocus_follows=false\ncaret_follows=false\nsimple=false\nmouse_follows=true\n\
[terminal]\nsettle_ms=40\nburst_lines=20\nprompt_markers=[\"> \"]\nprompt_regex=\"^x\"\nsecret_regex=\"y$\"\n[mouse]\nenabled=false\nitem_click=\"pointer\"\nif_covered=\"click\"\nannounce_move=false\n[plugins]\nenabled=false\nscheduler=\"sps\"\nplacement=\"off\"\nidle_lease=\"off\"\nsynthetic=false\n[vactions]\nenabled=false\npointer=false\n[sounds]\nenabled=false\nmode=\"cue\"\nerror=\"both\"\nlock_keys=\"off\"\n[verbosity]\nlevel=\"brief\"\nconfirmations=\"brief\"\n[security]\nsensitive_apps=[\"custom*\"]\n[braille]\nenabled=false\ndisplay_size=40\ntable=\"en=en-us-g2.ctb\"\ncomputer_braille=\"always\"\ndots=\"6\"\ncursor=\"blink\"\nstatus_cells=\"both\"\nrouting_keys=false\nfocus=false\nchange=false\nextended_keys=true\nverbosity=\"full\"\nflash=false\n[webbridge]\nenabled=true\n[experimental]\nrepresentation=false\nrelated=false\nsummaries=false\nmap_surface=false\nsemantic_graph=false\nsemantic_alternative=false\nexperience=false\nexperience_heuristics=false\nexperience_model=false\nexperience_map=false\nlearned_weights=true\n";
        let l = load_text(text);
        assert!(
            !l.diags.is_empty()
                && l.diags
                    .iter()
                    .all(|d| d.path == "experimental.learned_weights"),
            "{:?}",
            l.diags
        );
        let d = Settings::default();
        assert_ne!(l.settings.keyboard.preset, d.keyboard.preset);
        assert_ne!(l.settings.keyboard, d.keyboard);
        assert_ne!(l.settings.speech, d.speech);
        assert_ne!(l.settings.echo, d.echo);
        assert_ne!(l.settings.verbosity, d.verbosity);
        assert_eq!(l.settings.speech.rate_step, 7);
        assert_eq!(l.settings.keyboard.modifiers, ["Insert"]);
        assert_ne!(l.settings.text, d.text);
        assert_ne!(l.settings.browse, d.browse);
        assert!(!l.settings.report.clickable && d.report.clickable);
        assert_eq!(l.settings.report.position, crate::PositionReport::Always);
        assert!(!l.settings.report.list_item_count && d.report.list_item_count);
        assert!(!l.settings.browse.addon_input && d.browse.addon_input);
        assert_eq!(l.settings.report.addon_keys, crate::AddonKeysReport::Word);
        assert_eq!(d.report.addon_keys, crate::AddonKeysReport::Cue);
        assert_eq!(l.settings.terminal.settle_ms, 40);
        assert_eq!(l.settings.terminal.burst_lines, 20);
        assert_eq!(l.settings.terminal.prompt_markers, ["> "]);
        assert_eq!(l.settings.terminal.prompt_regex, "^x");
        assert_eq!(l.settings.terminal.secret_regex, "y$");
        assert_eq!(l.settings.speech.language, "ru");
        assert_eq!(l.settings.speech.output_module, "rhvoice");
        assert_eq!(l.settings.speech.backend, Backend::Ssip);
        assert!(!l.settings.speech.auto_switch);
        assert_eq!(
            l.settings.speech.voices,
            [("en".to_owned(), "en-us".to_owned())]
        );
        assert_eq!(
            l.settings.editing.boundary,
            BoundaryMode {
                cue: true,
                say: true,
                repeat: false
            }
        );
        assert_eq!(l.settings.editing.word, WordLevel::Coarse);
        assert!(!l.settings.editing.announce_clipboard);
        assert!(!l.settings.mouse.enabled);
        assert!(l.settings.webbridge.enabled);
        assert_eq!(l.settings.mouse.item_click, crate::ItemClick::Pointer);
        assert_eq!(l.settings.mouse.if_covered, crate::IfCoveredPolicy::Click);
        assert!(!l.settings.mouse.announce_move);
        assert_eq!(l.settings.plugins.scheduler, crate::PluginScheduler::Sps);
        assert_eq!(l.settings.plugins.placement, crate::PluginPlacement::Off);
        assert_eq!(l.settings.plugins.idle_lease, crate::PluginIdleLease::Off);
        assert!(!l.settings.plugins.enabled && d.plugins.enabled);
        assert!(!l.settings.plugins.synthetic && d.plugins.synthetic);
        assert!(!l.settings.report.synthetic_structure && d.report.synthetic_structure);
        assert!(!l.settings.vactions.enabled && d.vactions.enabled);
        assert!(!l.settings.vactions.pointer && d.vactions.pointer);
        assert!(!l.settings.speech.dictionaries);
        assert_eq!(l.settings.text.tab_width, 4);
        assert_eq!(
            l.settings.report.indentation,
            crate::IndentationReport::Both
        );
        assert_eq!(l.settings.report.progress, crate::ProgressReport::Tone);
        assert_eq!(l.settings.report.actions_hint, crate::ActionsHint::Cue);
        assert!(!l.settings.report.virtual_buttons);
        assert_eq!(
            l.settings.report.destructive_warning,
            crate::DestructiveWarning::Brief
        );
        assert!(!l.settings.report.chooser_status && d.report.chooser_status);
        assert!(!l.settings.report.chooser_timeout && d.report.chooser_timeout);
        assert!(!l.settings.report.find_wrap && d.report.find_wrap);
        assert!(!l.settings.report.find_count && d.report.find_count);
        assert!(!l.settings.report.review_follows && d.report.review_follows);
        assert!(!l.settings.report.review_marks && d.report.review_marks);
        assert!(!l.settings.report.addon_found && d.report.addon_found);
        assert!(!l.settings.report.addon_changed && d.report.addon_changed);
        assert!(!l.settings.report.addon_incompatible && d.report.addon_incompatible);
        assert_eq!(
            l.settings.browse.selection_model,
            crate::SelectionModel::Native
        );
        assert_eq!(d.browse.selection_model, crate::SelectionModel::Virtual);
        assert!(!l.settings.review.focus_follows && d.review.focus_follows);
        assert!(!l.settings.review.caret_follows && d.review.caret_follows);
        assert!(!l.settings.review.simple && d.review.simple);
        assert!(l.settings.review.mouse_follows && !d.review.mouse_follows);
        assert!(!l.settings.sounds.enabled);
        assert_eq!(l.settings.sounds.mode, crate::SoundMode::Cue);
        assert_eq!(l.settings.sounds.error, crate::SoundMode::Both);
        assert_eq!(l.settings.sounds.lock_keys, crate::SoundMode::Off);
        assert_eq!(l.settings.security.sensitive_apps, ["custom*"]);
        assert_ne!(l.settings.braille, d.braille);
        assert!(!l.settings.braille.enabled && d.braille.enabled);
        assert_eq!(l.settings.braille.display_size, 40);
        assert_eq!(l.settings.braille.table, "en=en-us-g2.ctb");
        assert_eq!(
            l.settings.braille.computer_braille,
            gorca_braille::ComputerBraille::Always
        );
        assert_eq!(l.settings.braille.dots, gorca_braille::DotsPolicy::Six);
        assert_eq!(l.settings.braille.cursor, gorca_braille::CursorStyle::Blink);
        assert_eq!(
            l.settings.braille.status_cells,
            gorca_braille::StatusCells::Both
        );
        assert!(!l.settings.braille.routing_keys && d.braille.routing_keys);
        assert!(!l.settings.braille.focus && d.braille.focus);
        assert!(!l.settings.braille.change && d.braille.change);
        assert!(l.settings.braille.extended_keys && !d.braille.extended_keys);
        assert_eq!(
            l.settings.braille.verbosity,
            gorca_braille::BrailleVerbosity::Full
        );
        assert!(!l.settings.braille.flash && d.braille.flash);
        assert!(!l.settings.report.braille && d.report.braille);
        let e = &l.settings.experimental;
        let de = &d.experimental;
        assert!(
            !e.representation
                && !e.related
                && !e.summaries
                && !e.map_surface
                && !e.semantic_graph
                && !e.semantic_alternative
                && !e.experience
                && !e.experience_heuristics
                && !e.experience_model
                && !e.experience_map
                && e.learned_weights
        );
        assert!(
            de.representation
                && de.related
                && de.summaries
                && de.map_surface
                && de.semantic_graph
                && de.semantic_alternative
                && de.experience
                && de.experience_heuristics
                && de.experience_model
                && de.experience_map
                && !de.learned_weights
        );
        assert_eq!(SETTINGS.len(), 129);
        let l = load_text("[extensions]\ndisabled = [\"demo\"]\n");
        assert_eq!(l.settings.extensions.disabled, ["demo"]);
    }

    #[test]
    fn speech_voices_reads_lang_voice_pairs_and_rejects_bad_entries() {
        let l = load_text(
            "[speech]\nvoices = [\"EN_us = English (America)\", \"ru=ru\"]\nauto_switch = false\n",
        );
        assert!(l.diags.is_empty(), "{:?}", l.diags);
        assert_eq!(
            l.settings.speech.voices,
            [
                ("en-us".to_owned(), "English (America)".to_owned()),
                ("ru".to_owned(), "ru".to_owned())
            ]
        );
        assert!(!l.settings.speech.auto_switch);
        assert!(
            !Settings::default().speech.auto_switch,
            "language switching is opt-in so the configured voice stays the default"
        );
        let l = load_text("[speech]\nauto_switch = true\n");
        assert!(l.diags.is_empty(), "{:?}", l.diags);
        assert!(l.settings.speech.auto_switch);
        for bad in [
            "[speech]\nvoices = \"en=en-us\"\n",
            "[speech]\nvoices = [\"noequals\"]\n",
            "[speech]\nvoices = [\"en=\"]\n",
            "[speech]\nvoices = [\"=en\"]\n",
            "[speech]\nvoices = [\"en us=en\"]\n",
            "[speech]\nvoices = [\"en=ba\td\"]\n",
        ] {
            let l = load_text(bad);
            assert!(!l.diags.is_empty(), "{bad}");
            assert!(l.settings.speech.voices.is_empty(), "{bad}");
        }
    }

    #[test]
    fn diagnostics_are_deterministic() {
        let t = "[speech]\nrate = \"x\"\nbogus = 1\n[nope]\n";
        let a = load_text(t);
        let b = load_text(t);
        assert_eq!(a.diags, b.diags);
        assert_eq!(a.hash, b.hash);
    }
}

#[cfg(test)]
mod boundary_tests {
    use super::*;

    fn b(text: &str) -> (BoundaryMode, usize) {
        let l = load(Some(text), &crate::Presets::builtin());
        (l.settings.editing.boundary, l.diags.len())
    }

    #[test]
    fn boundary_reads_strings_and_lists() {
        assert_eq!(b("[editing]\nboundary = \"off\"\n"), (BoundaryMode::OFF, 0));
        assert_eq!(b("[editing]\nboundary = []\n"), (BoundaryMode::OFF, 0));
        assert_eq!(b("[editing]\nboundary = \"cue\"\n"), (BoundaryMode::CUE, 0));
        assert_eq!(b("[editing]\nboundary = \"say\"\n"), (BoundaryMode::SAY, 0));
        assert_eq!(
            b("[editing]\nboundary = \"repeat\"\n"),
            (BoundaryMode::REPEAT, 0)
        );
        let both = BoundaryMode {
            cue: true,
            say: true,
            repeat: false,
        };
        assert_eq!(b("[editing]\nboundary = \"cue+say\"\n"), (both, 0));
        assert_eq!(b("[editing]\nboundary = [\"say\", \"cue\"]\n"), (both, 0));
        assert_eq!(
            b("[editing]\nboundary = \"silent\"\n"),
            (BoundaryMode::OFF, 0)
        );
        assert_eq!(b("[editing]\nboundary = [\"cue\", \"loud\"]\n").1, 1);
        assert_eq!(both.name(), "cue+say");
        assert_eq!(BoundaryMode::OFF.name(), "off");
    }
}

#[cfg(test)]
mod input_profile_tests {
    use super::*;
    use crate::Presets;
    use crate::input_profile::{InputMode, InputProfiles, ProfileKey};

    fn parse(text: &str) -> Loaded {
        load(Some(text), &Presets::builtin())
    }

    #[test]
    fn input_profiles_parse_validate_and_normalise() {
        let text = r#"
schema = 2

[[input.profile]]
site = "HTTPS://Bücher.example:443"
mode = "pin-focus"

[[input.profile]]
app = "firefox-esr"
mode = "addon-keys-off"

[[input.profile]]
app = "name:Game"
mode = "pin-focus"
"#;
        let l = parse(text);
        assert!(l.diags.is_empty(), "{:?}", l.diags);
        assert_eq!(l.input_profiles.len(), 3);
        let entries = l.input_profiles.entries();
        assert_eq!(
            entries[0].0,
            ProfileKey::site("https://xn--bcher-kva.example").unwrap()
        );
        assert_eq!(entries[0].1, InputMode::PinFocus);
        assert_eq!(
            entries[1],
            (
                ProfileKey::app("firefox-esr").unwrap(),
                InputMode::AddonKeysOff
            )
        );
        assert_eq!(
            entries[2],
            (ProfileKey::app("name:Game").unwrap(), InputMode::PinFocus)
        );
        assert!(!entries[2].0.verified());
        assert!(entries[0].0.verified());
    }

    #[test]
    fn duplicates_keep_the_last_and_diagnose_without_the_host() {
        let text = r#"
[[input.profile]]
site = "https://secret.example"
mode = "pin-focus"

[[input.profile]]
site = "https://SECRET.example:443"
mode = "addon-keys-off"
"#;
        let l = parse(text);
        assert_eq!(l.input_profiles.len(), 1);
        let e = l.input_profiles.entries();
        assert_eq!(e[0].1, InputMode::AddonKeysOff);
        assert_eq!(l.diags.len(), 1);
        assert!(matches!(
            l.diags[0].msg,
            DiagMsg::InputProfileDuplicate { index: 2 }
        ));
        let printed = format!("{:?} {}", l.diags[0].path, l.diags[0].msg);
        assert!(!printed.contains("secret.example"), "{printed}");
    }

    #[test]
    fn invalid_entries_are_skipped_and_diagnosed_without_values() {
        let text = r#"
[[input.profile]]
site = "https://bad-secret.example/path"
mode = "pin-focus"

[[input.profile]]
site = "https://a.example"
app = "secret-app"
mode = "pin-focus"

[[input.profile]]
mode = "pin-focus"

[[input.profile]]
app = "secret-app-2"
mode = "nope"

[[input.profile]]
app = "secret-app-3"

[[input.profile]]
app = 7
mode = "pin-focus"

[[input.profile]]
site = "https://*.secret.example"
mode = "pin-focus"

[[input.profile]]
app = "good-app"
mode = "pin-focus"
extra = 1
"#;
        let l = parse(text);
        assert_eq!(l.input_profiles.len(), 1);
        assert_eq!(
            l.input_profiles.entries()[0].0,
            ProfileKey::app("good-app").unwrap()
        );
        let errors: Vec<_> = l
            .diags
            .iter()
            .filter(|d| matches!(d.msg, DiagMsg::InputProfileInvalid { .. }))
            .collect();
        assert_eq!(errors.len(), 7, "{:?}", l.diags);
        assert!(
            l.diags
                .iter()
                .any(|d| matches!(&d.msg, DiagMsg::InputProfileInvalid { index: 1, .. }))
        );
        let all = format!("{:?}", l.diags);
        for secret in [
            "bad-secret.example",
            "secret-app",
            "secret-app-2",
            "secret-app-3",
            "good-app",
        ] {
            assert!(!all.contains(secret), "{secret} leaked into diagnostics");
        }
        assert!(
            l.diags
                .iter()
                .any(|d| matches!(d.path.as_str(), "input.profile[8].extra"))
        );
    }

    #[test]
    fn hostile_app_keys_are_literals_and_match_exactly() {
        let hostile = "name:../../\u{202e}x \"q\" \\ b";
        let text = format!(
            "[[input.profile]]\napp = {}\nmode = \"pin-focus\"\n",
            toml_edit::Value::from(hostile)
        );
        let l = parse(&text);
        assert!(l.diags.is_empty(), "{:?}", l.diags);
        let key = l.input_profiles.entries()[0].0.clone();
        assert_eq!(key.as_text(), hostile);
        let mut partial = InputProfiles::new();
        partial.insert(ProfileKey::app("good").unwrap(), InputMode::PinFocus);
        assert!(partial.get(&key).is_none());
    }

    #[test]
    fn wrong_input_shape_is_a_diagnostic_and_no_entry() {
        for text in ["input = 3\n", "[input]\nprofile = 3\n", "input = \"x\"\n"] {
            let l = parse(text);
            assert!(l.input_profiles.is_empty());
            assert!(!l.diags.is_empty(), "{text}");
        }
    }
}
