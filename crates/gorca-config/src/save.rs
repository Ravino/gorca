// SPDX-License-Identifier: GPL-3.0-or-later
//! `save`: write the overlay into the original text, keeping comments and order (HR-5).
//!
//! Pure: it takes the file text and returns the new text. Reading the file, the hash guard
//! (refuse when the file changed on disk) and the atomic rename belong to the daemon.

use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, Value, value};

use crate::input_profile::{InputMode, ProfileKey, parse_origin};
use crate::profiles::{KeyRef, Profile};
use crate::settings::{Overlay, SCHEMA};

/// The result of a pure save: the new file text and the schema it was upgraded from, when the
/// original declared an older one (the daemon writes `<file>.bak-v<N>` then).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SaveResult {
    pub text: String,
    pub upgraded_from: Option<u32>,
}

/// Parse `original`, refuse a newer schema (SV-3), and run the migration chain on it.
fn parse_doc(original: &str) -> Result<(DocumentMut, Option<u32>), SaveError> {
    let mut doc: DocumentMut = original
        .parse()
        .map_err(|e: toml_edit::TomlError| SaveError::Syntax(e.message().to_owned()))?;
    if let Some(n) = doc.get("schema").and_then(Item::as_integer)
        && n > i64::from(SCHEMA)
    {
        return Err(SaveError::NewerSchema(n));
    }
    let mut diags = Vec::new();
    let upgraded_from = crate::load::migrate_for_save(&mut doc, &mut diags);
    Ok((doc, upgraded_from))
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SaveError {
    /// The original is not valid TOML: nothing can be merged safely.
    #[error("the settings file is not valid TOML: {0}")]
    Syntax(String),
    /// SV-3: never rewrite a file written by a newer gorca.
    #[error("the settings file is from a newer version (schema {0})")]
    NewerSchema(i64),
    /// `input` or `input.profile` has a shape the targeted writer cannot edit without losing
    /// the user's data.
    #[error("`input.profile` is not an array of tables")]
    InputProfileShape,
}

fn set(doc: &mut DocumentMut, sec: &str, key: &str, mut new: Value) {
    let slot = &mut doc[sec];
    if !slot.is_table() {
        *slot = Item::Table(Table::new());
    }
    if let Some(t) = slot.as_table_mut() {
        // Keep the old value's decoration: the comment after it stays.
        if let Some(old) = t.get(key).and_then(Item::as_value) {
            *new.decor_mut() = old.decor().clone();
        }
        t[key] = Item::Value(new);
    }
}

/// `original` migrated, with the overlay merged in and `schema` set to the current version.
pub fn save(original: &str, overlay: &Overlay) -> Result<SaveResult, SaveError> {
    let (mut doc, upgraded_from) = parse_doc(original)?;
    doc["schema"] = value(i64::from(SCHEMA));
    if let Some(v) = overlay.rate {
        set(&mut doc, "speech", "rate", Value::from(i64::from(v)));
    }
    if let Some(v) = overlay.pitch {
        set(&mut doc, "speech", "pitch", Value::from(i64::from(v)));
    }
    if let Some(v) = overlay.volume {
        set(&mut doc, "speech", "volume", Value::from(i64::from(v)));
    }
    if let Some(v) = overlay.typed_characters {
        set(&mut doc, "echo", "typed_characters", Value::from(v));
    }
    if let Some(v) = overlay.typed_words {
        set(&mut doc, "echo", "typed_words", Value::from(v));
    }
    if let Some(v) = overlay.command_keys {
        set(&mut doc, "echo", "command_keys", Value::from(v));
    }
    if let Some(v) = overlay.verbosity {
        set(&mut doc, "verbosity", "level", Value::from(v.name()));
    }
    if let Some(v) = overlay.position {
        set(&mut doc, "report", "position", Value::from(v.name()));
    }
    if let Some(v) = overlay.list_item_count {
        set(&mut doc, "report", "list_item_count", Value::from(v));
    }
    if let Some(v) = overlay.restart {
        set(&mut doc, "report", "restart", Value::from(v.name()));
    }
    if let Some(v) = overlay.safe_mode {
        set(&mut doc, "report", "safe_mode", Value::from(v));
    }
    if let Some(v) = overlay.diagnostics {
        set(&mut doc, "report", "diagnostics", Value::from(v));
    }
    if let Some(v) = overlay.dictionaries {
        set(&mut doc, "speech", "dictionaries", Value::from(v));
    }
    if let Some(v) = overlay.indentation {
        set(&mut doc, "report", "indentation", Value::from(v.name()));
    }
    if let Some(v) = overlay.progress {
        set(&mut doc, "report", "progress", Value::from(v.name()));
    }
    if let Some(v) = overlay.actions_hint {
        set(&mut doc, "report", "actions_hint", Value::from(v.name()));
    }
    if let Some(v) = overlay.virtual_buttons {
        set(&mut doc, "report", "virtual_buttons", Value::from(v));
    }
    if let Some(v) = overlay.destructive_warning {
        set(
            &mut doc,
            "report",
            "destructive_warning",
            Value::from(v.name()),
        );
    }
    if let Some(v) = overlay.synthetic_structure {
        set(&mut doc, "report", "synthetic_structure", Value::from(v));
    }
    if let Some(v) = overlay.addon_found {
        set(&mut doc, "report", "addon_found", Value::from(v));
    }
    if let Some(v) = overlay.addon_changed {
        set(&mut doc, "report", "addon_changed", Value::from(v));
    }
    if let Some(v) = overlay.addon_incompatible {
        set(&mut doc, "report", "addon_incompatible", Value::from(v));
    }
    if let Some(v) = overlay.suggestions_adaptive {
        set(&mut doc, "report", "suggestions_adaptive", Value::from(v));
    }
    if let Some(v) = overlay.map_fallback {
        set(&mut doc, "report", "map_fallback", Value::from(v));
    }
    if let Some(v) = overlay.map_partial {
        set(&mut doc, "report", "map_partial", Value::from(v));
    }
    if let Some(v) = overlay.experience_reset {
        set(&mut doc, "report", "experience_reset", Value::from(v));
    }
    if let Some(v) = overlay.experience_unavailable {
        set(&mut doc, "report", "experience_unavailable", Value::from(v));
    }
    if let Some(v) = overlay.map_cell {
        set(&mut doc, "report", "map_cell", Value::from(v));
    }
    Ok(SaveResult {
        text: doc.to_string(),
        upgraded_from,
    })
}

// ---- ADR-0016: writing deltas into the global file and into profile files -----------------------

/// A [`Value`] as TOML.
fn to_toml(v: &crate::patch::Value) -> Value {
    use crate::patch::Value as V;
    match v {
        V::Bool(b) => Value::from(*b),
        V::Int(n) => Value::from(*n),
        V::Str(s) => Value::from(s.as_str()),
        V::StrList(l) => Value::Array(l.iter().map(String::as_str).collect()),
        V::Map(m) => {
            let mut t = toml_edit::InlineTable::new();
            for (k, b) in m {
                t.insert(k, Value::from(*b));
            }
            Value::InlineTable(t)
        }
    }
}

/// Path segments of a key: `["speech", "rate"]`, `["ext", "foo", "level"]`.
fn segments(key: &KeyRef) -> Vec<String> {
    match key {
        KeyRef::Core(k) => vec![k.def().section.to_owned(), k.def().key.to_owned()],
        KeyRef::Ext(p) => {
            // `ext.<id>.<key>`: the id may itself contain dots (a plugin package id), the key
            // never does, so split the last segment off instead of every dot.
            let Some(rest) = p.strip_prefix("ext.") else {
                return p.split('.').map(str::to_owned).collect();
            };
            match rest.rsplit_once('.') {
                Some((id, key)) => vec!["ext".to_owned(), id.to_owned(), key.to_owned()],
                None => vec!["ext".to_owned(), rest.to_owned()],
            }
        }
    }
}

/// The table at `path` below `t`, created (and a non-table replaced) on the way.
fn table_at<'a>(t: &'a mut Table, path: &[String]) -> Option<&'a mut Table> {
    let Some((first, rest)) = path.split_first() else {
        return Some(t);
    };
    if !t.get(first).is_some_and(Item::is_table) {
        t.insert(first, Item::Table(Table::new()));
    }
    table_at(t.get_mut(first)?.as_table_mut()?, rest)
}

