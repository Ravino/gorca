// SPDX-License-Identifier: GPL-3.0-or-later
//! Pointer gate and mouse command answers through the Reader (ADR-0025 MO-3).

#![allow(clippy::wildcard_enum_match_arm)] // tests look for a few effect kinds only

use super::*;
use crate::mode::GatedGrabs;
use gorca_input_api::GrabSet;
use gorca_output_api::PointerAvail;

const READY: PointerAvail = PointerAvail::Ready { version: 2 };

fn chords() -> Vec<gorca_input_api::Chord> {
    [0xffaf_u32, 0xffaa]
        .iter()
        .map(|k| gorca_input_api::Chord {
            keysym: *k,
            modifiers: Modifiers::empty(),
        })
        .collect()
}

/// A fixture whose keys carry the gated chords and one modifier.
fn gated_fixture() -> Fx {
    let mut f = fixture();
    f.reader.keys = ModeKeys {
        modifiers: vec![0xff9e],
        gated: vec![GatedGrabs {
            gate: RuntimeGate::Pointer,
            chords: Vec::new(),
            exact: chords(),
        }],
        ..ModeKeys::default()
    };
    f
}

fn grab_sets(fx: &ReaderEffects) -> Vec<GrabSet> {
    fx.iter()
        .filter_map(|e| {
            if let ReaderEffect::SetGrabSet(g) = e {
                Some(g.clone())
            } else {
                None
            }
        })
        .collect()
}

fn timers(fx: &ReaderEffects) -> Vec<Instant> {
    fx.iter()
        .filter_map(|e| {
            if let ReaderEffect::ArmTimer(t) = e {
                Some(*t)
            } else {
                None
            }
        })
        .collect()
}

fn avail(f: &mut Fx, a: PointerAvail, at: Duration) -> ReaderEffects {
    f.reader.handle(
        ReaderMsg::Control(ControlMsg::Pointer(PointerMsg::Avail(a))),
        f.now + at,
    )
}

fn tick(f: &mut Fx, at: Duration) -> ReaderEffects {
    f.reader.handle(ReaderMsg::Timer, f.now + at)
}

#[test]
fn the_gate_opens_after_two_seconds_with_one_set_key_grabs_and_closes_at_once() {
    let mut f = gated_fixture();
    let fx = avail(&mut f, READY, Duration::ZERO);
    assert!(
        grab_sets(&fx).is_empty(),
        "no grab change before the damping"
    );
    assert_eq!(timers(&fx), [f.now + Duration::from_secs(2)]);
    assert!(grab_sets(&tick(&mut f, Duration::from_millis(1999))).is_empty());
    let sets = grab_sets(&tick(&mut f, Duration::from_secs(2)));
    assert_eq!(
        sets.len(),
        1,
        "exactly one SetKeyGrabs generation per opening (MI-4)"
    );
    assert!(chords().iter().all(|c| sets[0].exact.contains(c)));
    assert!(
        !sets[0].grab_all,
        "never GrabKeyboard/UngrabKeyboard for a gate change (RG-4)"
    );
    assert_eq!(sets[0].modifiers.len(), 1);
    // Unresponsive keeps the keys grabbed: no grab change at all (C-3).
    assert!(
        grab_sets(&avail(
            &mut f,
            PointerAvail::Unresponsive,
            Duration::from_secs(5)
        ))
        .is_empty()
    );
    assert!(grab_sets(&avail(&mut f, READY, Duration::from_secs(9))).is_empty());
    // Every state in which the helper is gone closes at once, with one grab change.
    for gone in [
        PointerAvail::Absent,
        PointerAvail::Squatted,
        PointerAvail::Denied,
        PointerAvail::TooOld { version: 1 },
        PointerAvail::NoCap,
    ] {
        let mut g = gated_fixture();
        avail(&mut g, READY, Duration::ZERO);
        tick(&mut g, Duration::from_secs(2));
        let sets = grab_sets(&avail(&mut g, gone, Duration::from_secs(3)));
        assert_eq!(sets.len(), 1, "{gone:?}");
        assert!(
            chords().iter().all(|c| !sets[0].exact.contains(c)),
            "{gone:?}"
        );
    }
}

#[test]
fn a_helper_that_flaps_never_costs_a_grab_change() {
    let mut f = gated_fixture();
    let mut total = 0;
    for i in 0..40_u64 {
        let a = if i % 2 == 0 {
            READY
        } else {
            PointerAvail::Absent
        };
        let at = Duration::from_millis(i * 100);
        total += grab_sets(&avail(&mut f, a, at)).len();
        total += grab_sets(&tick(&mut f, at + Duration::from_millis(50))).len();
    }
    assert_eq!(
        total, 0,
        "a helper that never holds for 2 s never moves the grabs"
    );
}

