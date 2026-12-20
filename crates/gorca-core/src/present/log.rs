// SPDX-License-Identifier: GPL-3.0-or-later
//! The presentation log (B-1 PW-10): one JSON line per utterance that presents a node, and one per
//! refine or follow-up of it, so a harness can judge every presentation against the truth.
//!
//! Passive (the daemon opens it only for the bench flag `--bench-present-log=<path>`): compiled in
//! all builds, written by its own thread through a bounded channel, never
//! blocks the Reader (a full channel drops the record and counts it), and no behaviour depends on
//! it. The core holds no object paths: a [`NodeLabel`] supplied by the daemon (backed by the
//! connector's path table) turns a `NodeKey` into `(bus name, path)` on the writer thread.
//!
//! Line format (`CLOCK_MONOTONIC` nanoseconds, read by `gorca-bench-b1`'s verdict classifier):
//!
//! ```json
//! {"t_ns":1,"utt_id":7,"epoch":3,"app_bus":":1.42","path":"/org/a11y/atspi/accessible/9",
//!  "key":"1:4:00ff","source":"hit","role":"check_box","states":["checked"],"name":"Wi-Fi",
//!  "value":null,"may_refine":true,"refines":null}
//! ```
//!
//! The first line of a file is a header, `{"redaction_key":"<32 hex digits>"}`. Text of a sensitive
//! node (a password entry, see `gorca_model::redact`) is never written: its `name` and `value`
//! are `redacted(len=<chars>,h=<keyed hash>)` under that per-run key, so a harness can compare
//! them with a truth source that redacts with the same function. The file is created readable by
//! its owner only.
//!
//! `role` is the snake_case name of the core `Role`; `states` lists every state the connector
//! decoded by its AT-SPI name (`checked`, `enabled`, `sensitive`, `showing`, ...), sorted; `name`/`value` are those of the snapshot the utterance was
//! built from (for a follow-up: the corrected snapshot, not the spoken delta). `key` is the stable
//! join key `<connector>:<app serial>:<local id hex>`, present even when the path is unknown.

use std::fmt::Write as _;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use gorca_model::{NodeKey, NodeSnapshot, RedactKey, Value};

use super::log_states;

/// Records waiting for the writer thread.
const LOG_QUEUE: usize = 8_192;
/// How long dropping the log waits for the writer to drain.
const DRAIN_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// Where a presentation came from (the verdict classifier's `source`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PresentSource {
    /// Served from the mirror with every needed field present and fresh.
    Hit,
    /// Served from the mirror although fields were missing (not NAME or ROLE).
    Partial,
    /// Served from the mirror although fields were stale (not NAME or ROLE).
    Stale,
    /// Built from a fetch reply (the cold path, or a state change).
    MissReply,
    /// A correction that replaces an earlier utterance.
    Refine,
    /// A correction spoken after the earlier utterance was too far gone to replace.
    Followup,
    /// The change of a state or value of the node being presented (B-1 S1).
    StateChange,
}

impl PresentSource {
    pub fn as_str(self) -> &'static str {
        match self {
            PresentSource::Hit => "hit",
            PresentSource::Partial => "partial",
            PresentSource::Stale => "stale",
            PresentSource::MissReply => "miss_reply",
            PresentSource::Refine => "refine",
            PresentSource::Followup => "followup",
            PresentSource::StateChange => "s1",
        }
    }
}

/// Turns a key into `(bus name, object path)` for the log. Implemented by the daemon over the
/// connector's path table; the core never sees a path.
pub trait NodeLabel: Send + Sync + 'static {
    fn label(&self, key: NodeKey) -> Option<(String, String)>;
}

/// No paths: records carry the `key` only.
#[derive(Debug, Default)]
pub struct NoLabels;

impl NodeLabel for NoLabels {
    fn label(&self, _key: NodeKey) -> Option<(String, String)> {
        None
    }
}

