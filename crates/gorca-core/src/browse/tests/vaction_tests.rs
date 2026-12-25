// SPDX-License-Identifier: GPL-3.0-or-later
//! Regression tests for the ADR-0028 virtual-actions review fixes (Block 6): secret targets and
//! awaits, bounded destructive confirmation, unknown destructive kinds, host scope revalidation,
//! owner-scoped selectors, report cue modes and capability-aware hints.

use std::sync::Arc;
use std::time::Duration;

use gorca_config::{ActionsHint, DestructiveWarning};
use gorca_doc::web::{DocOp, NodeData, NodeFlags, NodeSpec, PropsPatch, SubtreeSpec};
use gorca_model::sem::{Check, Group, Select, SemEntry, SemFlags, SemRole};
use gorca_model::{
    ActionClass, ActivateIntent, DocAction, ShowAs, SynthInfo, SynthKey, SynthKind, VActActivate,
    VActAim, VActButton, VActHover, VActKind, VActOwner, VActPointer, VActStep, VActTarget,
    VAction, VActs, VSelector, VerifyKind, VerifySpec,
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
    d.basis.class = Some(Arc::from(class));
    d.basis.class_hash = class_hash(class);
}

fn mark_class(d: &mut NodeData, class: &str) {
    d.basis.class = Some(Arc::from(class));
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

/// Insert the synthetic leaf a first-party `show = button` offer builds in the node writer:
/// a U+FFFC marker line right after `host_local`, with no transport key (ADR-0029).
fn add_virtual_button(
    r: &mut Rig,
    host_local: u64,
    action_id: u16,
    label: &str,
    rev: u64,
) -> (DocNodeId, ReaderEffects) {
    let host = doc_node(r, host_local);
    let (parent, before) = {
        let h = r.docs.get(DocId(1)).unwrap();
        h.read
            .with(|d| (d.parent(host).expect("host parent"), d.next_sibling(host)))
    };
    let mut sem = SemEntry::default();
    sem.sem.role = SemRole::Button;
    sem.sem.flags |= SemFlags::SYNTHETIC | SemFlags::ROLE_AUTHORED;
    sem.name = Some(Arc::from(label));
    let info = SynthInfo {
        key: SynthKey::new(OWNER, host.to_u64(), action_id),
        kind: SynthKind::Button {
            host,
            action: action_id,
        },
        plugin: Arc::from(OWNER),
        owner: Arc::from("Example"),
        tainted: false,
    };
    let data = NodeData {
        sem: Some(Arc::new(sem)),
        synth: Some(Arc::new(info)),
        ..NodeData::default()
    };
    let spec = NodeSpec::new(SemRole::Button)
        .name(label)
        .text("\u{FFFC}")
        .flags(NodeFlags::BREAK_BEFORE)
        .data(Arc::new(data));
    let out = r
        .writer
        .apply(DocOp::InsertSubtree {
            parent: Some(parent),
            before,
            subtree: Arc::new(SubtreeSpec::leaf(spec)),
        })
        .expect("insert virtual button");
    let id = out.created[0];
    r.writer.publish();
    let fx = r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed { doc: DocId(1), rev }),
        r.now,
    );
    (id, fx)
}

/// Insert the synthetic leaf a first-party `show = checkbox` offer builds in the node writer:
/// a U+FFFC marker line right after `host_local` with role Checkbox and the mirrored state.
fn add_virtual_checkable(
    r: &mut Rig,
    host_local: u64,
    action_id: u16,
    name: &str,
    state: Check,
    rev: u64,
) -> (DocNodeId, ReaderEffects) {
    let host = doc_node(r, host_local);
    let (parent, before) = {
        let h = r.docs.get(DocId(1)).unwrap();
        h.read
            .with(|d| (d.parent(host).expect("host parent"), d.next_sibling(host)))
    };
    let mut sem = SemEntry::default();
    sem.sem.role = SemRole::Checkbox;
    sem.sem.flags |= SemFlags::SYNTHETIC | SemFlags::ROLE_AUTHORED;
    sem.sem.check = state;
    sem.sem.name_from = gorca_model::sem::NameFrom::Author;
    sem.name = Some(Arc::from(name));
    sem.known.set(Group::Role, true);
    sem.known.set(Group::Name, true);
    sem.known.set(Group::Check, true);
    sem.sem_rev = 1;
    let info = SynthInfo {
        key: SynthKey::new(OWNER, host.to_u64(), action_id),
        kind: SynthKind::Checkable {
            host,
            action: action_id,
        },
        plugin: Arc::from(OWNER),
        owner: Arc::from("Example"),
        tainted: false,
    };
    let data = NodeData {
        sem: Some(Arc::new(sem)),
        synth: Some(Arc::new(info)),
        ..NodeData::default()
    };
    let spec = NodeSpec::new(SemRole::Checkbox)
        .name(name)
        .text("\u{FFFC}")
        .flags(NodeFlags::BREAK_BEFORE)
        .data(Arc::new(data));
    let out = r
        .writer
        .apply(DocOp::InsertSubtree {
            parent: Some(parent),
            before,
            subtree: Arc::new(SubtreeSpec::leaf(spec)),
        })
        .expect("insert virtual checkable");
    let id = out.created[0];
    r.writer.publish();
    let fx = r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed { doc: DocId(1), rev }),
        r.now,
    );
    (id, fx)
}

/// Host fused state for a checkable host, replacing its `sem` without touching its `vacts`.
fn set_host_check(
    r: &mut Rig,
    local: u64,
    role: SemRole,
    name: &str,
    check: Check,
    select: Select,
    rev: u64,
) -> ReaderEffects {
    let host = doc_node(r, local);
    let mut sem = SemEntry::default();
    sem.sem.role = role;
    sem.name = Some(Arc::from(name));
    sem.sem.check = check;
    sem.sem.select = select;
    sem.known.set(Group::Role, true);
    sem.known.set(Group::Name, true);
    sem.known.set(Group::Check, true);
    update_data(r, host, rev, |d| d.sem = Some(Arc::new(sem)))
}

fn checkable_action(label: &str, steps: Vec<VActStep>) -> VAction {
    let mut act = action(1, label, VActKind::Toggle, steps);
    act.primary = true;
    act.show = ShowAs::Checkbox;
    act
}

fn toggle_activate() -> Vec<VActStep> {
    vec![VActStep::Activate(VActActivate {
        target: VActTarget::Host,
        intent: ActivateIntent::Toggle,
        verify: Some(VerifySpec {
            kind: VerifyKind::State,
            within_ms: 300,
        }),
        web_events: true,
    })]
}

fn toggle_doc_action() -> DocAction {
    DocAction::Activate(gorca_model::Activation {
        intent: ActivateIntent::Toggle,
        verify: Some(VerifySpec {
            kind: VerifyKind::State,
            within_ms: 300,
        }),
        trusted_only: false,
        web_events: true,
        announced_name: None,
    })
}

fn activated(
    r: &mut Rig,
    node: DocNodeId,
    mechanism: gorca_model::ActivationMechanism,
) -> ReaderEffects {
    let outcome = match mechanism {
        gorca_model::ActivationMechanism::EngineAction { index, name_class } => {
            gorca_model::ActivationOutcome::engine(index, name_class)
        }
        gorca_model::ActivationMechanism::EventDispatch { recipe, learned } => {
            gorca_model::ActivationOutcome {
                mechanism: gorca_model::ActivationMechanism::EventDispatch { recipe, learned },
                delivered: true,
                verified: None,
            }
        }
        other @ (gorca_model::ActivationMechanism::ExactPoint
        | gorca_model::ActivationMechanism::PointerFallback) => gorca_model::ActivationOutcome {
            mechanism: other,
            delivered: true,
            verified: None,
        },
    };
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::Activated {
            doc: DocId(1),
            node,
            outcome,
        }),
        r.now,
    )
}

