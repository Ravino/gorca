// SPDX-License-Identifier: GPL-3.0-or-later
//! The config task's dictionary and symbol loader (ADR-0017 PI-3): read the bounded user,
//! profile and extension files off the event loop, compile them in one blocking job and build
//! the immutable [`TextSnapshot`] the Reader swaps in. Per-file last-good layers survive a
//! syntax error (PC-0); the silence guard runs on every compiled layer (DM-5).

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gorca_config::profiles::ExtContribution;
use gorca_speech::TextSnapshot;
use gorca_speech::dict::{
    CompiledLayer, DiagKind, DictDiag, DictSet, Limits, ParsedFile, ProbeCorpus, Rule, Source,
    check_silence, compile_rules, parse_file, parse_profile_dictionary,
};
use gorca_speech::symbols::{SymDiagKind, SymbolDiag, SymbolLayer, SymbolLayers, SymbolTables};

/// Largest dictionary or symbol file read (ADR-0017 DF-2); one byte over lets the parser report
/// `file_too_large`.
const MAX_DICT_FILE_BYTES: usize = 1024 * 1024;
/// Largest extension data read in total (ADR-0017 DF-4).
const MAX_EXT_DATA_BYTES: usize = 1024 * 1024;
/// Most entries read from `dictionaries/` and the config dir.
const MAX_DIR_ENTRIES: usize = 256;
/// Most directory entries examined before giving up on a directory.
const MAX_DIR_SCAN: usize = MAX_DIR_ENTRIES * 16;
/// Most dictionary files one extension manifest may contribute (ADR-0017 DF-4).
const MAX_EXT_FILES: usize = 8;

/// One regular file read whole (or one byte over its limit).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RawFile {
    /// File name under `dictionaries/` (or the full label).
    pub name: String,
    pub text: String,
}

/// One extension data file read for the loader.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RawExtFile {
    pub ext_id: String,
    /// Path relative to the extension manifest directory.
    pub file: String,
    /// The manifest's optional default language for this dictionary file.
    pub lang: Option<String>,
    pub text: Option<String>,
    pub error: Option<String>,
}

/// Everything the loader reads from disk for one snapshot.
#[derive(Clone, Debug, Default)]
pub(crate) struct TextRaw {
    pub default: Option<RawFile>,
    /// `voice-*.toml` files of `dictionaries/`, sorted by name.
    pub voices: Vec<RawFile>,
    /// `symbols-<tag>.dic` files of the config directory, sorted by name.
    pub user_symbols: Vec<RawFile>,
    pub ext_dicts: Vec<RawExtFile>,
    pub ext_symbols: Vec<RawExtFile>,
    /// Read problems (unreadable files, invalid UTF-8, ...), rendered for `report_problems`.
    pub notes: Vec<String>,
    /// Loader keys of files that exist but could not be read this time: the last-good layer
    /// stays applied until a later read succeeds (ADR-0017 PC-0).
    pub read_errors: BTreeSet<String>,
}

/// The compiled result of one load.
#[derive(Debug)]
pub(crate) struct TextLoad {
    pub snapshot: Arc<TextSnapshot>,
    /// Dictionary and symbol diagnostics (rendered), also logged by the config task.
    pub problems: Vec<String>,
}

/// Per-file compiled layers kept for the session: a file that fails to parse keeps its last
/// good layer and reports one diagnostic (ADR-0017 DF-1, PC-0).
#[derive(Debug, Default)]
pub(crate) struct TextLoader {
    dicts: BTreeMap<String, Arc<CompiledLayer>>,
    /// `voice-<id>.toml` file name -> (exact voice name, compiled layer).
    voices: BTreeMap<String, (String, Arc<CompiledLayer>)>,
    symbols: BTreeMap<String, SymbolLayer>,
}

pub(crate) fn render_dict_diag(d: &DictDiag) -> String {
    match d.line {
        Some(line) => format!("{}:{line}: {}", d.file, d.message),
        None => format!("{}: {}", d.file, d.message),
    }
}

pub(crate) fn render_sym_diag(d: &SymbolDiag) -> String {
    match d.line {
        Some(line) => format!("{}:{line}: {}", d.file, d.message),
        None => format!("{}: {}", d.file, d.message),
    }
}

/// Open a regular file without following a symlink and without blocking on a FIFO.
fn open_regular(path: &Path, label: &str) -> Result<std::fs::File, String> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(
            (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK)
                .bits()
                .cast_signed(),
        )
        .open(path)
        .map_err(|e| format!("{label}: {e}"))?;
    let meta = file.metadata().map_err(|e| format!("{label}: {e}"))?;
    if !meta.is_file() {
        return Err(format!("{label}: not a regular file"));
    }
    Ok(file)
}

/// Read at most `limit + 1` bytes of one regular file, without following links (SF-11).
fn read_bytes_bounded(path: &Path, label: &str, limit: usize) -> Result<Vec<u8>, String> {
    let file = open_regular(path, label)?;
    let mut buf = Vec::with_capacity(limit.saturating_add(1).min(64 * 1024));
    file.take(u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| format!("{label}: {e}"))?;
    Ok(buf)
}

/// Read one regular file without following links, up to `MAX_DICT_FILE_BYTES + 1`.
fn read_bounded(path: &Path, label: &str) -> Result<String, String> {
    let buf = read_bytes_bounded(path, label, MAX_DICT_FILE_BYTES)?;
    String::from_utf8(buf).map_err(|_| format!("{label}: not UTF-8"))
}

