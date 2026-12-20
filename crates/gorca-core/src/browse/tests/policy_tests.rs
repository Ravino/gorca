#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cast_possible_truncation,
    clippy::items_after_statements,
    clippy::needless_range_loop,
    clippy::format_push_string
)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! Add-on input policy, item focus (ADR-0032 IP-1): the rows of IF-1..IF-6 over a real mirror,
//! the IF-2 table over every `SemRole`, and a property test of the ancestor walk against a
//! reference function.

use std::collections::HashMap;
use std::sync::Arc;

use gorca_doc::web::{NodeData, NodeFlags, NodeSpec, SubtreeSpec, WebDoc};

use gorca_model::sem::SemRole;
use gorca_model::{
    DocDelta, DocNodeId, ItemFocus, NodePolicy, Role, SnapshotBatch, SrcNodeId, StateSet,
};

use crate::browse::forms::{PassFacts, item_overridable, with_item_rule};

use super::*;

struct PolicyFacts {
    sems: HashMap<SrcNodeId, Arc<gorca_model::sem::SemEntry>>,
    policies: std::cell::RefCell<HashMap<SrcNodeId, Arc<NodePolicy>>>,
}

impl crate::doc_actor::fuse::SemLookup for PolicyFacts {
    fn sem(&self, id: SrcNodeId) -> Option<Arc<gorca_model::sem::SemEntry>> {
        self.sems.get(&id).cloned()
    }
    fn policy(&self, id: SrcNodeId) -> Option<Arc<NodePolicy>> {
        self.policies.borrow().get(&id).cloned()
    }
    fn has_policies(&self) -> bool {
        !self.policies.borrow().is_empty()
    }
}

fn policy(items: ItemFocus) -> Arc<NodePolicy> {
    Arc::new(NodePolicy { items, pass: None })
}

/// body(1) > [ list(2) > [ item(3, 3003), item(4, 3004), item(5) > [ edit(6, 3006) ],
///   tab(7, 3007), radio(8, 3008), inner list(9, 3009) > [ item(10, 3010) ] ] ].
fn list_page() -> Vec<DocDelta> {
    let mut body = block(src(1, Role::DocumentWeb, Some(1001)));
    body.name = Some(Arc::from("Chats"));
    let focusable = |id: u64, role: Role, local: u64| {
        let mut n = block(src(id, role, Some(local)));
        n.states |= StateSet::FOCUSABLE;
        n
    };
    let mut h1 = block(src(12, Role::Heading, Some(3012)));
    h1.attrs
        .push((gorca_doc_source_api::web_attrs::LEVEL, Arc::from("1")));
    let mut edit = focusable(6, Role::TextEntry, 3006);
    edit.states |= StateSet::EDITABLE;
    vec![
        DocDelta::Reset {
            root: SrcNodeId(1),
            nav_id: 3,
        },
        DocDelta::Upsert(vec![
            body,
            block(src(2, Role::List, Some(3002))),
            focusable(3, Role::ListItem, 3003),
            focusable(4, Role::ListItem, 3004),
            focusable(5, Role::ListItem, 3005),
            edit,
            focusable(7, Role::Tab, 3007),
            focusable(8, Role::RadioButton, 3008),
            block(src(9, Role::List, Some(3009))),
            focusable(10, Role::ListItem, 3010),
            run(11, "x"),
            h1,
            run(13, "After the list"),
            run(14, "item four"),
            run(15, "item ten"),
            run(16, "item five"),
        ]),
        kids(1, &[2, 12]),
        kids(12, &[13]),
        kids(4, &[14]),
        kids(10, &[15]),
        kids(5, &[16, 6]),
        kids(2, &[3, 4, 5, 7, 8, 9]),
        kids(3, &[11]),
        kids(9, &[10]),
        DocDelta::Settled { batch: 3 },
    ]
}

fn facts() -> PolicyFacts {
    let mut sems = HashMap::new();
    for (id, role, focusable) in [
        (2, SemRole::List, false),
        (3, SemRole::ListItem, true),
        (4, SemRole::ListItem, true),
        (5, SemRole::ListItem, true),
        (6, SemRole::TextBox, true),
        (7, SemRole::Tab, true),
        (8, SemRole::Radio, true),
        (9, SemRole::List, false),
        (10, SemRole::ListItem, true),
    ] {
        sems.insert(SrcNodeId(id), plugin_entry(role, focusable));
    }
    PolicyFacts {
        sems,
        policies: std::cell::RefCell::default(),
    }
}

fn list_rig() -> (Rig, PolicyFacts) {
    list_rig_with(list_page())
}

