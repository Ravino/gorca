// SPDX-License-Identifier: GPL-3.0-or-later
//! `gorca dict list|check|add|remove|import|export|preview` (ADR-0017 section 2.8) and the
//! dictionary/symbol part of `gorca config check`.
//!
//! The CLI is a terminal tool: it never contacts a running daemon and never speaks. Writes hold
//! an exclusive `flock` on `<target>.lock`, re-check the content hash right before the atomic
//! replace (temp + fsync + rename, mode 0600) and always refuse symbolic links. Every import is
//! validated as a whole candidate layer first (syntax, compile, silence guard); a rejected
//! candidate leaves the target untouched.

use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gorca_config::Punct as ConfigPunct;
use gorca_config::profiles::naming::is_valid_file_id;
use gorca_output_api::VoiceSetup;
use gorca_speech::dict::{
    CompiledLayer, DictSet, LayerSlot, Limits, Rule, RuleKind, Source, apply_layer, check_silence,
    compile_rules, parse_file, parse_profile_dictionary, wildcard_to_regex,
};
use gorca_speech::lang::LangPlan;
use gorca_speech::normalize_tag;
use gorca_speech::pipeline::{DictScope, TextRuntime, TextSnapshot, apply_to_text};
use gorca_speech::symbols::{SymDiagKind, SymbolDiag, SymbolLayer, SymbolLayers, SymbolTables};
use gorca_speech::{How, Punct as SpeechPunct};
use rustix::fs::{FlockOperation, OFlags};
use smallvec::SmallVec;
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, value};

use crate::cli::{
    DictAdd, DictCheck, DictCmd, DictExport, DictFormat, DictImport, DictList, DictPreview,
    DictRemove,
};
use crate::dict_load::{declared_voice, render_dict_diag, render_sym_diag, safe_voice_file_id};

/// Largest file read for a dictionary or symbol target (ADR-0017 DF-2).
pub(crate) const MAX_DATA_BYTES: usize = 1024 * 1024;
/// Largest import source file read (an interchange file is not loaded at runtime).
const MAX_SOURCE_BYTES: usize = 8 * 1024 * 1024;
/// Most entries examined in one directory (hostile directory guard).
const MAX_DIR_ENTRIES: usize = 256;
/// How many times a `--force` edit recomputes on a moving target before giving up.
const FORCE_ATTEMPTS: usize = 3;

/// The result of one CLI command: text for stdout and stderr and the process exit status.
#[derive(Clone, Debug, Default)]
pub struct DictOutput {
    pub stdout: String,
    pub stderr: String,
    pub ok: bool,
}

impl DictOutput {
    fn failed(stderr: impl Into<String>) -> Self {
        let mut s = stderr.into();
        if !s.ends_with('\n') {
            s.push('\n');
        }
        Self {
            stdout: String::new(),
            stderr: s,
            ok: false,
        }
    }

    fn with_stderr(mut self, text: &str) -> Self {
        if !text.is_empty() {
            self.stderr.push_str(text);
            if !self.stderr.ends_with('\n') {
                self.stderr.push('\n');
            }
        }
        self
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum DictError {
    #[error("{0}")]
    Msg(String),
    #[error("refusing to use a symbolic link: {0}")]
    Symlink(String),
    #[error("{path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("the target file changed on disk; rerun the command, or pass --force to overwrite")]
    Changed,
}

pub(crate) type DResult<T> = Result<T, DictError>;

fn msg<T>(s: impl Into<String>) -> DResult<T> {
    Err(DictError::Msg(s.into()))
}

fn io_err(path: &Path, source: std::io::Error) -> DictError {
    DictError::Io {
        path: path.display().to_string(),
        source,
    }
}

fn err_text(e: &DictError) -> String {
    e.to_string()
}

fn has_ext(name: &str, ext: &str) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(ext))
}

fn line(text: impl Into<String>) -> String {
    let mut s = text.into();
    if !s.ends_with('\n') {
        s.push('\n');
    }
    s
}

fn config_dir_of(config_path: Option<&Path>, default_path: Option<&Path>) -> Option<PathBuf> {
    let p = config_path.or(default_path)?;
    Some(
        p.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf(),
    )
}

/// The settings file whose shared lock guards profile edits (SF-4).
fn settings_path_of(config_path: Option<&Path>, default_path: Option<&Path>) -> Option<PathBuf> {
    config_path.or(default_path).map(Path::to_path_buf)
}

fn needed_config_dir(config_path: Option<&Path>, default_path: Option<&Path>) -> DResult<PathBuf> {
    config_dir_of(config_path, default_path).ok_or_else(|| {
        DictError::Msg("no configuration file path is known; pass --config PATH".to_owned())
    })
}

// ---- bounded, symlink-aware file reading and atomic writing --------------------------------

/// Read a regular file up to `max + 1` bytes. `None` when it does not exist. Symbolic links
/// are refused when `refuse_symlink` is set (all configuration targets, writes in particular).
/// The open is non-blocking and, for refused links, `O_NOFOLLOW`; the opened descriptor is
/// checked with `fstat` so a FIFO, device or swapped link never blocks the CLI (SF-11).
pub(crate) fn read_checked(
    path: &Path,
    max: usize,
    refuse_symlink: bool,
) -> DResult<Option<String>> {
    let mut flags = OFlags::NONBLOCK;
    if refuse_symlink {
        flags |= OFlags::NOFOLLOW;
    }
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits().cast_signed())
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e)
            if refuse_symlink
                && e.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) =>
        {
            return Err(DictError::Symlink(path.display().to_string()));
        }
        Err(e) => return Err(io_err(path, e)),
    };
    let meta = file.metadata().map_err(|e| io_err(path, e))?;
    if !meta.is_file() {
        return msg(format!("{}: not a regular file", path.display()));
    }
    let len_hint = meta.len();
    let mut buf = Vec::with_capacity(usize::try_from(len_hint).unwrap_or(0).min(64 * 1024));
    file.take((max as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| io_err(path, e))?;
    String::from_utf8(buf)
        .map(Some)
        .map_err(|_| DictError::Msg(format!("{}: not UTF-8", path.display())))
}

/// Read a user-supplied read-only file (list/check/export/preview source), following symlinks.
fn read_user_file(path: &Path, max: usize) -> DResult<String> {
    let text = read_checked(path, max, false)?
        .ok_or_else(|| DictError::Msg(format!("{}: file not found", path.display())))?;
    if text.len() > max {
        return msg(format!(
            "{}: file too large (limit {max} bytes)",
            path.display()
        ));
    }
    Ok(text)
}

/// Read a configuration target without following symbolic links.
fn read_config_target(path: &Path, require_exists: bool) -> DResult<String> {
    match read_checked(path, MAX_DATA_BYTES, true)? {
        Some(t) => Ok(t),
        None if require_exists => msg(format!("{}: file not found", path.display())),
        None => Ok(String::new()),
    }
}

pub(crate) fn strip_bom(text: &str) -> &str {
    text.strip_prefix('\u{FEFF}').unwrap_or(text)
}

fn lock_path(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(".lock");
    PathBuf::from(s)
}

/// Replace `path` atomically: a private temporary file in the same directory, fsync, rename,
/// directory fsync. Refuses a symbolic link target and writes with mode 0600.
fn write_atomic(path: &Path, text: &str) -> DResult<()> {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(DictError::Symlink(path.display().to_string()));
        }
        if !meta.is_file() {
            return msg(format!("{}: not a regular file", path.display()));
        }
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|e| io_err(parent, e))?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| DictError::Msg(format!("{}: bad file name", path.display())))?;
    let mut last: Option<std::io::Error> = None;
    for attempt in 0..8u32 {
        let tmp = parent.join(format!(
            ".{name}.gorca-tmp.{}.{attempt}",
            std::process::id()
        ));
        let mut f = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(OFlags::NOFOLLOW.bits().cast_signed())
            .open(&tmp)
        {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                last = Some(e);
                continue;
            }
            Err(e) => return Err(io_err(&tmp, e)),
        };
        let written = f
            .write_all(text.as_bytes())
            .and_then(|()| f.set_permissions(std::fs::Permissions::from_mode(0o600)))
            .and_then(|()| f.sync_all());
        drop(f);
        if let Err(e) = written {
            let _ = std::fs::remove_file(&tmp);
            return Err(io_err(&tmp, e));
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(io_err(path, e));
        }
        if let Ok(d) = std::fs::File::open(parent) {
            let _ = d.sync_all();
        }
        return Ok(());
    }
    Err(io_err(
        path,
        last.unwrap_or_else(|| std::io::Error::other("too many temporary files")),
    ))
}

/// Apply a pure edit to `path` under the shared lock, with the hash guard (ADR-0017 PI-3).
///
/// The edit closure runs inside the lock, so a slow validation (compiling up to the rule cap)
/// happens before the final hash re-check. When the file changed on disk and `force` is set,
/// the edit is recomputed on the fresh text; without `force` the target stays untouched.
fn edit_locked<T>(
    path: &Path,
    must_exist: bool,
    force: bool,
    edit: &dyn Fn(&str) -> DResult<(String, T)>,
) -> DResult<T> {
    edit_locked_with(path, None, must_exist, force, edit)
}

/// `edit_locked`, optionally under the shared settings lock (`<settings>.lock`) instead of
/// `<path>.lock`. Profile files are written by the daemon under the settings lock, so the CLI
/// must take the same lock to avoid lost updates (SF-4).
pub(crate) fn edit_locked_with<T>(
    path: &Path,
    settings_lock: Option<&Path>,
    must_exist: bool,
    force: bool,
    edit: &dyn Fn(&str) -> DResult<(String, T)>,
) -> DResult<T> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|e| io_err(parent, e))?;
    let lock = lock_path(settings_lock.unwrap_or(path));
    if let Some(dir) = lock.parent()
        && !dir.as_os_str().is_empty()
    {
        std::fs::create_dir_all(dir).map_err(|e| io_err(dir, e))?;
    }
    if let Ok(meta) = std::fs::symlink_metadata(&lock)
        && meta.file_type().is_symlink()
    {
        return Err(DictError::Symlink(lock.display().to_string()));
    }
    let lf = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits().cast_signed())
        .open(&lock)
        .map_err(|e| {
            if e.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) {
                DictError::Symlink(lock.display().to_string())
            } else {
                io_err(&lock, e)
            }
        })?;
    if !lf.metadata().map_err(|e| io_err(&lock, e))?.is_file() {
        return msg(format!("{}: not a regular file", lock.display()));
    }
    rustix::fs::flock(&lf, FlockOperation::LockExclusive)
        .map_err(|e| io_err(&lock, std::io::Error::from_raw_os_error(e.raw_os_error())))?;

    let initial_opt = read_checked(path, MAX_DATA_BYTES, true)?;
    if initial_opt.is_none() && must_exist {
        return msg(format!("{}: file not found", path.display()));
    }
    let current = initial_opt.unwrap_or_default();
    if current.len() > MAX_DATA_BYTES {
        return msg(format!(
            "{}: file_too_large:{MAX_DATA_BYTES}",
            path.display()
        ));
    }
    let candidate;
    let meta_out;
    let mut base = current;
    for attempt in 0..FORCE_ATTEMPTS {
        let (text, meta) = edit(&base)?;
        let fresh = read_checked(path, MAX_DATA_BYTES, true)?.unwrap_or_default();
        if fresh.len() > MAX_DATA_BYTES {
            return msg(format!(
                "{}: file_too_large:{MAX_DATA_BYTES}",
                path.display()
            ));
        }
        if fresh != base {
            if !force {
                return Err(DictError::Changed);
            }
            if attempt + 1 == FORCE_ATTEMPTS {
                return msg(format!(
                    "{}: the file kept changing on disk; nothing was written",
                    path.display()
                ));
            }
            base = fresh;
            continue;
        }
        candidate = text;
        meta_out = meta;
        if candidate == base {
            return Ok(meta_out);
        }
        if let Ok(meta) = std::fs::symlink_metadata(path)
            && meta.file_type().is_symlink()
        {
            return Err(DictError::Symlink(path.display().to_string()));
        }
        write_atomic(path, &candidate)?;
        return Ok(meta_out);
    }
    msg(format!(
        "{}: the file kept changing on disk; nothing was written",
        path.display()
    ))
}

// ---- rules and validation helpers ----------------------------------------------------------

pub(crate) fn parse_rules_text(
    kind: TargetKind,
    text: &str,
    label: &str,
) -> gorca_speech::dict::ParsedFile {
    let source = match kind {
        TargetKind::Profile => Source::profile(label),
        TargetKind::Dict | TargetKind::Symbols => Source::user(label),
    };
    match kind {
        TargetKind::Profile => parse_profile_dictionary(text, source),
        TargetKind::Dict | TargetKind::Symbols => parse_file(text, source),
    }
}

fn diag_lines(diags: &[gorca_speech::dict::DictDiag]) -> Vec<String> {
    diags.iter().map(render_dict_diag).collect()
}

fn compile_error_line(label: &str, message: &str) -> String {
    format!("{label}: {message}")
}

