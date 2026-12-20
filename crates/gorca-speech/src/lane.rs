// SPDX-License-Identifier: GPL-3.0-or-later
//! The speech lane (ADR-0001 sections 7.4, 8.1, 8.3): turns utterances into `SpeechCmd`s.
//!
//! Producers (the Reader, `PresentJob`s) call [`SpeechHandle::submit`], which never blocks:
//!
//! - an interrupting utterance (priority `Interrupt`, or an epoch newer than what is being
//!   spoken) goes into a **single slot**; a newer one replaces an older one that the lane has
//!   not picked up yet, so a focus storm leaves only the last focus to be spoken. The one
//!   exception is a notice (`Message` that survives focus changes): speech of another class
//!   takes the slot and the notice is queued right behind it instead of being overwritten;
//! - everything else goes into a bounded FIFO (32), dropping the newest when full.
//!
//! After advancing the `EpochCell` (a key press, a mode change) the producer calls
//! [`SpeechHandle::notify_epoch`]. The lane then runs the pure [`SpeechQueue`] state machine,
//! re-checks E-2 (`Utterance::is_valid`) when it is about to send, and turns effects into
//! commands for the client. Cancel + speak is one `SpeechCmd::Replace` (one write on a
//! backend with atomic replace).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gorca_model::{Epoch, Prio, UttId, Utterance};
use gorca_output_api::{
    ClientHealth, CueId, CueSupport, SpeechClient, SpeechCmd, SpeechEvent, SubmitError,
    VoiceInventory, VoiceParams, VoiceRef, VoiceSetup,
};
use gorca_rt::{EpochCell, Notify, TaskSet, mpsc};

use crate::lang::LangPlan;
use crate::queue::{FIFO_CAPACITY, SpeechQueue};
use crate::state::{SpeechEffect, SpeechMsg, SpeechState, UttMeta};
use crate::tap::{SpeechTap, TapEvent};
use crate::verbalize::{CapitalFx, SpokenPart, Verbalizer};

/// Speech control, applied by the lane before the utterances that follow it (ADR-0005 6.2).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SpeechControl {
    /// Voice parameters; also re-sent after a reconnect.
    SetParams(VoiceParams),
    /// Language, output module and voice; also re-sent after a reconnect.
    SetVoice(VoiceSetup),
    /// The pitch change and the sound of a capital letter spoken alone.
    SetCapitals(CapitalFx),
    Pause,
    Resume,
    /// While muted, new utterances are dropped at `submit`. Utterances already submitted are
    /// still spoken, so "speech off" can be heard.
    Mute(bool),
    /// Ask the active client for its voice inventory (Control1 `Speech.Voices`); answered into
    /// the 60 s cache, never on the speech path.
    RequestVoices {
        lang: String,
    },
}

/// How long a backend voice inventory is cached (ADR-0011 §2.5).
const VOICES_TTL: Duration = Duration::from_secs(60);

/// What happened to an utterance, as the server reported it (ADR-0007 SA-3). Say-all uses it to
/// place its position and to keep the look-ahead full.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum LaneProgress {
    Started(UttId),
    Ended(UttId),
    /// Cancelled, replaced or failed: it will not end normally.
    Stopped(UttId),
}

/// Controls queued at once; the oldest is dropped beyond this (they are idempotent toggles).
const CONTROL_CAPACITY: usize = 16;

#[derive(Clone, Debug)]
pub struct LaneConfig {
    /// Health poll interval while connected.
    pub idle_poll: Duration,
    /// Health poll interval while disconnected.
    pub down_poll: Duration,
    /// Re-sent after a reconnect (`ResendVoiceParams`).
    pub voice_params: Option<VoiceParams>,
    /// Re-sent after a reconnect, before `voice_params`.
    pub voice_setup: Option<VoiceSetup>,
    /// What a `SegmentKind::Capital` utterance gets on top of its text.
    pub capital: CapitalFx,
    /// The same cue is not sent again within this time (a held movement key at a boundary would
    /// otherwise send thirty cues a second). Zero turns the limit off.
    pub cue_min_gap: Duration,
    /// Liveness probe answered by the lane loop (M11; tests leave it `None`).
    pub probe: Option<gorca_rt::ProbeLane>,
}

impl Default for LaneConfig {
    fn default() -> Self {
        Self {
            idle_poll: Duration::from_millis(250),
            down_poll: Duration::from_millis(25),
            voice_params: None,
            voice_setup: None,
            capital: CapitalFx::default(),
            cue_min_gap: Duration::from_millis(80),
            probe: None,
        }
    }
}

/// Cues waiting for the lane; the oldest is dropped beyond this.
const CUE_CAPACITY: usize = 4;

/// Counters, for tests and telemetry.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SpeechStats {
    /// Utterances handed to the client (as `Speak` or as the `then` of a `Replace`).
    pub spoken: u64,
    /// Of those, how many replaced a running utterance.
    pub replaced: u64,
    /// Utterances dropped because their epoch was stale (E-2): at submit, when the lane picked them
    /// up, or at send time.
    pub stale_dropped: u64,
    /// Replaces that showed neither `Started` nor `Ended` within the 30 ms deadline.
    pub replace_slow: u64,
    /// Interrupts overwritten in the slot before the lane saw them.
    pub superseded: u64,
    /// Utterances dropped because the inbox FIFO was full.
    pub inbox_dropped: u64,
    /// Utterances dropped at submit because speech is muted.
    pub muted_dropped: u64,
    /// Commands the client refused (`Full`).
    pub submit_failed: u64,
    /// Utterances the client accepted and then reported failed (`SpeechEvent::Error`), e.g. a
    /// dead speech engine or a synthesis failure.
    pub failed: u64,
    /// Cues handed to the client.
    pub cues_sent: u64,
    /// Cues dropped because the epoch moved on before the lane sent them (like stale speech).
    pub cues_stale: u64,
    /// Cues dropped because the active server cannot play them, or speech is muted.
    pub cues_unplayable: u64,
    /// Cues dropped by the repeat limit, the full cue queue or a refusing client.
    pub cues_dropped: u64,
}

#[derive(Debug, Default)]
struct Counters {
    spoken: AtomicU64,
    replaced: AtomicU64,
    stale_dropped: AtomicU64,
    replace_slow: AtomicU64,
    superseded: AtomicU64,
    inbox_dropped: AtomicU64,
    muted_dropped: AtomicU64,
    submit_failed: AtomicU64,
    failed: AtomicU64,
    cues_sent: AtomicU64,
    cues_stale: AtomicU64,
    cues_unplayable: AtomicU64,
    cues_dropped: AtomicU64,
}

#[derive(Debug)]
struct LaneShared {
    slot: Mutex<Option<Utterance>>,
    inbox: Mutex<VecDeque<Utterance>>,
    controls: Mutex<VecDeque<SpeechControl>>,
    /// Cues asked for, with the epoch they were asked in.
    cues: Mutex<VecDeque<(CueId, Epoch)>>,
    /// The client's `cue_support`, refreshed at every wake-up (`CueSupport::to_u8`).
    cue_support: AtomicU8,
    muted: AtomicBool,
    wake: Notify,
    epoch: Arc<EpochCell>,
    /// Epoch of the utterance last handed to the client.
    inflight_epoch: AtomicU64,
    stats: Counters,
    /// Where `Started`/`Ended`/`Stopped` of tracked utterances go, when someone listens. Never
    /// blocks: a full channel drops the message (the listener's watchdog covers it).
    progress: Mutex<Option<mpsc::Sender<LaneProgress>>>,
    /// Utterances submitted with [`SpeechHandle::submit_say_all`]: the only ones that report.
    tracked: Mutex<HashSet<UttId>>,
    /// One-utterance voice overrides (Control1 voice preview), keyed by utterance id and taken
    /// when the utterance is split for speaking.
    voice_override: Mutex<HashMap<UttId, Arc<str>>>,
    /// Whether the active client was connected at the lane's last wake-up.
    client_up: AtomicBool,
    /// Optional speech viewer observer; `tap_on` is the one atomic load on the speech path.
    tap: Mutex<Option<SpeechTap>>,
    tap_on: AtomicBool,
    /// Backend voice inventories by language, with the time they were fetched.
    voice_cache: Mutex<HashMap<String, (Instant, VoiceInventory)>>,
    /// When a voice query was last sent per language (avoids one fresh connection per call).
    voice_asked: Mutex<HashMap<String, Instant>>,
}

/// Tracked utterances kept at once: a reading holds three; this only bounds a leak.
const MAX_TRACKED: usize = 256;

impl LaneShared {
    /// Report `p` if its utterance is tracked; the end of its life forgets it.
    fn report(&self, p: LaneProgress) {
        let (id, last) = match p {
            LaneProgress::Started(id) => (id, false),
            LaneProgress::Ended(id) | LaneProgress::Stopped(id) => (id, true),
        };
        {
            let mut t = lock(&self.tracked);
            if !t.contains(&id) {
                return;
            }
            if last {
                t.remove(&id);
            }
        }
        if let Some(tx) = lock(&self.progress).as_ref() {
            let _ = tx.try_send(p);
        }
    }

    fn dropped(&self, id: UttId) {
        self.report(LaneProgress::Stopped(id));
    }
}

/// A notice that must not be lost to speech of another class: priority `Message` that
/// survives focus changes (the daemon's notices, `Reader::announce`). Ordinary `Message`
/// presentations, key echoes and confirmations stay latest-wins.
fn is_protected(u: &Utterance) -> bool {
    u.prio == Prio::Message && u.survives_focus_change
}