fn set_path(doc: &mut DocumentMut, key: &KeyRef, mut new: Value) -> bool {
    let segs = segments(key);
    let Some((last, parents)) = segs.split_last() else {
        return false;
    };
    let Some(t) = table_at(doc.as_table_mut(), parents) else {
        return false;
    };
    if let Some(old) = t.get(last).and_then(Item::as_value) {
        *new.decor_mut() = old.decor().clone();
    }
    t[last.as_str()] = Item::Value(new);
    true
}

fn remove_at(t: &mut Table, path: &[String]) -> bool {
    let Some((first, rest)) = path.split_first() else {
        return false;
    };
    if rest.is_empty() {
        return t.remove(first).is_some();
    }
    let Some(child) = t.get_mut(first).and_then(Item::as_table_mut) else {
        return false;
    };
    let removed = remove_at(child, rest);
    if removed && child.is_empty() {
        t.remove(first);
    }
    removed
}

/// `original` with the given keys set (comments, order and the rest of the file kept), as used
/// for the global file and for profile files. Empty `original` gives a minimal valid file.
pub fn set_keys(
    original: &str,
    values: &[(KeyRef, crate::patch::Value)],
) -> Result<SaveResult, SaveError> {
    let (mut doc, upgraded_from) = parse_doc(original)?;
    doc["schema"] = value(i64::from(SCHEMA));
    for (k, v) in values {
        set_path(&mut doc, k, to_toml(v));
    }
    Ok(SaveResult {
        text: doc.to_string(),
        upgraded_from,
    })
}

