// SPDX-License-Identifier: GPL-3.0-or-later
//! Regression tests for the ADR-0028 virtual-actions review fixes (Block 6): secret targets and
//! awaits, bounded destructive confirmation, unknown destructive kinds, host scope revalidation,
//! owner-scoped selectors, report cue modes and capability-aware hints.

use std::sync::Arc;
use std::time::Duration;

use gorca_config::{ActionsHint, DestructiveWarning};
use gorca_doc::web::{DocOp, NodeData, PropsPatch};
use gorca_model::sem::{SemEntry, SemFlags, SemRole};
use gorca_model::{
    DocAction, ShowAs, VActAim, VActButton, VActHover, VActKind, VActOwner, VActPointer, VActStep,
    VActTarget, VAction, VActs, VSelector,
};
use gorca_output_api::{CueId, PointerAvail};
use smallvec::SmallVec;

use super::*;

const OWNER: &str = "example.test";

fn owner() -> VActOwner {
    VActOwner {
        id: Arc::from(OWNER),
        name: Arc::from("Example"),
        first_party: true,
        tainted: false,
    }
}

fn action(id: u16, label: &str, kind: VActKind, steps: Vec<VActStep>) -> VAction {
    VAction {
        owner: owner(),
        id,
        label: Arc::from(label),
        kind,
        primary: false,
        show: ShowAs::Attached,
        steps: SmallVec::from_vec(steps),
        basis: 1,
    }
}

fn vacts(actions: Vec<VAction>, selectors: Vec<VSelector>) -> VActs {
    VActs { actions, selectors }
}

fn selector(id: u16, class: &str) -> VSelector {
    VSelector {
        owner: Arc::from(OWNER),
        id,
        tag: None,
        class: Some(Arc::from(class)),
        aria_role: None,
    }
}

fn class_hash(class: &str) -> u64 {
    let mut hsh = 0xcbf2_9ce4_8422_2325u64;
    for b in class.bytes() {
        hsh ^= u64::from(b);
        hsh = hsh.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hsh
}

fn doc_node(r: &Rig, local: u64) -> DocNodeId {
    r.join.get(nk(local)).expect("joined node").1
}

fn doc_node_of_src(r: &Rig, src_id: u64) -> DocNodeId {
    r.tr.id_of(SrcNodeId(src_id)).expect("source node")
}

/// Apply a props patch and publish it as a document change notice.
fn patch_props(r: &mut Rig, id: DocNodeId, patch: PropsPatch, rev: u64) -> ReaderEffects {
    r.writer
        .apply(DocOp::SetProps { id, patch })
        .expect("set props");
    r.writer.publish();
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed { doc: DocId(1), rev }),
        r.now,
    )
}

fn update_data(
    r: &mut Rig,
    id: DocNodeId,
    rev: u64,
    f: impl FnOnce(&mut NodeData),
) -> ReaderEffects {
    let h = r.docs.get(DocId(1)).unwrap();
    let mut data = h
        .read
        .with(|d| d.node(id).and_then(|v| v.data.cloned()))
        .expect("node data");
    f(&mut data);
    patch_props(
        r,
        id,
        PropsPatch {
            data: Some(Some(Arc::new(data))),
            ..PropsPatch::default()
        },
        rev,
    )
}

fn set_vacts(r: &mut Rig, local: u64, acts: VActs, rev: u64) -> ReaderEffects {
    let id = doc_node(r, local);
    update_data(r, id, rev, |d| d.vacts = Some(Arc::new(acts)))
}

fn mark_secret(d: &mut NodeData, class: &str) {
    let mut e = SemEntry::default();
    e.sem.role = SemRole::TextBox;
    e.sem.flags |= SemFlags::SECRET;
    d.sem = Some(Arc::new(e));
    d.basis.class_hash = class_hash(class);
}

fn mark_class(d: &mut NodeData, class: &str) {
    d.basis.class_hash = class_hash(class);
}

fn enable(r: &mut Rig) {
    Arc::make_mut(&mut r.reader.cmd.effective).vactions.enabled = true;
}

fn pointer_ready(r: &mut Rig) {
    r.reader.handle(
        ReaderMsg::Control(crate::ControlMsg::Pointer(crate::PointerMsg::Avail(
            PointerAvail::Ready { version: 2 },
        ))),
        r.now,
    );
}

