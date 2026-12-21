// SPDX-License-Identifier: GPL-3.0-or-later
//! The input pump: the daemon's glue between the key source and the Reader (ADR-0005 4).
//!
//! It owns the [`InputLane`] classifier. For every key the source delivers it classifies, applies
//! the K-3 epoch rule (inside the lane), wakes the speech lane when the epoch moved so stale
//! speech stops at once, and hands the Reader a `KeyIntent` carrying that epoch (E-4). A
//! one-second tick runs the lane's safety nets for learn mode (LM-3).

use std::sync::Arc;
use std::time::{Duration, Instant};

use gorca_core::{
    AbortReason, ChooserId, ControlMsg, InputNotice, ModeId, ModeMsg, PromptId, ReaderSenders,
};
use gorca_input_api::{
    BrailleInput, GrabSet, InputContext, InputLane, KeyItem, LaneAlert, LaneLinks, ModeKind,
};
use gorca_input_mutter::Notice;
use gorca_rt::{CancellationToken, EpochCell, ProbeLane, mpsc, watch};
use gorca_speech::SpeechHandle;

const TICK: Duration = Duration::from_secs(1);
/// Log the lane statistics every this many ticks (when they changed).
const STATS_EVERY: u64 = 60;

/// Run the single input pump until both input channels close or `shutdown`. Keyboard events and
/// braille display input share one [`InputLane`], so modal idle time, the stall ACK sequence and
/// epoch state are common to both sources (MF-1).
#[allow(clippy::too_many_arguments)] // wiring: one handle per lane the pump feeds
pub async fn pump_input(
    keys: Option<mpsc::Receiver<KeyItem>>,
    braille: mpsc::Receiver<BrailleInput>,
    senders: ReaderSenders,
    links: Arc<LaneLinks>,
    epoch: Arc<EpochCell>,
    speech: SpeechHandle,
    grabs: Arc<watch::Sender<GrabSet>>,
    prewake: Arc<crate::plugins::Prewake>,
    probe: Option<ProbeLane>,
    shutdown: CancellationToken,
) {
    let lane = InputLane::new(Arc::clone(&links), epoch, Instant::now());
    pump_input_lane(
        lane,
        keys,
        Some(braille),
        senders,
        links,
        speech,
        grabs,
        prewake,
        probe,
        shutdown,
    )
    .await;
}