fn list_rig_with(page: Vec<DocDelta>) -> (Rig, PolicyFacts) {
    let mut r = rig();
    r.mirror.apply(
        SnapshotBatch {
            nodes: [3003, 3004, 3005, 3006, 3007, 3008, 3009, 3010]
                .into_iter()
                .map(|l| snap(l, Role::ListItem, "item", StateSet::FOCUSABLE))
                .collect(),
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    let f = facts();
    install_chat_list(&mut r, &f, &[], page);
    (r, f)
}

fn set_policy(r: &mut Rig, f: &PolicyFacts, src: u64, p: Option<Arc<NodePolicy>>) {
    match p {
        Some(p) => f.policies.borrow_mut().insert(SrcNodeId(src), p),
        None => f.policies.borrow_mut().remove(&SrcNodeId(src)),
    };
    install_chat_list(r, f, &[SrcNodeId(src)], Vec::new());
}

fn in_focus_mode(r: &Rig) -> bool {
    matches!(r.mode(), WebMode::Focus { .. })
}

#[test]
fn without_a_policy_a_focused_list_item_enters_focus_mode_as_before() {
    let (mut r, _f) = list_rig();
    r.focus(3003);
    assert!(in_focus_mode(&r), "the default is kept: {:?}", r.mode());
}

#[test]
fn if_3_the_nearest_marked_container_wins_and_browse_keeps_browse_mode() {
    let (mut r, f) = list_rig();
    set_policy(&mut r, &f, 2, Some(policy(ItemFocus::Browse)));
    r.focus(3003);
    assert!(
        matches!(r.mode(), WebMode::Browse { .. }),
        "an item of a marked container stays in browse mode: {:?}",
        r.mode()
    );
    // The focusable collection itself is overridable too (IF-1).
    r.focus(3002);
    assert!(matches!(r.mode(), WebMode::Browse { .. }), "{:?}", r.mode());
    // A nested container with Core ends the walk: today's rule for its items.
    set_policy(&mut r, &f, 9, Some(policy(ItemFocus::Core)));
    r.focus(3010);
    assert!(
        in_focus_mode(&r),
        "nearest declaration wins: {:?}",
        r.mode()
    );
    // Inherit on the nested container does not shadow the outer Browse.
    set_policy(&mut r, &f, 9, Some(policy(ItemFocus::Inherit)));
    r.focus(3004);
    assert!(matches!(r.mode(), WebMode::Browse { .. }), "{:?}", r.mode());
}

#[test]
fn if_2_fields_tabs_radios_are_never_affected_inside_a_marked_container() {
    let (mut r, f) = list_rig();
    set_policy(&mut r, &f, 2, Some(policy(ItemFocus::Browse)));
    for (local, what) in [(3006, "an edit field"), (3007, "a tab"), (3008, "a radio")] {
        r.focus(3003);
        assert!(matches!(r.mode(), WebMode::Browse { .. }), "setup");
        r.focus(local);
        assert!(in_focus_mode(&r), "{what} still enters focus mode");
    }
}

#[test]
fn a_page_wide_rule_on_the_root_applies_to_every_item() {
    let (mut r, f) = list_rig();
    set_policy(&mut r, &f, 1, Some(policy(ItemFocus::Browse)));
    r.focus(3004);
    assert!(matches!(r.mode(), WebMode::Browse { .. }), "{:?}", r.mode());
}

#[test]
fn if_5_the_user_switch_ignores_every_add_on_rule() {
    let (mut r, f) = list_rig();
    set_policy(&mut r, &f, 2, Some(policy(ItemFocus::Browse)));
    Arc::make_mut(&mut r.reader.cmd.effective)
        .browse
        .addon_input = false;
    r.focus(3003);
    assert!(
        in_focus_mode(&r),
        "browse.addon_input = off: {:?}",
        r.mode()
    );
}

#[test]
fn if_6_the_users_toggle_wins_and_a_withdrawn_rule_restores_the_default() {
    let (mut r, f) = list_rig();
    set_policy(&mut r, &f, 2, Some(policy(ItemFocus::Browse)));
    r.focus(3003);
    assert!(matches!(r.mode(), WebMode::Browse { .. }));
    // The user's toggle enters (sticky) focus mode on any node; the rule never leaves it.
    r.key(CoreCmd::BrowseToggle);
    assert!(in_focus_mode(&r), "toggle: {:?}", r.mode());
    r.focus(3004);
    assert!(in_focus_mode(&r), "a sticky focus mode ignores the rule");
    r.key(CoreCmd::BrowseToggle);
    // The add-on withdraws the rule (its source is gone): the default is back at once.
    set_policy(&mut r, &f, 2, None);
    r.focus(3003);
    assert!(in_focus_mode(&r), "withdrawn: {:?}", r.mode());
}

#[test]
fn the_document_counts_the_nodes_that_carry_a_policy() {
    let (mut r, f) = list_rig();
    let count = |r: &Rig| {
        r.docs
            .get(gorca_model::DocId(1))
            .unwrap()
            .read
            .with(WebDoc::policy_nodes)
    };
    assert_eq!(count(&r), 0);
    set_policy(&mut r, &f, 2, Some(policy(ItemFocus::Browse)));
    set_policy(&mut r, &f, 9, Some(policy(ItemFocus::Core)));
    assert_eq!(count(&r), 2);
    set_policy(&mut r, &f, 2, None);
    assert_eq!(count(&r), 1);
    // A rebuild of the document drops what the stage no longer says.
    f.policies.borrow_mut().clear();
    install_chat_list(&mut r, &f, &[SrcNodeId(9)], Vec::new());
    assert_eq!(count(&r), 0);
}

/// IF-1/IF-2 over every role: with `Browse` declared, exactly the collection items and focusable
/// collections change, and only when the node is not editable; every other role keeps today's
/// answer, whatever the facts say.
#[test]
fn if_2_is_exhaustive_over_sem_role() {
    let item_roles = [
        SemRole::ListItem,
        SemRole::Option,
        SemRole::TreeItem,
        SemRole::Row,
        SemRole::Cell,
        SemRole::GridCell,
        SemRole::RowHeader,
        SemRole::ColumnHeader,
        SemRole::List,
        SemRole::Listbox,
        SemRole::Tree,
        SemRole::TreeGrid,
        SemRole::Grid,
    ];
    let never = [
        SemRole::TextBox,
        SemRole::SearchBox,
        SemRole::PasswordBox,
        SemRole::Combobox,
        SemRole::Slider,
        SemRole::SpinButton,
        SemRole::Tab,
        SemRole::Radio,
        SemRole::MenuItem,
        SemRole::MenuItemRadio,
        SemRole::MenuItemCheckbox,
        SemRole::Menu,
        SemRole::Menubar,
        SemRole::Application,
    ];
    let facts_all = [
        PassFacts::default(),
        PassFacts {
            focusable: true,
            ..PassFacts::default()
        },
        PassFacts {
            focusable: true,
            selectable: true,
            ..PassFacts::default()
        },
        PassFacts {
            editable: true,
            focusable: true,
            ..PassFacts::default()
        },
    ];
    for role in SemRole::ALL.iter().copied() {
        assert_eq!(
            item_overridable(role),
            item_roles.contains(&role),
            "IF-1 table for {role:?}"
        );
        for facts in facts_all {
            let base = crate::browse::forms::passes_through(
                role,
                facts,
                crate::browse::forms::Reason::Focus,
            );
            let with = with_item_rule(base, role, facts, ItemFocus::Browse);
            if never.contains(&role) {
                assert_eq!(with, base, "IF-2: {role:?} is never affected");
            }
            if facts.editable {
                assert_eq!(with, base, "IF-2: editable {role:?} is never affected");
            }
            // Core and Inherit never change a decision; Browse never turns "browse" into "pass".
            assert_eq!(with_item_rule(base, role, facts, ItemFocus::Core), base);
            assert_eq!(with_item_rule(base, role, facts, ItemFocus::Inherit), base);
            assert!(!with || base, "{role:?}");
        }
    }
}

// ---- G-1b: the walk equals the reference nearest-ancestor function on random trees ----------

struct Xs(u64);
impl Xs {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

#[test]
fn g_1b_the_walk_is_the_reference_nearest_ancestor_function_on_random_trees() {
    let mut rng = Xs(0x9E37_79B9_7F4A_7C15);
    for round in 0..300 {
        // A random tree of 2..=60 nodes; node 0 is the root.
        let n = 2 + rng.below(59) as usize;
        let parent: Vec<usize> = (0..n)
            .map(|i| {
                if i == 0 {
                    0
                } else {
                    rng.below(i as u64) as usize
                }
            })
            .collect();
        let rules: Vec<ItemFocus> = (0..n)
            .map(|_| match rng.below(5) {
                0 => ItemFocus::Browse,
                1 => ItemFocus::Core,
                _ => ItemFocus::Inherit,
            })
            .collect();
        let doc = build(&parent, &rules);
        let ids: Vec<DocNodeId> = doc.1;
        let d = doc.0;
        assert_eq!(
            d.policy_nodes() as usize,
            rules.iter().filter(|r| **r != ItemFocus::Inherit).count()
        );
        for i in 0..n {
            // Reference: the first non-Inherit rule from i up to the root.
            let mut want = ItemFocus::Inherit;
            let mut cur = i;
            loop {
                if rules[cur] != ItemFocus::Inherit {
                    want = rules[cur];
                    break;
                }
                if cur == 0 {
                    break;
                }
                cur = parent[cur];
            }
            assert_eq!(
                crate::browse::commands::nearest_item_rule(&d, ids[i]),
                want,
                "round {round}, node {i}"
            );
        }
    }
}

fn build(parent: &[usize], rules: &[ItemFocus]) -> (WebDoc, Vec<DocNodeId>) {
    let n = parent.len();
    let data = |i: usize| {
        let p = (rules[i] != ItemFocus::Inherit).then(|| policy(rules[i]));
        Arc::new(NodeData {
            policy: p,
            ..NodeData::default()
        })
    };
    // Children lists, then a recursive spec.
    let mut kids: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (i, p) in parent.iter().enumerate().skip(1) {
        kids[*p].push(i);
    }
    fn spec(i: usize, kids: &[Vec<usize>], data: &dyn Fn(usize) -> Arc<NodeData>) -> SubtreeSpec {
        let role = if i == 0 {
            SemRole::Generic
        } else {
            SemRole::ListItem
        };
        let node = NodeSpec::new(role).flags(NodeFlags::NONE).data(data(i));
        if kids[i].is_empty() {
            SubtreeSpec::leaf(node.text("x"))
        } else {
            SubtreeSpec::with_children(node, kids[i].iter().map(|k| spec(*k, kids, data)).collect())
        }
    }
    let root = spec(0, &kids, &data);
    let mut d = WebDoc::new(1);
    d.apply(&gorca_doc::web::DocOp::InsertSubtree {
        parent: None,
        before: None,
        subtree: Arc::new(root),
    })
    .unwrap();
    // Document order is the construction order only for chains; map by the policy-free index:
    // the preorder of `spec` visits children in `kids` order, so recompute the same order.
    let mut order: Vec<usize> = Vec::new();
    fn walk(i: usize, kids: &[Vec<usize>], out: &mut Vec<usize>) {
        out.push(i);
        for k in &kids[i] {
            walk(*k, kids, out);
        }
    }
    walk(0, &kids, &mut order);
    let pre: Vec<DocNodeId> = d.preorder().collect();
    let mut ids = vec![DocNodeId::from_parts(0, 0); n];
    for (pos, node) in order.iter().enumerate() {
        ids[*node] = pre[pos];
    }
    (d, ids)
}

// ---- IP-2: pass-through keys in the Reader ---------------------------------------------------

use gorca_input_api::{GrabSet, KeyClass, KeyEvent, KeyIntent, Modifiers, PressKind};

const UP_SYM: u32 = 0xff52;
const DOWN_SYM: u32 = 0xff54;

fn real_keys() -> crate::mode::ModeKeys {
    use crate::commands::{PlatformFacts, compile};
    use gorca_input_api::{ModeKind, StaticResolver};
    let facts = PlatformFacts::default();
    let l = gorca_config::load(None, &gorca_config::Presets::builtin());
    let c = compile(&l, &facts, &StaticResolver);
    let ks = &facts.keysyms;
    let (commands, exact) = crate::chord_grabs(&c.keymap, ModeKind::Focus, ks);
    let (tab_next, tab_prev) = crate::tab_grabs(&c.keymap, ks);
    crate::mode::ModeKeys {
        modifiers: crate::gorca_modifiers(&l.settings, &facts).0,
        commands,
        exact,
        quick_nav: crate::browse_grabs(&c.keymap, ks).0,
        web_escape: crate::escape_grabs(&c.keymap, ks),
        letters: crate::letter_grabs(&c.keymap, ks),
        tab_next,
        tab_prev,
        pass: Arc::new(crate::PassIndex::build(
            &c.keymap,
            ks,
            Arc::new(StaticResolver),
        )),
        ..crate::mode::ModeKeys::default()
    }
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

fn cues(fx: &ReaderEffects) -> Vec<gorca_output_api::CueId> {
    fx.iter()
        .filter_map(|e| {
            if let ReaderEffect::Cue(c) = e {
                Some(*c)
            } else {
                None
            }
        })
        .collect()
}

fn holds_up_down(g: &GrabSet) -> bool {
    let has = |k: u32| {
        g.chords
            .iter()
            .any(|c| c.keysym == k && c.modifiers.is_empty())
    };
    has(UP_SYM) && has(DOWN_SYM)
}

fn pass_set(owner: &str, chords: &[&str]) -> Arc<gorca_model::PassSet> {
    Arc::new(gorca_model::PassSet {
        owner: Arc::from(owner),
        id: 1,
        chords: chords.iter().map(|c| Arc::<str>::from(*c)).collect(),
    })
}

/// A list page whose list container keeps browse mode on its items and passes Up and Down.
fn pass_rig() -> (Rig, PolicyFacts) {
    let (mut r, f) = list_rig();
    r.reader.keys = real_keys();
    let p = Arc::new(NodePolicy {
        items: ItemFocus::Browse,
        pass: Some(pass_set("Chat helper", &["up", "down"])),
    });
    set_policy(&mut r, &f, 2, Some(p));
    (r, f)
}

fn key_of(r: &mut Rig, cmd: CoreCmd, keysym: u32) -> ReaderEffects {
    key_class(r, KeyClass::Command(cmd.id()), keysym)
}

fn key_class(r: &mut Rig, class: KeyClass, keysym: u32) -> ReaderEffects {
    r.now += std::time::Duration::from_millis(50);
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
            class,
            kind: PressKind::Press,
            repeat: 1,
            chord: None,
            at: r.now,
            epoch: gorca_model::Epoch(r.epoch.current().0 + 1),
        }),
        r.now,
    )
}

fn pass_of(r: &Rig) -> Option<crate::browse::passkeys::ActivePass> {
    r.reader.web.as_ref().unwrap().pass.built.borrow().clone()
}

#[test]
fn g_2b_one_grab_set_per_change_of_the_active_pass_set_and_none_otherwise() {
    let (mut r, _f) = pass_rig();
    // Focus lands on an item of the list: browse mode, the set becomes active. The grab set of
    // the mode entry is already built without Up and Down; the change adds none of its own.
    let fx = r.focus(3003);
    assert!(matches!(r.mode(), WebMode::Browse { .. }), "{:?}", r.mode());
    let sets = grab_sets(&fx);
    assert!(
        !sets.is_empty() && sets.iter().all(|g| !holds_up_down(g)),
        "{sets:?}"
    );
    assert_eq!(cues(&fx), [gorca_output_api::CueId::AddonKeysOn]);
    let base = r.reader.web.as_ref().unwrap().pass.grab_sets;

    // Moving inside the container publishes nothing and announces nothing.
    // (A set may still go out for another reason, Tab availability; it never holds Up/Down.)
    for _ in 0..3 {
        let fx = r.key(CoreCmd::BrowseCursorNextLine);
        assert!(grab_sets(&fx).iter().all(|g| !holds_up_down(g)));
        assert!(cues(&fx).is_empty());
    }
    let fx = r.focus(3004);
    assert!(grab_sets(&fx).iter().all(|g| !holds_up_down(g)));
    assert!(cues(&fx).is_empty());
    assert_eq!(
        r.reader.web.as_ref().unwrap().pass.grab_sets,
        base,
        "G-2b: the active set did not change, so none was published for it"
    );

    // Quick navigation leaves the container: exactly one set, with Up and Down back in it.
    let fx = r.key(CoreCmd::QuicknavNextHeading);
    let sets = grab_sets(&fx);
    assert!(sets.last().is_some_and(holds_up_down), "{sets:?}");
    assert_eq!(cues(&fx), [gorca_output_api::CueId::AddonKeysOff]);
    assert_eq!(r.reader.web.as_ref().unwrap().pass.grab_sets, base + 1);
    // Reading on outside the container: the keys stay the reader's, nothing is announced.
    let fx = r.key(CoreCmd::BrowseCursorNextLine);
    assert!(cues(&fx).is_empty());
    assert_eq!(r.reader.web.as_ref().unwrap().pass.grab_sets, base + 1);

    // The focus returns into the list and puts the cursor on the item: active again.
    let fx = r.focus(3004);
    let sets = grab_sets(&fx);
    assert!(
        sets.iter().all(|g| !holds_up_down(g)),
        "a focus move puts the cursor on the item: {sets:?}"
    );
    assert_eq!(cues(&fx), [gorca_output_api::CueId::AddonKeysOn]);
}

/// Apply a profile change at the next message, as a published map would.
fn profile_sync(r: &mut Rig) -> ReaderEffects {
    r.now += std::time::Duration::from_millis(50);
    r.reader.handle(ReaderMsg::Timer, r.now)
}

#[test]
fn pk_9_an_addon_keys_off_profile_gives_the_keys_back_and_a_removal_restores_them() {
    use gorca_config::input_profile::InputMode;
    let (mut r, _f) = pass_rig();
    r.focus(3003);
    assert!(pass_of(&r).is_some());
    let key = r.reader.input_scope_info().unwrap().app_key;
    r.reader
        .cmd
        .input_profiles
        .insert(key.clone(), InputMode::AddonKeysOff);
    let fx = profile_sync(&mut r);
    let sets = grab_sets(&fx);
    assert!(
        sets.iter().any(holds_up_down),
        "profile add-on keys off: the reader has the keys ({sets:?})"
    );
    assert!(
        cues(&fx).is_empty(),
        "an addon-keys-off scope is silent (UP-8)"
    );
    assert!(pass_of(&r).is_none());
    // Moving does not bring the set back while the profile applies.
    let fx = r.focus(3004);
    assert!(
        grab_sets(&fx)
            .iter()
            .all(|g| !g.chords.iter().any(|c| c.keysym == UP_SYM))
    );
    assert!(pass_of(&r).is_none());
    // Removing the entry restores the add-on set.
    r.reader.cmd.input_profiles.remove(&key);
    let fx = profile_sync(&mut r);
    assert!(pass_of(&r).is_some());
    assert!(
        grab_sets(&fx).iter().any(|g| !holds_up_down(g)),
        "{:?}",
        grab_sets(&fx)
    );
    assert!(cues(&fx).is_empty(), "a profile change is silent (UP-8)");
}

#[test]
fn the_mode_and_pass_next_key_and_learn_mode_and_the_user_switch_stay_in_charge() {
    let (mut r, _f) = pass_rig();
    r.focus(3003);
    // Focus mode: nothing of the pass set exists there (the page has the keys anyway).
    let fx = r.key(CoreCmd::BrowseToggle);
    assert!(matches!(r.reader.mode(), Mode::Focus));
    assert!(grab_sets(&fx).iter().all(|g| !holds_up_down(g)));
    assert!(pass_of(&r).is_none());
    // Back to browse mode: the mode's own set is built with the pass set subtracted.
    let fx = r.key(CoreCmd::BrowseToggle);
    assert!(
        matches!(r.reader.mode(), Mode::Browse { .. }),
        "{:?}",
        r.reader.mode()
    );
    let sets = grab_sets(&fx);
    assert!(
        !sets.is_empty() && sets.iter().all(|g| !holds_up_down(g)),
        "{sets:?}"
    );
    // pass-next-key takes every grab; ending it restores the set with the pass subtracted.
    let fx = r.key(CoreCmd::InputPassNextKey);
    assert!(matches!(r.reader.mode(), Mode::PassThrough { .. }));
    assert!(grab_sets(&fx).iter().all(|g| !holds_up_down(g)));
    // Learn mode grabs everything and says who would get the key.
    let mut r2 = pass_rig().0;
    r2.focus(3003);
    r2.key(CoreCmd::InputLearnModeToggle);
    assert!(matches!(r2.reader.mode(), Mode::InputHelp { .. }));
    let described = KeyClass::Described(Some(CoreCmd::BrowseCursorNextLine.id()));
    let fx = key_class(&mut r2, described, DOWN_SYM);
    let said = spoken(&fx).join(" | ");
    assert!(said.contains("passed to the page by an add-on"), "{said}");
    assert!(
        !said.contains("Chat helper"),
        "the add-on's own name is not spoken: {said}"
    );
    // A key the set does not hold is described as before.
    let described = KeyClass::Described(Some(CoreCmd::QuicknavNextHeading.id()));
    let fx = key_class(&mut r2, described, 0x68);
    let said = spoken(&fx).join(" | ");
    assert!(!said.contains("passed to the page"), "{said}");
    // browse.addon_input = off while a set is active: the keys are the reader's at once.
    let (mut r3, _f3) = pass_rig();
    r3.focus(3003);
    assert!(pass_of(&r3).is_some());
    Arc::make_mut(&mut r3.reader.cmd.effective)
        .browse
        .addon_input = false;
    let fx = r3.key(CoreCmd::BrowseCursorNextLine);
    assert!(pass_of(&r3).is_none());
    assert!(grab_sets(&fx).iter().any(holds_up_down));
}

#[test]
fn pk_7_a_pass_key_that_still_arrives_grabbed_runs_its_binding_and_is_counted() {
    let (mut r, _f) = pass_rig();
    r.focus(3003);
    assert_eq!(r.reader.web.as_ref().unwrap().pass.race, 0);
    let fx = key_of(&mut r, CoreCmd::BrowseCursorNextLine, DOWN_SYM);
    assert_eq!(r.reader.web.as_ref().unwrap().pass.race, 1);
    assert!(
        !spoken(&fx).is_empty(),
        "the binding ran as without the plugin"
    );
    // A key outside the set is not counted.
    key_of(&mut r, CoreCmd::QuicknavNextHeading, 0x68);
    assert_eq!(r.reader.web.as_ref().unwrap().pass.race, 1);
}

#[test]
fn the_pass_set_ends_with_its_policy_and_is_never_for_a_field_or_a_page_wide_arrow() {
    let (mut r, f) = pass_rig();
    // Focus on a field inside the container: focus mode, no set.
    r.focus(3006);
    assert!(in_focus_mode(&r));
    assert!(pass_of(&r).is_none());
    // The policy goes (its source is withdrawn): the keys are the reader's at once.
    r.focus(3003);
    assert!(pass_of(&r).is_some());
    set_policy(&mut r, &f, 2, None);
    let fx = r.key(CoreCmd::BrowseCursorNextLine);
    let sets = grab_sets(&fx);
    assert!(sets.iter().any(holds_up_down), "{sets:?}");
    // A page-wide set cannot release arrows (PK-4): only the Alt chord is honoured.
    let page = Arc::new(NodePolicy {
        items: ItemFocus::Browse,
        pass: Some(pass_set("Chat helper", &["up", "down", "alt+up"])),
    });
    set_policy(&mut r, &f, 1, Some(page));
    r.focus(3004);
    let g = pass_of(&r).expect("the page set is active").grabs;
    assert!(
        !g.plain.is_empty()
            && g.plain
                .iter()
                .all(|c| c.keysym != UP_SYM && c.keysym != DOWN_SYM || !c.modifiers.is_empty())
    );
}

// ---- IM-1 / IM-2: measured, printed, asserted only in a release build ------------------------

fn percentile(v: &mut [u64], per_mille: usize) -> u64 {
    v.sort_unstable();
    let i = (v.len() * per_mille).div_ceil(1000);
    v[i.saturating_sub(1).min(v.len() - 1)]
}

/// G-1d / IM-1: the item-focus decision at depth 64 (the whole walk, the policy at the root) and
/// with no policy in the document (the integer test only).
#[test]
fn g_1d_the_item_focus_decision_costs_microseconds_at_depth_64() {
    let n: usize = 65;
    let parent: Vec<usize> = (0..n).map(|i| i.saturating_sub(1)).collect();
    let mut rules = vec![ItemFocus::Inherit; n];
    rules[0] = ItemFocus::Browse;
    let (d, ids) = build(&parent, &rules);
    let leaf = ids[n - 1];
    let facts = PassFacts {
        focusable: true,
        ..PassFacts::default()
    };
    // Warm up, then one timed call per sample.
    for _ in 0..2000 {
        std::hint::black_box(crate::browse::commands::focus_passes(
            &d,
            leaf,
            SemRole::ListItem,
            facts,
            true,
            None,
        ));
    }
    let mut walk: Vec<u64> = Vec::with_capacity(100_000);
    for _ in 0..100_000 {
        let t = std::time::Instant::now();
        let r =
            crate::browse::commands::focus_passes(&d, leaf, SemRole::ListItem, facts, true, None);
        walk.push(t.elapsed().as_nanos() as u64);
        assert!(!r, "the rule applies at the root");
    }
    // No policy in the document: batches of 1000 calls (a single call is below the clock's grain).
    let (plain, pids) = build(&parent, &vec![ItemFocus::Inherit; n]);
    let mut none: Vec<u64> = Vec::new();
    for _ in 0..2000 {
        let t = std::time::Instant::now();
        for _ in 0..1000 {
            std::hint::black_box(crate::browse::commands::focus_passes(
                &plain,
                pids[n - 1],
                SemRole::ListItem,
                facts,
                true,
                None,
            ));
        }
        none.push(t.elapsed().as_nanos() as u64 / 1000);
    }
    let (w50, w99) = (
        percentile(&mut walk.clone(), 500),
        percentile(&mut walk, 990),
    );
    let (n50, n99) = (
        percentile(&mut none.clone(), 500),
        percentile(&mut none, 990),
    );
    eprintln!("IM-1 depth 64 with a policy at the root: p50 {w50} ns, p99 {w99} ns");
    eprintln!(
        "IM-1 no policy in the document: p50 {n50} ns, p99 {n99} ns (per call, 1000-call batches)"
    );
    if !cfg!(debug_assertions) {
        assert!(w99 <= 2000, "G-1d: {w99} ns");
        assert!(n99 <= 50, "G-1d (no policy): {n99} ns");
    }
}

/// G-2d / IM-2: the active-set computation and the whole grab set rebuild, per call.
#[test]
fn g_2d_the_active_pass_set_and_the_grab_recompute_cost_microseconds() {
    let (mut r, _f) = pass_rig();
    r.focus(3003);
    assert!(pass_of(&r).is_some());
    let mut act: Vec<u64> = Vec::new();
    let mut grabs_with: Vec<u64> = Vec::new();
    for _ in 0..20_000 {
        let t = std::time::Instant::now();
        let a = r.reader.web_pass_now();
        act.push(t.elapsed().as_nanos() as u64);
        assert!(a.is_some());
        let t = std::time::Instant::now();
        let g = r.reader.current_grabs();
        grabs_with.push(t.elapsed().as_nanos() as u64);
        assert!(!holds_up_down_set(&g));
    }
    // The same rebuild with the set off by a profile: what the subtraction adds is the
    // difference.
    let key = r.reader.input_scope_info().unwrap().app_key;
    r.reader
        .cmd
        .input_profiles
        .insert(key, gorca_config::input_profile::InputMode::AddonKeysOff);
    let _ = profile_sync(&mut r);
    let mut grabs_without: Vec<u64> = Vec::new();
    for _ in 0..20_000 {
        let t = std::time::Instant::now();
        let g = r.reader.current_grabs();
        grabs_without.push(t.elapsed().as_nanos() as u64);
        assert!(holds_up_down_set(&g));
    }
    let a99 = percentile(&mut act.clone(), 990);
    let g99 = percentile(&mut grabs_with.clone(), 990);
    let w99 = percentile(&mut grabs_without.clone(), 990);
    eprintln!(
        "IM-2 web_pass_now: p50 {} ns, p99 {a99} ns; current_grabs with a set: p50 {} ns, p99 {g99} ns; \
         without: p50 {} ns, p99 {w99} ns",
        percentile(&mut act, 500),
        percentile(&mut grabs_with, 500),
        percentile(&mut grabs_without, 500)
    );
    if !cfg!(debug_assertions) {
        assert!(a99 <= 20_000, "G-2d: ActivePass {a99} ns");
    }
}

fn holds_up_down_set(g: &GrabSet) -> bool {
    holds_up_down(g)
}

// ---- PK-4: which containers may release unmodified keys ---------------------------------------

/// A node whose source reported `native` and whose fused role is `fused`.
fn node_of(
    fused: SemRole,
    native: SemRole,
    focusable: bool,
    kids: Vec<SubtreeSpec>,
) -> SubtreeSpec {
    let data = NodeData {
        basis: gorca_doc::web::SrcBasis {
            known: true,
            native,
            ..gorca_doc::web::SrcBasis::default()
        },
        ..NodeData::default()
    };
    let flags = if focusable {
        NodeFlags::FOCUSABLE
    } else {
        NodeFlags::NONE
    };
    let spec = NodeSpec::new(fused).flags(flags).data(Arc::new(data));
    if kids.is_empty() {
        SubtreeSpec::leaf(spec.text("x"))
    } else {
        SubtreeSpec::with_children(spec, kids)
    }
}

#[test]
fn pk_4_a_collection_is_decided_from_the_source_role_and_never_for_a_page_or_an_empty_list() {
    use crate::browse::passkeys::is_collection;
    let item = || node_of(SemRole::ListItem, SemRole::ListItem, true, vec![]);
    let doc_root = node_of(
        SemRole::DocumentWeb,
        SemRole::DocumentWeb,
        false,
        vec![
            // 1: a real list with a focusable item
            node_of(SemRole::List, SemRole::List, false, vec![item()]),
            // 2: a wrapper an add-on re-roled as a list; the source said it is a plain block
            node_of(SemRole::List, SemRole::Generic, false, vec![item()]),
            // 3: a real list that owns no focusable item
            node_of(
                SemRole::List,
                SemRole::List,
                false,
                vec![node_of(SemRole::ListItem, SemRole::ListItem, false, vec![])],
            ),
            // 4: a list that holds the main content
            node_of(
                SemRole::List,
                SemRole::List,
                false,
                vec![
                    item(),
                    node_of(SemRole::Main, SemRole::Main, false, vec![item()]),
                ],
            ),
            // 5: a real list inside a landmark that is not main
            node_of(
                SemRole::Navigation,
                SemRole::Navigation,
                false,
                vec![node_of(SemRole::List, SemRole::List, false, vec![item()])],
            ),
        ],
    );
    let mut d = WebDoc::new(5);
    d.apply(&gorca_doc::web::DocOp::InsertSubtree {
        parent: None,
        before: None,
        subtree: Arc::new(doc_root),
    })
    .unwrap();
    let root = d.root().unwrap();
    let top: Vec<DocNodeId> = d.children(root).collect();
    assert_eq!(top.len(), 5);
    assert!(is_collection(&d, top[0]), "a real list with an item");
    assert!(
        !is_collection(&d, top[1]),
        "re-roled by a fact: the source said Generic"
    );
    assert!(
        !is_collection(&d, top[2]),
        "no focusable item to use the keys"
    );
    assert!(!is_collection(&d, top[3]), "holds the main content");
    let inner = d.children(top[4]).next().unwrap();
    assert!(is_collection(&d, inner), "a list in navigation is a list");
    assert!(
        !is_collection(&d, root),
        "the document root is never a collection"
    );
}

#[test]
fn a_page_that_re_roles_its_wrapper_as_a_list_gets_no_unmodified_keys() {
    // The container the posts sit in is a plain block for the source; the plugin's fact says
    // List and its pass set asks for the arrows. The set is active (the focus and the cursor are
    // inside) but compiles as a non-collection set: no Up/Down in the grab subtraction, so the
    // reader keeps the arrows; the Alt chord still passes.
    let mut page = list_page();
    for d in &mut page {
        if let DocDelta::Upsert(nodes) = d {
            for n in nodes.iter_mut().filter(|n| n.id == SrcNodeId(2)) {
                n.role = Role::Panel;
                n.synth_role = SemRole::Generic;
            }
        }
    }
    let (mut r, f) = list_rig_with(page);
    r.reader.keys = real_keys();
    let p = Arc::new(NodePolicy {
        items: ItemFocus::Browse,
        pass: Some(pass_set("Chat helper", &["up", "down", "alt+up"])),
    });
    set_policy(&mut r, &f, 2, Some(p));
    r.focus(3003);
    let g = pass_of(&r).expect("the set is active").grabs;
    assert!(
        g.plain
            .iter()
            .all(|c| !(c.keysym == UP_SYM || c.keysym == DOWN_SYM) || !c.modifiers.is_empty()),
        "the arrows stay the reader's: {g:?}"
    );
    assert!(!g.plain.is_empty(), "the Alt chord passes");
}

// ---- review probes (2026-10-27, ADR-0032 IP-1/IP-2 review) ---------------------------------

/// R-2: the add-on's policy goes (plugin masked, disabled, reloaded, selector no longer matching)
/// while the focus and the cursor stay where they are. The mirror change reaches the Reader, but
/// no grab set restoring Up/Down is published until some gorca command or focus move happens:
/// the arrows stay with the page although no add-on declares them any more.
#[test]
fn probe_r2_a_withdrawn_policy_gives_the_keys_back_on_the_mirror_change() {
    let (mut r, f) = pass_rig();
    r.focus(3003);
    assert!(pass_of(&r).is_some());
    set_policy(&mut r, &f, 2, None);
    let fx = r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed {
            doc: DocId(1),
            rev: 99,
        }),
        r.now,
    );
    let sets = grab_sets(&fx);
    assert!(
        sets.iter().any(holds_up_down) || pass_of(&r).is_none(),
        "R-2: the policy is gone but the grab set still releases Up/Down: {sets:?}, built {:?}",
        pass_of(&r).map(|a| a.container)
    );
}