#[test]
fn a_settings_reload_keeps_the_open_gate() {
    let mut f = gated_fixture();
    avail(&mut f, READY, Duration::ZERO);
    tick(&mut f, Duration::from_secs(2));
    let mut l = (*loaded("", LoadCause::Startup)).clone();
    l.mode_keys.gated = f.reader.keys.gated.clone();
    let fx = f.control(ControlMsg::Settings(SettingsMsg::Loaded(Arc::new(l))));
    let sets = grab_sets(&fx);
    assert_eq!(sets.len(), 1);
    assert!(
        chords().iter().all(|c| sets[0].exact.contains(c)),
        "the gate state survives a snapshot"
    );
}

#[test]
fn mouse_commands_say_why_the_mouse_is_not_available() {
    let say = |f: &mut Fx| spoken(&f.run(CoreCmd::MouseLeftClick, 1));
    let mut f = fixture();
    assert_eq!(
        say(&mut f),
        ["Mouse not available: the pointer service is not running"]
    );
    avail(&mut f, PointerAvail::TooOld { version: 1 }, Duration::ZERO);
    assert_eq!(
        say(&mut f),
        ["Mouse not available: the pointer service is too old"]
    );
    avail(&mut f, PointerAvail::NoCap, Duration::ZERO);
    assert_eq!(
        say(&mut f),
        ["Mouse not available: pointer permission is not granted."]
    );
    avail(&mut f, PointerAvail::Denied, Duration::ZERO);
    assert_eq!(
        say(&mut f),
        ["Mouse not available: gorca is not allowed by the pointer service"]
    );
    avail(&mut f, PointerAvail::Unresponsive, Duration::ZERO);
    assert_eq!(
        say(&mut f),
        ["Mouse not responding"],
        "transiently unresponsive: keys stay grabbed, the command says so"
    );
    f.control(ControlMsg::Pointer(PointerMsg::Enabled(false)));
    assert_eq!(say(&mut f), ["Mouse emulation is off"]);
}

#[test]
fn learn_mode_describes_a_gated_command_with_a_note_while_the_gate_is_closed() {
    let mut f = gated_fixture();
    let describe = |f: &mut Fx| {
        let intent = intent(CoreCmd::MouseRightClick, 1, 1);
        let mut fx = ReaderEffects::new();
        f.reader
            .describe(&intent, Some(CoreCmd::MouseRightClick.id()), &mut fx);
        spoken(&fx).join(" ")
    };
    let closed = describe(&mut f);
    assert!(
        closed.contains("click the right mouse button at the mouse position"),
        "{closed}"
    );
    assert!(closed.ends_with("not available now"), "{closed}");
    avail(&mut f, READY, Duration::ZERO);
    tick(&mut f, Duration::from_secs(2));
    let open = describe(&mut f);
    assert!(!open.contains("not available now"), "{open}");
}

// ---- MO-4: click at the pointer, drag lock, position ----------------------------------------

use crate::commands::{PointerDone, PointerOp, PointerReply, PointerReq, PtrReqId};
use gorca_output_api::{Button, ButtonAct, OutcomeKind, PointerError, PointerOutcome, PointerPos};

fn ready_fixture() -> Fx {
    let mut f = gated_fixture();
    avail(&mut f, READY, Duration::ZERO);
    tick(&mut f, Duration::from_secs(2));
    f
}

fn pointer_reqs(fx: &ReaderEffects) -> Vec<PointerReq> {
    fx.iter()
        .filter_map(|e| {
            if let ReaderEffect::Pointer(r) = e {
                Some(*r)
            } else {
                None
            }
        })
        .collect()
}

fn outcome(held: u32) -> PointerOutcome {
    PointerOutcome {
        kind: OutcomeKind::Done,
        x: 10.0,
        y: 20.0,
        window_at: 0,
        occluded: false,
        clamped: false,
        held,
    }
}

fn reply(
    f: &mut Fx,
    id: PtrReqId,
    result: Result<PointerDone, PointerError>,
    at: Duration,
) -> ReaderEffects {
    f.reader.handle(
        ReaderMsg::Control(ControlMsg::PointerReply(PointerReply { id, result })),
        f.now + at,
    )
}

fn timers_of(fx: &ReaderEffects) -> Vec<Instant> {
    timers(fx)
}

#[test]
fn a_click_speaks_first_and_sends_one_pointer_request() {
    let mut f = ready_fixture();
    for (cmd, word, b) in [
        (CoreCmd::MouseLeftClick, "Left click", Button::Left),
        (CoreCmd::MouseRightClick, "Right click", Button::Right),
        (CoreCmd::MouseMiddleClick, "Middle click", Button::Middle),
    ] {
        let fx = f.run(cmd, 1);
        assert_eq!(spoken(&fx), [word]);
        let reqs = pointer_reqs(&fx);
        assert_eq!(reqs.len(), 1, "{word}");
        assert_eq!(reqs[0].op, PointerOp::Click(b, ButtonAct::Click));
        // The speech is the first effect: the click is never awaited for it (EX-4).
        assert!(matches!(fx[0], ReaderEffect::Speak(_)));
        reply(
            &mut f,
            reqs[0].id,
            Ok(PointerDone::Outcome(outcome(0))),
            Duration::from_millis(3),
        );
    }
}

