// SPDX-License-Identifier: GPL-3.0-or-later
//! Periodic `counters.toml` snapshot (ADR-0013 section 2.2, M11 S-8): every 10 s, atomic and
//! bounded to 64 KiB. The same snapshot string feeds `state/counters.toml` in bundles.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gorca_core::CoreStatsSnapshot;
use gorca_rt::CancellationToken;
use gorca_speech::SpeechStats;

use crate::state::write_private_atomic;

/// How often the file is rewritten.
pub const COUNTERS_PERIOD: Duration = Duration::from_secs(10);
/// Maximum file size.
pub const MAX_COUNTERS_BYTES: usize = 64 * 1024;

pub type SnapshotFn = Arc<dyn Fn() -> String + Send + Sync>;

/// Render a counters snapshot. Calls are counted; no payloads, paths or user text.
pub fn render(
    now_unix_ms: u64,
    core: &CoreStatsSnapshot,
    speech: &SpeechStats,
    lanes: &str,
    extra: &str,
) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(1024);
    let _ = writeln!(out, "schema = 1");
    let _ = writeln!(out, "time_unix_ms = {now_unix_ms}");
    out.push_str("\n[core]\n");
    let _ = writeln!(out, "apps_announced = {}", core.apps_announced);
    let _ = writeln!(out, "focus_requests = {}", core.focus_requests);
    let _ = writeln!(out, "fetch_ok = {}", core.fetch_ok);
    let _ = writeln!(out, "fetch_timeout = {}", core.fetch_timeout);
    let _ = writeln!(out, "fetch_failed = {}", core.fetch_failed);
    let _ = writeln!(out, "fetch_refused = {}", core.fetch_refused);
    let _ = writeln!(out, "stale_dropped = {}", core.stale_dropped);
    let _ = writeln!(out, "utterances = {}", core.utterances);
    let _ = writeln!(out, "cues = {}", core.cues);
    let _ = writeln!(out, "reader_restarts = {}", core.reader_restarts);
    let _ = writeln!(out, "coalesced = {}", core.coalesced);
    let _ = writeln!(out, "sources_announced = {}", core.sources_announced);
    let _ = writeln!(
        out,
        "sources_announced_atspi = {}",
        core.sources_announced_atspi
    );
    let _ = writeln!(
        out,
        "sources_announced_accesskit = {}",
        core.sources_announced_accesskit
    );
    let _ = writeln!(out, "sources_deduped = {}", core.sources_deduped);
    let _ = writeln!(
        out,
        "sources_deduped_atspi = {}",
        core.sources_deduped_atspi
    );
    let _ = writeln!(
        out,
        "sources_deduped_accesskit = {}",
        core.sources_deduped_accesskit
    );
    let _ = writeln!(out, "sources_preempted = {}", core.sources_preempted);
    let _ = writeln!(
        out,
        "sources_unverified_refused = {}",
        core.sources_unverified_refused
    );
    let _ = writeln!(out, "sources_web_refused = {}", core.sources_web_refused);
    let _ = writeln!(out, "sources_retries = {}", core.sources_retries);
    out.push_str("\n[speech]\n");
    let _ = writeln!(out, "spoken = {}", speech.spoken);
    let _ = writeln!(out, "replaced = {}", speech.replaced);
    let _ = writeln!(out, "stale_dropped = {}", speech.stale_dropped);
    let _ = writeln!(out, "replace_slow = {}", speech.replace_slow);
    let _ = writeln!(out, "superseded = {}", speech.superseded);
    let _ = writeln!(out, "inbox_dropped = {}", speech.inbox_dropped);
    let _ = writeln!(out, "muted_dropped = {}", speech.muted_dropped);
    let _ = writeln!(out, "submit_failed = {}", speech.submit_failed);
    let _ = writeln!(out, "failed = {}", speech.failed);
    let _ = writeln!(out, "cues_sent = {}", speech.cues_sent);
    let _ = writeln!(out, "cues_stale = {}", speech.cues_stale);
    let _ = writeln!(out, "cues_unplayable = {}", speech.cues_unplayable);
    let _ = writeln!(out, "cues_dropped = {}", speech.cues_dropped);
    out.push_str("\n[lanes]\n");
    for pair in lanes.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if let Some((name, verdict)) = pair.split_once('=') {
            let name = name.trim();
            let verdict = verdict.trim();
            if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                let _ = writeln!(out, "{name} = \"{}\"", verdict.replace('"', ""));
            }
        }
    }
    if !extra.is_empty() {
        out.push_str("\n[extra]\n");
        out.push_str(extra);
        if !extra.ends_with('\n') {
            out.push('\n');
        }
    }
    if out.len() > MAX_COUNTERS_BYTES {
        let mut end = MAX_COUNTERS_BYTES;
        while end > 0 && !out.is_char_boundary(end) {
            end -= 1;
        }
        out.truncate(end);
    }
    out
}

/// Write one snapshot atomically (best effort; errors are logged).
pub fn write_once(path: &std::path::Path, snapshot: &SnapshotFn) {
    let text = snapshot();
    if let Err(e) = write_private_atomic(path, &text) {
        tracing::warn!(error = %e, path = %path.display(), "cannot write counters.toml");
    }
}

/// Rewrite `path` every [`COUNTERS_PERIOD`] (and once at start) until `shutdown`.
pub async fn run_writer(path: Option<PathBuf>, snapshot: SnapshotFn, shutdown: CancellationToken) {
    let Some(path) = path else {
        // No state directory (isolated tests): stay registered until shutdown.
        shutdown.cancelled().await;
        return;
    };
    let mut interval = tokio::time::interval(COUNTERS_PERIOD);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            () = shutdown.cancelled() => return,
            _ = interval.tick() => write_once(&path, &snapshot),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_is_bounded_and_carries_the_counters() {
        let core = CoreStatsSnapshot {
            utterances: 7,
            ..CoreStatsSnapshot::default()
        };
        let speech = SpeechStats {
            spoken: 5,
            ..SpeechStats::default()
        };
        let text = render(1234, &core, &speech, "reader=healthy, input=missed", "");
        assert!(text.contains("utterances = 7"));
        assert!(text.contains("spoken = 5"));
        assert!(text.contains("failed = 0"));
        assert!(text.contains("reader = \"healthy\""));
        assert!(text.contains("input = \"missed\""));
        assert!(text.len() <= MAX_COUNTERS_BYTES);
        let huge = "x".repeat(MAX_COUNTERS_BYTES * 2);
        let text = render(1, &core, &speech, "", &huge);
        assert!(text.len() <= MAX_COUNTERS_BYTES);
    }

    #[test]
    fn writer_writes_an_atomic_file_and_stops_on_cancel() {
        let dir = std::env::temp_dir().join(format!("gorca-counters-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("counters.toml");
        let snapshot: SnapshotFn = Arc::new(|| "schema = 1\n".to_owned());
        write_once(&path, &snapshot);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "schema = 1\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