fn navigate_to_host(r: &mut Rig) {
    r.focus(1002);
}

fn add_child(
    r: &mut Rig,
    parent_src: u64,
    children: &[u64],
    node: SrcNode,
    rev: u64,
) -> ReaderEffects {
    let out =
        r.tr.apply(
            &mut r.writer,
            vec![
                DocDelta::Upsert(vec![node]),
                kids(parent_src, children),
                DocDelta::Settled { batch: rev },
            ],
        )
        .expect("apply child");
    r.writer.publish();
    for (l, id) in out.join_add {
        r.join.set(
            NodeKey {
                app: app(),
                local: l,
            },
            (DocId(1), id),
        );
    }
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed { doc: DocId(1), rev }),
        r.now,
    )
}

fn raw_key(r: &mut Rig, keysym: u32) -> ReaderEffects {
    r.now += Duration::from_millis(50);
    let ev = KeyEvent {
        keycode: 1,
        keysym,
        unichar: 0,
        modifiers: Modifiers::empty(),
        pressed: true,
    };
    r.reader.handle(
        ReaderMsg::Key(KeyIntent {
            event: ev,
            class: KeyClass::Swallowed,
            kind: PressKind::Press,
            repeat: 1,
            chord: None,
            at: r.now,
            epoch: Epoch(r.epoch.current().0 + 1),
        }),
        r.now,
    )
}

fn cues(fx: &ReaderEffects) -> Vec<CueId> {
    let mut out = Vec::new();
    for e in fx {
        if let ReaderEffect::Cue(c) = e {
            out.push(*c);
        }
    }
    out
}

fn web_acts(fx: &ReaderEffects) -> Vec<(DocNodeId, DocAction)> {
    let mut out = Vec::new();
    for w in effects_web(fx) {
        if let WebEffect::Act { node, act, .. } = w {
            out.push((node, act));
        }
    }
    out
}

fn all_said(fx: &ReaderEffects) -> String {
    spoken(fx).join(" ").to_lowercase()
}

fn delete_steps() -> Vec<VActStep> {
    vec![VActStep::Focus(VActTarget::Host)]
}

// ---- MF-2 / SF-9: secret target nodes ---------------------------------------------------------

#[test]
fn secret_awaited_node_is_skipped_and_a_visible_one_is_focused() {
    let mut r = rig();
    enable(&mut r);
    let mut act = action(
        1,
        "Reveal",
        VActKind::Open,
        vec![
            VActStep::Await(gorca_model::VActAwait {
                selector: 1,
                within_ms: 500,
            }),
            VActStep::Focus(VActTarget::Awaited),
        ],
    );
    act.primary = true;
    let _ = set_vacts(
        &mut r,
        1002,
        vacts(vec![act], vec![selector(1, "reveal")]),
        2,
    );
    navigate_to_host(&mut r);
    let fx = r.key(CoreCmd::VactionsPrimary);
    assert!(web_acts(&fx).is_empty(), "{fx:?}");
    assert!(matches!(
        r.reader.vact.run,
        crate::vact::VactRun::Stepping {
            pending: crate::vact::VactWait::Await,
            ..
        }
    ));

    // A new node that matches the selector by class but carries the fused SECRET mark must not
    // satisfy the await (MF-2 and SF-9: secret is read from the fused entry, not only the role).
    let secret = run(50, "secret text");
    let fx = add_child(&mut r, 2, &[3, 50], secret, 3);
    let secret_id = doc_node_of_src(&r, 50);
    let fx2 = update_data(&mut r, secret_id, 4, |d| mark_secret(d, "reveal"));
    assert!(web_acts(&fx).is_empty(), "{fx:?}");
    assert!(web_acts(&fx2).is_empty(), "{fx2:?}");
    assert!(matches!(
        r.reader.vact.run,
        crate::vact::VactRun::Stepping {
            pending: crate::vact::VactWait::Await,
            ..
        }
    ));

    // A visible node that matches does satisfy it and the plan acts on that node, not the secret.
    let shown = run(51, "visible");
    let _ = add_child(&mut r, 2, &[3, 50, 51], shown, 5);
    let shown_id = doc_node_of_src(&r, 51);
    let fx = update_data(&mut r, shown_id, 6, |d| mark_class(d, "reveal"));
    let acts = web_acts(&fx);
    assert_eq!(acts.len(), 1, "fx={fx:?}");
    assert_eq!(acts[0].0, shown_id);
    assert_eq!(acts[0].1, DocAction::Focus);
    assert_ne!(shown_id, secret_id);
}

