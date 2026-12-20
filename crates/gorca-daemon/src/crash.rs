// SPDX-License-Identifier: GPL-3.0-or-later
//! Crash capture and local, redacted crash reports (ADR-0013 section 2.4).
//!
//! The panic hook is capture-only: it stores a bounded description in a global slot and performs
//! no file I/O, so a contained panic (extension host, config compile) never creates a report.
//! Fatal paths call [`write_report`], which writes `crash/report-<UTC>-<pid>.toml`, rotates to
//! the newest [`KEEP_REPORTS`], and never fails the caller.

use std::io::Write as _;
use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, Once};
use std::time::{SystemTime, UNIX_EPOCH};

use gorca_rt::EVENTS;

/// Reports kept in `crash/`.
pub const KEEP_REPORTS: usize = 10;
/// Maximum report size (bytes).
pub const MAX_REPORT_BYTES: usize = 64 * 1024;
/// Maximum panic payload bytes kept by the hook.
pub const MAX_MESSAGE_BYTES: usize = 512;
/// Maximum backtrace bytes kept by the hook.
pub const MAX_BACKTRACE_BYTES: usize = 32 * 1024;
/// Maximum backtrace lines formatted into a report.
pub const MAX_BACKTRACE_LINES: usize = 128;

/// Kinds written by the fatal paths.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CrashKind {
    Panic,
    TaskPanic,
    ReaderLane,
    Stall,
    StartupFatal,
}

impl CrashKind {
    pub fn name(self) -> &'static str {
        match self {
            CrashKind::Panic => "panic",
            CrashKind::TaskPanic => "task-panic",
            CrashKind::ReaderLane => "reader-lane",
            CrashKind::Stall => "stall",
            CrashKind::StartupFatal => "startup-fatal",
        }
    }
}

/// A panic captured by the hook (bounded; no file I/O in the hook).
#[derive(Clone, Debug)]
pub struct CapturedPanic {
    pub at_unix_ms: u64,
    pub thread: String,
    pub location: String,
    pub message: String,
    pub backtrace: String,
    pub count: u64,
}

struct RawCapture {
    at_unix_ms: u64,
    thread: String,
    location: String,
    message: String,
    backtrace: std::backtrace::Backtrace,
    count: u64,
}

static CAPTURE: Mutex<Option<RawCapture>> = Mutex::new(None);
static COUNT: AtomicU64 = AtomicU64::new(0);
static INSTALLED: Once = Once::new();

fn build_previous_hook(_info: &PanicHookInfo<'_>) {}

fn truncate_utf8(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = s[..end].to_owned();
    out.push_str("...");
    out
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn format_backtrace(bt: &std::backtrace::Backtrace) -> String {
    let text = bt.to_string();
    let mut out = String::new();
    for (lines, line) in text.lines().enumerate() {
        if lines >= MAX_BACKTRACE_LINES {
            out.push_str("...\n");
            break;
        }
        let remaining = MAX_BACKTRACE_BYTES.saturating_sub(out.len());
        if remaining == 0 {
            break;
        }
        let piece = truncate_utf8(line, remaining.min(MAX_BACKTRACE_BYTES));
        out.push_str(&piece);
        out.push('\n');
        if out.len() >= MAX_BACKTRACE_BYTES {
            break;
        }
    }
    truncate_utf8(&out, MAX_BACKTRACE_BYTES)
}

/// Install the capture-only panic hook. Idempotent. Never call before argument handling is done
/// (`--version`, `--help`, `config`, `plugin`, `diag`, `safe-mode` do not install it).
pub fn install_panic_hook() {
    INSTALLED.call_once(|| {
        // The previous (default) hook is dropped: capture-only keeps a fatal panic quiet until
        // the fatal path writes the report and exits.
        let _ = build_previous_hook;
        let _ = std::panic::take_hook();
        std::panic::set_hook(Box::new(|info| {
            let payload = info.payload();
            let message = if let Some(s) = payload.downcast_ref::<&str>() {
                truncate_utf8(s, MAX_MESSAGE_BYTES)
            } else if let Some(s) = payload.downcast_ref::<String>() {
                truncate_utf8(s, MAX_MESSAGE_BYTES)
            } else {
                "<non-string panic payload>".to_owned()
            };
            let location = info.location().map_or_else(
                || "unknown".to_owned(),
                |l| format!("{}:{}:{}", l.file(), l.line(), l.column()),
            );
            let thread = std::thread::current()
                .name()
                .unwrap_or("unnamed")
                .to_owned();
            let count = COUNT.fetch_add(1, Ordering::Relaxed) + 1;
            let raw = RawCapture {
                at_unix_ms: now_unix_ms(),
                thread,
                location,
                message,
                backtrace: std::backtrace::Backtrace::force_capture(),
                count,
            };
            if let Ok(mut slot) = CAPTURE.try_lock() {
                *slot = Some(raw);
            }
        }));
    });
}

/// Take the captured panic out of the global slot (a fatal path consumes it).
pub fn take_captured() -> Option<CapturedPanic> {
    let raw = {
        let mut guard = CAPTURE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.take()
    };
    raw.map(|r| CapturedPanic {
        at_unix_ms: r.at_unix_ms,
        thread: r.thread,
        location: r.location,
        message: r.message,
        backtrace: format_backtrace(&r.backtrace),
        count: r.count,
    })
}

/// Extra context for a report (none of it may contain presentation text).
#[derive(Clone, Debug, Default)]
pub struct ReportContext<'a> {
    pub lane: Option<&'a str>,
    pub message: Option<&'a str>,
    pub stats: Option<&'a str>,
    pub verdicts: Option<&'a str>,
}

/// Snapshot of the event-kind ring as `code:name, ...`.
pub fn events_text() -> String {
    use std::fmt::Write as _;
    let snap = EVENTS.snapshot();
    let mut out = String::new();
    for (i, (code, name)) in snap.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        let _ = write!(out, "{code}:{name}");
    }
    out
}