/// `original` without the given keys; sections left empty are dropped. Everything else is kept.
pub fn remove_keys(original: &str, keys: &[KeyRef]) -> Result<SaveResult, SaveError> {
    let (mut doc, upgraded_from) = parse_doc(original)?;
    doc["schema"] = value(i64::from(SCHEMA));
    for k in keys {
        remove_at(doc.as_table_mut(), &segments(k));
    }
    Ok(SaveResult {
        text: doc.to_string(),
        upgraded_from,
    })
}

/// Set the display `name` in the `[profile]` table of a profile file.
pub fn set_profile_name(original: &str, name: &str) -> Result<SaveResult, SaveError> {
    let (mut doc, upgraded_from) = parse_doc(original)?;
    doc["schema"] = value(i64::from(SCHEMA));
    if let Some(t) = table_at(doc.as_table_mut(), &["profile".to_owned()]) {
        t["name"] = value(name);
    }
    Ok(SaveResult {
        text: doc.to_string(),
        upgraded_from,
    })
}

/// Set `enabled` in the `[profile]` table of a profile file.
pub fn set_profile_enabled(original: &str, enabled: bool) -> Result<SaveResult, SaveError> {
    let (mut doc, upgraded_from) = parse_doc(original)?;
    doc["schema"] = value(i64::from(SCHEMA));
    if let Some(t) = table_at(doc.as_table_mut(), &["profile".to_owned()]) {
        t["enabled"] = value(enabled);
    }
    Ok(SaveResult {
        text: doc.to_string(),
        upgraded_from,
    })
}