/// Sink for the bounded in-memory presentation ring used by the diagnostics bundle
/// (ADR-0013 section 2.10). Implementations never block; the Reader hands it short text only.
pub trait PresentationSink: Send + Sync + std::fmt::Debug {
    fn record(&self, text: &str, secret: bool);
}

/// One presented node, captured on the Reader (cheap) and formatted on the writer thread.
#[derive(Debug)]
pub struct PresentRecord {
    pub t_ns: u64,
    pub utt_id: u64,
    pub epoch: u64,
    pub source: PresentSource,
    pub may_refine: bool,
    pub refines: Option<u64>,
    pub snap: Arc<NodeSnapshot>,
}

#[derive(Debug)]
pub struct PresentLog {
    tx: Option<SyncSender<PresentRecord>>,
    dropped: Arc<AtomicU64>,
    written: Arc<AtomicU64>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl PresentLog {
    /// Log to `out`, formatting on a dedicated thread. Fails only if the thread cannot start.
    pub fn new<W: Write + Send + 'static>(
        out: W,
        labels: Arc<dyn NodeLabel>,
    ) -> std::io::Result<Arc<Self>> {
        Self::with_key(out, labels, RedactKey::random())
    }

    /// [`PresentLog::new`] with the redaction key given (tests).
    pub fn with_key<W: Write + Send + 'static>(
        out: W,
        labels: Arc<dyn NodeLabel>,
        key: RedactKey,
    ) -> std::io::Result<Arc<Self>> {
        let (tx, rx) = sync_channel::<PresentRecord>(LOG_QUEUE);
        let written = Arc::new(AtomicU64::new(0));
        let w = Arc::clone(&written);
        let thread = std::thread::Builder::new()
            .name("present-log".to_owned())
            .spawn(move || {
                let mut out = std::io::BufWriter::new(out);
                let mut line = String::with_capacity(256);
                let header = format!("{{\"redaction_key\":\"{}\"}}\n", key.to_hex());
                if out.write_all(header.as_bytes()).is_err() || out.flush().is_err() {
                    return;
                }
                while let Ok(first) = rx.recv() {
                    let mut next = Some(first);
                    while let Some(rec) = next {
                        line.clear();
                        format_record(&mut line, &rec, labels.as_ref(), &key);
                        if out.write_all(line.as_bytes()).is_err() {
                            return;
                        }
                        w.fetch_add(1, Ordering::Relaxed);
                        next = rx.try_recv().ok();
                    }
                    if out.flush().is_err() {
                        return;
                    }
                }
                let _ = out.flush();
            })?;
        Ok(Arc::new(Self {
            tx: Some(tx),
            dropped: Arc::new(AtomicU64::new(0)),
            written,
            thread: Mutex::new(Some(thread)),
        }))
    }

    /// Log to the new file `path`, readable by its owner only (0600). The file is created
    /// exclusively, so a symbolic link or another special file at `path` is never followed or
    /// written; a regular file left by an earlier run is replaced.
    pub fn to_file(path: &Path, labels: Arc<dyn NodeLabel>) -> std::io::Result<Arc<Self>> {
        Self::new(create_private(path)?, labels)
    }

    /// Never blocks: a full queue drops the record and counts it.
    pub fn record(&self, rec: PresentRecord) {
        let Some(tx) = &self.tx else { return };
        match tx.try_send(rec) {
            Ok(()) => {}
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    pub fn written(&self) -> u64 {
        self.written.load(Ordering::Relaxed)
    }
}

impl Drop for PresentLog {
    /// Closes the queue and gives the writer thread a moment to drain it. A write that is stuck
    /// (a pipe nobody reads) must not hold up shutdown: the thread is then detached, and ends
    /// by itself when the write returns.
    #[allow(clippy::disallowed_methods)] // a bounded wait (2 s) in a Drop that never runs on a lane
    fn drop(&mut self) {
        drop(self.tx.take());
        let h = self
            .thread
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let Some(h) = h else { return };
        let deadline = std::time::Instant::now() + DRAIN_GRACE;
        while !h.is_finished() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        if h.is_finished() {
            let _ = h.join();
        } else {
            tracing::warn!("the presentation log writer is stuck; detaching it");
        }
    }
}

fn create_private(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let open = || {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
    };
    match open() {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let meta = std::fs::symlink_metadata(path)?;
            if !meta.file_type().is_file() {
                return Err(e);
            }
            std::fs::remove_file(path)?;
            open()
        }
        other => other,
    }
}