#[test]
fn secret_host_and_sub_targets_fail_changed_without_acting() {
    let mut r = rig();
    enable(&mut r);
    pointer_ready(&mut r);
    // The link child of the paragraph is marked secret through the fused entry.
    let child = doc_node_of_src(&r, 3);
    let _ = update_data(&mut r, child, 2, |d| mark_secret(d, "hidden"));
    for step in [
        VActStep::Focus(VActTarget::Sub(child.to_u64())),
        VActStep::Cursor(VActTarget::Sub(child.to_u64())),
        VActStep::Pointer(VActPointer {
            target: VActTarget::Sub(child.to_u64()),
            button: VActButton::Left,
            clicks: 1,
            aim: VActAim::Centre,
        }),
        VActStep::Hover(VActHover {
            target: VActTarget::Sub(child.to_u64()),
            aim: VActAim::Centre,
        }),
    ] {
        let mut act = action(1, "Go", VActKind::Open, vec![step]);
        act.primary = true;
        r.now += Duration::from_millis(350);
        let _ = set_vacts(&mut r, 1002, vacts(vec![act], Vec::new()), 3);
        navigate_to_host(&mut r);
        let fx = r.key(CoreCmd::VactionsPrimary);
        assert!(web_acts(&fx).is_empty(), "acted on secret: {fx:?}");
        assert!(pointer_effects(&fx).is_empty(), "pointer on secret: {fx:?}");
        assert!(
            all_said(&fx).contains("changed"),
            "expected Changed, said {:?}",
            spoken(&fx)
        );
    }
}

#[test]
fn a_host_that_turns_secret_during_an_await_fails_changed() {
    let mut r = rig();
    enable(&mut r);
    let mut act = action(
        1,
        "Wait",
        VActKind::Open,
        vec![
            VActStep::Await(gorca_model::VActAwait {
                selector: 1,
                within_ms: 500,
            }),
            VActStep::Focus(VActTarget::Awaited),
        ],
    );
    act.primary = true;
    let _ = set_vacts(
        &mut r,
        1002,
        vacts(vec![act], vec![selector(1, "reveal")]),
        2,
    );
    navigate_to_host(&mut r);
    let fx = r.key(CoreCmd::VactionsPrimary);
    assert!(web_acts(&fx).is_empty());
    let host = doc_node(&r, 1002);
    let fx = update_data(&mut r, host, 3, |d| mark_secret(d, "reveal"));
    assert!(web_acts(&fx).is_empty(), "{fx:?}");
    assert!(all_said(&fx).contains("changed"), "said {:?}", spoken(&fx));
    assert!(!r.reader.vact.run.is_active());
}

// ---- MF-3: destructive menu confirmation expires ---------------------------------------------