fn read_opt(
    path: &Path,
    label: &str,
    key: &str,
    notes: &mut Vec<String>,
    read_errors: &mut BTreeSet<String>,
) -> Option<String> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        _ => match read_bounded(path, label) {
            Ok(t) => Some(t),
            Err(e) => {
                notes.push(e);
                read_errors.insert(key.to_owned());
                None
            }
        },
    }
}

/// Entries of `dir` matching `prefix`/`suffix` with a bounded read; a missing directory is empty.
/// The entry limit applies to matched names (unmatched names cannot hide them).
fn read_matching(
    dir: &Path,
    prefix: &str,
    suffix: &str,
    key_prefix: &str,
    notes: &mut Vec<String>,
    read_errors: &mut BTreeSet<String>,
) -> Vec<RawFile> {
    let rd = match std::fs::read_dir(dir) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            notes.push(format!("{}: {e}", dir.display()));
            return Vec::new();
        }
    };
    let mut names: Vec<String> = Vec::new();
    let mut scanned = 0usize;
    for ent in rd.flatten() {
        scanned += 1;
        if scanned > MAX_DIR_SCAN {
            break;
        }
        let name = ent.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with('.') || !name.starts_with(prefix) || !name.ends_with(suffix) {
            continue;
        }
        // Regular files only, without following links: a FIFO or symlink is skipped.
        if !ent.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        names.push(name.to_owned());
        if names.len() >= MAX_DIR_ENTRIES {
            break;
        }
    }
    names.sort();
    let mut out = Vec::with_capacity(names.len());
    for name in names {
        let label = format!("{}/{}", dir.display(), name);
        let key = format!("{key_prefix}{name}");
        if let Some(text) = read_opt(&dir.join(&name), &label, &key, notes, read_errors) {
            out.push(RawFile { name, text });
        }
    }
    out
}

pub(crate) fn safe_voice_file_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && id != "."
        && id != ".."
}

/// Read every dictionary, symbol, profile and extension data file (blocking; called inside
/// `spawn_blocking` with a deadline by the config task).
pub(crate) fn read_raw(
    config_dir: Option<&Path>,
    ext_dir: Option<&Path>,
    exts: &[ExtContribution],
) -> TextRaw {
    let mut raw = TextRaw::default();
    if let Some(dir) = config_dir {
        let dict_dir = dir.join("dictionaries");
        if let Some(text) = read_opt(
            &dict_dir.join("default.toml"),
            "dictionaries/default.toml",
            "default",
            &mut raw.notes,
            &mut raw.read_errors,
        ) {
            raw.default = Some(RawFile {
                name: "dictionaries/default.toml".to_owned(),
                text,
            });
        }
        raw.voices = read_matching(
            &dict_dir,
            "voice-",
            ".toml",
            "voice-file:",
            &mut raw.notes,
            &mut raw.read_errors,
        );
        raw.user_symbols = read_matching(
            dir,
            "symbols-",
            ".dic",
            "user:",
            &mut raw.notes,
            &mut raw.read_errors,
        );
    }
    if let Some(dir) = ext_dir.filter(|d| !d.as_os_str().is_empty()) {
        let mut dicts = Vec::new();
        let mut symbols = Vec::new();
        for c in exts {
            if c.id.is_empty() || !c.state.is_active() {
                continue;
            }
            if c.dictionaries.len() > MAX_EXT_FILES || c.symbols.len() > MAX_EXT_FILES {
                raw.notes.push(format!(
                    "extension {}: declares more than {MAX_EXT_FILES} data files",
                    c.id
                ));
                continue;
            }
            let base: PathBuf = dir.join(
                Path::new(&c.source)
                    .parent()
                    .unwrap_or_else(|| Path::new("")),
            );
            // Deduplicate repeated references and read within one shared 1 MiB budget per
            // extension: no file is opened past the remaining budget + 1 byte (ADR-0017 DF-4).
            let mut seen_dict_files: BTreeSet<&str> = BTreeSet::new();
            let mut seen_sym_files: BTreeSet<&str> = BTreeSet::new();
            let mut ext_dicts: Vec<RawExtFile> = Vec::new();
            let mut ext_syms: Vec<RawExtFile> = Vec::new();
            let mut used = 0usize;
            let mut over = false;
            for f in &c.dictionaries {
                if !seen_dict_files.insert(f.file.as_str()) {
                    continue;
                }
                let label = format!("{}/{}", c.id, f.file);
                let remaining = MAX_EXT_DATA_BYTES.saturating_sub(used);
                let (text, error) = match read_bytes_bounded(&base.join(&f.file), &label, remaining)
                {
                    Ok(bytes) if bytes.len() > remaining => {
                        over = true;
                        break;
                    }
                    Ok(bytes) => match String::from_utf8(bytes) {
                        Ok(t) => {
                            used += t.len();
                            (Some(t), None)
                        }
                        Err(_) => (None, Some(format!("{label}: not UTF-8"))),
                    },
                    Err(e) => (None, Some(e)),
                };
                if error.is_some() {
                    raw.read_errors.insert(format!("ext:{}:{}", c.id, f.file));
                }
                ext_dicts.push(RawExtFile {
                    ext_id: c.id.clone(),
                    file: f.file.clone(),
                    lang: f.lang.clone(),
                    text,
                    error,
                });
            }
            if !over {
                for f in &c.symbols {
                    if !seen_sym_files.insert(f.file.as_str()) {
                        continue;
                    }
                    let label = format!("{}/{}", c.id, f.file);
                    let remaining = MAX_EXT_DATA_BYTES.saturating_sub(used);
                    let (text, error) =
                        match read_bytes_bounded(&base.join(&f.file), &label, remaining) {
                            Ok(bytes) if bytes.len() > remaining => {
                                over = true;
                                break;
                            }
                            Ok(bytes) => match String::from_utf8(bytes) {
                                Ok(t) => {
                                    used += t.len();
                                    (Some(t), None)
                                }
                                Err(_) => (None, Some(format!("{label}: not UTF-8"))),
                            },
                            Err(e) => (None, Some(e)),
                        };
                    if error.is_some() {
                        raw.read_errors.insert(format!("ext:{}:{}", c.id, f.file));
                    }
                    ext_syms.push(RawExtFile {
                        ext_id: c.id.clone(),
                        file: f.file.clone(),
                        lang: None,
                        text,
                        error,
                    });
                }
            }
            if over {
                // The extension is rejected whole; do not retain its partial data.
                raw.notes.push(format!(
                    "extension {}: data exceeds the limit of {MAX_EXT_DATA_BYTES} bytes",
                    c.id
                ));
                continue;
            }
            dicts.extend(ext_dicts);
            symbols.extend(ext_syms);
        }
        dicts.sort_by(|a, b| (&a.ext_id, &a.file).cmp(&(&b.ext_id, &b.file)));
        symbols.sort_by(|a, b| (&a.ext_id, &a.file).cmp(&(&b.ext_id, &b.file)));
        raw.ext_dicts = dicts;
        raw.ext_symbols = symbols;
    }
    raw
}

