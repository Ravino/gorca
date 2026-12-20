// SPDX-License-Identifier: GPL-3.0-or-later
//! The terminal policy as a slot of the extension host (ADR-0001 T-2, ADR-0008 tier W3): the
//! session the Reader drives survives a fault of the policy (trap, loop, memory, panic) by
//! starting the next instance over (configure, then a `focus` that reads the screen again), and
//! a disabled slot is no terminal policy at all. `ext-test` plays the policy; it remembers what
//! it was told, so a rebuilt instance shows in its snapshot.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::{Duration, Instant};

use common::{BACKENDS, Backend, app, host, info, settle};
use gorca_core::{ExtSource, TermStep};
use gorca_ext_api::terminal::{RawKey, TermAction, TermConfig, TermInput, Unit, Urgency};

fn key(c: char) -> TermInput {
    TermInput::Raw(RawKey {
        keysym: c as u32,
        unichar: c as u32,
        phys: 0,
        shift: false,
        ctrl: false,
        alt: false,
        logo: false,
    })
}

fn said(c: char) -> [TermAction; 2] {
    [
        TermAction::ClaimKey,
        TermAction::Say {
            text: c.to_string(),
            unit: Unit::Char,
            urgency: Urgency::Key,
            sensitive: false,
        },
    ]
}

fn step_out(
    s: &mut Box<dyn gorca_core::TermSession>,
    now: u64,
    i: TermInput,
) -> (TermStep, Vec<TermAction>) {
    let mut out = Vec::new();
    let outcome = s.step(now, i, &mut out);
    (outcome, out)
}

fn step(s: &mut Box<dyn gorca_core::TermSession>, now: u64, i: TermInput) -> Vec<TermAction> {
    step_out(s, now, i).1
}

fn snapshot_text(s: &dyn gorca_core::TermSession) -> String {
    s.snapshot().map(|x| x.text).unwrap_or_default()
}

fn session(b: Backend) -> (gorca_ext_host::ExtHost, Box<dyn gorca_core::TermSession>) {
    let (h, _sink, _dir) = host(b);
    let ae = h.attach(app(1), &info("gnome-terminal-server")).unwrap();
    let s = ae
        .terminal(&TermConfig::default())
        .expect("ext-test is a terminal policy");
    (h, s)
}

#[test]
fn a_session_drives_the_policy_and_reads_its_snapshot() {
    for b in BACKENDS {
        let (h, mut s) = session(b);
        assert_eq!(step(&mut s, 0, TermInput::Focus), [TermAction::FetchScreen]);
        assert_eq!(step(&mut s, 5, key('a')), said('a'));
        // Configured once, one focus, two steps.
        assert_eq!(snapshot_text(&*s), "steps=2 focuses=1 configs=1", "{b:?}");
        assert_eq!(s.counters().fetches, 1);
        assert_eq!(h.stats().faults, 0);
    }
}

#[test]
fn after_a_fault_the_next_instance_is_configured_and_re_baselined_before_the_key() {
    // The loop trigger only ends in the component (a native loop cannot be pre-empted).
    for b in BACKENDS {
        for crash_key in ['P', 'S', 'M'] {
            if b == Backend::Native && crash_key != 'P' {
                continue;
            }
            let (h, mut s) = session(b);
            step(&mut s, 0, TermInput::Focus);
            step(&mut s, 5, key('a'));
            let t = Instant::now();
            // The faulting key answers nothing (and the policy never reaches its next key).
            assert_eq!(step(&mut s, 10, key(crash_key)), [], "{b:?} {crash_key}");
            assert!(
                t.elapsed() < Duration::from_secs(2),
                "{b:?} {crash_key}: the fault is bounded"
            );
            assert_eq!(h.stats().faults, 1, "{b:?} {crash_key}");
            // Fail closed: the Reader is told the policy is down (typed keys count as secret).
            assert!(!s.alive(), "{b:?} {crash_key}");
            settle(&h);
            // The next key goes to a fresh instance: configure, focus (read the screen again),
            // then the key itself.
            let got = step(&mut s, 20, key('b'));
            let mut want = vec![TermAction::FetchScreen];
            want.extend(said('b'));
            assert_eq!(got, want, "{b:?} {crash_key}");
            assert!(s.alive(), "{b:?} {crash_key}");
            assert_eq!(snapshot_text(&*s), "steps=2 focuses=1 configs=1", "{b:?}");
            // And from then on it is steady.
            assert_eq!(step(&mut s, 30, key('c')), said('c'));
            assert_eq!(h.stats().faults, 1);
        }
    }
}