#[allow(clippy::too_many_arguments)] // shared with pump_input
async fn pump_input_lane(
    mut lane: InputLane,
    mut keys: Option<mpsc::Receiver<KeyItem>>,
    mut braille: Option<mpsc::Receiver<BrailleInput>>,
    senders: ReaderSenders,
    links: Arc<LaneLinks>,
    speech: SpeechHandle,
    grabs: Arc<watch::Sender<GrabSet>>,
    prewake: Arc<crate::plugins::Prewake>,
    probe: Option<ProbeLane>,
    shutdown: CancellationToken,
) {
    if let Some(p) = &probe {
        p.check_test_panic();
    }
    let (mut ticks, mut last_stats) = (0u64, lane.stats());
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        if keys.is_none() && braille.is_none() {
            return;
        }
        // Arm the modal stall/idle cut-off precisely (ADR-0034 §2.2, CH3), not on the 1 s
        // statistics grid: the committed view decides the mode, and a view change wakes this
        // loop at once so a chooser/prompt opened by the last key starts its deadline there.
        let deadline = lane.next_deadline();
        let view_changed = links.view_notify.notified();
        tokio::pin!(view_changed);
        let deadline_sleep = async {
            match deadline {
                Some(at) => tokio::time::sleep_until(tokio::time::Instant::from_std(at)).await,
                None => std::future::pending().await,
            }
        };
        tokio::pin!(deadline_sleep);
        tokio::select! {
            biased;
            () = async {
                match &probe {
                    Some(p) => p.wait().await,
                    None => std::future::pending().await,
                }
            } => {
                if let Some(p) = &probe {
                    p.answer();
                }
            }
            () = shutdown.cancelled() => return,
            ev = async {
                match keys.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending::<Option<KeyItem>>().await,
                }
            } => match ev {
                None => {
                    keys = None;
                }
                Some(item) => {
                    if item.resync {
                        // Events were lost just before this one: forget at the gap, then go on.
                        lane.resync();
                    }
                    // The plugin workers start running now, ahead of the focus change this key may
                    // cause (a rate-limited, non-blocking atomic store and a futex wake).
                    prewake.key_event(&item.event);
                    let out = lane.on_key(item.event, Instant::now());
                    if out.epoch_advanced {
                        speech.notify_epoch();
                    }
                    if let Some(keysym) = out.stale_modifier {
                        // Mutter 48.7 swallows every key until the modifier is tapped. No heal
                        // without input injection exists (docs/reports/live-keys-swallowed.md).
                        tracing::warn!(keysym, "grabbed modifier predicted stuck in Mutter; keys are swallowed");
                        if senders
                            .control
                            .try_send(ControlMsg::Input(InputNotice::ModifierStuck(keysym)))
                            .is_err()
                        {
                            tracing::warn!("reader control lane full; stuck-modifier hint not delivered");
                        }
                    }
                    if senders.key.try_send(out.intent).is_err() {
                        lane.on_send_failed();
                        tracing::warn!("reader key lane full; dropped a key");
                    }
                }
            },
            ev = async {
                match braille.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending::<Option<BrailleInput>>().await,
                }
            } => match ev {
                None => {
                    braille = None;
                }
                Some(ev) => {
                    let Some(out) = lane.on_braille(ev) else { continue };
                    if out.epoch_advanced {
                        speech.notify_epoch();
                    }
                    if let Some(keysym) = out.stale_modifier {
                        tracing::warn!(keysym, "braille input predicted a stuck modifier");
                        let _ = senders.control.try_send(ControlMsg::Input(
                            InputNotice::ModifierStuck(keysym),
                        ));
                    }
                    if senders.key.try_send(out.intent).is_err() {
                        lane.on_send_failed();
                        tracing::warn!("reader key lane full; dropped a braille intent");
                    }
                }
            },
            () = &mut deadline_sleep => {
                if let Some(alert) = lane.tick(Instant::now()) {
                    handle_alert(alert, &links, &senders, &grabs);
                }
            }
            () = &mut view_changed => {
                // Recompute the deadline on the next iteration from the new committed view.
            }
            _ = tick.tick() => {
                ticks += 1;
                if ticks % STATS_EVERY == 0 && lane.stats() != last_stats {
                    // So that Ambiguous keys (grab changes in flight, the double-tap guard band)
                    // are visible in the log, not only counted (M-16).
                    last_stats = lane.stats();
                    tracing::info!(
                        keys = last_stats.keys,
                        ambiguous = last_stats.ambiguous,
                        band_forks = last_stats.band_forks,
                        "input lane statistics"
                    );
                }
            }
        }
    }
}

/// The safe grab set committed before a modal mode is aborted (LM-3, ADR-0034 §2.2): the Focus
/// context with only the gorca modifiers grabbed, so no key can stay stuck in a dead mode.
fn safe_focus_grab(links: &LaneLinks) -> GrabSet {
    let mut safe = GrabSet {
        ctx: InputContext::of(ModeKind::Focus),
        ..GrabSet::default()
    };
    safe.modifiers
        .extend(links.keymap.load().modifiers.iter().copied());
    safe
}

/// The abort message for a modal mode alert (`None` for learn mode, which uses InputHelpExit).
fn alert_abort(alert: LaneAlert) -> Option<ModeMsg> {
    let (mode, id, reason) = match alert {
        LaneAlert::ModeStall { mode, id } => (mode, id, AbortReason::Stall),
        LaneAlert::ModeIdle { mode, id } => (mode, id, AbortReason::Idle),
        LaneAlert::HelpIdle | LaneAlert::HelpStall => return None,
    };
    let id = match mode {
        ModeKind::Chooser => ModeId::Chooser(ChooserId(id)),
        ModeKind::Prompt => ModeId::Prompt(PromptId(id)),
        // The lane only raises these for chooser and prompt; a late alert after the mode
        // changed is harmless (the Reader drops an abort whose id does not match).
        _ => return None,
    };
    Some(ModeMsg::Abort { id, reason })
}

