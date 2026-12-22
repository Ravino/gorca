// SPDX-License-Identifier: GPL-3.0-or-later
//! `gorca debug field-export` (ADR-0036 §4.4): deterministic, text-free JSONL export of the
//! presentation field (`gorca.field.v1`). Offline fixture mode is implemented in 0.6b; the
//! live-scope request seam keeps the same known open item as `graph-export` and reports it
//! instead of guessing. Read-only, short-lived process, never in the Reader.

use std::fs::OpenOptions;
use std::io::{BufWriter, Write};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use gorca_graph::{GraphKeys, GraphScope};
use gorca_represent::FieldParams;
use gorca_represent::units::{Availability, Context as ReprContext, Milli};

/// The parsed `gorca debug field-export` command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FieldExportCmd {
    /// `surface:<connector>:<serial>:<local>` | `doc:<id>` | `desktop` (must match the fixture).
    pub scope: Option<String>,
    /// Only `jsonl` is defined.
    pub format: String,
    /// Output file; `None` = stdout.
    pub out: Option<PathBuf>,
    /// Read-only fixture tree for offline export (0.6b live scope is not wired).
    pub fixture: Option<PathBuf>,
    /// Caller node bound (default 50 000).
    pub max_nodes: usize,
    /// Accepted for CLI parity with `graph-export`; the field export stores no hashes.
    pub state_dir: Option<PathBuf>,
}

impl Default for FieldExportCmd {
    fn default() -> Self {
        Self {
            scope: None,
            format: "jsonl".to_owned(),
            out: None,
            fixture: None,
            max_nodes: gorca_represent::DEFAULT_MAX_NODES,
            state_dir: None,
        }
    }
}

/// Parse the arguments after `debug field-export`.
pub fn parse_debug_args<I: IntoIterator<Item = String>>(
    args: I,
) -> std::result::Result<FieldExportCmd, crate::cli::CliError> {
    use crate::cli::CliError;
    let mut cmd = FieldExportCmd::default();
    let mut it = args.into_iter().peekable();
    while let Some(arg) = it.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_owned(), Some(v.to_owned())),
            _ => (arg.clone(), None),
        };
        let mut value = |name: &'static str| -> std::result::Result<String, CliError> {
            inline
                .clone()
                .or_else(|| it.next())
                .ok_or(CliError::MissingValue(name))
        };
        match flag.as_str() {
            "--scope" => cmd.scope = Some(value("--scope")?),
            "--format" => cmd.format = value("--format")?,
            "--out" => cmd.out = Some(PathBuf::from(value("--out")?)),
            "--fixture" => cmd.fixture = Some(PathBuf::from(value("--fixture")?)),
            "--max-nodes" => {
                let v = value("--max-nodes")?;
                cmd.max_nodes = v.parse().map_err(|_| CliError::BadValue {
                    flag: "--max-nodes",
                    value: v,
                    expected: "a non-negative integer",
                })?;
            }
            "--state-dir" => cmd.state_dir = Some(PathBuf::from(value("--state-dir")?)),
            other => return Err(CliError::Unknown(format!("debug field-export {other}"))),
        }
    }
    Ok(cmd)
}

/// Availability of the short-lived export: speech and braille channels active, layout off;
/// context is unmeasured (`k = 1000` as in ADR-0036 §5.2).
fn export_vectors(max_nodes: usize) -> (Availability, ReprContext, FieldParams) {
    let availability = [Milli::ONE, Milli::ONE, Milli::ZERO];
    let context = [Milli::ONE, Milli::ONE, Milli::ONE];
    let mut params = FieldParams::v1();
    params.max_nodes = max_nodes;
    (availability, context, params.sanitized())
}

