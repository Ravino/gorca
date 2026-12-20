// SPDX-License-Identifier: GPL-3.0-or-later
//! Diagnostics bundle assembly (ADR-0013 section 2.10).
//!
//! The bundle is an allowlisted set of files, each text input passed through [`crate::redact`],
//! packed as `tar.zst` (deterministic headers, no owner names, no timestamps) to a temporary
//! file next to the destination and renamed into place.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::Read;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::manifest::{
    BundleManifest, FORMAT_VERSION, ManifestFile, now_unix_secs, render_manifest, render_versions,
    toml_string, utc_timestamp,
};
use crate::probes;
use crate::redact::{Redactor, redact, redact_sample, truncate_utf8};
use crate::{CreatedBy, DiagError, PresentSample, Versions};

/// Linux `O_NOFOLLOW` (octal 0400000): refuse to open a symlink as the temporary bundle file.
const O_NOFOLLOW: i32 = 0o400_000;

/// Maximum bytes read from the user config (the config parser has the same 1 MiB bound).
const MAX_CONFIG_BYTES: usize = 1024 * 1024;
/// Maximum bytes kept for `session.toml`.
const MAX_SESSION_BYTES: usize = 64 * 1024;
/// Maximum bytes kept for `counters.toml` (ADR-0013: snapshot <= 64 KiB).
const MAX_COUNTERS_BYTES: usize = 64 * 1024;
/// Maximum bytes read from one crash report (ADR-0013: report <= 64 KiB).
const MAX_CRASH_BYTES: usize = 64 * 1024;
/// Maximum crash reports included (the crash writer rotates to the newest 10).
const MAX_CRASH_REPORTS: usize = 10;
/// Maximum bytes parsed from `ext-settings.toml` (only names and value lengths are emitted).
const MAX_EXT_SETTINGS_BYTES: usize = 256 * 1024;
/// Presentation samples included (the ring holds 256).
const MAX_PRESENT_SAMPLES: usize = 256;
/// Maximum bytes of `presentation.log`.
const MAX_PRESENT_BYTES: usize = 1024 * 1024;
/// Journal lines kept.
const MAX_JOURNAL_LINES: usize = 2000;
/// Maximum bytes of `journal/gorca.log`.
const MAX_JOURNAL_BYTES: usize = 1024 * 1024;

const PRESET_NVDA_DESKTOP: &str = include_str!("../../gorca-config/presets/nvda-desktop.toml");
const PRESET_NVDA_LAPTOP: &str = include_str!("../../gorca-config/presets/nvda-laptop.toml");
const PRESET_ORCA_DESKTOP: &str = include_str!("../../gorca-config/presets/orca-desktop.toml");
const PRESET_ORCA_LAPTOP: &str = include_str!("../../gorca-config/presets/orca-laptop.toml");

const QUIRK_PROFILES: &str = include_str!("../../gorca-sem-atspi/quirks/profiles.toml");
const QUIRK_DEFAULT: &str = include_str!("../../gorca-sem-atspi/quirks/default.toml");
const QUIRK_GECKO: &str = include_str!("../../gorca-sem-atspi/quirks/gecko.toml");
const QUIRK_BLINK: &str = include_str!("../../gorca-sem-atspi/quirks/blink.toml");
const QUIRK_GTK4: &str = include_str!("../../gorca-sem-atspi/quirks/gtk4.toml");

/// Inputs of one bundle (the frozen S-1 API, see ADR-0013 section 2.10).
#[derive(Clone, Debug)]
pub struct BundleInput<'a> {
    /// `$STATE_DIRECTORY` (`~/.local/state/gorca`).
    pub state_dir: PathBuf,
    /// `$CONFIGURATION_DIRECTORY` (`~/.config/gorca`).
    pub config_dir: PathBuf,
    /// Destination `.tar.zst` path.
    pub out: PathBuf,
    /// CLI or in-daemon command.
    pub created_by: CreatedBy,
    /// Include the journal excerpt (`false` for `--no-journal`).
    pub journal: bool,
    /// Opt-in presentation ring (library callers only; the CLI and daemon command pass `None`).
    pub presentation: Option<&'a [PresentSample]>,
    /// Live counters snapshot when called from the daemon; otherwise `counters.toml` is read.
    pub counters_toml: Option<&'a str>,
    /// Versions filled by [`crate::collect_versions`].
    pub versions: Versions,
}