/// A new profile file (ADR-0016 section 2.8): header, triggers, then `values` on top of the
/// profile's own keys.
pub fn render_profile(p: &Profile, values: &[(KeyRef, crate::patch::Value)]) -> String {
    let mut doc = DocumentMut::new();
    doc["schema"] = value(i64::from(SCHEMA));
    let mut head = Table::new();
    head["name"] = value(p.name.as_str());
    head["enabled"] = value(p.enabled);
    head["manual"] = value(p.manual);
    doc["profile"] = Item::Table(head);
    if !p.triggers.is_empty() {
        let mut aot = toml_edit::ArrayOfTables::new();
        for t in &p.triggers {
            aot.push(t.to_table());
        }
        if let Some(h) = doc["profile"].as_table_mut() {
            h.insert("trigger", Item::ArrayOfTables(aot));
        }
    }
    for (k, v) in p.values.iter() {
        set_path(&mut doc, &KeyRef::Core(k), to_toml(v));
    }
    for (path, v) in &p.ext {
        set_path(&mut doc, &KeyRef::Ext(path.clone()), to_toml(v));
    }
    for (k, v) in values {
        set_path(&mut doc, k, to_toml(v));
    }
    doc.to_string()
}

// ---- ADR-0032 IP-3: targeted [[input.profile]] editing -------------------------------------

/// One edit to the user's `[[input.profile]]` array (UP-3, UP-6, UP-7).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InputProfileEdit {
    /// Add an entry, or update the mode of the existing one.
    Set(ProfileKey, InputMode),
    /// Remove every entry with this key.
    Remove(ProfileKey),
    /// Remove every entry (`gorca input reset --all`).
    Clear,
}

/// The key of one `[[input.profile]]` table, when its `site`/`app` value is a valid key.
fn input_profile_key(table: &Table) -> Option<ProfileKey> {
    let site = table.get("site").and_then(Item::as_str);
    let app = table.get("app").and_then(Item::as_str);
    match (site, app) {
        (Some(s), None) => parse_origin(s).map(ProfileKey::Site),
        (None, Some(a)) => ProfileKey::app(a),
        _ => None,
    }
}

fn input_profile_tables(
    doc: &mut DocumentMut,
    create: bool,
) -> Result<Option<&mut ArrayOfTables>, SaveError> {
    let root = doc.as_table_mut();
    if create && !root.contains_key("input") {
        let mut t = Table::new();
        t.set_implicit(true);
        root.insert("input", Item::Table(t));
    }
    let Some(input) = root.get_mut("input") else {
        return Ok(None);
    };
    let Some(input) = input.as_table_mut() else {
        return Err(SaveError::InputProfileShape);
    };
    if create && !input.contains_key("profile") {
        input.insert("profile", Item::ArrayOfTables(ArrayOfTables::new()));
    }
    match input.get_mut("profile") {
        None => Ok(None),
        Some(item) => item
            .as_array_of_tables_mut()
            .map(Some)
            .ok_or(SaveError::InputProfileShape),
    }
}

fn drop_empty_input(doc: &mut DocumentMut) {
    let root = doc.as_table_mut();
    let empty_input = root
        .get("input")
        .and_then(Item::as_table)
        .is_some_and(Table::is_empty);
    if !empty_input {
        return;
    }
    if let Some(input) = root.get_mut("input").and_then(Item::as_table_mut) {
        let profile_empty = input
            .get("profile")
            .and_then(Item::as_array_of_tables)
            .is_none_or(ArrayOfTables::is_empty);
        if profile_empty {
            input.remove("profile");
        }
        if input.is_empty() {
            root.remove("input");
        }
    }
}

fn new_input_table(key: &ProfileKey, mode: InputMode) -> Table {
    let mut t = Table::new();
    t.insert(key.field(), Item::Value(Value::from(key.as_text())));
    t.insert("mode", Item::Value(Value::from(mode.name())));
    t
}

