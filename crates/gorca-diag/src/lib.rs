// SPDX-License-Identifier: GPL-3.0-or-later
//! Local, redacted diagnostics bundles for gorca (ADR-0013 sections 2.10 and PR-8).
//!
//! The crate is a pure, synchronous leaf: std plus `tar` and `zstd` only, no tokio, no D-Bus and
//! no sockets. The daemon and the CLI resolve directories and environment variables and hand them
//! in through [`BundleInput`]; everything else (allowlist, redaction, manifest, archive, host
//! version probes) lives here so both entry points produce the same bundle.
//!
//! "Nothing leaves the machine": a bundle is only the one file the user asked for, written through
//! a temporary file next to the destination and renamed into place.

pub mod bundle;
pub mod manifest;
pub mod probes;
pub mod redact;

use std::collections::VecDeque;
use std::fmt;
use std::path::{Path, PathBuf};

pub use bundle::{
    BundleInput, BundleSummary, resolve_keymap, summarize_ext_settings, write_bundle,
    write_bundle_with_redactor,
};
pub use manifest::{
    BundleManifest, FORMAT_VERSION, ManifestFile, default_bundle_name, now_utc_stamp_compact,
    utc_stamp_compact, utc_timestamp,
};
pub use probes::collect_versions;
pub use redact::Redactor;

/// Capacity of the in-memory presentation ring (ADR-0013 section 2.10: last 256 presentations).
pub const PRESENT_RING_CAPACITY: usize = 256;

/// Who asked for the bundle (recorded in `manifest.toml`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CreatedBy {
    /// `gorca diag` from the command line (writes under `$HOME` by default).
    Cli,
    /// The in-daemon `session.save_diagnostics` command (writes under `$STATE_DIRECTORY/diag`).
    Command,
}

impl CreatedBy {
    /// Stable spelling used in manifests and tests.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cli => "cli",
            Self::Command => "command",
        }
    }
}

/// One presentation sample for the opt-in presentation log (library callers only; the CLI and
/// the daemon command never include it by default).
///
/// A sample marked `secret` is always emitted as `<secret>`, even when the log is opted in:
/// the flag never turns secret redaction off.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PresentSample {
    /// Text that was presented (never written verbatim: it goes through the redactor).
    pub text: String,
    /// True when the text came from a secret-tainted entry (password field etc.).
    pub secret: bool,
}

/// Bounded ring of the newest presentation samples (kept in memory by the daemon, never on disk).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PresentRing {
    capacity: usize,
    samples: VecDeque<PresentSample>,
}

impl PresentRing {
    /// A ring holding at most `capacity` samples (at least one).
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            samples: VecDeque::new(),
        }
    }

    /// Push a sample, evicting the oldest when full.
    pub fn push(&mut self, sample: PresentSample) {
        if self.samples.len() >= self.capacity {
            self.samples.pop_front();
        }
        self.samples.push_back(sample);
    }

    /// Number of samples currently held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.samples.len()
    }

    /// True when no sample was pushed yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// Oldest-to-newest copy of the samples, ready for [`BundleInput::presentation`].
    #[must_use]
    pub fn snapshot(&self) -> Vec<PresentSample> {
        self.samples.iter().cloned().collect()
    }
}

impl Default for PresentRing {
    fn default() -> Self {
        Self::new(PRESENT_RING_CAPACITY)
    }
}

/// Versions and host facts written to `versions.toml` (probed with bounded child processes).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Versions {
    /// `gorca` package version.
    pub gorca_version: String,
    /// Short git revision the binary was built from.
    pub gorca_rev: String,
    /// `debug` or `release`.
    pub build_profile: String,
    /// `rustc --version` at build time.
    pub rustc: String,
    /// GNOME Shell version (`gnome-shell --version`).
    pub gnome_shell: String,
    /// Mutter version (Debian package `mutter-common`, else `mutter --version`).
    pub mutter: String,
    /// AT-SPI version (Debian package `at-spi2-core`).
    pub atspi: String,
    /// Selected speech backend (`ssip` or `voicego`).
    pub speech_backend: String,
    /// Speech server version (`speech-dispatcher --version`).
    pub speech_server: String,
    /// Kernel release (`uname -sr`).
    pub kernel: String,
    /// Session type (`wayland`/`x11`, from `XDG_SESSION_TYPE`).
    pub session_type: String,
    /// Desktop name (from `XDG_CURRENT_DESKTOP`).
    pub desktop: String,
}