fn json_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn format_record(out: &mut String, r: &PresentRecord, labels: &dyn NodeLabel, key: &RedactKey) {
    let n = &*r.snap;
    let (bus, path) = labels.label(n.key()).unwrap_or_default();
    let _ = write!(
        out,
        "{{\"t_ns\":{},\"utt_id\":{},\"epoch\":{},\"app_bus\":",
        r.t_ns, r.utt_id, r.epoch
    );
    json_str(out, &bus);
    out.push_str(",\"path\":");
    json_str(out, &path);
    let _ = write!(
        out,
        ",\"key\":\"{}:{}:{:016x}\",\"source\":\"{}\",\"role\":\"{}\",\"states\":[",
        n.key().app.connector.0,
        n.key().app.serial,
        n.key().local.0,
        r.source.as_str(),
        n.role_log_name()
    );
    for (i, s) in log_states(n).iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "\"{s}\"");
    }
    let secret = n.is_sensitive();
    let text = |out: &mut String, t: &str| {
        if secret {
            json_str(out, &key.tag(t));
        } else {
            json_str(out, t);
        }
    };
    out.push_str("],\"name\":");
    match n.name().as_deref() {
        Some(name) if !name.is_empty() => text(out, name),
        Some(_) | None => out.push_str("null"),
    }
    out.push_str(",\"value\":");
    match &n.value() {
        // A number on a password field would still be its content.
        Some(Value::Range { current, .. }) if secret && current.is_finite() => {
            json_str(out, &key.tag(&current.to_string()));
        }
        Some(Value::Range { current, .. }) if current.is_finite() => {
            let _ = write!(out, "{current}");
        }
        Some(Value::Text(t)) if !t.is_empty() => text(out, t),
        Some(Value::Range { .. } | Value::Text(_)) | None => out.push_str("null"),
    }
    let _ = write!(out, ",\"may_refine\":{},\"refines\":", r.may_refine);
    match r.refines {
        Some(id) => {
            let _ = write!(out, "{id}");
        }
        None => out.push_str("null"),
    }
    out.push_str("}\n");
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use gorca_model::{AppId, ConnectorId, Freshness, LocalId, PropMask, Role, StateSet};
    use std::time::Instant;

    struct Open(Arc<(Mutex<bool>, std::sync::Condvar)>);
    impl Drop for Open {
        fn drop(&mut self) {
            let (m, cv) = &*self.0;
            *m.lock().unwrap_or_else(PoisonError::into_inner) = true;
            cv.notify_all();
        }
    }

    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);

    impl Write for Sink {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    struct Fixed;
    impl NodeLabel for Fixed {
        fn label(&self, k: NodeKey) -> Option<(String, String)> {
            (k.local.0 == 9).then(|| (":1.42".to_owned(), "/a/9".to_owned()))
        }
    }

    fn snap(local: u64, name: Option<&str>, value: Option<Value>) -> Arc<NodeSnapshot> {
        Arc::new(
            NodeSnapshot::new(
                NodeKey {
                    app: AppId {
                        connector: ConnectorId(1),
                        serial: 4,
                    },
                    local: LocalId(local),
                },
                Freshness::Fresh { at: Instant::now() },
            )
            .with_name(name.map(Arc::from))
            .with_value(value)
            .with_have(PropMask::PRESENT)
            .with_source(Role::CheckBox, StateSet::CHECKED | StateSet::FOCUSED),
        )
    }

    fn rec(s: Arc<NodeSnapshot>, source: PresentSource, refines: Option<u64>) -> PresentRecord {
        PresentRecord {
            t_ns: 123,
            utt_id: 7,
            epoch: 3,
            source,
            may_refine: true,
            refines,
            snap: s,
        }
    }

    #[test]
    fn a_record_is_one_json_line_with_the_documented_fields() {
        let sink = Sink::default();
        let log = PresentLog::new(sink.clone(), Arc::new(Fixed)).unwrap();
        log.record(rec(
            snap(9, Some("Wi\"Fi\n"), None),
            PresentSource::Hit,
            None,
        ));
        log.record(rec(
            snap(
                10,
                None,
                Some(Value::Range {
                    current: 4.5,
                    min: 0.0,
                    max: 9.0,
                }),
            ),
            PresentSource::Followup,
            Some(7),
        ));
        drop(log);
        let text = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        let lines: Vec<_> = text.lines().skip(1).collect();
        assert_eq!(lines.len(), 2);
        let a: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(a["t_ns"], 123);
        assert_eq!(a["utt_id"], 7);
        assert_eq!(a["epoch"], 3);
        assert_eq!(a["app_bus"], ":1.42");
        assert_eq!(a["path"], "/a/9");
        assert_eq!(a["key"], "1:4:0000000000000009");
        assert_eq!(a["source"], "hit");
        assert_eq!(a["role"], "check_box");
        assert_eq!(
            a["states"],
            serde_json::json!(["checked", "focused", "sensitive"])
        );
        assert_eq!(a["name"], "Wi\"Fi\n");
        assert!(a["value"].is_null());
        assert_eq!(a["may_refine"], true);
        assert!(a["refines"].is_null());
        let b: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(b["source"], "followup");
        assert_eq!(b["refines"], 7);
        assert_eq!(b["value"], 4.5);
        assert!(b["name"].is_null());
        assert_eq!(b["path"], "", "unknown path: the key is still there");
        assert_eq!(b["key"], "1:4:000000000000000a");
    }

    #[test]
    fn a_full_queue_drops_and_never_blocks() {
        struct Stuck(Arc<(Mutex<bool>, std::sync::Condvar)>);
        impl Write for Stuck {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                let (m, cv) = &*self.0;
                let mut open = m.lock().unwrap_or_else(PoisonError::into_inner);
                while !*open {
                    open = cv.wait(open).unwrap_or_else(PoisonError::into_inner);
                }
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        // Opens the gate however the test ends, so the writer thread can finish.
        let _open = Open(Arc::clone(&gate));
        let log = PresentLog::new(Stuck(Arc::clone(&gate)), Arc::new(NoLabels)).unwrap();
        let s = snap(1, Some("x"), None);
        let t0 = Instant::now();
        for _ in 0..(LOG_QUEUE + 2_000) {
            log.record(rec(Arc::clone(&s), PresentSource::Hit, None));
        }
        // The writer is stuck for good: a `record` that blocked on it would never return, so a
        // generous bound separates "never blocks" from "hangs" without measuring the host.
        assert!(t0.elapsed() < std::time::Duration::from_secs(30));
        assert!(log.dropped() > 0);
    }

    fn password(name: &str, text: &str) -> Arc<NodeSnapshot> {
        let mut s = (*snap(5, Some(name), Some(Value::Text(Arc::from(text))))).clone();
        s.set_test_role(Role::PasswordEntry);
        Arc::new(s)
    }

    /// A text entry by its native role whose source record or fused entry says password (an engine
    /// reporting a password over a text-box token): the log must redact it as well.
    #[test]
    fn a_password_by_record_or_entry_role_is_redacted_whatever_the_native_role() {
        use gorca_model::sem::SemRole;
        let key = RedactKey::from_bytes([4; 16]);
        for via_entry in [false, true] {
            let sink = Sink::default();
            let log = PresentLog::with_key(sink.clone(), Arc::new(NoLabels), key).unwrap();
            let mut s = (*snap(
                7,
                Some("Secret name hunter2"),
                Some(Value::Text(Arc::from("correct horse"))),
            ))
            .clone()
            .with_test_record();
            s.set_test_role(Role::TextEntry);
            if via_entry {
                let mut e = gorca_model::SemEntry::default();
                e.sem.role = SemRole::PasswordBox;
                s.sem_mut().entry = Some(Arc::new(e));
            } else {
                let mut r = (**s.sem().rec.as_ref().unwrap()).clone();
                r.sem.role = SemRole::PasswordBox;
                s.sem_mut().rec = Some(Arc::new(r));
            }
            log.record(rec(Arc::new(s), PresentSource::Hit, None));
            drop(log);
            let raw = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
            assert!(
                !raw.contains("hunter2") && !raw.contains("correct horse"),
                "via_entry {via_entry}: {raw}"
            );
        }
    }

    #[test]
    fn x5_forced_secret_snapshot_is_redacted_in_the_presentation_log() {
        let sink = Sink::default();
        let key = RedactKey::from_bytes([9; 16]);
        let log = PresentLog::with_key(sink.clone(), Arc::new(NoLabels), key).unwrap();
        let s = (*snap(
            8,
            Some("x5-name-canary"),
            Some(Value::Text(Arc::from("x5-value-canary"))),
        ))
        .clone()
        .force_secret();
        log.record(rec(Arc::new(s), PresentSource::Hit, None));
        drop(log);
        let raw = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        assert!(!raw.contains("x5-name-canary"), "{raw}");
        assert!(!raw.contains("x5-value-canary"), "{raw}");
        let line: serde_json::Value = serde_json::from_str(raw.lines().nth(1).unwrap()).unwrap();
        assert_eq!(line["name"], key.tag("x5-name-canary"));
        assert_eq!(line["value"], key.tag("x5-value-canary"));
    }

    #[test]
    fn password_text_is_never_written_only_its_length_and_a_keyed_hash() {
        let sink = Sink::default();
        let key = RedactKey::from_bytes([3; 16]);
        let log = PresentLog::with_key(sink.clone(), Arc::new(NoLabels), key).unwrap();
        log.record(rec(
            password("Pass phrase hunter2", "correct horse"),
            PresentSource::Hit,
            None,
        ));
        log.record(rec(snap(6, Some("Plain"), None), PresentSource::Hit, None));
        drop(log);
        let raw = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        assert!(
            !raw.contains("hunter2") && !raw.contains("correct horse"),
            "{raw}"
        );
        let lines: Vec<serde_json::Value> = raw
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines[0]["redaction_key"], key.to_hex());
        assert_eq!(lines[1]["role"], "password_entry");
        assert_eq!(lines[1]["name"], key.tag("Pass phrase hunter2"));
        assert_eq!(lines[1]["value"], key.tag("correct horse"));
        assert_eq!(
            lines[1]["value"],
            "redacted(len=13,h=".to_owned() + &key.tag("correct horse")[18..]
        );
        assert_eq!(
            lines[2]["name"], "Plain",
            "other nodes are logged as before"
        );
    }

    #[test]
    fn the_file_is_private_and_a_link_is_never_followed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("gorca-plog-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("present.jsonl");
        // A file left over from an earlier run, with loose permissions, is replaced by 0600.
        std::fs::write(&path, "old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
        let log = PresentLog::to_file(&path, Arc::new(NoLabels)).unwrap();
        log.record(rec(snap(1, Some("x"), None), PresentSource::Hit, None));
        drop(log);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(!std::fs::read_to_string(&path).unwrap().contains("old"));
        // A symlink at the path (to a file someone else would like us to write) is refused.
        let target = dir.join("victim");
        std::fs::write(&target, "keep").unwrap();
        let link = dir.join("link.jsonl");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(PresentLog::to_file(&link, Arc::new(NoLabels)).is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