/// Outcome of [`write_bundle`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BundleSummary {
    /// Final bundle path.
    pub out: PathBuf,
    /// Compressed size in bytes.
    pub bytes: u64,
    /// Archive entries in order (`manifest.toml` first).
    pub entries: Vec<String>,
    /// Creation time written to the manifest (`YYYY-MM-DDTHH:MM:SSZ`).
    pub created_utc: String,
}

struct BoundedText {
    text: String,
    truncated: bool,
}

fn read_bounded(path: &Path, max_bytes: usize) -> Option<BoundedText> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(u64::try_from(max_bytes + 1).unwrap_or(u64::MAX))
        .read_to_end(&mut buf)
        .ok()?;
    let truncated = buf.len() > max_bytes;
    let text = String::from_utf8_lossy(&buf).into_owned();
    let text = truncate_utf8(text, max_bytes);
    Some(BoundedText { text, truncated })
}

fn with_truncation_marker(mut text: String, truncated: bool, limit: usize) -> String {
    if truncated {
        text.push_str("\n# truncated for the diagnostics bundle\n");
        text = truncate_utf8(text, limit);
    }
    text
}

/// Build and write the diagnostics bundle. The redactor is discovered from the host and the
/// bundle's config/state directory layout (see [`Redactor::discover`]).
///
/// # Errors
/// Returns [`DiagError`] on I/O, archive or invalid-path failures. The temporary file is removed
/// on failure; the destination is only replaced by a successful rename.
pub fn write_bundle(input: &BundleInput<'_>) -> Result<BundleSummary, DiagError> {
    let redactor = Redactor::discover(Some(&input.config_dir), Some(&input.state_dir));
    write_bundle_with_redactor(input, &redactor)
}