fn feed(buf: &mut Vec<u8>, label: &str, text: &str) {
    buf.extend_from_slice(label.as_bytes());
    buf.push(0);
    buf.extend_from_slice(text.as_bytes());
    buf.push(0);
}

/// The dictionary-relevant part of a profile file: its `[[dictionary]]`/`[[rule]]` arrays.
/// Profile settings edits do not change the dictionary snapshot; a malformed profile hashes
/// whole so its diagnostic still reaches the loader.
fn profile_dict_text(text: &str) -> String {
    let Ok(doc) = text.parse::<toml_edit::DocumentMut>() else {
        return text.to_owned();
    };
    let mut out = toml_edit::DocumentMut::new();
    for key in ["dictionary", "rule"] {
        if let Some(item) = doc.as_table().get(key) {
            out.as_table_mut().insert(key, item.clone());
        }
    }
    out.to_string()
}

/// Content hash of every text input: identical bytes never trigger a recompile or a snapshot
/// swap (our own writes and no-op edits pass unnoticed).
pub(crate) fn raw_hash(raw: &TextRaw, pfiles: &[(String, String)]) -> u64 {
    let mut buf: Vec<u8> = Vec::new();
    if let Some(f) = &raw.default {
        feed(&mut buf, &f.name, &f.text);
    }
    for f in &raw.voices {
        feed(&mut buf, &f.name, &f.text);
    }
    for f in &raw.user_symbols {
        feed(&mut buf, &f.name, &f.text);
    }
    for f in &raw.ext_dicts {
        let label = format!(
            "dict:{}:{}:{}",
            f.ext_id,
            f.file,
            f.lang.as_deref().unwrap_or("")
        );
        feed(&mut buf, &label, f.text.as_deref().unwrap_or(""));
        if let Some(e) = &f.error {
            feed(&mut buf, "err", e);
        }
    }
    for f in &raw.ext_symbols {
        let label = format!("sym:{}:{}", f.ext_id, f.file);
        feed(&mut buf, &label, f.text.as_deref().unwrap_or(""));
        if let Some(e) = &f.error {
            feed(&mut buf, "err", e);
        }
    }
    for key in &raw.read_errors {
        feed(&mut buf, "read-error", key);
    }
    for note in &raw.notes {
        feed(&mut buf, "note", note);
    }
    let mut sorted: Vec<&(String, String)> = pfiles.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    for (stem, text) in sorted {
        let dict = profile_dict_text(text);
        if !dict.trim().is_empty() {
            feed(&mut buf, stem, &dict);
        }
    }
    gorca_config::fnv1a(&buf)
}

fn is_file_level(d: &DictDiag) -> bool {
    match d.kind {
        DiagKind::Syntax | DiagKind::Schema | DiagKind::File => true,
        DiagKind::Limit => {
            d.message.starts_with("file_too_large") || d.message.starts_with("too_many_rules")
        }
        DiagKind::Rule | DiagKind::Regex | DiagKind::Guard | DiagKind::Warning => false,
    }
}

pub(crate) fn declared_voice(text: &str) -> Result<Option<String>, String> {
    let doc = toml_edit::Document::parse(text).map_err(|e| e.to_string())?;
    let Some(item) = doc.as_table().get("voice") else {
        return Ok(None);
    };
    let Some(s) = item.as_str() else {
        return Err("wrong_type:voice".to_owned());
    };
    let s = s.trim();
    if s.is_empty() {
        return Err("bad_voice:empty".to_owned());
    }
    Ok(Some(s.to_owned()))
}

fn sym_file_tag(file: &str) -> Option<String> {
    let name = Path::new(file).file_name()?.to_str()?;
    let stem = name.strip_suffix(".dic").unwrap_or(name);
    gorca_speech::normalize_tag(stem).map(|t| t.to_string())
}