#[test]
fn a_click_the_shell_ran_late_is_reported_not_silently_lost() {
    let mut f = ready_fixture();
    let id = pointer_reqs(&f.run(CoreCmd::MouseLeftClick, 1))[0].id;
    let mut o = outcome(0);
    o.kind = OutcomeKind::Expired;
    let fx = reply(
        &mut f,
        id,
        Ok(PointerDone::Outcome(o)),
        Duration::from_millis(200),
    );
    assert_eq!(spoken(&fx), ["Mouse not responding"]);
}

#[test]
fn pointer_errors_are_spoken() {
    for (err, text) in [
        (
            PointerError::Locked,
            "Not available while the screen is locked",
        ),
        (PointerError::Busy, "Mouse busy"),
        (PointerError::RateLimited, "Mouse busy"),
        (PointerError::NoWindow, "No location"),
        (PointerError::Timeout, "Mouse not responding"),
        (PointerError::NotResponding, "Mouse not responding"),
    ] {
        let mut f = ready_fixture();
        let id = pointer_reqs(&f.run(CoreCmd::MouseLeftClick, 1))[0].id;
        let fx = reply(&mut f, id, Err(err.clone()), Duration::from_millis(5));
        assert_eq!(spoken(&fx), [text], "{err:?}");
    }
}

#[test]
fn the_left_lock_presses_speaks_locked_arms_120_s_and_unlocks() {
    let mut f = ready_fixture();
    let fx = f.run(CoreCmd::MouseLeftLockToggle, 1);
    let reqs = pointer_reqs(&fx);
    assert_eq!(reqs[0].op, PointerOp::Press(Button::Left));
    assert!(
        spoken(&fx).is_empty(),
        "locked is spoken when the helper confirms (hold table)"
    );
    let at = Duration::from_millis(4);
    let fx = reply(&mut f, reqs[0].id, Ok(PointerDone::Outcome(outcome(1))), at);
    assert_eq!(spoken(&fx), ["Left button locked"]);
    assert_eq!(timers_of(&fx), [f.now + at + Duration::from_secs(120)]);
    // A click of the locked button releases it instead.
    let fx = f.run(CoreCmd::MouseLeftClick, 1);
    let reqs = pointer_reqs(&fx);
    assert_eq!(reqs[0].op, PointerOp::Release(Button::Left));
    let fx = reply(&mut f, reqs[0].id, Ok(PointerDone::Outcome(outcome(0))), at);
    assert_eq!(spoken(&fx), ["Left button unlocked"]);
    // The right button locks independently.
    let reqs = pointer_reqs(&f.run(CoreCmd::MouseRightLockToggle, 1));
    assert_eq!(reqs[0].op, PointerOp::Press(Button::Right));
    let fx = reply(&mut f, reqs[0].id, Ok(PointerDone::Outcome(outcome(4))), at);
    assert_eq!(spoken(&fx), ["Right button locked"]);
}

#[test]
fn a_toggle_while_the_press_is_in_flight_is_busy() {
    let mut f = ready_fixture();
    f.run(CoreCmd::MouseLeftLockToggle, 1);
    assert_eq!(
        spoken(&f.run(CoreCmd::MouseLeftLockToggle, 1)),
        ["Mouse busy"]
    );
}

#[test]
fn the_lock_releases_itself_at_120_seconds_with_a_spoken_notice() {
    let mut f = ready_fixture();
    let id = pointer_reqs(&f.run(CoreCmd::MouseLeftLockToggle, 1))[0].id;
    let t0 = Duration::from_millis(1);
    reply(&mut f, id, Ok(PointerDone::Outcome(outcome(1))), t0);
    // Not yet at 119 s: the timer only re-arms.
    let fx = tick(&mut f, t0 + Duration::from_secs(119));
    assert!(pointer_reqs(&fx).is_empty());
    assert_eq!(timers_of(&fx), [f.now + t0 + Duration::from_secs(120)]);
    let fx = tick(&mut f, t0 + Duration::from_secs(120));
    let reqs = pointer_reqs(&fx);
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].op, PointerOp::Release(Button::Left));
    let fx = reply(
        &mut f,
        reqs[0].id,
        Ok(PointerDone::Outcome(outcome(0))),
        t0 + Duration::from_secs(121),
    );
    assert_eq!(spoken(&fx), ["Left button released after 2 minutes"]);
}