#[test]
fn three_faults_disable_the_policy_for_the_application() {
    for b in BACKENDS {
        let (h, mut s) = session(b);
        step(&mut s, 0, TermInput::Focus);
        for round in 0..3u64 {
            step(&mut s, 10 + round, key('P'));
            settle(&h);
            // A new instance each time: the next step re-baselines first.
            if round < 2 {
                let got = step(&mut s, 20 + round, key('x'));
                assert!(
                    got.contains(&TermAction::FetchScreen),
                    "{b:?} round {round}: {got:?}"
                );
            }
        }
        assert_eq!(h.stats().disabled, 1, "{b:?}");
        // A disabled slot is no policy: no new session, and the open one answers nothing.
        assert_eq!(step(&mut s, 99, key('y')), [], "{b:?}");
        let ae = h.attach(app(1), &info("gnome-terminal-server")).unwrap();
        assert!(ae.terminal(&TermConfig::default()).is_none(), "{b:?}");
    }
}

#[test]
fn a_blur_of_a_session_that_never_ran_costs_nothing() {
    for b in BACKENDS {
        let (h, mut s) = session(b);
        assert_eq!(step(&mut s, 0, TermInput::Blur), []);
        assert_eq!(h.stats().hook_calls, 0, "{b:?}: nothing was called");
        assert!(s.snapshot().is_none());
    }
}

/// A command or a rebuild holds the slot's lock for a moment. The instance keeps its state, so
/// the input is kept and the Reader retries with a timer; it must not be dropped (a dropped
/// edit leaves the terminal silent until the next key).
#[test]
fn a_busy_slot_defers_an_input_and_delivers_it_before_the_retry_tick() {
    for b in BACKENDS {
        let (h, mut s) = session(b);
        assert_eq!(step(&mut s, 0, TermInput::Focus), [TermAction::FetchScreen]);
        let slot = h.slots_of(app(1)).into_iter().next().expect("slot");
        let busy = slot.hold_for_test();
        let (outcome, got) = step_out(&mut s, 10, key('a'));
        assert_eq!(outcome, TermStep::Deferred, "{b:?}: {got:?}");
        assert!(got.is_empty(), "{b:?}: nothing ran while the slot was busy");
        assert!(s.alive(), "{b:?}: a busy slot is not a fault");
        drop(busy);
        assert_eq!(
            snapshot_text(&*s),
            "steps=1 focuses=1 configs=1",
            "{b:?}: the instance did not run the key while the slot was busy"
        );
        // The Reader's retry is a tick: the kept key is delivered first, in order.
        let (outcome, got) = step_out(&mut s, 20, TermInput::Tick);
        assert_eq!(outcome, TermStep::Done, "{b:?}");
        assert_eq!(got, said('a'), "{b:?}");
        assert_eq!(
            snapshot_text(&*s),
            "steps=3 focuses=1 configs=1",
            "{b:?}: the key, then the tick"
        );
        assert_eq!(step(&mut s, 30, key('c')), said('c'), "{b:?}: steady after");
    }
}

/// A busy slot at the focus is deferred too: the policy is alive and keeps the focus for the
/// retry, so the Reader must not treat it as a faulted policy or read the screen twice.
#[test]
fn a_busy_slot_at_focus_defers_it_and_runs_it_on_the_retry() {
    for b in BACKENDS {
        let (h, mut s) = session(b);
        let slot = h.slots_of(app(1)).into_iter().next().expect("slot");
        let busy = slot.hold_for_test();
        let (outcome, got) = step_out(&mut s, 0, TermInput::Focus);
        assert_eq!(outcome, TermStep::Deferred, "{b:?}");
        assert!(got.is_empty(), "{b:?}: {got:?}");
        assert!(s.alive(), "{b:?}: a busy slot is not a fault");
        drop(busy);
        let (outcome, got) = step_out(&mut s, 5, TermInput::Tick);
        assert_eq!(outcome, TermStep::Done, "{b:?}");
        assert_eq!(got, [TermAction::FetchScreen], "{b:?}: the focus ran first");
        assert_eq!(
            snapshot_text(&*s),
            "steps=2 focuses=1 configs=1",
            "{b:?}: focus, then the tick"
        );
    }
}

/// A blurred session drops queued edits and keeps only the wipe; the next key still runs.
#[test]
fn a_blur_while_busy_clears_the_queue_and_wipes_when_it_can() {
    for b in BACKENDS {
        let (h, mut s) = session(b);
        step(&mut s, 0, TermInput::Focus);
        let slot = h.slots_of(app(1)).into_iter().next().expect("slot");
        let busy = slot.hold_for_test();
        assert_eq!(
            step_out(
                &mut s,
                5,
                TermInput::Edit(gorca_ext_api::terminal::TermEdit::Replaced)
            )
            .0,
            TermStep::Deferred,
            "{b:?}"
        );
        let (outcome, _) = step_out(&mut s, 6, TermInput::Blur);
        assert_eq!(outcome, TermStep::Deferred, "{b:?}");
        drop(busy);
        let (outcome, got) = step_out(&mut s, 7, TermInput::Tick);
        assert_eq!(outcome, TermStep::Done, "{b:?}");
        assert!(
            got.is_empty(),
            "{b:?}: the edit was cleared, the blur says nothing"
        );
    }
}
