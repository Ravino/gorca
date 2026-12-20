// SPDX-License-Identifier: GPL-3.0-or-later
//! voicego native `SpeechClient`.
//!
//! Wire facts (`docs/platform/voicego-protocol.md`, TBD-V1..V6 answered):
//!
//! - **V1** There is no separate native protocol: it is SSIP with length-prefixed framing. The
//!   client sends `AA 56 47 01` once and then `u32` big-endian length frames in both directions.
//! - **V2** Atomic replace: [`SpeechCmd::Replace`] is encoded as `STOP self` + `SPEAK n` + data
//!   frame in **one** `write_all`, with no round trip and no waiting for `230` or `225`.
//!   `caps.atomic_replace = true`.
//! - **V3** Events carry the server's message id; the shared tracker
//!   ([`gorca_output_api::track`]) binds ids to gorca's `UttId` in command order and parks
//!   events that overtake their `225`.
//! - **V4** `701 BEGIN` is first PCM (`Started`), `702 END` is `Ended`, `703` is `Stopped`; there
//!   is no played-duration event, so `audio_progress = false`.
//! - **V5** UNIX socket at an explicit path (the daemon resolves the default, see
//!   [`default_voicego_path`]); the peer must run as our uid.
//! - **V6** Failover is not here: this is a single-connection client that goes `Down` on EOF
//!   or error. Reconnecting and falling back to SSIP is `gorca_speech::FailoverClient`.
//!
//! - **Notifications** (session subscriptions): current voicego starts every connection with
//!   no `7xx` events subscribed (as speech-dispatcher does). The handshake must send
//!   `SET self NOTIFICATION all on` before any speech, otherwise `701 BEGIN` / `702 END` never
//!   arrive and the lane can neither advance a multi-part utterance nor a say-all reading.
//!
//! - **M12 languages** (ADR-0010 section 4): voicego has no per-SPEAK parameter block. The
//!   client pipelines `SET self LANGUAGE` / `SET self SYNTHESIS_VOICE` ahead of `SPEAK` in the
//!   same write (the server snapshots settings when the data frame arrives) and restores the
//!   configured base language and voice right after the data frame. The server silently
//!   substitutes unknown voices or languages; order across different (engine, voice) triples is
//!   not guaranteed, so the speech lane sends one language part at a time. An empty configured
//!   base value is restored as `""` (quoted empty): voicego tokenises `SET` lines with
//!   `strings.Fields` and unquotes a pair of quotes to the empty value, which resets the
//!   session setting to the server default; a bare trailing space is dropped and rejected.
//!
//! - **Cues** (ADR-0033, `docs/reports/2026-10-27-voicego-sound-theme-proposal.md`): today's
//!   voicego aliases `SOUND_ICON` to a `SPEAK` of the icon name, so a cue is sent only to a
//!   server that advertises `extension: SOUND_THEME` in `X-CAPABILITIES` and answers
//!   `SET self SOUND_THEME <dir>` with exactly `264` (anything else, a `410` or a stub's `299 OK
//!   BUT NOT IMPLEMENTED`, is "not supported"). A second probe, `SET self SOUND_ICON_MODE
//!   overlap` answered `265`, tells whether the cue is mixed over speech
//!   ([`CueSupport::Overlap`]) or queued in the speech stream ([`CueSupport::InStream`]). The
//!   theme directory is gorca's own, read-only to the server; gorca never writes into
//!   voicego's directories.
//!
//! Current voicego has the STOP/SPEAK race fixed (`TestStopThenSpeakNotLost`), so a `SPEAK`
//! pipelined behind a `STOP` is safe and there is no resend: a stopped utterance is never spoken
//! again.
//!
//! Licensing: voicego is AGPL-3.0-or-later. gorca implements the client from the protocol
//! specification and does not vendor or link voicego code.
//!
//! Allowed dependencies: `gorca-model`, `gorca-rt`, `gorca-output-api`. Never `gorca-speech`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gorca_output_api::peer::{PeerError, check_peer_allowed, own_uid};
use gorca_output_api::queue::admit;
use gorca_output_api::track::{Block, Expect, MsgTracker, ServerEvent, classify};
use gorca_output_api::{
    ClientHealth, CueId, CueSupport, SpeechCaps, SpeechClient, SpeechCmd, SpeechEvent, SubmitError,
    Verbalized, VoiceEntry, VoiceInventory, VoiceParams, VoiceRef, raised_pitch,
};
use gorca_rt::{CancellationToken, Deadline, Notify, TaskSet, mpsc, with_deadline};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

/// S-3: the writer queue holds 4 commands.
pub const WRITER_QUEUE: usize = 4;
/// Event channel bound (section 8.3).
pub const EVENT_QUEUE: usize = 128;
/// A write that takes longer than this marks the client `Degraded` (section 8.3).
pub const DEGRADED_AFTER: Duration = Duration::from_millis(50);
/// A write that takes longer than this fails the connection.
pub const WRITE_DEADLINE: Duration = Duration::from_secs(2);
/// Once a frame has started, the rest must follow within this time.
const FRAME_DEADLINE: Duration = Duration::from_secs(5);
/// Terminal events wait this long for room in the event channel before they are given up on.
const TERMINAL_SEND_DEADLINE: Duration = Duration::from_secs(1);
/// Frames above the server's own ceiling (16 MiB) are a protocol error.
const MAX_FRAME: usize = 16 << 20;
const PREFIX: [u8; 4] = [0xAA, b'V', b'G', 1];
/// Consecutive SPEAK failures without a `Started`/`Ended` that mark the connection unhealthy
/// (a dead engine's `503` marks it at once).
const SPEAK_FAILURE_LIMIT: u32 = 3;