/// Like [`write_bundle`] with an explicit redactor. Callers that resolved `$HOME` from their
/// environment getter (the daemon's `main.rs` / the CLI, rule 8) pass
/// `Redactor::from_system().with_home(home)` so a private-session `HOME` is redacted even when
/// the XDG config/state directories live outside it.
///
/// # Errors
/// Same as [`write_bundle`].
pub fn write_bundle_with_redactor(
    input: &BundleInput<'_>,
    redactor: &Redactor,
) -> Result<BundleSummary, DiagError> {
    let created_utc = utc_timestamp(now_unix_secs());

    // R1: only the allowlisted paths below are ever read.
    let config_path = input.config_dir.join("gorca.toml");
    let config_raw = read_bounded(&config_path, MAX_CONFIG_BYTES);
    let keymap_text = resolve_keymap(config_raw.as_ref().map(|b| b.text.as_str()));
    let config_text = match config_raw {
        Some(b) => redact(
            &with_truncation_marker(b.text, b.truncated, MAX_CONFIG_BYTES),
            redactor,
        ),
        None => "# config/gorca.toml: not present\n".to_owned(),
    };

    let versions_text = redact(&render_versions(&input.versions), redactor);

    let session_text = {
        let path = input.state_dir.join("session.toml");
        match read_bounded(&path, MAX_SESSION_BYTES) {
            Some(b) => redact(
                &with_truncation_marker(b.text, b.truncated, MAX_SESSION_BYTES),
                redactor,
            ),
            None => "# state/session.toml: not present\n".to_owned(),
        }
    };

    let counters_text = if let Some(live) = input.counters_toml {
        redact(
            &truncate_utf8(live.to_owned(), MAX_COUNTERS_BYTES),
            redactor,
        )
    } else {
        let path = input.state_dir.join("counters.toml");
        match read_bounded(&path, MAX_COUNTERS_BYTES) {
            Some(b) => redact(
                &with_truncation_marker(b.text, b.truncated, MAX_COUNTERS_BYTES),
                redactor,
            ),
            None => "# state/counters.toml: not present\n".to_owned(),
        }
    };

    let extensions_text = {
        let path = input.state_dir.join("ext-settings.toml");
        let summary = read_bounded(&path, MAX_EXT_SETTINGS_BYTES).map_or_else(
            || summarize_ext_settings(""),
            |b| summarize_ext_settings(&b.text),
        );
        let rendered = render_extensions(&summary);
        redact(&rendered, redactor)
    };

    let mut payloads: Vec<(String, Vec<u8>)> = vec![
        ("config/gorca.toml".to_owned(), config_text.into_bytes()),
        (
            "config/keymap.toml".to_owned(),
            redact(&keymap_text, redactor).into_bytes(),
        ),
        ("versions.toml".to_owned(), versions_text.into_bytes()),
        ("state/session.toml".to_owned(), session_text.into_bytes()),
        ("state/counters.toml".to_owned(), counters_text.into_bytes()),
    ];
    for (name, text) in collect_crash_reports(&input.state_dir, redactor) {
        payloads.push((name, text.into_bytes()));
    }
    payloads.push(("extensions.toml".to_owned(), extensions_text.into_bytes()));

    if input.journal {
        let out = probes::fetch_journal();
        let text = format_journal(&out.output, out.timed_out, redactor);
        payloads.push(("journal/gorca.log".to_owned(), text.into_bytes()));
    }
    if let Some(samples) = input.presentation {
        let text = format_presentation(samples, redactor);
        payloads.push(("presentation.log".to_owned(), text.into_bytes()));
    }

    let rev = if input.versions.gorca_rev.is_empty() {
        "unknown".to_owned()
    } else {
        input.versions.gorca_rev.clone()
    };
    let manifest = BundleManifest {
        format: FORMAT_VERSION,
        gorca_rev: rev,
        created_utc: created_utc.clone(),
        created_by: input.created_by,
        journal: input.journal,
        presentation: input.presentation.is_some(),
        files: payloads
            .iter()
            .map(|(path, bytes)| ManifestFile {
                path: path.clone(),
                size: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            })
            .collect(),
    };
    let manifest_text = render_manifest(&manifest);

    let mut entries: Vec<(String, Vec<u8>)> = Vec::with_capacity(payloads.len().saturating_add(1));
    entries.push(("manifest.toml".to_owned(), manifest_text.into_bytes()));
    entries.extend(payloads);

    write_archive_atomic(&input.out, &entries)?;
    let bytes = std::fs::metadata(&input.out).map_or(0, |m| m.len());
    let names = entries.into_iter().map(|(name, _)| name).collect();
    Ok(BundleSummary {
        out: input.out.clone(),
        bytes,
        entries: names,
        created_utc,
    })
}

/// Create `dir` and any missing parents, giving every directory this call creates mode 0700.
/// Existing directories (for example `$HOME` for a default CLI path) are left untouched.
fn create_private_dir_all(dir: &Path) -> std::io::Result<()> {
    let mut missing = Vec::new();
    let mut cur = Some(dir);
    while let Some(p) = cur {
        if p.as_os_str().is_empty() {
            break;
        }
        match std::fs::symlink_metadata(p) {
            Ok(meta) => {
                if meta.file_type().is_dir() {
                    break;
                }
                return Err(std::io::Error::other(format!(
                    "bundle directory is not a directory: {}",
                    p.display()
                )));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                missing.push(p.to_path_buf());
                cur = p.parent();
            }
            Err(e) => return Err(e),
        }
    }
    std::fs::create_dir_all(dir)?;
    for d in missing.into_iter().rev() {
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn write_archive_atomic(out: &Path, entries: &[(String, Vec<u8>)]) -> Result<(), DiagError> {
    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let file_name = out
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .ok_or_else(|| DiagError::msg("output path has no file name"))?;
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    create_private_dir_all(parent)?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(
        ".{file_name}.tmp-{}-{nonce}-{seq}",
        std::process::id()
    ));
    let written = write_archive(&tmp, entries);
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, out) {
        let _ = std::fs::remove_file(&tmp);
        return Err(DiagError::Io(e));
    }
    std::fs::File::open(parent)?.sync_all()?;
    Ok(())
}