/// Build the field from a fixture and write deterministic JSONL to `out`.
pub fn run_field_export<W: Write>(
    cmd: &FieldExportCmd,
    _fallback_state_dir: Option<&Path>,
    out: &mut W,
) -> Result<()> {
    if cmd.format != "jsonl" {
        bail!("unsupported export format `{}` (only jsonl)", cmd.format);
    }
    let Some(fixture) = &cmd.fixture else {
        bail!(
            "no live field source is attached to the short-lived CLI; pass --fixture PATH (a snapshot fixture)"
        );
    };
    let scope = cmd.scope.as_deref();
    if let Some(s) = scope {
        let _: GraphScope = crate::graph_export::parse_scope(s)?;
    }
    let snap = crate::graph_export::load_fixture_snapshot(
        fixture,
        scope,
        cmd.max_nodes,
        GraphKeys::process_keys(),
    )?;
    let (availability, context, params) = export_vectors(cmd.max_nodes);
    let field = gorca_represent::build_field(&snap, availability, context, &params);
    gorca_represent::write_jsonl(&field, out).context("writing JSONL")?;
    Ok(())
}

/// Execute the command against stdout or `--out` (created mode 600).
pub fn execute(cmd: &FieldExportCmd, fallback_state_dir: Option<&Path>) -> Result<()> {
    if let Some(path) = &cmd.out {
        let f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("opening {}", path.display()))?;
        let mut w = BufWriter::new(f);
        run_field_export(cmd, fallback_state_dir, &mut w)?;
        w.flush().context("flushing export")?;
    } else {
        let stdout = std::io::stdout();
        let mut w = BufWriter::new(stdout.lock());
        run_field_export(cmd, fallback_state_dir, &mut w)?;
        w.flush().context("flushing export")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmpdir(tag: &str) -> PathBuf {
        let n = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let d =
            std::env::temp_dir().join(format!("gorca-field-test-{tag}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&d).expect("tmpdir");
        d
    }

    fn fixture_with_canaries(dir: &Path) -> PathBuf {
        let p = dir.join("fixture.json");
        let j = r#"{
          "scope": "doc:4",
          "revision": 9,
          "meta": {"app": "firefox.desktop", "toolkit": "gecko", "app_sensitive": false},
          "nodes": [
            {"id": 1, "parent": null, "role": 21, "name": "Page"},
            {"id": 2, "parent": 1, "role": 49, "name": "Hello", "text": "hello-canary"},
            {"id": 3, "parent": 1, "role": 39, "name": "Formula"},
            {"id": 4, "parent": 1, "role": 70, "name": "password-canary", "text": "hunter2-canary", "secret": true}
          ],
          "relations": []
        }"#;
        std::fs::write(&p, j).expect("fixture");
        p
    }

    #[test]
    fn field_export_fixture_is_deterministic_text_free_and_bounded() {
        let dir = tmpdir("det");
        let fixture = fixture_with_canaries(&dir);
        let cmd = FieldExportCmd {
            scope: None,
            format: "jsonl".to_owned(),
            out: None,
            fixture: Some(fixture.clone()),
            max_nodes: 50_000,
            state_dir: Some(dir.clone()),
        };
        let mut a = Vec::new();
        let mut b = Vec::new();
        run_field_export(&cmd, None, &mut a).expect("export a");
        run_field_export(&cmd, None, &mut b).expect("export b");
        assert_eq!(a, b, "same fixture is byte-equal");
        let text = String::from_utf8(a).expect("utf8");
        assert!(
            text.lines()
                .next()
                .expect("header")
                .starts_with("{\"kind\":\"field\"")
        );
        assert!(text.contains("\"schema\":\"gorca.field.v1\""));
        assert!(text.contains("\"channels\":\"speech+braille\""));
        assert!(text.contains("\"availability\":[1000,1000,0]"));
        assert!(text.lines().all(|l| l.starts_with("{\"kind\":")));
        for canary in [
            "password-canary",
            "hunter2-canary",
            "hello-canary",
            "Hello",
            "Formula",
        ] {
            assert!(!text.contains(canary), "leaked {canary}");
        }
        // The secret node is exported redacted, never with a name or text.
        assert!(text.contains("\"redacted\":true"));
        assert!(text.contains("\"status\":\"redacted\""));
        assert!(!text.contains("timestamp"));
        // Truncation is bounded and flagged in the header.
        let mut trunc = cmd.clone();
        trunc.max_nodes = 2;
        let mut t = Vec::new();
        run_field_export(&trunc, None, &mut t).expect("truncated export");
        let ts = String::from_utf8(t).expect("utf8");
        assert!(ts.contains("\"truncated\":true"));
        assert!(
            ts.lines()
                .filter(|l| l.starts_with("{\"kind\":\"node\""))
                .count()
                <= 2
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn field_export_out_file_is_mode_600_and_errors_are_explicit() {
        let dir = tmpdir("out");
        let fixture = fixture_with_canaries(&dir);
        let out = dir.join("field.jsonl");
        let cmd = FieldExportCmd {
            fixture: Some(fixture),
            out: Some(out.clone()),
            ..FieldExportCmd::default()
        };
        execute(&cmd, None).expect("execute");
        let mode = std::fs::metadata(&out).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let text = std::fs::read_to_string(&out).expect("read");
        assert!(!text.contains("hunter2-canary"));
        assert!(text.contains("\"kind\":\"field\""));

        // Live scope export is not attached to the short-lived CLI: fail closed.
        let mut live = cmd.clone();
        live.fixture = None;
        let err = run_field_export(&live, None, &mut Vec::new()).expect_err("no live source");
        assert!(err.to_string().contains("--fixture"), "{err}");
        let mut bad_fmt = cmd.clone();
        bad_fmt.format = "csv".to_owned();
        let err = run_field_export(&bad_fmt, None, &mut Vec::new()).expect_err("format");
        assert!(
            err.to_string().contains("unsupported export format"),
            "{err}"
        );
        // Scope mismatch and bad scope fail before writing.
        let mut mismatch = cmd.clone();
        mismatch.scope = Some("doc:99".to_owned());
        let err = run_field_export(&mismatch, None, &mut Vec::new()).expect_err("mismatch");
        assert!(err.to_string().contains("does not match"), "{err}");
        let mut bad_scope = cmd.clone();
        bad_scope.scope = Some("nonsense".to_owned());
        assert!(run_field_export(&bad_scope, None, &mut Vec::new()).is_err());
        // x5 sensitive fixture redacts every node in the field export too.
        let app_dir = dir.join("sens");
        std::fs::create_dir_all(&app_dir).expect("sens dir");
        let fixt = app_dir.join("fixture.json");
        std::fs::write(
            &fixt,
            r#"{
              "scope": "doc:4", "revision": 1,
              "meta": {"app": "vault.desktop", "toolkit": "gtk", "app_sensitive": true},
              "nodes": [{"id": 1, "parent": null, "role": 49, "name": "sensitive-canary", "text": "secret-canary"}],
              "relations": []
            }"#,
        )
        .expect("fixture");
        let sens = FieldExportCmd {
            fixture: Some(fixt),
            ..FieldExportCmd::default()
        };
        let mut out = Vec::new();
        run_field_export(&sens, None, &mut out).expect("sensitive export");
        let s = String::from_utf8(out).expect("utf8");
        assert!(!s.contains("sensitive-canary"));
        assert!(!s.contains("secret-canary"));
        assert!(s.contains("\"redacted\":true"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn field_export_args_parse_and_reject_bad_values() {
        let c = parse_debug_args([
            "--scope".to_owned(),
            "doc:4".to_owned(),
            "--format=jsonl".to_owned(),
            "--out=/tmp/f.jsonl".to_owned(),
            "--fixture".to_owned(),
            "/tmp/fixture.json".to_owned(),
            "--max-nodes=12".to_owned(),
            "--state-dir=/tmp/state".to_owned(),
        ])
        .expect("parse");
        assert_eq!(c.scope.as_deref(), Some("doc:4"));
        assert_eq!(c.out, Some(PathBuf::from("/tmp/f.jsonl")));
        assert_eq!(c.fixture, Some(PathBuf::from("/tmp/fixture.json")));
        assert_eq!(c.max_nodes, 12);
        assert_eq!(c.state_dir, Some(PathBuf::from("/tmp/state")));
        assert!(parse_debug_args(["--max-nodes".to_owned(), "x".to_owned()]).is_err());
        assert!(parse_debug_args(["--unknown".to_owned()]).is_err());
        assert!(parse_debug_args(["--scope".to_owned()]).is_err());
    }
}