#[test]
fn a_failed_lock_goes_unknown_and_the_next_toggle_releases_everything() {
    let mut f = ready_fixture();
    let id = pointer_reqs(&f.run(CoreCmd::MouseLeftLockToggle, 1))[0].id;
    let fx = reply(
        &mut f,
        id,
        Err(PointerError::Timeout),
        Duration::from_millis(150),
    );
    assert_eq!(spoken(&fx), ["Mouse not responding"]);
    let fx = f.run(CoreCmd::MouseLeftLockToggle, 1);
    let reqs = pointer_reqs(&fx);
    assert_eq!(reqs[0].op, PointerOp::ReleaseAll);
    let fx = reply(
        &mut f,
        reqs[0].id,
        Ok(PointerDone::Released(0)),
        Duration::from_millis(160),
    );
    assert_eq!(spoken(&fx), ["Left button unlocked"]);
}

#[test]
fn losing_the_helper_forgets_the_lock_and_switching_the_mouse_off_releases_it() {
    let mut f = ready_fixture();
    let id = pointer_reqs(&f.run(CoreCmd::MouseLeftLockToggle, 1))[0].id;
    reply(
        &mut f,
        id,
        Ok(PointerDone::Outcome(outcome(1))),
        Duration::from_millis(1),
    );
    // mouse.enabled = false while usable: a best-effort ReleaseAll goes out before the gate closes.
    let fx = f.control(ControlMsg::Pointer(PointerMsg::Enabled(false)));
    assert_eq!(
        pointer_reqs(&fx).iter().map(|r| r.op).collect::<Vec<_>>(),
        [PointerOp::ReleaseAll]
    );
    assert_eq!(
        grab_sets(&fx).len(),
        1,
        "and the gate closes with one grab change"
    );
    // Back on, helper present: the lock state is fresh.
    f.control(ControlMsg::Pointer(PointerMsg::Enabled(true)));
    tick(&mut f, Duration::from_secs(10));
    let reqs = pointer_reqs(&f.run(CoreCmd::MouseLeftLockToggle, 1));
    assert_eq!(
        reqs[0].op,
        PointerOp::Press(Button::Left),
        "a fresh press, not a release"
    );
    // Helper vanishes while pressed: the state is dropped.
    reply(
        &mut f,
        reqs[0].id,
        Ok(PointerDone::Outcome(outcome(1))),
        Duration::from_secs(11),
    );
    avail(&mut f, PointerAvail::Absent, Duration::from_secs(12));
    assert_eq!(
        spoken(&f.run(CoreCmd::MouseLeftLockToggle, 1)),
        ["Mouse not available: the pointer service is not running"]
    );
}

#[test]
fn say_position_reads_the_window_position_once_and_the_screen_position_twice() {
    let mut f = ready_fixture();
    let pos = PointerPos {
        x: 310.4,
        y: 200.6,
        window: 42,
        wx: 210.0,
        wy: 100.0,
        monitor: 1,
    };
    let id = pointer_reqs(&f.run(CoreCmd::MouseSayPosition, 1))[0].id;
    let fx = reply(
        &mut f,
        id,
        Ok(PointerDone::Pos(pos.clone())),
        Duration::from_millis(2),
    );
    assert_eq!(spoken(&fx), ["window, 210, 100"]);
    let id = pointer_reqs(&f.run(CoreCmd::MouseSayPosition, 2))[0].id;
    let fx = reply(
        &mut f,
        id,
        Ok(PointerDone::Pos(pos)),
        Duration::from_millis(3),
    );
    assert_eq!(spoken(&fx), ["Screen 310, 201, monitor 2"]);
}

#[test]
fn review_to_pointer_requests_a_hit_test_and_says_no_location_when_nothing_is_hit() {
    let mut f = ready_fixture();
    let reqs = pointer_reqs(&f.run(CoreCmd::MouseReviewToPointer, 1));
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].op, PointerOp::Hit);
    let fx = reply(
        &mut f,
        reqs[0].id,
        Ok(PointerDone::Hit(None)),
        Duration::from_millis(5),
    );
    assert_eq!(spoken(&fx), ["No location"]);
    // A hit-test timeout is "no location" too and leaves the cursor unchanged (ADR-0035 2.9).
    let id = pointer_reqs(&f.run(CoreCmd::MouseReviewToPointer, 1))[0].id;
    let fx = reply(
        &mut f,
        id,
        Err(PointerError::Timeout),
        Duration::from_millis(255),
    );
    assert_eq!(spoken(&fx), ["No location"]);
}

fn at_reqs(fx: &ReaderEffects) -> Vec<crate::commands::PointerAtReq> {
    fx.iter()
        .filter_map(|e| {
            if let ReaderEffect::PointerAt(r) = e {
                Some(*r)
            } else {
                None
            }
        })
        .collect()
}