/// LM-3 and ADR-0034 §2.2: the lane gives the keyboard back by itself; the Reader catches up
/// when it can.
pub(crate) fn handle_alert(
    alert: LaneAlert,
    links: &LaneLinks,
    senders: &ReaderSenders,
    grabs: &watch::Sender<GrabSet>,
) {
    tracing::warn!(?alert, "modal mode safety exit from the input lane");
    // A stalled Reader cannot act on the mode exit, and MD-7 requires the safe grab first for
    // both stall and idle: the key source sends the Focus set before the abort is delivered.
    if matches!(
        alert,
        LaneAlert::HelpStall | LaneAlert::ModeStall { .. } | LaneAlert::ModeIdle { .. }
    ) {
        grabs.send_replace(safe_focus_grab(links));
    }
    let msg = alert_abort(alert).unwrap_or(ModeMsg::InputHelpExit);
    if senders.control.try_send(ControlMsg::Mode(msg)).is_err() {
        tracing::warn!("reader control lane full; modal mode exit not delivered");
    }
}

/// Forward the key source's notices to the Reader (it speaks each once).
pub async fn forward_notices(
    mut rx: mpsc::Receiver<Notice>,
    senders: ReaderSenders,
    shutdown: CancellationToken,
) {
    loop {
        let n = tokio::select! {
            () = shutdown.cancelled() => return,
            n = rx.recv() => match n { Some(n) => n, None => return },
        };
        let msg = match n {
            Notice::AnotherScreenReaderHoldsKeyboard => InputNotice::HeldByOtherScreenReader,
            Notice::KeyboardCommandsUnavailable => InputNotice::Lost,
            Notice::KeyboardMonitorUnavailable => InputNotice::Unavailable,
            Notice::KeyboardRestored => InputNotice::Restored,
        };
        if senders.control.send(ControlMsg::Input(msg)).await.is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_core::ReaderMsg;
    use gorca_input_api::{
        Bound, BrailleKey, Bypass, ChordKey, CmdId, CompiledKeymap, GrabView, KeyClass, KeyEvent,
        KeyRef, LaneLinks, Modifiers, PressKind, TableKind, sym,
    };
    use std::sync::atomic::Ordering;

    fn rig() -> (
        Arc<LaneLinks>,
        ReaderSenders,
        gorca_core::ReaderInbox,
        watch::Sender<GrabSet>,
    ) {
        let links = LaneLinks::new();
        links.keymap.store(Arc::new(CompiledKeymap::new(vec![
            sym::INSERT,
            sym::KP_INSERT,
        ])));
        let (senders, inbox) = gorca_core::reader_channels();
        let (tx, _rx) = watch::channel(GrabSet::default());
        (links, senders, inbox, tx)
    }

    fn next_control(inbox: &mut gorca_core::ReaderInbox) -> ControlMsg {
        let mut found = None;
        while let Some(m) = inbox.poll() {
            if let ReaderMsg::Control(c) = m {
                found = Some(c);
            }
        }
        found.expect("a control message")
    }

    #[test]
    fn modal_alerts_commit_the_safe_focus_grab_and_deliver_the_abort() {
        // End to end through the lane: a chooser key the Reader never acknowledges stalls after
        // one second; handle_alert releases the keyboard first, then sends Abort with the id.
        let (links, senders, mut inbox, grabs) = rig();
        let chooser = GrabSet {
            grab_all: true,
            modifiers: [sym::INSERT, sym::KP_INSERT].into_iter().collect(),
            ctx: InputContext::modal(ModeKind::Chooser, ModeKind::Browse, 42),
            ..GrabSet::default()
        };
        links.view.store(Arc::new(GrabView {
            committed_gen: 1,
            committed: Arc::new(chooser.clone()),
            wanted_gen: None,
            wanted: None,
        }));
        let t0 = Instant::now();
        let epoch = Arc::new(EpochCell::new());
        let mut lane = InputLane::new(Arc::clone(&links), epoch, t0);
        let out = lane.on_key(
            KeyEvent {
                keycode: 38,
                keysym: 0x61,
                unichar: u32::from(b'a'),
                modifiers: Modifiers::empty(),
                pressed: true,
            },
            t0 + Duration::from_millis(100),
        );
        assert!(matches!(out.intent.class, KeyClass::Entry(_)));
        assert_eq!(lane.tick(t0 + Duration::from_millis(500)), None);
        let alert = lane
            .tick(t0 + Duration::from_millis(1_200))
            .expect("stall alert");
        assert_eq!(
            alert,
            LaneAlert::ModeStall {
                mode: ModeKind::Chooser,
                id: 42
            }
        );
        grabs.send_replace(chooser);
        handle_alert(alert, &links, &senders, &grabs);
        let safe = grabs.borrow().clone();
        assert_eq!(safe.ctx, InputContext::of(ModeKind::Focus));
        assert!(!safe.grab_all);
        assert!(safe.modifiers.contains(&sym::INSERT));
        assert!(safe.modifiers.contains(&sym::KP_INSERT));
        assert!(matches!(
            next_control(&mut inbox),
            ControlMsg::Mode(ModeMsg::Abort {
                id: ModeId::Chooser(ChooserId(42)),
                reason: AbortReason::Stall
            })
        ));
    }

    #[test]
    fn idle_and_prompt_alerts_carry_their_id_and_reason() {
        let (links, senders, mut inbox, grabs) = rig();
        let mut lane = InputLane::new(
            Arc::clone(&links),
            Arc::new(EpochCell::new()),
            Instant::now(),
        );
        let _ = &mut lane;
        let prompt = GrabSet {
            grab_all: true,
            ctx: InputContext::modal(ModeKind::Prompt, ModeKind::Focus, 7),
            ..GrabSet::default()
        };
        links.view.store(Arc::new(GrabView {
            committed_gen: 1,
            committed: Arc::new(prompt.clone()),
            wanted_gen: None,
            wanted: None,
        }));
        grabs.send_replace(prompt.clone());
        handle_alert(
            LaneAlert::ModeIdle {
                mode: ModeKind::Prompt,
                id: 7,
            },
            &links,
            &senders,
            &grabs,
        );
        assert!(!grabs.borrow().grab_all);
        assert_eq!(grabs.borrow().ctx, InputContext::of(ModeKind::Focus));
        assert!(matches!(
            next_control(&mut inbox),
            ControlMsg::Mode(ModeMsg::Abort {
                id: ModeId::Prompt(PromptId(7)),
                reason: AbortReason::Idle
            })
        ));
        // Help idle does not touch the grabs; help stall commits the safe set.
        grabs.send_replace(prompt.clone());
        handle_alert(LaneAlert::HelpIdle, &links, &senders, &grabs);
        assert!(
            grabs.borrow().grab_all,
            "the Reader is alive; it exits itself"
        );
        assert!(matches!(
            next_control(&mut inbox),
            ControlMsg::Mode(ModeMsg::InputHelpExit)
        ));
        handle_alert(LaneAlert::HelpStall, &links, &senders, &grabs);
        assert!(!grabs.borrow().grab_all);
        assert!(matches!(
            next_control(&mut inbox),
            ControlMsg::Mode(ModeMsg::InputHelpExit)
        ));
    }

    #[test]
    fn lane_deadlines_fire_at_the_cutoff_not_on_a_one_second_grid() {
        // CH3: the pump sleeps until InputLane::next_deadline instead of ticking once per
        // second, so the grab release and Abort are due at the exact cut-off (never > 50 ms
        // late for any key phase).
        fn press(lane: &mut InputLane, at: Instant) {
            let _ = lane.on_key(
                KeyEvent {
                    keycode: 38,
                    keysym: 0x61,
                    unichar: u32::from(b'a'),
                    modifiers: Modifiers::empty(),
                    pressed: true,
                },
                at,
            );
        }
        let keymap_model = CompiledKeymap::new(vec![sym::INSERT, sym::KP_INSERT]);
        for (mode, id) in [(ModeKind::Chooser, 42u64), (ModeKind::Prompt, 43u64)] {
            let links = LaneLinks::new();
            links.keymap.store(Arc::new(keymap_model.clone()));
            let modal = GrabSet {
                grab_all: true,
                modifiers: [sym::INSERT, sym::KP_INSERT].into_iter().collect(),
                ctx: InputContext::modal(mode, ModeKind::Focus, id),
                ..GrabSet::default()
            };
            links.view.store(Arc::new(GrabView {
                committed_gen: 1,
                committed: Arc::new(modal.clone()),
                wanted_gen: None,
                wanted: None,
            }));
            let t0 = Instant::now();
            let mut lane = InputLane::new(Arc::clone(&links), Arc::new(EpochCell::new()), t0);
            let key_at = t0 + Duration::from_millis(100);
            press(&mut lane, key_at);
            let stall_cutoff = key_at + Duration::from_secs(1);
            let deadline = lane.next_deadline().expect("stall deadline");
            assert_eq!(deadline, stall_cutoff, "{mode:?}: exact 1 s stall deadline");
            assert!(
                deadline.saturating_duration_since(stall_cutoff) <= Duration::from_millis(50),
                "{mode:?}: stall release is due exactly at the cut-off"
            );
            assert_eq!(
                lane.tick(deadline),
                Some(LaneAlert::ModeStall { mode, id }),
                "{mode:?}: alert at the deadline"
            );

            // An acknowledged key followed by another key starts the new stall window at the
            // second key, not at the first one.
            links.reader_ack.store(1, Ordering::Release);
            let second = t0 + Duration::from_millis(200);
            press(&mut lane, second);
            assert_eq!(
                lane.next_deadline(),
                Some(second + Duration::from_secs(1)),
                "{mode:?}: fresh stall window for the unanswered key"
            );

            // Idle: once the unanswered key is acknowledged, the next deadline is the exact
            // five minute cut-off (not the next 1 s grid tick).
            links.reader_ack.store(2, Ordering::Release);
            let idle_cutoff = second + Duration::from_secs(300);
            let deadline = lane.next_deadline().expect("idle deadline");
            assert_eq!(deadline, idle_cutoff, "{mode:?}: exact 5 min idle deadline");
            assert_eq!(
                lane.tick(deadline),
                Some(LaneAlert::ModeIdle { mode, id }),
                "{mode:?}: idle alert at the deadline"
            );
        }
    }

    #[tokio::test]
    async fn pump_releases_a_stalled_chooser_at_the_one_second_cutoff() {
        use gorca_output_api::{
            ClientHealth, SpeechCaps, SpeechClient, SpeechCmd, SpeechEvent, SubmitError,
        };
        use gorca_rt::TaskSet;
        use gorca_speech::{LaneConfig, SpeechLane};

        struct Stub {
            caps: SpeechCaps,
            events: mpsc::Receiver<SpeechEvent>,
        }
        impl SpeechClient for Stub {
            fn caps(&self) -> &SpeechCaps {
                &self.caps
            }
            fn submit(&self, _cmd: SpeechCmd) -> Result<(), SubmitError> {
                Ok(())
            }
            fn events(&mut self) -> &mut mpsc::Receiver<SpeechEvent> {
                &mut self.events
            }
            fn health(&self) -> ClientHealth {
                ClientHealth::Ready
            }
        }

        let (links, senders, mut inbox, grabs_tx) = rig();
        let grabs = Arc::new(grabs_tx);
        let modal = GrabSet {
            grab_all: true,
            modifiers: [sym::INSERT, sym::KP_INSERT].into_iter().collect(),
            ctx: InputContext::modal(ModeKind::Chooser, ModeKind::Browse, 42),
            ..GrabSet::default()
        };
        links.view.store(Arc::new(GrabView {
            committed_gen: 1,
            committed: Arc::new(modal.clone()),
            wanted_gen: None,
            wanted: None,
        }));
        grabs.send_replace(modal);
        let epoch = Arc::new(EpochCell::new());
        let (_ev_tx, ev_rx) = mpsc::channel(1);
        let mut tasks = TaskSet::new(CancellationToken::new());
        let speech = SpeechLane::spawn(
            &mut tasks,
            Arc::clone(&epoch),
            Box::new(Stub {
                caps: SpeechCaps::default(),
                events: ev_rx,
            }),
            LaneConfig::default(),
        );
        let (sink, key_rx) = gorca_input_api::key_channel();
        let (_braille_tx, braille_rx) = gorca_input_api::braille_channel();
        let shutdown = CancellationToken::new();
        let pump = tokio::spawn(pump_input(
            Some(key_rx),
            braille_rx,
            senders,
            Arc::clone(&links),
            Arc::clone(&epoch),
            speech,
            Arc::clone(&grabs),
            Arc::new(crate::plugins::Prewake::default()),
            None,
            shutdown.clone(),
        ));
        // Let the pump enter its select before the key (so the old 1 s grid tick would land far
        // after the cut-off instead of on it).
        tokio::time::sleep(Duration::from_millis(20)).await;
        let pressed_at = Instant::now();
        assert!(sink.push(KeyEvent {
            keycode: 38,
            keysym: 0x61,
            unichar: u32::from(b'a'),
            modifiers: Modifiers::empty(),
            pressed: true,
        }));
        tokio::time::timeout(Duration::from_secs(3), async {
            while grabs.borrow().grab_all {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .expect("the lane releases the safe Focus grab");
        let elapsed = pressed_at.elapsed();
        let cutoff = Duration::from_secs(1);
        assert!(
            elapsed >= cutoff.saturating_sub(Duration::from_millis(50)),
            "released before the 1 s stall cut-off: {elapsed:?}"
        );
        assert!(
            elapsed <= cutoff + Duration::from_millis(500),
            "released {elapsed:?} after the key: the pump missed the 1 s cut-off (a 1 s grid tick is ~2 s here)"
        );
        let safe = grabs.borrow().clone();
        assert_eq!(safe.ctx, InputContext::of(ModeKind::Focus));
        assert!(!safe.grab_all);
        assert!(matches!(
            next_control(&mut inbox),
            ControlMsg::Mode(ModeMsg::Abort {
                id: ModeId::Chooser(ChooserId(42)),
                reason: AbortReason::Stall
            })
        ));
        shutdown.cancel();
        let _ = pump.await;
        let _ = &epoch;
        let _ = &links;
        let _ = &mut tasks;
    }

    #[test]
    fn a_prompt_idle_alert_comes_from_the_lane_after_five_minutes() {
        let (links, senders, mut inbox, grabs) = rig();
        let prompt = GrabSet {
            grab_all: true,
            ctx: InputContext::modal(ModeKind::Prompt, ModeKind::Focus, 9),
            ..GrabSet::default()
        };
        links.view.store(Arc::new(GrabView {
            committed_gen: 1,
            committed: Arc::new(prompt),
            wanted_gen: None,
            wanted: None,
        }));
        let t0 = Instant::now();
        let mut lane = InputLane::new(Arc::clone(&links), Arc::new(EpochCell::new()), t0);
        let out = lane.on_key(
            KeyEvent {
                keycode: 38,
                keysym: 0x61,
                unichar: u32::from(b'a'),
                modifiers: Modifiers::empty(),
                pressed: true,
            },
            t0 + Duration::from_secs(10),
        );
        assert_eq!(out.intent.kind, PressKind::Press);
        links.reader_ack.store(1, Ordering::Release);
        assert_eq!(
            lane.tick(t0 + Duration::from_secs(10 + 299)),
            None,
            "not idle before five minutes"
        );
        let alert = lane
            .tick(t0 + Duration::from_secs(10 + 300))
            .expect("idle alert");
        assert_eq!(
            alert,
            LaneAlert::ModeIdle {
                mode: ModeKind::Prompt,
                id: 9
            }
        );
        handle_alert(alert, &links, &senders, &grabs);
        assert!(matches!(
            next_control(&mut inbox),
            ControlMsg::Mode(ModeMsg::Abort {
                id: ModeId::Prompt(PromptId(9)),
                reason: AbortReason::Idle
            })
        ));
    }

    #[tokio::test]
    async fn merged_pump_shares_modal_stall_state_between_keyboard_and_braille_inputs() {
        use gorca_output_api::{
            ClientHealth, SpeechCaps, SpeechClient, SpeechCmd, SpeechEvent, SubmitError,
        };
        use gorca_rt::TaskSet;
        use gorca_speech::{LaneConfig, SpeechLane};

        struct Stub {
            caps: SpeechCaps,
            events: mpsc::Receiver<SpeechEvent>,
        }
        impl SpeechClient for Stub {
            fn caps(&self) -> &SpeechCaps {
                &self.caps
            }
            fn submit(&self, _cmd: SpeechCmd) -> Result<(), SubmitError> {
                Ok(())
            }
            fn events(&mut self) -> &mut mpsc::Receiver<SpeechEvent> {
                &mut self.events
            }
            fn health(&self) -> ClientHealth {
                ClientHealth::Ready
            }
        }

        let (links, senders, mut inbox, grabs_tx) = rig();
        let mut km = (*links.keymap.load_full()).clone();
        km.insert_braille_preset(
            TableKind::Chooser,
            ChordKey {
                mods: Modifiers::BRAILLE,
                key: KeyRef::Brl(BrailleKey::PanLeft),
            },
            1,
            Some(Bound {
                cmd: CmdId(77),
                active: true,
                repeatable: false,
                max_press: 1,
                bypass: Bypass::empty(),
                interrupts: false,
            }),
        );
        links.keymap.store(Arc::new(km));
        let grabs = Arc::new(grabs_tx);
        let epoch = Arc::new(EpochCell::new());
        let (_ev_tx, ev_rx) = mpsc::channel(1);
        let mut tasks = TaskSet::new(CancellationToken::new());
        let speech = SpeechLane::spawn(
            &mut tasks,
            Arc::clone(&epoch),
            Box::new(Stub {
                caps: SpeechCaps::default(),
                events: ev_rx,
            }),
            LaneConfig::default(),
        );
        let (sink, key_rx) = gorca_input_api::key_channel();
        let (braille_tx, braille_rx) = gorca_input_api::braille_channel();
        let shutdown = CancellationToken::new();
        let pump = tokio::spawn(pump_input(
            Some(key_rx),
            braille_rx,
            senders,
            Arc::clone(&links),
            Arc::clone(&epoch),
            speech,
            Arc::clone(&grabs),
            Arc::new(crate::plugins::Prewake::default()),
            None,
            shutdown.clone(),
        ));
        tokio::time::sleep(Duration::from_millis(20)).await;
        // One Focus key goes through the shared lane and is acknowledged by the test acting as
        // the Reader: the global ack is now 1.
        assert!(sink.push(KeyEvent {
            keycode: 38,
            keysym: 0x61,
            unichar: 0x61,
            modifiers: Modifiers::empty(),
            pressed: true,
        }));
        let got = tokio::time::timeout(Duration::from_secs(1), inbox.next())
            .await
            .expect("key intent")
            .expect("reader inbox");
        assert!(matches!(got, ReaderMsg::Key(_)));
        links.reader_ack.store(1, Ordering::Release);
        // A Chooser is committed; a braille key goes to the Reader and is never acknowledged.
        let modal = GrabSet {
            grab_all: true,
            modifiers: [sym::INSERT, sym::KP_INSERT].into_iter().collect(),
            ctx: InputContext::modal(ModeKind::Chooser, ModeKind::Focus, 42),
            ..GrabSet::default()
        };
        links.view.store(Arc::new(GrabView {
            committed_gen: 2,
            committed: Arc::new(modal.clone()),
            wanted_gen: None,
            wanted: None,
        }));
        links.view_notify.notify_one();
        grabs.send_replace(modal);
        let pressed_at = Instant::now();
        assert!(
            braille_tx
                .try_send(BrailleInput::Key {
                    key: BrailleKey::PanLeft,
                    driver: None,
                    at: pressed_at,
                })
                .is_ok()
        );
        tokio::time::timeout(Duration::from_secs(3), async {
            while grabs.borrow().grab_all {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .expect("the shared lane releases the safe Focus grab after the braille key stalls");
        let elapsed = pressed_at.elapsed();
        assert!(
            elapsed >= Duration::from_millis(950),
            "stalled too early: {elapsed:?}"
        );
        assert!(
            matches!(
                next_control(&mut inbox),
                ControlMsg::Mode(ModeMsg::Abort {
                    id: ModeId::Chooser(ChooserId(42)),
                    reason: AbortReason::Stall
                })
            ),
            "chooser aborted after a braille input stall"
        );
        shutdown.cancel();
        let _ = pump.await;
        let _ = &mut tasks;
    }
}