#[test]
fn destructive_menu_confirmation_expires_and_other_keys_cancel_it() {
    let mut r = rig();
    enable(&mut r);
    let mut act = action(1, "Delete", VActKind::Delete, delete_steps());
    act.primary = false;
    let _ = set_vacts(&mut r, 1002, vacts(vec![act], Vec::new()), 2);
    navigate_to_host(&mut r);
    let fx = r.key(CoreCmd::VactionsMenu);
    assert!(r.reader.vact.menu.is_some(), "{fx:?}");
    // First Enter: warning and pending confirmation, not the effect.
    let fx = raw_key(&mut r, 0xff0d);
    assert!(web_acts(&fx).is_empty(), "{fx:?}");
    assert!(all_said(&fx).contains("press again"), "{:?}", spoken(&fx));
    assert!(
        r.reader
            .vact
            .menu
            .as_ref()
            .is_some_and(|m| m.confirming.is_some())
    );
    // Wait past the 2 s window: the timer clears it, logs the cancel and says Cancelled.
    r.now += Duration::from_secs(2) + Duration::from_millis(1);
    let fx = r.reader.handle(ReaderMsg::Timer, r.now);
    assert!(web_acts(&fx).is_empty(), "{fx:?}");
    assert!(all_said(&fx).contains("cancelled"), "{:?}", spoken(&fx));
    assert!(
        r.reader
            .vact
            .menu
            .as_ref()
            .is_some_and(|m| m.confirming.is_none())
    );
    // The menu stays open; Enter starts a new warning instead of running.
    let fx = raw_key(&mut r, 0xff0d);
    assert!(web_acts(&fx).is_empty(), "{fx:?}");
    assert!(
        r.reader
            .vact
            .menu
            .as_ref()
            .is_some_and(|m| m.confirming.is_some())
    );

    // Another key cancels a pending confirmation silently.
    let fx = raw_key(&mut r, 0xff54); // Down
    assert!(web_acts(&fx).is_empty(), "{fx:?}");
    assert!(
        r.reader
            .vact
            .menu
            .as_ref()
            .is_some_and(|m| m.confirming.is_none())
    );
    let fx = raw_key(&mut r, 0xff0d);
    assert!(
        web_acts(&fx).is_empty(),
        "re-warned action must not run: {fx:?}"
    );
    // A second Enter inside the new window completes it.
    let fx = raw_key(&mut r, 0xff0d);
    let acts = web_acts(&fx);
    assert_eq!(acts.len(), 1, "{fx:?}");
    assert_eq!(acts[0].1, DocAction::Focus);
}

// ---- MF-4: unknown kind >= 64 is destructive --------------------------------------------------

#[test]
fn unknown_kind_69_requires_confirmation_and_is_never_primary() {
    let mut r = rig();
    enable(&mut r);
    let mut act = action(7, "Mystery", VActKind::from_code(69), delete_steps());
    act.primary = true;
    let _ = set_vacts(&mut r, 1002, vacts(vec![act], Vec::new()), 2);
    navigate_to_host(&mut r);
    let fx = r.key(CoreCmd::VactionsPrimary);
    assert!(web_acts(&fx).is_empty(), "{fx:?}");
    assert!(all_said(&fx).contains("press again"), "{:?}", spoken(&fx));
    assert!(matches!(
        r.reader.vact.run,
        crate::vact::VactRun::Confirming { .. }
    ));
    // The second gesture inside 2 s runs it.
    let fx = r.key(CoreCmd::VactionsPrimary);
    let acts = web_acts(&fx);
    assert_eq!(acts.len(), 1, "{fx:?}");
    assert_eq!(acts[0].1, DocAction::Focus);
}

// ---- MF-16 / MF-9: hints respect capabilities and report modes --------------------------------

#[test]
fn hint_availability_covers_pointer_keys_secret_and_host_ancestors() {
    let mut r = rig();
    enable(&mut r);
    let pointer_action = action(
        1,
        "Pointer",
        VActKind::Open,
        vec![VActStep::Pointer(VActPointer {
            target: VActTarget::Host,
            button: VActButton::Left,
            clicks: 1,
            aim: VActAim::Centre,
        })],
    );
    let _ = set_vacts(&mut r, 1002, vacts(vec![pointer_action], Vec::new()), 2);
    assert!(!r.reader.node_has_vacts(nk(1002)), "no pointer service");
    r.focus(1002);
    let fx = r.focus(1002);
    assert!(!all_said(&fx).contains("has actions"), "{:?}", spoken(&fx));
    pointer_ready(&mut r);
    assert!(r.reader.node_has_vacts(nk(1002)), "pointer ready");
    let fx = r.focus(1002);
    assert!(all_said(&fx).contains("has actions"), "{:?}", spoken(&fx));

    // A keys-only action is never available (no key injector yet), even with the pointer ready.
    let keys_action = action(
        2,
        "Keys",
        VActKind::Open,
        vec![VActStep::Keys(vec![gorca_model::VActChord {
            keysym: 0x63,
            mods: 2,
        }])],
    );
    let _ = set_vacts(&mut r, 1002, vacts(vec![keys_action], Vec::new()), 3);
    assert!(!r.reader.node_has_vacts(nk(1002)));

    // A child under a host ancestor inherits the hint; a secret node under a host does not.
    let focus_action = action(3, "Go", VActKind::Open, delete_steps());
    let _ = set_vacts(&mut r, 1004, vacts(vec![focus_action], Vec::new()), 4);
    assert!(r.reader.node_has_vacts(nk(1006)), "link under host");
    let link = doc_node(&r, 1006);
    let _ = update_data(&mut r, link, 5, |d| mark_secret(d, "x"));
    assert!(
        !r.reader.node_has_vacts(nk(1006)),
        "secret node never hints"
    );
}