#[test]
fn route_to_review_locates_the_focused_object_and_says_moved() {
    use crate::commands::AtAct;
    let mut f = ready_fixture();
    // nothing focused: no location, and nothing is asked
    let fx = f.run(CoreCmd::MouseRouteToReview, 1);
    assert_eq!(spoken(&fx), ["No location"]);
    assert!(at_reqs(&fx).is_empty());
    f.focus(1);
    let fx = f.run(CoreCmd::MouseRouteToReview, 1);
    let reqs = at_reqs(&fx);
    assert_eq!(reqs.len(), 1);
    assert_eq!(
        (reqs[0].node, reqs[0].offset, reqs[0].act),
        (key(1), None, AtAct::Move)
    );
    assert_eq!(reqs[0].if_covered, gorca_output_api::IfCovered::Proceed);
    assert!(spoken(&fx).is_empty(), "spoken on the answer");
    let fx = reply(
        &mut f,
        reqs[0].id,
        Ok(PointerDone::Outcome(outcome(0))),
        Duration::from_millis(4),
    );
    assert_eq!(spoken(&fx), ["Mouse moved"]);
    // covered: said too
    let id = at_reqs(&f.run(CoreCmd::MouseRouteToReview, 1))[0].id;
    let mut o = outcome(0);
    o.occluded = true;
    let fx = reply(
        &mut f,
        id,
        Ok(PointerDone::Outcome(o)),
        Duration::from_millis(5),
    );
    assert_eq!(spoken(&fx), ["Mouse moved", "Covered"]);
}

#[test]
fn a_target_that_cannot_be_located_is_reported_and_a_hidden_window_says_so() {
    let mut f = ready_fixture();
    f.focus(1);
    for (err, text) in [
        (PointerError::NoLocation, "No location"),
        (PointerError::NotVisible, "Window not visible"),
        (PointerError::Timeout, "Mouse not responding"),
    ] {
        let id = at_reqs(&f.run(CoreCmd::MouseRouteToReview, 1))[0].id;
        let fx = reply(&mut f, id, Err(err.clone()), Duration::from_millis(5));
        assert_eq!(spoken(&fx), [text], "{err:?}");
    }
}

#[test]
fn the_backend_hint_follows_the_permission_message() {
    let mut f = fixture();
    f.control(ControlMsg::PointerHint(Arc::from(
        "Allow pointer in ~/x.json",
    )));
    avail(&mut f, PointerAvail::NoCap, Duration::ZERO);
    assert_eq!(
        spoken(&f.run(CoreCmd::MouseLeftClick, 1)),
        ["Mouse not available: pointer permission is not granted. Allow pointer in ~/x.json"]
    );
}

#[test]
fn mouse_enabled_in_the_settings_drives_the_gate() {
    let mut f = ready_fixture();
    assert!(f.reader.cmd.pointer.is_open());
    let mut l = (*loaded("[mouse]\nenabled = false\n", LoadCause::Startup)).clone();
    l.mode_keys.gated = f.reader.keys.gated.clone();
    let fx = f.control(ControlMsg::Settings(SettingsMsg::Loaded(Arc::new(l))));
    assert!(!f.reader.cmd.pointer.is_open());
    let sets = grab_sets(&fx);
    assert!(!sets.is_empty());
    assert!(
        chords()
            .iter()
            .all(|c| !sets.last().is_some_and(|s| s.exact.contains(c)))
    );
}

#[test]
fn a_lost_reply_does_not_wedge_the_lock() {
    let mut f = ready_fixture();
    let first = pointer_reqs(&f.run(CoreCmd::MouseLeftLockToggle, 1));
    assert_eq!(first.len(), 1);
    // The reply never comes (dropped channel, cleared table): the Reader's timer gives up after 1 s.
    let fx = tick(&mut f, Duration::from_millis(1100));
    assert_eq!(spoken(&fx), ["Mouse not responding"]);
    let fx = f.run(CoreCmd::MouseLeftLockToggle, 1);
    assert_eq!(
        pointer_reqs(&fx)[0].op,
        PointerOp::ReleaseAll,
        "recovers instead of answering busy forever"
    );
}

// ---- MO-5b: item clicks ------------------------------------------------------------------------------------

use crate::commands::ItemAction;

fn load_mouse(f: &mut Fx, text: &str) {
    let mut l = (*loaded(text, LoadCause::Startup)).clone();
    l.mode_keys.gated = f.reader.keys.gated.clone();
    f.control(ControlMsg::Settings(SettingsMsg::Loaded(Arc::new(l))));
}