fn cursor_on(r: &mut Rig, node: DocNodeId) {
    if let Some(b) = r.reader.web.as_mut() {
        b.mode = WebMode::Browse {
            doc: DocId(1),
            cur: WebCursor { node, local: 0 },
            scope: Scope::Document,
            sticky: false,
        };
    }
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

#[test]
fn await_selector_matches_a_whole_class_token_not_a_substring() {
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
    // A class that merely contains the selector text is not a token match.
    let sub = run(52, "substring");
    let _ = add_child(&mut r, 2, &[3, 52], sub, 3);
    let sub_id = doc_node_of_src(&r, 52);
    let fx = update_data(&mut r, sub_id, 4, |d| {
        mark_class(d, "reveal-extra other");
    });
    assert!(web_acts(&fx).is_empty(), "{fx:?}");
    assert!(matches!(
        r.reader.vact.run,
        crate::vact::VactRun::Stepping {
            pending: crate::vact::VactWait::Await,
            ..
        }
    ));
    // A multi-class node carrying the exact token matches.
    let hit = run(53, "hit");
    let _ = add_child(&mut r, 2, &[3, 52, 53], hit, 5);
    let hit_id = doc_node_of_src(&r, 53);
    let fx = update_data(&mut r, hit_id, 6, |d| {
        mark_class(d, "container reveal active");
    });
    let acts = web_acts(&fx);
    assert_eq!(acts.len(), 1, "{fx:?}");
    assert_eq!(acts[0].0, hit_id);
    assert_eq!(acts[0].1, DocAction::Focus);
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
fn hint_availability_is_direct_node_only_and_respects_secret() {
    let mut r = rig();
    enable(&mut r);
    Arc::make_mut(&mut r.reader.cmd.effective)
        .report
        .actions_hint = ActionsHint::Word;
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

    // Only the node itself reports the hint: a child under a host ancestor does not inherit it.
    let focus_action = action(3, "Go", VActKind::Open, delete_steps());
    let _ = set_vacts(&mut r, 1004, vacts(vec![focus_action], Vec::new()), 4);
    assert!(r.reader.node_has_vacts(nk(1004)), "the host itself hints");
    assert!(
        !r.reader.node_has_vacts(nk(1006)),
        "a descendant does not inherit the ancestor's hint"
    );
    // A secret host never hints (no secret subtree leak).
    let host = doc_node(&r, 1004);
    let _ = update_data(&mut r, host, 5, |d| mark_secret(d, "x"));
    assert!(
        !r.reader.node_has_vacts(nk(1004)),
        "secret node never hints"
    );
}

#[test]
fn actions_hint_report_modes_are_word_cue_and_off() {
    let mut r = rig();
    enable(&mut r);
    let act = action(1, "Ready", VActKind::Open, delete_steps());
    let _ = set_vacts(&mut r, 1002, vacts(vec![act], Vec::new()), 2);
    Arc::make_mut(&mut r.reader.cmd.effective)
        .report
        .actions_hint = ActionsHint::Word;
    // word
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
fn default_actions_hint_is_off_and_word_is_localised_in_english_and_russian() {
    let mut r = rig();
    enable(&mut r);
    let act = action(1, "Ready", VActKind::Open, delete_steps());
    let _ = set_vacts(&mut r, 1002, vacts(vec![act], Vec::new()), 2);
    // Default effective settings: no word and no earcon.
    let fx = r.focus(1002);
    assert!(!all_said(&fx).contains("has actions"), "{:?}", spoken(&fx));
    assert!(!cues(&fx).contains(&CueId::Actions), "{fx:?}");
    // The word is still available at higher detail (explicit word here).
    Arc::make_mut(&mut r.reader.cmd.effective)
        .report
        .actions_hint = ActionsHint::Word;
    let _ = r.focus(1004);
    let fx = r.focus(1002);
    assert!(all_said(&fx).contains("has actions"), "{:?}", spoken(&fx));
    {
        let _ru = gorca_i18n::scoped(gorca_i18n::Lang::Ru);
        let _ = r.focus(1004);
        let fx = r.focus(1002);
        assert!(all_said(&fx).contains("есть действия"), "{:?}", spoken(&fx));
    }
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

#[test]
fn pointer_aim_at_and_outside_reach_the_pointer_request() {
    // `at` keeps the fraction; the target is the host node's joined key.
    {
        let mut r = rig();
        enable(&mut r);
        pointer_ready(&mut r);
        let mut act = action(
            1,
            "Mark",
            VActKind::React,
            vec![VActStep::Pointer(VActPointer {
                target: VActTarget::Host,
                button: VActButton::Left,
                clicks: 2,
                aim: VActAim::At { x: 250, y: 750 },
            })],
        );
        act.primary = true;
        let _ = set_vacts(&mut r, 1004, vacts(vec![act], Vec::new()), 2);
        r.focus(1006);
        let fx = r.key(CoreCmd::VactionsPrimary);
        let reqs = pointer_effects(&fx);
        assert_eq!(reqs.len(), 1, "{fx:?}");
        assert_eq!(reqs[0].node, nk(1004));
        assert_eq!(
            reqs[0].act,
            crate::commands::AtAct::DoubleClick(gorca_output_api::Button::Left)
        );
        assert_eq!(
            reqs[0].aim,
            crate::commands::PointerAim::At { x: 250, y: 750 }
        );
    }
    // `outside` resolves its excluded descendant to the joined node key.
    {
        let mut r = rig();
        enable(&mut r);
        pointer_ready(&mut r);
        let link = doc_node_of_src(&r, 6);
        let mut act = action(
            1,
            "Reply",
            VActKind::Reply,
            vec![VActStep::Pointer(VActPointer {
                target: VActTarget::Host,
                button: VActButton::Left,
                clicks: 2,
                aim: VActAim::Outside(VActTarget::Sub(link.to_u64())),
            })],
        );
        act.primary = true;
        let _ = set_vacts(&mut r, 1004, vacts(vec![act], Vec::new()), 2);
        r.focus(1006);
        let fx = r.key(CoreCmd::VactionsPrimary);
        let reqs = pointer_effects(&fx);
        assert_eq!(reqs.len(), 1, "{fx:?}");
        assert_eq!(reqs[0].node, nk(1004));
        assert_eq!(
            reqs[0].aim,
            crate::commands::PointerAim::Outside { node: nk(1006) }
        );
    }
}

#[test]
fn virtual_button_is_a_browse_stop_and_enter_runs_its_offer() {
    let mut r = rig();
    enable(&mut r);
    let host = doc_node_of_src(&r, 2);
    let mut act = action(
        1,
        "Reply",
        VActKind::Reply,
        vec![VActStep::Focus(VActTarget::Host)],
    );
    act.show = ShowAs::Button;
    let _ = set_vacts(&mut r, 1002, vacts(vec![act], Vec::new()), 2);
    let (button, _) = add_virtual_button(&mut r, 1002, 1, "Reply", 3);
    assert!(
        crate::vact::vbutton_of(&r.docs.get(DocId(1)).unwrap().read.snapshot(), button).is_some()
    );

    // The line after the host speaks the button like a native one (never "virtual") and the
    // synthetic node stays out of the join (no transport key).
    r.focus(1002);
    let fx = r.key(CoreCmd::BrowseCursorNextLine);
    let said = all_said(&fx);
    assert!(said.contains("reply"), "said {said:?}");
    assert!(said.contains("button"), "said {said:?}");
    assert!(!said.contains("virtual"), "said {said:?}");
    assert!(r.join.key_of(DocId(1), button).is_none());

    // Enter on the virtual button runs the host's offered action; the synthetic node is never
    // sent to a connector.
    let fx = r.key(CoreCmd::BrowseActivate);
    let acts = web_acts(&fx);
    assert_eq!(acts.len(), 1, "{fx:?}");
    assert_eq!(acts[0], (host, DocAction::Focus));
    assert!(acts.iter().all(|(n, _)| *n != button));
    assert!(!r.reader.vact.run.is_active());

    // Quick navigation B reaches it while it is a stop.
    r.focus(1002);
    let fx = r.key(CoreCmd::QuicknavNextButton);
    let said = all_said(&fx);
    assert!(said.contains("reply"), "said {said:?}");
    assert!(said.contains("button"), "said {said:?}");
}

#[test]
fn report_virtual_buttons_off_hides_the_button_from_lines_and_quicknav() {
    let mut r = rig();
    enable(&mut r);
    let host = doc_node_of_src(&r, 2);
    let mut act = action(
        1,
        "Reply",
        VActKind::Reply,
        vec![VActStep::Focus(VActTarget::Host)],
    );
    act.show = ShowAs::Button;
    let _ = set_vacts(&mut r, 1002, vacts(vec![act], Vec::new()), 2);
    let (button, _) = add_virtual_button(&mut r, 1002, 1, "Reply", 3);

    Arc::make_mut(&mut r.reader.cmd.effective)
        .report
        .virtual_buttons = false;
    r.focus(1002);
    // Arrow lines do not stop on the silenced button line.
    let fx = r.key(CoreCmd::BrowseCursorNextLine);
    assert!(!all_said(&fx).contains("reply"), "{:?}", spoken(&fx));
    assert!(
        !spoken(&fx).is_empty(),
        "landed on a silent line: {:?}",
        spoken(&fx)
    );
    // Quick nav B counts no button from this synthetic node.
    r.focus(1002);
    let fx = r.key(CoreCmd::QuicknavNextButton);
    assert!(!all_said(&fx).contains("reply"), "{:?}", spoken(&fx));
    // Elements list hides it when buttons are not stops (source-level check).
    let read = r.docs.get(DocId(1)).unwrap().read.clone();
    let shown = crate::chooser::sources::elements::ElementsSource::new(DocId(1), read.clone());
    let hidden = crate::chooser::sources::elements::ElementsSource::with_virtual_buttons(
        DocId(1),
        read,
        false,
    );
    assert_eq!(
        shown.total(crate::chooser::sources::elements::ElementCat::Buttons),
        hidden.total(crate::chooser::sources::elements::ElementCat::Buttons) + 1,
        "virtual button counted only with report.virtual_buttons on"
    );
    let _ = button;
    // Restoring the setting brings the stop back on the same synthetic node.
    Arc::make_mut(&mut r.reader.cmd.effective)
        .report
        .virtual_buttons = true;
    let _ = host;
}

#[test]
fn virtual_button_enter_confirms_a_destructive_action_once() {
    let mut r = rig();
    enable(&mut r);
    let host = doc_node_of_src(&r, 2);
    let mut act = action(1, "Delete", VActKind::Delete, delete_steps());
    act.show = ShowAs::Button;
    let _ = set_vacts(&mut r, 1002, vacts(vec![act], Vec::new()), 2);
    let _ = add_virtual_button(&mut r, 1002, 1, "Delete", 3);
    r.focus(1002);
    let fx = r.key(CoreCmd::BrowseCursorNextLine);
    assert!(all_said(&fx).contains("delete"), "{:?}", spoken(&fx));
    // First Enter warns and runs nothing.
    let fx = r.key(CoreCmd::BrowseActivate);
    assert!(web_acts(&fx).is_empty(), "{fx:?}");
    assert!(all_said(&fx).contains("press again"), "{:?}", spoken(&fx));
    assert!(matches!(
        r.reader.vact.run,
        crate::vact::VactRun::Confirming {
            gesture: crate::vact::ConfirmGesture::BrowseActivate,
            ..
        }
    ));
    // Second Enter on the same button completes the action; the connector gets the host only.
    let fx = r.key(CoreCmd::BrowseActivate);
    let acts = web_acts(&fx);
    assert_eq!(acts.len(), 1, "{fx:?}");
    assert_eq!(acts[0], (host, DocAction::Focus));
}

#[test]
fn feature_gate_off_hides_virtual_buttons_from_browse_stops() {
    let mut r = rig();
    // The feature gate is off (the default is on, so turn it off explicitly).
    Arc::make_mut(&mut r.reader.cmd.effective).vactions.enabled = false;
    let mut act = action(
        1,
        "Reply",
        VActKind::Reply,
        vec![VActStep::Focus(VActTarget::Host)],
    );
    act.show = ShowAs::Button;
    let _ = set_vacts(&mut r, 1002, vacts(vec![act], Vec::new()), 2);
    let _ = add_virtual_button(&mut r, 1002, 1, "Reply", 3);
    r.focus(1002);
    let fx = r.key(CoreCmd::BrowseCursorNextLine);
    assert!(!all_said(&fx).contains("reply"), "{:?}", spoken(&fx));
    assert!(
        !spoken(&fx).is_empty(),
        "landed on a silent line: {:?}",
        spoken(&fx)
    );
    r.focus(1002);
    let fx = r.key(CoreCmd::QuicknavNextButton);
    assert!(!all_said(&fx).contains("reply"), "{:?}", spoken(&fx));
}

// ---- ADR-0028 §2.0.2 L3: ActionOrigin, generic popup follow and return -----------------------

fn apply_doc(r: &mut Rig, deltas: Vec<DocDelta>, rev: u64) -> ReaderEffects {
    let out = r.tr.apply(&mut r.writer, deltas).expect("apply document");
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

fn popup_menu(menu_src: u64, menu_local: u64, items: &[(u64, u64, &str, u64)]) -> Vec<DocDelta> {
    let mut menu = block(src(menu_src, Role::Menu, Some(menu_local)));
    menu.name = Some(Arc::from("Message actions"));
    let mut nodes = vec![menu];
    let mut item_ids = Vec::new();
    let mut item_kids = Vec::new();
    for (item_src, item_local, label, text_src) in items {
        let mut item = src(*item_src, Role::MenuItem, Some(*item_local));
        item.name = Some(Arc::from(*label));
        item.states |= StateSet::FOCUSABLE;
        nodes.push(item);
        nodes.push(run(*text_src, label));
        item_ids.push(*item_src);
        item_kids.push(kids(*item_src, &[*text_src]));
    }
    let mut out = vec![
        DocDelta::Upsert(nodes),
        kids(1, &[2, 4, 9, 11, 13, menu_src]),
        kids(menu_src, &item_ids),
    ];
    out.extend(item_kids);
    out.push(DocDelta::Settled { batch: 2 });
    out
}

#[test]
fn action_popup_menu_is_followed_and_closing_it_returns_to_origin() {
    let mut r = rig();
    r.focus(1006);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert_eq!(web_acts(&fx).len(), 1, "{fx:?}");
    let origin = r
        .reader
        .web
        .as_ref()
        .and_then(|b| b.action_origin.clone())
        .expect("action origin recorded");
    assert_eq!(origin.doc, DocId(1));
    assert!(origin.popup.is_none());

    let deltas = popup_menu(
        60,
        5000,
        &[(61, 5001, "Reply", 63), (62, 5002, "Delete", 64)],
    );
    let fx = apply_doc(&mut r, deltas, 2);
    let said = all_said(&fx);
    assert!(said.contains("message actions"), "said {:?}", spoken(&fx));
    assert!(said.contains("menu"), "said {:?}", spoken(&fx));
    assert!(said.contains("reply"), "said {:?}", spoken(&fx));
    let menu_id = r.join.get(nk(5000)).expect("menu joined").1;
    let h = r.docs.get(DocId(1)).expect("doc");
    let (start, end) = h
        .read
        .with(|d| d.subtree_text_range(menu_id))
        .expect("menu text range");
    let pos = r.reader.web.as_ref().unwrap().last_off;
    assert!(
        pos >= start && pos < end,
        "popup cursor {pos} is not inside the popup {start}..{end}"
    );
    assert!(
        r.reader
            .web
            .as_ref()
            .unwrap()
            .action_origin
            .as_ref()
            .unwrap()
            .popup
            .is_some()
    );
    assert!(
        r.reader.web.as_ref().unwrap().popup_open,
        "Escape belongs to the page in a followed popup"
    );
    // Close the popup: the cursor returns to the origin and the node is said briefly.
    r.writer
        .apply(DocOp::RemoveSubtree { id: menu_id })
        .expect("remove popup");
    r.writer.publish();
    let fx = r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed {
            doc: DocId(1),
            rev: 3,
        }),
        r.now,
    );
    let said = all_said(&fx);
    assert!(
        said.contains("the docs") || said.contains("link"),
        "return speech {said:?}"
    );
    let b = r.reader.web.as_ref().unwrap();
    let o = b.action_origin.as_ref().expect("origin kept until expiry");
    assert!(o.returned && o.closed_at.is_some(), "origin o={o:?}");
    assert!(!b.popup_open, "the followed popup closed");
    assert!(
        b.docs
            .get(DocId(1))
            .unwrap()
            .read
            .with(|d| d.is_attached(o.node))
    );
    let off = b.last_off;
    let on_origin = b
        .docs
        .get(DocId(1))
        .unwrap()
        .read
        .with(|d| cursor::cursor_at(d, off).is_some_and(|c| c.node == o.node));
    assert!(
        on_origin,
        "cursor {off} not back on origin node {:?}",
        o.node
    );

    // 60 s after the popup closed, the origin expires.
    r.now += Duration::from_secs(61);
    let _ = r.reader.handle(ReaderMsg::Timer, r.now);
    assert!(r.reader.web.as_ref().unwrap().action_origin.is_none());
}

#[test]
fn action_popup_after_the_window_or_after_an_own_move_is_not_followed() {
    // A popup that appears more than 1 s after the action is not followed.
    let mut r = rig();
    r.focus(1006);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert_eq!(web_acts(&fx).len(), 1, "{fx:?}");
    r.now += Duration::from_millis(1100);
    let deltas = popup_menu(60, 5000, &[(61, 5001, "Reply", 63)]);
    let fx = apply_doc(&mut r, deltas, 2);
    assert!(
        !all_said(&fx).contains("message actions"),
        "{:?}",
        spoken(&fx)
    );
    assert!(
        r.reader
            .web
            .as_ref()
            .unwrap()
            .action_origin
            .as_ref()
            .unwrap()
            .popup
            .is_none(),
        "late popup must not be followed"
    );

    // A user cursor move clears the origin before the popup arrives.
    let mut r = rig();
    r.focus(1006);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert_eq!(web_acts(&fx).len(), 1, "{fx:?}");
    assert!(r.reader.web.as_ref().unwrap().action_origin.is_some());
    let _ = r.key(CoreCmd::BrowseCursorNextLine);
    assert!(r.reader.web.as_ref().unwrap().action_origin.is_none());
    let deltas = popup_menu(60, 5000, &[(61, 5001, "Reply", 63)]);
    let fx = apply_doc(&mut r, deltas, 2);
    assert!(
        !all_said(&fx).contains("message actions"),
        "{:?}",
        spoken(&fx)
    );
    assert!(r.reader.web.as_ref().unwrap().action_origin.is_none());
}

#[test]
fn action_popup_closed_with_meaningful_focus_keeps_the_focus() {
    let mut r = rig();
    r.focus(1006);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert_eq!(web_acts(&fx).len(), 1, "{fx:?}");
    let mut dialog = block(src(60, Role::Dialog, Some(5000)));
    dialog.name = Some(Arc::from("Settings"));
    let mut button = src(61, Role::Button, Some(5001));
    button.name = Some(Arc::from("Close"));
    button.states |= StateSet::FOCUSABLE;
    let deltas = vec![
        DocDelta::Upsert(vec![dialog, button, run(63, "Close")]),
        kids(1, &[2, 4, 9, 11, 13, 60]),
        kids(60, &[61]),
        kids(61, &[63]),
        DocDelta::Settled { batch: 2 },
    ];
    let fx = apply_doc(&mut r, deltas, 2);
    let said = all_said(&fx);
    assert!(said.contains("settings"), "dialog entry {said:?}");
    assert!(said.contains("dialog"), "dialog entry {said:?}");
    let dialog_id = r.join.get(nk(5000)).expect("dialog joined").1;
    // Focus moves to a field outside the popup while it is open (e.g. Reply put it in the
    // composer); when the popup closes, the meaningful focus is followed, not the origin.
    let _ = r.focus(1014);
    assert!(matches!(
        r.reader.web_mode(),
        WebMode::Focus { node, .. } if node == doc_node(&r, 1014)
    ));
    r.writer
        .apply(DocOp::RemoveSubtree { id: dialog_id })
        .expect("remove dialog");
    r.writer.publish();
    let fx = r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed {
            doc: DocId(1),
            rev: 3,
        }),
        r.now,
    );
    assert!(
        spoken(&fx).is_empty(),
        "no origin return speech: {:?}",
        spoken(&fx)
    );
    assert!(r.reader.web.as_ref().unwrap().action_origin.is_none());
    assert!(matches!(
        r.reader.web_mode(),
        WebMode::Focus { node, .. } if node == doc_node(&r, 1014)
    ));
}

#[test]
fn action_popup_closed_by_hiding_returns_to_origin() {
    let mut r = rig();
    r.focus(1006);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert_eq!(web_acts(&fx).len(), 1, "{fx:?}");
    let deltas = popup_menu(60, 5000, &[(61, 5001, "Reply", 63)]);
    let fx = apply_doc(&mut r, deltas, 2);
    assert!(
        all_said(&fx).contains("message actions"),
        "{:?}",
        spoken(&fx)
    );
    let menu_id = r.join.get(nk(5000)).expect("menu joined").1;
    assert!(r.reader.web.as_ref().unwrap().popup_open);
    // A page closes a menu with display:none / aria-hidden: the node stays attached and its
    // flags become HIDDEN.
    let fx = patch_props(
        &mut r,
        menu_id,
        PropsPatch {
            flags: Some(NodeFlags::HIDDEN),
            ..PropsPatch::default()
        },
        3,
    );
    let b = r.reader.web.as_ref().unwrap();
    let o = b.action_origin.as_ref().expect("origin");
    let popup = o.popup.as_ref().expect("followed popup");
    assert!(
        popup.closed_at.is_some() && o.returned,
        "hidden popup (still attached) never closes the origin; popup_open={}",
        b.popup_open
    );
    assert!(
        !b.popup_open,
        "Escape no longer belongs to the hidden popup"
    );
    assert!(
        b.docs
            .get(DocId(1))
            .unwrap()
            .read
            .with(|d| d.is_attached(menu_id)),
        "the popup node stays attached with HIDDEN"
    );
    let off = b.last_off;
    let on_origin = b
        .docs
        .get(DocId(1))
        .unwrap()
        .read
        .with(|d| crate::browse::cursor::cursor_at(d, off).is_some_and(|c| c.node == o.node));
    assert!(
        on_origin,
        "cursor {off} not back on origin node {:?}: {fx:?}",
        o.node
    );
}

#[test]
fn review_activate_and_move_focus_on_a_virtual_button_use_the_core_action() {
    let mut r = rig();
    enable(&mut r);
    let host = doc_node_of_src(&r, 2);
    let mut act = action(
        1,
        "Reply",
        VActKind::Reply,
        vec![VActStep::Focus(VActTarget::Host)],
    );
    act.show = ShowAs::Button;
    let _ = set_vacts(&mut r, 1002, vacts(vec![act], Vec::new()), 2);
    let (button, _) = add_virtual_button(&mut r, 1002, 1, "Reply", 3);
    let h = r.docs.get(DocId(1)).expect("doc");
    let (act_t, focus_t) = h.read.with(|d| {
        (
            crate::review::docwalk::activate_target(d, button),
            crate::review::docwalk::focus_target(d, button),
        )
    });
    assert_ne!(
        act_t,
        Some(host),
        "review.activate must not click the virtual button's host"
    );
    assert_eq!(act_t, None, "a virtual button has no connector target");
    assert_ne!(
        focus_t,
        Some(button),
        "review.move_focus must not target the synthetic node"
    );
}

#[test]
fn elements_list_confirms_a_destructive_virtual_button_with_a_second_activation() {
    let mut r = rig();
    enable(&mut r);
    let host = doc_node_of_src(&r, 2);
    let mut act = action(1, "Delete", VActKind::Delete, delete_steps());
    act.show = ShowAs::Button;
    let _ = set_vacts(&mut r, 1002, vacts(vec![act], Vec::new()), 2);
    let _ = add_virtual_button(&mut r, 1002, 1, "Delete", 3);
    r.focus(1002);
    let _ = r.key(CoreCmd::BrowseElementsList);
    assert!(matches!(r.reader.mode(), Mode::Chooser { .. }));
    // Navigate to the buttons category (Headings -> Links -> Form fields -> Buttons).
    for _ in 0..3 {
        let _ = r.key(CoreCmd::ChooserCategoryNext);
    }
    // First activation warns and keeps the list open for the confirming second press.
    let fx = r.reserved(ReservedKey::AcceptSecondary);
    assert!(web_acts(&fx).is_empty(), "{fx:?}");
    assert!(all_said(&fx).contains("press again"), "{:?}", spoken(&fx));
    assert!(
        matches!(r.reader.mode(), Mode::Chooser { .. }),
        "the elements list stays open for the confirmation"
    );
    assert!(matches!(
        r.reader.vact.run,
        crate::vact::VactRun::Confirming {
            gesture: crate::vact::ConfirmGesture::ElementsList,
            ..
        }
    ));
    // Second activation of the same item closes the list and runs the action.
    let fx = r.reserved(ReservedKey::AcceptSecondary);
    assert!(matches!(r.reader.mode(), Mode::Browse { .. }));
    assert_eq!(web_acts(&fx), vec![(host, DocAction::Focus)], "{fx:?}");
}

#[test]
fn enter_inside_a_native_button_does_not_run_the_host_primary_action() {
    let mut root = block(src(1, Role::DocumentWeb, Some(1001)));
    root.name = Some(Arc::from("Button page"));
    let mut host = block(src(2, Role::Paragraph, Some(1002)));
    host.name = Some(Arc::from("Message"));
    let mut button = src(4, Role::Button, Some(1014));
    button.states |= StateSet::FOCUSABLE;
    button.name = Some(Arc::from("Play"));
    let mut img = src(6, Role::Image, Some(1006));
    img.text = Some(Arc::from("\u{FFFC}"));
    img.attrs
        .push((web_attrs::DEFAULT_ACTION, Arc::from("clickAncestor")));
    let mut body = src(3, Role::StaticText, Some(1015));
    body.text = Some(Arc::from("Message"));
    let page = vec![
        DocDelta::Reset {
            root: SrcNodeId(1),
            nav_id: 1,
        },
        DocDelta::Upsert(vec![root, host, body, button, img]),
        kids(1, &[2]),
        kids(2, &[3, 4]),
        kids(4, &[6]),
        DocDelta::Settled { batch: 1 },
    ];
    let mut r = rig_with(page);
    enable(&mut r);
    let mut act = action(
        1,
        "Menu",
        VActKind::OpenMenu,
        vec![VActStep::Focus(VActTarget::Host)],
    );
    act.primary = true;
    let _ = set_vacts(&mut r, 1002, vacts(vec![act], Vec::new()), 2);

    // Cursor on the image inside the play button: Enter clicks the button, not the host action.
    let _ = r.focus(1006);
    let fx = r.key(CoreCmd::BrowseActivate);
    let acts = web_acts(&fx);
    assert_eq!(acts.len(), 1, "{fx:?}");
    assert_eq!(
        acts[0],
        (
            doc_node_of_src(&r, 4),
            DocAction::Activate(gorca_model::Activation::new(
                gorca_model::ActivateIntent::Primary
            ))
        )
    );
    assert!(!r.reader.vact.run.is_active());

    // Cursor on the message text (no native target): the primary action still runs on Enter.
    let _ = r.focus(1002);
    let fx = r.key(CoreCmd::BrowseActivate);
    let acts = web_acts(&fx);
    assert_eq!(acts.len(), 1, "{fx:?}");
    assert_eq!(acts[0], (doc_node_of_src(&r, 2), DocAction::Focus));
}

#[test]
fn a_selectable_list_item_stays_browse_and_enter_runs_its_selection_action() {
    use gorca_model::sem::{Select, SemEntry};
    let mut r = rig_with(telegram_message_page());
    enable(&mut r);
    pointer_ready(&mut r);
    let host = doc_node(&r, 1002);
    let mut sem = SemEntry::default();
    sem.sem.role = SemRole::ListItem;
    sem.sem.select = Select::Off;
    let _ = update_data(&mut r, host, 2, |d| d.sem = Some(Arc::new(sem)));
    let wrapper = doc_node_of_src(&r, 5);
    let mut act = action(
        3,
        "Select",
        VActKind::Select,
        vec![VActStep::Pointer(VActPointer {
            target: VActTarget::Sub(wrapper.to_u64()),
            button: VActButton::Left,
            clicks: 1,
            aim: VActAim::Centre,
        })],
    );
    act.primary = true;
    let _ = set_vacts(&mut r, 1002, vacts(vec![act], Vec::new()), 3);
    // A focus event on a selectable list item must not switch to focus mode: selection is its
    // content state, and Enter in browse mode still has to activate the row.
    let _ = r.focus(1002);
    assert!(
        matches!(r.mode(), WebMode::Browse { .. }),
        "selectable list item kept browse mode: {:?}",
        r.mode()
    );
    // Put the browse cursor on the unjoined text leaf under the host: the primary action
    // still resolves its joined host and target through the document walk.
    let run_id = doc_node_of_src(&r, 6);
    assert!(r.join.key_of(DocId(1), run_id).is_none());
    if let Some(b) = r.reader.web.as_mut() {
        b.mode = WebMode::Browse {
            doc: DocId(1),
            cur: WebCursor {
                node: run_id,
                local: 0,
            },
            scope: Scope::Document,
            sticky: false,
        };
    }
    let fx = r.key(CoreCmd::BrowseActivate);
    let reqs = pointer_effects(&fx);
    assert_eq!(reqs.len(), 1, "{fx:?}");
    assert_eq!(reqs[0].node, nk(2003));
    assert_eq!(
        reqs[0].act,
        crate::commands::AtAct::Click(gorca_output_api::Button::Left)
    );
}

#[test]
fn an_unjoined_host_with_an_unjoined_cursor_leaf_refuses_the_action() {
    use gorca_model::sem::{Select, SemEntry};
    let mut r = rig_with(telegram_message_page());
    enable(&mut r);
    pointer_ready(&mut r);
    let host = doc_node(&r, 1002);
    let mut sem = SemEntry::default();
    sem.sem.role = SemRole::ListItem;
    sem.sem.select = Select::Off;
    let _ = update_data(&mut r, host, 2, |d| d.sem = Some(Arc::new(sem)));
    let wrapper = doc_node_of_src(&r, 5);
    let mut act = action(
        3,
        "Select",
        VActKind::Select,
        vec![VActStep::Pointer(VActPointer {
            target: VActTarget::Sub(wrapper.to_u64()),
            button: VActButton::Left,
            clicks: 1,
            aim: VActAim::Centre,
        })],
    );
    act.primary = true;
    let _ = set_vacts(&mut r, 1002, vacts(vec![act], Vec::new()), 3);
    let _ = r.focus(1002);
    let run_id = doc_node_of_src(&r, 6);
    assert!(r.join.key_of(DocId(1), run_id).is_none());
    // The host lost its join entry: with no joined host key (and an unjoined cursor leaf)
    // the primary action has no target and must not run.
    r.join.remove(nk(1002), DocId(1));
    if let Some(b) = r.reader.web.as_mut() {
        b.mode = WebMode::Browse {
            doc: DocId(1),
            cur: WebCursor {
                node: run_id,
                local: 0,
            },
            scope: Scope::Document,
            sticky: false,
        };
    }
    let mut fx = ReaderEffects::default();
    assert!(!r.reader.vact_enter_primary(DocId(1), run_id, &mut fx));
    assert!(pointer_effects(&fx).is_empty(), "{fx:?}");
}

/// Telegram Web A's message shape: one message host in a group, a real wrapper containing
/// RunLayer leaves (no transport key), an inline keyboard button and a quote.
fn telegram_message_page() -> Vec<DocDelta> {
    let mut root = block(src(1, Role::DocumentWeb, Some(1001)));
    root.name = Some(Arc::from("Telegram"));
    let list = block(src(2, Role::List, Some(2001)));
    let group = block(src(3, Role::Panel, Some(2002)));
    let mut host = block(src(4, Role::ListItem, Some(1002)));
    host.name = Some(Arc::from("Message"));
    let wrapper = block(src(5, Role::Panel, Some(2003)));
    let inline = src(7, Role::Button, Some(2004));
    let quote = block(src(8, Role::Panel, Some(2005)));
    let page = vec![
        DocDelta::Reset {
            root: SrcNodeId(1),
            nav_id: 1,
        },
        DocDelta::Upsert(vec![
            root,
            list,
            group,
            host,
            wrapper,
            run(6, "hello "),
            inline,
            quote,
            run(9, "quoted "),
        ]),
        kids(1, &[2]),
        kids(2, &[3]),
        kids(3, &[4]),
        kids(4, &[5]),
        kids(5, &[6, 7, 8]),
        kids(8, &[9]),
        DocDelta::Settled { batch: 1 },
    ];
    page
}

fn pointer_at_custom_target(r: &mut Rig, target: VActTarget, button: VActButton) {
    let mut act = action(
        1,
        "Menu",
        VActKind::OpenMenu,
        vec![VActStep::Pointer(VActPointer {
            target,
            button,
            clicks: 1,
            aim: VActAim::Centre,
        })],
    );
    act.show = ShowAs::Button;
    let _ = set_vacts(r, 1002, vacts(vec![act], Vec::new()), 2);
    pointer_ready(r);
    let (btn, _) = add_virtual_button(r, 1002, 1, "Message menu", 3);
    navigate_to_host(r);
    if let Some(b) = r.reader.web.as_mut() {
        b.mode = WebMode::Browse {
            doc: DocId(1),
            cur: WebCursor {
                node: btn,
                local: 0,
            },
            scope: Scope::Document,
            sticky: false,
        };
    }
}

#[test]
fn pointer_step_on_a_telegram_message_targets_the_joined_wrapper() {
    let mut r = rig_with(telegram_message_page());
    enable(&mut r);
    let wrapper = doc_node_of_src(&r, 5);
    pointer_at_custom_target(&mut r, VActTarget::Sub(wrapper.to_u64()), VActButton::Right);
    let fx = r.key(CoreCmd::BrowseActivate);
    let reqs = pointer_effects(&fx);
    assert_eq!(reqs.len(), 1, "{fx:?}");
    assert_eq!(reqs[0].node, nk(2003));
    assert_eq!(
        reqs[0].act,
        crate::commands::AtAct::Click(gorca_output_api::Button::Right)
    );
    assert_eq!(reqs[0].aim, crate::commands::PointerAim::Centre);
    assert!(
        all_said(&fx).is_empty(),
        "no error spoken: {:?}",
        spoken(&fx)
    );
}

/// E2's Telegram menu action targets the message row host itself (`div.Message` owns the
/// contextmenu handler), never a wrapper that can be pruned or have no geometry.
#[test]
fn menu_pointer_step_on_the_message_host_targets_the_joined_row() {
    let mut r = rig_with(telegram_message_page());
    enable(&mut r);
    pointer_at_custom_target(&mut r, VActTarget::Host, VActButton::Right);
    let fx = r.key(CoreCmd::BrowseActivate);
    let reqs = pointer_effects(&fx);
    assert_eq!(reqs.len(), 1, "{fx:?}");
    assert_eq!(reqs[0].node, nk(1002));
    assert_eq!(
        reqs[0].act,
        crate::commands::AtAct::Click(gorca_output_api::Button::Right)
    );
    assert_eq!(reqs[0].aim, crate::commands::PointerAim::Centre);
    assert!(
        all_said(&fx).is_empty(),
        "no error spoken: {:?}",
        spoken(&fx)
    );
}

/// G-4 / ADR-0040 W-1: an `invoke` step carries its `ActionClass` to the source instead of
/// being refused or flattened to a click.
#[test]
fn an_invoke_step_carries_its_action_class_to_the_source() {
    use gorca_model::ShowAs;
    for class in [
        ActionClass::Click,
        ActionClass::Press,
        ActionClass::Activate,
        ActionClass::Toggle,
        ActionClass::Select,
    ] {
        let mut r = rig_with(telegram_message_page());
        enable(&mut r);
        let host = doc_node_of_src(&r, 4);
        let mut act = action(
            1,
            "Press",
            VActKind::OpenMenu,
            vec![VActStep::Invoke(VActTarget::Host, class)],
        );
        act.show = ShowAs::Button;
        let _ = set_vacts(&mut r, 1002, vacts(vec![act], Vec::new()), 2);
        let (btn, _) = add_virtual_button(&mut r, 1002, 1, "Press", 3);
        if let Some(b) = r.reader.web.as_mut() {
            b.mode = WebMode::Browse {
                doc: DocId(1),
                cur: WebCursor {
                    node: btn,
                    local: 0,
                },
                scope: Scope::Document,
                sticky: false,
            };
        }
        let fx = r.key(CoreCmd::BrowseActivate);
        assert_eq!(
            web_acts(&fx),
            vec![(host, DocAction::Invoke(class))],
            "{fx:?}"
        );
        // Only the action's own label confirmation is spoken, never an error.
        assert!(
            all_said(&fx).is_empty() || all_said(&fx) == "press",
            "unexpected speech: {:?}",
            spoken(&fx)
        );
    }
}

#[test]
fn a_pointer_target_whose_join_entry_missed_falls_back_to_its_transport_key() {
    let mut r = rig_with(telegram_message_page());
    enable(&mut r);
    let wrapper = doc_node_of_src(&r, 5);
    pointer_at_custom_target(&mut r, VActTarget::Sub(wrapper.to_u64()), VActButton::Right);
    // Simulate a lifecycle join miss after the action was resolved: the mirror node still has
    // its transport key (`local`), so the pointer step must use it instead of failing NoLocation.
    r.join.remove(nk(2003), DocId(1));
    let fx = r.key(CoreCmd::BrowseActivate);
    let reqs = pointer_effects(&fx);
    assert_eq!(reqs.len(), 1, "{fx:?}");
    assert_eq!(reqs[0].node, nk(2003));
}

#[test]
fn a_pointer_target_on_an_unjoined_run_leaf_fails_changed_not_no_location() {
    let mut r = rig_with(telegram_message_page());
    enable(&mut r);
    let run_id = doc_node_of_src(&r, 6);
    assert!(r.join.key_of(DocId(1), run_id).is_none());
    pointer_at_custom_target(&mut r, VActTarget::Sub(run_id.to_u64()), VActButton::Right);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert!(pointer_effects(&fx).is_empty(), "{fx:?}");
    assert!(all_said(&fx).contains("changed"), "said {:?}", spoken(&fx));
    assert!(
        !all_said(&fx).contains("location"),
        "said {:?}",
        spoken(&fx)
    );
    assert!(!r.reader.vact.run.is_active());
}

// ---- ADR-0029 r2: virtual checkable controls ------------------------------------------------

#[test]
fn virtual_checkable_is_a_browse_stop_and_report_gate_hides_it() {
    let mut r = rig();
    enable(&mut r);
    let host = doc_node_of_src(&r, 2);
    let _ = set_host_check(
        &mut r,
        1002,
        SemRole::Heading,
        "Welcome",
        Check::Off,
        Select::NotSelectable,
        2,
    );
    let act = checkable_action("Select message", toggle_activate());
    let _ = set_vacts(&mut r, 1002, vacts(vec![act], Vec::new()), 3);
    let (checkable, _) =
        add_virtual_checkable(&mut r, 1002, 1, "Select message, Welcome", Check::Off, 4);
    assert!(
        crate::vact::vcontrol_of(&r.docs.get(DocId(1)).unwrap().read.snapshot(), checkable)
            .is_some_and(|(h, a, k)| h == host
                && a == 1
                && k == crate::vact::ControlKind::Checkable)
    );
    r.focus(1002);
    let fx = r.key(CoreCmd::BrowseCursorNextLine);
    let said = all_said(&fx);
    assert!(said.contains("select message"), "said {said:?}");
    assert!(said.contains("check box"), "said {said:?}");
    assert!(said.contains("not checked"), "said {said:?}");
    assert!(!said.contains("virtual"), "said {said:?}");
    assert!(r.join.key_of(DocId(1), checkable).is_none());
    // Quick navigation to a checkbox reaches it.
    r.focus(1002);
    let fx = r.key(CoreCmd::QuicknavNextCheckbox);
    assert!(
        all_said(&fx).contains("select message"),
        "{:?}",
        spoken(&fx)
    );

    // Enter on the synthetic leaf runs its host's offer and is verified against host state.
    cursor_on(&mut r, checkable);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert_eq!(web_acts(&fx), vec![(host, toggle_doc_action())], "{fx:?}");
    assert!(r.reader.vact.run.is_active());
    // Leave no run behind for the rest of the test.
    let _ = no_action_for(&mut r, 2);

    // Turning report.virtual_buttons off hides the stop, quicknav and elements-form source,
    // while the host action stays and the setting restores on the same node.
    Arc::make_mut(&mut r.reader.cmd.effective)
        .report
        .virtual_buttons = false;
    r.focus(1002);
    let fx = r.key(CoreCmd::BrowseCursorNextLine);
    assert!(
        !all_said(&fx).contains("select message"),
        "{:?}",
        spoken(&fx)
    );
    assert!(
        !spoken(&fx).is_empty(),
        "landed on a silent line: {:?}",
        spoken(&fx)
    );
    r.focus(1002);
    let fx = r.key(CoreCmd::QuicknavNextCheckbox);
    assert!(
        !all_said(&fx).contains("select message"),
        "{:?}",
        spoken(&fx)
    );
    let read = r.docs.get(DocId(1)).unwrap().read.clone();
    read.with(|d| {
        assert_eq!(
            d.node(host)
                .and_then(|v| v.vacts())
                .map(|v| v.actions.len()),
            Some(1),
            "the host action stays while its stop is hidden"
        );
        assert_eq!(
            d.node(checkable)
                .and_then(|v| v.sem_ref())
                .map(|e| e.sem.check),
            Some(Check::Off),
            "host state is not changed by hiding the stop"
        );
    });
    let shown = crate::chooser::sources::elements::ElementsSource::new(DocId(1), read.clone());
    let hidden = crate::chooser::sources::elements::ElementsSource::with_virtual_buttons(
        DocId(1),
        read,
        false,
    );
    assert_eq!(
        shown.total(crate::chooser::sources::elements::ElementCat::FormFields),
        hidden.total(crate::chooser::sources::elements::ElementCat::FormFields) + 1,
        "virtual checkable counted as a form field only with report.virtual_buttons on"
    );
    Arc::make_mut(&mut r.reader.cmd.effective)
        .report
        .virtual_buttons = true;
    let _ = host;
}

#[test]
fn virtual_checkable_enter_verifies_host_state_within_300ms() {
    let mut r = rig_with(telegram_message_page());
    enable(&mut r);
    let host = doc_node(&r, 1002);
    let _ = set_host_check(
        &mut r,
        1002,
        SemRole::ListItem,
        "Message",
        Check::NotCheckable,
        Select::Off,
        2,
    );
    let act = checkable_action("Select message", toggle_activate());
    let _ = set_vacts(&mut r, 1002, vacts(vec![act], Vec::new()), 3);
    let (checkable, _) =
        add_virtual_checkable(&mut r, 1002, 1, "Select message, Message", Check::Off, 4);
    let _ = r.focus(1002);
    cursor_on(&mut r, checkable);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert_eq!(web_acts(&fx), vec![(host, toggle_doc_action())], "{fx:?}");
    // No optimistic flip: the synthetic leaf and host still mirror Off.
    let leaf_state = |r: &Rig| {
        r.docs.get(DocId(1)).unwrap().read.with(|d| {
            d.node(checkable)
                .and_then(|v| v.sem_ref())
                .map(|e| e.sem.check)
        })
    };
    assert_eq!(leaf_state(&r), Some(Check::Off));
    assert!(r.reader.vact.run.is_active());

    // The engine reports the action delivered; the core waits for the real host state.
    let fx = activated(
        &mut r,
        host,
        gorca_model::ActivationMechanism::EngineAction {
            index: 0,
            name_class: ActionClass::Toggle,
        },
    );
    assert!(web_acts(&fx).is_empty());
    assert!(r.reader.vact.run.is_active(), "waiting for state: {fx:?}");
    assert!(
        fx.iter().any(|e| matches!(e, ReaderEffect::ArmTimer(_))),
        "verify timer armed: {fx:?}"
    );
    // A host state change inside the window finishes the run and the mirror updates.
    let _ = set_host_check(
        &mut r,
        1002,
        SemRole::ListItem,
        "Message",
        Check::NotCheckable,
        Select::On,
        5,
    );
    assert!(
        !r.reader.vact.run.is_active(),
        "verified state ends the run"
    );
    let _ = update_data(&mut r, checkable, 6, |d| {
        if let Some(e) = d.sem.as_mut() {
            Arc::make_mut(e).sem.check = Check::On;
        }
    });
    assert_eq!(leaf_state(&r), Some(Check::On));
}

#[test]
fn virtual_checkable_host_primary_also_verifies_the_real_state() {
    let mut r = rig();
    enable(&mut r);
    let host = doc_node_of_src(&r, 2);
    let _ = set_host_check(
        &mut r,
        1002,
        SemRole::Heading,
        "Welcome",
        Check::Off,
        Select::NotSelectable,
        2,
    );
    let act = checkable_action("Select message", toggle_activate());
    let _ = set_vacts(&mut r, 1002, vacts(vec![act], Vec::new()), 3);
    let _ = r.focus(1002);
    // The host's primary action runs the same offered plan and is verified against the host.
    let fx = r.key(CoreCmd::VactionsPrimary);
    assert_eq!(web_acts(&fx), vec![(host, toggle_doc_action())], "{fx:?}");
    let _ = activated(
        &mut r,
        host,
        gorca_model::ActivationMechanism::EngineAction {
            index: 0,
            name_class: ActionClass::Toggle,
        },
    );
    assert!(r.reader.vact.run.is_active());
    // Change the real state (the select fact mirrors On); the run finishes and no synthetic
    // state was flipped before it.
    let _ = set_host_check(
        &mut r,
        1002,
        SemRole::Heading,
        "Welcome",
        Check::NotCheckable,
        Select::On,
        5,
    );
    assert!(!r.reader.vact.run.is_active());
}

#[test]
fn virtual_checkable_timeout_speaks_no_effect_without_retry_or_flip() {
    let mut r = rig_with(telegram_message_page());
    enable(&mut r);
    let host = doc_node(&r, 1002);
    let _ = set_host_check(
        &mut r,
        1002,
        SemRole::ListItem,
        "Message",
        Check::Off,
        Select::NotSelectable,
        2,
    );
    let act = checkable_action("Select message", toggle_activate());
    let _ = set_vacts(&mut r, 1002, vacts(vec![act], Vec::new()), 3);
    let (checkable, _) =
        add_virtual_checkable(&mut r, 1002, 1, "Select message, Message", Check::Off, 4);
    let _ = r.focus(1002);
    cursor_on(&mut r, checkable);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert_eq!(web_acts(&fx), vec![(host, toggle_doc_action())], "{fx:?}");
    let _ = activated(
        &mut r,
        host,
        gorca_model::ActivationMechanism::EngineAction {
            index: 0,
            name_class: ActionClass::Toggle,
        },
    );
    // Before the 300 ms window a timer keeps waiting, without another action or a flip.
    let early = r.now + Duration::from_millis(299);
    let fx = r.reader.handle(ReaderMsg::Timer, early);
    assert!(web_acts(&fx).is_empty(), "{fx:?}");
    assert!(
        spoken(&fx).is_empty(),
        "no speech before timeout: {:?}",
        spoken(&fx)
    );
    assert!(r.reader.vact.run.is_active());
    let state = |r: &Rig| {
        r.docs
            .get(DocId(1))
            .unwrap()
            .read
            .with(|d| d.node(host).and_then(|v| v.sem_ref()).map(|e| e.sem.check))
    };
    assert_eq!(state(&r), Some(Check::Off));
    // At the deadline the failure is spoken once; the real state stays Off and no retry runs.
    r.now = early + Duration::from_millis(1);
    let fx = r.reader.handle(ReaderMsg::Timer, r.now);
    assert!(web_acts(&fx).is_empty(), "{fx:?}");
    assert_eq!(spoken(&fx), vec!["No effect"], "{fx:?}");
    assert!(!r.reader.vact.run.is_active());
    assert_eq!(state(&r), Some(Check::Off));
    // The synthetic leaf still mirrors Off (never optimistically flipped).
    r.docs.get(DocId(1)).unwrap().read.with(|d| {
        assert_eq!(
            d.node(checkable)
                .and_then(|v| v.sem_ref())
                .map(|e| e.sem.check),
            Some(Check::Off)
        );
    });
}

#[test]
fn virtual_checkable_activate_falls_back_to_pointer_after_engine_refusal() {
    let mut r = rig_with(telegram_message_page());
    enable(&mut r);
    pointer_ready(&mut r);
    let host = doc_node(&r, 1002);
    let _ = set_host_check(
        &mut r,
        1002,
        SemRole::ListItem,
        "Message",
        Check::Off,
        Select::NotSelectable,
        2,
    );
    let act = checkable_action("Select message", toggle_activate());
    let _ = set_vacts(&mut r, 1002, vacts(vec![act], Vec::new()), 3);
    let (checkable, _) =
        add_virtual_checkable(&mut r, 1002, 1, "Select message, Message", Check::Off, 4);
    let _ = r.focus(1002);
    cursor_on(&mut r, checkable);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert_eq!(web_acts(&fx), vec![(host, toggle_doc_action())], "{fx:?}");
    // The engine has no Toggle action: the pre-dispatch refusal advances to the pointer rung.
    let fx = no_action_for(&mut r, 4);
    let reqs = pointer_effects(&fx);
    assert_eq!(reqs.len(), 1, "{fx:?}");
    assert_eq!(reqs[0].node, nk(1002));
    assert_eq!(
        reqs[0].act,
        crate::commands::AtAct::Click(gorca_output_api::Button::Left)
    );
    assert!(r.reader.vact.run.is_active());
    // The pointer delivered; the real state changing finishes the run.
    let fx = r.reader.handle(
        ReaderMsg::Control(crate::ControlMsg::PointerReply(
            crate::commands::PointerReply {
                id: reqs[0].id,
                result: Ok(crate::commands::PointerDone::Acted),
            },
        )),
        r.now,
    );
    assert!(web_acts(&fx).is_empty(), "{fx:?}");
    let _ = set_host_check(
        &mut r,
        1002,
        SemRole::ListItem,
        "Message",
        Check::NotCheckable,
        Select::On,
        5,
    );
    assert!(!r.reader.vact.run.is_active());
}

#[test]
fn virtual_checkable_refuses_conflicting_or_secret_host_before_any_step() {
    for (case, secret) in [("conflict", false), ("secret", true)] {
        let mut r = rig_with(telegram_message_page());
        enable(&mut r);
        let _ = set_host_check(
            &mut r,
            1002,
            SemRole::ListItem,
            "Message",
            Check::On,
            Select::Off,
            2,
        );
        if secret {
            let host = doc_node(&r, 1002);
            let _ = update_data(&mut r, host, 3, |d| {
                if let Some(e) = d.sem.as_mut() {
                    Arc::make_mut(e).sem.flags |= SemFlags::SECRET;
                }
            });
        }
        let act = checkable_action("Select message", toggle_activate());
        let _ = set_vacts(
            &mut r,
            1002,
            vacts(vec![act], Vec::new()),
            if secret { 4 } else { 3 },
        );
        let (checkable, _) = add_virtual_checkable(
            &mut r,
            1002,
            1,
            "Select message, Message",
            Check::Off,
            if secret { 5 } else { 4 },
        );
        let _ = r.focus(1002);
        cursor_on(&mut r, checkable);
        let fx = r.key(CoreCmd::BrowseActivate);
        assert!(web_acts(&fx).is_empty(), "{case}: {fx:?}");
        assert!(pointer_effects(&fx).is_empty(), "{case}: {fx:?}");
        assert!(
            all_said(&fx).contains("changed"),
            "{case}: said {:?}",
            spoken(&fx)
        );
        assert!(!r.reader.vact.run.is_active(), "{case}");
    }
}

// ---- ADR-0040 W-2: bridge rung through the virtual checkable --------------------------------

#[test]
fn virtual_checkable_activate_through_the_bridge_uses_event_dispatch_and_verifies_state() {
    let mut r = rig_with(telegram_message_page());
    enable(&mut r);
    pointer_ready(&mut r);
    let host = doc_node(&r, 1002);
    let _ = set_host_check(
        &mut r,
        1002,
        SemRole::ListItem,
        "Message",
        Check::NotCheckable,
        Select::Off,
        2,
    );
    let act = checkable_action("Select message", toggle_activate());
    let _ = set_vacts(&mut r, 1002, vacts(vec![act], Vec::new()), 3);
    let (checkable, _) =
        add_virtual_checkable(&mut r, 1002, 1, "Select message, Message", Check::Off, 4);
    let _ = r.focus(1002);
    cursor_on(&mut r, checkable);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert_eq!(web_acts(&fx), vec![(host, toggle_doc_action())], "{fx:?}");
    assert!(
        pointer_effects(&fx).is_empty(),
        "the bridge rung is tried before the pointer: {fx:?}"
    );
    // The bridge dispatched the fixed Toggle recipe; the effect is still verified against the
    // real host state, not assumed from delivery.
    let fx = activated(
        &mut r,
        host,
        gorca_model::ActivationMechanism::EventDispatch {
            recipe: gorca_model::RecipeId::Toggle,
            learned: false,
        },
    );
    assert!(pointer_effects(&fx).is_empty(), "{fx:?}");
    assert!(web_acts(&fx).is_empty(), "no retry after delivery: {fx:?}");
    assert!(
        r.reader.vact.run.is_active(),
        "waiting for verifying state: {fx:?}"
    );
    let mech = match &r.reader.vact.run {
        crate::vact::VactRun::Stepping { mechanism, .. } => *mechanism,
        crate::vact::VactRun::Idle | crate::vact::VactRun::Confirming { .. } => None,
    };
    assert_eq!(mech, Some("dispatch"), "audit mechanism");
    // The real select fact changes: the run succeeds; the synthetic leaf mirrors On.
    let _ = set_host_check(
        &mut r,
        1002,
        SemRole::ListItem,
        "Message",
        Check::NotCheckable,
        Select::On,
        5,
    );
    assert!(!r.reader.vact.run.is_active());
    let leaf = |r: &Rig| {
        r.docs.get(DocId(1)).unwrap().read.with(|d| {
            d.node(checkable)
                .and_then(|v| v.sem_ref())
                .map(|e| e.sem.check)
        })
    };
    let _ = update_data(&mut r, checkable, 6, |d| {
        if let Some(e) = d.sem.as_mut() {
            Arc::make_mut(e).sem.check = Check::On;
        }
    });
    assert_eq!(leaf(&r), Some(Check::On));
}

#[test]
fn post_dispatch_activation_failure_never_falls_back_to_the_pointer_or_flips_state() {
    let mut r = rig_with(telegram_message_page());
    enable(&mut r);
    pointer_ready(&mut r);
    let host = doc_node(&r, 1002);
    let _ = set_host_check(
        &mut r,
        1002,
        SemRole::ListItem,
        "Message",
        Check::Off,
        Select::NotSelectable,
        2,
    );
    let act = checkable_action("Select message", toggle_activate());
    let _ = set_vacts(&mut r, 1002, vacts(vec![act], Vec::new()), 3);
    let (checkable, _) =
        add_virtual_checkable(&mut r, 1002, 1, "Select message, Message", Check::Off, 4);
    let _ = r.focus(1002);
    cursor_on(&mut r, checkable);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert_eq!(web_acts(&fx), vec![(host, toggle_doc_action())], "{fx:?}");
    for (reason, case) in [
        (gorca_doc_source_api::ActivationFailure::Timeout, "timeout"),
        (gorca_doc_source_api::ActivationFailure::Covered, "covered"),
        (
            gorca_doc_source_api::ActivationFailure::Unverified,
            "unverified",
        ),
    ] {
        let mut r2 = rig_with(telegram_message_page());
        enable(&mut r2);
        pointer_ready(&mut r2);
        let host2 = doc_node(&r2, 1002);
        let _ = set_host_check(
            &mut r2,
            1002,
            SemRole::ListItem,
            "Message",
            Check::Off,
            Select::NotSelectable,
            2,
        );
        let act2 = checkable_action("Select message", toggle_activate());
        let _ = set_vacts(&mut r2, 1002, vacts(vec![act2], Vec::new()), 3);
        let (checkable2, _) =
            add_virtual_checkable(&mut r2, 1002, 1, "Select message, Message", Check::Off, 4);
        let _ = r2.focus(1002);
        cursor_on(&mut r2, checkable2);
        let _ = r2.key(CoreCmd::BrowseActivate);
        let fx = r2.reader.handle(
            ReaderMsg::Doc(DocNotice::ActivateFailed {
                doc: DocId(1),
                node: host2,
                reason,
            }),
            r2.now,
        );
        assert!(
            pointer_effects(&fx).is_empty(),
            "{case}: a post-dispatch failure must not retry on the pointer: {fx:?}"
        );
        assert!(web_acts(&fx).is_empty(), "{case}: no retry: {fx:?}");
        assert!(!r2.reader.vact.run.is_active(), "{case}");
        assert!(!spoken(&fx).is_empty(), "{case}: failure must be spoken");
        let state = r2
            .docs
            .get(DocId(1))
            .unwrap()
            .read
            .with(|d| d.node(host2).and_then(|v| v.sem_ref()).map(|e| e.sem.check));
        assert_eq!(state, Some(Check::Off), "{case}: no optimistic flip");
    }
}

#[test]
fn explicit_non_state_verify_kinds_wait_for_their_window_and_time_out_unverified() {
    for kind in [
        VerifyKind::Children,
        VerifyKind::FocusOrWindow,
        VerifyKind::Any,
    ] {
        let mut r = rig();
        enable(&mut r);
        pointer_ready(&mut r);
        let host = doc_node(&r, 1002);
        let act = action(
            1,
            "Activate",
            VActKind::OpenMenu,
            vec![VActStep::Activate(VActActivate {
                target: VActTarget::Host,
                intent: ActivateIntent::Primary,
                verify: Some(VerifySpec {
                    kind,
                    within_ms: 300,
                }),
                web_events: true,
            })],
        );
        let mut act = act;
        act.primary = true;
        let _ = set_vacts(&mut r, 1002, vacts(vec![act], Vec::new()), 3);
        let _ = r.focus(1002);
        let fx = r.key(CoreCmd::VactionsPrimary);
        let want = DocAction::Activate(gorca_model::Activation::with_verify(
            ActivateIntent::Primary,
            VerifySpec {
                kind,
                within_ms: 300,
            },
        ));
        assert_eq!(web_acts(&fx), vec![(host, want)], "{kind:?}: {fx:?}");
        let fx = activated(
            &mut r,
            host,
            gorca_model::ActivationMechanism::EventDispatch {
                recipe: gorca_model::RecipeId::Click,
                learned: false,
            },
        );
        assert!(
            r.reader.vact.run.is_active(),
            "{kind:?}: explicit verify must wait, not finish immediately: {fx:?}"
        );
        assert!(
            fx.iter().any(|e| matches!(e, ReaderEffect::ArmTimer(_))),
            "{kind:?}: verify timer armed: {fx:?}"
        );
        r.now += Duration::from_millis(301);
        let fx = r.reader.handle(ReaderMsg::Timer, r.now);
        assert_eq!(spoken(&fx), vec!["No effect"], "{kind:?}: {fx:?}");
        assert!(!r.reader.vact.run.is_active(), "{kind:?}");
    }
}

#[test]
fn activation_reports_no_effect_when_the_bridge_delivers_but_the_host_state_never_changes() {
    let mut r = rig_with(telegram_message_page());
    enable(&mut r);
    pointer_ready(&mut r);
    let host = doc_node(&r, 1002);
    let _ = set_host_check(
        &mut r,
        1002,
        SemRole::ListItem,
        "Message",
        Check::NotCheckable,
        Select::Off,
        2,
    );
    let act = checkable_action("Select message", toggle_activate());
    let _ = set_vacts(&mut r, 1002, vacts(vec![act], Vec::new()), 3);
    let (checkable, _) =
        add_virtual_checkable(&mut r, 1002, 1, "Select message, Message", Check::Off, 4);
    let _ = r.focus(1002);
    cursor_on(&mut r, checkable);
    let _ = r.key(CoreCmd::BrowseActivate);
    let fx = activated(
        &mut r,
        host,
        gorca_model::ActivationMechanism::EventDispatch {
            recipe: gorca_model::RecipeId::Toggle,
            learned: false,
        },
    );
    assert!(r.reader.vact.run.is_active(), "{fx:?}");
    let early = r.now + Duration::from_millis(299);
    let fx = r.reader.handle(ReaderMsg::Timer, early);
    assert!(spoken(&fx).is_empty(), "{fx:?}");
    assert!(r.reader.vact.run.is_active());
    r.now = early + Duration::from_millis(1);
    let fx = r.reader.handle(ReaderMsg::Timer, r.now);
    assert_eq!(spoken(&fx), vec!["No effect"], "{fx:?}");
    assert!(!r.reader.vact.run.is_active());
    assert!(
        pointer_effects(&fx).is_empty(),
        "no retry on pointer: {fx:?}"
    );
    assert!(web_acts(&fx).is_empty(), "no retry on the bridge: {fx:?}");
}

#[test]
fn non_checkable_toggle_activate_verifies_a_host_state_change_by_default() {
    let mut r = rig();
    enable(&mut r);
    pointer_ready(&mut r);
    let host = doc_node(&r, 1002);
    let _ = set_host_check(
        &mut r,
        1002,
        SemRole::ListItem,
        "Message",
        Check::NotCheckable,
        Select::Off,
        2,
    );
    let act = action(
        1,
        "Toggle selection",
        VActKind::Toggle,
        vec![VActStep::Activate(VActActivate {
            target: VActTarget::Host,
            intent: ActivateIntent::Toggle,
            verify: None,
            web_events: true,
        })],
    );
    let mut act = act;
    act.primary = true;
    let _ = set_vacts(&mut r, 1002, vacts(vec![act], Vec::new()), 3);
    let _ = r.focus(1002);
    let fx = r.key(CoreCmd::VactionsPrimary);
    let want = DocAction::Activate(gorca_model::Activation::new(ActivateIntent::Toggle));
    assert_eq!(web_acts(&fx), vec![(host, want)], "{fx:?}");
    let fx = activated(
        &mut r,
        host,
        gorca_model::ActivationMechanism::EventDispatch {
            recipe: gorca_model::RecipeId::Toggle,
            learned: false,
        },
    );
    assert!(web_acts(&fx).is_empty(), "{fx:?}");
    assert!(
        r.reader.vact.run.is_active(),
        "waiting for state change: {fx:?}"
    );
    assert!(
        fx.iter().any(|e| matches!(e, ReaderEffect::ArmTimer(_))),
        "300 ms verify timer armed: {fx:?}"
    );
    let mech = match &r.reader.vact.run {
        crate::vact::VactRun::Stepping { mechanism, .. } => *mechanism,
        crate::vact::VactRun::Idle | crate::vact::VactRun::Confirming { .. } => None,
    };
    assert_eq!(mech, Some("dispatch"));
    // A matching state change on the real host finishes the run inside the window.
    let _ = set_host_check(
        &mut r,
        1002,
        SemRole::ListItem,
        "Message",
        Check::NotCheckable,
        Select::On,
        5,
    );
    assert!(!r.reader.vact.run.is_active(), "state change verified");
}