/// Validate a complete candidate dictionary file: syntax, compile and the silence guard.
/// Returns the warnings; any error is `DictError::Msg` with every diagnostic joined.
pub(crate) fn validate_dict_text(
    kind: TargetKind,
    text: &str,
    label: &str,
) -> DResult<Vec<String>> {
    let parsed = parse_rules_text(kind, text, label);
    let mut errors: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    for d in &parsed.diags {
        if d.kind.is_error() {
            errors.push(render_dict_diag(d));
        } else {
            warnings.push(render_dict_diag(d));
        }
    }
    if parsed.has_errors() {
        return Err(DictError::Msg(errors.join("\n")));
    }
    if !parsed.rules.is_empty() {
        match compile_rules(&parsed.rules, Limits::default()) {
            Ok(layer) => {
                if let Err(d) = check_silence(&layer, &gorca_speech::dict::ProbeCorpus::builtin()) {
                    errors.push(compile_error_line(label, &d.message));
                }
            }
            Err(d) => errors.push(compile_error_line(label, &d.message)),
        }
    }
    if errors.is_empty() {
        Ok(warnings)
    } else {
        Err(DictError::Msg(errors.join("\n")))
    }
}

fn validate_literal_rule(rule: &Rule) -> Result<(), String> {
    let limits = Limits::default();
    let check_text = |value: &str, what: &str| -> Result<(), String> {
        if value.chars().any(|c| c.is_control() && c != '\t') {
            return Err(format!("control_{what}"));
        }
        if value.contains(['\n', '\r']) {
            return Err(format!("newline_{what}"));
        }
        Ok(())
    };
    if rule.kind == RuleKind::Regex {
        return Err("regex rule sent to the literal validator".to_owned());
    }
    check_text(&rule.pattern, "pattern")?;
    check_text(&rule.replace, "replace")?;
    if rule.pattern.is_empty() {
        return Err("empty_pattern".to_owned());
    }
    if rule.pattern.chars().count() > limits.max_pattern_scalars {
        return Err(format!(
            "limit_pattern_scalars:{}",
            limits.max_pattern_scalars
        ));
    }
    if rule.pattern.len() > limits.max_pattern_bytes {
        return Err(format!("limit_pattern_bytes:{}", limits.max_pattern_bytes));
    }
    if rule.replace.chars().count() > limits.max_replace_scalars {
        return Err(format!(
            "limit_replace_scalars:{}",
            limits.max_replace_scalars
        ));
    }
    if rule.replace.len() > limits.max_replace_bytes {
        return Err(format!("limit_replace_bytes:{}", limits.max_replace_bytes));
    }
    if let Some(lang) = &rule.lang
        && lang != "*"
        && normalize_tag(lang).is_none()
    {
        return Err(format!("bad_lang:{lang}"));
    }
    Ok(())
}

pub(crate) fn validate_single_rule(rule: &Rule) -> Result<(), String> {
    match rule.kind {
        RuleKind::Regex => compile_rules(std::slice::from_ref(rule), Limits::default())
            .map(|_| ())
            .map_err(|d| d.message),
        // Literal rules are validated cheaply per rule; the candidate layer still compiles
        // them together before anything is written (so the Aho-Corasick memory limit is
        // enforced on the whole file).
        RuleKind::Anywhere | RuleKind::Word | RuleKind::Prefix | RuleKind::Suffix => {
            validate_literal_rule(rule)
        }
    }
}

/// Collect the diagnostics of one user symbol layer (syntax errors and unknown-rule counts).
pub(crate) fn symbol_layer_diags(
    tag: &str,
    text: &str,
    label: &str,
) -> (Vec<SymbolDiag>, usize, usize) {
    let layer = SymbolLayer::new(tag, text.to_owned(), label.to_owned());
    let mut layers = SymbolLayers::default();
    layers.users.push(layer);
    let built = SymbolTables::build(&layers);
    let mut diags: Vec<SymbolDiag> = Vec::new();
    let mut errors = 0usize;
    let mut unknown = 0usize;
    for d in built.diagnostics() {
        if d.file != label {
            continue;
        }
        match d.kind {
            SymDiagKind::Syntax | SymDiagKind::BadTag => errors += 1,
            SymDiagKind::UnknownRule => unknown += 1,
            SymDiagKind::IgnoredRule => {}
        }
        diags.push(d.clone());
    }
    (diags, errors, unknown)
}

pub(crate) fn symbol_errors(tag: &str, text: &str, label: &str) -> DResult<Vec<String>> {
    let (diags, errors, _unknown) = symbol_layer_diags(tag, text, label);
    let mut warnings = Vec::new();
    let mut fatal = Vec::new();
    for d in &diags {
        match d.kind {
            SymDiagKind::Syntax | SymDiagKind::BadTag => fatal.push(render_sym_diag(d)),
            SymDiagKind::UnknownRule | SymDiagKind::IgnoredRule => {
                if d.kind == SymDiagKind::UnknownRule {
                    warnings.push(render_sym_diag(d));
                }
            }
        }
    }
    if errors > 0 || !fatal.is_empty() {
        Err(DictError::Msg(fatal.join("\n")))
    } else {
        Ok(warnings)
    }
}

/// The symbol file tag convention: `symbols-<tag>.dic` or `<tag>.dic`, normalized.
pub(crate) fn symbol_tag_of_name(name: &str) -> Option<String> {
    let stem = name.strip_suffix(".dic")?;
    let tag = stem.strip_prefix("symbols-").unwrap_or(stem);
    normalize_tag(tag).map(|t| t.to_string())
}

// ---- target resolution (IM-1) ---------------------------------------------------------------

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum TargetKind {
    Dict,
    Profile,
    Symbols,
}

#[derive(Clone, Debug)]
pub(crate) struct ResolvedTarget {
    pub(crate) kind: TargetKind,
    pub(crate) path: PathBuf,
    pub(crate) label: String,
    /// Voice id or symbol tag where the target spec names one.
    pub(crate) id: Option<String>,
}

fn reject_temporary(spec: &str) -> DResult<()> {
    if spec == "temporary" || spec == "temp" {
        return Err(DictError::Msg(
            "temporary dictionaries exist only in the engine (session layer); the CLI cannot \
             import into or export from them"
                .to_owned(),
        ));
    }
    Ok(())
}

/// Find the `voice-*.toml` file whose exact `voice` field (or stem when the field is absent)
/// matches `id` (ADR-0017 D3). Returns the default path when no existing file matches.
fn resolve_voice_path(config_dir: &Path, id: &str) -> DResult<PathBuf> {
    if !safe_voice_file_id(id) {
        return msg(format!("invalid voice id: {id}"));
    }
    let dir = config_dir.join("dictionaries");
    let direct = dir.join(format!("voice-{id}.toml"));
    let rd = match std::fs::read_dir(&dir) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(direct),
        Err(e) => return Err(io_err(&dir, e)),
    };
    let mut names: Vec<String> = Vec::new();
    for ent in rd.flatten().take(MAX_DIR_ENTRIES) {
        let Some(name) = ent.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name.starts_with("voice-") && has_ext(&name, "toml") {
            names.push(name);
        }
    }
    names.sort();
    for name in names {
        let Some(stem) = Path::new(&name)
            .file_stem()
            .and_then(std::ffi::OsStr::to_str)
            .and_then(|s| s.strip_prefix("voice-"))
        else {
            continue;
        };
        let path = dir.join(&name);
        let Ok(Some(text)) = read_checked(&path, MAX_DATA_BYTES, true) else {
            continue;
        };
        match declared_voice(&text) {
            Ok(Some(v)) if v == id => return Ok(path),
            Ok(None) if stem == id => return Ok(path),
            _ => {}
        }
    }
    Ok(direct)
}

pub(crate) fn resolve_target(spec: &str, config_dir: &Path) -> DResult<ResolvedTarget> {
    reject_temporary(spec)?;
    if spec == "default" {
        let path = config_dir.join("dictionaries").join("default.toml");
        return Ok(ResolvedTarget {
            kind: TargetKind::Dict,
            label: path.display().to_string(),
            path,
            id: None,
        });
    }
    if let Some(id) = spec.strip_prefix("voice:") {
        let path = resolve_voice_path(config_dir, id)?;
        return Ok(ResolvedTarget {
            kind: TargetKind::Dict,
            label: path.display().to_string(),
            path,
            id: Some(id.to_owned()),
        });
    }
    if let Some(id) = spec.strip_prefix("profile:") {
        if !is_valid_file_id(id) {
            return msg(format!("invalid profile id: {id}"));
        }
        let path = config_dir.join("profiles").join(format!("{id}.toml"));
        return Ok(ResolvedTarget {
            kind: TargetKind::Profile,
            label: path.display().to_string(),
            path,
            id: Some(id.to_owned()),
        });
    }
    if let Some(tag) = spec.strip_prefix("symbols:") {
        let norm = normalize_tag(tag)
            .ok_or_else(|| DictError::Msg(format!("invalid symbol table tag: {tag}")))?;
        let path = config_dir.join(format!("symbols-{norm}.dic"));
        return Ok(ResolvedTarget {
            kind: TargetKind::Symbols,
            label: path.display().to_string(),
            path,
            id: Some(norm.to_string()),
        });
    }
    msg(format!(
        "unknown target `{spec}`; expected default, voice:<id>, profile:<id>, symbols:<tag> \
         (temporary is engine-only)"
    ))
}

fn looks_like_profile(path: &Path, config_dir: Option<&Path>) -> bool {
    if let Some(dir) = config_dir
        && path.starts_with(dir.join("profiles"))
    {
        return true;
    }
    path.parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        == Some("profiles")
}

// ---- document editing ----------------------------------------------------------------------

pub(crate) fn parse_doc(current: &str, label: &str) -> DResult<DocumentMut> {
    current
        .parse::<DocumentMut>()
        .map_err(|e| DictError::Msg(format!("{label}: {e}")))
}

fn append_rule_tables(doc: &mut DocumentMut, key: &str, rules: &[Rule]) -> DResult<()> {
    let root = doc.as_table_mut();
    if !root.contains_key(key) {
        root.insert(key, Item::ArrayOfTables(ArrayOfTables::new()));
    }
    let Some(aot) = root.get_mut(key).and_then(Item::as_array_of_tables_mut) else {
        return msg(format!("`{key}` is not an array of tables"));
    };
    for r in rules {
        let mut t = Table::new();
        t["match"] = value(r.kind.as_str());
        t["pattern"] = value(r.pattern.as_str());
        t["replace"] = value(r.replace.as_str());
        if r.case {
            t["case"] = value(true);
        }
        if let Some(lang) = &r.lang {
            t["lang"] = value(lang.as_str());
        }
        aot.push(t);
    }
    Ok(())
}

fn new_doc(voice_id: Option<&str>) -> DocumentMut {
    let mut doc = DocumentMut::new();
    doc["schema"] = value(1i64);
    if let Some(v) = voice_id {
        doc["voice"] = value(v);
    }
    doc
}

pub(crate) fn build_candidate(
    kind: TargetKind,
    current: &str,
    label: &str,
    voice_id: Option<&str>,
    rules: &[Rule],
    comment: Option<&str>,
) -> DResult<String> {
    let mut doc = if current.trim().is_empty() {
        if kind == TargetKind::Profile {
            parse_doc(current, label)?
        } else {
            new_doc(voice_id)
        }
    } else {
        parse_doc(current, label)?
    };
    let key = if kind == TargetKind::Profile {
        "dictionary"
    } else {
        "rule"
    };
    append_rule_tables(&mut doc, key, rules)?;
    let body = doc.to_string();
    let mut out = String::new();
    if let Some(c) = comment {
        out.push_str(c);
        if !c.ends_with('\n') {
            out.push('\n');
        }
    }
    out.push_str(&body);
    Ok(out)
}

pub(crate) fn selector_rule(rules: &[Rule], selector: &str) -> Option<Rule> {
    if let Ok(id) = selector.parse::<u32>() {
        if id == 0 {
            return None;
        }
        return rules.iter().find(|r| r.id == id).cloned();
    }
    rules.iter().find(|r| r.pattern == selector).cloned()
}

fn table_matches_rule(table: &Table, target: &Rule, default_lang: Option<&str>) -> (bool, bool) {
    // Returns (field match, explicit id match).
    let explicit_id = table
        .get("id")
        .and_then(Item::as_integer)
        .and_then(|v| u32::try_from(v).ok());
    let Some(kind) = table
        .get("match")
        .and_then(Item::as_str)
        .and_then(RuleKind::parse)
    else {
        return (false, false);
    };
    let Some(pattern) = table.get("pattern").and_then(Item::as_str) else {
        return (false, false);
    };
    let Some(replace) = table.get("replace").and_then(Item::as_str) else {
        return (false, false);
    };
    let case = table.get("case").and_then(Item::as_bool).unwrap_or(false);
    let lang: Option<String> = match table.get("lang") {
        None => default_lang.map(str::to_owned),
        Some(item) => {
            let Some(tag) = item.as_str() else {
                return (false, false);
            };
            if tag.is_empty() || tag == "*" {
                None
            } else {
                match normalize_tag(tag) {
                    Some(t) => Some(t.to_string()),
                    None => return (false, false),
                }
            }
        }
    };
    let fields = kind == target.kind
        && pattern == target.pattern
        && replace == target.replace
        && case == target.case
        && lang.as_deref() == target.lang.as_deref();
    (fields, explicit_id == Some(target.id))
}