#[test]
fn actions_hint_report_modes_are_word_cue_and_off() {
    let mut r = rig();
    enable(&mut r);
    let act = action(1, "Ready", VActKind::Open, delete_steps());
    let _ = set_vacts(&mut r, 1002, vacts(vec![act], Vec::new()), 2);
    // word (default)
    let fx = r.focus(1002);
    assert!(all_said(&fx).contains("has actions"), "{:?}", spoken(&fx));
    assert!(!cues(&fx).contains(&CueId::Actions));
    // cue: earcon only, no word
    Arc::make_mut(&mut r.reader.cmd.effective)
        .report
        .actions_hint = ActionsHint::Cue;
    let fx = r.focus(1004);
    let _ = fx;
    let fx = r.focus(1002);
    assert!(
        cues(&fx).contains(&CueId::Actions),
        "expected actions cue, fx={fx:?}"
    );
    assert!(!all_said(&fx).contains("has actions"), "{:?}", spoken(&fx));
    // off: neither
    Arc::make_mut(&mut r.reader.cmd.effective)
        .report
        .actions_hint = ActionsHint::Off;
    let _ = r.focus(1004);
    let fx = r.focus(1002);
    assert!(!cues(&fx).contains(&CueId::Actions), "{fx:?}");
    assert!(!all_said(&fx).contains("has actions"), "{:?}", spoken(&fx));
}

#[test]
fn destructive_warning_modes_are_full_brief_and_cue_only() {
    let mut r = rig();
    enable(&mut r);
    let act = action(1, "Delete", VActKind::Delete, delete_steps());
    let _ = set_vacts(&mut r, 1002, vacts(vec![act], Vec::new()), 2);
    navigate_to_host(&mut r);
    Arc::make_mut(&mut r.reader.cmd.effective)
        .report
        .destructive_warning = DestructiveWarning::Cue;
    let _ = r.key(CoreCmd::VactionsMenu);
    let fx = raw_key(&mut r, 0xff0d);
    assert!(cues(&fx).contains(&CueId::Confirm), "{fx:?}");
    assert!(
        spoken(&fx).is_empty(),
        "cue mode speaks no warning: {:?}",
        spoken(&fx)
    );
    // A second Enter inside the window runs the action (no spoken warning either way).
    let fx = raw_key(&mut r, 0xff0d);
    assert_eq!(web_acts(&fx).len(), 1, "{fx:?}");
}

#[test]
fn browse_cursor_step_plays_the_actions_cue_without_the_word() {
    let mut r = rig();
    enable(&mut r);
    Arc::make_mut(&mut r.reader.cmd.effective)
        .report
        .actions_hint = ActionsHint::Cue;
    let mut act = action(
        1,
        "Go",
        VActKind::Open,
        vec![VActStep::Cursor(VActTarget::Host)],
    );
    act.primary = true;
    let _ = set_vacts(&mut r, 1002, vacts(vec![act], Vec::new()), 2);
    navigate_to_host(&mut r);
    let fx = r.key(CoreCmd::VactionsPrimary);
    assert!(cues(&fx).contains(&CueId::Actions), "{fx:?}");
    assert!(!all_said(&fx).contains("has actions"), "{:?}", spoken(&fx));
    assert!(all_said(&fx).contains("welcome"), "{:?}", spoken(&fx));

    // With `off`, the same line step neither says the word nor plays the cue.
    Arc::make_mut(&mut r.reader.cmd.effective)
        .report
        .actions_hint = ActionsHint::Off;
    r.now += Duration::from_millis(350);
    let mut act = action(
        2,
        "Go again",
        VActKind::Open,
        vec![VActStep::Cursor(VActTarget::Host)],
    );
    act.primary = true;
    let _ = set_vacts(&mut r, 1002, vacts(vec![act], Vec::new()), 3);
    let fx = r.key(CoreCmd::VactionsPrimary);
    assert!(!cues(&fx).contains(&CueId::Actions), "{fx:?}");
    assert!(!all_said(&fx).contains("has actions"), "{:?}", spoken(&fx));
}