fn toml_string(s: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn render(
    kind: CrashKind,
    ctx: &ReportContext<'_>,
    panic: Option<&CapturedPanic>,
    now_unix_secs: u64,
    pid: u32,
    boot_id: &str,
) -> String {
    use std::fmt::Write as _;
    let time_utc = gorca_diag::utc_timestamp(now_unix_secs);
    let rev = env!("GORCA_GIT_REV");
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    let thread = panic.map_or("", |p| p.thread.as_str());
    let location = panic.map_or("", |p| p.location.as_str());
    let message = ctx
        .message
        .or_else(|| panic.map(|p| p.message.as_str()))
        .unwrap_or("");
    let backtrace = panic.map_or("", |p| p.backtrace.as_str());
    let mut out = String::new();
    let _ = writeln!(out, "schema = 1");
    let _ = writeln!(out, "kind = {}", toml_string(kind.name()));
    let _ = writeln!(out, "gorca_rev = {}", toml_string(rev));
    let _ = writeln!(out, "build_profile = {}", toml_string(profile));
    let _ = writeln!(out, "time_utc = {}", toml_string(&time_utc));
    let _ = writeln!(out, "pid = {pid}");
    let _ = writeln!(out, "boot_id = {}", toml_string(boot_id));
    if let Some(lane) = ctx.lane {
        let _ = writeln!(out, "lane = {}", toml_string(lane));
    }
    let _ = writeln!(out, "thread = {}", toml_string(thread));
    let _ = writeln!(out, "location = {}", toml_string(location));
    let _ = writeln!(out, "message = {}", toml_string(message));
    if let Some(p) = panic {
        let _ = writeln!(out, "captured_unix_ms = {}", p.at_unix_ms);
        let _ = writeln!(out, "panic_count = {}", p.count);
    }
    let _ = writeln!(out, "backtrace = {}", toml_string(backtrace));
    let _ = writeln!(out, "stats = {}", toml_string(ctx.stats.unwrap_or("")));
    let _ = writeln!(out, "events = {}", toml_string(&events_text()));
    let _ = writeln!(
        out,
        "last_lane_verdicts = {}",
        toml_string(ctx.verdicts.unwrap_or(""))
    );
    out
}

fn boot_id() -> String {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

fn rotate(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut names: Vec<String> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let meta = e.metadata().ok()?;
            (meta.is_file()
                && name.starts_with("report-")
                && std::path::Path::new(&name)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("toml")))
            .then_some(name)
        })
        .collect();
    names.sort();
    if names.len() <= KEEP_REPORTS {
        return;
    }
    let remove = names.len() - KEEP_REPORTS;
    for name in names.into_iter().take(remove) {
        let _ = std::fs::remove_file(dir.join(name));
    }
}