fn write_archive(path: &Path, entries: &[(String, Vec<u8>)]) -> Result<(), DiagError> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(O_NOFOLLOW)
        .open(path)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    let encoder = zstd::stream::write::Encoder::new(file, 3)
        .map_err(|e| DiagError::msg(format!("zstd encoder: {e}")))?;
    let mut builder = tar::Builder::new(encoder);
    for (name, data) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_size(u64::try_from(data.len()).unwrap_or(u64::MAX));
        header.set_mode(0o600);
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(0);
        header.set_cksum();
        builder
            .append_data(&mut header, name, data.as_slice())
            .map_err(|e| DiagError::msg(format!("tar append {name}: {e}")))?;
    }
    let encoder = builder
        .into_inner()
        .map_err(|e| DiagError::msg(format!("tar finish: {e}")))?;
    let file = encoder
        .finish()
        .map_err(|e| DiagError::msg(format!("zstd finish: {e}")))?;
    file.sync_all()?;
    Ok(())
}

fn is_crash_report_name(name: &str) -> bool {
    name.starts_with("report-")
        && Path::new(name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"))
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn collect_crash_reports(state_dir: &Path, redactor: &Redactor) -> Vec<(String, String)> {
    let crash_dir = state_dir.join("crash");
    let Ok(rd) = std::fs::read_dir(&crash_dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = Vec::new();
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_file() {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if is_crash_report_name(&name) {
            names.push(name);
        }
    }
    names.sort();
    let start = names.len().saturating_sub(MAX_CRASH_REPORTS);
    let mut out = Vec::new();
    for name in &names[start..] {
        let path = crash_dir.join(name);
        if let Some(b) = read_bounded(&path, MAX_CRASH_BYTES) {
            let text = with_truncation_marker(b.text, b.truncated, MAX_CRASH_BYTES);
            out.push((format!("crash/{name}"), redact(&text, redactor)));
        }
    }
    out
}

fn cap_tail(text: &mut String, max_bytes: usize, marker: &str) {
    if text.len() <= max_bytes {
        return;
    }
    let budget = max_bytes.saturating_sub(marker.len());
    let mut start = text.len().saturating_sub(budget);
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    let mut out = String::with_capacity(max_bytes);
    out.push_str(marker);
    out.push_str(&text[start..]);
    *text = out;
}

/// Redact and format the journal excerpt: last 2000 lines, at most 1 MiB.
#[must_use]
pub fn format_journal(raw: &str, timed_out: bool, redactor: &Redactor) -> String {
    let redacted = redact(raw, redactor);
    let lines: Vec<&str> = redacted.lines().collect();
    let start = lines.len().saturating_sub(MAX_JOURNAL_LINES);
    let mut text = lines[start..].join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    if timed_out {
        text.push_str("# journalctl timed out after 2s; partial output above\n");
    }
    if text.is_empty() {
        text.push_str("# no journal output\n");
    }
    cap_tail(
        &mut text,
        MAX_JOURNAL_BYTES,
        "# truncated to the last 1 MiB of the journal\n",
    );
    text
}

/// Redact and format the opt-in presentation log (one line per sample).
#[must_use]
pub fn format_presentation(samples: &[PresentSample], redactor: &Redactor) -> String {
    let mut out = String::from("# opt-in presentation log; secret entries are <secret>\n");
    let start = samples.len().saturating_sub(MAX_PRESENT_SAMPLES);
    for (i, sample) in samples[start..].iter().enumerate() {
        let _ = writeln!(out, "{:04}\t{}", i + 1, redact_sample(sample, redactor));
    }
    cap_tail(
        &mut out,
        MAX_PRESENT_BYTES,
        "# truncated to the last 1 MiB of the presentation log\n",
    );
    out
}

// ---------------------------------------------------------------------------------------------
// Extension settings and quirk names (`extensions.toml`)

/// Summarise `ext-settings.toml` without its values: namespace, key name and value byte length.
/// This is the only function that touches extension settings; raw values never leave it.
#[must_use]
pub fn summarize_ext_settings(text: &str) -> String {
    let mut entries: Vec<(String, String, usize)> = Vec::new();
    let mut namespace: Option<String> = None;
    for raw in text.lines() {
        let line = strip_toml_comment(raw);
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(inner) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let inner = inner.trim();
            if inner.starts_with('[') || inner.starts_with(" ]") {
                namespace = None;
                continue;
            }
            let ns = parse_toml_string(inner).unwrap_or_else(|| inner.to_owned());
            namespace = Some(ns);
            continue;
        }
        let Some(ns) = &namespace else {
            // Top-level keys (`version = 1`) are not extension state.
            continue;
        };
        let Some((k, v)) = split_toml_kv(line) else {
            continue;
        };
        let key = parse_toml_string(k).unwrap_or_else(|| k.trim_matches('"').to_owned());
        if key.is_empty() {
            continue;
        }
        let value_len = parse_toml_string(v).map_or_else(|| v.trim().len(), |s| s.len());
        entries.push((ns.clone(), key, value_len));
    }
    entries.sort();
    let mut out = String::from(
        "schema = 1\n# Extension settings namespaces, key names and value lengths only; values are never included.\n",
    );
    if entries.is_empty() {
        out.push_str("# no extension settings entries\n");
    }
    for (ns, key, len) in entries {
        let _ = writeln!(out, "\n[[entry]]");
        let _ = writeln!(out, "namespace = {}", toml_string(&ns));
        let _ = writeln!(out, "key = {}", toml_string(&key));
        let _ = writeln!(out, "value_len = {len}");
    }
    out
}

fn toml_names(text: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for raw in text.lines() {
        let line = strip_toml_comment(raw);
        let line = line.trim();
        let Some(rest) = line.strip_prefix("name") else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(rest) = rest.strip_prefix('=') else {
            continue;
        };
        if let Some(name) = parse_toml_string(rest.trim()) {
            names.insert(name);
        }
    }
    names
}

fn render_extensions(settings_summary: &str) -> String {
    let mut profiles: BTreeSet<String> = toml_names(QUIRK_PROFILES);
    profiles.insert("default".to_owned());
    let mut rules: BTreeSet<String> = BTreeSet::new();
    for text in [QUIRK_DEFAULT, QUIRK_GECKO, QUIRK_BLINK, QUIRK_GTK4] {
        rules.extend(toml_names(text));
    }
    let fmt_set = |set: &BTreeSet<String>| {
        set.iter()
            .map(|s| toml_string(s))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Active quirk profiles/rules are chosen per application at runtime."
    );
    let _ = writeln!(out, "[quirks]");
    let _ = writeln!(out, "profiles = [{}]", fmt_set(&profiles));
    let _ = writeln!(out, "rules = [{}]", fmt_set(&rules));
    let _ = writeln!(out);
    out.push_str(settings_summary);
    out
}

// ---------------------------------------------------------------------------------------------
// Resolved keymap (chords -> command names only)

#[derive(Default)]
struct KeymapFile {
    replace_preset: bool,
    entries: BTreeMap<String, BTreeMap<String, String>>,
}

#[derive(Default)]
struct KeyboardSelection {
    preset: String,
    layout: String,
}

fn strip_toml_comment(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in line.chars() {
        if let Some(q) = quote {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' && q == '"' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            out.push(ch);
        } else if ch == '#' {
            break;
        } else {
            out.push(ch);
        }
    }
    out
}

fn split_toml_kv(line: &str) -> Option<(&str, &str)> {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (i, ch) in line.char_indices() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' && q == '"' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '=' => return Some((line[..i].trim(), line[i + 1..].trim())),
            _ => {}
        }
    }
    None
}