fn default_lang_of(doc: &DocumentMut, profile: bool) -> Option<String> {
    if profile {
        return None;
    }
    let item = doc.as_table().get("lang")?;
    let tag = item.as_str()?;
    if tag.is_empty() || tag == "*" {
        return None;
    }
    normalize_tag(tag).map(|t| t.to_string())
}

pub(crate) fn remove_rule_table(doc: &mut DocumentMut, profile: bool, target: &Rule) -> bool {
    let keys: [&str; 2] = if profile {
        ["dictionary", "rule"]
    } else {
        ["rule", "dictionary"]
    };
    let default_lang = default_lang_of(doc, profile);
    let mut found: Option<(&'static str, usize)> = None;
    let mut fallback: Option<(&'static str, usize)> = None;
    'outer: for key in keys {
        let Some(aot) = doc.as_table().get(key).and_then(Item::as_array_of_tables) else {
            continue;
        };
        for (idx, table) in aot.iter().enumerate() {
            let (fields, id_match) = table_matches_rule(table, target, default_lang.as_deref());
            if fields {
                if id_match {
                    found = Some((key, idx));
                    break 'outer;
                }
                if fallback.is_none() {
                    fallback = Some((key, idx));
                }
            }
        }
    }
    let Some((key, idx)) = found.or(fallback) else {
        return false;
    };
    let root = doc.as_table_mut();
    let removed = if let Some(aot) = root.get_mut(key).and_then(Item::as_array_of_tables_mut) {
        aot.remove(idx);
        true
    } else {
        false
    };
    if removed {
        cleanup_array(root, key);
    }
    removed
}

fn cleanup_array(root: &mut Table, key: &str) {
    let empty = root
        .get(key)
        .and_then(Item::as_array_of_tables)
        .is_some_and(ArrayOfTables::is_empty);
    if empty {
        root.remove(key);
    }
}

pub(crate) fn toml_line_label(path: &Path) -> String {
    path.display().to_string()
}

// ---- NVDA and Orca interchange (IM-2 .. IM-4) ----------------------------------------------

pub(crate) struct ImportedRules {
    pub(crate) rules: Vec<Rule>,
    pub(crate) skipped: usize,
    pub(crate) rejected: usize,
    pub(crate) diagnostics: Vec<String>,
}

fn python_pattern_to_rust(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len() + 4);
    let mut rest = pattern;
    while let Some(i) = rest.find("(?P<") {
        out.push_str(&rest[..i]);
        out.push_str("(?<");
        rest = &rest[i + 4..];
    }
    out.push_str(rest);
    out
}

/// Python replacement syntax (`\1`, `\g<name>`, `\\`, literal `$`) to Rust regex expansion.
fn python_replacement_to_rust(replacement: &str) -> Result<String, String> {
    let mut out = String::with_capacity(replacement.len() + 8);
    let mut it = replacement.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '$' => out.push_str("$$"),
            '\\' => match it.next() {
                None => return Err("trailing backslash in replacement".to_owned()),
                Some('\\') => out.push('\\'),
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('g') => {
                    if it.peek() != Some(&'<') {
                        return Err("unsupported replacement \\g without <group>".to_owned());
                    }
                    it.next();
                    let mut name = String::new();
                    let mut closed = false;
                    for nc in it.by_ref() {
                        if nc == '>' {
                            closed = true;
                            break;
                        }
                        name.push(nc);
                    }
                    if !closed || name.is_empty() {
                        return Err("unsupported replacement \\g group reference".to_owned());
                    }
                    if !name.chars().all(|x| x.is_ascii_alphanumeric() || x == '_') {
                        return Err("unsupported replacement group name".to_owned());
                    }
                    out.push_str("${");
                    out.push_str(&name);
                    out.push('}');
                }
                Some(d @ '1'..='9') => {
                    let mut name = String::new();
                    name.push(d);
                    while let Some(&nc) = it.peek() {
                        if nc.is_ascii_digit() {
                            it.next();
                            name.push(nc);
                        } else {
                            break;
                        }
                    }
                    out.push_str("${");
                    out.push_str(&name);
                    out.push('}');
                }
                Some('0') => return Err("unsupported replacement \\0".to_owned()),
                Some(other) => {
                    return Err(format!("unsupported replacement escape \\{other}"));
                }
            },
            _ => out.push(c),
        }
    }
    Ok(out)
}

fn push_python_group(out: &mut String, name: &str) {
    if !name.is_empty() && name.chars().all(|c| c.is_ascii_digit()) {
        out.push('\\');
        out.push_str(name);
    } else if !name.is_empty() {
        out.push_str("\\g<");
        out.push_str(name);
        out.push('>');
    }
}

/// Rust regex replacement expansion (`$1`, `${name}`, `$$`) to Python replacement syntax.
fn rust_replacement_to_python(replacement: &str) -> Result<String, String> {
    let mut out = String::with_capacity(replacement.len() + 8);
    let mut it = replacement.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\\' => out.push_str("\\\\"),
            '$' => match it.peek().copied() {
                Some('$') => {
                    it.next();
                    out.push('$');
                }
                Some('{') => {
                    it.next();
                    let mut name = String::new();
                    let mut closed = false;
                    for nc in it.by_ref() {
                        if nc == '}' {
                            closed = true;
                            break;
                        }
                        name.push(nc);
                    }
                    if !closed {
                        return Err("unterminated ${...} replacement".to_owned());
                    }
                    push_python_group(&mut out, &name);
                }
                Some(d) if d.is_ascii_digit() => {
                    it.next();
                    push_python_group(&mut out, &d.to_string());
                }
                Some(_)
                    if it
                        .peek()
                        .is_some_and(|c| c.is_ascii_alphabetic() || *c == '_') =>
                {
                    let mut name = String::new();
                    while let Some(&nc) = it.peek() {
                        if nc.is_ascii_alphanumeric() || nc == '_' {
                            it.next();
                            name.push(nc);
                        } else {
                            break;
                        }
                    }
                    push_python_group(&mut out, &name);
                }
                _ => out.push('$'),
            },
            _ => out.push(c),
        }
    }
    Ok(out)
}

fn nvda_escape_literal_dollar(replacement: &str) -> String {
    let mut out = String::with_capacity(replacement.len() + 4);
    for c in replacement.chars() {
        if c == '$' {
            out.push_str("$$");
        } else {
            out.push(c);
        }
    }
    out
}

fn skip_diag(label: &str, line_no: usize, why: &str) -> String {
    format!("{label}:{line_no}: skipped: {why}")
}

fn reject_diag(label: &str, line_no: usize, why: &str) -> String {
    format!("{label}:{line_no}: rejected: {why}")
}

fn parse_nvda(text: &str, lang: Option<&str>, label: &str) -> ImportedRules {
    let body = strip_bom(text);
    let mut out = ImportedRules {
        rules: Vec::new(),
        skipped: 0,
        rejected: 0,
        diagnostics: Vec::new(),
    };
    for (idx, raw) in body.split('\n').enumerate() {
        let line_no = idx + 1;
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() != 4 {
            out.skipped += 1;
            out.diagnostics.push(skip_diag(
                label,
                line_no,
                &format!("expected 4 tab-separated columns, found {}", cols.len()),
            ));
            continue;
        }
        let pattern = cols[0];
        let replace = cols[1];
        let case_s = cols[2].trim();
        let type_s = cols[3].trim();
        if pattern.is_empty() {
            out.skipped += 1;
            out.diagnostics
                .push(skip_diag(label, line_no, "empty pattern"));
            continue;
        }
        let case = match case_s {
            "0" => false,
            "1" => true,
            other => {
                out.skipped += 1;
                out.diagnostics.push(skip_diag(
                    label,
                    line_no,
                    &format!("bad case flag `{other}`"),
                ));
                continue;
            }
        };
        let (kind, pattern_out, replace_out) = match type_s {
            "0" | "3" => (RuleKind::Anywhere, pattern.to_owned(), replace.to_owned()),
            "2" => (RuleKind::Word, pattern.to_owned(), replace.to_owned()),
            "4" => (RuleKind::Prefix, pattern.to_owned(), replace.to_owned()),
            "5" => (RuleKind::Suffix, pattern.to_owned(), replace.to_owned()),
            "6" => (
                RuleKind::Regex,
                wildcard_to_regex(pattern),
                nvda_escape_literal_dollar(replace),
            ),
            "1" => {
                let pattern_out = python_pattern_to_rust(pattern);
                match python_replacement_to_rust(replace) {
                    Ok(r) => (RuleKind::Regex, pattern_out, r),
                    Err(why) => {
                        out.rejected += 1;
                        out.diagnostics.push(reject_diag(label, line_no, &why));
                        continue;
                    }
                }
            }
            other => {
                out.skipped += 1;
                out.diagnostics.push(skip_diag(
                    label,
                    line_no,
                    &format!("unknown rule type `{other}`"),
                ));
                continue;
            }
        };
        let id = u32::try_from(line_no).unwrap_or(u32::MAX);
        let rule = Rule {
            id,
            kind,
            pattern: pattern_out,
            replace: replace_out,
            case,
            lang: lang.map(str::to_owned),
        };
        match validate_single_rule(&rule) {
            Ok(()) => out.rules.push(rule),
            Err(why) => {
                out.rejected += 1;
                out.diagnostics.push(reject_diag(label, line_no, &why));
            }
        }
    }
    out
}

fn line_at(text: &str, byte: usize) -> usize {
    let mut end = byte.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].matches('\n').count() + 1
}

fn gvariant_skip_ws(bytes: &[u8], i: &mut usize) {
    while *i < bytes.len() && bytes[*i].is_ascii_whitespace() {
        *i += 1;
    }
}