/// `original` with one `[[input.profile]]` edit applied. Only the `input.profile` array is
/// touched: comments, other settings, other sections and unsaved deltas stay as they are.
pub fn edit_input_profiles(
    original: &str,
    edit: &InputProfileEdit,
) -> Result<SaveResult, SaveError> {
    let (mut doc, upgraded_from) = parse_doc(original)?;
    match edit {
        InputProfileEdit::Set(key, mode) => {
            let tables =
                input_profile_tables(&mut doc, true)?.ok_or(SaveError::InputProfileShape)?;
            let mut last = None;
            let mut dead = Vec::new();
            for (i, t) in tables.iter().enumerate() {
                if input_profile_key(t).as_ref() == Some(key) {
                    if let Some(prev) = last {
                        dead.push(prev);
                    }
                    last = Some(i);
                }
            }
            // After the duplicates before `last` are removed, the surviving row sits at
            // `last - dead.len()` (every dead index is smaller than `last`).
            let removed = dead.len();
            for i in dead.into_iter().rev() {
                let _ = tables.remove(i);
            }
            let idx = if let Some(last) = last {
                last - removed
            } else {
                tables.push(new_input_table(key, *mode));
                tables.len() - 1
            };
            if let Some(t) = tables.get_mut(idx) {
                let mut v = Value::from(mode.name());
                if let Some(old) = t.get("mode").and_then(Item::as_value) {
                    *v.decor_mut() = old.decor().clone();
                }
                t.insert("mode", Item::Value(v));
            }
        }
        InputProfileEdit::Remove(key) => {
            let Some(tables) = input_profile_tables(&mut doc, false)? else {
                return Ok(SaveResult {
                    text: doc.to_string(),
                    upgraded_from,
                });
            };
            let dead: Vec<usize> = tables
                .iter()
                .enumerate()
                .filter(|(_, t)| input_profile_key(t).as_ref() == Some(key))
                .map(|(i, _)| i)
                .collect();
            for i in dead.into_iter().rev() {
                let _ = tables.remove(i);
            }
            drop_empty_input(&mut doc);
        }
        InputProfileEdit::Clear => {
            let Some(tables) = input_profile_tables(&mut doc, false)? else {
                return Ok(SaveResult {
                    text: doc.to_string(),
                    upgraded_from,
                });
            };
            while !tables.is_empty() {
                let _ = tables.remove(0);
            }
            drop_empty_input(&mut doc);
        }
    }
    Ok(SaveResult {
        text: doc.to_string(),
        upgraded_from,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load::load;
    use crate::presets::Presets;
    use crate::settings::Verbosity;

    #[test]
    fn comments_and_order_survive_and_values_are_written() {
        let original = "# my settings\nschema = 1\n\n[speech]\n# faster please\nrate = 50 # old\npitch = 40\n\n[keymap.global]\n\"gorca+w\" = \"info.window_title\"\n";
        let o = Overlay {
            rate: Some(65),
            typed_words: Some(true),
            verbosity: Some(Verbosity::Brief),
            ..Overlay::default()
        };
        let r = save(original, &o).unwrap();
        assert_eq!(
            r.upgraded_from,
            Some(1),
            "v1 upgrades to the current schema"
        );
        let out = r.text;
        assert!(out.starts_with("# my settings\n"));
        assert!(
            out.contains("# faster please\nrate = 65 # old\npitch = 40"),
            "{out}"
        );
        assert!(out.contains("schema = 14"), "{out}");
        assert!(out.contains("[keymap.global]\n\"gorca+w\" = \"info.window_title\""));
        let l = load(Some(&out), &Presets::builtin());
        assert!(l.diags.is_empty(), "{:?}", l.diags);
        assert_eq!(l.settings.speech.rate, 65);
        assert_eq!(l.settings.speech.pitch, 40);
        assert!(l.settings.echo.typed_words);
        assert_eq!(l.settings.verbosity.level, Verbosity::Brief);
    }

    #[test]
    fn a_missing_file_becomes_a_minimal_valid_one() {
        let o = Overlay {
            volume: Some(80),
            ..Overlay::default()
        };
        let r = save("", &o).unwrap();
        assert_eq!(r.upgraded_from, None, "a new file is not an upgrade");
        let out = r.text;
        assert!(out.contains("schema = 14"));
        assert_eq!(
            load(Some(&out), &Presets::builtin()).settings.speech.volume,
            80
        );
    }

    #[test]
    fn newer_files_and_broken_files_are_refused() {
        assert_eq!(
            save("schema = 15\n", &Overlay::default()),
            Err(SaveError::NewerSchema(15))
        );
        // Older files upgrade; a current file triggers no upgrade backup.
        assert_eq!(
            save("schema = 1\n", &Overlay::default())
                .unwrap()
                .upgraded_from,
            Some(1)
        );
        assert_eq!(
            save("schema = 2\n", &Overlay::default())
                .unwrap()
                .upgraded_from,
            Some(2)
        );
        assert_eq!(
            save("schema = 3\n", &Overlay::default())
                .unwrap()
                .upgraded_from,
            Some(3)
        );
        assert_eq!(
            save("schema = 4\n", &Overlay::default())
                .unwrap()
                .upgraded_from,
            Some(4)
        );
        assert_eq!(
            save("schema = 5\n", &Overlay::default())
                .unwrap()
                .upgraded_from,
            Some(5)
        );
        assert_eq!(
            save("schema = 14\n", &Overlay::default())
                .unwrap()
                .upgraded_from,
            None
        );
        assert_eq!(
            save("schema = 13\n", &Overlay::default())
                .unwrap()
                .upgraded_from,
            Some(13)
        );
        assert_eq!(
            save("schema = 12\n", &Overlay::default())
                .unwrap()
                .upgraded_from,
            Some(12)
        );
        assert_eq!(
            save("schema = 7\n", &Overlay::default())
                .unwrap()
                .upgraded_from,
            Some(7)
        );
        assert_eq!(
            save("schema = 6\n", &Overlay::default())
                .unwrap()
                .upgraded_from,
            Some(6)
        );
        assert!(matches!(
            save("[speech\n", &Overlay::default()),
            Err(SaveError::Syntax(_))
        ));
    }

    #[test]
    fn extension_keys_save_and_remove_under_their_own_extension_table() {
        use crate::patch::Value;
        let key = KeyRef::Ext("ext.gorca.signal.level".into());
        let saved = set_keys(
            "schema = 2\n[ext.ext-vte]\nlevel = 5\n",
            &[(key.clone(), Value::Int(3))],
        )
        .unwrap();
        assert!(
            saved.text.contains("[ext.\"gorca.signal\"]\nlevel = 3"),
            "{}",
            saved.text
        );
        assert!(saved.text.contains("[ext.ext-vte]\nlevel = 5"));
        let removed = remove_keys(&saved.text, &[key]).unwrap();
        assert!(!removed.text.contains("gorca.signal"), "{}", removed.text);
        assert!(removed.text.contains("[ext.ext-vte]\nlevel = 5"));
    }

    #[test]
    fn a_non_table_section_is_replaced_rather_than_panicking() {
        let o = Overlay {
            rate: Some(10),
            ..Overlay::default()
        };
        let out = save("speech = 3\n", &o).unwrap().text;
        assert!(out.contains("rate = 10"), "{out}");
    }
}

#[cfg(test)]
mod input_profile_write_tests {
    use super::*;
    use crate::Presets;
    use crate::input_profile::{InputMode, ProfileKey};
    use crate::load::load;

    const BASE: &str = "# my settings\nschema = 14\n\n[speech]\n# keep me\nrate = 60\n\n[keymap.global]\n\"gorca+w\" = \"info.window_title\"\n";

    fn site(s: &str) -> ProfileKey {
        ProfileKey::site(s).unwrap()
    }

    fn as_site(k: &ProfileKey) -> std::sync::Arc<str> {
        match k {
            ProfileKey::Site(s) => std::sync::Arc::clone(s),
            ProfileKey::App(_) => panic!("site key expected"),
        }
    }

    #[test]
    fn set_adds_updates_and_removes_only_the_input_profile_array() {
        let key = site("https://term.example.org");
        let added = edit_input_profiles(
            BASE,
            &InputProfileEdit::Set(key.clone(), InputMode::PinFocus),
        )
        .unwrap();
        assert!(
            added.text.starts_with("# my settings\nschema = 14\n"),
            "{}",
            added.text
        );
        assert!(
            added.text.contains("# keep me\nrate = 60"),
            "{}",
            added.text
        );
        assert!(added.text.contains("[[input.profile]]"), "{}", added.text);
        assert!(!added.text.contains("[input]\n"), "{}", added.text);
        let l = load(Some(&added.text), &Presets::builtin());
        assert!(l.diags.is_empty(), "{:?}", l.diags);
        assert_eq!(
            l.input_profiles.site(&as_site(&key)).unwrap(),
            InputMode::PinFocus
        );
        assert_eq!(l.settings.speech.rate, 60);

        let updated = edit_input_profiles(
            &added.text,
            &InputProfileEdit::Set(key.clone(), InputMode::AddonKeysOff),
        )
        .unwrap();
        let l = load(Some(&updated.text), &Presets::builtin());
        assert_eq!(l.input_profiles.len(), 1);
        assert_eq!(
            l.input_profiles.site(&as_site(&key)).unwrap(),
            InputMode::AddonKeysOff
        );
        assert!(updated.text.contains("# keep me\nrate = 60"));
        assert_eq!(updated.upgraded_from, None);

        let removed = edit_input_profiles(&updated.text, &InputProfileEdit::Remove(key)).unwrap();
        assert_eq!(removed.text, BASE);
    }

    #[test]
    fn comments_in_and_between_entries_survive_edits() {
        let orig = "# top\nschema = 2\n\n[[input.profile]]\n# first\nsite = \"https://a.example\"\nmode = \"pin-focus\"\n\n# second\n[[input.profile]]\napp = \"firefox-esr\"\nmode = \"addon-keys-off\"\n";
        let edited = edit_input_profiles(
            orig,
            &InputProfileEdit::Set(site("https://b.example"), InputMode::PinFocus),
        )
        .unwrap();
        assert!(
            edited
                .text
                .contains("# first\nsite = \"https://a.example\"\nmode = \"pin-focus\""),
            "{}",
            edited.text
        );
        assert!(
            edited
                .text
                .contains("# second\n[[input.profile]]\napp = \"firefox-esr\""),
            "{}",
            edited.text
        );
        let l = load(Some(&edited.text), &Presets::builtin());
        assert!(l.diags.is_empty(), "{:?}", l.diags);
        assert_eq!(l.input_profiles.len(), 3);
    }

    #[test]
    fn duplicates_collapse_to_one_entry_on_set_and_all_go_on_remove_and_clear() {
        let orig = "schema = 2\n[[input.profile]]\nsite = \"https://a.example\"\nmode = \"pin-focus\"\n[[input.profile]]\nsite = \"https://a.example\"\nmode = \"addon-keys-off\"\n[[input.profile]]\napp = \"x\"\nmode = \"pin-focus\"\n";
        let set = edit_input_profiles(
            orig,
            &InputProfileEdit::Set(site("https://a.example"), InputMode::AddonKeysOff),
        )
        .unwrap();
        let l = load(Some(&set.text), &Presets::builtin());
        assert_eq!(l.input_profiles.len(), 2, "{}", set.text);
        assert!(l.diags.is_empty(), "{:?}", l.diags);
        assert_eq!(
            l.input_profiles.site(&as_site(&site("https://a.example"))),
            Some(InputMode::AddonKeysOff),
            "the surviving duplicate takes the requested mode: {}",
            set.text
        );
        assert_eq!(
            l.input_profiles.app(&std::sync::Arc::from("x")),
            Some(InputMode::PinFocus),
            "an unrelated row after the duplicates keeps its mode: {}",
            set.text
        );
        // The reverse shape: the updated row is the final table, earlier duplicates are
        // removed and the update must not be lost.
        let tail_orig = "schema = 2\n[[input.profile]]\nsite = \"https://a.example\"\nmode = \"pin-focus\"\n[[input.profile]]\nsite = \"https://a.example\"\nmode = \"addon-keys-off\"\n";
        let tail_set = edit_input_profiles(
            tail_orig,
            &InputProfileEdit::Set(site("https://a.example"), InputMode::PinFocus),
        )
        .unwrap();
        let l = load(Some(&tail_set.text), &Presets::builtin());
        assert_eq!(l.input_profiles.len(), 1, "{}", tail_set.text);
        assert_eq!(
            l.input_profiles.site(&as_site(&site("https://a.example"))),
            Some(InputMode::PinFocus),
            "the requested update of the last duplicate is kept: {}",
            tail_set.text
        );
        // Normal update without duplicates.
        let normal = edit_input_profiles(
            &tail_set.text,
            &InputProfileEdit::Set(site("https://a.example"), InputMode::AddonKeysOff),
        )
        .unwrap();
        let l = load(Some(&normal.text), &Presets::builtin());
        assert_eq!(
            l.input_profiles.site(&as_site(&site("https://a.example"))),
            Some(InputMode::AddonKeysOff),
            "{}",
            normal.text
        );
        let removed =
            edit_input_profiles(orig, &InputProfileEdit::Remove(site("https://a.example")))
                .unwrap();
        let l = load(Some(&removed.text), &Presets::builtin());
        assert_eq!(l.input_profiles.len(), 1);
        assert_eq!(
            l.input_profiles.app(&std::sync::Arc::from("x")).unwrap(),
            InputMode::PinFocus
        );
        let cleared = edit_input_profiles(orig, &InputProfileEdit::Clear).unwrap();
        assert_eq!(cleared.text, "schema = 14\n");
        assert_eq!(
            edit_input_profiles("", &InputProfileEdit::Clear)
                .unwrap()
                .text,
            ""
        );
    }

    #[test]
    fn hostile_names_are_escaped_and_round_trip_literally() {
        let hostile = ProfileKey::app("name:../../\u{202e}x \"q\" \\ b").unwrap();
        let out = edit_input_profiles(
            BASE,
            &InputProfileEdit::Set(hostile.clone(), InputMode::PinFocus),
        )
        .unwrap();
        let l = load(Some(&out.text), &Presets::builtin());
        assert!(l.diags.is_empty(), "{:?}", l.diags);
        let e = l.input_profiles.entries();
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].0, hostile);
        assert_eq!(e[0].0.as_text(), hostile.as_text());
        let idn = edit_input_profiles(
            BASE,
            &InputProfileEdit::Set(site("https://Bücher.example:443"), InputMode::PinFocus),
        )
        .unwrap();
        assert!(
            idn.text.contains("https://xn--bcher-kva.example"),
            "{}",
            idn.text
        );
    }

    #[test]
    fn schema_and_shape_guards() {
        assert_eq!(
            edit_input_profiles("schema = 15\n", &InputProfileEdit::Clear),
            Err(SaveError::NewerSchema(15))
        );
        assert_eq!(
            edit_input_profiles(
                "schema = 2\ninput = 3\n",
                &InputProfileEdit::Set(site("https://a.example"), InputMode::PinFocus)
            ),
            Err(SaveError::InputProfileShape)
        );
        assert_eq!(
            edit_input_profiles(
                "schema = 2\n[input]\nprofile = 3\n",
                &InputProfileEdit::Clear
            ),
            Err(SaveError::InputProfileShape)
        );
        assert!(matches!(
            edit_input_profiles("[input\n", &InputProfileEdit::Clear),
            Err(SaveError::Syntax(_))
        ));
        let orig = "schema = 10\n[[input.profile]]\nsite = \"bad\"\nmode = \"pin-focus\"\n";
        let out = edit_input_profiles(orig, &InputProfileEdit::Remove(site("https://a.example")))
            .unwrap();
        assert_eq!(
            out.text,
            "schema = 14\n[[input.profile]]\nsite = \"bad\"\nmode = \"pin-focus\"\n"
        );
    }
}