#[test]
fn item_clicks_try_the_applications_action_first_with_the_right_kind() {
    let mut f = ready_fixture();
    f.focus(1);
    let left = at_reqs(&f.run(CoreCmd::MouseLeftClickItem, 1));
    assert_eq!(left.len(), 1);
    assert_eq!(
        (left[0].node, left[0].act, left[0].item),
        (
            key(1),
            crate::commands::AtAct::Click(Button::Left),
            Some(ItemAction::Click)
        )
    );
    assert_eq!(left[0].if_covered, gorca_output_api::IfCovered::Refuse);
    let right = at_reqs(&f.run(CoreCmd::MouseRightClickItem, 1));
    assert_eq!(
        (right[0].act, right[0].item),
        (
            crate::commands::AtAct::Click(Button::Right),
            Some(ItemAction::ContextMenu)
        )
    );
}

#[test]
fn an_item_click_is_spoken_after_the_outcome_whatever_did_it() {
    let mut f = ready_fixture();
    f.focus(1);
    let go = |f: &mut Fx, cmd, result| {
        let id = at_reqs(&f.run(cmd, 1))[0].id;
        spoken(&reply(f, id, result, Duration::from_millis(5)))
    };
    // done by the application's action
    assert_eq!(
        go(&mut f, CoreCmd::MouseLeftClickItem, Ok(PointerDone::Acted)),
        ["Left click"]
    );
    // done by the pointer
    assert_eq!(
        go(
            &mut f,
            CoreCmd::MouseRightClickItem,
            Ok(PointerDone::Outcome(outcome(0)))
        ),
        ["Right click"]
    );
    // covered / outside / hidden / failed
    let mut cov = outcome(0);
    cov.kind = OutcomeKind::RefusedOccluded;
    assert_eq!(
        go(
            &mut f,
            CoreCmd::MouseLeftClickItem,
            Ok(PointerDone::Outcome(cov))
        ),
        ["Covered"]
    );
    let mut out = outcome(0);
    out.kind = OutcomeKind::RefusedOutside;
    assert_eq!(
        go(
            &mut f,
            CoreCmd::MouseLeftClickItem,
            Ok(PointerDone::Outcome(out))
        ),
        ["No location"]
    );
    assert_eq!(
        go(
            &mut f,
            CoreCmd::MouseLeftClickItem,
            Err(PointerError::NotVisible)
        ),
        ["Window not visible"]
    );
    assert_eq!(
        go(
            &mut f,
            CoreCmd::MouseLeftClickItem,
            Err(PointerError::NoLocation)
        ),
        ["No location"]
    );
}

#[test]
fn the_action_path_works_without_a_pointer_backend_but_the_pointer_path_says_why_it_cannot() {
    // action_first (the default): no helper at all, the action is still tried
    let mut f = fixture();
    f.focus(1);
    let fx = f.run(CoreCmd::MouseLeftClickItem, 1);
    assert_eq!(at_reqs(&fx).len(), 1, "the action path needs no helper");
    // item_click = pointer: the pointer is needed, so the missing helper is spoken and nothing is sent
    let mut f = fixture();
    f.focus(1);
    load_mouse(&mut f, "[mouse]\nitem_click = \"pointer\"\n");
    let fx = f.run(CoreCmd::MouseLeftClickItem, 1);
    assert!(at_reqs(&fx).is_empty());
    assert_eq!(
        spoken(&fx),
        ["Mouse not available: the pointer service is not running"]
    );
}

#[test]
fn item_click_pointer_mode_skips_the_action_and_if_covered_click_proceeds() {
    let mut f = ready_fixture();
    f.focus(1);
    load_mouse(
        &mut f,
        "[mouse]\nitem_click = \"pointer\"\nif_covered = \"click\"\n",
    );
    let r = at_reqs(&f.run(CoreCmd::MouseLeftClickItem, 1));
    assert_eq!(r[0].item, None);
    assert_eq!(r[0].if_covered, gorca_output_api::IfCovered::Proceed);
}

#[test]
fn announce_move_off_keeps_route_to_review_quiet() {
    let mut f = ready_fixture();
    f.focus(1);
    load_mouse(&mut f, "[mouse]\nannounce_move = false\n");
    let id = at_reqs(&f.run(CoreCmd::MouseRouteToReview, 1))[0].id;
    let fx = reply(
        &mut f,
        id,
        Ok(PointerDone::Outcome(outcome(0))),
        Duration::from_millis(3),
    );
    assert!(spoken(&fx).is_empty());
}

// ---- S-15: pointer rows per review kind and source ---------------------------------------------

use crate::review::cursor::{ReviewNode, ReviewPos};
use crate::review::flat::pos_at;
use crate::review::model::{
    Completeness, Line, LineModel, LineSource, Zone, ZoneKind, ZoneTarget, flat_line_starts,
    next_model_id,
};
use crate::review::{ReviewCursor, ReviewFrom, ReviewKind, ReviewOrigin};
use gorca_model::Rect;
use std::collections::HashMap;
use std::sync::Arc;

