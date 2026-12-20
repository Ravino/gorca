// SPDX-License-Identifier: GPL-3.0-or-later
//! `manifest.toml`, `versions.toml` and the UTC/TOML formatting helpers of the diagnostics
//! bundle. Everything here is pure and deterministic given Unix seconds.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::{CreatedBy, Versions};

/// Bundle format version written to `manifest.toml` and checked by readers.
pub const FORMAT_VERSION: u32 = 1;

/// One file recorded in the bundle manifest.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ManifestFile {
    /// Archive-relative path, always from the allowlist.
    pub path: String,
    /// Uncompressed byte size.
    pub size: u64,
}

/// Structure rendered as `manifest.toml`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BundleManifest {
    /// Bundle format version ([`FORMAT_VERSION`]).
    pub format: u32,
    /// Short git revision of the gorca build that produced the bundle.
    pub gorca_rev: String,
    /// UTC time in `YYYY-MM-DDTHH:MM:SSZ`.
    pub created_utc: String,
    /// CLI or in-daemon command.
    pub created_by: CreatedBy,
    /// Whether `journal/gorca.log` is included.
    pub journal: bool,
    /// Whether the opt-in `presentation.log` is included.
    pub presentation: bool,
    /// Payload entries of the archive (the manifest itself is not listed).
    pub files: Vec<ManifestFile>,
}

/// Current wall-clock time in Unix seconds (0 if the clock is before the epoch).
#[must_use]
pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Civil UTC date and time from Unix seconds: `(year, month, day, hour, minute, second)`.
///
/// Uses Howard Hinnant's `civil_from_days` algorithm, valid for all positive 64-bit seconds.
#[must_use]
pub fn utc_components(unix_secs: u64) -> (u64, u32, u32, u32, u32, u32) {
    let days = unix_secs / 86_400;
    let rem = unix_secs % 86_400;
    let hour = u32::try_from(rem / 3_600).unwrap_or(0);
    let minute = u32::try_from((rem % 3_600) / 60).unwrap_or(0);
    let second = u32::try_from(rem % 60).unwrap_or(0);
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year0 = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year0 + 1 } else { year0 };
    (
        year,
        u32::try_from(month).unwrap_or(1),
        u32::try_from(day).unwrap_or(1),
        hour,
        minute,
        second,
    )
}

/// `YYYY-MM-DDTHH:MM:SSZ` for a Unix timestamp.
#[must_use]
pub fn utc_timestamp(unix_secs: u64) -> String {
    let (y, mo, d, h, mi, s) = utc_components(unix_secs);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

/// `YYYYMMDDTHHMMSSZ` for file names (crash reports, diagnostics bundles).
#[must_use]
pub fn utc_stamp_compact(unix_secs: u64) -> String {
    let (y, mo, d, h, mi, s) = utc_components(unix_secs);
    format!("{y:04}{mo:02}{d:02}T{h:02}{mi:02}{s:02}Z")
}

/// Compact UTC stamp of the current time.
#[must_use]
pub fn now_utc_stamp_compact() -> String {
    utc_stamp_compact(now_unix_secs())
}

/// Default bundle file name: `gorca-diagnostics-<UTC>.tar.zst`.
#[must_use]
pub fn default_bundle_name(unix_secs: u64) -> String {
    format!("gorca-diagnostics-{}.tar.zst", utc_stamp_compact(unix_secs))
}

/// Quote a string as a TOML basic string (escapes quotes, backslashes and control characters).
#[must_use]
pub fn toml_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Render `manifest.toml` for a bundle.
#[must_use]
pub fn render_manifest(m: &BundleManifest) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(out, "# gorca diagnostics bundle manifest (ADR-0013)");
    let _ = writeln!(out, "format = {}", m.format);
    let _ = writeln!(out, "gorca_rev = {}", toml_string(&m.gorca_rev));
    let _ = writeln!(out, "created_utc = {}", toml_string(&m.created_utc));
    let _ = writeln!(out, "created_by = {}", toml_string(m.created_by.as_str()));
    let _ = writeln!(out);
    let _ = writeln!(out, "[options]");
    let _ = writeln!(out, "journal = {}", m.journal);
    let _ = writeln!(out, "presentation = {}", m.presentation);
    for f in &m.files {
        let _ = writeln!(out);
        let _ = writeln!(out, "[[files]]");
        let _ = writeln!(out, "path = {}", toml_string(&f.path));
        let _ = writeln!(out, "size = {}", f.size);
    }
    out
}