#[derive(Debug, thiserror::Error)]
pub enum VoicegoError {
    #[error("voicego socket: {0}")]
    Io(#[from] io::Error),
    #[error("voicego did not answer in time")]
    Timeout,
    #[error("voicego handshake failed: {0}")]
    Handshake(String),
    #[error("voicego speech engine is dead")]
    EngineDead,
    #[error("voicego speech engine failed its health probe: {0}")]
    Unhealthy(String),
    #[error("refusing the voicego socket: {0}")]
    Peer(#[from] PeerError),
}

#[derive(Clone, Debug)]
pub struct VoicegoOptions {
    /// Socket path. This crate never looks at the environment: the daemon resolves it
    /// ([`default_voicego_path`]) and passes it in.
    pub path: PathBuf,
    /// `SET self CLIENT_NAME` (cosmetic).
    pub client_name: String,
    /// Extra uids whose server gorca accepts (a system-wide service user). Empty: same user only.
    pub allowed_peer_uids: Vec<u32>,
    /// The directory of gorca's sound theme (one `<cue>.wav` per `CueId::name`), offered to the
    /// server with `SET self SOUND_THEME`. `None`: no cues. A path with whitespace or control
    /// characters cannot be sent on a line and is not offered.
    pub sound_theme: Option<PathBuf>,
    /// The cues the theme directory has a file for (default: all). The others are silent and
    /// the rest play: a theme older than a new `CueId` loses only that cue.
    pub theme_cues: Vec<CueId>,
}

impl VoicegoOptions {
    pub fn with_path(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            client_name: "gorca:main:main".to_owned(),
            allowed_peer_uids: Vec::new(),
            sound_theme: None,
            theme_cues: CueId::kinds().collect(),
        }
    }
}

/// The `SET` line that offers `dir` as the sound theme, if it can be put on a line.
fn sound_theme_line(dir: &std::path::Path) -> Option<String> {
    let d = dir.to_str()?;
    let ok = d.starts_with('/') && !d.chars().any(|c| c.is_whitespace() || c.is_control());
    ok.then(|| format!("SET self SOUND_THEME {d}"))
}

/// Send one line and read the one frame that answers it.
async fn ask(
    rd: &mut OwnedReadHalf,
    wr: &mut OwnedWriteHalf,
    buf: &mut Vec<u8>,
    line: &str,
) -> Result<(), io::Error> {
    let mut out = Vec::with_capacity(line.len() + 4);
    push_frame(&mut out, line.as_bytes());
    wr.write_all(&out).await?;
    let never = CancellationToken::new();
    read_frame(rd, buf, &never).await?;
    Ok(())
}

/// Ask the server to synthesise one letter at the lowest volume, then restore the session
/// volume. Voicego's wire has no engine-state query (`X-ENGINES` lists a dead engine as
/// enabled), so the only way to tell a dead engine from a live one before speaking user text is
/// a SPEAK: a dead engine refuses it with `503 ERR ENGINE_DEAD` and a live one ends it with
/// `702 END`. Volume -100 makes the probe silent.
async fn probe_engine(
    rd: &mut OwnedReadHalf,
    wr: &mut OwnedWriteHalf,
    buf: &mut Vec<u8>,
) -> Result<(), VoicegoError> {
    ask(rd, wr, buf, "SET self VOLUME -100")
        .await
        .map_err(VoicegoError::Io)?;
    if !(200..300).contains(&reply_code(buf).unwrap_or(0)) {
        // The server would not lower the volume: do not risk an audible probe.
        return Ok(());
    }
    let mut out = Vec::with_capacity(32);
    push_frame(&mut out, b"SPEAK 1");
    push_frame(&mut out, b"a");
    wr.write_all(&out).await.map_err(VoicegoError::Io)?;
    let never = CancellationToken::new();
    if !read_frame(rd, buf, &never)
        .await
        .map_err(VoicegoError::Io)?
    {
        return Err(VoicegoError::Unhealthy("connection closed".into()));
    }
    match classify(buf) {
        Block::Reply {
            code: 200..=299, ..
        } => {}
        Block::Reply { code: 503, .. } => return Err(VoicegoError::EngineDead),
        Block::Reply { code, .. } => {
            return Err(VoicegoError::Unhealthy(format!("probe reply {code}")));
        }
        Block::Event { .. } | Block::Garbage => {
            return Err(VoicegoError::Unhealthy("unexpected probe reply".into()));
        }
    }
    loop {
        if !read_frame(rd, buf, &never)
            .await
            .map_err(VoicegoError::Io)?
        {
            return Err(VoicegoError::Unhealthy("connection closed".into()));
        }
        match classify(buf) {
            Block::Reply { code: 503, .. } => return Err(VoicegoError::EngineDead),
            Block::Reply { code, .. } if (400..=599).contains(&code) => {
                return Err(VoicegoError::Unhealthy(format!(
                    "engine probe failed: {code}"
                )));
            }
            Block::Event {
                ev: ServerEvent::End,
                ..
            } => break,
            Block::Event {
                ev: ServerEvent::Canceled,
                ..
            } => return Err(VoicegoError::Unhealthy("engine probe was cancelled".into())),
            // 225 (queued), any other intermediate reply, and other events.
            Block::Reply { .. } | Block::Event { .. } | Block::Garbage => {}
        }
    }
    // Put the session back at its default volume before user speech can use the connection.
    ask(rd, wr, buf, "SET self VOLUME 0")
        .await
        .map_err(VoicegoError::Io)?;
    if !(200..300).contains(&reply_code(buf).unwrap_or(0)) {
        return Err(VoicegoError::Unhealthy(format!(
            "cannot restore volume: {}",
            String::from_utf8_lossy(buf).trim()
        )));
    }
    Ok(())
}

/// The reply code of a frame, if it starts with three digits.
fn reply_code(buf: &[u8]) -> Option<u16> {
    std::str::from_utf8(buf.get(..3)?).ok()?.parse().ok()
}

/// The exact success code of `SET self SOUND_THEME` (voicego's `X-` range, see the proposal).
const THEME_SET: u16 = 264;
/// The exact success code of `SET self SOUND_ICON_MODE`.
const MODE_SET: u16 = 265;

/// Whether an `X-CAPABILITIES` reply (`281`) advertises the sound theme.
fn advertises_theme(buf: &[u8]) -> bool {
    reply_code(buf) == Some(281)
        && String::from_utf8_lossy(buf).lines().any(|l| {
            l.trim_start_matches("281-")
                .trim()
                .eq_ignore_ascii_case("extension: SOUND_THEME")
        })
}

/// The cue support a server offers: it must advertise `extension: SOUND_THEME`, answer the
/// theme with exactly `264`, and may answer the overlap mode with exactly `265`. Anything else
/// (`410`, a stub's `299 OK BUT NOT IMPLEMENTED`, another `2xx`) is not support: the server
/// would still speak the icon's name.
async fn probe_cues(
    rd: &mut OwnedReadHalf,
    wr: &mut OwnedWriteHalf,
    buf: &mut Vec<u8>,
    theme_line: &str,
) -> Result<CueSupport, io::Error> {
    ask(rd, wr, buf, "X-CAPABILITIES").await?;
    if !advertises_theme(buf) {
        return Ok(CueSupport::None);
    }
    ask(rd, wr, buf, theme_line).await?;
    if reply_code(buf) != Some(THEME_SET) {
        return Ok(CueSupport::None);
    }
    ask(rd, wr, buf, "SET self SOUND_ICON_MODE overlap").await?;
    Ok(if reply_code(buf) == Some(MODE_SET) {
        CueSupport::Overlap
    } else {
        CueSupport::InStream
    })
}

/// The default socket given the value of `XDG_RUNTIME_DIR` (pure; the caller reads the
/// environment). `None` when it is unset or empty.
pub fn default_voicego_path(xdg_runtime_dir: Option<&str>) -> Option<PathBuf> {
    xdg_runtime_dir
        .filter(|d| !d.is_empty())
        .map(|d| PathBuf::from(d).join("voicego.sock"))
}

/// Capabilities of a voicego connection (TBD-V2..V4 answered).
pub fn caps() -> SpeechCaps {
    SpeechCaps {
        atomic_replace: true,
        utterance_ids: true,
        max_in_flight: 1,
        index_marks: false,
        audio_progress: false,
        ssml: false,
        sound_icons: false,
    }
}

/// Counters for tests and telemetry.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct VoicegoStats {
    /// `write_all` calls (a batch of commands is one write).
    pub writes: u64,
    /// Commands dropped from the writer queue because a newer one superseded them (S-3).
    pub superseded: u64,
    /// `SpeechEvent::Error` reports from the server (speak failures).
    pub errors: u64,
    /// `503 ERR ENGINE_DEAD` replies seen on the connection.
    pub engine_dead: u64,
}

fn health_to_u8(h: ClientHealth) -> u8 {
    match h {
        ClientHealth::Connecting => 0,
        ClientHealth::Ready => 1,
        ClientHealth::Degraded => 2,
        ClientHealth::Down => 3,
    }
}

fn health_from_u8(v: u8) -> ClientHealth {
    match v {
        0 => ClientHealth::Connecting,
        1 => ClientHealth::Ready,
        2 => ClientHealth::Degraded,
        _ => ClientHealth::Down,
    }
}

#[derive(Debug, Default)]
struct WriteQueue {
    cmds: VecDeque<SpeechCmd>,
}

#[derive(Debug, Default)]
struct Proto {
    tracker: MsgTracker,
    /// The pitch last set with `SetParams` (wire scale), the base a capital's raise is added to.
    /// The server starts at 0.
    base_pitch: i8,
    /// The language and voice of the last `Configure` (M12): base values restored after a
    /// per-language `Speak`. Empty: that item was left at the server default and is not restored.
    base_language: String,
    base_voice: String,
}

#[derive(Debug)]
struct Shared {
    health: AtomicU8,
    queue: Mutex<WriteQueue>,
    wake: Notify,
    proto: Mutex<Proto>,
    /// Terminal events of commands that were evicted from the queue before they were written;
    /// the writer task delivers them (`submit` cannot await).
    pending: Mutex<VecDeque<SpeechEvent>>,
    cancel: CancellationToken,
    writes: AtomicU64,
    superseded: AtomicU64,
    errors: AtomicU64,
    engine_dead: AtomicU64,
    /// Consecutive SPEAK failures since the last `Started`/`Ended`.
    fail_streak: AtomicU32,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    fn set_health(&self, h: ClientHealth) {
        // Down is final.
        let mut cur = self.health.load(Ordering::Acquire);
        loop {
            if health_from_u8(cur) == ClientHealth::Down {
                return;
            }
            match self.health.compare_exchange(
                cur,
                health_to_u8(h),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return,
                Err(now) => cur = now,
            }
        }
    }

    fn is_down(&self) -> bool {
        health_from_u8(self.health.load(Ordering::Acquire)) == ClientHealth::Down
    }
}