fn set_review(f: &mut Fx, cursor: ReviewCursor) {
    f.reader.mode = Mode::Review {
        origin: ReviewOrigin {
            node: cursor.nav,
            from: ReviewFrom::Focus,
        },
        cursor,
    };
}

fn text_model(
    source: LineSource,
    surface: u64,
    node: u64,
    texts: &[(&str, Option<Rect>)],
) -> Arc<LineModel> {
    let mut lines = Vec::new();
    let mut zones = Vec::new();
    let mut by_node: HashMap<ZoneTarget, smallvec::SmallVec<[u32; 2]>> = HashMap::new();
    let mut start = 0u32;
    for (i, (text, rect)) in texts.iter().enumerate() {
        let top = i32::try_from(i).unwrap_or(0) * 16;
        let n = u32::try_from(text.chars().count()).unwrap_or(0);
        let g = u32::try_from(zones.len()).unwrap_or(0);
        zones.push(Zone {
            node: ZoneTarget::Node(key(node)),
            kind: ZoneKind::Text {
                src: start..start + n,
            },
            text: Arc::from(*text),
            rect: *rect,
            name: None,
            label_like: false,
        });
        by_node
            .entry(ZoneTarget::Node(key(node)))
            .or_default()
            .push(g);
        lines.push(Line {
            zones: g..g + 1,
            top,
            bottom: top + 16,
            text: Arc::from(*text),
        });
        start = start + n + 1;
    }
    let lines = lines.into_boxed_slice();
    Arc::new(LineModel {
        id: next_model_id(),
        app: app(),
        surface: key(surface),
        source,
        flat_starts: flat_line_starts(&lines),
        lines,
        zones: zones.into_boxed_slice(),
        by_node,
        checks: Box::new([]),
        texts: HashMap::new(),
        built_rev: 0,
        built_at: Instant::now(),
        completeness: Completeness::Complete,
        clip: Rect {
            x: 0,
            y: 0,
            w: 1,
            h: 1,
        },
        mirror_backed: false,
        focus_line: None,
        secret_lines: None,
    })
}

#[allow(clippy::unnecessary_wraps)] // keeps the text_model row tuples compact
fn rect(x: i32, y: i32, w: u32, h: u32) -> Option<Rect> {
    Some(Rect { x, y, w, h })
}

#[test]
fn route_to_review_uses_the_object_text_offset_and_refuses_secret_and_desktop_rows() {
    let mut f = ready_fixture();
    f.focus(1);
    // Object review over a text object: the character offset is aimed at.
    f.reader.review.text = Some(crate::review::text::TextModel::new(
        key(1),
        app(),
        key(1),
        crate::review::ModelId(1),
    ));
    set_review(
        &mut f,
        ReviewCursor {
            nav: ReviewNode::Node(key(1)),
            pos: ReviewPos::Object {
                offset: 3,
                text_line: Some(0),
            },
        },
    );
    let fx = f.run(CoreCmd::MouseRouteToReview, 1);
    let reqs = at_reqs(&fx);
    assert_eq!((reqs[0].node, reqs[0].offset), (key(1), Some(3)));

    // Desktop root: "no location", never a stage injection.
    set_review(
        &mut f,
        ReviewCursor::at(ReviewNode::Desktop, ReviewKind::Object),
    );
    let fx = f.run(CoreCmd::MouseRouteToReview, 1);
    assert_eq!(spoken(&fx), ["No location"]);
    assert!(at_reqs(&fx).is_empty());

    // Secret/X-5/X-6 node: never targeted by route or item click.
    f.writer.apply(
        SnapshotBatch {
            nodes: vec![Arc::new(
                (*snap(9, Role::PasswordEntry, "pw", Some(2)))
                    .clone()
                    .force_secret(),
            )],
            ..Default::default()
        },
        gorca_mirror::ApplyOrigin::Push,
    );
    set_review(
        &mut f,
        ReviewCursor {
            nav: ReviewNode::Node(key(9)),
            pos: ReviewPos::Object {
                offset: 0,
                text_line: None,
            },
        },
    );
    let fx = f.run(CoreCmd::MouseRouteToReview, 1);
    assert_eq!(spoken(&fx), ["No location"]);
    assert!(at_reqs(&fx).is_empty());
    let fx = f.run(CoreCmd::MouseLeftClickItem, 1);
    assert_eq!(spoken(&fx), ["No location"]);
    assert!(at_reqs(&fx).is_empty());
}