fn gvariant_string(text: &str, bytes: &[u8], i: &mut usize) -> Result<String, String> {
    if bytes.get(*i) != Some(&b'\'') {
        return Err("expected a single-quoted string".to_owned());
    }
    *i += 1;
    let mut out = String::new();
    loop {
        let Some(&b) = bytes.get(*i) else {
            return Err("unterminated string".to_owned());
        };
        match b {
            b'\'' => {
                *i += 1;
                return Ok(out);
            }
            b'\\' => {
                *i += 1;
                let Some(&e) = bytes.get(*i) else {
                    return Err("unterminated escape".to_owned());
                };
                *i += 1;
                match e {
                    b'\\' => out.push('\\'),
                    b'\'' => out.push('\''),
                    b'n' => out.push('\n'),
                    b't' => out.push('\t'),
                    b'r' => out.push('\r'),
                    b'a' => out.push('\u{0007}'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'v' => out.push('\u{000B}'),
                    b'u' => {
                        let hex = text
                            .get(*i..*i + 4)
                            .filter(|h| h.bytes().all(|c| c.is_ascii_hexdigit()))
                            .ok_or_else(|| "bad \\u escape".to_owned())?;
                        *i += 4;
                        let v = u32::from_str_radix(hex, 16)
                            .map_err(|_| "bad \\u escape".to_owned())?;
                        let ch = char::from_u32(v).ok_or_else(|| "bad \\u scalar".to_owned())?;
                        out.push(ch);
                    }
                    other => {
                        return Err(format!("unknown escape \\{}", char::from(other)));
                    }
                }
            }
            _ => {
                let Some(ch) = text[*i..].chars().next() else {
                    return Err("bad UTF-8".to_owned());
                };
                out.push(ch);
                *i += ch.len_utf8();
            }
        }
    }
}

/// Parse the Orca `a{ss}` GVariant literal: `{'word': 'replacement', ...}` (optionally prefixed
/// by `@a{ss}` as printed by `gsettings get`). Pair line numbers are tracked for diagnostics.
fn parse_gvariant(text: &str) -> Result<Vec<(usize, String, String)>, String> {
    let body = strip_bom(text);
    let bytes = body.as_bytes();
    let mut i = 0usize;
    gvariant_skip_ws(bytes, &mut i);
    if body[i..].starts_with("@a{ss}") {
        i += "@a{ss}".len();
        gvariant_skip_ws(bytes, &mut i);
    }
    if bytes.get(i) != Some(&b'{') {
        return Err(format!("line {}: expected `{{`", line_at(body, i)));
    }
    i += 1;
    let mut pairs = Vec::new();
    loop {
        gvariant_skip_ws(bytes, &mut i);
        match bytes.get(i) {
            Some(b'}') => {
                i += 1;
                break;
            }
            None => return Err(format!("line {}: unterminated map", line_at(body, i))),
            _ => {}
        }
        let pair_line = line_at(body, i);
        let key = gvariant_string(body, bytes, &mut i).map_err(|e| format!("{pair_line}: {e}"))?;
        gvariant_skip_ws(bytes, &mut i);
        if bytes.get(i) != Some(&b':') {
            return Err(format!("{pair_line}: expected `:`"));
        }
        i += 1;
        gvariant_skip_ws(bytes, &mut i);
        let val = gvariant_string(body, bytes, &mut i).map_err(|e| format!("{pair_line}: {e}"))?;
        pairs.push((pair_line, key, val));
        gvariant_skip_ws(bytes, &mut i);
        match bytes.get(i) {
            Some(b',') => {
                i += 1;
            }
            Some(b'}') => {
                i += 1;
                break;
            }
            Some(_) => {
                return Err(format!("line {}: expected `,` or `}}`", line_at(body, i)));
            }
            None => return Err(format!("line {}: unterminated map", line_at(body, i))),
        }
    }
    gvariant_skip_ws(bytes, &mut i);
    if i != bytes.len() {
        return Err(format!(
            "line {}: trailing text after `}}`",
            line_at(body, i)
        ));
    }
    Ok(pairs)
}

fn orca_rule(
    line_no: usize,
    key: &str,
    val: &str,
    lang: Option<&str>,
    label: &str,
    out: &mut ImportedRules,
) {
    let rule = Rule {
        id: u32::try_from(line_no).unwrap_or(u32::MAX),
        kind: RuleKind::Word,
        pattern: key.to_owned(),
        replace: val.to_owned(),
        case: false,
        lang: lang.map(str::to_owned),
    };
    match validate_single_rule(&rule) {
        Ok(()) => out.rules.push(rule),
        Err(why) => {
            out.rejected += 1;
            out.diagnostics.push(reject_diag(label, line_no, &why));
        }
    }
}

fn parse_orca(text: &str, lang: Option<&str>, label: &str) -> Result<ImportedRules, String> {
    let body = strip_bom(text);
    let trimmed = body.trim_start();
    let mut out = ImportedRules {
        rules: Vec::new(),
        skipped: 0,
        rejected: 0,
        diagnostics: Vec::new(),
    };
    if trimmed.starts_with('{') || trimmed.starts_with("@a{ss}") {
        let pairs =
            parse_gvariant(body).map_err(|e| format!("{label}: malformed GVariant: {e}"))?;
        for (line_no, key, val) in pairs {
            if key.is_empty() {
                out.skipped += 1;
                out.diagnostics
                    .push(skip_diag(label, line_no, "empty pattern"));
                continue;
            }
            orca_rule(line_no, &key, &val, lang, label, &mut out);
        }
        return Ok(out);
    }
    for (idx, raw) in body.split('\n').enumerate() {
        let line_no = idx + 1;
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let trimmed_line = line.trim();
        if trimmed_line.is_empty() || trimmed_line.starts_with('#') {
            continue;
        }
        let Some((key, val)) = line.split_once('\t') else {
            out.skipped += 1;
            out.diagnostics.push(skip_diag(
                label,
                line_no,
                "expected two tab-separated columns",
            ));
            continue;
        };
        if key.is_empty() {
            out.skipped += 1;
            out.diagnostics
                .push(skip_diag(label, line_no, "empty pattern"));
            continue;
        }
        orca_rule(line_no, key, val, lang, label, &mut out);
    }
    Ok(out)
}

pub(crate) fn parse_import_rules(
    format: DictFormat,
    text: &str,
    lang: Option<&str>,
    label: &str,
) -> Result<ImportedRules, String> {
    match format {
        DictFormat::Nvda => Ok(parse_nvda(text, lang, label)),
        DictFormat::Orca => parse_orca(text, lang, label),
    }
}

pub(crate) fn export_nvda(rules: &[Rule]) -> (String, usize, Vec<String>) {
    let mut out = String::new();
    let mut omitted = 0usize;
    let mut diags = Vec::new();
    for r in rules {
        let mut omit = |why: &str| {
            omitted += 1;
            diags.push(format!("rule {}: omitted: {why}", r.id));
        };
        if r.pattern.contains('\t') || r.replace.contains('\t') {
            omit("a tab cannot be represented in the NVDA tab-separated format");
            continue;
        }
        if r.pattern.contains(['\n', '\r']) || r.replace.contains(['\n', '\r']) {
            omit("a newline cannot be represented in the NVDA tab-separated format");
            continue;
        }
        let type_no = match r.kind {
            RuleKind::Anywhere => "0",
            RuleKind::Word => "2",
            RuleKind::Prefix => "4",
            RuleKind::Suffix => "5",
            RuleKind::Regex => "1",
        };
        let (pattern, replace) = if r.kind == RuleKind::Regex {
            let p = rust_pattern_to_python(&r.pattern);
            match rust_replacement_to_python(&r.replace) {
                Ok(rep) => (p, rep),
                Err(why) => {
                    omit(&format!("replacement cannot be represented: {why}"));
                    continue;
                }
            }
        } else {
            (r.pattern.clone(), r.replace.clone())
        };
        let case = if r.case { "1" } else { "0" };
        let _ = writeln!(out, "{pattern}\t{replace}\t{case}\t{type_no}");
    }
    (out, omitted, diags)
}

fn rust_pattern_to_python(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len() + 8);
    let mut i = 0usize;
    while i < pattern.len() {
        if pattern[i..].starts_with("(?<")
            && !pattern[i..].starts_with("(?<=")
            && !pattern[i..].starts_with("(?<!")
        {
            out.push_str("(?P<");
            i += 3;
        } else if let Some(ch) = pattern[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

pub(crate) fn export_orca(rules: &[Rule]) -> (String, usize, Vec<String>) {
    let mut out = String::new();
    let mut omitted = 0usize;
    let mut diags = Vec::new();
    for r in rules {
        let mut omit = |why: &str| {
            omitted += 1;
            diags.push(format!("rule {}: omitted: {why}", r.id));
        };
        if r.kind != RuleKind::Word || r.case {
            omit("the Orca pronunciation map represents only case-insensitive word rules");
            continue;
        }
        if r.pattern.contains('\t') || r.replace.contains('\t') {
            omit("a tab cannot be represented in the two-column format");
            continue;
        }
        if r.pattern.contains(['\n', '\r']) || r.replace.contains(['\n', '\r']) {
            omit("a newline cannot be represented in the two-column format");
            continue;
        }
        let _ = writeln!(out, "{}\t{}", r.pattern, r.replace);
    }
    (out, omitted, diags)
}

// ---- commands ------------------------------------------------------------------------------

/// Run one `gorca dict ...` command offline (no daemon, no speech).
pub fn run_dict_cmd(cmd: &DictCmd, default_config_path: Option<&Path>) -> DictOutput {
    match cmd {
        DictCmd::List(c) => run_list(c, default_config_path),
        DictCmd::Check(c) => run_check(c, default_config_path),
        DictCmd::Add(c) => run_add(c, default_config_path),
        DictCmd::Remove(c) => run_remove(c, default_config_path),
        DictCmd::Import(c) => run_import(c, default_config_path),
        DictCmd::Export(c) => run_export(c, default_config_path),
        DictCmd::Preview(c) => run_preview(c),
    }
}

fn run_list(c: &DictList, default_path: Option<&Path>) -> DictOutput {
    let (path, required) = match &c.file {
        Some(f) => (f.clone(), true),
        None => match config_dir_of(c.config_path.as_deref(), default_path) {
            Some(d) => (d.join("dictionaries").join("default.toml"), false),
            None => return DictOutput::failed("no configuration file path is known"),
        },
    };
    let text = if required {
        match read_user_file(&path, MAX_DATA_BYTES) {
            Ok(t) => t,
            Err(e) => return DictOutput::failed(err_text(&e)),
        }
    } else {
        match read_checked(&path, MAX_DATA_BYTES, true) {
            Ok(Some(t)) => t,
            Ok(None) => String::new(),
            Err(e) => return DictOutput::failed(err_text(&e)),
        }
    };
    let label = path.display().to_string();
    let parsed = parse_file(&text, Source::user(&label));
    let mut out = String::new();
    for r in &parsed.rules {
        let _ = writeln!(
            out,
            "{}\t{}\t{}\t{}\t{}\t{}",
            r.id,
            r.kind.as_str(),
            r.pattern,
            r.replace,
            r.case,
            r.lang_label()
        );
    }
    let mut errs = String::new();
    for d in &parsed.diags {
        errs.push_str(&render_dict_diag(d));
        errs.push('\n');
    }
    let ok = !parsed.has_errors();
    DictOutput {
        stdout: out,
        stderr: errs,
        ok,
    }
}

/// Check one explicit file: `.dic` is a symbol table, everything else a dictionary. Returns the
/// diagnostic lines and whether there were errors (warnings do not fail).
fn check_explicit_file(path: &Path) -> (Vec<String>, bool) {
    let label = path.display().to_string();
    let is_symbols = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| has_ext(n, "dic"));
    let text = match read_user_file(path, MAX_DATA_BYTES) {
        Ok(t) => t,
        Err(e) => return (vec![err_text(&e)], false),
    };
    if is_symbols {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            return (vec![format!("{label}: bad file name")], false);
        };
        let Some(tag) = symbol_tag_of_name(name) else {
            return (vec![format!("{label}: bad_tag:{name}")], false);
        };
        if text.len() > MAX_DATA_BYTES {
            return (
                vec![format!("{label}: file_too_large:{MAX_DATA_BYTES}")],
                false,
            );
        }
        let (diags, errors, _unknown) = symbol_layer_diags(&tag, &text, &label);
        let lines: Vec<String> = diags.iter().map(render_sym_diag).collect();
        return (lines, errors == 0);
    }
    check_dict_file(TargetKind::Dict, &text, &label)
}

fn check_dict_file(kind: TargetKind, text: &str, label: &str) -> (Vec<String>, bool) {
    let parsed = parse_rules_text(kind, text, label);
    let mut lines: Vec<String> = Vec::new();
    let mut errors = false;
    for d in &parsed.diags {
        if d.kind.is_error() {
            errors = true;
        }
        lines.push(render_dict_diag(d));
    }
    if !parsed.has_errors() && !parsed.rules.is_empty() {
        match compile_rules(&parsed.rules, Limits::default()) {
            Ok(layer) => {
                if let Err(d) = check_silence(&layer, &gorca_speech::dict::ProbeCorpus::builtin()) {
                    errors = true;
                    lines.push(compile_error_line(label, &d.message));
                }
            }
            Err(d) => {
                errors = true;
                lines.push(compile_error_line(label, &d.message));
            }
        }
    }
    (lines, !errors)
}

/// Check every dictionary, symbol and profile dictionary file in a configuration directory.
/// Used by `gorca dict check` without a path and by `gorca config check`.
pub(crate) fn check_config_dir(config_dir: &Path) -> (Vec<String>, bool) {
    let mut lines: Vec<String> = Vec::new();
    let mut ok = true;
    let dict_dir = config_dir.join("dictionaries");
    let default = dict_dir.join("default.toml");
    check_dir_file(&default, TargetKind::Dict, true, &mut lines, &mut ok);
    let mut voices = dir_files(&dict_dir, "voice-", ".toml");
    for name in voices.drain(..) {
        let path = dict_dir.join(&name);
        let label = path.display().to_string();
        let Some(stem) = name
            .strip_prefix("voice-")
            .and_then(|s| s.strip_suffix(".toml"))
        else {
            continue;
        };
        if !safe_voice_file_id(stem) {
            ok = false;
            lines.push(format!("{label}: bad_voice_file_id"));
            continue;
        }
        let Some(text) = read_dir_text(&path, &label, &mut lines, &mut ok) else {
            continue;
        };
        if text.len() > MAX_DATA_BYTES {
            ok = false;
            lines.push(format!("{label}: file_too_large:{MAX_DATA_BYTES}"));
            continue;
        }
        match declared_voice(&text) {
            Ok(_) => {}
            Err(why) => {
                ok = false;
                lines.push(format!("{label}: {why}"));
                continue;
            }
        }
        let (mut ls, file_ok) = check_dict_file(TargetKind::Dict, &text, &label);
        ok = ok && file_ok;
        lines.append(&mut ls);
    }
    let mut symbols = dir_files(config_dir, "symbols-", ".dic");
    for name in symbols.drain(..) {
        let path = config_dir.join(&name);
        let label = path.display().to_string();
        let Some(tag) = symbol_tag_of_name(&name) else {
            ok = false;
            lines.push(format!("{label}: bad_tag:{name}"));
            continue;
        };
        let Some(text) = read_dir_text(&path, &label, &mut lines, &mut ok) else {
            continue;
        };
        if text.len() > MAX_DATA_BYTES {
            ok = false;
            lines.push(format!("{label}: file_too_large:{MAX_DATA_BYTES}"));
            continue;
        }
        let (diags, errs, _unknown) = symbol_layer_diags(&tag, &text, &label);
        if errs > 0 {
            ok = false;
        }
        for d in &diags {
            lines.push(render_sym_diag(d));
        }
    }
    let profiles_dir = config_dir.join("profiles");
    let mut profiles = dir_files(&profiles_dir, "", ".toml");
    for name in profiles.drain(..) {
        let path = profiles_dir.join(&name);
        let label = path.display().to_string();
        let Some(text) = read_dir_text(&path, &label, &mut lines, &mut ok) else {
            continue;
        };
        if text.len() > MAX_DATA_BYTES {
            ok = false;
            lines.push(format!("{label}: file_too_large:{MAX_DATA_BYTES}"));
            continue;
        }
        let (mut ls, file_ok) = check_dict_file(TargetKind::Profile, &text, &label);
        ok = ok && file_ok;
        lines.append(&mut ls);
    }
    (lines, ok)
}

fn dir_files(dir: &Path, prefix: &str, suffix: &str) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for ent in rd.flatten().take(MAX_DIR_ENTRIES) {
        let Some(name) = ent.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name.starts_with('.') || !name.starts_with(prefix) || !name.ends_with(suffix) {
            continue;
        }
        if ent.file_type().is_ok_and(|t| t.is_file()) {
            names.push(name);
        }
    }
    names.sort();
    names
}

