// SPDX-License-Identifier: GPL-3.0-or-later
//! Control1 `Speech.OpenSpeechViewer` (ADR-0011 §2.6): up to four per-connection JSONL streams
//! over `socketpair` fds. Each viewer has a bounded queue; a slow viewer is closed (best effort
//! final `{"type":"closed","reason":"overflow"}`) and the speech lane only ever `try_send`s.
//! No bus signal ever carries speech text.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use gorca_core::viewer::ViewerGate;
use gorca_model::{Prio, UttId};
use gorca_rt::mpsc;
use gorca_speech::SpeechHandle;
use gorca_speech::tap::{SpeechTap, TapEvent};

use super::{ControlError, ControlError as E};
use zbus::zvariant::OwnedFd;

/// Most viewers open at once.
const MAX_VIEWERS: usize = 4;
/// Bounded per-viewer queue: events and bytes.
const VIEWER_EVENTS: usize = 256;
const VIEWER_BYTES: usize = 256 * 1024;
/// Largest JSON line; text beyond is cut at a scalar boundary with `"truncated":true`.
const LINE_MAX: usize = 8 * 1024;
/// The tap channel between the speech lane and the viewer fan-out.
const TAP_QUEUE: usize = 256;

struct Slot {
    id: u64,
    owner: Option<String>,
    tx: mpsc::Sender<Arc<[u8]>>,
    bytes: Arc<AtomicUsize>,
    overrun: Arc<AtomicBool>,
    closed: Arc<AtomicBool>,
}

#[derive(Default)]
struct Inner {
    viewers: Vec<Arc<Slot>>,
}

/// Manages the viewer fds, the tap attached to the speech lane and the fan-out.
pub struct ViewerManager {
    inner: Arc<Mutex<Inner>>,
    tap: SpeechTap,
    tap_rx: Mutex<Option<mpsc::Receiver<TapEvent>>>,
    fanout: AtomicBool,
    speech: Option<SpeechHandle>,
    next: AtomicU64,
}