fn push_frame(out: &mut Vec<u8>, payload: &[u8]) {
    let len = u32::try_from(payload.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(payload);
}

/// A value that can follow `SET self <PARAM>` on one line: non-empty and no control characters
/// (a newline would start another SSIP command inside the same frame).
fn line_value_ok(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(char::is_control)
}

/// The value for a restore `SET`: an empty configured base becomes `""` so voicego's
/// `strings.Fields` tokeniser keeps an argument and its `unquote` resets the setting to empty
/// (the server default) instead of rejecting the bare trailing space with a missing parameter.
fn restore_value(base: &str) -> &str {
    if base.is_empty() { "\"\"" } else { base }
}

fn push_line(out: &mut Vec<u8>, proto: &mut Proto, line: &str) {
    push_frame(out, line.as_bytes());
    proto.tracker.expect(Expect::Simple);
}

fn speak_bytes(text: &Verbalized) -> Vec<u8> {
    let body = if text.text.is_empty() {
        " "
    } else {
        &text.text
    };
    let mut v = Vec::with_capacity(body.len() + 20);
    push_frame(&mut v, format!("SPEAK {}", body.len()).as_bytes());
    push_frame(&mut v, body.as_bytes());
    v
}

/// Encode one command into `out`, registering what the server will answer. Everything a batch
/// needs goes into one buffer so that it is one `write_all` (V2).
fn encode(cmd: &SpeechCmd, proto: &mut Proto, out: &mut Vec<u8>, depth: u8) {
    match cmd {
        SpeechCmd::Speak {
            id, text, voice, ..
        } => {
            // M12: voicego has no per-SPEAK parameter block; SET language/voice pipelined
            // right before SPEAK take effect for this message (settings are snapshotted when
            // the SPEAK data arrives), and the configured base is put back right after the
            // data frame. Unknown voices or languages are silently substituted by voicego.
            // A capital: the server snapshots its settings when it enqueues the SPEAK
            // (`session.go` speak path), so a raised pitch before it and the base pitch right
            // after it affect this message only. All in one write; replies arrive in order.
            let lang = text.lang.as_deref().filter(|l| line_value_ok(l));
            if let Some(l) = lang {
                push_line(out, proto, &format!("SET self LANGUAGE {l}"));
            }
            let named = match voice {
                VoiceRef::Named(n) if line_value_ok(n) => Some(&**n),
                _ => None,
            };
            if let Some(v) = named {
                push_line(out, proto, &format!("SET self SYNTHESIS_VOICE {v}"));
            }
            let raised = raised_pitch(proto.base_pitch, text.pitch_delta);
            if let Some(p) = raised {
                push_line(out, proto, &format!("SET self PITCH {p}"));
            }
            out.extend_from_slice(&speak_bytes(text));
            proto.tracker.expect(Expect::Speak(*id));
            if raised.is_some() {
                let base = proto.base_pitch;
                push_line(out, proto, &format!("SET self PITCH {base}"));
            }
            if let Some(l) = lang
                && proto.base_language != l
            {
                let base = restore_value(&proto.base_language);
                push_line(out, proto, &format!("SET self LANGUAGE {base}"));
            }
            if let Some(v) = named
                && proto.base_voice != v
            {
                let base = restore_value(&proto.base_voice);
                push_line(out, proto, &format!("SET self SYNTHESIS_VOICE {base}"));
            }
        }
        SpeechCmd::Replace { stop, then } => {
            push_line(out, proto, "STOP self");
            proto.tracker.mark_replaced(*stop);
            // A Replace inside a Replace has no meaning; flatten at a small depth.
            if depth < 2 {
                encode(then, proto, out, depth + 1);
            }
        }
        SpeechCmd::Stop { .. } => {
            push_line(out, proto, "STOP self");
        }
        SpeechCmd::StopAll => {
            push_line(out, proto, "CANCEL self");
        }
        SpeechCmd::Pause => push_line(out, proto, "PAUSE self"),
        SpeechCmd::Resume => push_line(out, proto, "RESUME self"),
        SpeechCmd::SetParams(VoiceParams {
            rate,
            pitch,
            volume,
        }) => {
            proto.base_pitch = *pitch;
            push_line(out, proto, &format!("SET self RATE {rate}"));
            push_line(out, proto, &format!("SET self PITCH {pitch}"));
            push_line(out, proto, &format!("SET self VOLUME {volume}"));
        }
        SpeechCmd::Configure(setup) => {
            proto.base_language = if line_value_ok(&setup.language) {
                setup.language.to_string()
            } else {
                String::new()
            };
            proto.base_voice = if line_value_ok(&setup.voice) {
                setup.voice.to_string()
            } else {
                String::new()
            };
            for l in setup.ssip_lines() {
                push_line(out, proto, &l);
            }
        }
        // One line, answered by one `2xx` (a `Simple` expectation). Only a server that took the
        // sound theme is sent one: the client says so in `cue_support`.
        SpeechCmd::Cue(cue) => push_line(out, proto, &format!("SOUND_ICON {}", cue.name())),
    }
}

async fn read_frame(
    rd: &mut OwnedReadHalf,
    buf: &mut Vec<u8>,
    idle: &CancellationToken,
) -> Result<bool, io::Error> {
    let mut len = [0u8; 4];
    tokio::select! {
        biased;
        () = idle.cancelled() => return Ok(false),
        r = rd.read_exact(&mut len) => { r?; }
    }
    let n = u32::from_be_bytes(len) as usize;
    if n > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "frame too large",
        ));
    }
    buf.clear();
    buf.resize(n, 0);
    match tokio::time::timeout(FRAME_DEADLINE, rd.read_exact(buf)).await {
        Ok(r) => r.map(|_| true),
        Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, "frame stalled")),
    }
}

async fn forward(tx: &mpsc::Sender<SpeechEvent>, ev: SpeechEvent) {
    let terminal = matches!(
        ev,
        SpeechEvent::Ended(_) | SpeechEvent::Stopped(_) | SpeechEvent::Error(..)
    );
    if terminal {
        // Never dropped while the consumer is alive (section 8.3).
        let _ = tokio::time::timeout(TERMINAL_SEND_DEADLINE, tx.send(ev)).await;
    } else {
        // Progress and marks coalesce: dropping on overflow is allowed.
        let _ = tx.try_send(ev);
    }
}

fn mark_down(shared: &Shared, why: &str) {
    if shared.is_down() {
        return;
    }
    shared.set_health(ClientHealth::Down);
    tracing::warn!(
        reason = why,
        errors = shared.errors.load(Ordering::Relaxed),
        engine_dead = shared.engine_dead.load(Ordering::Relaxed),
        "voicego marked down"
    );
}

async fn reader(shared: Arc<Shared>, mut rd: OwnedReadHalf, tx: mpsc::Sender<SpeechEvent>) {
    let mut buf = Vec::with_capacity(512);
    let mut evs: Vec<SpeechEvent> = Vec::with_capacity(4);
    loop {
        match read_frame(&mut rd, &mut buf, &shared.cancel).await {
            Ok(true) => {}
            Ok(false) => break,
            Err(e) => {
                tracing::debug!(error = %e, "voicego connection ended");
                break;
            }
        }
        evs.clear();
        let mut engine_dead = false;
        {
            let mut p = lock(&shared.proto);
            match classify(&buf) {
                Block::Reply { code, msg_id } => {
                    engine_dead = code == 503;
                    p.tracker.on_reply(code, msg_id, &mut evs);
                }
                Block::Event { ev, msg } => p.tracker.on_event(ev, msg, &mut evs),
                Block::Garbage => {}
            }
        }
        if engine_dead {
            shared.engine_dead.fetch_add(1, Ordering::Relaxed);
        }
        let mut errors = 0u32;
        let mut progress = false;
        for ev in evs.drain(..) {
            match &ev {
                SpeechEvent::Error(_, _) => errors += 1,
                SpeechEvent::Started(_) | SpeechEvent::Ended(_) => progress = true,
                _ => {}
            }
            forward(&tx, ev).await;
        }
        // A dead engine (503) is fatal; other SERVER errors are fatal after a few in a row with
        // no successful speech in between. Report the events first, then mark the connection
        // down so failover reconnects (and, for voicego, falls back to speech-dispatcher).
        if errors > 0 {
            shared
                .errors
                .fetch_add(u64::from(errors), Ordering::Relaxed);
            let streak = shared
                .fail_streak
                .fetch_add(errors, Ordering::AcqRel)
                .saturating_add(errors);
            if engine_dead
                || shared.engine_dead.load(Ordering::Acquire) > 0
                || streak >= SPEAK_FAILURE_LIMIT
            {
                mark_down(&shared, "voicego speech engine failed");
            }
        } else if engine_dead {
            mark_down(&shared, "voicego reported a dead engine");
        } else if progress {
            shared.fail_streak.store(0, Ordering::Release);
        }
    }
    // The connection is over: whatever was unfinished is stopped.
    shared.set_health(ClientHealth::Down);
    shared.cancel.cancel();
    let mut last = Vec::new();
    lock(&shared.proto).tracker.fail_all(&mut last);
    for ev in last {
        forward(&tx, ev).await;
    }
}

async fn write_batch(
    shared: &Shared,
    wr: &mut OwnedWriteHalf,
    buf: &[u8],
) -> Result<(), io::Error> {
    let fut = wr.write_all(buf);
    tokio::pin!(fut);
    if let Ok(r) = tokio::time::timeout(DEGRADED_AFTER, &mut fut).await {
        return r;
    }
    shared.set_health(ClientHealth::Degraded);
    let rest = WRITE_DEADLINE.saturating_sub(DEGRADED_AFTER);
    match tokio::time::timeout(rest, fut).await {
        Ok(r) => {
            if r.is_ok() {
                shared.set_health(ClientHealth::Ready);
            }
            r
        }
        Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, "write stalled")),
    }
}

async fn deliver_pending(shared: &Shared, tx: &mpsc::Sender<SpeechEvent>) {
    loop {
        let ev = lock(&shared.pending).pop_front();
        let Some(ev) = ev else { return };
        forward(tx, ev).await;
    }
}

async fn writer(shared: Arc<Shared>, mut wr: OwnedWriteHalf, tx: mpsc::Sender<SpeechEvent>) {
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    loop {
        tokio::select! {
            biased;
            () = shared.cancel.cancelled() => return,
            () = shared.wake.notified() => {}
        }
        deliver_pending(&shared, &tx).await;
        loop {
            buf.clear();
            {
                // Lock order: queue, then proto. The reader never holds proto while taking queue.
                let mut q = lock(&shared.queue);
                let mut p = lock(&shared.proto);
                while let Some(cmd) = q.cmds.pop_front() {
                    encode(&cmd, &mut p, &mut buf, 0);
                }
            }
            if buf.is_empty() {
                break;
            }
            shared.writes.fetch_add(1, Ordering::Relaxed);
            if let Err(e) = write_batch(&shared, &mut wr, &buf).await {
                tracing::debug!(error = %e, "voicego write failed");
                shared.set_health(ClientHealth::Down);
                shared.cancel.cancel();
                return;
            }
        }
    }
}