impl LaneShared {
    /// Put `u` at the front of the FIFO. A full FIFO drops it, counted.
    fn queue_front(&self, u: Utterance) {
        let mut q = lock(&self.inbox);
        if q.len() >= FIFO_CAPACITY {
            drop(q);
            self.stats.inbox_dropped.fetch_add(1, Ordering::Relaxed);
            self.dropped(u.id);
            return;
        }
        q.push_front(u);
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Producer side of the lane. Cheap to clone; every method is non-blocking.
#[derive(Clone, Debug)]
pub struct SpeechHandle {
    shared: Arc<LaneShared>,
}

impl SpeechHandle {
    /// Queue an utterance. Never blocks, never fails: a stale or surplus utterance is dropped
    /// and counted.
    pub fn submit(&self, u: Utterance) {
        let s = &self.shared;
        if s.muted.load(Ordering::Acquire) {
            s.stats.muted_dropped.fetch_add(1, Ordering::Relaxed);
            s.dropped(u.id);
            return;
        }
        if !u.is_valid(s.epoch.current()) {
            s.stats.stale_dropped.fetch_add(1, Ordering::Relaxed);
            s.dropped(u.id);
            return;
        }
        // A notification never takes the single interrupting slot (M4b): it would replace a
        // focus utterance the lane has not picked up yet. It queues behind it.
        let interrupts = u.prio != Prio::Notification
            && (u.prio == Prio::Interrupt || u.epoch.0 > s.inflight_epoch.load(Ordering::Acquire));
        if interrupts {
            let mut slot = lock(&s.slot);
            match slot.take() {
                Some(old) if old.epoch > u.epoch => {
                    // An older interrupt arrived late: the one in the slot is newer.
                    *slot = Some(old);
                    drop(slot);
                    if is_protected(&u) {
                        // A notice survives its epoch: it follows what is in the slot.
                        s.queue_front(u);
                        s.wake.notify_one();
                    } else {
                        s.stats.stale_dropped.fetch_add(1, Ordering::Relaxed);
                        s.dropped(u.id);
                    }
                    return;
                }
                Some(old) if is_protected(&old) && u.prio != Prio::Message => {
                    // A notice is not displaced by speech of another class (a key echo, a
                    // confirmation): the newcomer takes the slot and speaks at once, the
                    // notice is queued right behind it.
                    *slot = Some(u);
                    drop(slot);
                    s.queue_front(old);
                    s.wake.notify_one();
                    return;
                }
                Some(old) => {
                    s.stats.superseded.fetch_add(1, Ordering::Relaxed);
                    s.dropped(old.id);
                }
                None => {}
            }
            *slot = Some(u);
        } else {
            let mut q = lock(&s.inbox);
            if q.len() >= FIFO_CAPACITY {
                s.stats.inbox_dropped.fetch_add(1, Ordering::Relaxed);
                s.dropped(u.id);
                return;
            }
            q.push_back(u);
        }
        s.wake.notify_one();
    }

    /// The cached backend voice inventory for `lang`, at most 60 s old (ADR-0011 §2.5). A miss
    /// or an expired entry schedules one query off the speech path and returns `None`: the
    /// caller serves configured/current voices with `complete = false`.
    pub fn voices(&self, lang: &str) -> Option<VoiceInventory> {
        let key = lang.trim().to_ascii_lowercase();
        let now = Instant::now();
        {
            let cache = lock(&self.shared.voice_cache);
            if let Some((at, inv)) = cache.get(&key)
                && now.saturating_duration_since(*at) < VOICES_TTL
            {
                return Some(inv.clone());
            }
        }
        let mut asked = lock(&self.shared.voice_asked);
        if asked
            .get(&key)
            .is_some_and(|at| now.saturating_duration_since(*at) < Duration::from_millis(750))
        {
            return None;
        }
        asked.insert(key.clone(), now);
        drop(asked);
        self.control(SpeechControl::RequestVoices { lang: key });
        None
    }

    /// Attach or detach the speech viewer observer. With `None` the lane pays one atomic load
    /// per utterance and sends nothing (ADR-0011 §2.6).
    pub fn set_tap(&self, tap: Option<SpeechTap>) {
        let on = tap.is_some();
        *lock(&self.shared.tap) = tap;
        self.shared.tap_on.store(on, Ordering::Release);
    }

    /// Queue one utterance spoken with a named voice for this utterance only (Control1
    /// `Speech.PreviewVoice`). Never blocks; the normal queue and cancellation rules apply.
    pub fn submit_preview(&self, u: Utterance, voice: Option<Arc<str>>) {
        if let Some(v) = voice {
            let s = &self.shared;
            let mut map = lock(&s.voice_override);
            if map.len() >= 64 {
                map.clear();
            }
            map.insert(u.id, v);
        }
        self.submit(u);
    }

    /// Whether the speech client was connected at the lane's last wake-up (false before the
    /// first wake-up and after a lost connection).
    pub fn is_up(&self) -> bool {
        self.shared.client_up.load(Ordering::Acquire)
    }

    /// Queue a chunk of a reading (say-all, ADR-0007 SA-2) and report its progress.
    ///
    /// The `first` chunk is submitted like any utterance, so it interrupts what is being
    /// spoken. The others are **queued**: they never take the interrupting slot, so they cannot
    /// replace the first chunk or each other, whether the server is up or down, and ordinary
    /// speech keeps newest-wins. Every way the lane can lose a tracked utterance (replaced,
    /// stale, dropped, muted, discarded) is reported as `Stopped`, so the reader's book-keeping
    /// cannot leak a phantom chunk.
    pub fn submit_say_all(&self, u: Utterance, first: bool) {
        let s = &self.shared;
        {
            let mut t = lock(&s.tracked);
            if t.len() >= MAX_TRACKED {
                t.clear();
            }
            t.insert(u.id);
        }
        if first {
            self.submit(u);
            return;
        }
        if s.muted.load(Ordering::Acquire) {
            s.stats.muted_dropped.fetch_add(1, Ordering::Relaxed);
            s.dropped(u.id);
            return;
        }
        if !u.is_valid(s.epoch.current()) {
            s.stats.stale_dropped.fetch_add(1, Ordering::Relaxed);
            s.dropped(u.id);
            return;
        }
        {
            let mut q = lock(&s.inbox);
            if q.len() >= FIFO_CAPACITY {
                s.stats.inbox_dropped.fetch_add(1, Ordering::Relaxed);
                s.dropped(u.id);
                return;
            }
            q.push_back(u);
        }
        s.wake.notify_one();
    }

    /// Queue a control. Never blocks. `Mute` takes effect for later `submit`s at once.
    pub fn control(&self, c: SpeechControl) {
        let s = &self.shared;
        if let SpeechControl::Mute(m) = &c {
            s.muted.store(*m, Ordering::Release);
            // Speech is switched off: cues asked for before the toggle must not sound after it.
            if *m {
                let dropped = {
                    let mut q = lock(&s.cues);
                    let n = q.len();
                    q.clear();
                    n
                };
                if dropped > 0 {
                    s.stats
                        .cues_unplayable
                        .fetch_add(dropped as u64, Ordering::Relaxed);
                }
            }
        }
        {
            let mut q = lock(&s.controls);
            if q.len() >= CONTROL_CAPACITY {
                q.pop_front();
            }
            q.push_back(c);
        }
        s.wake.notify_one();
    }

    /// Ask for a cue. Never blocks. The cue carries the current epoch: if the epoch moves on
    /// before the lane sends it, it is dropped like stale speech. The same cue asked for twice
    /// while waiting is one cue. While speech is muted no cue plays.
    pub fn cue(&self, id: CueId) {
        let s = &self.shared;
        if s.muted.load(Ordering::Acquire) {
            s.stats.cues_unplayable.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let epoch = s.epoch.current();
        {
            let mut q = lock(&s.cues);
            if let Some(slot) = q.iter_mut().find(|(c, _)| *c == id) {
                slot.1 = epoch;
            } else {
                if q.len() >= CUE_CAPACITY {
                    q.pop_front();
                    s.stats.cues_dropped.fetch_add(1, Ordering::Relaxed);
                }
                q.push_back((id, epoch));
            }
        }
        s.wake.notify_one();
    }

    /// How the active server plays cues, as of the lane's last wake-up.
    pub fn cue_support(&self) -> CueSupport {
        CueSupport::from_u8(self.shared.cue_support.load(Ordering::Acquire))
    }

    /// Report the progress of the utterances submitted with [`Self::submit_say_all`] to `tx`.
    pub fn set_progress(&self, tx: mpsc::Sender<LaneProgress>) {
        *lock(&self.shared.progress) = Some(tx);
    }

    /// The `EpochCell` was advanced: wake the lane so it cancels stale speech now.
    pub fn notify_epoch(&self) {
        self.shared.wake.notify_one();
    }

    pub fn stats(&self) -> SpeechStats {
        let c = &self.shared.stats;
        let g = |a: &AtomicU64| a.load(Ordering::Relaxed);
        SpeechStats {
            spoken: g(&c.spoken),
            replaced: g(&c.replaced),
            stale_dropped: g(&c.stale_dropped),
            replace_slow: g(&c.replace_slow),
            superseded: g(&c.superseded),
            inbox_dropped: g(&c.inbox_dropped),
            muted_dropped: g(&c.muted_dropped),
            submit_failed: g(&c.submit_failed),
            failed: g(&c.failed),
            cues_sent: g(&c.cues_sent),
            cues_stale: g(&c.cues_stale),
            cues_unplayable: g(&c.cues_unplayable),
            cues_dropped: g(&c.cues_dropped),
        }
    }
}

#[derive(Debug)]
pub struct SpeechLane;

impl SpeechLane {
    /// Run the lane in `tasks` (its owner and cancellation path).
    pub fn spawn(
        tasks: &mut TaskSet,
        epoch: Arc<EpochCell>,
        client: Box<dyn SpeechClient>,
        cfg: LaneConfig,
    ) -> SpeechHandle {
        let shared = Arc::new(LaneShared {
            slot: Mutex::new(None),
            inbox: Mutex::new(VecDeque::with_capacity(FIFO_CAPACITY)),
            controls: Mutex::new(VecDeque::new()),
            cues: Mutex::new(VecDeque::with_capacity(CUE_CAPACITY)),
            cue_support: AtomicU8::new(CueSupport::None.to_u8()),
            muted: AtomicBool::new(false),
            wake: Notify::new(),
            epoch,
            inflight_epoch: AtomicU64::new(0),
            stats: Counters::default(),
            progress: Mutex::new(None),
            tracked: Mutex::new(HashSet::new()),
            voice_override: Mutex::new(HashMap::new()),
            client_up: AtomicBool::new(false),
            tap: Mutex::new(None),
            tap_on: AtomicBool::new(false),
            voice_cache: Mutex::new(HashMap::new()),
            voice_asked: Mutex::new(HashMap::new()),
        });
        let lane = Lane::new(Arc::clone(&shared), client, cfg);
        tasks.spawn("speech-lane", lane.run());
        SpeechHandle { shared }
    }
}

fn connected(h: ClientHealth) -> bool {
    match h {
        ClientHealth::Ready | ClientHealth::Degraded => true,
        ClientHealth::Connecting | ClientHealth::Down => false,
    }
}

/// Bound on state-machine messages produced by one wake-up (feedback loops cannot spin).
const MAX_FOLLOWUPS: usize = 64;

/// Remaining language parts of the utterance whose first part is being spoken (M12). A server
/// holds one `SPEAK` at a time, so the next part goes out when the previous part ends.
struct RemainingParts {
    id: UttId,
    parts: VecDeque<SpokenPart>,
    started: bool,
}

struct Lane {
    shared: Arc<LaneShared>,
    client: Box<dyn SpeechClient>,
    cfg: LaneConfig,
    queue: SpeechQueue,
    store: HashMap<UttId, Utterance>,
    verbalizer: Verbalizer,
    /// Cached language/voice plan from `cfg.voice_setup` (rebuilt only on `SetVoice`).
    lang_plan: LangPlan,
    remaining: Option<RemainingParts>,
    seen_epoch: Epoch,
    was_connected: bool,
    followups: VecDeque<SpeechMsg>,
    /// When each cue was last sent, for `cue_min_gap`.
    last_cue: HashMap<CueId, Instant>,
}

impl Lane {
    fn new(shared: Arc<LaneShared>, client: Box<dyn SpeechClient>, cfg: LaneConfig) -> Self {
        let atomic = client.caps().atomic_replace;
        let seen_epoch = shared.epoch.current();
        let lang_plan = cfg
            .voice_setup
            .as_ref()
            .map(LangPlan::from_setup)
            .unwrap_or_default();
        Self {
            shared,
            client,
            cfg,
            queue: SpeechQueue::new(atomic),
            store: HashMap::new(),
            verbalizer: Verbalizer,
            lang_plan,
            remaining: None,
            seen_epoch,
            was_connected: true,
            followups: VecDeque::new(),
            last_cue: HashMap::new(),
        }
    }

    async fn run(mut self) {
        if let Some(p) = &self.cfg.probe {
            p.check_test_panic();
        }
        let probe = self.cfg.probe.clone();
        // Start disconnected if the client is not up yet: intents queue in the state machine.
        self.was_connected = connected(self.client.health());
        if !self.was_connected {
            self.feed(SpeechMsg::TransportLost);
        }
        let mut events_closed = false;
        loop {
            let poll = if self.was_connected {
                self.cfg.idle_poll
            } else {
                self.cfg.down_poll
            };
            let tick_at = match self.queue.state() {
                SpeechState::Replacing { deadline, .. } => Some(deadline),
                SpeechState::Idle
                | SpeechState::Speaking { .. }
                | SpeechState::Paused { .. }
                | SpeechState::Disconnected { .. } => None,
            };
            let tick_at = tick_at.or_else(|| self.queue.next_wake(Instant::now()));
            let sleep = match tick_at {
                Some(d) => d.saturating_duration_since(Instant::now()).min(poll),
                None => poll,
            };
            let shared = Arc::clone(&self.shared);
            tokio::select! {
                biased;
                () = async {
                    match &probe {
                        Some(p) => p.wait().await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    if let Some(p) = &probe {
                        p.answer();
                    }
                }
                ev = self.client.events().recv(), if !events_closed => {
                    if let Some(ev) = ev {
                        // A non-final part ending may start the next part: process queued
                        // controls, intents and epoch advances first so a stop or replace is
                        // never overtaken by a continuation part.
                        if matches!(
                            &ev,
                            SpeechEvent::Ended(id)
                                if self.remaining.as_ref().is_some_and(|r| r.id == *id)
                        ) {
                            self.pump();
                        }
                        self.on_event(&ev);
                    } else {
                        // The client is gone for good: no busy loop on a closed channel.
                        events_closed = true;
                        self.feed(SpeechMsg::TransportLost);
                    }
                }
                () = shared.wake.notified() => {}
                () = tokio::time::sleep(sleep) => {}
            }
            self.pump();
        }
    }

    fn on_event(&mut self, ev: &SpeechEvent) {
        // M12: a non-final language part ending starts the next part of the same utterance; the
        // utterance as a whole has not ended (no `Ended` report, no queue advance).
        if let SpeechEvent::Ended(id) = *ev
            && self.remaining.as_ref().is_some_and(|r| r.id == id)
        {
            if self.send_next_part(id) {
                return;
            }
            self.remaining = None;
        }
        if let SpeechEvent::Started(id) = *ev
            && let Some(r) = self.remaining.as_mut()
            && r.id == id
        {
            if r.started {
                // A continuation part starting: `Started` was already reported for the utterance.
                return;
            }
            r.started = true;
        }
        if let SpeechEvent::Stopped(id) | SpeechEvent::Error(id, _) = *ev {
            self.clear_remaining_for(id);
        }
        match *ev {
            SpeechEvent::Started(id) => self.shared.report(LaneProgress::Started(id)),
            SpeechEvent::Ended(id) => self.shared.report(LaneProgress::Ended(id)),
            SpeechEvent::Stopped(id) => {
                self.shared.dropped(id);
            }
            SpeechEvent::Error(id, _) => {
                self.shared.stats.failed.fetch_add(1, Ordering::Relaxed);
                self.shared.dropped(id);
            }
            SpeechEvent::Accepted(_) | SpeechEvent::Mark(..) | SpeechEvent::AudioProgress(..) => {}
        }
        match *ev {
            SpeechEvent::Started(id) => self.feed(SpeechMsg::Started(id)),
            SpeechEvent::Ended(id) => {
                self.store.remove(&id);
                self.feed(SpeechMsg::Ended(id));
            }
            SpeechEvent::Stopped(id) => {
                self.store.remove(&id);
                self.feed(SpeechMsg::Stopped(id));
            }
            SpeechEvent::Error(id, _) => {
                self.store.remove(&id);
                self.feed(SpeechMsg::Failed(id));
            }
            SpeechEvent::Accepted(_) | SpeechEvent::Mark(..) | SpeechEvent::AudioProgress(..) => {}
        }
    }

    /// Send the next pending language part of `id`. `true` when a part was sent (the caller must
    /// not treat the previous part's `Ended` as the utterance ending); `false` when the last part
    /// just ended or there is no next part.
    fn send_next_part(&mut self, id: UttId) -> bool {
        let Some(r) = self.remaining.as_mut() else {
            return false;
        };
        if r.id != id {
            return false;
        }
        let Some(part) = r.parts.pop_front() else {
            return false;
        };
        let Some(u) = self.store.get(&id).cloned() else {
            self.remaining = None;
            return false;
        };
        if !u.is_valid(self.shared.epoch.current()) {
            self.shared
                .stats
                .stale_dropped
                .fetch_add(1, Ordering::Relaxed);
            self.remaining = None;
            return false;
        }
        let cmd = Self::speak_cmd(id, part);
        self.send(cmd, Some((&u, false)));
        true
    }

    /// Drop queued cues whose epoch is at or before `through` (`None`: every queued cue): a
    /// stopped or replaced utterance must not be followed by a cue asked for it.
    fn clear_cues_through(&mut self, through: Option<Epoch>) {
        let dropped = {
            let mut q = lock(&self.shared.cues);
            let before = q.len();
            match through {
                Some(epoch) => q.retain(|(_, e)| *e > epoch),
                None => q.clear(),
            }
            before - q.len()
        };
        if dropped > 0 {
            self.shared
                .stats
                .cues_unplayable
                .fetch_add(dropped as u64, Ordering::Relaxed);
        }
    }

    fn clear_remaining_for(&mut self, id: UttId) {
        if self.remaining.as_ref().is_some_and(|r| r.id == id) {
            self.remaining = None;
        }
    }

    /// Everything that may have changed since the last wake-up.
    fn pump(&mut self) {
        // Controls first: "rate 55" is spoken at rate 55 (ADR-0005 6.2).
        let controls: Vec<SpeechControl> = lock(&self.shared.controls).drain(..).collect();
        for c in controls {
            self.apply_control(c);
        }
        // New intents first: an interrupt that arrives together with the epoch advance that
        // made the running utterance stale becomes one `Replace`, not `Stop` then `Speak`.
        let slot = lock(&self.shared.slot).take();
        let fifo: Vec<Utterance> = lock(&self.shared.inbox).drain(..).collect();
        for u in slot.into_iter().chain(fifo) {
            self.store.insert(u.id, u.clone());
            self.feed(SpeechMsg::Intent(UttMeta::from(&u)));
        }
        let now_epoch = self.shared.epoch.current();
        if now_epoch != self.seen_epoch {
            self.seen_epoch = now_epoch;
            self.feed(SpeechMsg::EpochAdvanced);
        }
        let now_connected = connected(self.client.health());
        self.shared
            .client_up
            .store(now_connected, Ordering::Release);
        self.pump_cues(now_connected);
        if now_connected != self.was_connected {
            self.was_connected = now_connected;
            self.feed(if now_connected {
                SpeechMsg::Reconnected
            } else {
                SpeechMsg::TransportLost
            });
        }
        if matches!(self.queue.state(), SpeechState::Replacing { .. }) {
            self.feed(SpeechMsg::Tick);
        } else if matches!(self.queue.state(), SpeechState::Idle) && self.queue.queued() > 0 {
            // Something waited (a notification in its grace): start it if it may start now.
            self.feed(SpeechMsg::Tick);
        }
        // Utterances that were never handed on and are not tracked any more must not pile up.
        if self.store.len() > 4 * FIFO_CAPACITY {
            let lost: Vec<UttId> = self.store.keys().copied().collect();
            self.store.clear();
            self.remaining = None;
            for id in lost {
                self.shared.dropped(id);
            }
        }
    }

    /// Send the cues asked for since the last wake-up. Speech was handled first, so a cue never
    /// delays the utterance of the same key press.
    fn pump_cues(&mut self, up: bool) {
        let support = if up {
            self.client.cue_support()
        } else {
            CueSupport::None
        };
        self.shared
            .cue_support
            .store(support.to_u8(), Ordering::Release);
        let cues: Vec<(CueId, Epoch)> = lock(&self.shared.cues).drain(..).collect();
        let st = &self.shared.stats;
        // Muted speech plays no cue, including one that was already waiting when mute arrived.
        if self.shared.muted.load(Ordering::Acquire) {
            st.cues_unplayable
                .fetch_add(cues.len() as u64, Ordering::Relaxed);
            return;
        }
        let current = self.shared.epoch.current();
        for (id, epoch) in cues {
            if support == CueSupport::None
                || (id.requires_overlap() && support != CueSupport::Overlap)
            {
                st.cues_unplayable.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            if epoch < current {
                st.cues_stale.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let now = Instant::now();
            if let Some(at) = self.last_cue.get(&id)
                && now.saturating_duration_since(*at) < self.cfg.cue_min_gap
            {
                st.cues_dropped.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            match self.client.submit(SpeechCmd::Cue(id)) {
                Ok(()) => {
                    self.last_cue.insert(id, now);
                    st.cues_sent.fetch_add(1, Ordering::Relaxed);
                    self.tap_cue(id);
                }
                // A missed cue is not worth a state change: a dead client shows in `health`.
                Err(SubmitError::Full | SubmitError::Disconnected) => {
                    st.cues_dropped.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }

    fn apply_control(&mut self, c: SpeechControl) {
        match c {
            SpeechControl::SetParams(p) => {
                self.cfg.voice_params = Some(p);
                self.send(SpeechCmd::SetParams(p), None);
            }
            SpeechControl::SetVoice(v) => {
                self.lang_plan = LangPlan::from_setup(&v);
                self.cfg.voice_setup = Some(v.clone());
                self.send(SpeechCmd::Configure(v), None);
            }
            SpeechControl::SetCapitals(fx) => self.cfg.capital = fx,
            SpeechControl::Pause => self.feed(SpeechMsg::Pause),
            SpeechControl::Resume => self.feed(SpeechMsg::Resume),
            // Applied at `submit`; nothing to do on the lane.
            SpeechControl::Mute(_) => {}
            SpeechControl::RequestVoices { lang } => {
                let (tx, mut rx) = mpsc::channel(1);
                if !self.client.request_voices(&lang, tx) {
                    lock(&self.shared.voice_asked).remove(&lang);
                    return;
                }
                let shared = Arc::clone(&self.shared);
                let Ok(handle) = tokio::runtime::Handle::try_current() else {
                    lock(&self.shared.voice_asked).remove(&lang);
                    return;
                };
                handle.spawn(async move {
                    if let Some(inv) = rx.recv().await {
                        lock(&shared.voice_cache).insert(lang.clone(), (Instant::now(), inv));
                    }
                    lock(&shared.voice_asked).remove(&lang);
                });
            }
        }
    }

    /// Feed one message and everything it causes.
    fn feed(&mut self, msg: SpeechMsg) {
        self.followups.push_back(msg);
        let mut budget = MAX_FOLLOWUPS;
        while let Some(m) = self.followups.pop_front() {
            if budget == 0 {
                self.followups.clear();
                break;
            }
            budget -= 1;
            let effects = self
                .queue
                .handle(m, Instant::now(), self.shared.epoch.current());
            for e in effects {
                self.exec(e);
            }
        }
    }

    /// The capital effects this client can carry out: a sound icon only where the server plays
    /// one (otherwise it would be spoken as a word or lost).
    fn capital_fx(&self) -> CapitalFx {
        let mut fx = self.cfg.capital;
        fx.cue &= self.client.caps().sound_icons;
        fx
    }

    fn tap(&self) -> Option<SpeechTap> {
        if !self.shared.tap_on.load(Ordering::Acquire) {
            return None;
        }
        lock(&self.shared.tap).clone()
    }

    fn tap_speak(&self, u: &Utterance, first: &SpokenPart, rest: &VecDeque<SpokenPart>) {
        let Some(t) = self.tap() else { return };
        if (t.gate)(u.id) {
            return;
        }
        let mut text = String::new();
        for part in std::iter::once(first).chain(rest.iter()) {
            if part.text.text.is_empty() {
                continue;
            }
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(&part.text.text);
        }
        let lang = u.lang.clone().or_else(|| first.text.lang.clone());
        let _ = t.tx.try_send(TapEvent::Speak {
            id: u.id,
            epoch: u.epoch,
            prio: u.prio,
            lang,
            text: Arc::from(text),
        });
    }

    fn tap_stop_all(&self) {
        if let Some(t) = self.tap() {
            let _ = t.tx.try_send(TapEvent::StopAll);
        }
    }

    fn tap_cue(&self, cue: CueId) {
        if let Some(t) = self.tap() {
            let _ = t.tx.try_send(TapEvent::Cue { cue, audible: true });
        }
    }

    fn speak_cmd(id: UttId, part: SpokenPart) -> SpeechCmd {
        SpeechCmd::Speak {
            id,
            text: part.text,
            voice: part.voice,
            marks: false,
        }
    }

    /// The utterance's per-language parts and the pending remainder (M12). With switching off
    /// or one language this is exactly one part and no remainder.
    fn split_parts(&mut self, u: &Utterance) -> (SpokenPart, VecDeque<SpokenPart>) {
        let over = lock(&self.shared.voice_override).remove(&u.id);
        let parts = self.verbalizer.parts(u, self.capital_fx(), &self.lang_plan);
        let mut it = parts.into_iter();
        match it.next() {
            Some(mut first) => {
                if let Some(v) = &over {
                    first.voice = VoiceRef::Named(Arc::clone(v));
                }
                let mut rest: VecDeque<SpokenPart> = it.collect();
                if let Some(v) = &over {
                    for p in &mut rest {
                        p.voice = VoiceRef::Named(Arc::clone(v));
                    }
                }
                (first, rest)
            }
            None => (
                SpokenPart {
                    text: gorca_output_api::Verbalized::plain(Arc::from(""), u.lang.clone()),
                    voice: match &over {
                        Some(v) => VoiceRef::Named(Arc::clone(v)),
                        None => VoiceRef::Default,
                    },
                },
                VecDeque::new(),
            ),
        }
    }

    fn arm_remaining(&mut self, id: UttId, rest: VecDeque<SpokenPart>) {
        self.remaining = (!rest.is_empty()).then_some(RemainingParts {
            id,
            parts: rest,
            started: false,
        });
    }

    /// The utterance for `id` if it may still be spoken (E-2 at send time).
    fn sendable(&mut self, id: UttId) -> Option<Utterance> {
        let u = self.store.get(&id)?.clone();
        if u.is_valid(self.shared.epoch.current()) {
            Some(u)
        } else {
            self.shared
                .stats
                .stale_dropped
                .fetch_add(1, Ordering::Relaxed);
            self.store.remove(&id);
            self.shared.dropped(id);
            // The state machine thinks it started this one: tell it that it ended.
            self.followups.push_back(SpeechMsg::Stopped(id));
            None
        }
    }

    fn send(&mut self, cmd: SpeechCmd, utt: Option<(&Utterance, bool)>) {
        match self.client.submit(cmd) {
            Ok(()) => {
                if let Some((u, first)) = utt {
                    if first {
                        self.shared.stats.spoken.fetch_add(1, Ordering::Relaxed);
                    }
                    self.shared
                        .inflight_epoch
                        .store(u.epoch.0, Ordering::Release);
                }
            }
            Err(SubmitError::Full) => {
                self.shared
                    .stats
                    .submit_failed
                    .fetch_add(1, Ordering::Relaxed);
                if let Some((u, _)) = utt {
                    self.store.remove(&u.id);
                    self.clear_remaining_for(u.id);
                    self.shared.dropped(u.id);
                    self.followups.push_back(SpeechMsg::Failed(u.id));
                }
            }
            Err(SubmitError::Disconnected) => {
                self.shared
                    .stats
                    .submit_failed
                    .fetch_add(1, Ordering::Relaxed);
                if let Some((u, _)) = utt {
                    self.store.remove(&u.id);
                    self.clear_remaining_for(u.id);
                    self.shared.dropped(u.id);
                }
                self.followups.push_back(SpeechMsg::TransportLost);
            }
        }
    }

    fn exec(&mut self, e: SpeechEffect) {
        match e {
            SpeechEffect::Speak(id) => {
                if let Some(u) = self.sendable(id) {
                    let (first, rest) = self.split_parts(&u);
                    self.tap_speak(&u, &first, &rest);
                    self.arm_remaining(u.id, rest);
                    let cmd = Self::speak_cmd(u.id, first);
                    self.send(cmd, Some((&u, true)));
                }
            }
            SpeechEffect::Replace { stop, then } => {
                let stop_epoch = self.store.remove(&stop).map(|u| u.epoch);
                self.clear_remaining_for(stop);
                self.shared.dropped(stop);
                if let Some(epoch) = stop_epoch {
                    self.clear_cues_through(Some(epoch));
                }
                match self.sendable(then) {
                    Some(u) => {
                        let (first, rest) = self.split_parts(&u);
                        self.tap_speak(&u, &first, &rest);
                        self.arm_remaining(u.id, rest);
                        let cmd = SpeechCmd::Replace {
                            stop,
                            then: Box::new(Self::speak_cmd(u.id, first)),
                        };
                        self.shared.stats.replaced.fetch_add(1, Ordering::Relaxed);
                        self.send(cmd, Some((&u, true)));
                    }
                    // The newcomer is already stale: just silence the old one.
                    None => self.send(SpeechCmd::Stop { id: stop }, None),
                }
            }
            SpeechEffect::Stop(id) => {
                let stop_epoch = self.store.remove(&id).map(|u| u.epoch);
                self.clear_remaining_for(id);
                self.shared.dropped(id);
                if let Some(epoch) = stop_epoch {
                    self.clear_cues_through(Some(epoch));
                }
                self.send(SpeechCmd::Stop { id }, None);
            }
            SpeechEffect::StopAll => {
                self.remaining = None;
                self.clear_cues_through(None);
                self.tap_stop_all();
                self.send(SpeechCmd::StopAll, None);
            }
            SpeechEffect::Pause => self.send(SpeechCmd::Pause, None),
            SpeechEffect::Resume => self.send(SpeechCmd::Resume, None),
            SpeechEffect::Discard(id) => {
                // The state machine drops an utterance that was valid at submit but is stale
                // by the time the lane runs (E-2), or one the FIFO has no room for. Count it:
                // a silent drop made "submitted" and "spoken" disagree without a reason.
                self.clear_remaining_for(id);
                match self.store.remove(&id) {
                    Some(u) if !u.is_valid(self.shared.epoch.current()) => {
                        self.shared
                            .stats
                            .stale_dropped
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    Some(_) => {
                        self.shared
                            .stats
                            .inbox_dropped
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    None => {}
                }
                self.shared.dropped(id);
            }
            SpeechEffect::CountReplaceSlow => {
                self.shared
                    .stats
                    .replace_slow
                    .fetch_add(1, Ordering::Relaxed);
            }
            SpeechEffect::ResendVoiceParams => {
                // The voice first: a module switch may reset the rate on some servers.
                if let Some(v) = self.cfg.voice_setup.clone() {
                    self.send(SpeechCmd::Configure(v), None);
                }
                if let Some(p) = self.cfg.voice_params {
                    self.send(SpeechCmd::SetParams(p), None);
                }
            }
            // Reconnection is the client's job (FailoverClient); the queue consumed the rest.
            SpeechEffect::Reconnect
            | SpeechEffect::Enqueue(_)
            | SpeechEffect::PurgeStale
            | SpeechEffect::PopNext
            | SpeechEffect::DiscardOlderThan(_) => {}
        }
    }
}

#[cfg(test)]
#[allow(clippy::wildcard_enum_match_arm)]
mod tests {
    use super::*;
    use crate::fake::{FakeCtl, eventually, fake_client};
    use gorca_model::{Segment, SegmentKind};
    use smallvec::smallvec;

    const WAIT: Duration = Duration::from_secs(2);

    fn utt(id: u64, epoch: u64, prio: Prio, text: &str) -> Utterance {
        Utterance {
            id: UttId(id),
            segments: smallvec![Segment::new(Arc::from(text), SegmentKind::Text)],
            lang: None,
            epoch: Epoch(epoch),
            prio,
            may_refine: false,
            survives_focus_change: false,
            ttl_secs: 0,
            refines: None,
        }
    }

    fn start(
        atomic: bool,
        health: ClientHealth,
    ) -> (SpeechHandle, FakeCtl, Arc<EpochCell>, TaskSet) {
        let (client, ctl) = fake_client(atomic, health);
        let epoch = Arc::new(EpochCell::new());
        let mut tasks = TaskSet::new(gorca_rt::CancellationToken::new());
        let cfg = LaneConfig {
            down_poll: Duration::from_millis(5),
            idle_poll: Duration::from_millis(5),
            ..LaneConfig::default()
        };
        let h = SpeechLane::spawn(&mut tasks, Arc::clone(&epoch), Box::new(client), cfg);
        (h, ctl, epoch, tasks)
    }

    fn start_with_cues(cue: CueSupport) -> (SpeechHandle, FakeCtl, Arc<EpochCell>, TaskSet) {
        let (client, ctl) = crate::fake::fake_client_with_cues(ClientHealth::Ready, cue);
        let epoch = Arc::new(EpochCell::new());
        let mut tasks = TaskSet::new(gorca_rt::CancellationToken::new());
        let cfg = LaneConfig {
            down_poll: Duration::from_millis(5),
            idle_poll: Duration::from_millis(5),
            ..LaneConfig::default()
        };
        let h = SpeechLane::spawn(&mut tasks, Arc::clone(&epoch), Box::new(client), cfg);
        (h, ctl, epoch, tasks)
    }

    fn speaks(ctl: &FakeCtl) -> Vec<u64> {
        ctl.cmds()
            .iter()
            .filter_map(|c| match c {
                SpeechCmd::Speak { id, .. } => Some(id.0),
                SpeechCmd::Replace { then, .. } => match &**then {
                    SpeechCmd::Speak { id, .. } => Some(id.0),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn first_utterance_is_a_plain_speak_with_verbalized_text() {
        let (h, ctl, epoch, _t) = start(true, ClientHealth::Ready);
        let e = epoch.advance();
        h.submit(utt(1, e.0, Prio::Interrupt, "OK"));
        assert!(eventually(WAIT, || !ctl.cmds().is_empty()).await);
        match &ctl.cmds()[0] {
            SpeechCmd::Speak { id, text, .. } => {
                assert_eq!(*id, UttId(1));
                assert_eq!(&*text.text, "OK");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_focus_storm_speaks_only_the_last_focus() {
        let (h, ctl, epoch, _t) = start(true, ClientHealth::Ready);
        // current_thread runtime: the lane cannot run until we await, so this is the whole storm.
        for i in 1..=100u64 {
            let e = epoch.advance();
            h.submit(utt(i, e.0, Prio::Interrupt, &format!("item {i}")));
        }
        h.notify_epoch();
        assert!(eventually(WAIT, || !ctl.cmds().is_empty()).await);
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(speaks(&ctl), [100]);
        let s = h.stats();
        assert_eq!(s.spoken, 1);
        assert_eq!(s.superseded, 99);
    }

    #[tokio::test]
    async fn a_newer_focus_replaces_the_running_one_in_a_single_command() {
        let (h, ctl, epoch, _t) = start(true, ClientHealth::Ready);
        let e = epoch.advance();
        h.submit(utt(1, e.0, Prio::Interrupt, "one"));
        assert!(eventually(WAIT, || !ctl.cmds().is_empty()).await);
        ctl.send(SpeechEvent::Started(UttId(1)));
        let e = epoch.advance();
        h.submit(utt(2, e.0, Prio::Interrupt, "two"));
        assert!(eventually(WAIT, || ctl.cmds().len() == 2).await);
        match &ctl.cmds()[1] {
            SpeechCmd::Replace { stop, then } => {
                assert_eq!(*stop, UttId(1));
                assert!(matches!(&**then, SpeechCmd::Speak { id, .. } if *id == UttId(2)));
            }
            other => panic!("expected one Replace, got {other:?}"),
        }
        assert_eq!(h.stats().replaced, 1);
    }

    #[tokio::test]
    async fn ordinary_same_epoch_speech_keeps_newest_wins_in_the_slot() {
        let (h, ctl, epoch, _t) = start(true, ClientHealth::Ready);
        let e = epoch.advance();
        for i in 1..=3u64 {
            h.submit(utt(i, e.0, Prio::Text, &format!("item {i}")));
        }
        assert!(eventually(WAIT, || !ctl.cmds().is_empty()).await);
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(speaks(&ctl), [3]);
    }

    /// A handle with no lane behind it: the slot and the inbox stay where the producer left them.
    fn detached() -> (SpeechHandle, Arc<EpochCell>) {
        let epoch = Arc::new(EpochCell::new());
        let shared = Arc::new(LaneShared {
            slot: Mutex::new(None),
            inbox: Mutex::new(VecDeque::new()),
            controls: Mutex::new(VecDeque::new()),
            cues: Mutex::new(VecDeque::with_capacity(CUE_CAPACITY)),
            cue_support: AtomicU8::new(CueSupport::None.to_u8()),
            muted: AtomicBool::new(false),
            wake: Notify::new(),
            epoch: Arc::clone(&epoch),
            inflight_epoch: AtomicU64::new(0),
            stats: Counters::default(),
            progress: Mutex::new(None),
            tracked: Mutex::new(HashSet::new()),
            voice_override: Mutex::new(HashMap::new()),
            client_up: AtomicBool::new(false),
            tap: Mutex::new(None),
            tap_on: AtomicBool::new(false),
            voice_cache: Mutex::new(HashMap::new()),
            voice_asked: Mutex::new(HashMap::new()),
        });
        (SpeechHandle { shared }, epoch)
    }

    fn slot_id(h: &SpeechHandle) -> Option<u64> {
        lock(&h.shared.slot).as_ref().map(|u| u.id.0)
    }

    fn inbox_ids(h: &SpeechHandle) -> Vec<u64> {
        lock(&h.shared.inbox).iter().map(|u| u.id.0).collect()
    }

    fn notice(id: u64, epoch: u64, text: &str) -> Utterance {
        let mut u = utt(id, epoch, Prio::Message, text);
        u.survives_focus_change = true;
        u
    }

    #[test]
    fn a_pending_notice_is_not_overwritten_by_a_key_echo() {
        let (h, epoch) = detached();
        let e = epoch.advance();
        h.submit(notice(1, e.0, "application not responding"));
        h.submit(utt(2, e.0, Prio::Interrupt, "a"));
        // The echo owns the slot (spoken at once), the notice waits right behind it.
        assert_eq!((slot_id(&h), inbox_ids(&h)), (Some(2), vec![1]));
        assert_eq!(h.stats().superseded, 0);
    }

    #[test]
    fn a_notice_goes_ahead_of_queued_speech_and_survives_a_newer_epoch() {
        let (h, epoch) = detached();
        let e = epoch.advance();
        h.submit_say_all(utt(9, e.0, Prio::Text, "queued"), false);
        h.submit(notice(1, e.0, "insert stuck"));
        let e2 = epoch.advance();
        h.submit(utt(2, e2.0, Prio::Interrupt, "b"));
        assert_eq!((slot_id(&h), inbox_ids(&h)), (Some(2), vec![1, 9]));
        assert_eq!(h.stats().superseded, 0);
    }

    #[test]
    fn a_late_notice_follows_a_newer_interrupt_instead_of_being_dropped() {
        let (h, epoch) = detached();
        let e = epoch.advance();
        let e2 = epoch.advance();
        h.submit(utt(2, e2.0, Prio::Interrupt, "newer"));
        h.submit(notice(1, e.0, "late notice"));
        assert_eq!((slot_id(&h), inbox_ids(&h)), (Some(2), vec![1]));
        assert_eq!(h.stats().stale_dropped, 0);
        // An ordinary late utterance is still dropped.
        h.submit(utt(3, e.0, Prio::Interrupt, "late echo"));
        assert_eq!(h.stats().stale_dropped, 1);
    }

    #[test]
    fn same_class_notices_and_ordinary_messages_stay_latest_wins() {
        let (h, epoch) = detached();
        let e = epoch.advance();
        h.submit(notice(1, e.0, "one"));
        h.submit(notice(2, e.0, "two"));
        h.submit(utt(3, e.0, Prio::Message, "plain"));
        h.submit(utt(4, e.0, Prio::Interrupt, "echo"));
        assert_eq!((slot_id(&h), inbox_ids(&h)), (Some(4), vec![]));
        assert_eq!(h.stats().superseded, 3);
    }

    #[test]
    fn a_full_fifo_drops_the_displaced_notice_counted() {
        let (h, epoch) = detached();
        let e = epoch.advance();
        for i in 0..FIFO_CAPACITY as u64 {
            h.submit_say_all(utt(100 + i, e.0, Prio::Text, "fill"), false);
        }
        h.submit(notice(1, e.0, "n"));
        h.submit(utt(2, e.0, Prio::Interrupt, "echo"));
        let s = h.stats();
        assert_eq!((s.inbox_dropped, s.superseded), (1, 0));
        assert_eq!(slot_id(&h), Some(2));
    }

    #[tokio::test]
    async fn a_notice_and_a_key_echo_are_both_accounted_for_end_to_end() {
        let (h, ctl, epoch, _t) = start(true, ClientHealth::Ready);
        let e = epoch.advance();
        h.submit(notice(1, e.0, "notice"));
        h.submit(utt(2, e.0, Prio::Interrupt, "a"));
        assert!(eventually(WAIT, || speaks(&ctl).contains(&2)).await);
        let s = h.stats();
        // Never a silent loss: nothing is superseded, both reach the server or are counted.
        assert_eq!(s.superseded, 0);
        assert!(s.spoken >= 1);
    }

    #[tokio::test]
    async fn say_all_chunks_queue_behind_the_first_instead_of_replacing_it() {
        let (h, ctl, epoch, _t) = start(true, ClientHealth::Ready);
        let e = epoch.advance();
        h.submit_say_all(utt(1, e.0, Prio::Text, "chunk 1"), true);
        h.submit_say_all(utt(2, e.0, Prio::Text, "chunk 2"), false);
        h.submit_say_all(utt(3, e.0, Prio::Text, "chunk 3"), false);
        assert!(eventually(WAIT, || speaks(&ctl) == [1]).await);
        ctl.send(SpeechEvent::Started(UttId(1)));
        ctl.send(SpeechEvent::Ended(UttId(1)));
        assert!(eventually(WAIT, || speaks(&ctl) == [1, 2]).await);
        ctl.send(SpeechEvent::Ended(UttId(2)));
        assert!(eventually(WAIT, || speaks(&ctl) == [1, 2, 3]).await);
    }

    /// Probe P5 of the M3 review: the speech server is down when say-all starts.
    #[tokio::test]
    async fn say_all_chunks_all_reach_the_server_after_it_was_down_at_the_start() {
        let (h, ctl, epoch, _t) = start(true, ClientHealth::Down);
        let (tx, mut rx) = gorca_rt::mpsc::channel(64);
        h.set_progress(tx);
        let e = epoch.advance();
        h.submit_say_all(utt(1, e.0, Prio::Text, "chunk 1"), true);
        tokio::time::sleep(Duration::from_millis(150)).await;
        h.submit_say_all(utt(2, e.0, Prio::Text, "chunk 2"), false);
        h.submit_say_all(utt(3, e.0, Prio::Text, "chunk 3"), false);
        tokio::time::sleep(Duration::from_millis(30)).await;
        ctl.set_health(ClientHealth::Ready);
        for want in 1..=3u64 {
            assert!(eventually(WAIT, || speaks(&ctl).len() as u64 >= want).await);
            ctl.send(SpeechEvent::Started(UttId(want)));
            ctl.send(SpeechEvent::Ended(UttId(want)));
        }
        assert_eq!(
            speaks(&ctl),
            [1, 2, 3],
            "every chunk reaches the server, in order"
        );
        assert_eq!(h.stats().superseded, 0);
        let mut got = Vec::new();
        for _ in 0..6 {
            if let Ok(Some(p)) = tokio::time::timeout(WAIT, rx.recv()).await {
                got.push(p);
            }
        }
        assert_eq!(got.len(), 6, "{got:?}");
    }

    #[tokio::test]
    async fn only_say_all_chunks_report_progress() {
        let (h, ctl, epoch, _t) = start(true, ClientHealth::Ready);
        let (tx, mut rx) = gorca_rt::mpsc::channel(8);
        h.set_progress(tx);
        let e = epoch.advance();
        h.submit(utt(1, e.0, Prio::Interrupt, "an echo"));
        assert!(eventually(WAIT, || !ctl.cmds().is_empty()).await);
        ctl.send(SpeechEvent::Started(UttId(1)));
        ctl.send(SpeechEvent::Ended(UttId(1)));
        let e = epoch.advance();
        h.submit_say_all(utt(2, e.0, Prio::Text, "chunk"), true);
        assert!(eventually(WAIT, || speaks(&ctl) == [1, 2]).await);
        ctl.send(SpeechEvent::Started(UttId(2)));
        ctl.send(SpeechEvent::Ended(UttId(2)));
        ctl.send(SpeechEvent::Stopped(UttId(9)));
        let mut got = Vec::new();
        for _ in 0..2 {
            if let Ok(Some(p)) = tokio::time::timeout(WAIT, rx.recv()).await {
                got.push(p);
            }
        }
        assert_eq!(
            got,
            [
                LaneProgress::Started(UttId(2)),
                LaneProgress::Ended(UttId(2))
            ]
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(50), rx.recv())
                .await
                .is_err(),
            "nothing else reports"
        );
    }

    #[tokio::test]
    async fn a_replaced_or_stale_chunk_is_reported_stopped() {
        let (h, _ctl, epoch, _t) = start(true, ClientHealth::Down);
        let (tx, mut rx) = gorca_rt::mpsc::channel(8);
        h.set_progress(tx);
        let e = epoch.advance();
        // Two interrupting submissions in one slot: the first is replaced.
        h.submit_say_all(utt(1, e.0, Prio::Text, "one"), true);
        h.submit(utt(2, e.0, Prio::Interrupt, "two"));
        assert_eq!(
            tokio::time::timeout(WAIT, rx.recv()).await.ok().flatten(),
            Some(LaneProgress::Stopped(UttId(1)))
        );
        // A chunk of an epoch that is already over is dropped at once.
        let _ = epoch.advance();
        h.submit_say_all(utt(3, e.0, Prio::Text, "stale"), false);
        assert_eq!(
            tokio::time::timeout(WAIT, rx.recv()).await.ok().flatten(),
            Some(LaneProgress::Stopped(UttId(3)))
        );
    }

    #[tokio::test]
    async fn voice_params_reach_the_client_before_the_utterance_that_follows() {
        let (h, ctl, epoch, _t) = start(true, ClientHealth::Ready);
        let p = VoiceParams {
            rate: 10,
            pitch: 0,
            volume: 100,
        };
        // Queued together before the lane runs: the control still goes first.
        h.control(SpeechControl::SetParams(p));
        let e = epoch.advance();
        h.submit(utt(1, e.0, Prio::Interrupt, "rate 55"));
        assert!(eventually(WAIT, || ctl.cmds().len() >= 2).await);
        let cmds = ctl.cmds();
        assert_eq!(cmds[0], SpeechCmd::SetParams(p));
        assert!(matches!(&cmds[1], SpeechCmd::Speak { .. }));
    }

    fn capital_utt(id: u64, epoch: u64) -> Utterance {
        let mut u = utt(id, epoch, Prio::Interrupt, "A");
        u.segments[0].kind = SegmentKind::Capital;
        u
    }

    fn pitch_and_cue(ctl: &FakeCtl) -> Vec<(i8, Option<gorca_output_api::Cue>)> {
        ctl.cmds()
            .iter()
            .filter_map(|c| match c {
                SpeechCmd::Speak { text, .. } => Some((text.pitch_delta, text.cue)),
                SpeechCmd::Replace { then, .. } => match &**then {
                    SpeechCmd::Speak { text, .. } => Some((text.pitch_delta, text.cue)),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn a_capital_gets_the_effects_set_before_it_and_the_cue_only_where_it_can_play() {
        use gorca_output_api::Cue;
        // A server that cannot play sound icons: the pitch stays, the cue is dropped.
        let (h, ctl, epoch, _t) = start(true, ClientHealth::Ready);
        h.control(SpeechControl::SetCapitals(CapitalFx {
            pitch_delta: 12,
            cue: true,
        }));
        let e = epoch.advance();
        h.submit(capital_utt(1, e.0));
        assert!(eventually(WAIT, || !ctl.cmds().is_empty()).await);
        assert_eq!(pitch_and_cue(&ctl), [(12, None)]);
        // One that can: both reach it.
        let (client, ctl) = crate::fake::fake_client_with_sound_icons(ClientHealth::Ready);
        let epoch = Arc::new(EpochCell::new());
        let mut tasks = TaskSet::new(gorca_rt::CancellationToken::new());
        let h = SpeechLane::spawn(
            &mut tasks,
            Arc::clone(&epoch),
            Box::new(client),
            LaneConfig::default(),
        );
        h.control(SpeechControl::SetCapitals(CapitalFx {
            pitch_delta: 0,
            cue: true,
        }));
        let e = epoch.advance();
        h.submit(capital_utt(1, e.0));
        assert!(eventually(WAIT, || !ctl.cmds().is_empty()).await);
        assert_eq!(pitch_and_cue(&ctl), [(0, Some(Cue::Capital))]);
    }

    #[tokio::test]
    async fn the_voice_setup_goes_to_the_client_before_the_next_utterance() {
        let (h, ctl, epoch, _t) = start(true, ClientHealth::Ready);
        let v = VoiceSetup {
            language: "ru".into(),
            output_module: "espeak-ng".into(),
            voice: "".into(),
            ..VoiceSetup::default()
        };
        h.control(SpeechControl::SetVoice(v.clone()));
        let e = epoch.advance();
        h.submit(utt(1, e.0, Prio::Interrupt, "privet"));
        assert!(eventually(WAIT, || ctl.cmds().len() >= 2).await);
        let cmds = ctl.cmds();
        assert_eq!(cmds[0], SpeechCmd::Configure(v));
        assert!(matches!(&cmds[1], SpeechCmd::Speak { .. }));
    }

    #[tokio::test]
    async fn mute_drops_new_utterances_but_not_the_one_already_submitted() {
        let (h, ctl, epoch, _t) = start(true, ClientHealth::Ready);
        let e = epoch.advance();
        h.submit(utt(1, e.0, Prio::Interrupt, "speech off"));
        h.control(SpeechControl::Mute(true));
        h.submit(utt(2, e.0, Prio::Interrupt, "hidden"));
        assert!(eventually(WAIT, || !ctl.cmds().is_empty()).await);
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(speaks(&ctl), [1]);
        assert_eq!(h.stats().muted_dropped, 1);
        h.control(SpeechControl::Mute(false));
        let e = epoch.advance();
        h.submit(utt(3, e.0, Prio::Interrupt, "speech on"));
        assert!(eventually(WAIT, || speaks(&ctl).contains(&3)).await);
    }

    #[tokio::test]
    async fn pause_and_resume_reach_the_client() {
        let (h, ctl, epoch, _t) = start(true, ClientHealth::Ready);
        let e = epoch.advance();
        h.submit(utt(1, e.0, Prio::Interrupt, "long text"));
        assert!(eventually(WAIT, || !ctl.cmds().is_empty()).await);
        ctl.send(SpeechEvent::Started(UttId(1)));
        h.control(SpeechControl::Pause);
        assert!(eventually(WAIT, || ctl.cmds().contains(&SpeechCmd::Pause)).await);
        h.control(SpeechControl::Resume);
        assert!(eventually(WAIT, || ctl.cmds().contains(&SpeechCmd::Resume)).await);
    }

    #[tokio::test]
    async fn without_atomic_replace_it_is_stop_then_speak() {
        let (h, ctl, epoch, _t) = start(false, ClientHealth::Ready);
        let e = epoch.advance();
        h.submit(utt(1, e.0, Prio::Interrupt, "one"));
        assert!(eventually(WAIT, || !ctl.cmds().is_empty()).await);
        let e = epoch.advance();
        h.submit(utt(2, e.0, Prio::Interrupt, "two"));
        assert!(eventually(WAIT, || ctl.cmds().len() == 3).await);
        let c = ctl.cmds();
        assert!(matches!(c[1], SpeechCmd::Stop { id } if id == UttId(1)));
        assert!(matches!(&c[2], SpeechCmd::Speak { id, .. } if *id == UttId(2)));
    }

    #[tokio::test]
    async fn a_stale_utterance_is_never_sent() {
        let (h, ctl, epoch, _t) = start(true, ClientHealth::Ready);
        let e = epoch.advance();
        let late = utt(1, e.0, Prio::Interrupt, "late");
        epoch.advance(); // the user pressed a key before the lane ran
        h.submit(late);
        h.notify_epoch();
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(ctl.cmds().is_empty());
        assert_eq!(h.stats().stale_dropped, 1);
    }

    /// Bug A of the M3 E2 flake: an utterance that is valid at `submit` and made stale by the next
    /// key before the lane runs was dropped by the state machine without a trace, so the
    /// utterances submitted and the ones spoken disagreed with no counter to explain it.
    #[tokio::test]
    async fn an_utterance_made_stale_after_submit_is_counted_not_lost_silently() {
        let (h, ctl, epoch, _t) = start(true, ClientHealth::Ready);
        let e = epoch.advance();
        // current_thread runtime: the lane cannot run between these lines.
        h.submit(utt(1, e.0, Prio::Interrupt, "echo of the first key"));
        epoch.advance(); // the next key arrives before the lane picked the echo up
        h.notify_epoch();
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(ctl.cmds().is_empty(), "newest wins: nothing stale is sent");
        let s = h.stats();
        assert_eq!(s.stale_dropped, 1, "the drop is accounted for");
        assert_eq!(s.spoken, 0);
        // Every submitted utterance is spoken or counted.
        let e = epoch.advance();
        h.submit(utt(2, e.0, Prio::Interrupt, "second"));
        assert!(eventually(WAIT, || speaks(&ctl) == [2]).await);
        let s = h.stats();
        assert_eq!(s.spoken + s.stale_dropped + s.superseded, 2);
    }

    #[tokio::test]
    async fn a_key_press_silences_running_speech_without_a_new_utterance() {
        let (h, ctl, epoch, _t) = start(true, ClientHealth::Ready);
        let e = epoch.advance();
        h.submit(utt(1, e.0, Prio::Interrupt, "long text"));
        assert!(eventually(WAIT, || !ctl.cmds().is_empty()).await);
        ctl.send(SpeechEvent::Started(UttId(1)));
        epoch.advance();
        h.notify_epoch();
        assert!(eventually(WAIT, || ctl.cmds().len() == 2).await);
        assert!(matches!(ctl.cmds()[1], SpeechCmd::Stop { id } if id == UttId(1)));
    }

    #[tokio::test]
    async fn queued_utterances_follow_when_the_current_one_ends() {
        let (h, ctl, epoch, _t) = start(true, ClientHealth::Ready);
        let e = epoch.advance();
        h.submit(utt(1, e.0, Prio::Interrupt, "first"));
        assert!(eventually(WAIT, || !ctl.cmds().is_empty()).await);
        h.submit(utt(2, e.0, Prio::Text, "second"));
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(speaks(&ctl), [1], "same epoch: it waits its turn");
        ctl.send(SpeechEvent::Ended(UttId(1)));
        assert!(eventually(WAIT, || speaks(&ctl) == [1, 2]).await);
    }

    #[tokio::test]
    async fn nothing_is_sent_while_disconnected_and_the_latest_is_spoken_on_reconnect() {
        let (h, ctl, epoch, _t) = start(true, ClientHealth::Down);
        let e = epoch.advance();
        h.submit(utt(1, e.0, Prio::Interrupt, "queued"));
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(ctl.cmds().is_empty());
        ctl.set_health(ClientHealth::Ready);
        assert!(eventually(WAIT, || speaks(&ctl) == [1]).await);
    }

    #[tokio::test]
    async fn a_slow_replace_is_counted() {
        let (h, ctl, epoch, _t) = start(true, ClientHealth::Ready);
        let e = epoch.advance();
        h.submit(utt(1, e.0, Prio::Interrupt, "one"));
        assert!(eventually(WAIT, || !ctl.cmds().is_empty()).await);
        let e = epoch.advance();
        h.submit(utt(2, e.0, Prio::Interrupt, "two"));
        // No Started and no Ended(1) ever arrives.
        assert!(eventually(WAIT, || h.stats().replace_slow == 1).await);
    }

    #[tokio::test]
    async fn a_notification_never_replaces_a_pending_focus_utterance() {
        // Disconnected: both stay with the lane (focus in the slot, the notification in the
        // FIFO) until the server is back; the focus must be spoken first and not be replaced.
        let (h, ctl, epoch, _t) = start(true, ClientHealth::Down);
        let e = epoch.advance();
        h.submit(utt(1, e.0, Prio::Interrupt, "focus"));
        h.submit(utt(2, e.0, Prio::Notification, "note"));
        assert_eq!(h.stats().superseded, 0, "the notification took no slot");
        ctl.set_health(ClientHealth::Ready);
        assert!(eventually(WAIT, || speaks(&ctl) == [1]).await);
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(
            speaks(&ctl),
            [1],
            "the notification waits for the focus speech"
        );
        ctl.send(SpeechEvent::Ended(UttId(1)));
        assert!(eventually(WAIT, || speaks(&ctl) == [1, 2]).await);
    }

    #[tokio::test]
    async fn the_inbox_is_bounded() {
        let (h, _ctl, epoch, _t) = start(true, ClientHealth::Ready);
        let e = epoch.advance();
        h.submit(utt(1, e.0, Prio::Interrupt, "x"));
        h.shared.inflight_epoch.store(e.0, Ordering::Release);
        for i in 2..200 {
            h.submit(utt(i, e.0, Prio::Notification, "n"));
        }
        assert!(h.stats().inbox_dropped >= 150);
    }

    fn set_lang_voice(h: &SpeechHandle) {
        h.control(SpeechControl::SetVoice(VoiceSetup {
            language: "ru".into(),
            output_module: "".into(),
            voice: "ru-voice".into(),
            voices: vec![gorca_output_api::LangVoice {
                language: "en".into(),
                voice: "en-us".into(),
            }],
            auto_switch: true,
        }));
    }

    #[tokio::test]
    async fn mixed_script_text_is_one_plain_speak_without_configured_voices() {
        let owner_line = "Gorca отказан по несовпадению digest — про Orca Super+Alt+S";
        for auto_switch in [false, true] {
            let (h, ctl, epoch, _t) = start(true, ClientHealth::Ready);
            h.control(SpeechControl::SetVoice(VoiceSetup {
                language: "ru".into(),
                output_module: "".into(),
                voice: "ru-voice".into(),
                voices: Vec::new(),
                auto_switch,
            }));
            let e = epoch.advance();
            h.submit(utt(1, e.0, Prio::Interrupt, owner_line));
            assert!(eventually(WAIT, || ctl.cmds().len() >= 2).await);
            let cmds = ctl.cmds();
            assert!(matches!(cmds[0], SpeechCmd::Configure(_)));
            match &cmds[1] {
                SpeechCmd::Speak {
                    id, text, voice, ..
                } => {
                    assert_eq!(*id, UttId(1));
                    assert_eq!(&*text.text, owner_line, "auto_switch={auto_switch}");
                    assert_eq!(text.lang, None);
                    assert_eq!(*voice, VoiceRef::Default);
                }
                other => panic!("unexpected {other:?}"),
            }
            ctl.send(SpeechEvent::Started(UttId(1)));
            ctl.send(SpeechEvent::Ended(UttId(1)));
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert_eq!(
                ctl.cmds().len(),
                2,
                "no follow-up part without configured voices (auto_switch={auto_switch})"
            );
        }
    }

    #[tokio::test]
    async fn a_mixed_language_utterance_is_spoken_in_parts_under_one_id() {
        let (h, ctl, epoch, _t) = start(true, ClientHealth::Ready);
        set_lang_voice(&h);
        let e = epoch.advance();
        h.submit(utt(1, e.0, Prio::Interrupt, "Привет, world"));
        assert!(eventually(WAIT, || ctl.cmds().len() >= 2).await);
        let cmds = ctl.cmds();
        assert!(matches!(cmds[0], SpeechCmd::Configure(_)));
        match &cmds[1] {
            SpeechCmd::Speak {
                id, text, voice, ..
            } => {
                assert_eq!(*id, UttId(1));
                assert_eq!(&*text.text, "Привет, ");
                assert_eq!(text.lang, None);
                assert_eq!(*voice, VoiceRef::Default);
            }
            other => panic!("unexpected {other:?}"),
        }
        ctl.send(SpeechEvent::Started(UttId(1)));
        ctl.send(SpeechEvent::Ended(UttId(1)));
        assert!(eventually(WAIT, || ctl.cmds().len() >= 3).await);
        let cmds = ctl.cmds();
        match &cmds[2] {
            SpeechCmd::Speak {
                id, text, voice, ..
            } => {
                assert_eq!(*id, UttId(1), "both parts belong to one utterance");
                assert_eq!(&*text.text, "world");
                assert_eq!(text.lang.as_deref(), Some("en"));
                assert_eq!(*voice, VoiceRef::Named(Arc::from("en-us")));
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(h.stats().spoken, 1, "one utterance, one spoken count");
        ctl.send(SpeechEvent::Started(UttId(1)));
        ctl.send(SpeechEvent::Ended(UttId(1)));
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(ctl.cmds().len(), 3, "no part after the final end");
    }

    #[tokio::test]
    async fn a_mixed_utterance_replaced_midway_drops_its_remaining_parts() {
        let (h, ctl, epoch, _t) = start(true, ClientHealth::Ready);
        set_lang_voice(&h);
        let e = epoch.advance();
        h.submit(utt(1, e.0, Prio::Interrupt, "Привет, world"));
        assert!(eventually(WAIT, || ctl.cmds().len() >= 2).await);
        ctl.send(SpeechEvent::Started(UttId(1)));
        let e = epoch.advance();
        h.submit(utt(2, e.0, Prio::Interrupt, "Привет, world"));
        assert!(
            eventually(WAIT, || ctl
                .cmds()
                .iter()
                .any(|c| matches!(c, SpeechCmd::Replace { .. })))
            .await
        );
        let before = ctl.cmds().len();
        // Late events for the replaced utterance must not resume its remainder.
        ctl.send(SpeechEvent::Stopped(UttId(1)));
        ctl.send(SpeechEvent::Ended(UttId(1)));
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(ctl.cmds().len(), before, "the replaced utterance is done");
        ctl.send(SpeechEvent::Started(UttId(2)));
        ctl.send(SpeechEvent::Ended(UttId(2)));
        assert!(eventually(WAIT, || ctl.cmds().len() > before).await);
        let cmds = ctl.cmds();
        match &cmds[before] {
            SpeechCmd::Speak {
                id, text, voice, ..
            } => {
                assert_eq!(*id, UttId(2));
                assert_eq!(&*text.text, "world");
                assert_eq!(text.lang.as_deref(), Some("en"));
                assert_eq!(*voice, VoiceRef::Named(Arc::from("en-us")));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_multi_part_say_all_chunk_reports_started_and_ended_once() {
        let (h, ctl, epoch, _t) = start(true, ClientHealth::Ready);
        let (tx, mut rx) = gorca_rt::mpsc::channel(8);
        h.set_progress(tx);
        set_lang_voice(&h);
        let e = epoch.advance();
        h.submit_say_all(utt(1, e.0, Prio::Text, "Привет, world"), true);
        assert!(eventually(WAIT, || ctl.cmds().len() >= 2).await);
        ctl.send(SpeechEvent::Started(UttId(1)));
        assert_eq!(
            tokio::time::timeout(WAIT, rx.recv()).await.ok().flatten(),
            Some(LaneProgress::Started(UttId(1)))
        );
        ctl.send(SpeechEvent::Ended(UttId(1)));
        assert!(eventually(WAIT, || ctl.cmds().len() >= 3).await);
        ctl.send(SpeechEvent::Started(UttId(1)));
        ctl.send(SpeechEvent::Ended(UttId(1)));
        assert_eq!(
            tokio::time::timeout(WAIT, rx.recv()).await.ok().flatten(),
            Some(LaneProgress::Ended(UttId(1)))
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(50), rx.recv())
                .await
                .is_err(),
            "the continuation part reports nothing"
        );
    }

    #[tokio::test]
    async fn an_epoch_advance_before_a_part_ends_does_not_send_the_next_part() {
        let (h, ctl, epoch, _t) = start(true, ClientHealth::Ready);
        set_lang_voice(&h);
        let e = epoch.advance();
        h.submit(utt(1, e.0, Prio::Interrupt, "Привет, world"));
        assert!(eventually(WAIT, || ctl.cmds().len() >= 2).await);
        ctl.send(SpeechEvent::Started(UttId(1)));
        // The epoch moves on and the first part's Ended arrives before the lane's wake-up
        // branch: the continuation part must not be submitted.
        let _ = epoch.advance();
        h.notify_epoch();
        ctl.send(SpeechEvent::Ended(UttId(1)));
        tokio::time::sleep(Duration::from_millis(60)).await;
        let texts: Vec<String> = ctl
            .cmds()
            .iter()
            .filter_map(|c| match c {
                SpeechCmd::Speak { text, .. } => Some(text.text.to_string()),
                _ => None,
            })
            .collect();
        assert!(
            !texts.iter().any(|t| t.contains("world")),
            "a stale continuation part was sent: {texts:?}"
        );
    }

    #[tokio::test]
    async fn a_stop_or_replace_drops_queued_cues_of_the_stopped_utterance() {
        use gorca_output_api::CueId;
        // Atomic Replace (same epoch): the cue queued for the replaced utterance is dropped.
        let (h, ctl, epoch, _t) = start_with_cues(CueSupport::Overlap);
        let e = epoch.advance();
        h.submit(utt(1, e.0, Prio::Interrupt, "one"));
        assert!(eventually(WAIT, || !ctl.cmds().is_empty()).await);
        ctl.send(SpeechEvent::Started(UttId(1)));
        h.cue(CueId::Busy);
        h.submit(utt(2, e.0, Prio::Interrupt, "two"));
        assert!(
            eventually(WAIT, || ctl
                .cmds()
                .iter()
                .any(|c| matches!(c, SpeechCmd::Replace { .. })))
            .await
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(
            ctl.cues().is_empty(),
            "the queued cue must not play: {:?}",
            ctl.cmds()
        );
        assert_eq!(h.stats().cues_unplayable, 1);
        assert_eq!(h.stats().cues_sent, 0);

        // Stop (Paused + epoch advance): a same-epoch cue is dropped by the stop, not counted
        // as epoch-stale.
        let (h, ctl, epoch, _t) = start_with_cues(CueSupport::Overlap);
        let e = epoch.advance();
        h.submit(utt(1, e.0, Prio::Interrupt, "one"));
        assert!(eventually(WAIT, || !ctl.cmds().is_empty()).await);
        ctl.send(SpeechEvent::Started(UttId(1)));
        h.control(SpeechControl::Pause);
        assert!(
            eventually(WAIT, || ctl
                .cmds()
                .iter()
                .any(|c| matches!(c, SpeechCmd::Pause)))
            .await
        );
        h.cue(CueId::Boundary);
        let _ = epoch.advance();
        h.notify_epoch();
        assert!(
            eventually(WAIT, || matches!(
                ctl.cmds().last(),
                Some(SpeechCmd::Stop { .. })
            ))
            .await
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(ctl.cues().is_empty(), "the stopped cue must not play");
        assert_eq!(h.stats().cues_unplayable, 1);
        assert_eq!(h.stats().cues_stale, 0);
        assert_eq!(h.stats().cues_sent, 0);

        // StopAll (a Paused interrupt): cues queued before the stop are cleared.
        let (h, ctl, epoch, _t) = start_with_cues(CueSupport::Overlap);
        let e = epoch.advance();
        h.submit(utt(1, e.0, Prio::Interrupt, "one"));
        assert!(eventually(WAIT, || !ctl.cmds().is_empty()).await);
        ctl.send(SpeechEvent::Started(UttId(1)));
        h.control(SpeechControl::Pause);
        assert!(
            eventually(WAIT, || ctl
                .cmds()
                .iter()
                .any(|c| matches!(c, SpeechCmd::Pause)))
            .await
        );
        h.cue(CueId::Busy);
        h.submit(utt(2, e.0, Prio::Interrupt, "two"));
        assert!(
            eventually(WAIT, || ctl.cmds().iter().any(
                |c| matches!(c, SpeechCmd::Speak { id, .. } if *id == UttId(2))
            ))
            .await
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(ctl.cues().is_empty(), "the stopped cue must not play");
        assert_eq!(h.stats().cues_unplayable, 1);
        assert_eq!(h.stats().cues_sent, 0);
    }

    #[tokio::test]
    async fn a_cue_of_the_new_epoch_survives_the_replace_of_the_old_utterance() {
        use gorca_output_api::CueId;
        let (h, ctl, epoch, _t) = start_with_cues(CueSupport::Overlap);
        let e = epoch.advance();
        h.submit(utt(1, e.0, Prio::Interrupt, "one"));
        assert!(eventually(WAIT, || !ctl.cmds().is_empty()).await);
        ctl.send(SpeechEvent::Started(UttId(1)));
        let e2 = epoch.advance();
        // Queue the new key's cue and its utterance in the same wake-up: the Replace of the
        // old utterance must keep a cue that belongs to the new epoch.
        h.cue(CueId::Busy);
        h.submit(utt(2, e2.0, Prio::Interrupt, "two"));
        assert!(
            eventually(WAIT, || ctl
                .cmds()
                .iter()
                .any(|c| matches!(c, SpeechCmd::Replace { .. })))
            .await
        );
        assert!(eventually(WAIT, || ctl.cues() == [CueId::Busy]).await);
        assert_eq!(h.stats().cues_sent, 1);
    }

    #[tokio::test]
    async fn the_capital_cue_is_dropped_on_instream_and_played_on_overlap() {
        use gorca_output_api::CueId;
        // InStream: the lane drops the capital cue as unplayable, never sends it.
        let (h, ctl, epoch, _t) = start_with_cues(CueSupport::InStream);
        let e = epoch.advance();
        h.submit(utt(1, e.0, Prio::Interrupt, "A"));
        assert!(eventually(WAIT, || !ctl.cmds().is_empty()).await);
        assert!(eventually(WAIT, || h.cue_support() == CueSupport::InStream).await);
        h.cue(CueId::Capital);
        assert!(eventually(WAIT, || h.stats().cues_unplayable == 1).await);
        assert!(ctl.cues().is_empty(), "{:?}", ctl.cmds());
        assert_eq!(h.stats().cues_sent, 0);
        // Overlap: it reaches the client as a standalone cue.
        let (h, ctl, epoch, _t) = start_with_cues(CueSupport::Overlap);
        let e = epoch.advance();
        h.submit(utt(1, e.0, Prio::Interrupt, "A"));
        assert!(eventually(WAIT, || !ctl.cmds().is_empty()).await);
        assert!(eventually(WAIT, || h.cue_support() == CueSupport::Overlap).await);
        h.cue(CueId::Capital);
        assert!(eventually(WAIT, || ctl.cues() == [CueId::Capital]).await);
        assert_eq!(h.stats().cues_unplayable, 0);
        assert_eq!(h.stats().cues_sent, 1);
    }

    #[tokio::test]
    async fn a_cue_never_delays_the_speech_of_the_same_step() {
        use gorca_output_api::CueId;
        let (h, ctl, epoch, _t) = start_with_cues(CueSupport::InStream);
        let e = epoch.advance();
        // Even a cue queued ahead of the utterance reaches the client after it.
        h.cue(CueId::Boundary);
        h.submit(utt(1, e.0, Prio::Interrupt, "hello"));
        assert!(
            eventually(WAIT, || ctl.cues() == [CueId::Boundary]
                && speaks(&ctl).contains(&1))
            .await
        );
        let cmds = ctl.cmds();
        let speak_at = cmds
            .iter()
            .position(|c| matches!(c, SpeechCmd::Speak { id, .. } if *id == UttId(1)))
            .expect("speech");
        let cue_at = cmds
            .iter()
            .position(|c| matches!(c, SpeechCmd::Cue(CueId::Boundary)))
            .expect("cue");
        assert!(speak_at < cue_at, "{cmds:?}");
    }

    /// A refused submission is counted in `submit_failed` and never in `spoken`; an async
    /// backend error after a successful submission is counted in `failed` and releases the
    /// lane so the next utterance is sent.
    #[tokio::test]
    async fn refused_and_failed_submissions_are_counted_not_silent() {
        let (h, ctl, epoch, _t) = start(true, ClientHealth::Ready);
        ctl.set_submit_error(Some(SubmitError::Full));
        let e = epoch.advance();
        h.submit(utt(1, e.0, Prio::Interrupt, "refused"));
        assert!(eventually(WAIT, || h.stats().submit_failed == 1).await);
        let s = h.stats();
        assert_eq!(
            (s.spoken, s.failed),
            (0, 0),
            "a refused submit is not spoken"
        );

        ctl.set_submit_error(None);
        let e = epoch.advance();
        h.submit(utt(2, e.0, Prio::Interrupt, "accepted"));
        assert!(eventually(WAIT, || speaks(&ctl) == [2]).await);
        assert_eq!(h.stats().spoken, 1);
        ctl.send(SpeechEvent::Error(
            UttId(2),
            gorca_output_api::SpeechErr::EngineDead,
        ));
        assert!(eventually(WAIT, || h.stats().failed == 1).await);
        let e = epoch.advance();
        h.submit(utt(3, e.0, Prio::Interrupt, "next"));
        assert!(eventually(WAIT, || speaks(&ctl) == [2, 3]).await);
    }
}