/// Errors from bundle assembly and CLI parsing. No path or content is echoed unredacted; callers
/// print the message as-is.
#[derive(Debug)]
pub enum DiagError {
    /// An I/O operation failed.
    Io(std::io::Error),
    /// Invalid argument or archive failure.
    Message(String),
}

impl DiagError {
    /// Construct a message error.
    pub fn msg(text: impl Into<String>) -> Self {
        Self::Message(text.into())
    }
}

impl fmt::Display for DiagError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "I/O error: {e}"),
            Self::Message(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for DiagError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            Self::Message(_) => None,
        }
    }
}

impl From<std::io::Error> for DiagError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

/// Parsed options of `gorca diag` (the CLI subcommand; S-6 wiring).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DiagCli {
    /// `--out PATH` (default is computed by the caller from `$HOME`).
    pub out: Option<PathBuf>,
    /// `--no-journal`: omit `journal/gorca.log`.
    pub no_journal: bool,
    /// `-h` / `--help`.
    pub help: bool,
}

/// Parse the arguments after `diag` for `gorca diag`. Pure and deterministic.
pub fn parse_diag_args<I, S>(args: I) -> Result<DiagCli, DiagError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut cli = DiagCli::default();
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        let arg = arg.as_ref();
        match arg {
            "--no-journal" => cli.no_journal = true,
            "-h" | "--help" => cli.help = true,
            "--out" => {
                let Some(value) = it.next() else {
                    return Err(DiagError::msg("--out needs a path"));
                };
                let value = value.as_ref();
                if value.is_empty() {
                    return Err(DiagError::msg("--out needs a non-empty path"));
                }
                cli.out = Some(PathBuf::from(value));
            }
            other => {
                if let Some(value) = other.strip_prefix("--out=") {
                    if value.is_empty() {
                        return Err(DiagError::msg("--out needs a non-empty path"));
                    }
                    cli.out = Some(PathBuf::from(value));
                } else {
                    return Err(DiagError::msg(format!("unknown diag option: {other}")));
                }
            }
        }
    }
    Ok(cli)
}

/// Default CLI output path: `<home>/gorca-diagnostics-<UTC>.tar.zst`.
#[must_use]
pub fn default_bundle_path(home: &Path, unix_secs: u64) -> PathBuf {
    home.join(default_bundle_name(unix_secs))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_keeps_newest_capacity_and_snapshot_order() {
        let mut ring = PresentRing::new(3);
        for i in 0..5 {
            ring.push(PresentSample {
                text: format!("s{i}"),
                secret: false,
            });
        }
        assert_eq!(ring.len(), 3);
        let texts: Vec<String> = ring.snapshot().into_iter().map(|s| s.text).collect();
        assert_eq!(texts, ["s2", "s3", "s4"]);
        assert_eq!(PresentRing::default().len(), 0);
        assert_eq!(PresentRing::default().capacity, PRESENT_RING_CAPACITY);
        assert_eq!(PresentRing::new(0).capacity, 1);
    }

    #[test]
    fn cli_parser_accepts_flags_and_rejects_unknown() {
        let cli = parse_diag_args(["--out", "/tmp/a.tar.zst", "--no-journal"]).expect("parse");
        assert_eq!(cli.out.as_deref(), Some(Path::new("/tmp/a.tar.zst")));
        assert!(cli.no_journal);
        assert!(parse_diag_args(["--with-presentation-log"]).is_err());
        assert!(!cli.help);
        let cli = parse_diag_args(["--out=/x/y.tar.zst"]).expect("parse");
        assert_eq!(cli.out.as_deref(), Some(Path::new("/x/y.tar.zst")));
        assert!(parse_diag_args(["--out"]).is_err());
        assert!(parse_diag_args(["--out="]).is_err());
        assert!(parse_diag_args(["--bogus"]).is_err());
        assert!(parse_diag_args(["--help"]).expect("parse").help);
    }

    #[test]
    fn default_bundle_name_uses_compact_utc_stamp() {
        let p = default_bundle_path(Path::new("/home/alice"), 0);
        assert_eq!(
            p,
            Path::new("/home/alice/gorca-diagnostics-19700101T000000Z.tar.zst")
        );
    }
}