fn read_dir_text(
    path: &Path,
    label: &str,
    lines: &mut Vec<String>,
    ok: &mut bool,
) -> Option<String> {
    match read_checked(path, MAX_DATA_BYTES, true) {
        Ok(Some(t)) => Some(t),
        Ok(None) => None,
        Err(e) => {
            *ok = false;
            lines.push(format!("{label}: {e}"));
            None
        }
    }
}

fn check_dir_file(
    path: &Path,
    kind: TargetKind,
    required: bool,
    lines: &mut Vec<String>,
    ok: &mut bool,
) {
    let label = path.display().to_string();
    let text = match read_checked(path, MAX_DATA_BYTES, true) {
        Ok(Some(t)) => t,
        Ok(None) => {
            if required {
                return;
            }
            return;
        }
        Err(e) => {
            *ok = false;
            lines.push(format!("{label}: {e}"));
            return;
        }
    };
    let (mut ls, file_ok) = check_dict_file(kind, &text, &label);
    *ok = *ok && file_ok;
    lines.append(&mut ls);
}

fn run_check(c: &DictCheck, default_path: Option<&Path>) -> DictOutput {
    if let Some(path) = &c.path {
        let (lines, ok) = check_explicit_file(path);
        let mut out = String::new();
        if lines.is_empty() {
            let _ = writeln!(out, "{}: no problems", path.display());
        } else {
            for l in &lines {
                out.push_str(l);
                out.push('\n');
            }
        }
        return DictOutput {
            stdout: out,
            stderr: String::new(),
            ok,
        };
    }
    let dir = match needed_config_dir(c.config_path.as_deref(), default_path) {
        Ok(d) => d,
        Err(e) => return DictOutput::failed(err_text(&e)),
    };
    let (lines, ok) = check_config_dir(&dir);
    let mut out = String::new();
    if lines.is_empty() {
        let _ = writeln!(out, "{}: no problems", dir.display());
    } else {
        for l in &lines {
            out.push_str(l);
            out.push('\n');
        }
    }
    DictOutput {
        stdout: out,
        stderr: String::new(),
        ok,
    }
}

fn parse_lang_arg(lang: Option<&str>) -> DResult<Option<String>> {
    let Some(tag) = lang else {
        return Ok(None);
    };
    let t = tag.trim();
    if t.is_empty() || t == "*" {
        return Ok(None);
    }
    normalize_tag(t)
        .map(|t| Some(t.to_string()))
        .ok_or_else(|| DictError::Msg(format!("invalid language tag: {tag}")))
}

fn run_add(c: &DictAdd, default_path: Option<&Path>) -> DictOutput {
    let lang = match parse_lang_arg(c.lang.as_deref()) {
        Ok(l) => l,
        Err(e) => return DictOutput::failed(err_text(&e)),
    };
    let rule = Rule {
        id: 1,
        kind: c.kind,
        pattern: c.pattern.clone(),
        replace: c.replace.clone(),
        case: c.case,
        lang,
    };
    if let Err(why) = validate_single_rule(&rule) {
        return DictOutput::failed(format!("rule rejected: {why}"));
    }
    let config_dir = config_dir_of(c.config_path.as_deref(), default_path);
    let path = c.file.clone();
    let label = toml_line_label(&path);
    let profile = looks_like_profile(&path, config_dir.as_deref());
    let kind = if profile {
        TargetKind::Profile
    } else {
        TargetKind::Dict
    };
    let must_exist = profile;
    let settings_lock = settings_path_of(c.config_path.as_deref(), default_path);
    let lock_on = if profile {
        settings_lock.as_deref()
    } else {
        None
    };
    let rules = vec![rule];
    let result = edit_locked_with(&path, lock_on, must_exist, c.force, &|current| {
        let candidate = build_candidate(kind, current, &label, None, &rules, None)?;
        let warnings = validate_dict_text(kind, &candidate, &label)?;
        let mut stderr = String::new();
        for w in &warnings {
            stderr.push_str(w);
            stderr.push('\n');
        }
        Ok((
            candidate,
            EditOutcome {
                stdout: line(format!("added rule to {label}")),
                stderr,
            },
        ))
    });
    match result {
        Ok(o) => DictOutput {
            stdout: o.stdout,
            stderr: o.stderr,
            ok: true,
        },
        Err(e) => DictOutput::failed(err_text(&e)),
    }
}

struct EditOutcome {
    stdout: String,
    stderr: String,
}

fn run_remove(c: &DictRemove, default_path: Option<&Path>) -> DictOutput {
    let config_dir = config_dir_of(c.config_path.as_deref(), default_path);
    let path = c.file.clone();
    let label = toml_line_label(&path);
    let profile = looks_like_profile(&path, config_dir.as_deref());
    let kind = if profile {
        TargetKind::Profile
    } else {
        TargetKind::Dict
    };
    let selector = c.selector.clone();
    let settings_lock = settings_path_of(c.config_path.as_deref(), default_path);
    let lock_on = if profile {
        settings_lock.as_deref()
    } else {
        None
    };
    let result = edit_locked_with(&path, lock_on, true, c.force, &|current| {
        let parsed = parse_rules_text(kind, current, &label);
        if parsed.has_errors() {
            let diags = diag_lines(&parsed.diags);
            return Err(DictError::Msg(diags.join("\n")));
        }
        let Some(target) = selector_rule(&parsed.rules, &selector) else {
            return Err(DictError::Msg(format!(
                "{}: no rule matches `{selector}`",
                path.display()
            )));
        };
        let mut doc = parse_doc(current, &label)?;
        if !remove_rule_table(&mut doc, profile, &target) {
            return Err(DictError::Msg(format!(
                "{}: the matching rule table could not be located",
                path.display()
            )));
        }
        let candidate = doc.to_string();
        let warnings = validate_dict_text(kind, &candidate, &label)?;
        let mut stderr = String::new();
        for w in &warnings {
            stderr.push_str(w);
            stderr.push('\n');
        }
        Ok((
            candidate,
            EditOutcome {
                stdout: line(format!("removed rule {} from {label}", target.id)),
                stderr,
            },
        ))
    });
    match result {
        Ok(o) => DictOutput {
            stdout: o.stdout,
            stderr: o.stderr,
            ok: true,
        },
        Err(e) => DictOutput::failed(err_text(&e)),
    }
}

fn run_import(c: &DictImport, default_path: Option<&Path>) -> DictOutput {
    if let Err(e) = reject_temporary(&c.into) {
        return DictOutput::failed(err_text(&e));
    }
    let config_dir = match needed_config_dir(c.config_path.as_deref(), default_path) {
        Ok(d) => d,
        Err(e) => return DictOutput::failed(err_text(&e)),
    };
    let target = match resolve_target(&c.into, &config_dir) {
        Ok(t) => t,
        Err(e) => return DictOutput::failed(err_text(&e)),
    };
    if target.kind == TargetKind::Profile {
        match std::fs::symlink_metadata(&target.path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return DictOutput::failed(format!(
                    "refusing to use a symbolic link: {}",
                    target.path.display()
                ));
            }
            Ok(meta) if !meta.is_file() => {
                return DictOutput::failed(format!(
                    "{}: not a regular file",
                    target.path.display()
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return DictOutput::failed(format!(
                    "{}: profile file not found",
                    target.path.display()
                ));
            }
            Err(e) => return DictOutput::failed(format!("{}: {e}", target.path.display())),
        }
    }
    if target.kind == TargetKind::Symbols && c.format == DictFormat::Orca {
        return DictOutput::failed(
            "symbol tables use the NVDA symbol table format; --format orca cannot target \
             symbols:<tag>",
        );
    }
    let source = match read_user_file(&c.file, MAX_SOURCE_BYTES) {
        Ok(t) => t,
        Err(e) => return DictOutput::failed(err_text(&e)),
    };
    let source_label = c.file.display().to_string();
    if target.kind == TargetKind::Symbols {
        return run_import_symbols(&target, &source, &source_label, c.force);
    }
    let lang = match parse_lang_arg(c.lang.as_deref()) {
        Ok(l) => l,
        Err(e) => return DictOutput::failed(err_text(&e)),
    };
    let parsed = match parse_import_rules(c.format, &source, lang.as_deref(), &source_label) {
        Ok(p) => p,
        Err(why) => return DictOutput::failed(why),
    };
    let mut source_diags = String::new();
    for d in &parsed.diagnostics {
        source_diags.push_str(d);
        source_diags.push('\n');
    }
    // IM-5: all-or-nothing. Any malformed or rejected source line aborts the whole import
    // before the target is touched, with the per-line diagnostics on stderr.
    if parsed.skipped > 0 || parsed.rejected > 0 {
        let msg = format!(
            "{}: import rejected: {} skipped, {} rejected; nothing imported",
            target.path.display(),
            parsed.skipped,
            parsed.rejected
        );
        return DictOutput::failed(msg).with_stderr(&source_diags);
    }
    if parsed.rules.is_empty() {
        let msg = format!(
            "no rules imported into {} (skipped {}, rejected {})",
            target.path.display(),
            parsed.skipped,
            parsed.rejected
        );
        return DictOutput::failed(msg).with_stderr(&source_diags);
    }
    let rule_cap = Limits::default().max_rules;
    if parsed.rules.len() > rule_cap {
        return DictOutput::failed(format!(
            "{}: too_many_rules:{} (limit {rule_cap})",
            target.label,
            parsed.rules.len()
        ))
        .with_stderr(&source_diags);
    }
    let comment = match c.format {
        DictFormat::Nvda => Some("# imported from nvda"),
        DictFormat::Orca => Some("# imported from orca"),
    };
    let kind = target.kind;
    let label = target.label.clone();
    let rules = parsed.rules.clone();
    let voice_id = target.id.clone();
    let path = target.path.clone();
    let imported = rules.len();
    let skipped = parsed.skipped;
    let rejected = parsed.rejected;
    let settings_lock = settings_path_of(c.config_path.as_deref(), default_path);
    let lock_on = if kind == TargetKind::Profile {
        settings_lock.as_deref()
    } else {
        None
    };
    let result = edit_locked_with(
        &path,
        lock_on,
        kind == TargetKind::Profile,
        c.force,
        &|current| {
            let candidate =
                build_candidate(kind, current, &label, voice_id.as_deref(), &rules, comment)?;
            let warnings = validate_dict_text(kind, &candidate, &label)?;
            let mut stderr = String::new();
            for w in &warnings {
                stderr.push_str(w);
                stderr.push('\n');
            }
            Ok((
                candidate,
                EditOutcome {
                    stdout: line(format!(
                        "imported {imported} rules into {label} (skipped {skipped}, rejected {rejected})"
                    )),
                    stderr,
                },
            ))
        },
    );
    match result {
        Ok(o) => {
            let mut stderr = source_diags;
            stderr.push_str(&o.stderr);
            DictOutput {
                stdout: o.stdout,
                stderr,
                ok: true,
            }
        }
        Err(e) => DictOutput::failed(err_text(&e)).with_stderr(&source_diags),
    }
}

fn run_import_symbols(
    target: &ResolvedTarget,
    source: &str,
    source_label: &str,
    force: bool,
) -> DictOutput {
    let Some(tag) = target.id.clone() else {
        return DictOutput::failed("symbols target has no tag");
    };
    let body = strip_bom(source);
    let mut kept: Vec<&str> = Vec::new();
    let mut skipped = 0usize;
    for raw in body.split('\n') {
        let l = raw.strip_suffix('\r').unwrap_or(raw);
        let trimmed = l.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            skipped += 1;
            continue;
        }
        if trimmed == "symbols:" || trimmed == "complexSymbols:" {
            skipped += 1;
            continue;
        }
        kept.push(l);
    }
    // Validate the source layer first for original line numbers and the unknown-rule count.
    let probe_text = format!("{body}\n");
    let (src_diags, src_errors, unknown) = symbol_layer_diags(&tag, &probe_text, source_label);
    let mut source_stderr = String::new();
    for d in &src_diags {
        if d.kind == SymDiagKind::UnknownRule {
            source_stderr.push_str(&render_sym_diag(d));
            source_stderr.push('\n');
        }
    }
    if src_errors > 0 {
        for d in &src_diags {
            if matches!(d.kind, SymDiagKind::Syntax | SymDiagKind::BadTag) {
                source_stderr.push_str(&render_sym_diag(d));
                source_stderr.push('\n');
            }
        }
        return DictOutput::failed(format!(
            "{source_label}: symbol source has syntax errors; nothing imported"
        ))
        .with_stderr(&source_stderr);
    }
    if unknown > 0 {
        return DictOutput::failed(format!(
            "{source_label}: symbol source has {unknown} unknown rule(s); nothing imported"
        ))
        .with_stderr(&source_stderr);
    }
    if kept.is_empty() {
        return DictOutput::failed(format!(
            "{source_label}: no symbol entries found; nothing imported"
        ))
        .with_stderr(&source_stderr);
    }
    let imported = kept.len();
    let path = target.path.clone();
    let label = target.label.clone();
    let lines_owned: Vec<String> = kept.iter().map(|s| (*s).to_owned()).collect();
    let result = edit_locked(&path, false, force, &|current| {
        let mut candidate = String::new();
        if !current.trim().is_empty() {
            candidate.push_str(current);
            if !candidate.ends_with('\n') {
                candidate.push('\n');
            }
        }
        candidate.push_str("# imported from nvda\n");
        for l in &lines_owned {
            candidate.push_str(l);
            candidate.push('\n');
        }
        if candidate.len() > MAX_DATA_BYTES {
            return msg(format!("{label}: file_too_large:{MAX_DATA_BYTES}"));
        }
        let _warnings = symbol_errors(&tag, &candidate, &label)?;
        Ok((
            candidate,
            EditOutcome {
                stdout: line(format!(
                    "imported {imported} symbol rules into {label} (skipped {skipped}, unknown {unknown})"
                )),
                stderr: String::new(),
            },
        ))
    });
    match result {
        Ok(o) => {
            let mut stderr = source_stderr;
            stderr.push_str(&o.stderr);
            DictOutput {
                stdout: o.stdout,
                stderr,
                ok: true,
            }
        }
        Err(e) => DictOutput::failed(err_text(&e)).with_stderr(&source_stderr),
    }
}