fn parse_toml_string(text: &str) -> Option<String> {
    let text = text.trim();
    if let Some(inner) = text.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        if !inner.contains('\'') {
            return Some(inner.to_owned());
        }
        return None;
    }
    let inner = text.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next()? {
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            '\\' => out.push('\\'),
            '"' => out.push('"'),
            'u' => {
                let hex: String = chars.by_ref().take(4).collect();
                let code = u32::from_str_radix(&hex, 16).ok()?;
                out.push(char::from_u32(code)?);
            }
            other => out.push(other),
        }
    }
    Some(out)
}

fn parse_keymap_into(text: &str, keyboard: &mut KeyboardSelection, file: &mut KeymapFile) {
    enum Section {
        Other,
        Keyboard,
        Keymap,
        Context(String),
    }
    let mut section = Section::Other;
    for raw in text.lines() {
        let line = strip_toml_comment(raw);
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(inner) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let inner = inner.trim();
            section = match inner {
                "keyboard" => Section::Keyboard,
                "keymap" => Section::Keymap,
                other => match other.strip_prefix("keymap.") {
                    Some(ctx) => {
                        let ctx = parse_toml_string(ctx).unwrap_or_else(|| ctx.to_owned());
                        Section::Context(ctx)
                    }
                    None => Section::Other,
                },
            };
            continue;
        }
        let Some((k, v)) = split_toml_kv(line) else {
            continue;
        };
        match &section {
            Section::Keyboard => {
                let key = parse_toml_string(k).unwrap_or_else(|| k.to_owned());
                let val = parse_toml_string(v).unwrap_or_else(|| v.to_owned());
                match key.as_str() {
                    "preset" => keyboard.preset = val,
                    "layout" => keyboard.layout = val,
                    _ => {}
                }
            }
            Section::Keymap => {
                if k == "replace_preset" {
                    file.replace_preset = v == "true";
                }
            }
            Section::Context(ctx) => {
                if !matches!(ctx.as_str(), "global" | "focus" | "browse" | "review") {
                    continue;
                }
                let Some(command) = parse_toml_string(v) else {
                    continue;
                };
                let chord = parse_toml_string(k).unwrap_or_else(|| k.to_owned());
                if chord.is_empty() || command.is_empty() {
                    continue;
                }
                file.entries
                    .entry(ctx.clone())
                    .or_default()
                    .insert(chord, command);
            }
            Section::Other => {}
        }
    }
}