impl TextLoader {
    /// Compile one dictionary source. `key` names the per-file last-good entry; `profile` picks
    /// the profile-file parser instead of a standalone dictionary file.
    #[allow(clippy::too_many_arguments)]
    fn compile_dict(
        &mut self,
        key: &str,
        seen: &mut BTreeSet<String>,
        label: &str,
        text: &str,
        source: Source,
        profile: bool,
        lang_default: Option<&str>,
        problems: &mut Vec<String>,
    ) -> Option<Arc<CompiledLayer>> {
        seen.insert(key.to_owned());
        let parsed: ParsedFile = if profile {
            parse_profile_dictionary(text, source)
        } else {
            parse_file(text, source)
        };
        for d in &parsed.diags {
            problems.push(render_dict_diag(d));
        }
        if parsed.diags.iter().any(is_file_level) {
            return self.dicts.get(key).cloned();
        }
        let mut rules: Vec<Rule> = parsed.rules;
        if let Some(lang) = lang_default {
            for r in &mut rules {
                if r.lang.is_none() {
                    r.lang = Some(lang.to_owned());
                }
            }
        }
        if rules.is_empty() {
            self.dicts.remove(key);
            return None;
        }
        match compile_rules(&rules, Limits::default()) {
            Ok(layer) => match check_silence(&layer, &ProbeCorpus::builtin()) {
                Ok(()) => {
                    let layer = Arc::new(layer);
                    self.dicts.insert(key.to_owned(), Arc::clone(&layer));
                    Some(layer)
                }
                Err(d) => {
                    problems.push(render_dict_diag(&d));
                    self.dicts.get(key).cloned()
                }
            },
            Err(d) => {
                let mut d = d;
                label.clone_into(&mut d.file);
                problems.push(render_dict_diag(&d));
                self.dicts.get(key).cloned()
            }
        }
    }

    fn accept_symbol(
        &mut self,
        key: &str,
        seen: &mut BTreeSet<String>,
        layer: SymbolLayer,
        problems: &mut Vec<String>,
    ) -> Option<SymbolLayer> {
        seen.insert(key.to_owned());
        let mut probe = SymbolLayers::default();
        probe.extensions.push(layer.clone());
        let built = SymbolTables::build(&probe);
        let errors: Vec<&SymbolDiag> = built
            .diagnostics()
            .iter()
            .filter(|d| {
                d.file == layer.file && matches!(d.kind, SymDiagKind::Syntax | SymDiagKind::BadTag)
            })
            .collect();
        if errors.is_empty() {
            self.symbols.insert(key.to_owned(), layer.clone());
            return Some(layer);
        }
        for d in errors {
            problems.push(render_sym_diag(d));
        }
        self.symbols.get(key).cloned()
    }