/// R-2b: same with `browse.addon_input` switched off by a settings reload while a set is active
/// (the existing test needs a browse command to observe it).
#[test]
fn probe_r2b_addon_input_off_alone_does_not_give_the_keys_back() {
    let (mut r, _f) = pass_rig();
    r.focus(3003);
    assert!(pass_of(&r).is_some());
    Arc::make_mut(&mut r.reader.cmd.effective)
        .browse
        .addon_input = false;
    // A mirror change is the next thing that happens (no key: the arrows go to the page).
    let fx = r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed {
            doc: DocId(1),
            rev: 100,
        }),
        r.now,
    );
    let sets = grab_sets(&fx);
    assert!(
        sets.iter().any(holds_up_down),
        "R-2b: addon_input is off, Up/Down still released: {sets:?}"
    );
}

/// R-3: an editable combo box with its popup list inside a container (or page) that keeps items
/// in browse mode. Typing in the combo box is focus mode; the page moves the focus to an option of
/// the popup (aria-activedescendant: Gecko fires focus on the active item) and the add-on rule
/// turns focus mode off: the arrows and letters are the reader's while the user is in the combo.
#[test]
fn probe_r3_an_option_of_an_editable_combo_box_popup_keeps_focus_mode() {
    let mut combo = src(20, Role::ComboBox, Some(3020));
    combo.states |= StateSet::FOCUSABLE | StateSet::EDITABLE;
    combo.name = Some(Arc::from("Search"));
    let mut opt = src(22, Role::ListItem, Some(3022));
    opt.states |= StateSet::FOCUSABLE | StateSet::SELECTABLE;
    opt.name = Some(Arc::from("Suggestion one"));
    let mut page = list_page();
    let settled = page.pop().unwrap();
    page.push(DocDelta::Upsert(vec![
        block(combo),
        block(src(21, Role::List, Some(3021))),
        opt,
    ]));
    page.push(kids(1, &[2, 12, 20, 21]));
    page.push(kids(21, &[22]));
    page.push(settled);
    let mut r = rig();
    r.mirror.apply(
        SnapshotBatch {
            nodes: vec![
                snap(
                    3020,
                    Role::ComboBox,
                    "Search",
                    StateSet::FOCUSABLE | StateSet::EDITABLE,
                ),
                snap(3022, Role::ListItem, "Suggestion one", StateSet::FOCUSABLE),
            ],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    let mut f = facts();
    f.sems.insert(SrcNodeId(20), {
        let mut e = (*plugin_entry(SemRole::Combobox, true)).clone();
        e.sem.flags |= gorca_model::sem::SemFlags::EDITABLE;
        Arc::new(e)
    });
    f.sems
        .insert(SrcNodeId(21), plugin_entry(SemRole::Listbox, false));
    f.sems
        .insert(SrcNodeId(22), plugin_entry(SemRole::Option, true));
    install_chat_list(&mut r, &f, &[], page);
    // Without a rule: combo -> focus mode, option -> focus mode (today's behaviour).
    r.focus(3020);
    assert!(in_focus_mode(&r), "{:?}", r.mode());
    r.focus(3022);
    assert!(in_focus_mode(&r), "baseline: {:?}", r.mode());
    // A page-wide `items = "browse"` row (a messenger plugin marking the whole app).
    set_policy(&mut r, &f, 1, Some(policy(ItemFocus::Browse)));
    r.focus(3020);
    assert!(in_focus_mode(&r), "{:?}", r.mode());
    r.focus(3022);
    assert!(
        in_focus_mode(&r),
        "R-3: the active option of an editable combo box left focus mode: {:?}",
        r.mode()
    );
}

// ---- PK-7 as it really behaves (review R-4) ---------------------------------------------------

#[test]
fn the_new_grab_set_leaves_before_the_utterance_of_the_focus_that_made_the_set_active() {
    let (mut r, _f) = pass_rig();
    let fx = r.focus(3003);
    let set = fx
        .iter()
        .position(|e| matches!(e, ReaderEffect::SetGrabSet(g) if !holds_up_down(g)))
        .expect("the set without Up/Down");
    let speech = fx
        .iter()
        .position(|e| matches!(e, ReaderEffect::Speak(_) | ReaderEffect::Cue(_)))
        .expect("the focus is spoken");
    assert!(
        set < speech,
        "grab set at {set}, first utterance at {speech}"
    );
    // Exactly one set of the message is left: the older ones are superseded.
    assert_eq!(grab_sets(&fx).len(), 1);
}

#[test]
fn a_key_that_meets_the_old_set_is_counted_exactly_once_as_run_or_as_lost() {
    let (mut r, _f) = pass_rig();
    r.focus(3003);
    let (race0, lost0) = {
        let p = &r.reader.web.as_ref().unwrap().pass;
        (p.race, p.lost)
    };
    // The lane saw the new set committed but Mutter held the old one: the command ran.
    key_of(&mut r, CoreCmd::BrowseCursorNextLine, DOWN_SYM);
    // The new set was still in flight: the lane could not tell, ran nothing, said "press again".
    let fx = key_class(
        &mut r,
        KeyClass::Ambiguous {
            committed: Some(CoreCmd::BrowseCursorNextLine.id()),
        },
        DOWN_SYM,
    );
    assert!(!spoken(&fx).is_empty(), "the user is asked to press again");
    // A key outside the set, in either class, is not a pass key.
    key_of(&mut r, CoreCmd::QuicknavNextHeading, 0x68);
    let p = &r.reader.web.as_ref().unwrap().pass;
    assert_eq!((p.race - race0, p.lost - lost0), (1, 1));
}

#[test]
fn a_publish_that_only_changes_a_policy_says_so_to_the_actor_that_tells_the_reader() {
    // `DocNotice::Policy` is sent when the translator reports `policy_changed`, also for a
    // publish with no content change (the scope closed, the plugin was masked).
    let (mut r, f) = list_rig();
    let apply = |r: &mut Rig, f: &PolicyFacts, changed: &[SrcNodeId]| {
        let out =
            r.tr.apply_fused(&mut r.writer, Vec::new(), f, changed)
                .unwrap();
        r.writer.publish();
        out.policy_changed
    };
    f.policies
        .borrow_mut()
        .insert(SrcNodeId(2), policy(ItemFocus::Browse));
    assert!(apply(&mut r, &f, &[SrcNodeId(2)]), "set");
    assert!(
        !apply(&mut r, &f, &[SrcNodeId(2)]),
        "unchanged: nothing to tell"
    );
    f.policies.borrow_mut().clear();
    assert!(apply(&mut r, &f, &[SrcNodeId(2)]), "withdrawn");
}

#[test]
fn direct_addon_keys_cue_follows_sounds_enabled() {
    let (mut r, _f) = pass_rig();
    std::sync::Arc::make_mut(&mut r.reader.cmd.effective)
        .sounds
        .enabled = false;
    let fx = r.focus(3003);
    assert!(
        cues(&fx).is_empty(),
        "the direct AddonKeys cue is gated by sounds.enabled"
    );
}