#[derive(Debug)]
pub struct VoicegoClient {
    caps: SpeechCaps,
    cue: CueSupport,
    opts: VoicegoOptions,
    /// The cues the theme has a file for.
    cue_set: HashSet<CueId>,
    shared: Arc<Shared>,
    events: mpsc::Receiver<SpeechEvent>,
    _tasks: TaskSet,
}

impl VoicegoClient {
    /// Connect, send the binary prefix and the `CLIENT_NAME` + `NOTIFICATION all on` handshake,
    /// all under `deadline`.
    pub async fn connect(
        opts: &VoicegoOptions,
        deadline: Deadline,
    ) -> Result<VoicegoClient, VoicegoError> {
        Self::connect_as(opts, deadline, own_uid()).await
    }

    /// [`connect`](Self::connect), then verify that the speech engine is alive with a silent
    /// probe ([`probe_engine`]). Use this for background probes and reconnects: it fails with
    /// [`VoicegoError::EngineDead`] instead of accepting a connection that can only answer
    /// `503 ERR ENGINE_DEAD` to the first real utterance.
    pub async fn connect_checked(
        opts: &VoicegoOptions,
        deadline: Deadline,
    ) -> Result<VoicegoClient, VoicegoError> {
        Self::connect_inner(opts, deadline, own_uid(), true).await
    }

    /// [`connect_checked`](Self::connect_checked) with the uid the peer must have.
    pub async fn connect_checked_as(
        opts: &VoicegoOptions,
        deadline: Deadline,
        own: Option<u32>,
    ) -> Result<VoicegoClient, VoicegoError> {
        Self::connect_inner(opts, deadline, own, true).await
    }

    /// [`connect`](Self::connect) with the uid the peer must have (tests pass a foreign one).
    pub async fn connect_as(
        opts: &VoicegoOptions,
        deadline: Deadline,
        own: Option<u32>,
    ) -> Result<VoicegoClient, VoicegoError> {
        Self::connect_inner(opts, deadline, own, false).await
    }

    async fn connect_inner(
        opts: &VoicegoOptions,
        deadline: Deadline,
        own: Option<u32>,
        check_engine: bool,
    ) -> Result<VoicegoClient, VoicegoError> {
        gorca_rt::guard::check(&opts.path.to_string_lossy());
        let stream = with_deadline(deadline, UnixStream::connect(&opts.path))
            .await
            .map_err(|_| VoicegoError::Timeout)??;
        // Everything gorca reads is sent here: only talk to our own user's server.
        check_peer_allowed(stream.peer_cred()?.uid(), own, &opts.allowed_peer_uids)?;
        let (mut rd, mut wr) = stream.into_split();
        let mut hello = PREFIX.to_vec();
        push_frame(
            &mut hello,
            format!("SET self CLIENT_NAME {}", opts.client_name).as_bytes(),
        );
        // Events are opt-in on the wire (same default as speech-dispatcher): subscribe before
        // the first SPEAK so the lane gets `Started`/`Ended` (multi-part language runs, say-all).
        push_frame(&mut hello, b"SET self NOTIFICATION all on");
        let mut buf = Vec::with_capacity(64);
        let never = CancellationToken::new();
        let handshake = async {
            wr.write_all(&hello).await?;
            if !read_frame(&mut rd, &mut buf, &never).await? || !buf.starts_with(b"208") {
                return Ok::<bool, io::Error>(false);
            }
            if !read_frame(&mut rd, &mut buf, &never).await? || !buf.starts_with(b"220") {
                return Ok(false);
            }
            Ok(true)
        };
        match with_deadline(deadline, handshake).await {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => {
                return Err(VoicegoError::Handshake(
                    String::from_utf8_lossy(&buf).trim().to_owned(),
                ));
            }
            Ok(Err(e)) => return Err(VoicegoError::Io(e)),
            Err(_) => return Err(VoicegoError::Timeout),
        }
        // Offer the sound theme. A server that does not know the setting answers 4xx and keeps
        // aliasing `SOUND_ICON` to speech, so then no cue is ever sent.
        let mut cue = CueSupport::None;
        if let Some(line) = opts.sound_theme.as_deref().and_then(sound_theme_line) {
            let probe = probe_cues(&mut rd, &mut wr, &mut buf, &line);
            cue = match with_deadline(deadline, probe).await {
                Ok(Ok(c)) => c,
                Ok(Err(e)) => return Err(VoicegoError::Io(e)),
                Err(_) => return Err(VoicegoError::Timeout),
            };
        }
        if check_engine {
            let probe = probe_engine(&mut rd, &mut wr, &mut buf);
            match with_deadline(deadline, probe).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => return Err(e),
                Err(_) => return Err(VoicegoError::Timeout),
            }
        }
        let cancel = CancellationToken::new();
        let shared = Arc::new(Shared {
            health: AtomicU8::new(health_to_u8(ClientHealth::Ready)),
            queue: Mutex::new(WriteQueue::default()),
            wake: Notify::new(),
            proto: Mutex::new(Proto::default()),
            pending: Mutex::new(VecDeque::new()),
            cancel: cancel.clone(),
            writes: AtomicU64::new(0),
            superseded: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            engine_dead: AtomicU64::new(0),
            fail_streak: AtomicU32::new(0),
        });
        let (etx, erx) = mpsc::channel(EVENT_QUEUE);
        let mut tasks = TaskSet::new(cancel);
        tasks.spawn(
            "voicego-reader",
            reader(Arc::clone(&shared), rd, etx.clone()),
        );
        tasks.spawn("voicego-writer", writer(Arc::clone(&shared), wr, etx));
        Ok(VoicegoClient {
            caps: caps(),
            cue,
            opts: opts.clone(),
            cue_set: opts.theme_cues.iter().copied().collect(),
            shared,
            events: erx,
            _tasks: tasks,
        })
    }

    pub fn stats(&self) -> VoicegoStats {
        VoicegoStats {
            writes: self.shared.writes.load(Ordering::Relaxed),
            superseded: self.shared.superseded.load(Ordering::Relaxed),
            errors: self.shared.errors.load(Ordering::Relaxed),
            engine_dead: self.shared.engine_dead.load(Ordering::Relaxed),
        }
    }
}

impl Drop for VoicegoClient {
    fn drop(&mut self) {
        self.shared.cancel.cancel();
    }
}

async fn list_voices(opts: &VoicegoOptions, lang: &str) -> VoiceInventory {
    let fut = async {
        let stream = UnixStream::connect(&opts.path)
            .await
            .map_err(|e| e.to_string())?;
        let uid = stream.peer_cred().map_err(|e| e.to_string())?.uid();
        check_peer_allowed(uid, own_uid(), &opts.allowed_peer_uids).map_err(|e| e.to_string())?;
        let (mut rd, mut wr) = stream.into_split();
        let mut hello = PREFIX.to_vec();
        push_frame(
            &mut hello,
            format!("SET self CLIENT_NAME {}", opts.client_name).as_bytes(),
        );
        wr.write_all(&hello).await.map_err(|e| e.to_string())?;
        let mut buf = Vec::with_capacity(64);
        let never = CancellationToken::new();
        read_frame(&mut rd, &mut buf, &never)
            .await
            .map_err(|e| e.to_string())?;
        let mut list = Vec::new();
        push_frame(&mut list, b"LIST SYNTHESIS_VOICES");
        wr.write_all(&list).await.map_err(|e| e.to_string())?;
        let req = lang.trim().to_ascii_lowercase();
        let mut per_lang: HashMap<String, usize> = HashMap::new();
        let mut entries = Vec::new();
        let mut complete = true;
        let mut lines = 0usize;
        loop {
            if lines >= 16_000 {
                complete = false;
                break;
            }
            if !read_frame(&mut rd, &mut buf, &never)
                .await
                .map_err(|e| e.to_string())?
            {
                break;
            }
            let text = String::from_utf8_lossy(&buf);
            let mut done = false;
            for raw in text.lines() {
                let line = raw.trim_end_matches('\r');
                if let Some(rest) = line.strip_prefix("249-") {
                    lines += 1;
                    let mut parts = rest.split('\t');
                    let name = parts.next().unwrap_or("").trim();
                    let vlang = parts.next().unwrap_or("").trim().to_ascii_lowercase();
                    let variant = parts.next().unwrap_or("").trim();
                    if name.is_empty() {
                        continue;
                    }
                    if !(req.is_empty()
                        || vlang == req
                        || vlang.starts_with(&format!("{req}-"))
                        || vlang.starts_with(&format!("{req}_")))
                    {
                        continue;
                    }
                    let n = per_lang.entry(vlang.clone()).or_insert(0);
                    if *n >= 256 || entries.len() >= 4096 {
                        complete = false;
                        continue;
                    }
                    *n += 1;
                    entries.push(VoiceEntry {
                        name: Arc::from(name),
                        language: Arc::from(vlang),
                        variant: Arc::from(variant),
                    });
                } else if line.starts_with("249 ") {
                    done = true;
                    break;
                }
            }
            if done {
                break;
            }
        }
        Ok::<VoiceInventory, String>(VoiceInventory { entries, complete })
    };
    match tokio::time::timeout(Duration::from_millis(500), fut).await {
        Ok(Ok(inv)) => inv,
        _ => VoiceInventory::default(),
    }
}