/// Write a crash report; IO errors are logged and `None` is returned, never a panic.
pub fn write_report(
    state_dir: Option<&Path>,
    kind: CrashKind,
    ctx: &ReportContext<'_>,
) -> Option<PathBuf> {
    let dir = state_dir?.join("crash");
    if let Err(e) = std::fs::create_dir_all(&dir) {
        tracing::warn!(error = %e, path = %dir.display(), "cannot create crash directory");
        return None;
    }
    let now_ms = now_unix_ms();
    let now_secs = now_ms / 1000;
    let pid = std::process::id();
    let panic = take_captured();
    let mut text = render(kind, ctx, panic.as_ref(), now_secs, pid, &boot_id());
    if text.len() > MAX_REPORT_BYTES {
        text = truncate_utf8(&text, MAX_REPORT_BYTES);
    }
    let stamp = gorca_diag::now_utc_stamp_compact();
    let path = dir.join(format!("report-{stamp}-{pid}.toml"));
    let result = (|| -> std::io::Result<()> {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        if let Ok(d) = std::fs::File::open(&dir) {
            let _ = d.sync_all();
        }
        Ok(())
    })();
    if let Err(e) = result {
        tracing::warn!(error = %e, path = %path.display(), "cannot write crash report");
        return None;
    }
    rotate(&dir);
    Some(path)
}

/// Write a report for a panic that escaped the daemon's main future (outer `catch_unwind`).
pub fn report_main_panic(state_dir: Option<&Path>) -> Option<PathBuf> {
    let ctx = ReportContext {
        lane: Some("main"),
        message: None,
        stats: None,
        verdicts: None,
    };
    write_report(state_dir, CrashKind::Panic, &ctx)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gorca-crash-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn writes_a_private_bounded_report_and_rotates_to_ten() {
        use std::os::unix::fs::PermissionsExt as _;
        let d = dir("rotate");
        let sd = d.join("state");
        let crash = sd.join("crash");
        std::fs::create_dir_all(&crash).unwrap();
        // Eleven older reports; writing one new report must rotate to the newest ten.
        for i in 0..11 {
            std::fs::write(
                crash.join(format!("report-2026010{i:02}T000000Z-1.toml")),
                b"old",
            )
            .unwrap();
        }
        EVENTS.record(gorca_rt::EventKind::Focus);
        let ctx = ReportContext {
            lane: Some("reader"),
            message: Some("panic number 1"),
            stats: Some("utterances = 3"),
            verdicts: Some("reader=healthy"),
        };
        let p = write_report(Some(&sd), CrashKind::Stall, &ctx).expect("report");
        let mut specs: Vec<_> = std::fs::read_dir(&crash)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        specs.sort();
        assert_eq!(specs.len(), KEEP_REPORTS);
        assert!(p.exists());
        assert!(!crash.join("report-202601000T000000Z-1.toml").exists());
        let meta = std::fs::metadata(&p).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        assert!(usize::try_from(meta.len()).unwrap_or(usize::MAX) <= MAX_REPORT_BYTES);
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains("kind = \"stall\""));
        assert!(text.contains("lane = \"reader\""));
        assert!(text.contains("events = "));
        assert!(text.contains("focus"), "{text}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn long_payloads_are_truncated_to_the_bound() {
        let much = "x".repeat(MAX_BACKTRACE_BYTES * 2);
        let capture = CapturedPanic {
            at_unix_ms: 1,
            thread: "main".to_owned(),
            location: "a.rs:1:1".to_owned(),
            message: truncate_utf8(&"m".repeat(10_000), MAX_MESSAGE_BYTES),
            backtrace: truncate_utf8(&much, MAX_BACKTRACE_BYTES),
            count: 1,
        };
        let text = render(
            CrashKind::Panic,
            &ReportContext::default(),
            Some(&capture),
            0,
            1,
            "boot",
        );
        assert!(text.len() <= MAX_REPORT_BYTES);
        assert!(capture.message.len() <= MAX_MESSAGE_BYTES + 3);
        assert!(capture.backtrace.len() <= MAX_BACKTRACE_BYTES + 3);
    }

    #[test]
    fn no_state_dir_means_no_file_and_no_failure() {
        assert!(write_report(None, CrashKind::Panic, &ReportContext::default()).is_none());
    }
}