#[test]
fn screen_and_terminal_rows_aim_at_the_zone_character_or_cell_offset() {
    let mut f = ready_fixture();
    f.writer.apply(
        SnapshotBatch {
            nodes: vec![snap(1, Role::Terminal, "term", Some(2))],
            ..Default::default()
        },
        gorca_mirror::ApplyOrigin::Push,
    );
    let m = text_model(
        LineSource::Geometry,
        key(1).local.0,
        1,
        &[("Hello", rect(10, 10, 50, 20))],
    );
    let pos = pos_at(&m, 0, 0, 2).unwrap();
    f.reader.review.cur = Some(Arc::clone(&m));
    set_review(
        &mut f,
        ReviewCursor {
            nav: ReviewNode::Node(key(1)),
            pos: ReviewPos::Screen(Some(pos)),
        },
    );
    let fx = f.run(CoreCmd::MouseRouteToReview, 1);
    let reqs = at_reqs(&fx);
    assert_eq!((reqs[0].node, reqs[0].offset), (key(1), Some(2)));
    // Item click (action-first) keeps the character for the pointer fallback.
    let fx = f.run(CoreCmd::MouseLeftClickItem, 1);
    let reqs = at_reqs(&fx);
    assert_eq!(reqs[0].item, Some(ItemAction::Click));
    assert_eq!(reqs[0].offset, Some(2));

    // Terminal: row/column becomes the scalar text offset of the screen snapshot.
    let term = text_model(
        LineSource::Terminal,
        key(1).local.0,
        1,
        &[("abcde", None), ("fghij", None)],
    );
    let pos = pos_at(&term, 1, 0, 2).unwrap();
    f.reader.review.cur = Some(Arc::clone(&term));
    set_review(
        &mut f,
        ReviewCursor {
            nav: ReviewNode::Node(key(1)),
            pos: ReviewPos::Screen(Some(pos)),
        },
    );
    let fx = f.run(CoreCmd::MouseRouteToReview, 1);
    let reqs = at_reqs(&fx);
    // second row starts at scalar 6; column 2 of the row is offset 8
    assert_eq!((reqs[0].node, reqs[0].offset), (key(1), Some(8)));
}

#[test]
fn review_activate_and_move_focus_use_the_zone_under_a_screen_position() {
    use crate::commands::CoreCmd;
    let mut f = ready_fixture();
    f.focus(1);
    let m = text_model(
        LineSource::Geometry,
        key(1).local.0,
        1,
        &[("Hello", rect(10, 10, 50, 20))],
    );
    let pos = pos_at(&m, 0, 0, 0).unwrap();
    f.reader.review.cur = Some(m);
    set_review(
        &mut f,
        ReviewCursor {
            nav: ReviewNode::Node(key(1)),
            pos: ReviewPos::Screen(Some(pos)),
        },
    );
    let fx = f.run(CoreCmd::ReviewActivate, 1);
    let acts: Vec<_> = fx
        .iter()
        .filter_map(|e| match e {
            ReaderEffect::ReviewAct { act, .. } => Some(act.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        acts,
        [gorca_connector_api::ActionReq::DoDefault { node: key(1) }]
    );
}

#[test]
fn move_focus_falls_back_to_the_item_click_when_atspi_refuses() {
    use crate::review::ReviewMsg;
    let mut f = ready_fixture();
    f.focus(1);
    set_review(
        &mut f,
        ReviewCursor {
            nav: ReviewNode::Node(key(1)),
            pos: ReviewPos::Object {
                offset: 0,
                text_line: None,
            },
        },
    );
    let mut fx = ReaderEffects::new();
    f.reader
        .review_command(CoreCmd::ReviewMoveFocus, 1, f.now, &mut fx);
    let first = fx.iter().find_map(|e| match e {
        ReaderEffect::ReviewAct { req, act } => Some((*req, act.clone())),
        _ => None,
    });
    let Some((mut req, mut act)) = first else {
        panic!("move_focus must try AT-SPI Focus first");
    };
    assert_eq!(act, gorca_connector_api::ActionReq::Focus { node: key(1) });
    let mut fell_back = false;
    for _ in 0..4 {
        let fx = f.reader.handle(
            ReaderMsg::Review(ReviewMsg::ActionDone {
                req,
                result: Err(crate::review::NavFetchError::Timeout),
            }),
            f.now,
        );
        let ptr = at_reqs(&fx);
        if !ptr.is_empty() {
            assert_eq!(ptr[0].node, key(1));
            assert_eq!(ptr[0].item, Some(ItemAction::Click));
            assert!(spoken(&fx).is_empty(), "spoken after the outcome");
            fell_back = true;
            break;
        }
        let next = fx.iter().find_map(|e| match e {
            ReaderEffect::ReviewAct { req, act } => Some((*req, act.clone())),
            _ => None,
        });
        let Some((r, a)) = next else {
            break;
        };
        assert_ne!(a, gorca_connector_api::ActionReq::Focus { node: key(1) });
        req = r;
        act = a;
    }
    assert!(fell_back, "the pointer fallback was not dispatched");
    let _ = act;
}