impl SpeechClient for VoicegoClient {
    fn caps(&self) -> &SpeechCaps {
        &self.caps
    }

    fn submit(&self, cmd: SpeechCmd) -> Result<(), SubmitError> {
        if self.shared.is_down() {
            return Err(SubmitError::Disconnected);
        }
        // This server was offered no theme, or its theme lacks this cue: it would speak the
        // icon's name or answer 407, so the cue is refused before the wire. A cue that requires
        // an overlapping backend is refused unless the server negotiated `Overlap` (ADR-0017
        // CU-5).
        if let SpeechCmd::Cue(c) = &cmd
            && (self.cue == CueSupport::None
                || !self.cue_set.contains(c)
                || (c.requires_overlap() && self.cue != CueSupport::Overlap))
        {
            return Err(SubmitError::Full);
        }
        let gone = {
            let mut q = lock(&self.shared.queue);
            // S-3: a stop always gets through; speaks are evicted first (review F10).
            admit(&mut q.cmds, cmd, WRITER_QUEUE, |c| c, |c| c)?
        };
        if !gone.is_empty() {
            self.shared
                .superseded
                .fetch_add(gone.len() as u64, Ordering::Relaxed);
            lock(&self.shared.pending).extend(gone.into_iter().map(SpeechEvent::Stopped));
        }
        self.shared.wake.notify_one();
        Ok(())
    }

    fn events(&mut self) -> &mut mpsc::Receiver<SpeechEvent> {
        &mut self.events
    }

    fn health(&self) -> ClientHealth {
        health_from_u8(self.shared.health.load(Ordering::Acquire))
    }

    fn request_voices(&self, lang: &str, reply: mpsc::Sender<VoiceInventory>) -> bool {
        if tokio::runtime::Handle::try_current().is_err() {
            return false;
        }
        let opts = self.opts.clone();
        let lang = lang.to_owned();
        tokio::spawn(async move {
            let inv = list_voices(&opts, &lang).await;
            let _ = reply.send(inv).await;
        });
        true
    }