    /// Build one snapshot from the raw inputs and the profile texts.
    pub(crate) fn load(&mut self, raw: &TextRaw, pfiles: &[(String, String)]) -> TextLoad {
        let mut problems: Vec<String> = raw.notes.clone();
        let mut dicts = DictSet::default();
        let mut sym_layers = SymbolLayers::default();
        let mut dict_seen: BTreeSet<String> = BTreeSet::new();
        let mut sym_seen: BTreeSet<String> = BTreeSet::new();

        // D4 user default.
        if let Some(f) = &raw.default {
            if let Some(layer) = self.compile_dict(
                "default",
                &mut dict_seen,
                &f.name,
                &f.text,
                Source::user(&f.name),
                false,
                None,
                &mut problems,
            ) {
                dicts.set_default(Some(layer));
            }
        } else if raw.read_errors.contains("default") {
            // Transient read error: keep the last good default layer.
            dict_seen.insert("default".to_owned());
            if let Some(layer) = self.dicts.get("default").cloned() {
                dicts.set_default(Some(layer));
            }
        }

        // D3 per-voice files.
        for f in &raw.voices {
            let Some(stem) = f
                .name
                .strip_prefix("voice-")
                .and_then(|s| s.strip_suffix(".toml"))
            else {
                continue;
            };
            if !safe_voice_file_id(stem) {
                problems.push(format!("dictionaries/{}: bad_voice_file_id", f.name));
                continue;
            }
            let label = format!("dictionaries/{}", f.name);
            let voice = match declared_voice(&f.text) {
                Ok(Some(v)) => v,
                Ok(None) => stem.to_owned(),
                Err(why) => {
                    problems.push(format!("{label}: {why}"));
                    dict_seen.insert(format!("voice-file:{}", f.name));
                    if let Some((old_voice, old_layer)) = self.voices.get(&f.name).cloned() {
                        dicts.set_voice(&old_voice, old_layer);
                    }
                    continue;
                }
            };
            let key = format!("voice-file:{}", f.name);
            if let Some(layer) = self.compile_dict(
                &key,
                &mut dict_seen,
                &label,
                &f.text,
                Source::voice(stem),
                false,
                None,
                &mut problems,
            ) {
                self.voices
                    .insert(f.name.clone(), (voice.clone(), Arc::clone(&layer)));
                dicts.set_voice(&voice, layer);
            } else {
                self.voices.remove(&f.name);
            }
        }
        for key in &raw.read_errors {
            let Some(name) = key.strip_prefix("voice-file:") else {
                continue;
            };
            if let Some((voice, layer)) = self.voices.get(name).cloned() {
                dict_seen.insert(key.clone());
                dicts.set_voice(&voice, layer);
            }
        }
        self.voices
            .retain(|name, _| dict_seen.contains(&format!("voice-file:{name}")));

        // D2 profile dictionaries (only the profile files, never vendor rows).
        for (stem, text) in pfiles {
            let key = format!("profile:{stem}");
            let label = format!("profile {stem}");
            if let Some(layer) = self.compile_dict(
                &key,
                &mut dict_seen,
                &label,
                text,
                Source::profile(stem),
                true,
                None,
                &mut problems,
            ) {
                dicts.set_profile(stem, layer);
            }
        }

        // D5 extension dictionaries and S2 extension symbol tables.
        let mut ext_bytes: BTreeMap<&str, usize> = BTreeMap::new();
        for f in &raw.ext_dicts {
            let used = ext_bytes.entry(f.ext_id.as_str()).or_default();
            *used += f.text.as_ref().map_or(0, String::len);
        }
        for f in &raw.ext_symbols {
            let used = ext_bytes.entry(f.ext_id.as_str()).or_default();
            *used += f.text.as_ref().map_or(0, String::len);
        }
        let mut over: BTreeSet<&str> = BTreeSet::new();
        for (id, bytes) in &ext_bytes {
            if *bytes > MAX_EXT_DATA_BYTES {
                over.insert(id);
                problems.push(format!(
                    "extension {id}: data is {bytes} bytes, the limit is {MAX_EXT_DATA_BYTES}"
                ));
            }
        }
        for f in &raw.ext_dicts {
            let key = format!("ext:{}:{}", f.ext_id, f.file);
            if over.contains(f.ext_id.as_str()) {
                // A rejected extension contributes nothing (no last-good retention).
                continue;
            }
            if let Some(e) = &f.error {
                problems.push(format!("extension {}: {e}", f.ext_id));
                if let Some(layer) = self.dicts.get(&key).cloned() {
                    dicts.add_extension_layer(&f.ext_id, layer);
                    dict_seen.insert(key);
                }
                continue;
            }
            let Some(text) = &f.text else { continue };
            let source = Source::extension(&f.ext_id, &f.file);
            if let Some(layer) = self.compile_dict(
                &key,
                &mut dict_seen,
                &format!("{}/{}", f.ext_id, f.file),
                text,
                source,
                false,
                f.lang.as_deref(),
                &mut problems,
            ) {
                dicts.add_extension_layer(&f.ext_id, layer);
            }
        }
        for f in &raw.ext_symbols {
            let key = format!("ext:{}:{}", f.ext_id, f.file);
            if over.contains(f.ext_id.as_str()) {
                continue;
            }
            if let Some(e) = &f.error {
                problems.push(format!("extension {}: {e}", f.ext_id));
                if let Some(layer) = self.symbols.get(&key).cloned() {
                    sym_layers.extensions.push(layer);
                    sym_seen.insert(key);
                }
                continue;
            }
            let Some(text) = &f.text else { continue };
            let Some(tag) = sym_file_tag(&f.file) else {
                problems.push(format!("extension {}/{}: bad_symbol_tag", f.ext_id, f.file));
                sym_seen.insert(key);
                continue;
            };
            let layer = SymbolLayer::new(&tag, text.clone(), format!("{}/{}", f.ext_id, f.file))
                .with_extension(Arc::from(f.ext_id.as_str()));
            if let Some(layer) = self.accept_symbol(&key, &mut sym_seen, layer, &mut problems) {
                sym_layers.extensions.push(layer);
            }
        }

        // S3 user symbol tables.
        for f in &raw.user_symbols {
            let Some(tag) = f
                .name
                .strip_prefix("symbols-")
                .and_then(|s| s.strip_suffix(".dic"))
            else {
                continue;
            };
            let key = format!("user:{}", f.name);
            let Some(norm) = gorca_speech::normalize_tag(tag) else {
                problems.push(format!("symbols-{tag}.dic: bad_tag:{tag}"));
                sym_seen.insert(key);
                continue;
            };
            if f.text.len() > MAX_DICT_FILE_BYTES {
                problems.push(format!(
                    "{}: file_too_large:{}",
                    f.name, MAX_DICT_FILE_BYTES
                ));
                sym_seen.insert(key.clone());
                if let Some(old) = self.symbols.get(&key).cloned() {
                    sym_layers.users.push(old);
                }
                continue;
            }
            let layer = SymbolLayer::new(&norm, f.text.clone(), f.name.clone());
            if let Some(layer) = self.accept_symbol(&key, &mut sym_seen, layer, &mut problems) {
                sym_layers.users.push(layer);
            }
        }
        for key in &raw.read_errors {
            if !key.starts_with("user:") {
                continue;
            }
            if let Some(layer) = self.symbols.get(key).cloned() {
                sym_seen.insert(key.clone());
                sym_layers.users.push(layer);
            }
        }

        self.dicts.retain(|key, _| dict_seen.contains(key));
        self.symbols.retain(|key, _| sym_seen.contains(key));

        let symbols = SymbolTables::build(&sym_layers);
        for d in symbols.diagnostics() {
            problems.push(render_sym_diag(d));
        }
        let snapshot = Arc::new(TextSnapshot::new(Arc::new(symbols), Arc::new(dicts)));
        TextLoad { snapshot, problems }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gorca-dict-load-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("tmp dir");
        dir
    }