fn run_export(c: &DictExport, default_path: Option<&Path>) -> DictOutput {
    if let Err(e) = reject_temporary(&c.from) {
        return DictOutput::failed(err_text(&e));
    }
    let config_dir = match needed_config_dir(c.config_path.as_deref(), default_path) {
        Ok(d) => d,
        Err(e) => return DictOutput::failed(err_text(&e)),
    };
    let target = match resolve_target(&c.from, &config_dir) {
        Ok(t) => t,
        Err(e) => return DictOutput::failed(err_text(&e)),
    };
    if target.kind == TargetKind::Symbols {
        if c.format == DictFormat::Orca {
            return DictOutput::failed(
                "the Orca format has no symbol tables; export symbols with --format nvda",
            );
        }
        let text = match read_config_target(&target.path, true) {
            Ok(t) => t,
            Err(e) => return DictOutput::failed(err_text(&e)),
        };
        let Some(tag) = target.id.clone() else {
            return DictOutput::failed("symbols target has no tag");
        };
        if text.len() > MAX_DATA_BYTES {
            return DictOutput::failed(format!(
                "{}: file_too_large:{MAX_DATA_BYTES}",
                target.label
            ));
        }
        let (diags, errors, unknown) = symbol_layer_diags(&tag, &text, &target.label);
        let mut err = String::new();
        for d in &diags {
            err.push_str(&render_sym_diag(d));
            err.push('\n');
        }
        if errors > 0 {
            return DictOutput::failed(format!(
                "{}: symbol table has errors; nothing exported",
                target.label
            ))
            .with_stderr(&err);
        }
        let data = text;
        let count = data
            .lines()
            .filter(|l| {
                let t = l.trim();
                !t.is_empty() && !t.starts_with('#') && t != "symbols:" && t != "complexSymbols:"
            })
            .count();
        return finish_export(
            c,
            &data,
            &err,
            &format!(
                "exported {count} symbol rules (unknown {unknown}) from {}",
                target.label
            ),
        );
    }
    let text = match read_config_target(&target.path, true) {
        Ok(t) => t,
        Err(e) => return DictOutput::failed(err_text(&e)),
    };
    let parsed = parse_rules_text(target.kind, &text, &target.label);
    let mut parse_err = String::new();
    for d in &parsed.diags {
        parse_err.push_str(&render_dict_diag(d));
        parse_err.push('\n');
    }
    if parsed.has_errors() {
        return DictOutput::failed(format!(
            "{}: dictionary has errors; nothing exported",
            target.label
        ))
        .with_stderr(&parse_err);
    }
    if let Err(d) = compile_rules(&parsed.rules, Limits::default()) {
        return DictOutput::failed(format!("{}: {}", target.label, d.message));
    }
    let (data, omitted, omit_diags) = match c.format {
        DictFormat::Nvda => export_nvda(&parsed.rules),
        DictFormat::Orca => export_orca(&parsed.rules),
    };
    let mut diags = parse_err;
    for d in &omit_diags {
        diags.push_str(d);
        diags.push('\n');
    }
    let count = parsed.rules.len().saturating_sub(omitted);
    finish_export(
        c,
        &data,
        &diags,
        &format!(
            "exported {count} rules from {} (omitted {omitted})",
            target.label
        ),
    )
}

fn finish_export(c: &DictExport, data: &str, diags: &str, summary: &str) -> DictOutput {
    if let Some(out_path) = &c.out {
        if let Err(e) = write_atomic(out_path, data) {
            return DictOutput::failed(err_text(&e));
        }
        DictOutput {
            stdout: line(format!("{summary}; wrote {}", out_path.display())),
            stderr: diags.to_owned(),
            ok: true,
        }
    } else {
        let mut stderr = String::new();
        if !diags.is_empty() {
            stderr.push_str(diags);
            if !stderr.ends_with('\n') {
                stderr.push('\n');
            }
        }
        stderr.push_str(&line(summary));
        DictOutput {
            stdout: data.to_owned(),
            stderr,
            ok: true,
        }
    }
}

fn parse_punct_arg(arg: Option<&str>) -> DResult<SpeechPunct> {
    let Some(s) = arg else {
        return Ok(SpeechPunct::Some);
    };
    match ConfigPunct::parse(s) {
        Some(ConfigPunct::None) => Ok(SpeechPunct::None),
        Some(ConfigPunct::Some) => Ok(SpeechPunct::Some),
        Some(ConfigPunct::Most) => Ok(SpeechPunct::Most),
        Some(ConfigPunct::All) => Ok(SpeechPunct::All),
        None => msg(format!(
            "invalid punctuation level `{s}`; expected {}",
            ConfigPunct::NAMES
        )),
    }
}