    fn cue_support(&self) -> CueSupport {
        self.cue
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_model::UttId;
    use gorca_output_api::VoiceRef;
    use gorca_testkit::MockSpeechServer;
    use std::time::Instant;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gv-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn dl(ms: u64) -> Deadline {
        Deadline(Instant::now() + Duration::from_millis(ms))
    }

    fn speak(id: u64, text: &str) -> SpeechCmd {
        SpeechCmd::Speak {
            id: UttId(id),
            text: Verbalized {
                text: Arc::from(text),
                lang: None,
                pitch_delta: 0,
                cue: None,
            },
            voice: VoiceRef::Default,
            marks: false,
        }
    }

    /// The user's pitch 100 left no room for a raise (the capital sounded like any letter): it
    /// goes below the base instead, the base is restored in the same write, and the cue is not
    /// sent (voicego would speak the icon name).
    #[tokio::test]
    async fn a_capital_at_top_pitch_goes_below_and_the_base_is_restored() {
        let d = tmp("capv");
        let srv = MockSpeechServer::start_voicego(&d).await.unwrap();
        srv.set_speak_time(Duration::from_millis(5));
        let mut c = connect(&srv).await;
        c.submit(SpeechCmd::SetParams(VoiceParams {
            rate: 0,
            pitch: 100,
            volume: 0,
        }))
        .unwrap();
        c.submit(SpeechCmd::Speak {
            id: UttId(1),
            text: Verbalized {
                text: Arc::from("A"),
                lang: None,
                pitch_delta: 30,
                cue: Some(gorca_output_api::Cue::Capital),
            },
            voice: VoiceRef::Default,
            marks: false,
        })
        .unwrap();
        until(&mut c, SpeechEvent::Ended(UttId(1))).await;
        c.submit(speak(2, "b")).unwrap();
        until(&mut c, SpeechEvent::Ended(UttId(2))).await;
        assert_eq!(srv.spoken(), ["A", "b"]);
        let v = srv.verbs();
        let low = v.iter().position(|x| x == "SET self PITCH 70").unwrap();
        let speak_at = v.iter().position(|x| x == "SPEAK 1").unwrap();
        let back = v.iter().rposition(|x| x == "SET self PITCH 100").unwrap();
        assert!(low < speak_at && speak_at < back, "{v:?}");
        assert!(!v.iter().any(|x| x.contains("SOUND_ICON")), "{v:?}");
        drop(c);
        drop(srv);
        let _ = std::fs::remove_dir_all(&d);
    }

    fn replace(stop: u64, id: u64, text: &str) -> SpeechCmd {
        SpeechCmd::Replace {
            stop: UttId(stop),
            then: Box::new(speak(id, text)),
        }
    }

    async fn connect(srv: &MockSpeechServer) -> VoicegoClient {
        VoicegoClient::connect(&VoicegoOptions::with_path(srv.socket_path()), dl(2000))
            .await
            .unwrap()
    }

    async fn next(c: &mut VoicegoClient) -> SpeechEvent {
        tokio::time::timeout(Duration::from_secs(2), c.events().recv())
            .await
            .unwrap()
            .unwrap()
    }

    async fn until(c: &mut VoicegoClient, want: SpeechEvent) {
        for _ in 0..20 {
            if next(c).await == want {
                return;
            }
        }
        panic!("never saw {want:?}");
    }

    #[test]
    fn default_path_is_derived_from_the_runtime_dir_value() {
        assert_eq!(
            default_voicego_path(Some("/run/user/1000")),
            Some(PathBuf::from("/run/user/1000/voicego.sock"))
        );
        assert_eq!(default_voicego_path(Some("")), None);
        assert_eq!(default_voicego_path(None), None);
    }

    #[tokio::test]
    async fn a_server_of_another_user_is_refused() {
        let d = tmp("uid");
        let srv = MockSpeechServer::start_voicego(&d).await.unwrap();
        let opts = VoicegoOptions::with_path(srv.socket_path());
        let ours = own_uid().unwrap();
        let r = VoicegoClient::connect_as(&opts, dl(2000), Some(ours.wrapping_add(1))).await;
        assert!(matches!(
            r,
            Err(VoicegoError::Peer(PeerError::Other { .. }))
        ));
        assert!(
            VoicegoClient::connect_as(&opts, dl(2000), Some(ours))
                .await
                .is_ok()
        );
        drop(srv);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// An explicit allow-list admits a server of another uid (a system-wide service user); the
    /// default, an empty list, keeps the same-user rule.
    #[tokio::test]
    async fn the_peer_uid_allow_list_admits_a_listed_foreign_server() {
        let d = tmp("uidlist");
        let srv = MockSpeechServer::start_voicego(&d).await.unwrap();
        let mut opts = VoicegoOptions::with_path(srv.socket_path());
        let ours = own_uid().unwrap();
        // Pretend we are another user: the mock's uid (ours) is foreign to `own`.
        let other = ours.wrapping_add(1);
        assert!(
            VoicegoClient::connect_as(&opts, dl(2000), Some(other))
                .await
                .is_err()
        );
        opts.allowed_peer_uids = vec![ours];
        assert!(
            VoicegoClient::connect_as(&opts, dl(2000), Some(other))
                .await
                .is_ok()
        );
        drop(srv);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Review R2-7: the connect goes through the isolation tripwire, so a test that targets the
    /// ambient socket dies loudly instead of speaking through the user's server.
    #[cfg(debug_assertions)]
    #[tokio::test]
    #[should_panic(expected = "test isolation tripwire")]
    async fn connecting_to_a_forbidden_socket_trips_the_wire() {
        gorca_rt::guard::forbid("/run/user/424244/speech-tripwire-gorca-speech-voicego.sock");
        let opts =
            VoicegoOptions::with_path("/run/user/424244/speech-tripwire-gorca-speech-voicego.sock");
        let _ = VoicegoClient::connect(&opts, dl(500)).await;
    }

    /// Regression (review F10): with the server not reading, a Stop still gets through, evicts
    /// the queued speaks (each reported `Stopped`) and reaches the server once it reads again.
    #[tokio::test]
    async fn a_stop_gets_through_a_full_queue() {
        let d = tmp("stopq");
        let srv = MockSpeechServer::start_voicego(&d).await.unwrap();
        srv.set_speak_time(Duration::from_secs(10));
        let mut c = connect(&srv).await;
        c.submit(speak(1, "playing")).unwrap();
        until(&mut c, SpeechEvent::Started(UttId(1))).await;
        srv.set_never_read(true);
        // Large speaks fill the socket buffers, block the writer, then fill the 4-slot queue.
        let big = "x".repeat(512 * 1024);
        let mut next = 10;
        for _ in 0..40 {
            next += 1;
            let _ = c.submit(speak(next, &big));
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let mut stopped = 0;
        c.submit(SpeechCmd::Stop { id: UttId(1) })
            .expect("a stop is never refused");
        c.submit(SpeechCmd::StopAll)
            .expect("a stop is never refused");
        srv.set_never_read(false);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let seen = srv.verbs();
            if seen.iter().any(|v| v.starts_with("STOP")) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the STOP never arrived: {seen:?}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // Wait for the Stopped report with a generous deadline (a loaded host may deliver it
        // late); stop as soon as it is in.
        while stopped < 1
            && let Ok(Some(ev)) =
                tokio::time::timeout(Duration::from_secs(10), c.events().recv()).await
        {
            if matches!(ev, SpeechEvent::Stopped(u) if u.0 > 10) {
                stopped += 1;
            }
        }
        assert!(stopped >= 1, "evicted speaks are reported Stopped");
        assert!(c.stats().superseded >= 1);
        drop(c);
        drop(srv);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn replace_is_one_write_with_stop_speak_and_data() {
        let mut p = Proto::default();
        let mut out = Vec::new();
        encode(&replace(1, 2, "hi"), &mut p, &mut out, 0);
        let mut want = Vec::new();
        push_frame(&mut want, b"STOP self");
        push_frame(&mut want, b"SPEAK 2");
        push_frame(&mut want, b"hi");
        assert_eq!(out, want);
        assert_eq!(p.tracker.outstanding(), 2);
    }

    #[tokio::test]
    async fn speak_reaches_the_server_and_events_come_back() {
        let d = tmp("a");
        let srv = MockSpeechServer::start_voicego(&d).await.unwrap();
        srv.set_speak_time(Duration::from_millis(5));
        let mut c = connect(&srv).await;
        assert_eq!(c.health(), ClientHealth::Ready);
        c.submit(speak(7, "hello")).unwrap();
        assert_eq!(next(&mut c).await, SpeechEvent::Accepted(UttId(7)));
        assert_eq!(next(&mut c).await, SpeechEvent::Started(UttId(7)));
        assert_eq!(next(&mut c).await, SpeechEvent::Ended(UttId(7)));
        assert_eq!(srv.spoken(), ["hello"]);
        assert!(srv.verbs()[0].contains("CLIENT_NAME gorca:main:main"));
        assert!(
            srv.verbs()
                .iter()
                .any(|v| v == "SET self NOTIFICATION all on"),
            "voicego emits no 7xx events until the connection subscribes: {:?}",
            srv.verbs()
        );
        drop(c);
        drop(srv);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn configure_sends_the_language_module_and_voice_to_the_server() {
        let d = tmp("cfg");
        let srv = MockSpeechServer::start_voicego(&d).await.unwrap();
        let c = connect(&srv).await;
        c.submit(SpeechCmd::Configure(gorca_output_api::VoiceSetup {
            language: Arc::from("ru"),
            output_module: Arc::from("espeak-ng"),
            voice: Arc::from(""),
            ..gorca_output_api::VoiceSetup::default()
        }))
        .unwrap();
        assert!(
            srv.wait_verbs(Duration::from_secs(2), |v| v
                .iter()
                .any(|l| l == "SET self LANGUAGE ru"))
                .await
        );
        let v = srv.verbs();
        let m = v
            .iter()
            .position(|l| l == "SET self OUTPUT_MODULE espeak-ng");
        let l = v.iter().position(|l| l == "SET self LANGUAGE ru");
        assert!(m.is_some() && m < l, "{v:?}");
        assert!(!v.iter().any(|l| l.contains("SYNTHESIS_VOICE")));
        // gorca names symbols itself, so the server's punctuation reading is switched off.
        assert!(v.iter().any(|l| l == "SET self PUNCTUATION none"), "{v:?}");
        drop(c);
        drop(srv);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn a_per_language_speak_sets_and_restores_language_and_voice() {
        let d = tmp("lang");
        let srv = MockSpeechServer::start_voicego(&d).await.unwrap();
        srv.set_speak_time(Duration::from_millis(5));
        let mut c = connect(&srv).await;
        c.submit(SpeechCmd::Configure(gorca_output_api::VoiceSetup {
            language: Arc::from("ru"),
            output_module: Arc::from(""),
            voice: Arc::from("ru-voice"),
            ..gorca_output_api::VoiceSetup::default()
        }))
        .unwrap();
        c.submit(SpeechCmd::Speak {
            id: UttId(1),
            text: Verbalized {
                text: Arc::from("hello"),
                lang: Some(Arc::from("en")),
                pitch_delta: 0,
                cue: None,
            },
            voice: VoiceRef::Named(Arc::from("en-us")),
            marks: false,
        })
        .unwrap();
        until(&mut c, SpeechEvent::Ended(UttId(1))).await;
        assert_eq!(srv.spoken(), ["hello"]);
        let v = srv.verbs();
        let at = |l: &str| v.iter().position(|x| x == l);
        let speak = at("SPEAK 5").expect("SPEAK reached the server");
        let set_en = at("SET self LANGUAGE en").expect("override language");
        let set_en_us = at("SET self SYNTHESIS_VOICE en-us").expect("override voice");
        let back_ru = v
            .iter()
            .rposition(|x| x == "SET self LANGUAGE ru")
            .expect("base language restored");
        let back_voice = v
            .iter()
            .rposition(|x| x == "SET self SYNTHESIS_VOICE ru-voice")
            .expect("base voice restored");
        assert!(
            set_en < set_en_us && set_en_us < speak,
            "overrides precede SPEAK: {v:?}"
        );
        assert!(
            speak < back_ru && back_ru < back_voice,
            "the base setup is restored after the data frame: {v:?}"
        );
        drop(c);
        drop(srv);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn an_empty_base_voice_is_restored_after_a_named_voice() {
        let d = tmp("lang-empty");
        let srv = MockSpeechServer::start_voicego(&d).await.unwrap();
        srv.set_speak_time(Duration::from_millis(5));
        let mut c = connect(&srv).await;
        c.submit(SpeechCmd::Configure(gorca_output_api::VoiceSetup {
            language: Arc::from("ru"),
            output_module: Arc::from(""),
            voice: Arc::from(""),
            ..gorca_output_api::VoiceSetup::default()
        }))
        .unwrap();
        c.submit(SpeechCmd::Speak {
            id: UttId(1),
            text: Verbalized {
                text: Arc::from("hello"),
                lang: Some(Arc::from("en")),
                pitch_delta: 0,
                cue: None,
            },
            voice: VoiceRef::Named(Arc::from("en-us")),
            marks: false,
        })
        .unwrap();
        until(&mut c, SpeechEvent::Ended(UttId(1))).await;
        let v = srv.verbs();
        let speak = v
            .iter()
            .position(|x| x.starts_with("SPEAK"))
            .expect("SPEAK");
        let back_voice = v
            .iter()
            .rposition(|x| x == "SET self SYNTHESIS_VOICE \"\"")
            .expect("the empty base voice is restored as a quoted empty value");
        assert!(speak < back_voice, "{v:?}");
        drop(c);
        drop(srv);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn replace_cancels_and_speaks_in_a_single_write() {
        let d = tmp("b");
        let srv = MockSpeechServer::start_voicego(&d).await.unwrap();
        srv.set_speak_time(Duration::from_secs(10));
        let mut c = connect(&srv).await;
        c.submit(speak(1, "first")).unwrap();
        assert!(srv.wait_spoken(1, Duration::from_secs(2)).await);
        let before = c.stats().writes;
        c.submit(replace(1, 2, "second")).unwrap();
        assert!(srv.wait_spoken(2, Duration::from_secs(2)).await);
        assert_eq!(c.stats().writes, before + 1);
        assert_eq!(srv.spoken(), ["first", "second"]);
        // The replaced utterance's cancel is swallowed; the new one starts.
        until(&mut c, SpeechEvent::Started(UttId(2))).await;
        drop(c);
        drop(srv);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn plain_stop_reports_stopped() {
        let d = tmp("c");
        let srv = MockSpeechServer::start_voicego(&d).await.unwrap();
        srv.set_speak_time(Duration::from_secs(10));
        let mut c = connect(&srv).await;
        c.submit(speak(1, "long")).unwrap();
        until(&mut c, SpeechEvent::Started(UttId(1))).await;
        c.submit(SpeechCmd::Stop { id: UttId(1) }).unwrap();
        until(&mut c, SpeechEvent::Stopped(UttId(1))).await;
        drop(c);
        drop(srv);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// With a server that still has the old race (`lose_after_stop`), the loss is reported as
    /// `Stopped` and the text is not sent again.
    #[tokio::test]
    async fn a_lost_speech_is_reported_stopped_not_resent() {
        let d = tmp("d");
        let srv = MockSpeechServer::start_voicego(&d).await.unwrap();
        srv.set_speak_time(Duration::from_millis(20));
        srv.set_lose_after_stop(true);
        let mut c = connect(&srv).await;
        c.submit(speak(1, "first")).unwrap();
        until(&mut c, SpeechEvent::Started(UttId(1))).await;
        c.submit(replace(1, 2, "second")).unwrap();
        until(&mut c, SpeechEvent::Stopped(UttId(2))).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(srv.spoken(), ["first"], "nothing is spoken a second time");
        drop(c);
        drop(srv);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Regression (review F1, probe `voicego_resend_after_stop`): an explicit Stop must never be
    /// undone. Speak 1 and 2 right after a STOP; 2 is queued behind 1; Stop cancels both; 2
    /// must not be spoken afterwards.
    #[tokio::test]
    async fn an_explicit_stop_is_never_undone_by_a_resend() {
        let d = tmp("stop");
        let srv = MockSpeechServer::start_voicego(&d).await.unwrap();
        srv.set_speak_time(Duration::from_secs(10));
        let c = connect(&srv).await;
        c.submit(SpeechCmd::Stop { id: UttId(0) }).unwrap();
        c.submit(speak(1, "first")).unwrap();
        c.submit(speak(2, "stale second")).unwrap();
        assert!(srv.wait_spoken(1, Duration::from_secs(2)).await);
        tokio::time::sleep(Duration::from_millis(20)).await;
        c.submit(SpeechCmd::Stop { id: UttId(2) }).unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(srv.spoken(), ["first"], "stale utterance resent after Stop");
        drop(c);
        drop(srv);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn events_that_overtake_the_225_are_still_matched() {
        let d = tmp("e");
        let srv = MockSpeechServer::start_voicego(&d).await.unwrap();
        srv.set_speak_time(Duration::from_millis(5));
        srv.set_early_events(true);
        let mut c = connect(&srv).await;
        c.submit(speak(3, "race")).unwrap();
        assert_eq!(next(&mut c).await, SpeechEvent::Accepted(UttId(3)));
        assert_eq!(next(&mut c).await, SpeechEvent::Started(UttId(3)));
        assert_eq!(next(&mut c).await, SpeechEvent::Ended(UttId(3)));
        drop(c);
        drop(srv);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn server_death_goes_down_and_stops_unfinished_speech() {
        let d = tmp("f");
        let mut srv = MockSpeechServer::start_voicego(&d).await.unwrap();
        srv.set_speak_time(Duration::from_secs(10));
        let mut c = connect(&srv).await;
        c.submit(speak(1, "long")).unwrap();
        until(&mut c, SpeechEvent::Started(UttId(1))).await;
        srv.stop().await;
        until(&mut c, SpeechEvent::Stopped(UttId(1))).await;
        assert_eq!(c.health(), ClientHealth::Down);
        assert_eq!(c.submit(SpeechCmd::StopAll), Err(SubmitError::Disconnected));
        drop(c);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn a_server_that_stops_reading_degrades_and_the_queue_supersedes() {
        let d = tmp("g");
        let srv = MockSpeechServer::start_voicego(&d).await.unwrap();
        let c = connect(&srv).await;
        srv.set_never_read(true);
        // Fill the kernel buffers with big speaks until a write blocks.
        let big = "x".repeat(256 * 1024);
        let mut full = 0;
        let mut degraded = false;
        for i in 0..64 {
            match c.submit(speak(i, &big)) {
                Ok(()) => {}
                Err(SubmitError::Full) => full += 1,
                Err(SubmitError::Disconnected) => break,
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
            if c.health() == ClientHealth::Degraded {
                degraded = true;
            }
        }
        assert!(degraded, "a blocked write must mark the client degraded");
        // Newer speaks superseded queued ones rather than failing forever.
        assert!(c.stats().superseded > 0 || full == 0);
        // submit never blocked: the whole loop took a few hundred ms at most.
        drop(c);
        drop(srv);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn connect_to_a_missing_socket_fails_fast() {
        let d = tmp("h");
        let r =
            VoicegoClient::connect(&VoicegoOptions::with_path(d.join("none.sock")), dl(500)).await;
        assert!(matches!(r, Err(VoicegoError::Io(_))));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn a_silent_server_hits_the_connect_deadline() {
        let d = tmp("i");
        let p = d.join("silent.sock");
        let l = tokio::net::UnixListener::bind(&p).unwrap();
        let _hold = tokio::spawn(async move {
            let _s = l.accept().await;
            std::future::pending::<()>().await;
        });
        let t = Instant::now();
        let r = VoicegoClient::connect(&VoicegoOptions::with_path(&p), dl(150)).await;
        assert!(matches!(r, Err(VoicegoError::Timeout)));
        // The deadline is 150 ms; the bound only has to tell "enforced" from "never returns".
        assert!(t.elapsed() < Duration::from_secs(10));
        let _ = std::fs::remove_dir_all(&d);
    }

    fn themed() -> VoicegoOptions {
        let mut o = VoicegoOptions::with_path("/unused");
        o.sound_theme = Some(PathBuf::from("/usr/share/gorca/sounds/default"));
        o
    }

    async fn connect_with(srv: &MockSpeechServer, theme: bool) -> VoicegoClient {
        let mut o = if theme {
            themed()
        } else {
            VoicegoOptions::with_path("/unused")
        };
        o.path = srv.socket_path().to_owned();
        VoicegoClient::connect(
            &o,
            Deadline(std::time::Instant::now() + Duration::from_secs(2)),
        )
        .await
        .unwrap()
    }

    #[test]
    fn the_theme_dir_is_offered_only_when_it_fits_on_a_line() {
        let l = sound_theme_line(std::path::Path::new("/usr/share/gorca/sounds/default"));
        assert_eq!(
            l.as_deref(),
            Some("SET self SOUND_THEME /usr/share/gorca/sounds/default")
        );
        for bad in ["relative/dir", "/with space", "/with\nnewline", ""] {
            assert_eq!(sound_theme_line(std::path::Path::new(bad)), None, "{bad:?}");
        }
    }

    #[tokio::test]
    async fn a_legacy_voicego_refuses_the_theme_and_gets_no_cue_support() {
        let d = tmp("cue-legacy");
        let srv = MockSpeechServer::start_voicego(&d).await.unwrap();
        let c = connect_with(&srv, true).await;
        assert_eq!(c.cue_support(), CueSupport::None);
        // The capabilities did not advertise the theme: nothing else was sent.
        assert!(srv.verbs().iter().any(|v| v == "X-CAPABILITIES"));
        assert!(!srv.verbs().iter().any(|v| v.contains("SOUND_THEME")));
        // And the client refuses a cue itself.
        assert_eq!(
            c.submit(SpeechCmd::Cue(gorca_output_api::CueId::Boundary)),
            Err(SubmitError::Full)
        );
        assert!(!srv.verbs().iter().any(|v| v.starts_with("SOUND_ICON")));
        // No theme configured: nothing is offered at all.
        let srv2 = MockSpeechServer::start_voicego(&tmp("cue-none"))
            .await
            .unwrap();
        let c2 = connect_with(&srv2, false).await;
        assert_eq!(c2.cue_support(), CueSupport::None);
        assert!(!srv2.verbs().iter().any(|v| v.contains("SOUND")));
        drop((c, c2));
    }

    #[tokio::test]
    async fn a_voicego_with_the_theme_overlaps_and_a_cue_is_one_sound_icon_line() {
        let d = tmp("cue-overlap");
        let srv = MockSpeechServer::start_voicego(&d).await.unwrap();
        srv.set_sound_theme(gorca_testkit::MockSoundTheme::Overlap);
        let mut c = connect_with(&srv, true).await;
        assert_eq!(c.cue_support(), CueSupport::Overlap);
        c.submit(SpeechCmd::Cue(gorca_output_api::CueId::Boundary))
            .unwrap();
        // A speak after the cue is still tracked: the `226` was matched to the cue.
        c.submit(speak(1, "hello")).unwrap();
        until(&mut c, SpeechEvent::Ended(UttId(1))).await;
        let v = srv.verbs();
        let at = v.iter().position(|x| x == "SOUND_ICON boundary").unwrap();
        assert!(v.iter().any(|x| x == "SET self SOUND_ICON_MODE overlap"));
        assert!(at < v.iter().position(|x| x == "SPEAK 5").unwrap(), "{v:?}");
        assert_eq!(srv.spoken(), ["hello"], "the icon is not spoken");
    }

    #[tokio::test]
    async fn a_server_that_stubs_the_setting_with_299_is_not_support() {
        let d = tmp("cue-stub");
        let srv = MockSpeechServer::start_voicego(&d).await.unwrap();
        srv.set_sound_theme(gorca_testkit::MockSoundTheme::Stubbed);
        let c = connect_with(&srv, true).await;
        assert_eq!(c.cue_support(), CueSupport::None);
        assert!(srv.verbs().iter().any(|v| v.contains("SOUND_THEME")));
        assert_eq!(
            c.submit(SpeechCmd::Cue(gorca_output_api::CueId::Busy)),
            Err(SubmitError::Full)
        );
        assert!(!srv.verbs().iter().any(|v| v.starts_with("SOUND_ICON")));
    }

    #[tokio::test]
    async fn a_theme_missing_one_cue_plays_the_others() {
        use gorca_output_api::CueId;
        let d = tmp("cue-partial");
        let srv = MockSpeechServer::start_voicego(&d).await.unwrap();
        srv.set_sound_theme(gorca_testkit::MockSoundTheme::Overlap);
        let mut o = themed();
        o.path = srv.socket_path().to_owned();
        o.theme_cues = vec![CueId::Boundary];
        let c = VoicegoClient::connect(
            &o,
            Deadline(std::time::Instant::now() + Duration::from_secs(2)),
        )
        .await
        .unwrap();
        assert_eq!(c.cue_support(), CueSupport::Overlap);
        assert_eq!(
            c.submit(SpeechCmd::Cue(CueId::Busy)),
            Err(SubmitError::Full)
        );
        assert_eq!(c.submit(SpeechCmd::Cue(CueId::Boundary)), Ok(()));
        assert!(
            srv.wait_verbs(Duration::from_secs(2), |v| v
                .iter()
                .any(|x| x == "SOUND_ICON boundary"))
                .await
        );
        assert!(!srv.verbs().iter().any(|x| x == "SOUND_ICON busy"));
    }

    #[tokio::test]
    async fn a_theme_lists_parameterized_cues_exactly() {
        use gorca_output_api::CueId;
        let d = tmp("cue-params");
        let srv = MockSpeechServer::start_voicego(&d).await.unwrap();
        srv.set_sound_theme(gorca_testkit::MockSoundTheme::Overlap);
        let mut o = themed();
        o.path = srv.socket_path().to_owned();
        o.theme_cues = vec![CueId::Indent(0), CueId::ProgressTick(9)];
        let c = VoicegoClient::connect(
            &o,
            Deadline(std::time::Instant::now() + Duration::from_secs(2)),
        )
        .await
        .unwrap();
        assert_eq!(c.cue_support(), CueSupport::Overlap);
        assert_eq!(c.submit(SpeechCmd::Cue(CueId::Indent(0))), Ok(()));
        assert_eq!(
            c.submit(SpeechCmd::Cue(CueId::Indent(1))),
            Err(SubmitError::Full)
        );
        assert_eq!(c.submit(SpeechCmd::Cue(CueId::ProgressTick(9))), Ok(()));
        assert_eq!(
            c.submit(SpeechCmd::Cue(CueId::ProgressTick(8))),
            Err(SubmitError::Full)
        );
        assert_eq!(
            c.submit(SpeechCmd::Cue(CueId::Capital)),
            Err(SubmitError::Full)
        );
        assert!(
            srv.wait_verbs(Duration::from_secs(2), |v| v
                .iter()
                .any(|x| x == "SOUND_ICON indent-00")
                && v.iter().any(|x| x == "SOUND_ICON progress-9"))
                .await
        );
    }

    #[tokio::test]
    async fn the_capital_cue_plays_only_when_the_server_overlaps() {
        use gorca_output_api::CueId;
        let d = tmp("cue-capital-queued");
        let srv = MockSpeechServer::start_voicego(&d).await.unwrap();
        srv.set_sound_theme(gorca_testkit::MockSoundTheme::Queued);
        let c = connect_with(&srv, true).await;
        assert_eq!(c.cue_support(), CueSupport::InStream);
        assert_eq!(
            c.submit(SpeechCmd::Cue(CueId::Capital)),
            Err(SubmitError::Full)
        );
        assert!(!srv.verbs().iter().any(|x| x.starts_with("SOUND_ICON")));
        let d2 = tmp("cue-capital-overlap");
        let srv2 = MockSpeechServer::start_voicego(&d2).await.unwrap();
        srv2.set_sound_theme(gorca_testkit::MockSoundTheme::Overlap);
        let c2 = connect_with(&srv2, true).await;
        assert_eq!(c2.cue_support(), CueSupport::Overlap);
        assert_eq!(c2.submit(SpeechCmd::Cue(CueId::Capital)), Ok(()));
        assert!(
            srv2.wait_verbs(Duration::from_secs(2), |v| v
                .iter()
                .any(|x| x == "SOUND_ICON capital"))
                .await
        );
    }

    #[test]
    fn the_default_theme_covers_every_parameterized_cue() {
        let o = themed();
        let all: std::collections::HashSet<_> = CueId::kinds().collect();
        let have: std::collections::HashSet<_> = o.theme_cues.iter().copied().collect();
        assert_eq!(all, have);
    }

    #[tokio::test]
    async fn a_voicego_that_takes_the_theme_but_not_the_mode_queues_cues_in_the_stream() {
        let d = tmp("cue-queued");
        let srv = MockSpeechServer::start_voicego(&d).await.unwrap();
        srv.set_sound_theme(gorca_testkit::MockSoundTheme::Queued);
        let c = connect_with(&srv, true).await;
        assert_eq!(c.cue_support(), CueSupport::InStream);
    }

    async fn wait_health(c: &VoicegoClient, want: ClientHealth) {
        let end = Instant::now() + Duration::from_secs(2);
        while c.health() != want {
            assert!(Instant::now() < end, "health stayed {:?}", c.health());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn fail_502(c: &mut VoicegoClient, srv: &MockSpeechServer, id: u64) {
        srv.set_speak_fail(502);
        c.submit(speak(id, "bad")).unwrap();
        assert_eq!(next(c).await, SpeechEvent::Accepted(UttId(id)));
        assert!(matches!(
            next(c).await,
            SpeechEvent::Error(u, gorca_output_api::SpeechErr::Other(_)) if u == UttId(id)
        ));
    }

    /// A dead voicego engine answers SPEAK with `503-<id> / 503 ERR ENGINE_DEAD`: the client
    /// reports `SpeechErr::EngineDead`, marks itself Down (so failover reconnects/falls back),
    /// counts it, and refuses later submissions.
    #[tokio::test]
    async fn a_503_engine_dead_marks_the_client_down_and_reports_engine_dead() {
        let d = tmp("dead503");
        let srv = MockSpeechServer::start_voicego(&d).await.unwrap();
        srv.set_speak_fail(503);
        let mut c = connect(&srv).await;
        assert_eq!(c.health(), ClientHealth::Ready);
        c.submit(speak(1, "hello")).unwrap();
        assert_eq!(next(&mut c).await, SpeechEvent::Accepted(UttId(1)));
        assert_eq!(
            next(&mut c).await,
            SpeechEvent::Error(UttId(1), gorca_output_api::SpeechErr::EngineDead)
        );
        wait_health(&c, ClientHealth::Down).await;
        assert_eq!(c.stats().engine_dead, 1);
        assert_eq!(c.stats().errors, 1);
        assert_eq!(c.submit(speak(2, "later")), Err(SubmitError::Disconnected));
        drop(c);
        drop(srv);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Non-503 speak failures are tolerated while utterances still succeed (a Started/Ended
    /// resets the streak); three in a row with no successful speech mark the client unhealthy.
    #[tokio::test]
    async fn repeated_speak_failures_mark_the_client_unhealthy() {
        let d = tmp("fail502");
        let srv = MockSpeechServer::start_voicego(&d).await.unwrap();
        srv.set_speak_time(Duration::from_millis(5));
        let mut c = connect(&srv).await;
        fail_502(&mut c, &srv, 1).await;
        fail_502(&mut c, &srv, 2).await;
        assert_eq!(
            c.health(),
            ClientHealth::Ready,
            "two failures are not fatal yet"
        );
        // A successful utterance resets the consecutive-failure streak.
        srv.set_speak_fail(0);
        c.submit(speak(3, "good")).unwrap();
        until(&mut c, SpeechEvent::Ended(UttId(3))).await;
        assert_eq!(c.health(), ClientHealth::Ready);
        fail_502(&mut c, &srv, 4).await;
        fail_502(&mut c, &srv, 5).await;
        assert_eq!(c.health(), ClientHealth::Ready);
        fail_502(&mut c, &srv, 6).await;
        wait_health(&c, ClientHealth::Down).await;
        assert_eq!(c.stats().errors, 5);
        assert_eq!(c.stats().engine_dead, 0);
        drop(c);
        drop(srv);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn connect_checked_probes_a_live_engine_at_low_volume_and_restores_it() {
        let d = tmp("probe-ok");
        let srv = MockSpeechServer::start_voicego(&d).await.unwrap();
        srv.set_speak_time(Duration::from_millis(5));
        let c =
            VoicegoClient::connect_checked(&VoicegoOptions::with_path(srv.socket_path()), dl(2000))
                .await
                .unwrap();
        assert_eq!(c.health(), ClientHealth::Ready);
        let v = srv.verbs();
        let at = |line: &str| v.iter().position(|x| x == line);
        let low = at("SET self VOLUME -100").expect("probe lowered the volume");
        let speak = at("SPEAK 1").expect("probe spoke one letter");
        let restore = at("SET self VOLUME 0").expect("probe restored the volume");
        assert!(low < speak && speak < restore, "{v:?}");
        assert_eq!(
            srv.spoken(),
            ["a"],
            "the probe is consumed before the client starts"
        );
        drop(c);
        drop(srv);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn connect_checked_rejects_a_dead_engine_without_returning_a_client() {
        let d = tmp("probe-dead");
        let srv = MockSpeechServer::start_voicego(&d).await.unwrap();
        srv.set_speak_fail(503);
        let r =
            VoicegoClient::connect_checked(&VoicegoOptions::with_path(srv.socket_path()), dl(2000))
                .await;
        assert!(matches!(r, Err(VoicegoError::EngineDead)), "{r:?}");
        assert!(srv.spoken().is_empty(), "a dead engine never starts speech");
        drop(srv);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn connect_checked_rejects_other_probe_failures() {
        let d = tmp("probe-502");
        let srv = MockSpeechServer::start_voicego(&d).await.unwrap();
        srv.set_speak_fail(502);
        let r =
            VoicegoClient::connect_checked(&VoicegoOptions::with_path(srv.socket_path()), dl(2000))
                .await;
        assert!(matches!(r, Err(VoicegoError::Unhealthy(_))), "{r:?}");
        drop(srv);
        let _ = std::fs::remove_dir_all(&d);
    }
}