    #[test]
    fn loads_default_voice_profile_symbols_and_extension_files() {
        let dir = tmpdir("all");
        let dict_dir = dir.join("dictionaries");
        std::fs::create_dir_all(&dict_dir).expect("dict dir");
        std::fs::write(
            dict_dir.join("default.toml"),
            "schema = 1\n[[rule]]\nmatch = \"word\"\npattern = \"gorca\"\nreplace = \"горка\"\n",
        )
        .expect("write default");
        std::fs::write(
            dict_dir.join("voice-ru.toml"),
            "schema = 1\nlang = \"ru\"\n[[rule]]\nmatch = \"word\"\npattern = \"gorca\"\nreplace = \"горка\"\n",
        )
        .expect("write voice");
        std::fs::write(
            dir.join("symbols-ru.dic"),
            "!	восклицательный знак	all	never\n",
        )
        .expect("write symbols");
        let ext_root = dir.join("exts");
        std::fs::create_dir_all(ext_root.join("ext-a/dictionaries")).expect("ext dir");
        std::fs::write(
            ext_root.join("ext-a/dictionaries/ru.toml"),
            "schema = 1\n[[rule]]\nmatch = \"anywhere\"\npattern = \"zzz\"\nreplace = \"z\"\n",
        )
        .expect("write ext dict");
        std::fs::create_dir_all(ext_root.join("ext-a/symbols")).expect("ext symbols dir");
        std::fs::write(
            ext_root.join("ext-a/symbols/ru.dic"),
            "!	восклицательный знак	all	never\n",
        )
        .expect("write ext symbols");
        let manifest = "name = \"ext-a\"\n[matcher]\napp_name = [\"app-a\"]\n[[dictionary]]\nfile = \"dictionaries/ru.toml\"\nlang = \"ru\"\n[[symbols]]\nfile = \"symbols/ru.dic\"\n";
        let mut ext = gorca_config::profiles::parse_extension_manifest(
            "ext-a/ext.toml",
            manifest,
            gorca_config::profiles::ExtManifestKind::ExtToml,
            gorca_config::profiles::ExtTier::FirstParty,
        );
        assert!(ext.diags.is_empty(), "{:?}", ext.diags);
        ext.state = gorca_config::profiles::ExtState::Active;
        assert_eq!(ext.dictionaries.len(), 1);
        assert_eq!(ext.symbols.len(), 1);
        let raw = read_raw(Some(&dir), Some(&ext_root), std::slice::from_ref(&ext));
        assert!(raw.notes.is_empty(), "{:?}", raw.notes);
        let pfiles = vec![(
            "term".to_owned(),
            "schema = 3\n[profile]\nname = \"Term\"\n[[dictionary]]\nmatch = \"word\"\npattern = \"ls\"\nreplace = \"list\"\n".to_owned(),
        )];
        let mut loader = TextLoader::default();
        let load = loader.load(&raw, &pfiles);
        assert!(load.problems.is_empty(), "{:?}", load.problems);
        assert_eq!(
            load.snapshot.dicts.default_layer().map(|l| l.rule_count()),
            Some(1)
        );
        assert_eq!(
            load.snapshot
                .dicts
                .voice_layer("ru")
                .map(|l| l.rule_count()),
            Some(1)
        );
        assert_eq!(
            load.snapshot
                .dicts
                .profile_layer("term")
                .map(|l| l.rule_count()),
            Some(1)
        );
        assert_eq!(load.snapshot.dicts.extension_layers("ext-a").len(), 1);
        assert_eq!(
            load.snapshot.dicts.extension_layers("ext-a")[0].rule_count(),
            1
        );
        assert_eq!(load.snapshot.symbols.unknown_rule_count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_syntax_error_keeps_the_last_good_layer_and_reports_one_diagnostic() {
        let mut loader = TextLoader::default();
        let good = TextRaw {
            default: Some(RawFile {
                name: "dictionaries/default.toml".to_owned(),
                text: "schema = 1\n[[rule]]\nmatch = \"word\"\npattern = \"gorca\"\nreplace = \"горка\"\n".to_owned(),
            }),
            ..TextRaw::default()
        };
        let first = loader.load(&good, &[]);
        assert!(first.problems.is_empty());
        let bad = TextRaw {
            default: Some(RawFile {
                name: "dictionaries/default.toml".to_owned(),
                text: "[not toml".to_owned(),
            }),
            ..TextRaw::default()
        };
        let second = loader.load(&bad, &[]);
        assert_eq!(second.problems.len(), 1, "{:?}", second.problems);
        assert_eq!(
            second
                .snapshot
                .dicts
                .default_layer()
                .map(|l| l.rule_count()),
            Some(1),
            "the last good layer stays"
        );
        let gone = loader.load(&TextRaw::default(), &[]);
        assert!(gone.snapshot.dicts.default_layer().is_none());
    }

    #[test]
    fn silence_guard_rejects_a_layer() {
        let raw = TextRaw {
            default: Some(RawFile {
                name: "dictionaries/default.toml".to_owned(),
                text: "schema = 1\n[[rule]]\nmatch = \"regex\"\npattern = \".\"\nreplace = \"\"\n"
                    .to_owned(),
            }),
            ..TextRaw::default()
        };
        let mut loader = TextLoader::default();
        let load = loader.load(&raw, &[]);
        assert!(
            load.problems.iter().any(|p| p.contains("silence_guard")),
            "{:?}",
            load.problems
        );
        assert!(load.snapshot.dicts.default_layer().is_none());
    }
}

#[cfg(test)]
mod m13_tests {
    use super::*;
    use gorca_config::profiles::ext_manifest::ExtState;
    use gorca_config::profiles::{ExtDictFile, ExtSymbolFile};
    use std::os::unix::fs::PermissionsExt as _;

    fn tmpdir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gorca-dict-m13-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("tmp dir");
        dir
    }

    fn ext(id: &str, dicts: &[&str], syms: &[&str]) -> ExtContribution {
        ExtContribution {
            source: format!("{id}/ext.toml"),
            id: id.to_owned(),
            state: ExtState::Active,
            dictionaries: dicts
                .iter()
                .map(|f| ExtDictFile {
                    file: (*f).to_owned(),
                    lang: None,
                })
                .collect(),
            symbols: syms
                .iter()
                .map(|f| ExtSymbolFile {
                    file: (*f).to_owned(),
                })
                .collect(),
            ..ExtContribution::default()
        }
    }

    fn set_mode(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn extension_reads_are_bounded_deduplicated_and_reject_whole() {
        let dir = tmpdir("ext-cap");
        let ext_root = dir.join("exts");
        std::fs::create_dir_all(ext_root.join("ext-a")).unwrap();
        // Two references to one 600 KiB file: deduplicated, read once, within the 1 MiB budget.
        let big = vec![b'x'; 400 * 1024];
        std::fs::write(ext_root.join("ext-a/big.toml"), &big).unwrap();
        let e = ext(
            "ext-a",
            &["big.toml", "big.toml"],
            &["big.toml", "big.toml"],
        );
        let raw = read_raw(Some(&dir), Some(&ext_root), &[e]);
        assert!(raw.notes.is_empty(), "{:?}", raw.notes);
        assert_eq!(raw.ext_dicts.len(), 1);
        assert_eq!(raw.ext_symbols.len(), 1);
        assert_eq!(
            raw.ext_dicts[0].text.as_ref().map(String::len),
            Some(big.len())
        );

        // A single file over the 1 MiB budget is rejected whole with one diagnostic and no data.
        let huge = vec![b'y'; MAX_EXT_DATA_BYTES + 32];
        std::fs::write(ext_root.join("ext-a/huge.toml"), &huge).unwrap();
        let e = ext("ext-b", &["huge.toml", "huge.toml"], &["huge.toml"]);
        let mut e = e;
        e.source = "ext-b/ext.toml".to_owned();
        std::fs::create_dir_all(ext_root.join("ext-b")).unwrap();
        std::fs::write(ext_root.join("ext-b/huge.toml"), &huge).unwrap();
        let raw = read_raw(Some(&dir), Some(&ext_root), &[e]);
        assert_eq!(raw.notes.len(), 1, "{:?}", raw.notes);
        assert!(
            raw.notes[0].contains("exceeds the limit"),
            "{:?}",
            raw.notes
        );
        assert!(raw.ext_dicts.is_empty());
        assert!(raw.ext_symbols.is_empty());

        // Files over the per-section limit are rejected before reading.
        let nine = [
            "a.toml", "b.toml", "c.toml", "d.toml", "e.toml", "f.toml", "g.toml", "h.toml",
            "i.toml",
        ];
        let e = ext("ext-c", &nine, &[]);
        let raw = read_raw(Some(&dir), Some(&ext_root), &[e]);
        assert_eq!(raw.notes.len(), 1, "{:?}", raw.notes);
        assert!(raw.notes[0].contains("more than 8"), "{:?}", raw.notes);
        assert!(raw.ext_dicts.is_empty());

        // The cumulative budget is shared over distinct files: no partial data is retained.
        std::fs::create_dir_all(ext_root.join("ext-d")).unwrap();
        for name in ["one.toml", "two.toml", "three.toml"] {
            std::fs::write(ext_root.join("ext-d").join(name), &big).unwrap();
        }
        let e = ext("ext-d", &["one.toml", "two.toml", "three.toml"], &[]);
        let raw = read_raw(Some(&dir), Some(&ext_root), &[e]);
        assert_eq!(raw.notes.len(), 1, "{:?}", raw.notes);
        assert!(
            raw.notes[0].contains("exceeds the limit"),
            "{:?}",
            raw.notes
        );
        assert!(
            raw.ext_dicts.is_empty(),
            "no partial extension data retained"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn transient_read_errors_keep_last_good_layers_and_recover() {
        let dir = tmpdir("transient");
        let dict_dir = dir.join("dictionaries");
        std::fs::create_dir_all(&dict_dir).unwrap();
        let write = |path: &Path, text: &str| {
            std::fs::write(path, text).unwrap();
            set_mode(path, 0o600);
        };
        let default = dict_dir.join("default.toml");
        let voice = dict_dir.join("voice-ru.toml");
        let user_sym = dir.join("symbols-ru.dic");
        write(
            &default,
            "schema = 1\n[[rule]]\nmatch = \"word\"\npattern = \"gorca\"\nreplace = \"горка\"\n",
        );
        write(
            &voice,
            "schema = 1\n[[rule]]\nmatch = \"word\"\npattern = \"gorca\"\nreplace = \"голос\"\n",
        );
        write(&user_sym, "!\tсвоя\tall\tnever\n");
        let ext_root = dir.join("exts");
        let ext_dict = ext_root.join("ext-a/dictionaries/ru.toml");
        let ext_sym = ext_root.join("ext-a/symbols/en.dic");
        std::fs::create_dir_all(ext_dict.parent().unwrap()).unwrap();
        std::fs::create_dir_all(ext_sym.parent().unwrap()).unwrap();
        write(
            &ext_dict,
            "schema = 1\n[[rule]]\nmatch = \"word\"\npattern = \"zzz\"\nreplace = \"z\"\n",
        );
        write(&ext_sym, "?\text-question\tall\tnever\n");
        let e = ext("ext-a", &["dictionaries/ru.toml"], &["symbols/en.dic"]);

        let raw1 = read_raw(Some(&dir), Some(&ext_root), std::slice::from_ref(&e));
        assert!(raw1.read_errors.is_empty(), "{:?}", raw1.read_errors);
        let mut loader = TextLoader::default();
        let load1 = loader.load(&raw1, &[]);
        assert!(load1.problems.is_empty(), "{:?}", load1.problems);
        assert_eq!(
            load1.snapshot.dicts.default_layer().map(|l| l.rule_count()),
            Some(1)
        );
        assert_eq!(
            load1
                .snapshot
                .dicts
                .voice_layer("ru")
                .map(|l| l.rule_count()),
            Some(1)
        );
        assert_eq!(load1.snapshot.dicts.extension_layers("ext-a").len(), 1);
        assert_eq!(
            load1.snapshot.symbols.table_for("ru").process("!", 3),
            "своя"
        );
        assert_eq!(
            load1.snapshot.symbols.table_for("en").process("?", 3),
            "ext-question"
        );
        let ptr = |load: &TextLoad| {
            (
                Arc::as_ptr(load.snapshot.dicts.default_layer().expect("default")),
                Arc::as_ptr(load.snapshot.dicts.voice_layer("ru").expect("voice")),
                Arc::as_ptr(&load.snapshot.dicts.extension_layers("ext-a")[0]),
            )
        };
        let p1 = ptr(&load1);

        // Every file becomes unreadable: last-good layers stay, errors are recorded and hashed.
        for p in [&default, &voice, &user_sym, &ext_dict, &ext_sym] {
            set_mode(p, 0o000);
        }
        let raw2 = read_raw(Some(&dir), Some(&ext_root), std::slice::from_ref(&e));
        assert!(!raw2.notes.is_empty(), "read problems are reported");
        for key in [
            "default",
            "voice-file:voice-ru.toml",
            "user:symbols-ru.dic",
            "ext:ext-a:dictionaries/ru.toml",
            "ext:ext-a:symbols/en.dic",
        ] {
            assert!(
                raw2.read_errors.contains(key),
                "missing {key}: {:?}",
                raw2.read_errors
            );
        }
        assert_ne!(raw_hash(&raw2, &[]), raw_hash(&raw1, &[]));
        let load2 = loader.load(&raw2, &[]);
        assert_eq!(
            load2.snapshot.dicts.default_layer().map(|l| l.rule_count()),
            Some(1)
        );
        assert_eq!(
            load2
                .snapshot
                .dicts
                .voice_layer("ru")
                .map(|l| l.rule_count()),
            Some(1)
        );
        assert_eq!(load2.snapshot.dicts.extension_layers("ext-a").len(), 1);
        assert_eq!(
            load2.snapshot.symbols.table_for("ru").process("!", 3),
            "своя"
        );
        assert_eq!(
            load2.snapshot.symbols.table_for("en").process("?", 3),
            "ext-question"
        );
        assert_eq!(
            ptr(&load2),
            p1,
            "the last-good compiled layers are retained"
        );
        assert!(
            load2
                .problems
                .iter()
                .any(|p| p.contains("dictionaries/default.toml")),
            "{:?}",
            load2.problems
        );

        // The files are readable again with new content: the layers recompile and recover.
        for p in [&default, &voice, &user_sym, &ext_dict, &ext_sym] {
            set_mode(p, 0o600);
        }
        write(
            &default,
            "schema = 1\n[[rule]]\nmatch = \"word\"\npattern = \"gorca\"\nreplace = \"новый\"\n",
        );
        write(
            &voice,
            "schema = 1\n[[rule]]\nmatch = \"word\"\npattern = \"gorca\"\nreplace = \"новый-голос\"\n",
        );
        write(&user_sym, "!\tновая\tall\tnever\n");
        write(&ext_sym, "?\text-new\tall\tnever\n");
        let raw3 = read_raw(Some(&dir), Some(&ext_root), std::slice::from_ref(&e));
        assert!(raw3.read_errors.is_empty(), "{:?}", raw3.read_errors);
        assert!(raw3.notes.is_empty(), "{:?}", raw3.notes);
        assert_ne!(raw_hash(&raw3, &[]), raw_hash(&raw2, &[]));
        let load3 = loader.load(&raw3, &[]);
        assert!(load3.problems.is_empty(), "{:?}", load3.problems);
        assert_ne!(ptr(&load3), p1, "restored files recompile into new layers");
        assert_eq!(
            load3.snapshot.symbols.table_for("ru").process("!", 3),
            "новая"
        );
        assert_eq!(
            load3.snapshot.symbols.table_for("en").process("?", 3),
            "ext-new"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn symlinks_and_fifos_are_never_read_or_blocked() {
        let dir = tmpdir("symlink-fifo");
        let dict_dir = dir.join("dictionaries");
        std::fs::create_dir_all(&dict_dir).unwrap();
        let victim = dir.join("victim.toml");
        std::fs::write(&victim, "schema = 1\n").unwrap();
        std::os::unix::fs::symlink(&victim, dict_dir.join("default.toml")).unwrap();
        let fifo = dict_dir.join("voice-ru.toml");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(status.success());
        let raw = read_raw(Some(&dir), None, &[]);
        assert!(raw.default.is_none(), "a symlink is refused");
        assert!(raw.voices.is_empty(), "a FIFO is not read");
        assert!(raw.read_errors.contains("default"), "{:?}", raw.read_errors);
        assert!(
            raw.notes
                .iter()
                .any(|n| n.contains("Too many levels") || n.contains("symbolic")),
            "{:?}",
            raw.notes
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