#[test]
fn await_fails_changed_when_the_document_goes_away_or_scope_changes() {
    let make = || {
        let mut act = action(
            1,
            "Wait",
            VActKind::Open,
            vec![
                VActStep::Await(gorca_model::VActAwait {
                    selector: 1,
                    within_ms: 500,
                }),
                VActStep::Focus(VActTarget::Awaited),
            ],
        );
        act.primary = true;
        vacts(vec![act], vec![selector(1, "reveal")])
    };
    // Gone notice for the plan's document.
    let mut r = rig();
    enable(&mut r);
    let _ = set_vacts(&mut r, 1002, make(), 2);
    navigate_to_host(&mut r);
    let fx = r.key(CoreCmd::VactionsPrimary);
    assert!(web_acts(&fx).is_empty());
    let fx = r
        .reader
        .handle(ReaderMsg::Doc(DocNotice::Gone { doc: DocId(1) }), r.now);
    assert!(web_acts(&fx).is_empty(), "{fx:?}");
    assert!(all_said(&fx).contains("changed"), "said {:?}", spoken(&fx));
    assert!(!r.reader.vact.run.is_active());

    // The run's scope document moved elsewhere before the await poll.
    let mut r = rig();
    enable(&mut r);
    let _ = set_vacts(&mut r, 1002, make(), 2);
    navigate_to_host(&mut r);
    let fx = r.key(CoreCmd::VactionsPrimary);
    assert!(web_acts(&fx).is_empty());
    if let Some(b) = r.reader.web.as_mut() {
        b.active = Some(DocId(2));
        b.mode = WebMode::Focus {
            doc: DocId(2),
            node: nid(1),
            cause: FocusCause::Application,
            resume: cur(1),
            scope: Scope::Document,
        };
    }
    r.now += Duration::from_millis(10);
    let fx = r.reader.handle(ReaderMsg::Timer, r.now);
    assert!(web_acts(&fx).is_empty(), "{fx:?}");
    assert!(all_said(&fx).contains("changed"), "said {:?}", spoken(&fx));
    assert!(!r.reader.vact.run.is_active());
}

// ---- PA-3 / SF-2 / SF-4: scope, host signature, action withdrawal -----------------------------

#[test]
fn await_scope_revalidates_host_rename_withdrawal_and_scope_change() {
    let make = || {
        let mut act = action(
            1,
            "Wait",
            VActKind::Open,
            vec![
                VActStep::Await(gorca_model::VActAwait {
                    selector: 1,
                    within_ms: 500,
                }),
                VActStep::Focus(VActTarget::Awaited),
            ],
        );
        act.primary = true;
        vacts(vec![act], vec![selector(1, "reveal")])
    };
    for rename in [true, false] {
        let case = if rename { "rename" } else { "withdraw" };
        let mut r2 = rig();
        enable(&mut r2);
        let _ = set_vacts(&mut r2, 1002, make(), 2);
        navigate_to_host(&mut r2);
        let fx = r2.key(CoreCmd::VactionsPrimary);
        assert!(web_acts(&fx).is_empty(), "{case}");
        let host = doc_node(&r2, 1002);
        let fx = if rename {
            patch_props(
                &mut r2,
                host,
                PropsPatch {
                    name: Some(Some(Arc::from("Renamed"))),
                    ..PropsPatch::default()
                },
                3,
            )
        } else {
            update_data(&mut r2, host, 3, |d| d.vacts = None)
        };
        assert!(web_acts(&fx).is_empty(), "{case}: {fx:?}");
        assert!(
            all_said(&fx).contains("changed"),
            "{case}: said {:?}",
            spoken(&fx)
        );
        assert!(!r2.reader.vact.run.is_active(), "{case} still active");
    }
}