impl std::fmt::Debug for ViewerManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ViewerManager")
            .field("viewers", &lock(&self.inner).viewers.len())
            .field("fanout", &self.fanout.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl ViewerManager {
    pub fn new(speech: Option<SpeechHandle>, gate: Arc<ViewerGate>) -> Self {
        let (tx, rx) = tokio::sync::mpsc::channel(TAP_QUEUE);
        let gate_fn = Arc::new(move |id: UttId| gate.is_private(id));
        Self {
            inner: Arc::new(Mutex::new(Inner::default())),
            tap: SpeechTap { tx, gate: gate_fn },
            tap_rx: Mutex::new(Some(rx)),
            fanout: AtomicBool::new(false),
            speech,
            next: AtomicU64::new(1),
        }
    }

    /// Open one viewer stream; returns the client end of the socketpair.
    pub fn open(&self, owner: Option<&str>) -> Result<OwnedFd, ControlError> {
        {
            let mut inner = lock(&self.inner);
            inner.viewers.retain(|v| !v.closed.load(Ordering::Acquire));
            if inner.viewers.len() >= MAX_VIEWERS {
                return Err(E::busy("four speech viewers are already open"));
            }
        }
        let (srv, cli) = rustix::net::socketpair(
            rustix::net::AddressFamily::UNIX,
            rustix::net::SocketType::STREAM,
            rustix::net::SocketFlags::CLOEXEC,
            None,
        )
        .map_err(|e| E::Failed(format!("socketpair: {e}")))?;
        let stream = std::os::unix::net::UnixStream::from(srv);
        stream
            .set_nonblocking(true)
            .map_err(|e| E::Failed(format!("viewer socket: {e}")))?;
        let stream = tokio::net::UnixStream::from_std(stream)
            .map_err(|e| E::Failed(format!("viewer socket: {e}")))?;
        let (tx, rx) = tokio::sync::mpsc::channel::<Arc<[u8]>>(VIEWER_EVENTS);
        let slot = Arc::new(Slot {
            id: self.next.fetch_add(1, Ordering::Relaxed),
            owner: owner.map(str::to_owned),
            tx: tx.clone(),
            bytes: Arc::new(AtomicUsize::new(0)),
            overrun: Arc::new(AtomicBool::new(false)),
            closed: Arc::new(AtomicBool::new(false)),
        });
        {
            let mut inner = lock(&self.inner);
            inner.viewers.push(Arc::clone(&slot));
        }
        self.start_fanout();
        if let Some(h) = &self.speech {
            h.set_tap(Some(self.tap.clone()));
        }
        let inner = Arc::clone(&self.inner);
        let speech = self.speech.clone();
        let id = slot.id;
        let bytes = Arc::clone(&slot.bytes);
        let overrun = Arc::clone(&slot.overrun);
        let closed = Arc::clone(&slot.closed);
        tokio::spawn(async move {
            writer(stream, rx, id, bytes, overrun, closed, inner, speech).await;
        });
        Ok(OwnedFd::from(cli))
    }

    fn start_fanout(&self) {
        if self.fanout.swap(true, Ordering::AcqRel) {
            return;
        }
        let Some(rx) = self
            .tap_rx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        else {
            return;
        };
        let inner = Arc::clone(&self.inner);
        tokio::spawn(async move { fanout(rx, inner).await });
    }

    /// Close every viewer whose bus owner is `name`.
    pub fn close_owner(&self, name: &str) {
        let mut inner = lock(&self.inner);
        inner.viewers.retain(|v| v.owner.as_deref() != Some(name));
        if inner.viewers.is_empty()
            && let Some(h) = &self.speech
        {
            h.set_tap(None);
        }
    }

    /// Close every viewer (daemon shutdown).
    pub fn close_all(&self) {
        let mut inner = lock(&self.inner);
        for v in inner.viewers.drain(..) {
            v.closed.store(true, Ordering::Release);
        }
        if let Some(h) = &self.speech {
            h.set_tap(None);
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[allow(clippy::too_many_arguments)]
async fn writer(
    mut stream: tokio::net::UnixStream,
    mut rx: mpsc::Receiver<Arc<[u8]>>,
    id: u64,
    bytes: Arc<AtomicUsize>,
    overrun: Arc<AtomicBool>,
    closed: Arc<AtomicBool>,
    inner: Arc<Mutex<Inner>>,
    speech: Option<SpeechHandle>,
) {
    use tokio::io::AsyncWriteExt as _;
    loop {
        if overrun.load(Ordering::Acquire) {
            break;
        }
        // Idle between utterances is normal: wait for the next line. Only a stalled socket
        // write or a full per-viewer queue closes the stream (see `fanout`).
        let Some(line) = rx.recv().await else {
            break;
        };
        if overrun.load(Ordering::Acquire) {
            break;
        }
        let written = tokio::time::timeout(
            std::time::Duration::from_millis(200),
            stream.write_all(&line),
        )
        .await;
        if !matches!(written, Ok(Ok(()))) {
            overrun.store(true, Ordering::Release);
            break;
        }
        let n = line.len();
        let cur = bytes.load(Ordering::Relaxed);
        bytes.store(cur.saturating_sub(n), Ordering::Relaxed);
    }
    if overrun.load(Ordering::Acquire) {
        let _ = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            stream.write_all(b"{\"type\":\"closed\",\"reason\":\"overflow\"}\n"),
        )
        .await;
    }
    let _ = stream.shutdown().await;
    closed.store(true, Ordering::Release);
    let mut g = lock(&inner);
    g.viewers.retain(|v| v.id != id);
    if g.viewers.is_empty()
        && let Some(h) = &speech
    {
        h.set_tap(None);
    }
}

async fn fanout(mut rx: mpsc::Receiver<TapEvent>, inner: Arc<Mutex<Inner>>) {
    while let Some(ev) = rx.recv().await {
        let line: Arc<[u8]> = Arc::from(event_line(&ev));
        let viewers: Vec<Arc<Slot>> = {
            let g = lock(&inner);
            g.viewers
                .iter()
                .filter(|v| !v.closed.load(Ordering::Acquire))
                .cloned()
                .collect()
        };
        let mut drop_ids: Vec<u64> = Vec::new();
        for v in &viewers {
            let cur = v.bytes.load(Ordering::Relaxed);
            if cur + line.len() > VIEWER_BYTES || v.tx.try_send(Arc::clone(&line)).is_err() {
                v.overrun.store(true, Ordering::Release);
                v.closed.store(true, Ordering::Release);
                drop_ids.push(v.id);
            } else {
                v.bytes.fetch_add(line.len(), Ordering::Relaxed);
            }
        }
        if !drop_ids.is_empty() {
            let mut g = lock(&inner);
            g.viewers.retain(|v| !drop_ids.contains(&v.id));
        }
    }
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn push_escaped(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
}

fn escaped(c: char) -> String {
    let mut s = String::new();
    push_escaped(&mut s, &c.to_string());
    s
}

fn prio_name(p: Prio) -> &'static str {
    match p {
        Prio::Interrupt => "interrupt",
        Prio::Notification => "notification",
        Prio::Message | Prio::Text | Prio::Progress => "queue",
    }
}

/// Format one tap event as one JSON line (≤ [`LINE_MAX`] bytes, truncated at a scalar boundary).
pub fn event_line(ev: &TapEvent) -> Vec<u8> {
    let t = unix_ms();
    let mut out = String::new();
    match ev {
        TapEvent::Speak {
            id,
            epoch,
            prio,
            lang,
            text,
        } => {
            use std::fmt::Write as _;
            let _ = write!(
                out,
                "{{\"v\":1,\"t\":{t},\"type\":\"speak\",\"id\":{},\"epoch\":{},\"prio\":\"{}\",\"lang\":\"",
                id.0,
                epoch.0,
                prio_name(*prio)
            );
            push_escaped(&mut out, lang.as_deref().unwrap_or(""));
            out.push_str("\",\"text\":\"");
            let prefix_len = out.len();
            let suffix = "\"}";
            let suffix_trunc = "\",\"truncated\":true}";
            let budget = LINE_MAX.saturating_sub(prefix_len + suffix_trunc.len() + 1);
            let mut used = 0usize;
            let mut cut = false;
            for c in text.chars() {
                let e = escaped(c);
                if used + e.len() > budget {
                    cut = true;
                    break;
                }
                used += e.len();
                out.push_str(&e);
            }
            if cut {
                out.push_str(suffix_trunc);
            } else {
                out.push_str(suffix);
            }
        }
        TapEvent::StopAll => {
            use std::fmt::Write as _;
            let _ = write!(
                out,
                "{{\"v\":1,\"t\":{t},\"type\":\"stop\",\"scope\":\"all\"}}"
            );
        }
        TapEvent::Cue { cue, audible } => {
            use std::fmt::Write as _;
            let _ = write!(
                out,
                "{{\"v\":1,\"t\":{t},\"type\":\"cue\",\"cue\":\"{}\",\"audible\":{audible}}}",
                cue.name()
            );
        }
    }
    out.push('\n');
    out.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_model::Epoch;

    fn speak(text: &str) -> TapEvent {
        TapEvent::Speak {
            id: UttId(4),
            epoch: Epoch(2),
            prio: Prio::Notification,
            lang: Some(Arc::from("ru")),
            text: Arc::from(text),
        }
    }

    #[test]
    fn speak_lines_are_json_and_short() {
        let line = event_line(&speak("hello \"x\""));
        let s = String::from_utf8(line).unwrap();
        assert!(s.ends_with("}\n"));
        assert!(s.contains("\"type\":\"speak\""));
        assert!(s.contains("\\\"x\\\""));
        assert!(s.contains("\"prio\":\"notification\""));
        let v: serde_json::Value = serde_json::from_str(s.trim_end()).unwrap();
        assert_eq!(v["id"], 4);
        assert_eq!(v["epoch"], 2);
        assert_eq!(v["lang"], "ru");
        assert_eq!(v["text"], "hello \"x\"");
    }

    #[test]
    fn long_text_is_truncated_on_a_scalar_boundary() {
        let long = "ё".repeat(5000);
        let line = event_line(&speak(&long));
        assert!(line.len() <= LINE_MAX, "len {}", line.len());
        let s = String::from_utf8(line).unwrap();
        let v: serde_json::Value = serde_json::from_str(s.trim_end()).unwrap();
        assert_eq!(v["truncated"], true);
        assert!(v["text"].as_str().unwrap().chars().all(|c| c == 'ё'));
    }

    #[test]
    fn stop_and_cue_lines_carry_no_text() {
        let stop = String::from_utf8(event_line(&TapEvent::StopAll)).unwrap();
        assert!(stop.contains("\"type\":\"stop\""));
        let cue = String::from_utf8(event_line(&TapEvent::Cue {
            cue: gorca_output_api::CueId::Indent(1),
            audible: true,
        }))
        .unwrap();
        assert!(cue.contains("\"type\":\"cue\""));
        assert!(cue.contains("\"audible\":true"));
    }

    fn client_stream(fd: zbus::zvariant::OwnedFd) -> tokio::net::UnixStream {
        let std_fd: std::os::fd::OwnedFd = fd.into();
        let stream = std::os::unix::net::UnixStream::from(std_fd);
        stream.set_nonblocking(true).unwrap();
        tokio::net::UnixStream::from_std(stream).unwrap()
    }

    async fn read_line(stream: &mut tokio::net::UnixStream) -> Option<String> {
        let mut buf = Vec::new();
        let n = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            tokio::io::AsyncReadExt::read_buf(stream, &mut buf),
        )
        .await
        .ok()?
        .ok()?;
        if n == 0 {
            return None;
        }
        Some(String::from_utf8_lossy(&buf).into_owned())
    }

    #[tokio::test]
    async fn gate_drops_private_ids_and_fans_out_speak_stop_cue() {
        let gate = Arc::new(ViewerGate::new());
        gate.mark(UttId(5));
        let mgr = ViewerManager::new(None, Arc::clone(&gate));
        let mut stream = client_stream(mgr.open(Some(":1.1")).unwrap());
        let secret = TapEvent::Speak {
            id: UttId(5),
            epoch: Epoch(1),
            prio: Prio::Text,
            lang: Some(Arc::from("en")),
            text: Arc::from("hunter2"),
        };
        if !(mgr.tap.gate)(UttId(5)) {
            mgr.tap.tx.try_send(secret).unwrap();
        }
        let normal = TapEvent::Speak {
            id: UttId(6),
            epoch: Epoch(1),
            prio: Prio::Text,
            lang: Some(Arc::from("en")),
            text: Arc::from("hello"),
        };
        if !(mgr.tap.gate)(UttId(6)) {
            mgr.tap.tx.try_send(normal).unwrap();
        }
        mgr.tap.tx.try_send(TapEvent::StopAll).unwrap();
        mgr.tap
            .tx
            .try_send(TapEvent::Cue {
                cue: gorca_output_api::CueId::Boundary,
                audible: true,
            })
            .unwrap();
        let mut all = String::new();
        while !all.contains("\"type\":\"cue\"") {
            let Some(part) = read_line(&mut stream).await else {
                break;
            };
            all.push_str(&part);
        }
        assert!(!all.contains("hunter2"), "{all}");
        assert!(!all.contains("\"id\":5"), "{all}");
        assert!(all.contains("hello"), "{all}");
        assert!(all.contains("\"type\":\"stop\""), "{all}");
        assert!(all.contains("\"type\":\"cue\""), "{all}");
        mgr.close_all();
    }

    #[tokio::test]
    async fn at_most_four_viewers_and_slow_overflow_closes_only_that_viewer() {
        let gate = Arc::new(ViewerGate::new());
        let mgr = ViewerManager::new(None, gate);
        let mut fds = Vec::new();
        for i in 0..4 {
            fds.push(mgr.open(Some(&format!(":1.{i}"))).unwrap());
        }
        assert!(matches!(mgr.open(Some(":1.9")), Err(E::Busy(_))));
        let mut slow = client_stream(fds.pop().unwrap());
        // The other three read normally.
        for fd in fds {
            let mut fast = client_stream(fd);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                while tokio::io::AsyncReadExt::read(&mut fast, &mut buf)
                    .await
                    .unwrap_or(0)
                    > 0
                {}
            });
        }
        // A viewer that never reads: enough large events overflow its bounded queue.
        let text = "x".repeat(1024);
        let sent = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            for i in 0..400u64 {
                let ev = TapEvent::Speak {
                    id: UttId(100 + i),
                    epoch: Epoch(1),
                    prio: Prio::Text,
                    lang: None,
                    text: Arc::from(text.as_str()),
                };
                loop {
                    match mgr.tap.tx.try_send(ev.clone()) {
                        Ok(()) => break,
                        Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                        }
                        Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => return,
                    }
                }
                if i % 8 == 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                }
            }
        })
        .await;
        assert!(sent.is_ok(), "sending the burst stalled");
        let mut got = String::new();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline {
            if let Some(part) = read_line(&mut slow).await {
                got.push_str(&part);
                if got.contains("overflow") {
                    break;
                }
            } else {
                break;
            }
        }
        assert!(
            got.contains("\"reason\":\"overflow\""),
            "got {} bytes: {:?}",
            got.len(),
            got.chars().rev().take(80).collect::<String>()
        );
        // The other viewers are still registered.
        let remaining = {
            let mut inner = lock(&mgr.inner);
            inner.viewers.retain(|v| !v.closed.load(Ordering::Acquire));
            inner.viewers.len()
        };
        assert!(remaining > 0, "fast viewers were closed too");
        mgr.close_all();
    }

    #[tokio::test]
    async fn idle_between_utterances_keeps_the_viewer_stream_open() {
        let gate = Arc::new(ViewerGate::new());
        let mgr = ViewerManager::new(None, gate);
        let mut stream = client_stream(mgr.open(Some(":1.1")).unwrap());
        mgr.tap.tx.try_send(speak("first")).unwrap();
        let mut first = String::new();
        while !first.contains("first") {
            match read_line(&mut stream).await {
                Some(part) if !part.is_empty() => first.push_str(&part),
                Some(_) => {}
                None => break,
            }
        }
        assert!(first.contains("first"), "{first:?}");
        // Longer than the old 200 ms idle timeout: silence is not an overflow.
        tokio::time::sleep(std::time::Duration::from_millis(350)).await;
        mgr.tap.tx.try_send(speak("second")).unwrap();
        let mut rest = String::new();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline && !rest.contains("second") {
            match read_line(&mut stream).await {
                Some(part) if !part.is_empty() => rest.push_str(&part),
                Some(_) => {}
                None => break,
            }
        }
        assert!(
            rest.contains("second"),
            "stream closed while idle: {rest:?}"
        );
        assert!(
            !rest.contains("\"reason\":\"overflow\""),
            "idle stream reported overflow: {rest:?}"
        );
        mgr.close_all();
    }
}