/// Render `versions.toml` from the collected versions.
#[must_use]
pub fn render_versions(v: &Versions) -> String {
    use std::fmt::Write as _;
    let field = |s: &str| {
        if s.is_empty() {
            "unknown".to_owned()
        } else {
            s.to_owned()
        }
    };
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Versions and host facts (probes bounded to 500 ms each)"
    );
    let _ = writeln!(out, "schema = 1");
    let _ = writeln!(
        out,
        "gorca_version = {}",
        toml_string(&field(&v.gorca_version))
    );
    let _ = writeln!(out, "gorca_rev = {}", toml_string(&field(&v.gorca_rev)));
    let _ = writeln!(
        out,
        "build_profile = {}",
        toml_string(&field(&v.build_profile))
    );
    let _ = writeln!(out, "rustc = {}", toml_string(&field(&v.rustc)));
    let _ = writeln!(out, "gnome_shell = {}", toml_string(&field(&v.gnome_shell)));
    let _ = writeln!(out, "mutter = {}", toml_string(&field(&v.mutter)));
    let _ = writeln!(out, "atspi = {}", toml_string(&field(&v.atspi)));
    let _ = writeln!(
        out,
        "speech_backend = {}",
        toml_string(&field(&v.speech_backend))
    );
    let _ = writeln!(
        out,
        "speech_server = {}",
        toml_string(&field(&v.speech_server))
    );
    let _ = writeln!(out, "kernel = {}", toml_string(&field(&v.kernel)));
    let _ = writeln!(
        out,
        "session_type = {}",
        toml_string(&field(&v.session_type))
    );
    let _ = writeln!(out, "desktop = {}", toml_string(&field(&v.desktop)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_formatting_matches_known_instants() {
        assert_eq!(utc_timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc_stamp_compact(0), "19700101T000000Z");
        // 2024-02-29T12:34:56Z (leap day).
        assert_eq!(utc_timestamp(1_709_210_096), "2024-02-29T12:34:56Z");
        // 2026-12-19T00:00:00Z.
        assert_eq!(utc_timestamp(1_797_638_400), "2026-12-19T00:00:00Z");
        assert_eq!(
            default_bundle_name(1_797_638_400),
            "gorca-diagnostics-20261219T000000Z.tar.zst"
        );
    }

    #[test]
    fn toml_string_escapes_quotes_and_controls() {
        assert_eq!(toml_string("a\"b\\c\nd\te"), "\"a\\\"b\\\\c\\nd\\te\"");
        assert_eq!(toml_string("plain"), "\"plain\"");
        let rendered = toml_string("\u{0007}");
        assert!(rendered.contains("\\u0007"));
    }

    #[test]
    fn manifest_lists_options_and_files() {
        let m = BundleManifest {
            format: FORMAT_VERSION,
            gorca_rev: "abc1234".to_owned(),
            created_utc: "2026-12-19T10:11:12Z".to_owned(),
            created_by: CreatedBy::Command,
            journal: false,
            presentation: true,
            files: vec![ManifestFile {
                path: "config/gorca.toml".to_owned(),
                size: 42,
            }],
        };
        let text = render_manifest(&m);
        assert!(text.contains("format = 1"));
        assert!(text.contains("created_by = \"command\""));
        assert!(text.contains("journal = false"));
        assert!(text.contains("presentation = true"));
        assert!(text.contains("path = \"config/gorca.toml\""));
        assert!(text.contains("size = 42"));
    }

    #[test]
    fn versions_render_unknown_for_empty() {
        let text = render_versions(&Versions::default());
        assert!(text.contains("schema = 1"));
        assert!(text.contains("gorca_rev = \"unknown\""));
    }
}