/// Resolve the keymap (preset layered under the user's file) and render only chord -> command
/// name bindings as `config/keymap.toml`. Unknown contexts and non-string values are ignored.
#[must_use]
pub fn resolve_keymap(config_text: Option<&str>) -> String {
    let mut keyboard = KeyboardSelection::default();
    let mut user = KeymapFile::default();
    if let Some(text) = config_text {
        parse_keymap_into(text, &mut keyboard, &mut user);
    }
    let mut resolved = KeymapFile::default();
    if !user.replace_preset {
        let preset_text = if keyboard.preset.eq_ignore_ascii_case("orca") {
            if keyboard.layout.eq_ignore_ascii_case("laptop") {
                PRESET_ORCA_LAPTOP
            } else {
                PRESET_ORCA_DESKTOP
            }
        } else if keyboard.layout.eq_ignore_ascii_case("laptop") {
            PRESET_NVDA_LAPTOP
        } else {
            PRESET_NVDA_DESKTOP
        };
        let mut preset_keyboard = KeyboardSelection::default();
        let mut preset_file = KeymapFile::default();
        parse_keymap_into(preset_text, &mut preset_keyboard, &mut preset_file);
        resolved = preset_file;
    }
    for (ctx, bindings) in user.entries {
        let target = resolved.entries.entry(ctx).or_default();
        for (chord, command) in bindings {
            target.insert(chord, command);
        }
    }
    let mut out = String::from(
        "# Resolved keymap (chord -> command name only), generated for diagnostics.\n",
    );
    for ctx in ["global", "focus", "browse", "review"] {
        let Some(bindings) = resolved.entries.get(ctx) else {
            continue;
        };
        if bindings.is_empty() {
            continue;
        }
        let _ = writeln!(out, "\n[keymap.{ctx}]");
        for (chord, command) in bindings {
            let _ = writeln!(out, "{} = {}", toml_string(chord), toml_string(command));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ext_settings_summary_omits_values_but_keeps_names_and_lengths() {
        let text = concat!(
            "version = 1\n\n",
            "[ext-gnome-shell]\n",
            "rate = \"top-secret-value\"\n",
            "enabled = true\n",
        );
        let summary = summarize_ext_settings(text);
        assert!(!summary.contains("top-secret-value"));
        assert!(summary.contains("namespace = \"ext-gnome-shell\""));
        assert!(summary.contains("key = \"rate\""));
        assert!(summary.contains("value_len = 16"));
        assert!(summary.contains("key = \"enabled\""));
        assert!(summary.contains("value_len = 4"));
        assert!(!summary.contains("version"));
    }

    #[test]
    fn keymap_resolves_preset_and_user_override() {
        let config = concat!(
            "[keyboard]\npreset = \"nvda\"\nlayout = \"desktop\"\n",
            "[keymap.global]\n\"gorca+t\" = \"custom.command\"\n",
        );
        let out = resolve_keymap(Some(config));
        assert!(out.contains("\"gorca+t\" = \"custom.command\""));
        assert!(out.contains("speech.mode_cycle"));
        assert!(!out.contains("info.window_title"));
        assert!(out.contains("[keymap.browse]"));
    }

    #[test]
    fn keymap_replace_preset_drops_builtin_bindings() {
        let config = concat!(
            "[keyboard]\npreset = \"orca\"\n",
            "[keymap]\nreplace_preset = true\n",
            "[keymap.global]\n\"gorca+t\" = \"info.window_title\"\n",
        );
        let out = resolve_keymap(Some(config));
        assert!(out.contains("\"gorca+t\" = \"info.window_title\""));
        assert!(!out.contains("speech.mode_cycle"));
    }

    #[test]
    fn keymap_default_is_nvda_desktop() {
        let out = resolve_keymap(None);
        assert!(out.contains("\"gorca+s\" = \"speech.mode_cycle\""));
    }

    #[test]
    fn journal_format_redacts_caps_lines_and_marks_timeout() {
        let r = Redactor::new(Some("/home/alice"), Some("alice"), Some("host"));
        let mut raw = String::new();
        for i in 0..2100 {
            let _ = writeln!(raw, "line {i} password=secret{i} alice");
        }
        let out = format_journal(&raw, true, &r);
        assert!(out.lines().count() <= MAX_JOURNAL_LINES + 2);
        assert!(!out.contains("secret0"));
        assert!(!out.contains("alice"));
        assert!(out.contains("<user>"));
        assert!(out.contains("timed out after 2s"));
        assert!(out.len() <= MAX_JOURNAL_BYTES);
    }

    #[test]
    fn presentation_format_marks_secret_and_escapes_newlines() {
        let r = Redactor::new(Some("/home/alice"), Some("alice"), Some("host"));
        let samples = [
            PresentSample {
                text: "hello alice\nagain".to_owned(),
                secret: false,
            },
            PresentSample {
                text: "hunter2".to_owned(),
                secret: true,
            },
        ];
        let out = format_presentation(&samples, &r);
        assert!(out.contains("0001\thello <user>\\nagain"));
        assert!(out.contains("0002\t<secret>"));
        assert!(!out.contains("hunter2"));
    }

    #[test]
    fn crash_report_names_are_strictly_filtered() {
        assert!(is_crash_report_name("report-20261219T101112Z-42.toml"));
        assert!(!is_crash_report_name("../report-x.toml"));
        assert!(!is_crash_report_name("session.toml"));
        assert!(!is_crash_report_name("report-x.txt"));
        assert!(!is_crash_report_name("report-a/b.toml"));
    }

    #[test]
    fn cap_tail_keeps_utf8_boundary_and_limit() {
        let mut text = "é".repeat(100);
        cap_tail(&mut text, 10, "<cut>");
        assert!(text.len() <= 10);
        assert!(text.starts_with("<cut>"));
        assert!(std::str::from_utf8(text.as_bytes()).is_ok());
    }
}