fn run_preview(c: &DictPreview) -> DictOutput {
    let tag = match parse_lang_arg(c.lang.as_deref()) {
        Ok(Some(t)) => t,
        Ok(None) => "en".to_owned(),
        Err(e) => return DictOutput::failed(err_text(&e)),
    };
    let punct = match parse_punct_arg(c.punct.as_deref()) {
        Ok(p) => p,
        Err(e) => return DictOutput::failed(err_text(&e)),
    };
    let mut dicts = DictSet::default();
    let mut dict_ids: SmallVec<[Arc<str>; 8]> = SmallVec::new();
    let mut dict_labels: Vec<(String, String)> = Vec::new();
    let mut sym_users: Vec<SymbolLayer> = Vec::new();
    let mut sym_labels: Vec<String> = Vec::new();
    let mut diag_stderr = String::new();
    for path in &c.files {
        let label = path.display().to_string();
        let text = match read_user_file(path, MAX_DATA_BYTES) {
            Ok(t) => t,
            Err(e) => return DictOutput::failed(err_text(&e)).with_stderr(&diag_stderr),
        };
        let is_symbols = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| has_ext(n, "dic"));
        if is_symbols {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                return DictOutput::failed(format!("{label}: bad file name"));
            };
            let Some(sym_tag) = symbol_tag_of_name(name) else {
                return DictOutput::failed(format!("{label}: bad_tag:{name}"));
            };
            if text.len() > MAX_DATA_BYTES {
                return DictOutput::failed(format!("{label}: file_too_large:{MAX_DATA_BYTES}"));
            }
            let (diags, errors, _unknown) = symbol_layer_diags(&sym_tag, &text, &label);
            let mut fatal = String::new();
            for d in &diags {
                match d.kind {
                    SymDiagKind::Syntax | SymDiagKind::BadTag => {
                        fatal.push_str(&render_sym_diag(d));
                        fatal.push('\n');
                    }
                    SymDiagKind::UnknownRule | SymDiagKind::IgnoredRule => {
                        diag_stderr.push_str(&render_sym_diag(d));
                        diag_stderr.push('\n');
                    }
                }
            }
            if errors > 0 {
                return DictOutput::failed(fatal).with_stderr(&diag_stderr);
            }
            sym_labels.push(label.clone());
            sym_users.push(SymbolLayer::new(&sym_tag, text, label));
            continue;
        }
        let parsed = parse_file(&text, Source::user(&label));
        let mut fatal = String::new();
        for d in &parsed.diags {
            if d.kind.is_error() {
                fatal.push_str(&render_dict_diag(d));
                fatal.push('\n');
            } else {
                diag_stderr.push_str(&render_dict_diag(d));
                diag_stderr.push('\n');
            }
        }
        if parsed.has_errors() {
            return DictOutput::failed(fatal).with_stderr(&diag_stderr);
        }
        let layer: Arc<CompiledLayer> = if parsed.rules.is_empty() {
            match compile_rules(&[], Limits::default()) {
                Ok(l) => Arc::new(l),
                Err(d) => {
                    return DictOutput::failed(compile_error_line(&label, &d.message))
                        .with_stderr(&diag_stderr);
                }
            }
        } else {
            match compile_rules(&parsed.rules, Limits::default()) {
                Ok(l) => {
                    if let Err(d) = check_silence(&l, &gorca_speech::dict::ProbeCorpus::builtin()) {
                        return DictOutput::failed(compile_error_line(&label, &d.message))
                            .with_stderr(&diag_stderr);
                    }
                    Arc::new(l)
                }
                Err(d) => {
                    return DictOutput::failed(compile_error_line(&label, &d.message))
                        .with_stderr(&diag_stderr);
                }
            }
        };
        let id = format!("file{}", dict_ids.len());
        dicts.set_extension(&id, layer);
        dict_ids.push(Arc::from(id.as_str()));
        dict_labels.push((id, label));
    }
    let sym_layers = SymbolLayers {
        users: sym_users,
        ..SymbolLayers::default()
    };
    let symbols = SymbolTables::build(&sym_layers);
    let mut sym_fatal = String::new();
    for d in symbols.diagnostics() {
        if sym_labels.iter().any(|l| l == &d.file) {
            match d.kind {
                SymDiagKind::Syntax | SymDiagKind::BadTag => {
                    sym_fatal.push_str(&render_sym_diag(d));
                    sym_fatal.push('\n');
                }
                SymDiagKind::UnknownRule | SymDiagKind::IgnoredRule => {
                    diag_stderr.push_str(&render_sym_diag(d));
                    diag_stderr.push('\n');
                }
            }
        }
    }
    if !sym_fatal.is_empty() {
        return DictOutput::failed(sym_fatal).with_stderr(&diag_stderr);
    }
    let scope = DictScope {
        profiles: SmallVec::new(),
        extensions: dict_ids,
        temp: None,
        enabled: true,
        safe_mode: false,
    };
    let setup = VoiceSetup {
        language: Arc::from(tag.as_str()),
        ..VoiceSetup::default()
    };
    let plan = LangPlan::from_setup(&setup);
    let snapshot = TextSnapshot::new(Arc::new(symbols), Arc::new(dicts));
    let runtime = TextRuntime::new(Arc::new(snapshot), Arc::new(scope), plan);
    let mut out = String::new();
    let _ = writeln!(out, "input: {}", c.text);
    let (slots, skipped) = runtime
        .snapshot
        .dicts
        .select_layers(&runtime.scope, &tag, None);
    let mut cur = c.text.clone();
    for slot in slots {
        let label = match slot {
            LayerSlot::Extension(id, _) => dict_labels
                .iter()
                .find(|(i, _)| i == id)
                .map_or_else(|| slot.label(), |(_, l)| l.clone()),
            other => other.label(),
        };
        let next = apply_layer(slot.layer(), &tag, &cur).into_owned();
        cur = next;
        let _ = writeln!(out, "layer {label}: {cur}");
    }
    let mut stderr = diag_stderr;
    for s in skipped {
        let _ = writeln!(stderr, "layer skipped: {s}");
    }
    let said = apply_to_text(&runtime, &c.text, &tag, How::Text, punct);
    let _ = writeln!(out, "final: {said}");
    DictOutput {
        stdout: out,
        stderr,
        ok: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmpdir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gorca-dict-cli-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn config_at(dir: &Path) -> PathBuf {
        dir.join("gorca.toml")
    }

    fn run(cmd: &DictCmd, dir: &Path) -> DictOutput {
        run_dict_cmd(cmd, Some(&config_at(dir)))
    }

    fn run_import(c: DictImport, dir: &Path) -> DictOutput {
        run(&DictCmd::Import(c), dir)
    }

    fn import_cmd(format: DictFormat, into: &str, file: &Path) -> DictImport {
        DictImport {
            format,
            into: into.to_owned(),
            file: file.to_path_buf(),
            lang: None,
            force: false,
            config_path: None,
        }
    }

    #[test]
    fn nvda_import_maps_types_wildcards_and_rejects_bad_regexes() {
        let dir = tmpdir("nvda");
        let src = dir.join("rules.tsv");
        std::fs::write(
            &src,
            "\u{FEFF}# NVDA export\n\
             alpha\tA\t0\t0\n\
             beta\tB\t1\t2\n\
             gam\tG\t0\t3\n\
             pre\tPRE\t0\t4\n\
             suf\tSUF\t0\t5\n\
             w*ld\tW\t0\t6\n\
             (foo)\\s+bar\t\\1\\g<1>!\t1\t1\n\
             (?P<word>dog)\t\\g<word>\t1\t1\n",
        )
        .unwrap();
        let out = run_import(import_cmd(DictFormat::Nvda, "default", &src), &dir);
        assert!(out.ok, "stderr: {}", out.stderr);
        assert!(out.stdout.contains("imported 8 rules"), "{}", out.stdout);
        let toml = std::fs::read_to_string(dir.join("dictionaries/default.toml")).unwrap();
        assert!(toml.starts_with("# imported from nvda\n"), "{toml}");
        assert!(toml.contains("schema = 1"), "{toml}");
        assert!(
            toml.contains("match = \"anywhere\"\npattern = \"alpha\""),
            "{toml}"
        );
        assert!(
            toml.contains("match = \"word\"\npattern = \"beta\""),
            "{toml}"
        );
        assert!(toml.contains("pattern = \"w.*ld\""), "{toml}");
        assert!(toml.contains("replace = \"${1}${1}!\""), "{toml}");
        assert!(toml.contains("pattern = \"(?<word>dog)\""), "{toml}");
        assert!(toml.contains("replace = \"${word}\""), "{toml}");
        assert!(toml.contains("case = true"), "{toml}");
        assert!(!toml.contains("(a)\\1"), "{toml}");
        assert!(!toml.contains("(?=look)"), "{toml}");

        // The imported file parses and compiles as a layer.
        let parsed = parse_file(&toml, Source::user("default.toml"));
        assert!(!parsed.has_errors(), "{:?}", parsed.diags);
        assert_eq!(parsed.rules.len(), 8);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn orca_import_accepts_gvariant_and_tsv_and_export_round_trips() {
        let dir = tmpdir("orca");
        let gv = dir.join("orca.txt");
        std::fs::write(
            &gv,
            "@a{ss} {'gorca': 'gorka', 'it\\'s': 'its', 'a\\\\b': 'ab'}\n",
        )
        .unwrap();
        let out = run_import(import_cmd(DictFormat::Orca, "default", &gv), &dir);
        assert!(out.ok, "stderr: {}", out.stderr);
        assert!(out.stdout.contains("imported 3 rules"), "{}", out.stdout);
        let toml = std::fs::read_to_string(dir.join("dictionaries/default.toml")).unwrap();
        assert!(
            toml.contains("pattern = \"gorca\"\nreplace = \"gorka\""),
            "{toml}"
        );
        assert!(toml.contains("pattern = \"it's\""), "{toml}");
        assert!(toml.contains("a\\b"), "{toml}");

        let tsv = dir.join("more.tsv");
        std::fs::write(&tsv, "foo\tFOO\nbar\tBAR\n").unwrap();
        let out = run_import(import_cmd(DictFormat::Orca, "voice:milena", &tsv), &dir);
        assert!(out.ok, "stderr: {}", out.stderr);
        assert!(out.stdout.contains("imported 2 rules"), "{}", out.stdout);
        let voice = std::fs::read_to_string(dir.join("dictionaries/voice-milena.toml")).unwrap();
        assert!(voice.contains("voice = \"milena\""), "{voice}");
        assert!(voice.contains("pattern = \"foo\""), "{voice}");

        // Export the default as Orca two-column TSV.
        let ex = DictExport {
            format: DictFormat::Orca,
            from: "default".to_owned(),
            out: None,
            config_path: None,
        };
        let out = run(&DictCmd::Export(ex), &dir);
        assert!(out.ok, "stderr: {}", out.stderr);
        assert_eq!(out.stdout, "gorca\tgorka\nit's\tits\na\\b\tab\n");

        // Export as NVDA and import it back into another target.
        let ex = DictExport {
            format: DictFormat::Nvda,
            from: "default".to_owned(),
            out: Some(dir.join("nvda.tsv")),
            config_path: None,
        };
        let out = run(&DictCmd::Export(ex), &dir);
        assert!(out.ok, "stderr: {}", out.stderr);
        let nvda = std::fs::read_to_string(dir.join("nvda.tsv")).unwrap();
        assert!(nvda.contains("gorca\tgorka\t0\t2\n"), "{nvda}");
        let out = run_import(
            import_cmd(DictFormat::Nvda, "voice:back", &dir.join("nvda.tsv")),
            &dir,
        );
        assert!(out.ok, "stderr: {}", out.stderr);
        assert!(out.stdout.contains("imported 3 rules"), "{}", out.stdout);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn silence_guard_and_hostile_targets_leave_files_untouched() {
        let dir = tmpdir("guard");
        let target = dir.join("dictionaries/default.toml");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(&target, "schema = 1\n").unwrap();
        let before = std::fs::read(&target).unwrap();

        // A regex that deletes the whole probe corpus.
        let add = DictAdd {
            file: target.clone(),
            kind: RuleKind::Regex,
            pattern: ".+".to_owned(),
            replace: String::new(),
            case: false,
            lang: None,
            force: false,
            config_path: None,
        };
        let out = run(&DictCmd::Add(add), &dir);
        assert!(!out.ok);
        assert!(out.stderr.contains("dict_silence_guard"), "{}", out.stderr);
        assert_eq!(std::fs::read(&target).unwrap(), before);

        // Hostile and engine-only targets.
        let src = dir.join("src.tsv");
        std::fs::write(&src, "a\tb\t0\t2\n").unwrap();
        for into in [
            "temporary",
            "voice:../outside",
            "voice:..",
            "voice:a/b",
            "profile:../outside",
            "profile:/tmp/x",
            "symbols:../x",
            "symbols:*",
            "nonsense",
        ] {
            let out = run_import(import_cmd(DictFormat::Nvda, into, &src), &dir);
            assert!(!out.ok, "target {into} should be rejected");
        }
        assert!(!dir.join("outside.toml").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn symlink_targets_are_refused_and_links_untouched() {
        let dir = tmpdir("symlink");
        let victim = dir.join("victim.toml");
        std::fs::write(&victim, "secret = true\n").unwrap();
        let dict_dir = dir.join("dictionaries");
        std::fs::create_dir_all(&dict_dir).unwrap();
        let link = dict_dir.join("default.toml");
        symlink(&victim, &link).unwrap();

        let add = DictAdd {
            file: link.clone(),
            kind: RuleKind::Word,
            pattern: "foo".to_owned(),
            replace: "bar".to_owned(),
            case: false,
            lang: None,
            force: true,
            config_path: None,
        };
        let out = run(&DictCmd::Add(add), &dir);
        assert!(!out.ok);
        assert!(out.stderr.contains("symbolic link"), "{}", out.stderr);
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "secret = true\n");
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );

        let src = dir.join("src.tsv");
        std::fs::write(&src, "foo\tbar\t0\t2\n").unwrap();
        let out = run_import(import_cmd(DictFormat::Nvda, "default", &src), &dir);
        assert!(!out.ok);
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "secret = true\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn add_list_remove_and_profile_import() {
        let dir = tmpdir("edit");
        let file = dir.join("dictionaries/default.toml");
        let add = DictAdd {
            file: file.clone(),
            kind: RuleKind::Word,
            pattern: "gorca".to_owned(),
            replace: "gorka".to_owned(),
            case: false,
            lang: Some("ru".to_owned()),
            force: false,
            config_path: None,
        };
        let out = run(&DictCmd::Add(add.clone()), &dir);
        assert!(out.ok, "stderr: {}", out.stderr);
        let out = run(&DictCmd::Add(add.clone()), &dir);
        assert!(out.ok, "stderr: {}", out.stderr);
        let list = DictList {
            file: None,
            config_path: None,
        };
        let out = run(&DictCmd::List(list), &dir);
        assert!(out.ok, "stderr: {}", out.stderr);
        let rows: Vec<&str> = out.stdout.lines().collect();
        assert_eq!(rows.len(), 2, "{}", out.stdout);
        assert!(
            rows[0].contains("\tword\tgorca\tgorka\tfalse\tru"),
            "{}",
            rows[0]
        );

        let rm = DictRemove {
            file: file.clone(),
            selector: "2".to_owned(),
            force: false,
            config_path: None,
        };
        let out = run(&DictCmd::Remove(rm), &dir);
        assert!(out.ok, "stderr: {}", out.stderr);
        let list = DictList {
            file: Some(file.clone()),
            config_path: None,
        };
        let out = run(&DictCmd::List(list), &dir);
        assert!(out.ok);
        assert_eq!(out.stdout.lines().count(), 1, "{}", out.stdout);

        // Profile import appends [[dictionary]] and keeps the settings.
        let profiles = dir.join("profiles");
        std::fs::create_dir_all(&profiles).unwrap();
        let profile = profiles.join("ff.toml");
        std::fs::write(
            &profile,
            "schema = 3\n[profile]\nname = \"Firefox\"\n[report]\nprogress = \"speech\"\n",
        )
        .unwrap();
        let src = dir.join("rules.tsv");
        std::fs::write(&src, "foo\tFOO\t0\t2\n").unwrap();
        let out = run_import(import_cmd(DictFormat::Nvda, "profile:ff", &src), &dir);
        assert!(out.ok, "stderr: {}", out.stderr);
        let text = std::fs::read_to_string(&profile).unwrap();
        assert!(text.contains("progress = \"speech\""), "{text}");
        assert!(text.contains("[[dictionary]]"), "{text}");
        assert!(text.contains("pattern = \"foo\""), "{text}");
        // Remove from the profile dictionary too.
        let rm = DictRemove {
            file: profile.clone(),
            selector: "foo".to_owned(),
            force: false,
            config_path: None,
        };
        let out = run(&DictCmd::Remove(rm), &dir);
        assert!(out.ok, "stderr: {}", out.stderr);
        let text = std::fs::read_to_string(&profile).unwrap();
        assert!(!text.contains("pattern = \"foo\""), "{text}");
        assert!(text.contains("progress = \"speech\""), "{text}");
        // A missing profile file is refused.
        let out = run_import(import_cmd(DictFormat::Nvda, "profile:missing", &src), &dir);
        assert!(!out.ok);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn concurrent_change_is_refused_and_force_recomputes() {
        let dir = tmpdir("hash");
        let path = dir.join("target.toml");
        std::fs::write(&path, "schema = 1\n").unwrap();
        let calls = std::cell::Cell::new(0u32);
        let edit = |current: &str| -> DResult<(String, u32)> {
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                // Simulate an external writer while the lock is held.
                std::fs::write(&path, "schema = 1\n# external edit\n").unwrap();
            }
            Ok((format!("{current}# added\n"), calls.get()))
        };
        let r = edit_locked(&path, true, false, &edit);
        assert!(matches!(r, Err(DictError::Changed)), "got {r:?}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "schema = 1\n# external edit\n"
        );

        let calls = std::cell::Cell::new(0u32);
        let edit = |current: &str| -> DResult<(String, u32)> {
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                std::fs::write(&path, "schema = 1\n# external edit 2\n").unwrap();
            }
            Ok((format!("{current}# forced\n"), calls.get()))
        };
        let out = edit_locked(&path, true, true, &edit);
        assert!(out.is_ok(), "got {out:?}");
        assert_eq!(out.unwrap(), 2);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# external edit 2"), "{text}");
        assert!(text.contains("# forced"), "{text}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn symbols_import_refuses_unknown_and_syntax_errors_all_or_nothing() {
        let dir = tmpdir("symbols");
        let dir_cfg = dir.join("gorca.toml");
        let target = dir.join("symbols-en.dic");
        let src = dir.join("nvda.dic");
        std::fs::write(
            &src,
            "symbols:\ncomplexSymbols:\n!\tbang\tall\tnever\n?\tquestion\tall\tnever\n@unknown.rule\tfoo\n",
        )
        .unwrap();
        // An unknown rule refuses the whole import: nonzero exit, target untouched.
        let out = run_import(import_cmd(DictFormat::Nvda, "symbols:en", &src), &dir);
        assert!(!out.ok, "unknown rules are refused: {}", out.stdout);
        assert!(out.stderr.contains("unknown.rule"), "{}", out.stderr);
        assert!(!target.exists(), "the target file is not created");

        // With an existing target, a refused import leaves it byte-for-byte untouched.
        std::fs::write(&target, "# keep me\n!\texisting\tall\tnever\n").unwrap();
        let before = std::fs::read(&target).unwrap();
        let out = run_import(import_cmd(DictFormat::Nvda, "symbols:en", &src), &dir);
        assert!(!out.ok);
        assert_eq!(std::fs::read(&target).unwrap(), before);

        // A clean source writes the whole target.
        let clean = dir.join("clean.dic");
        std::fs::write(
            &clean,
            "symbols:\ncomplexSymbols:\n!\tbang\tall\tnever\n?\tquestion\tall\tnever\n",
        )
        .unwrap();
        let out = run_import(import_cmd(DictFormat::Nvda, "symbols:en", &clean), &dir);
        assert!(out.ok, "stderr: {}", out.stderr);
        assert!(
            out.stdout.contains("imported 2 symbol rules"),
            "{}",
            out.stdout
        );
        let text = std::fs::read_to_string(&target).unwrap();
        assert!(text.contains("# imported from nvda"), "{text}");
        assert!(text.contains("!\tbang"), "{text}");
        assert!(!text.contains("symbols:\n"), "{text}");

        // Syntax error in the source refuses the whole import and leaves the target untouched.
        let before = std::fs::read(&target).unwrap();
        let bad = dir.join("bad.dic");
        std::fs::write(&bad, "!\tbang\tall\tnever\nlonely\n").unwrap();
        let out = run_import(import_cmd(DictFormat::Nvda, "symbols:en", &bad), &dir);
        assert!(!out.ok);
        assert_eq!(std::fs::read(&target).unwrap(), before);

        // Orca cannot target or export symbols.
        let out = run_import(import_cmd(DictFormat::Orca, "symbols:en", &clean), &dir);
        assert!(!out.ok);
        let out = run(
            &DictCmd::Export(DictExport {
                format: DictFormat::Orca,
                from: "symbols:en".to_owned(),
                out: None,
                config_path: None,
            }),
            &dir,
        );
        assert!(!out.ok);
        let _ = dir_cfg;
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn voice_target_resolves_the_exact_voice_field() {
        let dir = tmpdir("voiceres");
        let dict_dir = dir.join("dictionaries");
        std::fs::create_dir_all(&dict_dir).unwrap();
        std::fs::write(
            dict_dir.join("voice-female.toml"),
            "schema = 1\nvoice = \"milena\"\n[[rule]]\nmatch = \"word\"\npattern = \"old\"\nreplace = \"new\"\n",
        )
        .unwrap();
        let src = dir.join("more.tsv");
        std::fs::write(&src, "foo\tFOO\t0\t2\n").unwrap();
        let out = run_import(import_cmd(DictFormat::Nvda, "voice:milena", &src), &dir);
        assert!(out.ok, "stderr: {}", out.stderr);
        let text = std::fs::read_to_string(dict_dir.join("voice-female.toml")).unwrap();
        assert!(text.contains("pattern = \"foo\""), "{text}");
        assert!(text.contains("pattern = \"old\""), "{text}");
        assert!(!dict_dir.join("voice-milena.toml").exists());
        let out = run(
            &DictCmd::Export(DictExport {
                format: DictFormat::Nvda,
                from: "voice:milena".to_owned(),
                out: None,
                config_path: None,
            }),
            &dir,
        );
        assert!(out.ok, "stderr: {}", out.stderr);
        assert!(out.stdout.contains("old\tnew\t0\t2"), "{}", out.stdout);
        assert!(out.stdout.contains("foo\tFOO\t0\t2"), "{}", out.stdout);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn preview_traces_layers_and_applies_symbols_and_punctuation() {
        let dir = tmpdir("preview");
        let file = dir.join("mine.toml");
        std::fs::write(
            &file,
            "schema = 1\n[[rule]]\nmatch = \"word\"\npattern = \"gorca\"\nreplace = \"gorka\"\n",
        )
        .unwrap();
        let out = run(
            &DictCmd::Preview(DictPreview {
                text: "gorca!".to_owned(),
                lang: Some("en".to_owned()),
                punct: Some("all".to_owned()),
                files: vec![file.clone()],
                config_path: None,
            }),
            &dir,
        );
        assert!(out.ok, "stderr: {}", out.stderr);
        assert!(out.stdout.contains("input: gorca!"), "{}", out.stdout);
        assert!(
            out.stdout.contains(&format!("layer {}:", file.display())),
            "{}",
            out.stdout
        );
        assert!(out.stdout.contains("gorka"), "{}", out.stdout);
        assert!(out.stdout.contains("final: "), "{}", out.stdout);
        assert!(out.stdout.contains("final: gorka bang"), "{}", out.stdout);

        let out = run(
            &DictCmd::Preview(DictPreview {
                text: "gorca".to_owned(),
                lang: None,
                punct: Some("bogus".to_owned()),
                files: vec![],
                config_path: None,
            }),
            &dir,
        );
        assert!(!out.ok);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn check_reports_errors_and_clean_files() {
        let dir = tmpdir("check");
        let good = dir.join("good.toml");
        std::fs::write(
            &good,
            "schema = 1\n[[rule]]\nmatch = \"word\"\npattern = \"foo\"\nreplace = \"bar\"\n",
        )
        .unwrap();
        let out = run(
            &DictCmd::Check(DictCheck {
                path: Some(good.clone()),
                config_path: None,
            }),
            &dir,
        );
        assert!(out.ok, "stderr: {}", out.stderr);
        assert!(out.stdout.contains("no problems"), "{}", out.stdout);

        let bad = dir.join("bad.toml");
        std::fs::write(
            &bad,
            "schema = 1\n[[rule]]\nmatch = \"regex\"\npattern = \"(?=x)\"\nreplace = \"y\"\n",
        )
        .unwrap();
        let out = run(
            &DictCmd::Check(DictCheck {
                path: Some(bad.clone()),
                config_path: None,
            }),
            &dir,
        );
        assert!(!out.ok);
        assert!(out.stdout.contains("regex_compile"), "{}", out.stdout);

        // Config directory: default, voice, symbols and profile dictionaries.
        let dict_dir = dir.join("dictionaries");
        std::fs::create_dir_all(&dict_dir).unwrap();
        std::fs::write(&good, "").unwrap();
        std::fs::write(
            dict_dir.join("default.toml"),
            "schema = 1\n[[rule]]\nmatch = \"word\"\npattern = \"x\"\nreplace = \"y\"\n",
        )
        .unwrap();
        std::fs::write(dir.join("symbols-en.dic"), "!\tbang\tall\tnever\n").unwrap();
        let out = run(
            &DictCmd::Check(DictCheck {
                path: None,
                config_path: None,
            }),
            &dir,
        );
        assert!(out.ok, "stderr: {}", out.stderr);
        assert!(out.stdout.contains("no problems"), "{}", out.stdout);

        std::fs::write(dir.join("symbols-en.dic"), "lonely\n").unwrap();
        let out = run(
            &DictCmd::Check(DictCheck {
                path: None,
                config_path: None,
            }),
            &dir,
        );
        assert!(!out.ok);
        assert!(out.stdout.contains("bad_line"), "{}", out.stdout);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ten_thousand_rule_import_is_refused_whole_under_the_rule_cap() {
        let dir = tmpdir("10k");
        let src = dir.join("tenk.tsv");
        let mut text = String::new();
        for i in 0..10_000 {
            let _ = writeln!(text, "word{i}\trep{i}\t0\t2");
        }
        std::fs::write(&src, text).unwrap();
        let t0 = std::time::Instant::now();
        let out = run_import(import_cmd(DictFormat::Nvda, "default", &src), &dir);
        let elapsed = t0.elapsed();
        assert!(!out.ok);
        assert!(
            out.stderr.contains("too_many_rules:10000"),
            "{}",
            out.stderr
        );
        assert!(
            !dir.join("dictionaries/default.toml").exists(),
            "an over-cap import leaves no target file"
        );
        // Bounded path: in a debug build the refusal is a few tens of milliseconds; the
        // planned worker budget is one second.
        assert!(
            elapsed <= std::time::Duration::from_secs(2),
            "took {elapsed:?}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn list_missing_default_is_empty_and_missing_explicit_file_fails() {
        let dir = tmpdir("list");
        let out = run(
            &DictCmd::List(DictList {
                file: None,
                config_path: None,
            }),
            &dir,
        );
        assert!(out.ok);
        assert!(out.stdout.is_empty());
        let out = run(
            &DictCmd::List(DictList {
                file: Some(dir.join("nope.toml")),
                config_path: None,
            }),
            &dir,
        );
        assert!(!out.ok);
        std::fs::remove_dir_all(&dir).unwrap();
    }
    #[test]
    fn import_is_all_or_nothing_with_per_line_diagnostics() {
        let dir = tmpdir("all-or-nothing");
        let target = dir.join("dictionaries/default.toml");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(&target, "schema = 1\n# keep me\n").unwrap();
        let before = std::fs::read(&target).unwrap();

        let bad = dir.join("bad.tsv");
        std::fs::write(
            &bad,
            "alpha\tA\t0\t0\n(?=look)bad\tX\t0\t1\n(a)\\1\tX\t0\t1\nmalformed line\nbad\tX\t2\t0\n",
        )
        .unwrap();
        let out = run_import(import_cmd(DictFormat::Nvda, "default", &bad), &dir);
        assert!(!out.ok, "a lossy import fails (IM-5): {}", out.stdout);
        assert!(out.stderr.contains("2 skipped"), "{}", out.stderr);
        assert!(out.stderr.contains("2 rejected"), "{}", out.stderr);
        assert!(
            out.stderr.contains("rejected: regex_compile"),
            "{}",
            out.stderr
        );
        assert_eq!(std::fs::read(&target).unwrap(), before, "target untouched");

        let bad_orca = dir.join("bad.txt");
        std::fs::write(&bad_orca, "foo\tFOO\nno tab here\n").unwrap();
        let out = run_import(import_cmd(DictFormat::Orca, "default", &bad_orca), &dir);
        assert!(!out.ok);
        assert!(out.stderr.contains("1 skipped"), "{}", out.stderr);
        assert_eq!(std::fs::read(&target).unwrap(), before);

        // A clean import writes the whole target.
        let good = dir.join("good.tsv");
        std::fs::write(&good, "gorca\tgorka\t0\t2\n").unwrap();
        let out = run_import(import_cmd(DictFormat::Nvda, "default", &good), &dir);
        assert!(out.ok, "stderr: {}", out.stderr);
        let after = std::fs::read_to_string(&target).unwrap();
        assert!(after.contains("pattern = \"gorca\""), "{after}");
        assert!(after.contains("# keep me"), "{after}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn profile_edits_take_the_shared_settings_lock() {
        let dir = tmpdir("profile-lock");
        let settings = config_at(&dir);
        std::fs::write(&settings, "schema = 3\n").unwrap();
        let profiles = dir.join("profiles");
        std::fs::create_dir_all(&profiles).unwrap();
        let profile = profiles.join("ff.toml");
        std::fs::write(
            &profile,
            "schema = 3\n[profile]\nname = \"Firefox\"\ntrigger = [{ app = { name = [\"firefox\"] } }]\n",
        )
        .unwrap();
        let src = dir.join("rules.tsv");
        std::fs::write(&src, "foo\tFOO\t0\t2\n").unwrap();
        // Another writer holds the daemon's settings lock.
        let lock = crate::input_file::lock_settings(&settings).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let dir2 = dir.clone();
        let src2 = src.clone();
        let h = std::thread::spawn(move || {
            let out = run_import(import_cmd(DictFormat::Nvda, "profile:ff", &src2), &dir2);
            let _ = tx.send(out);
        });
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(200))
                .is_err(),
            "the CLI profile edit must wait for the shared settings lock"
        );
        drop(lock);
        let out = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        h.join().unwrap();
        assert!(out.ok, "stderr: {}", out.stderr);
        let text = std::fs::read_to_string(&profile).unwrap();
        assert!(text.contains("pattern = \"foo\""), "{text}");
        assert!(
            !profiles.join("ff.toml.lock").exists(),
            "no separate profile lock file is used"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn fifo_targets_and_symlinked_locks_are_refused_without_blocking() {
        let dir = tmpdir("fifo");
        let dict_dir = dir.join("dictionaries");
        std::fs::create_dir_all(&dict_dir).unwrap();
        let fifo = dict_dir.join("default.toml");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(status.success());
        let src = dir.join("src.tsv");
        std::fs::write(&src, "foo\tbar\t0\t2\n").unwrap();
        let out = run_import(import_cmd(DictFormat::Nvda, "default", &src), &dir);
        assert!(!out.ok);
        assert!(out.stderr.contains("not a regular file"), "{}", out.stderr);

        let victim = dir.join("victim");
        std::fs::write(&victim, "keep").unwrap();
        std::fs::remove_file(&fifo).unwrap();
        let lock = dict_dir.join("default.toml.lock");
        let _ = std::fs::remove_file(&lock);
        std::os::unix::fs::symlink(&victim, &lock).unwrap();
        let out = run_import(import_cmd(DictFormat::Nvda, "default", &src), &dir);
        assert!(!out.ok);
        assert!(out.stderr.contains("symbolic link"), "{}", out.stderr);
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
