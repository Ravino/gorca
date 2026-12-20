// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded host probes for `versions.toml` and the journal excerpt.
//!
//! Every probe spawns a child with piped stdout and a deadline; on timeout the child is killed
//! and reaped, and the output is bounded to `max_bytes`. No probe opens a socket or touches the
//! live session.

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::Versions;

/// Timeout of each host version probe (ADR-0013 S-1: bounded to 500 ms).
pub const PROBE_TIMEOUT: Duration = Duration::from_millis(500);

/// Timeout of the `journalctl` excerpt (ADR-0013 section 2.10: 2 s, 1 MiB, 2000 lines).
pub const JOURNAL_TIMEOUT: Duration = Duration::from_secs(2);

/// Maximum bytes read from `journalctl`.
pub const JOURNAL_MAX_BYTES: usize = 1024 * 1024;

/// Result of a bounded child process.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ProbeOutput {
    /// Captured stdout (lossy UTF-8, truncated to the byte cap).
    pub output: String,
    /// True when the process exited with status 0 before the deadline.
    pub ok: bool,
    /// True when the deadline passed and the child was killed.
    pub timed_out: bool,
}

/// Run `program` with `args`, killing it at `timeout` and keeping at most `max_bytes` of stdout.
#[must_use]
#[allow(clippy::disallowed_methods)] // std-only crate: the bounded poll loop needs a short sleep.
pub fn probe(program: &str, args: &[&str], timeout: Duration, max_bytes: usize) -> ProbeOutput {
    let Ok(mut child) = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return ProbeOutput::default();
    };
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return ProbeOutput::default();
    };
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let reader = std::thread::spawn(move || {
        let mut kept = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match stdout.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if kept.len() < max_bytes {
                        let take = (max_bytes - kept.len()).min(n);
                        kept.extend_from_slice(&chunk[..take]);
                    }
                }
            }
        }
        let _ = tx.send(kept);
    });

    let start = Instant::now();
    let mut timed_out = false;
    let mut ok = false;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                ok = status.success();
                break;
            }
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    timed_out = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
    let _ = reader.join();
    let bytes = rx.try_recv().unwrap_or_default();
    let output = String::from_utf8_lossy(&bytes).trim().to_owned();
    ProbeOutput {
        output,
        ok: ok && !timed_out,
        timed_out,
    }
}

fn first_line(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("unknown");
    crate::redact::truncate_utf8(line.to_owned(), 256)
}

fn probe_line(program: &str, args: &[&str]) -> Option<String> {
    let out = probe(program, args, PROBE_TIMEOUT, 4096);
    (out.ok && !out.output.is_empty()).then(|| first_line(&out.output))
}

fn env_or(get: &dyn Fn(&str) -> Option<String>, key: &str, default: &str) -> String {
    get(key)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_owned())
}

fn kernel_version() -> String {
    if let Some(line) = probe_line("uname", &["-sr"]) {
        return line;
    }
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .ok()
        .map(|s| format!("Linux {}", s.trim()))
        .filter(|s| s != "Linux ")
        .unwrap_or_else(|| "unknown".to_owned())
}

fn mutter_version() -> Option<String> {
    probe_line("dpkg-query", &["-W", "-f=${Version}", "mutter-common"])
        .or_else(|| probe_line("mutter", &["--version"]))
        .or_else(|| probe_line("dpkg-query", &["-W", "-f=${Version}", "mutter-common-bin"]))
}

fn speech_server_version() -> Option<String> {
    probe_line("speech-dispatcher", &["--version"])
        .or_else(|| probe_line("dpkg-query", &["-W", "-f=${Version}", "speech-dispatcher"]))
}

/// Collect build and host versions. Environment-derived facts come only through `get` (the
/// daemon/CLI passes its environment getter); everything else is a bounded child probe.
#[must_use]
pub fn collect_versions(get: &dyn Fn(&str) -> Option<String>) -> Versions {
    let gorca_rev = option_env!("GORCA_DIAG_GIT_REV").unwrap_or("unknown");
    let rustc = option_env!("GORCA_DIAG_RUSTC").unwrap_or("unknown");
    Versions {
        gorca_version: env!("CARGO_PKG_VERSION").to_owned(),
        gorca_rev: gorca_rev.to_owned(),
        build_profile: if cfg!(debug_assertions) {
            "debug".to_owned()
        } else {
            "release".to_owned()
        },
        rustc: rustc.to_owned(),
        gnome_shell: probe_line("gnome-shell", &["--version"]).unwrap_or_else(|| "unknown".into()),
        mutter: mutter_version().unwrap_or_else(|| "unknown".to_owned()),
        atspi: probe_line("dpkg-query", &["-W", "-f=${Version}", "at-spi2-core"])
            .unwrap_or_else(|| "unknown".to_owned()),
        speech_backend: env_or(get, "GORCA_SPEECH_BACKEND", "ssip"),
        speech_server: speech_server_version().unwrap_or_else(|| "unknown".to_owned()),
        kernel: kernel_version(),
        session_type: env_or(get, "XDG_SESSION_TYPE", "unknown"),
        desktop: env_or(get, "XDG_CURRENT_DESKTOP", "unknown"),
    }
}

/// Fetch the last 2000 lines of the gorca user journal with a 2 s deadline and 1 MiB cap.
/// Returns the raw process output; redaction and line handling are the bundle's job.
#[must_use]
pub fn fetch_journal() -> ProbeOutput {
    probe(
        "journalctl",
        &[
            "--user",
            "-u",
            "gorca.service",
            "-o",
            "cat",
            "-n",
            "2000",
            "--no-pager",
        ],
        JOURNAL_TIMEOUT,
        JOURNAL_MAX_BYTES,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_captures_stdout() {
        let out = probe("echo", &["hello-probe"], Duration::from_secs(2), 1024);
        assert!(out.ok);
        assert!(!out.timed_out);
        assert_eq!(out.output, "hello-probe");
    }

    #[test]
    fn probe_kills_child_on_timeout() {
        let start = Instant::now();
        let out = probe("sleep", &["5"], Duration::from_millis(120), 1024);
        assert!(out.timed_out);
        assert!(!out.ok);
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn probe_truncates_output_to_cap() {
        let out = probe("echo", &["abcdefghij"], Duration::from_secs(2), 4);
        assert!(out.ok);
        assert_eq!(out.output, "abcd");
    }

    #[test]
    fn probe_missing_program_is_not_ok() {
        let out = probe(
            "gorca-no-such-program-xyz",
            &[],
            Duration::from_millis(50),
            16,
        );
        assert!(!out.ok);
        assert!(!out.timed_out);
        assert!(out.output.is_empty());
    }

    #[test]
    fn collect_versions_fills_build_and_env_fields() {
        let get = |k: &str| match k {
            "GORCA_SPEECH_BACKEND" => Some("ssip".to_owned()),
            "XDG_SESSION_TYPE" => Some("wayland".to_owned()),
            "XDG_CURRENT_DESKTOP" => Some("GNOME".to_owned()),
            _ => None,
        };
        let v = collect_versions(&get);
        assert_eq!(v.gorca_version, env!("CARGO_PKG_VERSION"));
        assert!(!v.gorca_rev.is_empty());
        assert!(!v.rustc.is_empty());
        assert_eq!(v.speech_backend, "ssip");
        assert_eq!(v.session_type, "wayland");
        assert_eq!(v.desktop, "GNOME");
        assert!(!v.kernel.is_empty());
    }
}
